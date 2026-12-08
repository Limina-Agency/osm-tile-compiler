//! Reading an edited `osm-layers` GeoPackage: its `otc_source` table, and
//! the features of its layers that differ from their `otc_original` rows,
//! the new ones and the deleted ones. Features are compared with their rows
//! in SQLite first, by their tags' text and geometry bytes, so that only
//! the few that were edited are parsed.
use super::OsmType;
use super::diff::P;
use crate::data_sources::{gpkg::gpkg_geometry, wkb};
use geo_types::Geometry;
use rusqlite::{Connection, OpenFlags, types::ValueRef};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// One `otc_original` row: an object as `osm-layers` wrote it.
#[derive(Debug, Clone)]
pub(super) struct Original {
    pub tags: BTreeMap<String, String>,
    pub geometry: Option<Geometry<f64>>,
    /// Each line's or ring's node ids, for ways.
    pub node_refs: Option<Vec<Vec<i64>>>,
}

/// A feature of a layer as the file holds it now.
#[derive(Debug, Clone)]
pub(super) struct Feature {
    pub fid: i64,
    pub osm_type: Option<String>,
    pub osm_id: Option<i64>,
    /// The `tags` column: `None` when the layer has none, `Some(None)` when
    /// it is NULL.
    pub tags: Option<Option<String>>,
    /// The other columns, which hold one tag each: `None` for NULL or an
    /// empty value.
    pub columns: Vec<(String, Option<String>)>,
    pub geometry: Option<Geometry<f64>>,
}

/// A feature that may be an edit: changed, new, or not matched to a row.
#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub feature: Feature,
    /// Its `otc_original` row, if it has one.
    pub original: Option<Original>,
    /// Another feature of the layer came first with its type and id.
    pub duplicate: bool,
}

/// An `otc_original` row without its feature.
#[derive(Debug, Clone)]
pub(super) struct Deleted {
    pub kind: OsmType,
    pub id: i64,
    pub node_refs: Option<Vec<Vec<i64>>>,
}

#[derive(Debug, Clone)]
pub(super) struct Layer {
    pub name: String,
    pub candidates: Vec<Candidate>,
    pub deleted: Vec<Deleted>,
}

/// An edits file, read.
#[derive(Debug)]
pub(super) struct EditsFile {
    pub source: HashMap<String, Option<String>>,
    pub layers: Vec<Layer>,
    /// Feature tables left out, and why.
    pub ignored_layers: Vec<(String, String)>,
}

fn sql(error: rusqlite::Error) -> String {
    error.to_string()
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Columns of a layer that hold no tag.
const RESERVED: [&str; 4] = ["fid", "osm_id", "osm_type", "tags"];

fn open(path: &Path) -> Result<Connection, String> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(sql)
}

pub(super) fn read(path: &Path) -> Result<EditsFile, String> {
    let db = open(path)?;
    let has_table = |name: &str| -> Result<bool, String> {
        db.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [name],
            |row| row.get::<_, i64>(0),
        )
        .map(|count| count > 0)
        .map_err(sql)
    };
    if !has_table("otc_original")? || !has_table("otc_source")? {
        return Err(
            "it has no otc_source and otc_original tables: extract the layers again \
             with this version's osm-layers, as a GeoPackage"
                .into(),
        );
    }
    let mut source = HashMap::new();
    {
        let mut statement = db
            .prepare("SELECT key, value FROM otc_source")
            .map_err(sql)?;
        let mut rows = statement.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            source.insert(
                row.get::<_, String>(0).map_err(sql)?,
                text(row.get_ref(1).map_err(sql)?),
            );
        }
    }
    let mut tables = Vec::new();
    {
        let mut statement = db
            .prepare(
                "SELECT c.table_name, g.column_name FROM gpkg_contents c \
                 JOIN gpkg_geometry_columns g ON g.table_name = c.table_name \
                 WHERE c.data_type = 'features' ORDER BY c.rowid",
            )
            .map_err(|e| format!("not a GeoPackage: {e}"))?;
        let mut rows = statement.query([]).map_err(sql)?;
        while let Some(row) = rows.next().map_err(sql)? {
            tables.push((
                row.get::<_, String>(0).map_err(sql)?,
                row.get::<_, String>(1).map_err(sql)?,
            ));
        }
    }
    let mut layers = Vec::new();
    let mut ignored_layers = Vec::new();
    for (table, geometry_column) in tables {
        match read_layer(&db, &table, &geometry_column)? {
            Ok(layer) => layers.push(layer),
            Err(reason) => ignored_layers.push((table, reason)),
        }
    }
    Ok(EditsFile {
        source,
        layers,
        ignored_layers,
    })
}

