//! OSM data as GIS layers: the points, lines, polygons and routes of an
//! `.osm.pbf` that match tag filters, within an area, written as a
//! GeoPackage or GeoJSON file ([`run_osm_layers`]); and a census of the tags
//! in an area ([`run_osm_tag_census`]).
//!
//! The filters run on each object's tags as osm-pbf-ingest decodes them
//! (`PrepareOptions::keep_nodes`, `Pass2Options::keep_ways_where`), so an
//! object they reject is never built. Ways and relations come out as the
//! compiler's read stage assembles them: the same rule for whether a closed
//! way is an area, the same ring joining and nesting for multipolygons.
mod area;
mod census;
mod filter;
mod routes;
mod slots;

pub use census::{
    OsmKeyCount, OsmTagCensusReport, OsmTagCensusRequest, OsmValueCount, run_osm_tag_census,
};
pub use filter::{TagFilter, TagFilters, parse_tag_filter};

use crate::omt::profile::{assemble_area, way_area_views};
use crate::vector_out::{
    Column, ColumnType, GeometryType, LayerSpec, Value, VectorFormat, VectorWriter,
};
use crate::{CompileArea, CompileBounds, CompileError};
use area::AreaTest;
use geo_types::{Coord, Geometry, LineString, MultiLineString, Point};
use osm_pbf_ingest::node_store::NodeLocationStore;
use osm_pbf_ingest::{
    IngestBuildProfile, NodeBatch, NormalizedRelation, Pass2Options, Pass2Sink, PrepareOptions,
    RelationBatch, RelationMemberType, TagLookup, Tags, TagsRef, WayBatch,
    prepare_ingest_index_with_options, run_pass2_with_options,
};
use slots::FilterSlot;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// The geometry types [`OsmLayersRequest::geometry`] selects, one layer each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum OsmGeometry {
    /// Tagged nodes, in the `points` layer.
    Point,
    /// Open ways, and closed ways that are not areas, in the `lines` layer.
    Line,
    /// Closed ways that are areas, and multipolygon and boundary relations,
    /// in the `polygons` layer (multipolygons).
    Polygon,
}

impl OsmGeometry {
    pub const ALL: [Self; 3] = [Self::Point, Self::Line, Self::Polygon];

    /// `point`, `line` or `polygon`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Point => "point",
            Self::Line => "line",
            Self::Polygon => "polygon",
        }
    }

    /// The geometry type an id names.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.id() == id)
    }
}

/// What [`run_osm_layers`] extracts. See `docs/osm-layers.md`.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[non_exhaustive]
pub struct OsmLayersRequest {
    /// The `.osm.pbf` to read.
    pub input: PathBuf,
    /// The file to write: GeoJSON for `.geojson` or `.json`, otherwise a
    /// GeoPackage.
    pub output: PathBuf,
    /// Tag filters, OR'ed (see [`parse_tag_filter`]). Without any, every
    /// tagged object. They select points, lines and polygons, not routes.
    #[serde(default)]
    pub filters: Vec<String>,
    /// Keep only the objects that intersect this box.
    #[serde(default)]
    pub bounds: Option<CompileBounds>,
    /// Keep only the objects that intersect this polygon (GeoJSON or an
    /// Osmosis `.poly` file). Not with `bounds`.
    #[serde(default)]
    pub polygon: Option<PathBuf>,
    /// The geometry layers to write; `None` for all three, an empty list for
    /// none (only routes).
    #[serde(default)]
    pub geometry: Option<Vec<OsmGeometry>>,
    /// Route relations to write in a `routes` layer, by their `route` tag:
    /// `hiking`, `foot`, `bicycle`, `mtb`, `ski`, `bus`, ...
    #[serde(default)]
    pub routes: Vec<String>,
    /// Tag keys to write as text columns of their own.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether to write every tag as a JSON object in a `tags` column;
    /// `None` for yes when `tags` is empty, no otherwise.
    #[serde(default)]
    pub all_tags: Option<bool>,
    /// Decode threads; `None` for every core.
    #[serde(default)]
    pub threads: Option<usize>,
    /// Where the node store goes for large inputs; `None` for the system's
    /// temporary directory.
    #[serde(default)]
    pub temp_dir: Option<PathBuf>,
    /// Replace an existing output.
    #[serde(default)]
    pub overwrite: bool,
}

