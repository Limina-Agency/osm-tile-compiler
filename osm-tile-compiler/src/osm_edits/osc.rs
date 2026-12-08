//! Writing an OsmChange file (`.osc`), as JOSM opens and the OSM API takes.
use super::OsmType;
use super::change::{Change, Object};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

/// `text` escaped for an XML attribute value.
fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            '\t' => out.push_str("&#9;"),
            c if (c as u32) < 0x20 => {}
            c => out.push(c),
        }
    }
}

fn degrees(decimicro: i32) -> String {
    let sign = if decimicro < 0 { "-" } else { "" };
    let value = i64::from(decimicro).abs();
    format!("{sign}{}.{:07}", value / 10_000_000, value % 10_000_000)
}

fn object(
    out: &mut String,
    object: &Object,
    versions: &HashMap<(OsmType, i64), u32>,
    with_version: bool,
) {
    let (kind, id) = (object.kind(), object.id());
    let _ = write!(out, "    <{} id=\"{id}\"", kind.name());
    if with_version && let Some(version) = versions.get(&(kind, id)).filter(|v| **v > 0) {
        let _ = write!(out, " version=\"{version}\"");
    }
    let tags = object.tags();
    match object {
        Object::Node { position, .. } => {
            let _ = write!(
                out,
                " lat=\"{}\" lon=\"{}\"",
                degrees(position.lat),
                degrees(position.lon)
            );
        }
        Object::Way { .. } | Object::Relation { .. } => {}
    }
    let empty = tags.is_empty()
        && match object {
            Object::Node { .. } => true,
            Object::Way { nodes, .. } => nodes.is_empty(),
            Object::Relation { members, .. } => members.is_empty(),
        };
    if empty {
        out.push_str("/>\n");
        return;
    }
    out.push_str(">\n");
    match object {
        Object::Node { .. } => {}
        Object::Way { nodes, .. } => {
            for node in nodes {
                let _ = writeln!(out, "      <nd ref=\"{node}\"/>");
            }
        }
        Object::Relation { members, .. } => {
            for member in members {
                let _ = write!(
                    out,
                    "      <member type=\"{}\" ref=\"{}\" role=\"",
                    member.kind.name(),
                    member.id
                );
                escape(&member.role, out);
                out.push_str("\"/>\n");
            }
        }
    }
    for (key, value) in tags {
        out.push_str("      <tag k=\"");
        escape(key, out);
        out.push_str("\" v=\"");
        escape(value, out);
        out.push_str("\"/>\n");
    }
    let _ = writeln!(out, "    </{}>", kind.name());
}

/// The change as OsmChange XML: creations (nodes, ways, relations), then
/// modifications, then deletions (relations, ways, nodes).
pub(super) fn to_xml(change: &Change, versions: &HashMap<(OsmType, i64), u32>) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<osmChange version=\"0.6\" generator=\"osm-tile-compiler {}\">",
        env!("CARGO_PKG_VERSION")
    );
    let section = |out: &mut String,
                   name: &str,
                   objects: &mut dyn Iterator<Item = &Object>,
                   with_version: bool| {
        let mut objects = objects.peekable();
        if objects.peek().is_none() {
            return;
        }
        let _ = writeln!(out, "  <{name}>");
        for item in objects {
            object(out, item, versions, with_version);
        }
        let _ = writeln!(out, "  </{name}>");
    };
    section(&mut out, "create", &mut change.create.iter(), false);
    section(
        &mut out,
        "modify",
        &mut change.modify.iter().map(|m| &m.after),
        true,
    );
    let mut deletes: Vec<&Object> = change.delete.iter().collect();
    deletes.sort_by_key(|o| std::cmp::Reverse(o.kind()));
    section(&mut out, "delete", &mut deletes.into_iter(), true);
    out.push_str("</osmChange>\n");
    out
}

/// Writes `xml` to `path`, beside it first and moved into place.
pub(super) fn write(path: &Path, xml: &str) -> Result<(), String> {
    super::write_beside(path, |partial| {
        std::fs::write(partial, xml).map_err(|e| e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn degrees_keep_seven_decimals_and_the_sign() {
        assert_eq!(degrees(437_384_123), "43.7384123");
        assert_eq!(degrees(-5), "-0.0000005");
        assert_eq!(degrees(74_200_000), "7.4200000");
    }

    #[test]
    fn values_are_escaped() {
        let mut out = String::new();
        escape("a<b & \"c\"\n", &mut out);
        assert_eq!(out, "a&lt;b &amp; &quot;c&quot;&#10;");
    }
}