fn parse_original(
    kind: OsmType,
    id: i64,
    tags: Option<String>,
    geometry: Option<&[u8]>,
    node_refs: Option<String>,
) -> Result<Original, String> {
    let at = |e: String| format!("otc_original {} {id}: {e}", kind.name());
    Ok(Original {
        tags: tags
            .as_deref()
            .map(parse_tags)
            .transpose()
            .map_err(at)?
            .unwrap_or_default(),
        geometry: geometry
            .map(wkb::parse)
            .transpose()
            .map_err(at)?
            .and_then(|g| g.0),
        node_refs: node_refs
            .as_deref()
            .map(parse_refs)
            .transpose()
            .map_err(at)?,
    })
}

fn parse_refs(json: &str) -> Result<Vec<Vec<i64>>, String> {
    serde_json::from_str(json).map_err(|e| format!("node_refs: {e}"))
}

/// The WKB of a GeoPackage geometry blob.
fn blob_wkb(blob: &[u8]) -> &[u8] {
    if blob.len() < 8 || &blob[..2] != b"GP" {
        return blob;
    }
    let envelope = match (blob[3] >> 1) & 0b111 {
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        _ => 0,
    };
    blob.get(8 + envelope..).unwrap_or(&[])
}

/// A layer's candidate edits and deletes; `Ok(Err(reason))` for a table that
/// is not one `osm-layers` wrote.
fn read_layer(
    db: &Connection,
    table: &str,
    geometry_column: &str,
) -> Result<Result<Layer, String>, String> {
    let names: Vec<String> = db
        .prepare(&format!("SELECT * FROM {} LIMIT 0", quote(table)))
        .map_err(sql)?
        .column_names()
        .into_iter()
        .map(String::from)
        .collect();
    let find = |name: &str| names.iter().position(|n| n.eq_ignore_ascii_case(name));
    let (Some(id_index), Some(type_index)) = (find("osm_id"), find("osm_type")) else {
        return Ok(Err("it has no osm_id and osm_type columns".into()));
    };
    let Some(geometry_index) = find(geometry_column) else {
        return Ok(Err(format!(
            "it lacks its geometry column {geometry_column}"
        )));
    };
    let fid_index = find("fid");
    let tags_index = find("tags");
    let tag_columns: Vec<usize> = (0..names.len())
        .filter(|&i| {
            i != geometry_index && !RESERVED.iter().any(|r| names[i].eq_ignore_ascii_case(r))
        })
        .collect();
    // Each feature with its row, if any, and each tag column's original
    // value. SQLite indexes otc_original for the join on its own.
    let originals = tag_columns
        .iter()
        .map(|&i| {
            format!(
                ", json_extract(o.tags, '$.' || json_quote({}))",
                quote_literal(&names[i])
            )
        })
        .collect::<String>();
    let query = format!(
        "SELECT f.*, o.rowid, o.tags, o.geom, o.node_refs{originals} FROM {} f \
         LEFT JOIN otc_original o ON o.layer = ?1 AND o.osm_type = f.osm_type \
         AND o.osm_id = f.osm_id",
        quote(table)
    );
    let mut statement = db.prepare(&query).map_err(sql)?;
    let base = names.len();
    let mut candidates = Vec::new();
    let mut seen: HashSet<(OsmType, i64)> = HashSet::new();
    let mut rows = statement.query([table]).map_err(sql)?;
    let mut row_number = 0;
    while let Some(row) = rows.next().map_err(sql)? {
        row_number += 1;
        let value = |i: usize| row.get_ref(i).map_err(sql);
        let osm_id = match value(id_index)? {
            ValueRef::Integer(id) => Some(id),
            ValueRef::Real(id) if id.fract() == 0.0 => Some(id as i64),
            ValueRef::Text(id) => String::from_utf8_lossy(id).trim().parse().ok(),
            _ => None,
        };
        let osm_type = text(value(type_index)?);
        let kind = osm_type.as_deref().and_then(OsmType::parse);
        let found = !matches!(value(base)?, ValueRef::Null);
        let key = kind.zip(osm_id);
        let duplicate = key.is_some_and(|key| !seen.insert(key));
        if found && !duplicate {
            // Unchanged: the same tags text, tag columns and geometry bytes.
            let same_tags = match tags_index {
                Some(i) => match (value(i)?, value(base + 1)?) {
                    (ValueRef::Text(a), ValueRef::Text(b)) => a == b,
                    (ValueRef::Null, ValueRef::Null) => true,
                    _ => false,
                },
                None => true,
            };
            let mut same = same_tags;
            for (k, &i) in tag_columns.iter().enumerate() {
                if !same {
                    break;
                }
                same = text(value(i)?) == text(value(base + 4 + k)?);
            }
            if same {
                same = match (value(geometry_index)?, value(base + 2)?) {
                    (ValueRef::Blob(a), ValueRef::Blob(b)) => blob_wkb(a) == b,
                    _ => false,
                };
            }
            if same {
                continue;
            }
        }
        let fid = match fid_index.map(value).transpose()? {
            Some(ValueRef::Integer(fid)) => fid,
            _ => row_number,
        };
        let tags = tags_index.map(|i| value(i).map(text)).transpose()?;
        let columns = tag_columns
            .iter()
            .map(|&i| Ok((names[i].clone(), text(value(i)?))))
            .collect::<Result<Vec<_>, String>>()?;
        let geometry = match value(geometry_index)? {
            ValueRef::Blob(blob) => {
                gpkg_geometry(blob).map_err(|e| format!("layer {table}, feature {fid}: {e}"))?
            }
            _ => None,
        };
        let original = match (found && !duplicate, key) {
            (true, Some((kind, id))) => Some(parse_original(
                kind,
                id,
                text(value(base + 1)?),
                match value(base + 2)? {
                    ValueRef::Blob(blob) => Some(blob),
                    _ => None,
                },
                text(value(base + 3)?),
            )?),
            _ => None,
        };
        candidates.push(Candidate {
            feature: Feature {
                fid,
                osm_type,
                osm_id,
                tags,
                columns,
                geometry,
            },
            original,
            duplicate,
        });
    }
    // Rows without a feature.
    let mut deleted = Vec::new();
    let mut statement = db
        .prepare("SELECT osm_type, osm_id, node_refs FROM otc_original WHERE layer = ?1")
        .map_err(sql)?;
    let mut rows = statement.query([table]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        let kind: String = row.get(0).map_err(sql)?;
        let id: i64 = row.get(1).map_err(sql)?;
        let kind = OsmType::parse(&kind)
            .ok_or_else(|| format!("otc_original names an unknown osm_type '{kind}'"))?;
        if seen.contains(&(kind, id)) {
            continue;
        }
        let node_refs = text(row.get_ref(2).map_err(sql)?)
            .as_deref()
            .map(parse_refs)
            .transpose()?;
        deleted.push(Deleted {
            kind,
            id,
            node_refs,
        });
    }
    deleted.sort_by_key(|d| (d.kind, d.id));
    Ok(Ok(Layer {
        name: table.to_string(),
        candidates,
        deleted,
    }))
}