impl OsmLayersRequest {
    /// Every tagged object of `input`, all three geometry layers, all tags.
    pub fn new(input: impl Into<PathBuf>, output: impl Into<PathBuf>) -> Self {
        Self {
            input: input.into(),
            output: output.into(),
            filters: Vec::new(),
            bounds: None,
            polygon: None,
            geometry: None,
            routes: Vec::new(),
            tags: Vec::new(),
            all_tags: None,
            threads: None,
            temp_dir: None,
            overwrite: false,
        }
    }
}

/// One layer [`run_osm_layers`] wrote.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmLayerCount {
    pub name: String,
    pub features: u64,
}

/// What [`run_osm_layers`] wrote.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct OsmLayersReport {
    pub output: PathBuf,
    pub format: VectorFormat,
    pub layers: Vec<OsmLayerCount>,
    /// Ways left out because the extract lacks some of their nodes.
    pub incomplete_ways: u64,
    /// Relations left out because no ring or line could be assembled from
    /// the member ways the extract holds.
    pub incomplete_relations: u64,
    pub bytes: u64,
    pub seconds: f64,
}

const POINTS: &str = "points";
const LINES: &str = "lines";
const POLYGONS: &str = "polygons";
const ROUTES: &str = "routes";

/// Keys that make a closed way without an `area` tag an area rather than a
/// line: GDAL's `closed_ways_are_polygons` list (`osmconf.ini`), plus
/// `building:part`, `area:highway` and `water`. Without one, a closed
/// `highway`, `barrier` or `railway` stays a line.
const AREA_KEYS: [&str; 19] = [
    "aeroway",
    "amenity",
    "area:highway",
    "boundary",
    "building",
    "building:part",
    "craft",
    "geological",
    "historic",
    "landuse",
    "leisure",
    "military",
    "natural",
    "office",
    "place",
    "shop",
    "sport",
    "tourism",
    "water",
];

/// Whether a closed way's tags make it an area when its `area` tag does not
/// say: one of [`AREA_KEYS`], or a platform (GDAL's `highway=platform` and
/// `public_transport=platform`).
pub(crate) fn area_tags(tags: &Tags) -> bool {
    AREA_KEYS.iter().any(|key| tags.contains_key(key))
        || tags.get("highway") == Some("platform")
        || tags.get("public_transport") == Some("platform")
}

/// What a run writes, from the request.
struct Plan {
    filters: Arc<TagFilters>,
    area: Option<Arc<AreaTest>>,
    points: bool,
    lines: bool,
    polygons: bool,
    routes: Arc<HashSet<String>>,
    tags: Vec<String>,
    all_tags: bool,
    threads: usize,
    /// Layer numbers in the writer.
    layer_of: HashMap<&'static str, usize>,
    specs: Vec<LayerSpec>,
}

