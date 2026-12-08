//! GeoPackage 1.3 feature tables in EPSG:4326, with the R-tree spatial index
//! extension (`gpkg_rtree_index`).
//!
//! Everything is written in one transaction with SQLite's journal off, as
//! the file is new and only moved into place once complete. The index rows
//! are written with the features; its triggers, which call the `ST_*`
//! functions GeoPackage readers such as GDAL provide, are created last so
//! that keeping the index up to date is left to whoever edits the file.
use super::{LayerSpec, Value, wkb};
use geo_types::Geometry;
use rusqlite::{Connection, params_from_iter, types::ToSqlOutput, types::ValueRef};
use std::path::Path;

/// `GPKG` in ASCII, the `application_id` of a GeoPackage.
const APPLICATION_ID: i32 = 0x4750_4B47;
/// GeoPackage 1.3.0.
const USER_VERSION: i32 = 10300;
const SRS_ID: i32 = 4326;
const WGS84_WKT: &str = r#"GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563,AUTHORITY["EPSG","7030"]],AUTHORITY["EPSG","6326"]],PRIMEM["Greenwich",0,AUTHORITY["EPSG","8901"]],UNIT["degree",0.0174532925199433,AUTHORITY["EPSG","9122"]],AXIS["Latitude",NORTH],AXIS["Longitude",EAST],AUTHORITY["EPSG","4326"]]"#;

const SCHEMA: &str = r#"
CREATE TABLE gpkg_spatial_ref_sys (
  srs_name TEXT NOT NULL,
  srs_id INTEGER PRIMARY KEY,
  organization TEXT NOT NULL,
  organization_coordsys_id INTEGER NOT NULL,
  definition TEXT NOT NULL,
  description TEXT
);
CREATE TABLE gpkg_contents (
  table_name TEXT NOT NULL PRIMARY KEY,
  data_type TEXT NOT NULL,
  identifier TEXT UNIQUE,
  description TEXT DEFAULT '',
  last_change DATETIME NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
  min_x DOUBLE,
  min_y DOUBLE,
  max_x DOUBLE,
  max_y DOUBLE,
  srs_id INTEGER,
  CONSTRAINT fk_gc_r_srs_id FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id)
);
CREATE TABLE gpkg_geometry_columns (
  table_name TEXT NOT NULL,
  column_name TEXT NOT NULL,
  geometry_type_name TEXT NOT NULL,
  srs_id INTEGER NOT NULL,
  z TINYINT NOT NULL,
  m TINYINT NOT NULL,
  CONSTRAINT pk_geom_cols PRIMARY KEY (table_name, column_name),
  CONSTRAINT uk_gc_table_name UNIQUE (table_name),
  CONSTRAINT fk_gc_tn FOREIGN KEY (table_name) REFERENCES gpkg_contents(table_name),
  CONSTRAINT fk_gc_srs FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys (srs_id)
);
CREATE TABLE gpkg_ogr_contents (
  table_name TEXT NOT NULL PRIMARY KEY,
  feature_count INTEGER DEFAULT NULL
);
CREATE TABLE gpkg_extensions (
  table_name TEXT,
  column_name TEXT,
  extension_name TEXT NOT NULL,
  definition TEXT NOT NULL,
  scope TEXT NOT NULL,
  CONSTRAINT ge_tce UNIQUE (table_name, column_name, extension_name)
);
INSERT INTO gpkg_spatial_ref_sys VALUES
  ('Undefined cartesian SRS', -1, 'NONE', -1, 'undefined', 'undefined cartesian coordinate reference system'),
  ('Undefined geographic SRS', 0, 'NONE', 0, 'undefined', 'undefined geographic coordinate reference system');
"#;

struct Table {
    insert: String,
    /// The R-tree's name, unquoted.
    rtree: String,
    /// `[min_x, max_x, min_y, max_y]` so far.
    extent: Option<[f64; 4]>,
    /// Each feature's R-tree entry, written by `finish`.
    index: Vec<(i64, [f32; 4])>,
}

