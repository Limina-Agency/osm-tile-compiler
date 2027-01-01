//! The languages a schema writes names in: attributes whose key holds
//! `{lang}` ([`super::AttributeDef`]) make one attribute per `name:<lang>`
//! tag, for the languages a compile keeps.
use std::collections::BTreeSet;

/// Where `{lang}` stands in an attribute's key and tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PerLanguage {
    /// The attribute key around the language: `name_` and nothing.
    pub key: (String, String),
    /// The tag around the language: `name:` and nothing.
    pub tag: (String, String),
}

const PLACEHOLDER: &str = "{lang}";

impl PerLanguage {
    /// The pair of `key` and `tag` when `key` holds `{lang}`.
    pub fn parse(key: &str, tag: Option<&str>) -> Result<Option<Self>, String> {
        let Some(key) = split(key)? else {
            return match tag {
                Some(tag) if tag.contains(PLACEHOLDER) => Err(format!(
                    "tag_value '{tag}' holds {PLACEHOLDER}, so the key must too"
                )),
                _ => Ok(None),
            };
        };
        let tag = match tag {
            None => None,
            Some(tag) => split(tag)?,
        };
        let tag = tag.ok_or_else(|| {
            format!(
                "a key with {PLACEHOLDER} needs a tag_value with it, such as name:{PLACEHOLDER}"
            )
        })?;
        if tag.0.is_empty() {
            return Err(format!("text must come before {PLACEHOLDER} in tag_value"));
        }
        Ok(Some(Self { key, tag }))
    }

    /// The language a tag is in, when it is one of these.
    pub fn language<'a>(&self, tag: &'a str) -> Option<&'a str> {
        tag.strip_prefix(self.tag.0.as_str())?
            .strip_suffix(self.tag.1.as_str())
            .filter(|language| is_language(language))
    }

    /// The attribute's key in `language`.
    pub fn key_in(&self, language: &str) -> String {
        format!("{}{language}{}", self.key.0, self.key.1)
    }
}

fn split(text: &str) -> Result<Option<(String, String)>, String> {
    let Some((before, after)) = text.split_once(PLACEHOLDER) else {
        return Ok(None);
    };
    if after.contains(PLACEHOLDER) {
        return Err(format!("'{text}' holds {PLACEHOLDER} twice"));
    }
    Ok(Some((before.into(), after.into())))
}

/// Whether `code` is written like an IETF language tag: a language of two or
/// three lowercase letters, then subtags for its script, region or variant
/// (`en`, `zh-Hant`, `nan-Latn-tailo`). `name:` is also followed by things
/// that are no language (`name:left`, `name:etymology:wikidata`,
/// `name:1933-1945`), which this leaves out.
pub(crate) fn is_language(code: &str) -> bool {
    let mut parts = code.split('-');
    let language = parts.next().unwrap_or_default();
    (2..=3).contains(&language.len())
        && language.bytes().all(|b| b.is_ascii_lowercase())
        && parts.all(|part| {
            (2..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// The languages a compile writes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Languages {
    /// `None` for every language the data has.
    only: Option<BTreeSet<String>>,
    except: BTreeSet<String>,
}

impl Languages {
    /// Reads a `languages` list as [`crate::resolve_languages`] does: codes,
    /// optionally prefixed with `name:`; `default` for the schema's own list,
    /// which is every language when it has none; `*` for every language;
    /// `-code` to leave one out. Any code written like a language is taken.
    pub fn parse(list: &[String], default: Option<&[String]>) -> Result<Self, String> {
        let mut only = BTreeSet::new();
        let mut all = false;
        let mut except = BTreeSet::new();
        for entry in list {
            match (entry.as_str(), default) {
                ("*", _) | ("default", None) => all = true,
                ("default", Some(codes)) => {
                    let own = Self::parse(codes, None)?;
                    match own.only {
                        Some(codes) => only.extend(codes),
                        None => all = true,
                    }
                    except.extend(own.except);
                }
                (code, _) => {
                    let (set, code) = match code.strip_prefix('-') {
                        Some(code) => (&mut except, code),
                        None => (&mut only, code),
                    };
                    let code = code.strip_prefix("name:").unwrap_or(code);
                    if !is_language(code) {
                        return Err(format!(
                            "'{entry}' is not a language code such as en or zh-Hant (or \
                             'default' for the schema's languages, '*' for all, '-code' to \
                             leave one out)"
                        ));
                    }
                    set.insert(code.to_string());
                }
            }
        }
        Ok(Self {
            only: (!all).then_some(only),
            except,
        })
    }

    pub fn keeps(&self, language: &str) -> bool {
        self.only
            .as_ref()
            .is_none_or(|only| only.contains(language))
            && !self.except.contains(language)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_codes_are_told_from_other_name_suffixes() {
        for code in [
            "en",
            "ast",
            "zh-Hant",
            "nan-Latn-tailo",
            "ko-Latn",
            "be-tarask",
        ] {
            assert!(is_language(code), "{code}");
        }
        for other in [
            "",
            "left",
            "etymology:wikidata",
            "1933-1945",
            "EN",
            "zh_pinyin",
            "en-",
            "x",
            "signed",
        ] {
            assert!(!is_language(other), "{other}");
        }
    }

    #[test]
    fn lists_keep_what_they_say() {
        let list = |items: &[&str], default: Option<&[&str]>| {
            let own = |items: &[&str]| items.iter().map(|i| i.to_string()).collect::<Vec<_>>();
            Languages::parse(&own(items), default.map(own).as_deref())
        };
        let some = list(&["en", "name:pl", "-pl"], None).unwrap();
        assert!(some.keeps("en") && !some.keeps("pl") && !some.keeps("de"));
        let all = list(&["default", "-ru"], None).unwrap();
        assert!(all.keeps("qu") && !all.keeps("ru"));
        let own = list(&["default", "fr"], Some(&["en", "de"])).unwrap();
        assert!(own.keeps("de") && own.keeps("fr") && !own.keeps("pl"));
        assert!(list(&["*"], Some(&["en"])).unwrap().keeps("pl"));
        assert!(!list(&[], None).unwrap().keeps("en"));
        assert!(Languages::default().keeps("en"));
        assert!(list(&["English"], None).is_err());
    }

    #[test]
    fn placeholders_stand_in_key_and_tag() {
        let name = PerLanguage::parse("name_{lang}", Some("name:{lang}"))
            .unwrap()
            .unwrap();
        assert_eq!(name.language("name:zh-Hant"), Some("zh-Hant"));
        assert_eq!(name.language("name:left"), None);
        assert_eq!(name.language("alt_name:en"), None);
        assert_eq!(name.key_in("en"), "name_en");
        assert_eq!(PerLanguage::parse("name", Some("name")).unwrap(), None);
        assert!(PerLanguage::parse("name_{lang}", None).is_err());
        assert!(PerLanguage::parse("name", Some("name:{lang}")).is_err());
        assert!(PerLanguage::parse("{lang}{lang}", Some("name:{lang}")).is_err());
    }
}