impl Plan {
    fn new(request: &OsmLayersRequest) -> Result<Self, CompileError> {
        let invalid = |message: String| CompileError::InvalidRequest(message);
        if !request.input.is_file() {
            return Err(invalid(format!(
                "{} is not a file",
                request.input.display()
            )));
        }
        let filters = Arc::new(TagFilters::parse(&request.filters)?);
        let area = area_test(request.bounds, request.polygon.as_deref())?.map(Arc::new);
        let geometry = request
            .geometry
            .clone()
            .unwrap_or_else(|| OsmGeometry::ALL.to_vec());
        let routes: HashSet<String> = request
            .routes
            .iter()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty())
            .collect();
        if geometry.is_empty() && routes.is_empty() {
            return Err(invalid(
                "nothing to write: no geometry types and no routes".into(),
            ));
        }
        let all_tags = request.all_tags.unwrap_or(request.tags.is_empty());
        let mut tags = Vec::new();
        for key in &request.tags {
            let key = key.trim();
            if key.is_empty() || tags.iter().any(|k| k == key) {
                continue;
            }
            if ["osm_id", "osm_type", "fid", "geom"].contains(&key) || (all_tags && key == "tags") {
                return Err(invalid(format!(
                    "the tag '{key}' cannot be a column: the name is taken"
                )));
            }
            tags.push(key.to_string());
        }
        let threads = match request.threads {
            Some(0) => return Err(invalid("threads must be at least 1".into())),
            Some(threads) => threads,
            None => std::thread::available_parallelism().map_or(4, |n| n.get()),
        };
        let mut columns = vec![
            Column::new("osm_id", ColumnType::Integer),
            Column::new("osm_type", ColumnType::Text),
        ];
        columns.extend(
            tags.iter()
                .map(|key| Column::new(key.clone(), ColumnType::Text)),
        );
        if all_tags {
            columns.push(Column::new("tags", ColumnType::Text));
        }
        let mut layers = Vec::new();
        for (wanted, name, kind) in [
            (
                geometry.contains(&OsmGeometry::Point),
                POINTS,
                GeometryType::Point,
            ),
            (
                geometry.contains(&OsmGeometry::Line),
                LINES,
                GeometryType::LineString,
            ),
            (
                geometry.contains(&OsmGeometry::Polygon),
                POLYGONS,
                GeometryType::MultiPolygon,
            ),
            (!routes.is_empty(), ROUTES, GeometryType::MultiLineString),
        ] {
            if wanted {
                layers.push((name, LayerSpec::new(name, kind, columns.clone())));
            }
        }
        Ok(Self {
            filters,
            area,
            points: geometry.contains(&OsmGeometry::Point),
            lines: geometry.contains(&OsmGeometry::Line),
            polygons: geometry.contains(&OsmGeometry::Polygon),
            routes: Arc::new(routes),
            tags,
            all_tags,
            threads,
            layer_of: layers
                .iter()
                .enumerate()
                .map(|(i, (name, _))| (*name, i))
                .collect(),
            specs: layers.into_iter().map(|(_, spec)| spec).collect(),
        })
    }

    fn ways(&self) -> bool {
        self.lines || self.polygons
    }

    /// Whether pass 1 keeps the relation: an area relation the filters
    /// accept, or a route of one of the asked types.
    fn wants_relation<T: TagLookup + ?Sized>(&self, tags: &T) -> bool {
        match tags.tag("type") {
            Some("multipolygon" | "boundary" | "land_area") => {
                self.polygons && self.filters.matches(tags)
            }
            Some("route") => tags.tag("route").is_some_and(|r| self.routes.contains(r)),
            _ => false,
        }
    }

    fn values(&self, osm_type: &str, id: i64, tags: &Tags) -> Vec<Value> {
        let mut values = Vec::with_capacity(self.tags.len() + 3);
        values.push(Value::Integer(id));
        values.push(Value::text(osm_type));
        for key in &self.tags {
            values.push(tags.get(key).map_or(Value::Null, Value::text));
        }
        if self.all_tags {
            values.push(Value::Text(tags_json(tags)));
        }
        values
    }
}

/// The version of the `otc_source` and `otc_original` tables, recorded as
/// `otc_version` in `otc_source` (`docs/osm-edits.md`).
pub const OSM_EDITS_TABLES_VERSION: u32 = 1;

/// Writes the `otc_original` rows of a GeoPackage: each feature's object as
/// it was written, which `osm-edits` compares the edited layers with.
struct Originals {
    table: Option<usize>,
    wkb: Vec<u8>,
    refs: String,
}

impl Originals {
    fn new(writer: &mut VectorWriter) -> Result<Self, CompileError> {
        let table = if writer.format() == VectorFormat::GeoPackage {
            Some(writer.add_table(
                "otc_original",
                &[
                    Column::new("layer", ColumnType::Text),
                    Column::new("osm_type", ColumnType::Text),
                    Column::new("osm_id", ColumnType::Integer),
                    Column::new("tags", ColumnType::Text),
                    Column::new("geom", ColumnType::Blob),
                    Column::new("node_refs", ColumnType::Text),
                ],
                None,
            )?)
        } else {
            None
        };
        Ok(Self {
            table,
            wkb: Vec::new(),
            refs: String::new(),
        })
    }