/// `[min_x, max_x, min_y, max_y]` in single precision, as the R-tree keeps
/// it, rounded outwards so that it still holds the geometry.
fn outwards(e: [f64; 4]) -> [f32; 4] {
    let down = |v: f64| {
        let f = v as f32;
        if f64::from(f) > v { f.next_down() } else { f }
    };
    let up = |v: f64| {
        let f = v as f32;
        if f64::from(f) < v { f.next_up() } else { f }
    };
    [down(e[0]), up(e[1]), down(e[2]), up(e[3])]
}

/// An R-tree cell: a 64-bit ID and four 32-bit floats.
const CELL_BYTES: usize = 24;

/// An R-tree entry or cell: an ID (a feature's, or a child node's number)
/// and `[min_x, max_x, min_y, max_y]`.
type Cell = (i64, [f32; 4]);

/// A node to write: its number, its depth field, its cells and its parent's
/// number (none for the root).
type PackedNode = (i64, u16, Vec<Cell>, Option<i64>);

/// A packed R-tree over entries in order: full nodes of consecutive
/// entries, then of consecutive nodes, up to one root.
struct PackedRtree<'a> {
    entries: &'a [(i64, [f32; 4])],
    per_node: usize,
    /// Each level's node boxes, leaves first; the last level is the root.
    levels: Vec<Vec<[f32; 4]>>,
}

impl<'a> PackedRtree<'a> {
    fn new(entries: &'a [(i64, [f32; 4])], per_node: usize) -> Self {
        let union = |boxes: &[[f32; 4]]| {
            boxes.iter().fold(
                [
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                ],
                |a, b| {
                    [
                        a[0].min(b[0]),
                        a[1].max(b[1]),
                        a[2].min(b[2]),
                        a[3].max(b[3]),
                    ]
                },
            )
        };
        let boxes = entries.iter().map(|(_, e)| *e).collect::<Vec<_>>();
        let mut levels = vec![boxes.chunks(per_node).map(union).collect::<Vec<_>>()];
        while levels.last().expect("one level").len() > 1 {
            let next = levels
                .last()
                .expect("one level")
                .chunks(per_node)
                .map(union)
                .collect();
            levels.push(next);
        }
        Self {
            entries,
            per_node,
            levels,
        }
    }

    /// The node number of the first node of each level: the root is 1,
    /// then each level down follows the one above.
    fn first_numbers(&self) -> Vec<i64> {
        let mut first = vec![0; self.levels.len()];
        let mut next = 1;
        for level in (0..self.levels.len()).rev() {
            first[level] = next;
            next += self.levels[level].len() as i64;
        }
        first
    }

    /// Every node: its number, its depth field (the tree's depth in the
    /// root, else 0), its cells and its parent's number.
    fn nodes(&self) -> impl Iterator<Item = PackedNode> + '_ {
        let first = self.first_numbers();
        let top = self.levels.len() - 1;
        (0..self.levels.len()).rev().flat_map(move |level| {
            let first = first.clone();
            (0..self.levels[level].len()).map(move |index| {
                let range = index * self.per_node..((index + 1) * self.per_node);
                let cells = if level == 0 {
                    self.entries[range.start..range.end.min(self.entries.len())].to_vec()
                } else {
                    let below = &self.levels[level - 1];
                    (range.start..range.end.min(below.len()))
                        .map(|child| (first[level - 1] + child as i64, below[child]))
                        .collect()
                };
                let depth = if level == top { top as u16 } else { 0 };
                let parent =
                    (level < top).then(|| first[level + 1] + (index / self.per_node) as i64);
                (first[level] + index as i64, depth, cells, parent)
            })
        })
    }

    /// Each entry's ID and the number of the leaf holding it.
    fn leaf_of(&self, entries: &[(i64, [f32; 4])]) -> Vec<(i64, i64)> {
        let first = self.first_numbers()[0];
        entries
            .iter()
            .enumerate()
            .map(|(i, (id, _))| (*id, first + (i / self.per_node) as i64))
            .collect()
    }
}

