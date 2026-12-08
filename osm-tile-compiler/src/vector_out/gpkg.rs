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
    insert_rtree: String,
    /// `[min_x, max_x, min_y, max_y]` so far.
    extent: Option<[f64; 4]>,
}

pub(super) struct GpkgWriter {
    db: Connection,
    tables: Vec<Table>,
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
                insert_rtree: format!("INSERT INTO {rtree} VALUES (?1, ?2, ?3, ?4, ?5)"),
                extent: None,
            });
        }
        Ok(Self {
            db,
            tables,
            names: layers.iter().map(|l| l.name.clone()).collect(),
            blob: Vec::new(),
        })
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
            let fid = self.db.last_insert_rowid();
            let mut insert = self
                .db
                .prepare_cached(&table.insert_rtree)
                .map_err(|e| e.to_string())?;
            // The index is single precision; SQLite rounds its bounds outwards.
            insert
                .execute(rusqlite::params![fid, e[0], e[1], e[2], e[3]])
                .map_err(|e| e.to_string())?;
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

    pub(super) fn finish(self) -> Result<(), String> {
        for (table, name) in self.tables.iter().zip(&self.names) {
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