    /// Writes a feature to its layer and, in a GeoPackage, its original.
    #[allow(clippy::too_many_arguments)]
    fn write(
        &mut self,
        writer: &mut VectorWriter,
        plan: &Plan,
        layer: &'static str,
        osm_type: &'static str,
        id: i64,
        tags: &Tags,
        geometry: &Geometry<f64>,
        node_ids: Option<&[i64]>,
    ) -> Result<(), CompileError> {
        let mut values = plan.values(osm_type, id, tags);
        writer.write(plan.layer_of[layer], geometry, &values)?;
        let Some(table) = self.table else {
            return Ok(());
        };
        let json = match (plan.all_tags, values.pop()) {
            (true, Some(Value::Text(json))) => json,
            _ => tags_json(tags),
        };
        // As the layer stores it, so that an unchanged feature's geometry
        // has the same bytes.
        self.wkb.clear();
        match geometry {
            Geometry::Polygon(polygon) if layer == POLYGONS => crate::vector_out::to_wkb(
                &Geometry::MultiPolygon(geo_types::MultiPolygon(vec![polygon.clone()])),
                &mut self.wkb,
            ),
            _ => crate::vector_out::to_wkb(geometry, &mut self.wkb),
        }
        let refs = match node_ids {
            Some(ids) => {
                use std::fmt::Write as _;
                self.refs.clear();
                self.refs.push_str("[[");
                for (i, id) in ids.iter().enumerate() {
                    if i > 0 {
                        self.refs.push(',');
                    }
                    let _ = write!(self.refs, "{id}");
                }
                self.refs.push_str("]]");
                Value::Text(self.refs.clone())
            }
            None => Value::Null,
        };
        writer.write_row(
            table,
            &[
                Value::text(layer),
                Value::text(osm_type),
                Value::Integer(id),
                Value::Text(json),
                Value::Blob(self.wkb.clone()),
                refs,
            ],
        )
    }
}

/// Writes the `otc_source` table of a GeoPackage: what it was extracted
/// from, and how.
fn write_source(writer: &mut VectorWriter, request: &OsmLayersRequest) -> Result<(), CompileError> {
    if writer.format() != VectorFormat::GeoPackage {
        return Ok(());
    }
    let table = writer.add_table(
        "otc_source",
        &[
            Column::new("key", ColumnType::Text),
            Column::new("value", ColumnType::Text),
        ],
        Some("key"),
    )?;
    // Registered, it hides otc_original, and any other table not in
    // gpkg_contents, from GDAL's and QGIS's lists of layers.
    writer.register_table(
        table,
        "What osm-layers extracted these layers from; osm-edits reads it",
    )?;
    let metadata = std::fs::metadata(&request.input).ok();
    let extract = std::fs::canonicalize(&request.input).unwrap_or_else(|_| request.input.clone());
    let seconds = |time: std::time::SystemTime| {
        time.duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64)
    };
    let text = |value: String| Value::Text(value);
    let rows = [
        ("extract", text(extract.display().to_string())),
        (
            "extract_size",
            metadata
                .as_ref()
                .map_or(Value::Null, |m| text(m.len().to_string())),
        ),
        (
            "extract_mtime",
            metadata
                .as_ref()
                .and_then(|m| m.modified().ok())
                .map_or(Value::Null, |t| text(seconds(t).to_string())),
        ),
        (
            "filters",
            text(serde_json::Value::from(request.filters.clone()).to_string()),
        ),
        (
            "bounds",
            request.bounds.map_or(Value::Null, |b| {
                text(
                    serde_json::json!({
                        "north": b.north, "south": b.south, "east": b.east, "west": b.west
                    })
                    .to_string(),
                )
            }),
        ),
        (
            "polygon",
            request
                .polygon
                .as_ref()
                .map_or(Value::Null, |p| text(p.display().to_string())),
        ),
        ("tool_version", text(env!("CARGO_PKG_VERSION").to_string())),
        (
            "written_at",
            text(crate::omt::rfc3339(seconds(std::time::SystemTime::now()))),
        ),
        ("otc_version", text(OSM_EDITS_TABLES_VERSION.to_string())),
    ];
    for (key, value) in rows {
        writer.write_row(table, &[Value::text(key), value])?;
    }
    Ok(())
}

/// The area of `bounds` or `polygon`, or none.
pub(crate) fn area_test(
    bounds: Option<CompileBounds>,
    polygon: Option<&Path>,
) -> Result<Option<AreaTest>, CompileError> {
    match (bounds, polygon) {
        (Some(_), Some(_)) => Err(CompileError::InvalidRequest(
            "give bounds or a polygon, not both".into(),
        )),
        (None, Some(path)) => Ok(Some(AreaTest::polygon(&CompileArea::read(path)?))),
        (Some(bounds), None) => Ok(Some(AreaTest::bounds(check_bounds(bounds)?))),
        (None, None) => Ok(None),
    }
}