/// `text` as an SQL string literal.
fn quote_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The nodes the file's features were written with at the `wanted`
/// positions: way vertices and points.
pub(super) fn nodes_at(
    path: &Path,
    wanted: &HashSet<P>,
    found: &mut HashMap<P, i64>,
) -> Result<(), String> {
    if wanted.is_empty() {
        return Ok(());
    }
    let db = open(path)?;
    let mut statement = db
        .prepare(
            "SELECT osm_type, osm_id, geom, node_refs FROM otc_original \
             WHERE osm_type IN ('node', 'way')",
        )
        .map_err(sql)?;
    let mut rows = statement.query([]).map_err(sql)?;
    let mut add = |p: P, id: i64| {
        found
            .entry(p)
            .and_modify(|known| *known = (*known).min(id))
            .or_insert(id);
    };
    while let Some(row) = rows.next().map_err(sql)? {
        let ValueRef::Blob(blob) = row.get_ref(2).map_err(sql)? else {
            continue;
        };
        let Ok((Some(geometry), _)) = wkb::parse(blob) else {
            continue;
        };
        let lines = super::diff::Shape::of(&geometry).positions();
        if !lines.iter().flatten().any(|p| wanted.contains(p)) {
            continue;
        }
        let kind: String = row.get(0).map_err(sql)?;
        let id: i64 = row.get(1).map_err(sql)?;
        if kind == "node" {
            for p in lines.iter().flatten() {
                add(*p, id);
            }
            continue;
        }
        let Some(refs) = text(row.get_ref(3).map_err(sql)?) else {
            continue;
        };
        let refs = parse_refs(&refs)?;
        for (line, ids) in lines.iter().zip(&refs) {
            if line.len() == ids.len() {
                for (p, id) in line.iter().zip(ids) {
                    if wanted.contains(p) {
                        add(*p, *id);
                    }
                }
            }
        }
    }
    Ok(())
}

/// A value as tag text: `None` for NULL, blobs and empty or blank text.
fn text(value: ValueRef<'_>) -> Option<String> {
    let text = match value {
        ValueRef::Null | ValueRef::Blob(_) => return None,
        ValueRef::Integer(v) => v.to_string(),
        ValueRef::Real(v) => v.to_string(),
        ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned(),
    };
    (!text.trim().is_empty()).then_some(text)
}

/// A `tags` JSON object; values that are not strings are written as JSON,
/// and empty ones left out.
pub(super) fn parse_tags(json: &str) -> Result<BTreeMap<String, String>, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("tags is not JSON: {e}"))?;
    let serde_json::Value::Object(map) = value else {
        return Err("tags is not a JSON object".into());
    };
    Ok(map
        .into_iter()
        .filter_map(|(key, value)| {
            let value = match value {
                serde_json::Value::Null => return None,
                serde_json::Value::String(text) => text,
                other => other.to_string(),
            };
            (!key.trim().is_empty() && !value.trim().is_empty()).then_some((key, value))
        })
        .collect())
}
