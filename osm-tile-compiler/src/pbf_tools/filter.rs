//! Tag filters as `pbf-clip --filter` (and `osm-layers`) take them: one
//! filter is an AND of comma-separated terms, several filters are OR'ed.
//!
//! Terms: `key` (has the key), `key=*` (the same), `key=value`,
//! `key=v1|v2` (one of the values), `key!=value` or `key!=v1|v2` (lacks the
//! key or has another value), `!key` (lacks the key).

use osm_pbf_ingest::TagLookup;

/// One term of a filter.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Term {
    Has(String),
    Lacks(String),
    OneOf(String, Vec<String>),
    NoneOf(String, Vec<String>),
}

impl Term {
    fn matches(&self, tags: &(impl TagLookup + ?Sized)) -> bool {
        match self {
            Self::Has(key) => tags.has_tag(key),
            Self::Lacks(key) => !tags.has_tag(key),
            Self::OneOf(key, values) => tags
                .tag(key)
                .is_some_and(|value| values.iter().any(|v| v == value)),
            Self::NoneOf(key, values) => tags
                .tag(key)
                .is_none_or(|value| values.iter().all(|v| v != value)),
        }
    }
}

/// Filters OR'ed together, each an AND of terms. With no filters, every
/// object matches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct TagFilter {
    alternatives: Vec<Vec<Term>>,
}

impl TagFilter {
    pub(crate) fn is_empty(&self) -> bool {
        self.alternatives.is_empty()
    }

    pub(crate) fn matches(&self, tags: &(impl TagLookup + ?Sized)) -> bool {
        self.alternatives.is_empty()
            || self
                .alternatives
                .iter()
                .any(|terms| terms.iter().all(|term| term.matches(tags)))
    }
}

/// Parses `filters`, each one AND of terms, into one filter that accepts
/// what any of them accepts.
pub(crate) fn parse_tag_filters<S: AsRef<str>>(filters: &[S]) -> Result<TagFilter, String> {
    let alternatives = filters
        .iter()
        .map(|filter| parse_terms(filter.as_ref()))
        .collect::<Result<_, _>>()?;
    Ok(TagFilter { alternatives })
}

fn parse_terms(filter: &str) -> Result<Vec<Term>, String> {
    let terms: Vec<Term> = filter
        .split(',')
        .map(str::trim)
        .filter(|term| !term.is_empty())
        .map(|term| parse_term(term).map_err(|e| format!("filter '{filter}': {e}")))
        .collect::<Result<_, _>>()?;
    if terms.is_empty() {
        return Err(format!("filter '{filter}' has no terms"));
    }
    Ok(terms)
}

fn parse_term(term: &str) -> Result<Term, String> {
    let key = |key: &str| {
        let key = key.trim();
        if key.is_empty() {
            Err(format!("'{term}' has no key"))
        } else {
            Ok(key.to_string())
        }
    };
    let values = |values: &str| -> Result<Vec<String>, String> {
        let values: Vec<String> = values.split('|').map(|v| v.trim().to_string()).collect();
        if values.iter().any(String::is_empty) {
            Err(format!("'{term}' has an empty value"))
        } else {
            Ok(values)
        }
    };
    if let Some((k, v)) = term.split_once("!=") {
        return Ok(Term::NoneOf(key(k)?, values(v)?));
    }
    if let Some((k, v)) = term.split_once('=') {
        return Ok(if v.trim() == "*" {
            Term::Has(key(k)?)
        } else {
            Term::OneOf(key(k)?, values(v)?)
        });
    }
    if let Some(k) = term.strip_prefix('!') {
        return Ok(Term::Lacks(key(k)?));
    }
    Ok(Term::Has(key(term)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use osm_pbf_ingest::Tags;

    fn tags(pairs: &[(&str, &str)]) -> Tags {
        pairs.iter().copied().collect()
    }

    #[test]
    fn terms_and_within_a_filter_and_filters_or() {
        let filter =
            parse_tag_filters(&["highway", "amenity=shelter|hut,access!=private"]).unwrap();
        assert!(filter.matches(&tags(&[("highway", "path")])));
        assert!(filter.matches(&tags(&[("amenity", "hut")])));
        assert!(filter.matches(&tags(&[("amenity", "shelter"), ("access", "yes")])));
        assert!(!filter.matches(&tags(&[("amenity", "shelter"), ("access", "private")])));
        assert!(!filter.matches(&tags(&[("amenity", "bench")])));
        assert!(!filter.matches(&tags(&[])));
    }

    #[test]
    fn every_term_kind() {
        let matches = |filter: &str, pairs: &[(&str, &str)]| {
            parse_tag_filters(&[filter]).unwrap().matches(&tags(pairs))
        };
        assert!(matches("building=*", &[("building", "yes")]));
        assert!(!matches("building=*", &[]));
        assert!(matches("!building", &[("highway", "path")]));
        assert!(!matches("!building", &[("building", "yes")]));
        assert!(matches("access!=private|no", &[]));
        assert!(!matches("access!=private|no", &[("access", "no")]));
        assert!(matches(
            " natural = water | wetland ",
            &[("natural", "wetland")]
        ));
    }

    #[test]
    fn no_filters_match_everything() {
        let filter = parse_tag_filters::<&str>(&[]).unwrap();
        assert!(filter.is_empty());
        assert!(filter.matches(&tags(&[])));
    }

    #[test]
    fn malformed_filters_are_refused() {
        for filter in ["", " , ", "=value", "!", "key=", "key=a||b", "!=x"] {
            assert!(parse_tag_filters(&[filter]).is_err(), "{filter}");
        }
    }
}