fn check_bounds(bounds: CompileBounds) -> Result<CompileBounds, CompileError> {
    let CompileBounds {
        north,
        south,
        east,
        west,
    } = bounds;
    let finite = [north, south, east, west].iter().all(|v| v.is_finite());
    if !finite
        || south >= north
        || west == east
        || west.abs() > 180.0
        || east.abs() > 180.0
        || north > 90.0
        || south < -90.0
    {
        return Err(CompileError::InvalidRequest(format!(
            "bounds must be within ±180 and ±90 with south below north and west \
             different from east, got west {west} south {south} east {east} north {north}"
        )));
    }
    Ok(bounds)
}

/// `{"key":"value",...}` in the tags' (key) order.
pub(crate) fn tags_json(tags: &Tags) -> String {
    let mut map = serde_json::Map::new();
    for (key, value) in tags.iter() {
        map.insert(
            key.to_string(),
            serde_json::Value::String(value.to_string()),
        );
    }
    serde_json::Value::Object(map).to_string()
}

/// A scratch directory for the node store, removed when dropped.
pub(crate) struct Scratch(PathBuf);

impl Scratch {
    pub(crate) fn new(parent: Option<&Path>, purpose: &str) -> Result<Self, CompileError> {
        let parent = parent.map_or_else(std::env::temp_dir, Path::to_path_buf);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let path = parent.join(format!(
            "osm-tile-compiler-{purpose}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).map_err(|e| {
            CompileError::other(format!("Failed to create {}: {e}", path.display()))
        })?;
        Ok(Self(path))
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An osm-pbf-ingest error: a cancel when asked for, else a failure.
pub(crate) fn ingest_error(message: String, cancelled: &dyn Fn() -> bool) -> CompileError {
    if cancelled() {
        CompileError::Cancelled
    } else {
        CompileError::other(message)
    }
}

/// Writes the points, lines, polygons and routes of `request.input` that
/// its filters and area select into `request.output`.
///
/// Two passes over the input: pass 1 indexes node locations and keeps the
/// tagged nodes and the relations the request selects; pass 2 reads the
/// ways the filters accept and the member ways of those relations, then the
/// relations are assembled. Progress stages: `index`, `ways`, `relations`,
/// `write`. A cancel returns [`CompileError::Cancelled`]; then, as on any
/// error, nothing is left at the output.
pub fn run_osm_layers(
    request: &OsmLayersRequest,
    progress: &mut dyn FnMut(&str, &str, Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<OsmLayersReport, CompileError> {
    let started = Instant::now();
    let plan = Arc::new(Plan::new(request)?);
    let mut writer = VectorWriter::create(&request.output, None, &plan.specs, request.overwrite)?;
    let mut originals = Originals::new(&mut writer)?;
    let scratch = Scratch::new(request.temp_dir.as_deref(), "osm-layers")?;

    // Pass 1: node locations, the tagged nodes the filters accept, and the
    // relations the request asks for.
    progress("index", "Indexing node locations and relations", Some(0.0));
    let node_slot = plan.points.then(|| {
        let plan = plan.clone();
        FilterSlot::new(Arc::new(move |tags: &TagsRef<'_>| {
            plan.filters.matches(tags)
        }))
    });
    let relation_slot = {
        let plan = plan.clone();
        FilterSlot::new(Arc::new(move |tags: &TagsRef<'_>| {
            plan.wants_relation(tags)
        }))
    };
    let mut options = PrepareOptions::new()
        .worker_threads(plan.threads)
        .keep_relations(relation_slot.test());
    if let Some(slot) = &node_slot {
        options = options.keep_nodes(slot.test());
        if let Some(area) = &plan.area {
            options = options.keep_nodes_within(area.boxes());
        }
    }
    let prepared = prepare_ingest_index_with_options(
        &request.input,
        IngestBuildProfile::DesktopFull,
        scratch.path(),
        options,
        |report| {
            progress(
                "index",
                "Indexing node locations and relations",
                report.fraction,
            );
        },
        cancelled,
    )
    .map_err(|e| ingest_error(e, cancelled))?;
    drop(node_slot);
    drop(relation_slot);
    let store = Arc::new(prepared.node_store);
    let relations = prepared.supported_relations;

    if plan.layer_of.contains_key(POINTS) {
        progress("write", "Writing points", None);
        for node in &prepared.tagged_nodes {
            if plan
                .area
                .as_ref()
                .is_some_and(|area| !area.contains(node.lng, node.lat))
            {
                continue;
            }
            let geometry = Geometry::Point(Point::new(node.lng, node.lat));
            originals.write(
                &mut writer,
                &plan,
                POINTS,
                "node",
                node.node_id,
                &node.tags,
                &geometry,
                None,
            )?;
        }
    }
    drop(prepared.tagged_nodes);
    if cancelled() {
        return Err(CompileError::Cancelled);
    }

    // Pass 2: the ways the filters accept and the relations' member ways.
    let mut members = HashSet::new();
    for relation in &relations {
        let route = relation.tags.get("type") == Some("route");
        for member in &relation.members {
            if member.member_type == RelationMemberType::Way
                && (!route || routes::path_role(member.role.as_str()))
            {
                members.insert(member.member_id);
            }
        }
    }
    let members = Arc::new(members);
    let mut sink = WaySink {
        plan: plan.clone(),
        store: store.clone(),
        writer: &mut writer,
        originals: &mut originals,
        members: members.clone(),
        member_nodes: HashMap::new(),
        incomplete_ways: 0,
        error: None,
    };
    if plan.ways() || !members.is_empty() {
        progress("ways", "Reading ways", Some(0.0));
        let filter = {
            let plan = plan.clone();
            let store = store.clone();
            let members = members.clone();
            move |way: &osm_pbf_ingest::WayRef<'_>| {
                members.contains(&way.way_id)
                    || (plan.ways()
                        && !way.tags.is_empty()
                        && plan.filters.matches(&way.tags)
                        && plan
                            .area
                            .as_ref()
                            .is_none_or(|area| store.may_touch(way.node_ids, area.boxes())))
            }
        };
        let options = Pass2Options::new()
            .worker_threads(plan.threads)
            .skip_nodes()
            .skip_relations()
            .keep_ways_where(Arc::new(filter));
        let result = run_pass2_with_options(
            &request.input,
            IngestBuildProfile::DesktopFull,
            options,
            &mut sink,
            |report| progress("ways", "Reading ways", report.fraction),
            cancelled,
        );
        if let Some(error) = sink.error.take() {
            return Err(error);
        }
        result.map_err(|e| ingest_error(e, cancelled))?;
    }
    let incomplete_ways = sink.incomplete_ways;
    let member_nodes = std::mem::take(&mut sink.member_nodes);
    drop(sink);

    // The relations, from their member ways.
    let mut incomplete_relations = 0;
    let total = relations.len().max(1) as f64;
    for (index, relation) in relations.iter().enumerate() {
        if index % 1024 == 0 {
            if cancelled() {
                return Err(CompileError::Cancelled);
            }
            progress(
                "relations",
                "Assembling relations",
                Some(index as f64 / total),
            );
        }
        let route = relation.tags.get("type") == Some("route");
        let (layer, geometry) = if route {
            (ROUTES, route_geometry(relation, &member_nodes, &store))
        } else {
            let way_ids = relation
                .members
                .iter()
                .filter(|m| m.member_type == RelationMemberType::Way)
                .map(|m| m.member_id)
                .collect::<Vec<_>>();
            let geometry = (!way_ids.is_empty())
                .then(|| assemble_area(way_ids, |id| member_nodes.get(&id).cloned(), &store))
                .flatten();
            (POLYGONS, geometry)
        };
        if !plan.layer_of.contains_key(layer) {
            continue;
        }
        let Some(geometry) = geometry else {
            incomplete_relations += 1;
            continue;
        };
        if plan
            .area
            .as_ref()
            .is_some_and(|area| !area.intersects(&geometry))
        {
            continue;
        }
        originals.write(
            &mut writer,
            &plan,
            layer,
            "relation",
            relation.relation_id,
            &relation.tags,
            &geometry,
            None,
        )?;
    }
    drop(member_nodes);
    drop(relations);
    if cancelled() {
        return Err(CompileError::Cancelled);
    }
    progress("write", "Finishing the file", None);
    write_source(&mut writer, request)?;
    let report = writer.finish()?;
    drop(scratch);
    Ok(OsmLayersReport {
        output: report.path,
        format: report.format,
        layers: report
            .features
            .into_iter()
            .map(|(name, features)| OsmLayerCount { name, features })
            .collect(),
        incomplete_ways,
        incomplete_relations,
        bytes: report.bytes,
        seconds: started.elapsed().as_secs_f64(),
    })
}

/// A route relation's member ways merged into lines. `None` when the
/// extract holds none of them.
fn route_geometry(
    relation: &NormalizedRelation,
    member_nodes: &HashMap<i64, Vec<i64>>,
    store: &NodeLocationStore,
) -> Option<Geometry<f64>> {
    let mut seen = HashSet::new();
    let chains = relation
        .members
        .iter()
        .filter(|m| m.member_type == RelationMemberType::Way && routes::path_role(m.role.as_str()))
        .filter(|m| seen.insert(m.member_id))
        .filter_map(|m| member_nodes.get(&m.member_id).cloned())
        .collect::<Vec<_>>();
    let mut lines = Vec::new();
    let mut located = Vec::new();
    for chain in routes::merge_chains(chains) {
        located.clear();
        store.get_many(&chain, &mut located);
        // A run of located nodes is a line; a missing node splits it.
        let mut line = Vec::new();
        for location in located.iter().copied().chain([None]) {
            match location {
                Some((lat, lng)) => line.push(Coord { x: lng, y: lat }),
                None => {
                    if line.len() >= 2 {
                        lines.push(LineString::new(std::mem::take(&mut line)));
                    }
                    line.clear();
                }
            }
        }
    }
    (!lines.is_empty()).then_some(Geometry::MultiLineString(MultiLineString(lines)))
}

/// Pass 2's sink: keeps the member ways' nodes and writes the ways the
/// filters accept.
struct WaySink<'a> {
    plan: Arc<Plan>,
    store: Arc<NodeLocationStore>,
    writer: &'a mut VectorWriter,
    originals: &'a mut Originals,
    members: Arc<HashSet<i64>>,
    member_nodes: HashMap<i64, Vec<i64>>,
    incomplete_ways: u64,
    error: Option<CompileError>,
}