/// The position of `(x, y)` along a Hilbert curve through a 2^16 grid.
fn hilbert(mut x: u32, mut y: u32) -> u64 {
    let mut d = 0u64;
    let mut s = 1u32 << 15;
    while s > 0 {
        let rx = u32::from(x & s > 0);
        let ry = u32::from(y & s > 0);
        d += u64::from(s) * u64::from(s) * u64::from((3 * rx) ^ ry);
        if ry == 0 {
            if rx == 1 {
                x = 0xFFFF - x;
                y = 0xFFFF - y;
            }
            std::mem::swap(&mut x, &mut y);
        }
        s >>= 1;
    }
    d
}

pub(super) struct GpkgWriter {
    db: Connection,
    tables: Vec<Table>,
    /// The plain tables' insert statements.
    plain: Vec<String>,
    names: Vec<String>,
    blob: Vec<u8>,
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

impl GpkgWriter {
    pub(super) fn create(path: &Path, layers: &[LayerSpec]) -> Result<Self, String> {
        let db = Connection::open(path).map_err(|e| e.to_string())?;
        db.execute_batch(&format!(
            "PRAGMA application_id = {APPLICATION_ID};
             PRAGMA user_version = {USER_VERSION};
             PRAGMA journal_mode = OFF;
             PRAGMA synchronous = OFF;
             PRAGMA locking_mode = EXCLUSIVE;
             PRAGMA cache_size = -65536;
             BEGIN;
             {SCHEMA}"
        ))
        .map_err(|e| e.to_string())?;
        db.execute(
            "INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84 geodetic', ?1, 'EPSG', ?1, ?2, \
             'longitude/latitude coordinates in decimal degrees on the WGS 84 spheroid')",
            rusqlite::params![SRS_ID, WGS84_WKT],
        )
        .map_err(|e| e.to_string())?;
        let mut tables = Vec::new();
        for layer in layers {
            let table = quote(&layer.name);
            let rtree = quote(&format!("rtree_{}_geom", layer.name));
            let mut columns = format!(
                "fid INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, geom {}",
                layer.geometry_type.gpkg_name()
            );
            for column in &layer.columns {
                columns.push_str(&format!(", {} {}", quote(&column.name), column.kind.sql()));
            }
            db.execute_batch(&format!(
                "CREATE TABLE {table} ({columns});
                 CREATE VIRTUAL TABLE {rtree} USING rtree(id, minx, maxx, miny, maxy);"
            ))
            .map_err(|e| e.to_string())?;
            db.execute(
                "INSERT INTO gpkg_contents (table_name, data_type, identifier, srs_id) \
                 VALUES (?1, 'features', ?1, ?2)",
                rusqlite::params![layer.name, SRS_ID],
            )
            .map_err(|e| e.to_string())?;
            // GDAL's feature count, left NULL (unknown) for GDAL to count.
            db.execute(
                "INSERT INTO gpkg_ogr_contents (table_name) VALUES (?1)",
                rusqlite::params![layer.name],
            )
            .map_err(|e| e.to_string())?;
            db.execute(
                "INSERT INTO gpkg_geometry_columns VALUES (?1, 'geom', ?2, ?3, 0, 0)",
                rusqlite::params![layer.name, layer.geometry_type.gpkg_name(), SRS_ID],
            )
            .map_err(|e| e.to_string())?;
            db.execute(
                "INSERT INTO gpkg_extensions VALUES (?1, 'geom', 'gpkg_rtree_index', \
                 'http://www.geopackage.org/spec120/#extension_rtree', 'write-only')",
                rusqlite::params![layer.name],
            )
            .map_err(|e| e.to_string())?;
            let placeholders = (0..layer.columns.len() + 1)
                .map(|i| format!("?{}", i + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let names = std::iter::once("geom".to_string())
                .chain(layer.columns.iter().map(|c| quote(&c.name)))
                .collect::<Vec<_>>()
                .join(", ");
            tables.push(Table {
                insert: format!("INSERT INTO {table} ({names}) VALUES ({placeholders})"),
                rtree: format!("rtree_{}_geom", layer.name),
                extent: None,
                index: Vec::new(),
            });
        }
        Ok(Self {
            db,
            tables,
            plain: Vec::new(),
            names: layers.iter().map(|l| l.name.clone()).collect(),
            blob: Vec::new(),
        })
    }

    pub(super) fn add_table(
        &mut self,
        name: &str,
        columns: &[super::Column],
        primary_key: Option<&str>,
    ) -> Result<(), String> {
        let definitions = columns
            .iter()
            .map(|c| {
                let key = if Some(c.name.as_str()) == primary_key {
                    " PRIMARY KEY"
                } else {
                    ""
                };
                format!("{} {}{key}", quote(&c.name), c.kind.sql())
            })
            .collect::<Vec<_>>()
            .join(", ");
        self.db
            .execute_batch(&format!("CREATE TABLE {} ({definitions});", quote(name)))
            .map_err(|e| e.to_string())?;
        let names = columns
            .iter()
            .map(|c| quote(&c.name))
            .collect::<Vec<_>>()
            .join(", ");
        let placeholders = (1..=columns.len())
            .map(|i| format!("?{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        self.plain.push(format!(
            "INSERT INTO {} ({names}) VALUES ({placeholders})",
            quote(name)
        ));
        Ok(())
    }

    pub(super) fn register_table(&mut self, name: &str, description: &str) -> Result<(), String> {
        self.db
            .execute(
                "INSERT INTO gpkg_contents (table_name, data_type, identifier, description) \
                 VALUES (?1, 'attributes', ?1, ?2)",
                rusqlite::params![name, description],
            )
            .map_err(|e| e.to_string())?;
        self.db
            .execute(
                "INSERT INTO gpkg_ogr_contents (table_name) VALUES (?1)",
                rusqlite::params![name],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) fn write_row(&mut self, table: usize, values: &[Value]) -> Result<(), String> {
        let mut insert = self
            .db
            .prepare_cached(&self.plain[table])
            .map_err(|e| e.to_string())?;
        insert
            .execute(params_from_iter(values.iter().map(Param::Value)))
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) fn write(
        &mut self,
        layer: usize,
        geometry: &Geometry<f64>,
        values: &[Value],
    ) -> Result<(), String> {
        let envelope = (!wkb::is_empty(geometry))
            .then(|| wkb::envelope(geometry))
            .flatten();
        self.blob.clear();
        geometry_blob(geometry, envelope, &mut self.blob);
        let table = &mut self.tables[layer];
        {
            let mut insert = self
                .db
                .prepare_cached(&table.insert)
                .map_err(|e| e.to_string())?;
            let params =
                std::iter::once(Param::Blob(&self.blob)).chain(values.iter().map(Param::Value));
            insert
                .execute(params_from_iter(params))
                .map_err(|e| e.to_string())?;
        }
        if let Some(e) = envelope {
            table.index.push((self.db.last_insert_rowid(), outwards(e)));
            table.extent = Some(match table.extent {
                None => e,
                Some(x) => [
                    x[0].min(e[0]),
                    x[1].max(e[1]),
                    x[2].min(e[2]),
                    x[3].max(e[3]),
                ],
            });
        }
        Ok(())
    }

    /// Fills a layer's R-tree. Inserting the entries one at a time would
    /// take SQLite as long as writing the features; instead they are packed
    /// in the order of a Hilbert curve through their centres into full
    /// nodes, level by level (a packed Hilbert R-tree), and the nodes written
    /// straight into the R-tree's tables in the R-tree module's format.
    fn fill_index(&self, table: &mut Table) -> Result<(), String> {
        let Some([min_x, max_x, min_y, max_y]) = table.extent else {
            return Ok(());
        };
        let scale = |value: f32, min: f64, max: f64| {
            let span = (max - min).max(f64::MIN_POSITIVE);
            (((f64::from(value) - min) / span).clamp(0.0, 1.0) * 65535.0) as u32
        };
        let mut entries = std::mem::take(&mut table.index);
        entries.sort_by_cached_key(|(_, e)| {
            hilbert(
                scale(e[0] / 2.0 + e[1] / 2.0, min_x, max_x),
                scale(e[2] / 2.0 + e[3] / 2.0, min_y, max_y),
            )
        });
        let rtree = &table.rtree;
        let sql = |e: rusqlite::Error| e.to_string();
        // The module sizes its nodes from the page size when it creates the
        // table and reads that size back from the root node.
        let node_size: i64 = self
            .db
            .query_row(
                &format!(
                    "SELECT length(data) FROM {} WHERE nodeno = 1",
                    quote(&format!("{rtree}_node"))
                ),
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        let node_size = usize::try_from(node_size).map_err(|e| e.to_string())?;
        let packed = PackedRtree::new(&entries, (node_size - 4) / CELL_BYTES);
        self.db
            .execute(
                &format!("DELETE FROM {}", quote(&format!("{rtree}_node"))),
                [],
            )
            .map_err(sql)?;
        let mut node = self
            .db
            .prepare(&format!(
                "INSERT INTO {} VALUES (?1, ?2)",
                quote(&format!("{rtree}_node"))
            ))
            .map_err(sql)?;
        let mut parent = self
            .db
            .prepare(&format!(
                "INSERT INTO {} VALUES (?1, ?2)",
                quote(&format!("{rtree}_parent"))
            ))
            .map_err(sql)?;
        let mut blob = Vec::with_capacity(node_size);
        for (number, depth, cells, up) in packed.nodes() {
            blob.clear();
            blob.extend_from_slice(&depth.to_be_bytes());
            blob.extend_from_slice(&(cells.len() as u16).to_be_bytes());
            for (id, e) in cells {
                blob.extend_from_slice(&id.to_be_bytes());
                for value in e {
                    blob.extend_from_slice(&value.to_be_bytes());
                }
            }
            blob.resize(node_size, 0);
            node.execute(rusqlite::params![number, blob]).map_err(sql)?;
            if let Some(up) = up {
                parent.execute(rusqlite::params![number, up]).map_err(sql)?;
            }
        }
        let mut leaves = packed.leaf_of(&entries);
        leaves.sort_unstable();
        let mut rowid = self
            .db
            .prepare(&format!(
                "INSERT INTO {} VALUES (?1, ?2)",
                quote(&format!("{rtree}_rowid"))
            ))
            .map_err(sql)?;
        for (fid, leaf) in leaves {
            rowid.execute(rusqlite::params![fid, leaf]).map_err(sql)?;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> Result<(), String> {
        let mut tables = std::mem::take(&mut self.tables);
        for (table, name) in tables.iter_mut().zip(&self.names) {
            self.fill_index(table)?;
            if let Some([min_x, max_x, min_y, max_y]) = table.extent {
                self.db
                    .execute(
                        "UPDATE gpkg_contents SET min_x = ?1, min_y = ?2, max_x = ?3, max_y = ?4 \
                         WHERE table_name = ?5",
                        rusqlite::params![min_x, min_y, max_x, max_y, name],
                    )
                    .map_err(|e| e.to_string())?;
            }
            self.db
                .execute_batch(&rtree_triggers(name))
                .map_err(|e| e.to_string())?;
        }
        self.db
            .execute_batch("COMMIT;")
            .map_err(|e| e.to_string())?;
        self.db.close().map_err(|(_, error)| error.to_string())
    }
}

enum Param<'a> {
    Blob(&'a [u8]),
    Value(&'a Value),
}

impl rusqlite::ToSql for Param<'_> {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Param::Blob(bytes) => ValueRef::Blob(bytes),
            Param::Value(Value::Null) => ValueRef::Null,
            Param::Value(Value::Integer(v)) => ValueRef::Integer(*v),
            Param::Value(Value::Real(v)) => ValueRef::Real(*v),
            Param::Value(Value::Text(v)) => ValueRef::Text(v.as_bytes()),
            Param::Value(Value::Boolean(v)) => ValueRef::Integer(i64::from(*v)),
            Param::Value(Value::Blob(v)) => ValueRef::Blob(v),
        }))
    }
}

/// A GeoPackage geometry blob: the `GP` header (version 0, little endian,
/// the XY envelope when given, the empty flag), then the WKB.
pub(super) fn geometry_blob(
    geometry: &Geometry<f64>,
    envelope: Option<[f64; 4]>,
    out: &mut Vec<u8>,
) {
    let empty = wkb::is_empty(geometry);
    // A point's envelope is the point; GDAL leaves it out, as may we.
    let envelope = envelope.filter(|_| !matches!(geometry, Geometry::Point(_)));
    let mut flags = 1u8;
    if envelope.is_some() {
        flags |= 1 << 1;
    }
    if empty {
        flags |= 1 << 4;
    }
    out.extend_from_slice(&[b'G', b'P', 0, flags]);
    out.extend_from_slice(&SRS_ID.to_le_bytes());
    if let Some(envelope) = envelope {
        for value in envelope {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    wkb::write(geometry, out);
}

/// The six triggers of the R-tree extension (GeoPackage 1.3, F.3).
fn rtree_triggers(table: &str) -> String {
    let t = quote(table);
    let r = quote(&format!("rtree_{table}_geom"));
    let name = |suffix: &str| quote(&format!("rtree_{table}_geom_{suffix}"));
    let values =
        "(NEW.fid, ST_MinX(NEW.geom), ST_MaxX(NEW.geom), ST_MinY(NEW.geom), ST_MaxY(NEW.geom))";
    format!(
        "CREATE TRIGGER {insert} AFTER INSERT ON {t}
           WHEN (new.geom NOT NULL AND NOT ST_IsEmpty(NEW.geom))
         BEGIN INSERT OR REPLACE INTO {r} VALUES {values}; END;
         CREATE TRIGGER {update1} AFTER UPDATE OF geom ON {t}
           WHEN OLD.fid = NEW.fid AND (NEW.geom NOTNULL AND NOT ST_IsEmpty(NEW.geom))
         BEGIN INSERT OR REPLACE INTO {r} VALUES {values}; END;
         CREATE TRIGGER {update2} AFTER UPDATE OF geom ON {t}
           WHEN OLD.fid = NEW.fid AND (NEW.geom ISNULL OR ST_IsEmpty(NEW.geom))
         BEGIN DELETE FROM {r} WHERE id = OLD.fid; END;
         CREATE TRIGGER {update3} AFTER UPDATE ON {t}
           WHEN OLD.fid != NEW.fid AND (NEW.geom NOTNULL AND NOT ST_IsEmpty(NEW.geom))
         BEGIN DELETE FROM {r} WHERE id = OLD.fid; INSERT OR REPLACE INTO {r} VALUES {values}; END;
         CREATE TRIGGER {update4} AFTER UPDATE ON {t}
           WHEN OLD.fid != NEW.fid AND (NEW.geom ISNULL OR ST_IsEmpty(NEW.geom))
         BEGIN DELETE FROM {r} WHERE id IN (OLD.fid, NEW.fid); END;
         CREATE TRIGGER {delete} AFTER DELETE ON {t}
           WHEN old.geom NOT NULL
         BEGIN DELETE FROM {r} WHERE id = OLD.fid; END;",
        insert = name("insert"),
        update1 = name("update1"),
        update2 = name("update2"),
        update3 = name("update3"),
        update4 = name("update4"),
        delete = name("delete"),
    )
}
