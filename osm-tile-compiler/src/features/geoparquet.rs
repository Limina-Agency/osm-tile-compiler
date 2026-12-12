//! A compile's features as GeoParquet: one file per layer, written from what
//! the profile makes before any tile is cut (`BasemapRequest::features`).
//!
//! The workers render in parallel and do not know a layer's attributes
//! before its last feature, so each worker first spills the features it
//! renders to a file per layer in the scratch directory, noting each
//! attribute's type. Once the read stage is done, every layer's spills are
//! merged in source order into one GeoParquet file with a column per
//! attribute.

use super::wkb::{geometry_type_name, write_wkb};
use super::{FeatureExport, FeatureExportReport, LayerExportReport};
use crate::PropertyValue;
use geo::BoundingRect;
use geo_types::Geometry;
use parquet::basic::{
    Compression, IntType, LogicalType, Repetition, Type as PhysicalType, ZstdLevel,
};
use parquet::data_type::{BoolType, ByteArray, ByteArrayType, DoubleType, Int32Type, Int64Type};
use parquet::file::metadata::KeyValue;
use parquet::file::properties::WriterProperties;
use parquet::file::writer::SerializedFileWriter;
use parquet::schema::types::Type;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The GeoParquet version written.
pub const GEOPARQUET_VERSION: &str = "1.1.0";
/// Rows per row group: small enough for readers to skip most of a file by
/// its `bbox` column's statistics.
const ROW_GROUP: usize = 65_536;
/// The columns every file has; an attribute with one of these names gets a
/// `_` appended.
const FIXED: [&str; 5] = ["id", "min_zoom", "max_zoom", "geometry", "bbox"];

/// An attribute column's type: the narrowest that holds every value seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Bool,
    Int,
    Float,
    String,
}

impl Kind {
    fn of(value: &PropertyValue) -> Self {
        match value {
            PropertyValue::Bool(_) => Self::Bool,
            PropertyValue::Int(_) => Self::Int,
            PropertyValue::Float(_) => Self::Float,
            PropertyValue::String(_) => Self::String,
        }
    }

    fn merge(self, other: Self) -> Self {
        match (self, other) {
            (a, b) if a == b => a,
            (Self::Int, Self::Float) | (Self::Float, Self::Int) => Self::Float,
            _ => Self::String,
        }
    }
}

/// A feature as the profile made it, ready to spill.
pub(crate) struct ExportFeature<'a> {
    pub layer: &'a str,
    pub id: Option<u64>,
    pub min_zoom: u8,
    pub max_zoom: u8,
    pub geometry: &'a Geometry<f64>,
    pub properties: Vec<(&'a str, PropertyValue)>,
}

/// The value of an OpenMapTiles attribute as a column takes it; None for
/// what no column holds (nulls, lists).
pub(crate) fn property(value: &serde_json::Value) -> Option<PropertyValue> {
    match value {
        serde_json::Value::Bool(v) => Some(PropertyValue::Bool(*v)),
        serde_json::Value::Number(n) => Some(match n.as_i64() {
            Some(v) => PropertyValue::Int(v),
            None => PropertyValue::Float(n.as_f64()?),
        }),
        serde_json::Value::String(v) => Some(PropertyValue::String(v.clone())),
        serde_json::Value::Null => None,
        other => Some(PropertyValue::String(other.to_string())),
    }
}

struct LayerSpill {
    /// The file being written: the last run.
    path: PathBuf,
    out: zstd::stream::write::Encoder<'static, BufWriter<File>>,
    /// The runs written before it.
    runs: Vec<PathBuf>,
    columns: Vec<(String, Kind)>,
    index: HashMap<String, u16>,
    features: u64,
    types: BTreeSet<&'static str>,
    bounds: [f64; 4],
    /// The sequence of the last feature spilled.
    last: (u64, u32),
}