impl WaySink<'_> {
    fn ways(&mut self, batch: WayBatch) -> Result<(), CompileError> {
        let plan = &self.plan;
        let mut node_ids = Vec::new();
        let mut wanted = Vec::with_capacity(batch.ways.len());
        for way in &batch.ways {
            // The filter let a member way through whatever its tags.
            let feature = plan.ways() && !way.tags.is_empty() && plan.filters.matches(&way.tags);
            wanted.push(feature.then_some(node_ids.len()));
            if feature {
                node_ids.extend_from_slice(&way.node_ids);
            }
        }
        let mut locations = Vec::new();
        self.store.get_many(&node_ids, &mut locations);
        for (way, start) in batch.ways.into_iter().zip(wanted) {
            if let Some(start) = start {
                let located = &locations[start..start + way.node_ids.len()];
                match located
                    .iter()
                    .map(|l| l.map(|(lat, lng)| Coord { x: lng, y: lat }))
                    .collect::<Option<Vec<_>>>()
                {
                    None => self.incomplete_ways += 1,
                    Some(coords) if coords.len() >= 2 => {
                        let (polygon, line) = way_area_views(
                            way.is_closed,
                            coords.len(),
                            way.tags.get("area").unwrap_or(""),
                        );
                        // A closed way that may be either is an area if a key
                        // says so.
                        let polygon = polygon && (!line || area_tags(&way.tags));
                        let layer = if polygon { POLYGONS } else { LINES };
                        if plan.layer_of.contains_key(layer) {
                            let line = LineString::new(coords);
                            let geometry = if polygon {
                                Geometry::Polygon(geo_types::Polygon::new(line, vec![]))
                            } else {
                                Geometry::LineString(line)
                            };
                            if plan
                                .area
                                .as_ref()
                                .is_none_or(|area| area.intersects(&geometry))
                            {
                                self.originals.write(
                                    self.writer,
                                    plan,
                                    layer,
                                    "way",
                                    way.way_id,
                                    &way.tags,
                                    &geometry,
                                    Some(&way.node_ids),
                                )?;
                            }
                        }
                    }
                    Some(_) => {}
                }
            }
            if self.members.contains(&way.way_id) {
                self.member_nodes.insert(way.way_id, way.node_ids);
            }
        }
        Ok(())
    }
}

impl Pass2Sink for WaySink<'_> {
    fn on_relation_batch(&mut self, _: RelationBatch) -> Result<(), String> {
        Ok(())
    }

    fn on_node_batch(&mut self, _: NodeBatch) -> Result<(), String> {
        Ok(())
    }

    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        self.ways(batch).map_err(|error| {
            let message = error.to_string();
            self.error = Some(error);
            message
        })
    }
}
