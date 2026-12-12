//! Tag filters: `highway`, `amenity=shelter|hut,access!=private`, `!name`.
//!
//! One filter is an AND of comma-separated terms; a list of filters is an
//! OR of them. The terms:
//!
//! | Term | Matches an object that |
//! | --- | --- |
//! | `key` or `key=*` | has the key |
//! | `key=value` | has the key with that value |
//! | `key=v1\|v2` | has the key with one of the values |
//! | `key!=value`, `key!=v1\|v2` | lacks the key, or has another value |
//! | `!key` | lacks the key |
//!
//! Spaces around terms, keys and values are ignored. Keys and values are
//! compared exactly, case included. There is no escaping, so a key holding
//! `=`, `!`, `,` or `|`, or a value holding `,` or `|`, cannot be matched.
use crate::CompileError;
use osm_pbf_ingest::TagLookup;

/// One parsed filter: objects match when every term does. Built by
/// [`parse_tag_filter`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagFilter {
    terms: Vec<Term>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Term {
    Has(String),
    Lacks(String),
    OneOf(String, Vec<String>),
    NoneOf(String, Vec<String>),
}

/// Parses one filter in the syntax of the [module docs](self). An empty
/// filter, an empty term, key or value is a
/// [`CompileError::InvalidRequest`].
pub fn parse_tag_filter(text: &str) -> Result<TagFilter, CompileError> {
    parse(text).map_err(|error| CompileError::InvalidRequest(format!("filter '{text}': {error}")))
}

fn parse(text: &str) -> Result<TagFilter, String> {
    if text.trim().is_empty() {
        return Err("empty filter".into());
    }
    let mut terms = Vec::new();
    for term in text.split(',') {
        let term = term.trim();
        if term.is_empty() {
            return Err("empty term".into());
        }
        terms.push(parse_term(term)?);
    }
    Ok(TagFilter { terms })
}

fn parse_term(term: &str) -> Result<Term, String> {
    let key_of = |key: &str| {
        let key = key.trim();
        if key.is_empty() {
            Err(format!("term '{term}' has no key"))
        } else if key.contains(['=', '!', '|']) {
            Err(format!("term '{term}' has an invalid key '{key}'"))
        } else {
            Ok(key.to_string())
        }
    };
    let values_of = |values: &str| {
        values
            .split('|')
            .map(|value| {
                let value = value.trim();
                if value.is_empty() {
                    Err(format!("term '{term}' has an empty value"))
                } else {
                    Ok(value.to_string())
                }
            })
            .collect::<Result<Vec<_>, _>>()
    };
    if let Some((key, values)) = term.split_once("!=") {
        let key = key_of(key)?;
        return Ok(match values.trim() {
            "*" => Term::Lacks(key),
            values => Term::NoneOf(key, values_of(values)?),
        });
    }
    if let Some((key, values)) = term.split_once('=') {
        let key = key_of(key)?;
        return Ok(match values.trim() {
            "*" => Term::Has(key),
            values => Term::OneOf(key, values_of(values)?),
        });
    }
    if let Some(key) = term.strip_prefix('!') {
        return Ok(Term::Lacks(key_of(key)?));
    }
    Ok(Term::Has(key_of(term)?))
}

impl TagFilter {
    /// Whether `tags` match every term.
    pub fn matches<T: TagLookup + ?Sized>(&self, tags: &T) -> bool {
        self.terms.iter().all(|term| match term {
            Term::Has(key) => tags.has_tag(key),
            Term::Lacks(key) => !tags.has_tag(key),
            Term::OneOf(key, values) => {
                tags.tag(key).is_some_and(|v| values.iter().any(|w| w == v))
            }
            Term::NoneOf(key, values) => {
                tags.tag(key).is_none_or(|v| values.iter().all(|w| w != v))
            }
        })
    }
}

/// Filters OR'ed together; an empty list matches everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TagFilters(Vec<TagFilter>);

impl TagFilters {
    /// Parses each filter with [`parse_tag_filter`].
    pub fn parse<S: AsRef<str>>(filters: &[S]) -> Result<Self, CompileError> {
        filters
            .iter()
            .map(|f| parse_tag_filter(f.as_ref()))
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// Whether some filter matches `tags`, or there are no filters.
    pub fn matches<T: TagLookup + ?Sized>(&self, tags: &T) -> bool {
        self.0.is_empty() || self.0.iter().any(|filter| filter.matches(tags))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use osm_pbf_ingest::Tags;

    fn tags(pairs: &[(&str, &str)]) -> Tags {
        let mut tags = Tags::new();
        for (k, v) in pairs {
            tags.insert(k, v);
        }
        tags
    }

    fn matches(filter: &str, pairs: &[(&str, &str)]) -> bool {
        parse_tag_filter(filter).unwrap().matches(&tags(pairs))
    }

    #[test]
    fn parses_every_term() {
        let filter =
            parse_tag_filter(" amenity = shelter|hut , access!=private, !name,x=*,y!=*").unwrap();
        assert_eq!(
            filter.terms,
            vec![
                Term::OneOf("amenity".into(), vec!["shelter".into(), "hut".into()]),
                Term::NoneOf("access".into(), vec!["private".into()]),
                Term::Lacks("name".into()),
                Term::Has("x".into()),
                Term::Lacks("y".into()),
            ]
        );
    }

    #[test]
    fn refuses_malformed_filters() {
        for bad in [
            "", " ", "highway,", ",highway", "=x", "!", "a=", "a=b|", "a!=", "!a=b", "a|b",
            "a=b,,c",
        ] {
            assert!(
                matches!(parse_tag_filter(bad), Err(CompileError::InvalidRequest(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn matches_like_the_table_says() {
        assert!(matches("highway", &[("highway", "primary")]));
        assert!(!matches("highway", &[("building", "yes")]));
        assert!(matches("highway=*", &[("highway", "primary")]));
        assert!(matches(
            "highway=primary|secondary",
            &[("highway", "secondary")]
        ));
        assert!(!matches(
            "highway=primary|secondary",
            &[("highway", "tertiary")]
        ));
        assert!(matches("access!=private", &[("amenity", "hut")]));
        assert!(matches("access!=private", &[("access", "yes")]));
        assert!(!matches("access!=private|no", &[("access", "no")]));
        assert!(matches("!name", &[("amenity", "bench")]));
        assert!(!matches("!name", &[("name", "x")]));
        let hut = [("amenity", "shelter"), ("access", "private")];
        assert!(!matches("amenity=shelter|hut,access!=private", &hut));
        assert!(matches("amenity=shelter|hut,access!=private", &hut[..1]));
        // Values are compared exactly.
        assert!(!matches("highway=Primary", &[("highway", "primary")]));
    }

    #[test]
    fn a_list_ors_its_filters() {
        let filters = TagFilters::parse(&["building", "amenity=shelter"]).unwrap();
        assert!(filters.matches(&tags(&[("building", "yes")])));
        assert!(filters.matches(&tags(&[("amenity", "shelter")])));
        assert!(!filters.matches(&tags(&[("amenity", "bench")])));
        assert!(
            TagFilters::parse::<&str>(&[])
                .unwrap()
                .matches(&tags(&[("a", "b")]))
        );
        assert!(TagFilters::parse(&["ok", ""]).is_err());
    }
}