/// One worker's spilled features, a file per layer.
pub(crate) struct Spill {
    directory: PathBuf,
    worker: usize,
    layers: HashMap<String, LayerSpill>,
    scratch: Vec<u8>,
}

/// A layer's spill once its worker is done.
#[derive(Debug)]
pub(crate) struct LayerFile {
    /// The spill's runs, each in source order.
    runs: Vec<PathBuf>,
    columns: Vec<(String, Kind)>,
    features: u64,
    types: BTreeSet<&'static str>,
    bounds: [f64; 4],
}

/// A worker's spills once it is done, by layer.
pub(crate) type Spilled = HashMap<String, LayerFile>;

fn io(path: &Path) -> impl Fn(std::io::Error) -> String + '_ {
    move |e| format!("Failed to write {}: {e}", path.display())
}

impl Spill {
    pub(crate) fn new(directory: PathBuf, worker: usize) -> Self {
        Self {
            directory,
            worker,
            layers: HashMap::new(),
            scratch: Vec::new(),
        }
    }

    /// Spills `feature`, the `seq`th of the compile in source order.
    pub(crate) fn add(&mut self, seq: (u64, u32), feature: ExportFeature) -> Result<(), String> {
        let Some(rect) = feature.geometry.bounding_rect() else {
            return Ok(());
        };
        if !self.layers.contains_key(feature.layer) {
            std::fs::create_dir_all(&self.directory).map_err(io(&self.directory))?;
            let (path, out) = self.run(feature.layer, 0)?;
            self.layers.insert(
                feature.layer.to_string(),
                LayerSpill {
                    path,
                    out,
                    runs: Vec::new(),
                    columns: Vec::new(),
                    index: HashMap::new(),
                    features: 0,
                    types: BTreeSet::new(),
                    bounds: [
                        f64::INFINITY,
                        f64::INFINITY,
                        f64::NEG_INFINITY,
                        f64::NEG_INFINITY,
                    ],
                    last: seq,
                },
            );
        }
        // A worker mostly meets features in source order, but not always (a
        // later job can hold earlier sources), so a feature that comes before
        // the last one starts a new run: the merge needs each run in order.
        if seq < self.layers[feature.layer].last {
            let number = self.layers[feature.layer].runs.len() + 1;
            let (path, out) = self.run(feature.layer, number)?;
            let layer = self.layers.get_mut(feature.layer).expect("present");
            let done = std::mem::replace(&mut layer.out, out);
            let mut file = done.finish().map_err(io(&layer.path))?;
            file.flush().map_err(io(&layer.path))?;
            let done = std::mem::replace(&mut layer.path, path);
            layer.runs.push(done);
        }
        let layer = self.layers.get_mut(feature.layer).expect("inserted above");
        layer.last = seq;
        let bbox = [rect.min().x, rect.min().y, rect.max().x, rect.max().y];
        layer.bounds = [
            layer.bounds[0].min(bbox[0]),
            layer.bounds[1].min(bbox[1]),
            layer.bounds[2].max(bbox[2]),
            layer.bounds[3].max(bbox[3]),
        ];
        layer.types.insert(geometry_type_name(feature.geometry));
        layer.features += 1;
        let buf = &mut self.scratch;
        buf.clear();
        buf.extend_from_slice(&seq.0.to_le_bytes());
        buf.extend_from_slice(&seq.1.to_le_bytes());
        match feature.id {
            Some(id) => {
                buf.push(1);
                buf.extend_from_slice(&id.to_le_bytes());
            }
            None => buf.push(0),
        }
        buf.push(feature.min_zoom);
        buf.push(feature.max_zoom);
        for v in bbox {
            buf.extend_from_slice(&v.to_le_bytes());
        }
        let start = buf.len();
        buf.extend_from_slice(&[0; 4]);
        write_wkb(feature.geometry, buf);
        let length = (buf.len() - start - 4) as u32;
        buf[start..start + 4].copy_from_slice(&length.to_le_bytes());
        buf.extend_from_slice(&(feature.properties.len() as u16).to_le_bytes());
        for (key, value) in &feature.properties {
            let column = match layer.index.get(*key) {
                Some(&column) => {
                    let kind = &mut layer.columns[usize::from(column)].1;
                    *kind = kind.merge(Kind::of(value));
                    column
                }
                None => {
                    let column = u16::try_from(layer.columns.len())
                        .map_err(|_| format!("layer {} has too many attributes", feature.layer))?;
                    layer.columns.push((key.to_string(), Kind::of(value)));
                    layer.index.insert(key.to_string(), column);
                    column
                }
            };
            buf.extend_from_slice(&column.to_le_bytes());
            match value {
                PropertyValue::Bool(v) => {
                    buf.push(0);
                    buf.push(u8::from(*v));
                }
                PropertyValue::Int(v) => {
                    buf.push(1);
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                PropertyValue::Float(v) => {
                    buf.push(2);
                    buf.extend_from_slice(&v.to_le_bytes());
                }
                PropertyValue::String(v) => {
                    buf.push(3);
                    buf.extend_from_slice(&(v.len() as u32).to_le_bytes());
                    buf.extend_from_slice(v.as_bytes());
                }
            }
        }
        layer.out.write_all(buf).map_err(io(&layer.path))
    }

    /// A new run file for `layer`.
    fn run(
        &self,
        layer: &str,
        number: usize,
    ) -> Result<
        (
            PathBuf,
            zstd::stream::write::Encoder<'static, BufWriter<File>>,
        ),
        String,
    > {
        let path = self.directory.join(format!(
            "{}-{}-{number}.spill",
            file_stem(layer),
            self.worker
        ));
        let file = File::create(&path).map_err(io(&path))?;
        let out = zstd::stream::write::Encoder::new(BufWriter::new(file), 1).map_err(io(&path))?;
        Ok((path, out))
    }

    /// Closes the spill files.
    pub(crate) fn finish(self) -> Result<Spilled, String> {
        let mut done = HashMap::new();
        for (name, mut layer) in self.layers {
            let mut file = layer.out.finish().map_err(io(&layer.path))?;
            file.flush().map_err(io(&layer.path))?;
            layer.runs.push(layer.path);
            done.insert(
                name,
                LayerFile {
                    runs: layer.runs,
                    columns: layer.columns,
                    features: layer.features,
                    types: layer.types,
                    bounds: layer.bounds,
                },
            );
        }
        Ok(done)
    }
}

/// A layer's name made safe as a file name.
fn file_stem(layer: &str) -> String {
    let stem: String = layer
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if stem.is_empty() { "_".into() } else { stem }
}

/// One spilled feature read back.
struct Row {
    seq: (u64, u32),
    id: Option<u64>,
    min_zoom: u8,
    max_zoom: u8,
    bbox: [f64; 4],
    wkb: Vec<u8>,
    /// (column in the spill's own list, value).
    properties: Vec<(u16, PropertyValue)>,
}

struct SpillReader {
    input: zstd::stream::read::Decoder<'static, BufReader<File>>,
    path: PathBuf,
    /// The spill's columns in the file's columns.
    columns: Vec<usize>,
}

impl SpillReader {
    fn next(&mut self) -> Result<Option<Row>, String> {
        let failed = |e: std::io::Error| format!("Failed to read {}: {e}", self.path.display());
        let mut first = [0u8; 8];
        match self.input.read_exact(&mut first) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(failed(e)),
        }
        let input = &mut self.input;
        let mut take = |n: usize| -> Result<Vec<u8>, String> {
            let mut bytes = vec![0; n];
            input.read_exact(&mut bytes).map_err(failed)?;
            Ok(bytes)
        };
        let u32_at = |b: &[u8]| u32::from_le_bytes(b[..4].try_into().expect("4 bytes"));
        let u64_at = |b: &[u8]| u64::from_le_bytes(b[..8].try_into().expect("8 bytes"));
        let source = u64::from_le_bytes(first);
        let feature = u32_at(&take(4)?);
        let id = match take(1)?[0] {
            1 => Some(u64_at(&take(8)?)),
            _ => None,
        };
        let zooms = take(2)?;
        let b = take(32)?;
        let bbox = [0, 8, 16, 24].map(|i| f64::from_le_bytes(b[i..i + 8].try_into().expect("8")));
        let length = u32_at(&take(4)?) as usize;
        let wkb = take(length)?;
        let count = u16::from_le_bytes(take(2)?[..2].try_into().expect("2"));
        let mut properties = Vec::with_capacity(usize::from(count));
        for _ in 0..count {
            let head = take(3)?;
            let column = u16::from_le_bytes([head[0], head[1]]);
            let value = match head[2] {
                0 => PropertyValue::Bool(take(1)?[0] != 0),
                1 => PropertyValue::Int(u64_at(&take(8)?) as i64),
                2 => PropertyValue::Float(f64::from_bits(u64_at(&take(8)?))),
                _ => {
                    let length = u32_at(&take(4)?) as usize;
                    PropertyValue::String(
                        String::from_utf8(take(length)?)
                            .map_err(|e| format!("{}: {e}", self.path.display()))?,
                    )
                }
            };
            properties.push((column, value));
        }
        Ok(Some(Row {
            seq: (source, feature),
            id,
            min_zoom: zooms[0],
            max_zoom: zooms[1],
            bbox,
            wkb,
            properties,
        }))
    }
}

/// Writes every layer the workers spilled as GeoParquet into
/// `export.partial()`, for [`super::persist`] to move into place once the
/// compile is done. The spills are removed as they are read.
pub(crate) fn write(
    export: &FeatureExport,
    spills: Vec<Spilled>,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<FeatureExportReport, String> {
    let partial = export.partial();
    if partial.exists() {
        std::fs::remove_dir_all(&partial).map_err(io(&partial))?;
    }
    std::fs::create_dir_all(&partial).map_err(io(&partial))?;
    let mut by_layer: BTreeMap<String, Vec<LayerFile>> = BTreeMap::new();
    for spilled in spills {
        for (layer, file) in spilled {
            by_layer.entry(layer).or_default().push(file);
        }
    }
    let mut report = FeatureExportReport {
        directory: export.directory.clone(),
        layers: Vec::new(),
        features: 0,
        bytes: 0,
    };
    let mut stems = BTreeSet::new();
    for (layer, files) in by_layer {
        check()?;
        let mut stem = file_stem(&layer);
        while !stems.insert(stem.clone()) {
            stem.push('_');
        }
        let path = partial.join(format!("{stem}.parquet"));
        let mut written = write_layer(&layer, files, &path, check)?;
        written.file = export.directory.join(format!("{stem}.parquet"));
        report.features += written.features;
        report.bytes += written.bytes;
        report.layers.push(written);
    }
    Ok(report)
}

fn write_layer(
    layer: &str,
    files: Vec<LayerFile>,
    path: &Path,
    check: &dyn Fn() -> Result<(), String>,
) -> Result<LayerExportReport, String> {
    // The file's attribute columns, by name, with the type that holds every
    // worker's values.
    let mut kinds: BTreeMap<&str, Kind> = BTreeMap::new();
    for file in &files {
        for (name, kind) in &file.columns {
            kinds
                .entry(name.as_str())
                .and_modify(|k| *k = k.merge(*kind))
                .or_insert(*kind);
        }
    }
    let names: Vec<&str> = kinds.keys().copied().collect();
    let mut column_names: Vec<String> = Vec::new();
    for name in &names {
        let mut column = name.to_string();
        while FIXED.contains(&column.as_str()) || column_names.contains(&column) {
            column.push('_');
        }
        column_names.push(column);
    }
    let column_kinds: Vec<Kind> = names.iter().map(|n| kinds[n]).collect();
    let types: BTreeSet<&str> = files.iter().flat_map(|f| f.types.iter().copied()).collect();
    let mut bounds = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for file in &files {
        bounds = [
            bounds[0].min(file.bounds[0]),
            bounds[1].min(file.bounds[1]),
            bounds[2].max(file.bounds[2]),
            bounds[3].max(file.bounds[3]),
        ];
    }
    let features: u64 = files.iter().map(|f| f.features).sum();

    let schema = schema(&column_names, &column_kinds).map_err(|e| e.to_string())?;
    let geo = serde_json::json!({
        "version": GEOPARQUET_VERSION,
        "primary_column": "geometry",
        "columns": {
            "geometry": {
                "encoding": "WKB",
                "geometry_types": types,
                "bbox": bounds,
                "covering": {
                    "bbox": {
                        "xmin": ["bbox", "xmin"],
                        "ymin": ["bbox", "ymin"],
                        "xmax": ["bbox", "xmax"],
                        "ymax": ["bbox", "ymax"],
                    }
                }
            }
        }
    });
    let properties = WriterProperties::builder()
        .set_compression(Compression::ZSTD(
            ZstdLevel::try_new(3).map_err(|e| e.to_string())?,
        ))
        .set_key_value_metadata(Some(vec![
            KeyValue::new("geo".to_string(), geo.to_string()),
            KeyValue::new(
                "generator".to_string(),
                format!("osm-tile-compiler {}", env!("CARGO_PKG_VERSION")),
            ),
        ]))
        .set_created_by(format!("osm-tile-compiler {}", env!("CARGO_PKG_VERSION")))
        .build();
    let file = File::create(path).map_err(io(path))?;
    let mut writer =
        SerializedFileWriter::new(BufWriter::new(file), Arc::new(schema), Arc::new(properties))
            .map_err(|e| format!("Failed to write {}: {e}", path.display()))?;

    let mut readers = Vec::with_capacity(files.len());
    for file in &files {
        let columns: Vec<usize> = file
            .columns
            .iter()
            .map(|(name, _)| {
                names
                    .binary_search(&name.as_str())
                    .expect("a column of the file")
            })
            .collect();
        for run in &file.runs {
            let input =
                File::open(run).map_err(|e| format!("Failed to read {}: {e}", run.display()))?;
            let input = zstd::stream::read::Decoder::new(input)
                .map_err(|e| format!("Failed to read {}: {e}", run.display()))?;
            readers.push(SpillReader {
                input,
                path: run.clone(),
                columns: columns.clone(),
            });
        }
    }
    // Merge the workers' runs by source order; each is in that order.
    let mut heads: Vec<Option<Row>> = Vec::with_capacity(readers.len());
    let mut heap = BinaryHeap::new();
    for (i, reader) in readers.iter_mut().enumerate() {
        let row = reader.next()?;
        if let Some(row) = &row {
            heap.push(Reverse((row.seq, i)));
        }
        heads.push(row);
    }
    let mut group: Vec<(Row, usize)> = Vec::with_capacity(ROW_GROUP);
    let failed =
        |e: parquet::errors::ParquetError| format!("Failed to write {}: {e}", path.display());
    while let Some(Reverse((_, i))) = heap.pop() {
        let row = heads[i].take().expect("a row for each heap entry");
        let next = readers[i].next()?;
        if let Some(next) = &next {
            heap.push(Reverse((next.seq, i)));
        }
        heads[i] = next;
        group.push((row, i));
        if group.len() == ROW_GROUP {
            check()?;
            write_group(&mut writer, &group, &readers, &column_kinds).map_err(failed)?;
            group.clear();
        }
    }
    if !group.is_empty() {
        write_group(&mut writer, &group, &readers, &column_kinds).map_err(failed)?;
    }
    writer.close().map_err(failed)?;
    for run in files.iter().flat_map(|f| &f.runs) {
        let _ = std::fs::remove_file(run);
    }
    let bytes = std::fs::metadata(path).map_err(io(path))?.len();
    Ok(LayerExportReport {
        layer: layer.to_string(),
        file: path.to_path_buf(),
        features,
        geometry_types: types.iter().map(|t| t.to_string()).collect(),
        columns: column_names,
        bounds,
        bytes,
    })
}

fn schema(names: &[String], kinds: &[Kind]) -> parquet::errors::Result<Type> {
    let primitive = |name: &str, physical, repetition, logical: Option<LogicalType>| {
        Type::primitive_type_builder(name, physical)
            .with_repetition(repetition)
            .with_logical_type(logical)
            .build()
            .map(Arc::new)
    };
    let mut fields = vec![
        primitive(
            "id",
            PhysicalType::INT64,
            Repetition::OPTIONAL,
            Some(LogicalType::Integer(IntType {
                bit_width: 64,
                is_signed: false,
            })),
        )?,
        primitive(
            "min_zoom",
            PhysicalType::INT32,
            Repetition::REQUIRED,
            Some(LogicalType::Integer(IntType {
                bit_width: 8,
                is_signed: false,
            })),
        )?,
        primitive(
            "max_zoom",
            PhysicalType::INT32,
            Repetition::REQUIRED,
            Some(LogicalType::Integer(IntType {
                bit_width: 8,
                is_signed: false,
            })),
        )?,
        primitive(
            "geometry",
            PhysicalType::BYTE_ARRAY,
            Repetition::REQUIRED,
            None,
        )?,
    ];
    let corners = ["xmin", "ymin", "xmax", "ymax"]
        .into_iter()
        .map(|name| primitive(name, PhysicalType::DOUBLE, Repetition::REQUIRED, None))
        .collect::<parquet::errors::Result<Vec<_>>>()?;
    fields.push(Arc::new(
        Type::group_type_builder("bbox")
            .with_repetition(Repetition::REQUIRED)
            .with_fields(corners)
            .build()?,
    ));
    for (name, kind) in names.iter().zip(kinds) {
        let (physical, logical) = match kind {
            Kind::Bool => (PhysicalType::BOOLEAN, None),
            Kind::Int => (PhysicalType::INT64, None),
            Kind::Float => (PhysicalType::DOUBLE, None),
            Kind::String => (PhysicalType::BYTE_ARRAY, Some(LogicalType::String)),
        };
        fields.push(primitive(name, physical, Repetition::OPTIONAL, logical)?);
    }
    Type::group_type_builder("schema")
        .with_fields(fields)
        .build()
}

/// A value as a column of `kind` holds it.
fn text(value: &PropertyValue) -> String {
    match value {
        PropertyValue::Bool(v) => v.to_string(),
        PropertyValue::Int(v) => v.to_string(),
        PropertyValue::Float(v) => v.to_string(),
        PropertyValue::String(v) => v.clone(),
    }
}

fn write_group<W: Write + Send>(
    writer: &mut SerializedFileWriter<W>,
    group: &[(Row, usize)],
    readers: &[SpillReader],
    kinds: &[Kind],
) -> parquet::errors::Result<()> {
    // Each row's value for each attribute column, or None.
    let mut values: Vec<Vec<Option<&PropertyValue>>> = vec![vec![None; group.len()]; kinds.len()];
    for (r, (row, reader)) in group.iter().enumerate() {
        let columns = &readers[*reader].columns;
        for (column, value) in &row.properties {
            values[columns[usize::from(*column)]][r] = Some(value);
        }
    }
    let mut row_group = writer.next_row_group()?;
    let mut index = 0;
    while let Some(mut column) = row_group.next_column()? {
        match index {
            0 => {
                let ids: Vec<i64> = group
                    .iter()
                    .filter_map(|(r, _)| r.id)
                    .map(|v| v as i64)
                    .collect();
                let defs: Vec<i16> = group
                    .iter()
                    .map(|(r, _)| i16::from(r.id.is_some()))
                    .collect();
                column
                    .typed::<Int64Type>()
                    .write_batch(&ids, Some(&defs), None)?;
            }
            1 | 2 => {
                let zooms: Vec<i32> = group
                    .iter()
                    .map(|(r, _)| i32::from(if index == 1 { r.min_zoom } else { r.max_zoom }))
                    .collect();
                column
                    .typed::<Int32Type>()
                    .write_batch(&zooms, None, None)?;
            }
            3 => {
                let wkb: Vec<ByteArray> = group
                    .iter()
                    .map(|(r, _)| ByteArray::from(r.wkb.clone()))
                    .collect();
                column
                    .typed::<ByteArrayType>()
                    .write_batch(&wkb, None, None)?;
            }
            4..=7 => {
                let corner: Vec<f64> = group.iter().map(|(r, _)| r.bbox[index - 4]).collect();
                column
                    .typed::<DoubleType>()
                    .write_batch(&corner, None, None)?;
            }
            _ => {
                let a = index - 8;
                let column_values = &values[a];
                let defs: Vec<i16> = column_values
                    .iter()
                    .map(|v| i16::from(v.is_some()))
                    .collect();
                let present = column_values.iter().flatten();
                match kinds[a] {
                    Kind::Bool => {
                        let v: Vec<bool> = present
                            .map(|v| matches!(v, PropertyValue::Bool(true)))
                            .collect();
                        column
                            .typed::<BoolType>()
                            .write_batch(&v, Some(&defs), None)?;
                    }
                    Kind::Int => {
                        let v: Vec<i64> = present
                            .map(|v| match v {
                                PropertyValue::Int(v) => *v,
                                _ => 0,
                            })
                            .collect();
                        column
                            .typed::<Int64Type>()
                            .write_batch(&v, Some(&defs), None)?;
                    }
                    Kind::Float => {
                        let v: Vec<f64> = present
                            .map(|v| match v {
                                PropertyValue::Int(v) => *v as f64,
                                PropertyValue::Float(v) => *v,
                                _ => f64::NAN,
                            })
                            .collect();
                        column
                            .typed::<DoubleType>()
                            .write_batch(&v, Some(&defs), None)?;
                    }
                    Kind::String => {
                        let v: Vec<ByteArray> =
                            present.map(|v| ByteArray::from(text(v).as_str())).collect();
                        column
                            .typed::<ByteArrayType>()
                            .write_batch(&v, Some(&defs), None)?;
                    }
                }
            }
        }
        column.close()?;
        index += 1;
    }
    row_group.close()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use geo_types::{point, polygon};

    #[test]
    fn spills_merge_into_one_file_per_layer_in_source_order() {
        let dir = tempfile::tempdir().unwrap();
        let export = FeatureExport::new(dir.path().join("features"));
        let scratch = dir.path().join("scratch");
        let p1: Geometry<f64> = point!(x: 7.42, y: 43.73).into();
        let p2: Geometry<f64> = point!(x: 7.43, y: 43.74).into();
        let area: Geometry<f64> =
            polygon![(x: 7.0, y: 43.0), (x: 8.0, y: 43.0), (x: 8.0, y: 44.0), (x: 7.0, y: 43.0)]
                .into();
        let mut a = Spill::new(scratch.clone(), 0);
        let mut b = Spill::new(scratch.clone(), 1);
        let feature = |layer, id, geometry, properties| ExportFeature {
            layer,
            id,
            min_zoom: 12,
            max_zoom: 14,
            geometry,
            properties,
        };
        a.add(
            (2, 0),
            feature(
                "poi",
                Some(20),
                &p2,
                vec![
                    ("class", PropertyValue::String("cafe".into())),
                    ("rank", PropertyValue::Int(3)),
                ],
            ),
        )
        .unwrap();
        b.add(
            (1, 0),
            feature(
                "poi",
                Some(10),
                &p1,
                vec![
                    ("rank", PropertyValue::Float(1.5)),
                    ("id", PropertyValue::Int(7)),
                ],
            ),
        )
        .unwrap();
        b.add((1, 1), feature("park", None, &area, vec![])).unwrap();
        let spills = vec![a.finish().unwrap(), b.finish().unwrap()];
        let report = write(&export, spills, &|| Ok(())).unwrap();
        assert!(export.partial().join("poi.parquet").exists());
        super::super::persist(&export).unwrap();
        assert_eq!(report.features, 3);
        assert_eq!(
            report
                .layers
                .iter()
                .map(|l| l.layer.as_str())
                .collect::<Vec<_>>(),
            ["park", "poi"]
        );
        let poi = &report.layers[1];
        assert_eq!(poi.columns, ["class", "id_", "rank"]);
        assert_eq!(poi.geometry_types, ["Point"]);
        assert!(poi.file.exists());
        assert!(!export.partial().exists());
        // Read it back: the rows in source order, rank widened to a double.
        use parquet::file::reader::{FileReader, SerializedFileReader};
        use parquet::record::RowAccessor;
        let reader = SerializedFileReader::new(File::open(&poi.file).unwrap()).unwrap();
        let metadata = reader.metadata().file_metadata();
        let geo = metadata
            .key_value_metadata()
            .unwrap()
            .iter()
            .find(|kv| kv.key == "geo")
            .and_then(|kv| kv.value.clone())
            .unwrap();
        let geo: serde_json::Value = serde_json::from_str(&geo).unwrap();
        assert_eq!(geo["columns"]["geometry"]["encoding"], "WKB");
        assert_eq!(metadata.num_rows(), 2);
        let rows: Vec<_> = reader
            .get_row_iter(None)
            .unwrap()
            .map(|r| r.unwrap())
            .collect();
        assert_eq!(rows[0].get_ulong(0).unwrap(), 10);
        assert_eq!(rows[1].get_ulong(0).unwrap(), 20);
        let rank = rows[0]
            .get_column_iter()
            .find(|(n, _)| *n == "rank")
            .unwrap()
            .1
            .clone();
        assert_eq!(rank, parquet::record::Field::Double(1.5));
        // The scratch spills are gone.
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }

    #[test]
    fn a_worker_meeting_sources_out_of_order_spills_sorted_runs() {
        let dir = tempfile::tempdir().unwrap();
        let export = FeatureExport::new(dir.path().join("features"));
        let scratch = dir.path().join("scratch");
        let point: Geometry<f64> = point!(x: 7.42, y: 43.73).into();
        let mut a = Spill::new(scratch.clone(), 0);
        let mut b = Spill::new(scratch.clone(), 1);
        let add = |spill: &mut Spill, source: u64| {
            spill
                .add(
                    (source, 0),
                    ExportFeature {
                        layer: "poi",
                        id: Some(source),
                        min_zoom: 14,
                        max_zoom: 14,
                        geometry: &point,
                        properties: vec![],
                    },
                )
                .unwrap();
        };
        for source in [5, 9, 2, 3, 1] {
            add(&mut a, source);
        }
        for source in [4, 8, 6] {
            add(&mut b, source);
        }
        let spills = vec![a.finish().unwrap(), b.finish().unwrap()];
        assert_eq!(spills[0]["poi"].runs.len(), 3);
        let report = write(&export, spills, &|| Ok(())).unwrap();
        super::super::persist(&export).unwrap();
        use parquet::file::reader::{FileReader, SerializedFileReader};
        use parquet::record::RowAccessor;
        let reader =
            SerializedFileReader::new(File::open(&report.layers[0].file).unwrap()).unwrap();
        let ids: Vec<u64> = reader
            .get_row_iter(None)
            .unwrap()
            .map(|r| r.unwrap().get_ulong(0).unwrap())
            .collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 8, 9]);
        assert_eq!(std::fs::read_dir(&scratch).unwrap().count(), 0);
    }
}
