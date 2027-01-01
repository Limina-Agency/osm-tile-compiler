//! Configurable schemas: layers, tag filters, attributes and zooms described
//! in YAML rather than code.
//!
//! The format is Planetiler's configurable schema
//! (<https://github.com/onthegomap/planetiler/tree/main/planetiler-custommap>),
//! so a schema written for Planetiler compiles here unchanged within the
//! subset documented in `docs/schemas.md`, and its `examples` are its tests.
//! Shortbread ships built in ([`shortbread`]).
//!
//! YAML rather than a scripting language such as Lua: a schema is data, so
//! it is checked completely when it is loaded, cannot loop or reach the file
//! system, and runs the same in every embedding (iOS, Android, Python, the
//! command line) with no interpreter to bundle. The `${ ... }` scripts it
//! may hold are a small, terminating expression language ([`expr`]).
pub(crate) mod expr;
pub(crate) mod files;
pub(crate) mod languages;
pub(crate) mod matcher;
pub(crate) mod merge;
pub(crate) mod profile;
pub(crate) mod value;
pub(crate) mod verify;
pub(crate) mod yaml;

pub(crate) use profile::{LayerFilter, SchemaProfile};
pub use verify::ExampleResult;

use matcher::{Cond, Output, ValueExpr};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use value::Val;
use yaml::Node;

/// Planetiler's Shortbread schema, as its v0.10.2 release ships it.
const SHORTBREAD_YAML: &str = include_str!("shortbread.yml");
/// Its examples: the Shortbread specification as test cases.
const SHORTBREAD_SPEC_YAML: &str = include_str!("shortbread.spec.yml");

/// A loaded, checked schema.
pub struct Schema {
    pub(crate) name: String,
    pub(crate) description: Option<String>,
    pub(crate) attribution: Option<String>,
    pub(crate) version: Option<String>,
    pub(crate) overlay: bool,
    pub(crate) sources: Vec<SourceDef>,
    pub(crate) layers: Vec<LayerDef>,
    pub(crate) features: Vec<FeatureDef>,
    pub(crate) args: BTreeMap<String, Val>,
    /// `tag_mappings`: the tag each name reads, and its type.
    pub(crate) tag_mappings: BTreeMap<String, TagMapping>,
    /// `languages`: what `{lang}` attributes are written for unless the
    /// compile says otherwise; `None` for every language.
    pub(crate) languages: Option<Vec<String>>,
    pub(crate) examples: Vec<verify::Example>,
    /// Parts of the schema that are read but not applied.
    pub(crate) warnings: Vec<String>,
    /// A hash of the schema's text, which the archive's metadata records.
    pub(crate) digest: String,
    /// The features of the file sources, read ahead of a compile by
    /// [`Schema::load_files`] and taken by the profile once the OSM data
    /// is read.
    pub(crate) loaded: std::sync::Mutex<Option<Vec<files::LoadedSource>>>,
}

// Its name and digest identify it, as in resume fingerprints, which print
// the request.
impl std::fmt::Debug for Schema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Schema")
            .field("name", &self.name)
            .field("digest", &self.digest)
            .finish()
    }
}

/// A `sources` entry.
#[derive(Debug, Clone)]
pub(crate) struct SourceDef {
    pub id: String,
    pub input: SourceInput,
    /// The file a [`SourceInput::File`] source reads.
    pub file: Option<crate::DataInput>,
    /// `relations` of an OSM source: which relations `feature.relations`
    /// gives to their member ways.
    pub relations: Option<Cond>,
}

/// A `tag_mappings` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TagMapping {
    pub input: String,
    pub data_type: value::DataType,
}

/// What a schema source reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SourceInput {
    /// The compile's OSM extract.
    Osm,
    /// The water polygons supplemental dataset
    /// (`water-polygons-split-3857.zip`).
    WaterPolygons,
    /// A file of the caller's (GeoJSON, GeoPackage, Shapefile, FlatGeobuf,
    /// GeoParquet or CSV), read with the data layer readers.
    File,
}

#[derive(Debug, Clone)]
pub(crate) struct LayerDef {
    pub id: String,
    /// The layer's `style` blocks, drawn by the `style` job.
    pub style: Vec<crate::style_blocks::StyleRule>,
    /// How the layer's features merge in a finished tile.
    pub post_process: merge::PostProcess,
}

/// How a feature's geometry is made from its source's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GeometryKind {
    Any,
    Point,
    Line,
    Polygon,
    PolygonCentroid,
    LineCentroid,
    LineMidpoint,
    Centroid,
    PolygonCentroidIfConvex,
    PolygonPointOnSurface,
    PointOnLine,
    InnermostPoint,
}

impl GeometryKind {
    fn from_name(name: &str) -> Result<Self, String> {
        Ok(match name {
            "any" => Self::Any,
            "point" => Self::Point,
            "line" => Self::Line,
            "polygon" => Self::Polygon,
            "polygon_centroid" => Self::PolygonCentroid,
            "line_centroid" => Self::LineCentroid,
            "line_midpoint" => Self::LineMidpoint,
            "centroid" => Self::Centroid,
            "polygon_centroid_if_convex" => Self::PolygonCentroidIfConvex,
            "polygon_point_on_surface" => Self::PolygonPointOnSurface,
            "point_on_line" => Self::PointOnLine,
            "innermost_point" => Self::InnermostPoint,
            "split_line" => {
                return Err("geometry 'split_line' is not supported yet".into());
            }
            other => return Err(format!("unknown geometry '{other}'")),
        })
    }
}

/// One `features` entry of a layer.
#[derive(Debug, Clone)]
pub(crate) struct FeatureDef {
    /// Index into [`Schema::layers`].
    pub layer: usize,
    /// Indexes into [`Schema::sources`]; empty for every source.
    pub sources: Vec<usize>,
    pub geometry: GeometryKind,
    /// `include_when`, the sources and not `exclude_when`.
    pub test: Cond,
    /// Keys one of which a source must have to pass `test`, if any.
    pub required_keys: Option<Vec<String>>,
    pub attributes: Vec<AttributeDef>,
    pub id: Option<ValueExpr>,
    pub min_zoom: Option<ValueExpr>,
    pub max_zoom: Option<ValueExpr>,
    pub min_size: Option<ValueExpr>,
    pub min_size_at_max_zoom: Option<ValueExpr>,
    pub tolerance: Option<ValueExpr>,
    pub tolerance_at_max_zoom: Option<ValueExpr>,
    pub buffer: Option<f64>,
    /// Orders the layer's features in a tile, smallest first, or largest
    /// first with `sort_descending`.
    pub sort_key: Option<ValueExpr>,
    pub sort_descending: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct AttributeDef {
    pub key: String,
    /// Set when the key holds `{lang}`: the attribute stands for one per
    /// language, and `value` is unused.
    pub per_language: Option<languages::PerLanguage>,
    pub value: ValueExpr,
    pub test: Cond,
    pub fallback: Val,
    pub min_zoom: Option<ValueExpr>,
    pub min_zoom_by_value: Vec<(String, u8)>,
    pub min_tile_cover_size: Option<f64>,
}

/// Which schema a compile writes.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub enum TileSchema {
    /// The native port of OpenMapTiles 3.16 [default].
    #[default]
    OpenMapTiles,
    /// Shortbread 1.0, the schema Planetiler ships.
    Shortbread,
    /// A schema of the caller's.
    Custom(Arc<Schema>),
}

impl TileSchema {
    /// The schema a name gives: `openmaptiles`, `shortbread`, or the path of
    /// a YAML file.
    pub fn from_name_or_path(name: &str) -> Result<Self, String> {
        match name {
            "openmaptiles" | "omt" => Ok(Self::OpenMapTiles),
            "shortbread" => Ok(Self::Shortbread),
            path => Ok(Self::Custom(Arc::new(Schema::from_file(Path::new(path))?))),
        }
    }

    /// A short name for messages and metadata.
    pub fn name(&self) -> String {
        match self {
            Self::OpenMapTiles => "OpenMapTiles".into(),
            Self::Shortbread => "Shortbread".into(),
            Self::Custom(schema) => schema.name.clone(),
        }
    }

    /// The configured schema, unless this is OpenMapTiles.
    pub fn configured(&self) -> Option<Arc<Schema>> {
        match self {
            Self::OpenMapTiles => None,
            Self::Shortbread => Some(shortbread()),
            Self::Custom(schema) => Some(schema.clone()),
        }
    }
}

/// The built-in Shortbread schema.
pub fn shortbread() -> Arc<Schema> {
    static SCHEMA: std::sync::LazyLock<Arc<Schema>> = std::sync::LazyLock::new(|| {
        Arc::new(
            Schema::parse(SHORTBREAD_YAML, Path::new(""), &mut |path| {
                (path == "shortbread.spec.yml")
                    .then(|| SHORTBREAD_SPEC_YAML.to_string())
                    .ok_or_else(|| format!("no file {path}"))
            })
            .expect("the built-in Shortbread schema is valid"),
        )
    });
    SCHEMA.clone()
}

impl Schema {
    /// Reads a schema file; `examples` that name a file are read beside it.
    pub fn from_file(path: &Path) -> Result<Self, String> {
        let read = |path: &Path| {
            let metadata = std::fs::metadata(path)
                .map_err(|e| format!("could not read schema {}: {e}", path.display()))?;
            if metadata.len() > yaml::MAX_SCHEMA_BYTES as u64 {
                return Err(format!("schema {} is too large", path.display()));
            }
            std::fs::read_to_string(path)
                .map_err(|e| format!("could not read schema {}: {e}", path.display()))
        };
        let text = read(path)?;
        let base = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Self::parse(&text, &base, &mut |name| read(&base.join(name)))
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Reads a schema from its YAML or JSON text. `examples` that name a
    /// file are left out, and the `local_path` of a file source is taken
    /// from the working directory.
    pub fn from_yaml(text: &str) -> Result<Self, String> {
        Self::parse(text, Path::new(""), &mut |_| Ok("[]".into()))
    }

    /// The schema's name (`schema_name`).
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The layers, in the order the schema lists them.
    pub fn layers(&self) -> Vec<&str> {
        self.layers.iter().map(|l| l.id.as_str()).collect()
    }

    /// Parts of the schema that are read but not applied; none at present.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Whether the schema reads the water polygons dataset.
    pub fn reads_water_polygons(&self) -> bool {
        self.sources
            .iter()
            .any(|s| s.input == SourceInput::WaterPolygons)
    }

    /// Whether the schema has attributes per language (`{lang}` in their
    /// key), which a compile's `languages` choose among.
    pub fn has_languages(&self) -> bool {
        self.features
            .iter()
            .flat_map(|f| &f.attributes)
            .any(|a| a.per_language.is_some())
    }

    /// The languages a compile asking for `languages` writes.
    pub(crate) fn languages_for(
        &self,
        languages: Option<&[String]>,
    ) -> Result<languages::Languages, String> {
        if languages.is_some() && !self.has_languages() {
            return Err(format!(
                "the {} schema writes no names by language ({{lang}} attributes), so languages \
                 cannot be chosen",
                self.name
            ));
        }
        match (languages, &self.languages) {
            (Some(list), own) => languages::Languages::parse(list, own.as_deref()),
            (None, Some(own)) => languages::Languages::parse(own, None),
            (None, None) => Ok(languages::Languages::default()),
        }
    }

    /// The test for the relations whose tags `feature.relations` lists.
    pub(crate) fn relations(&self) -> Option<&Cond> {
        self.sources.iter().find_map(|s| s.relations.as_ref())
    }

    /// Whether `relations` only lists area relations, which a split extract
    /// holds in every part that needs them; other relations it may lack.
    pub(crate) fn reads_only_area_relations(&self) -> bool {
        self.relations()
            .is_none_or(|test| test.requires("type", &["multipolygon", "boundary", "land_area"]))
    }

    /// How the features of `layer` merge in a finished tile.
    pub(crate) fn post_process(&self, layer: &str) -> Option<&merge::PostProcess> {
        self.layers
            .iter()
            .find(|l| l.id == layer)
            .map(|l| &l.post_process)
            .filter(|p| !p.lines.is_empty() || !p.polygons.is_empty())
    }

    /// The files the schema's file sources read, as their `local_path`
    /// resolves (a GeoPackage once, whatever its tables).
    pub fn data_files(&self) -> Vec<&Path> {
        let mut files: Vec<&Path> = Vec::new();
        for source in &self.sources {
            if let Some(file) = &source.file
                && !files.contains(&file.path.as_path())
            {
                files.push(&file.path);
            }
        }
        files
    }

    /// Whether any layer has `style` blocks.
    pub fn has_style_blocks(&self) -> bool {
        self.layers.iter().any(|l| !l.style.is_empty())
    }

    /// The `style` blocks of the layers that have them, in the schema's
    /// order.
    pub(crate) fn style_blocks(&self) -> Vec<crate::style_blocks::LayerStyle> {
        self.layers
            .iter()
            .filter(|l| !l.style.is_empty())
            .map(|l| crate::style_blocks::LayerStyle {
                layer: l.id.clone(),
                rules: l.style.clone(),
            })
            .collect()
    }

    fn parse(
        text: &str,
        base: &Path,
        read_file: &mut dyn FnMut(&str) -> Result<String, String>,
    ) -> Result<Self, String> {
        use sha2::Digest;
        let root = yaml::parse(text)?;
        if !matches!(root, Node::Map(_)) {
            return Err("the schema must be a map".into());
        }
        check_keys(
            &root,
            "the schema",
            &[
                "schema_name",
                "schema_description",
                "attribution",
                "version",
                "is_overlay",
                "sources",
                "tag_mappings",
                "layers",
                "examples",
                "args",
                "definitions",
                "languages",
            ],
        )?;
        let text_of = |key: &str| root.get(key).filter(|n| !n.is_null()).map(Node::text);
        let name = text_of("schema_name").unwrap_or_else(|| "Custom schema".into());
        let tag_mappings = parse_tag_mappings(root.get("tag_mappings"))?;
        let languages = match root.get("languages") {
            None | Some(Node::Null) => None,
            Some(Node::List(items)) => {
                let list = items.iter().map(Node::text).collect::<Vec<_>>();
                languages::Languages::parse(&list, None).map_err(|e| format!("languages: {e}"))?;
                Some(list)
            }
            Some(_) => return Err("languages must be a list of codes".into()),
        };
        let args = parse_args(root.get("args"))?;
        let sources = parse_sources(root.get("sources"), base)?;
        let Some(Node::List(layer_nodes)) = root.get("layers") else {
            return Err("the schema needs a list of layers".into());
        };
        if layer_nodes.is_empty() {
            return Err("the schema has no layers".into());
        }
        let mut layers = Vec::new();
        let mut features = Vec::new();
        for (index, node) in layer_nodes.iter().enumerate() {
            let at = format!("layers[{index}]");
            check_keys(
                node,
                &at,
                &["id", "buffer", "features", "tile_post_process", "style"],
            )?;
            let id = node
                .get("id")
                .and_then(Node::as_str)
                .ok_or_else(|| format!("{at}: a layer needs an id"))?
                .to_string();
            if id.is_empty() || id.len() > 64 {
                return Err(format!("{at}: a layer id must be 1 to 64 bytes"));
            }
            if layers.iter().any(|l: &LayerDef| l.id == id) {
                return Err(format!("{at}: layer {id} is listed twice"));
            }
            let at = format!("layer {id}");
            let buffer = match node.get("buffer") {
                None | Some(Node::Null) => None,
                Some(b) => {
                    Some(number_of(b).ok_or_else(|| format!("{at}: buffer must be a number"))?)
                }
            };
            let post_process = match node.get("tile_post_process") {
                None | Some(Node::Null) => merge::PostProcess::default(),
                Some(n) => merge::PostProcess::parse(n).map_err(|e| format!("{at}: {e}"))?,
            };
            let style = match node.get("style") {
                None | Some(Node::Null) => Vec::new(),
                Some(style) => {
                    crate::style_blocks::parse_style(style, &format!("layers[{index}].style"))?
                }
            };
            let layer = layers.len();
            layers.push(LayerDef {
                id: id.clone(),
                style,
                post_process,
            });
            let feature_nodes = match node.get("features") {
                Some(Node::List(items)) => items.as_slice(),
                None | Some(Node::Null) => &[],
                Some(_) => return Err(format!("{at}: features must be a list")),
            };
            for (i, feature) in feature_nodes.iter().enumerate() {
                let at = format!("{at}, features[{i}]");
                features.push(
                    parse_feature(feature, layer, buffer, &sources, &tag_mappings)
                        .map_err(|e| format!("{at}: {e}"))?,
                );
            }
        }
        let examples = match root.get("examples") {
            None | Some(Node::Null) => Vec::new(),
            Some(Node::Str(file)) => {
                let text = read_file(file).map_err(|e| format!("examples: {e}"))?;
                let node = yaml::parse(&text).map_err(|e| format!("{file}: {e}"))?;
                let list = match &node {
                    Node::Map(_) => node.get("examples").cloned().unwrap_or(Node::List(vec![])),
                    other => other.clone(),
                };
                verify::parse_examples(&list).map_err(|e| format!("{file}: {e}"))?
            }
            Some(list) => verify::parse_examples(list).map_err(|e| format!("examples: {e}"))?,
        };
        Ok(Schema {
            name,
            description: text_of("schema_description"),
            attribution: text_of("attribution"),
            version: text_of("version"),
            overlay: matches!(root.get("is_overlay"), Some(Node::Bool(true))),
            sources,
            layers,
            features,
            args,
            tag_mappings,
            languages,
            examples,
            warnings: Vec::new(),
            digest: hex::encode(&sha2::Sha256::digest(text.as_bytes())[..8]),
            loaded: std::sync::Mutex::new(None),
        })
    }
}

fn check_keys(node: &Node, at: &str, allowed: &[&str]) -> Result<(), String> {
    let Node::Map(entries) = node else {
        return Err(format!("{at} must be a map, not {}", node.kind()));
    };
    for (key, _) in entries {
        if !allowed.contains(&key.as_str()) {
            return Err(format!(
                "{at}: unknown key '{key}'; the keys are {}",
                allowed.join(", ")
            ));
        }
    }
    Ok(())
}

fn number_of(node: &Node) -> Option<f64> {
    match node {
        Node::Int(i) => Some(*i as f64),
        Node::Double(d) => Some(*d),
        Node::Str(s) => s.parse().ok(),
        _ => None,
    }
}

/// The schema's `args`, their defaults resolved in order: a default may be
/// a script that reads the arguments before it.
fn parse_args(node: Option<&Node>) -> Result<BTreeMap<String, Val>, String> {
    let mut args = BTreeMap::new();
    let Some(Node::Map(entries)) = node else {
        return Ok(args);
    };
    for (name, definition) in entries {
        let default = match definition {
            Node::Map(_)
                if definition.get("default").is_some()
                    || definition.get("description").is_some() =>
            {
                definition.get("default").cloned().unwrap_or(Node::Null)
            }
            other => other.clone(),
        };
        let value = ValueExpr::parse(&default, Output::Any)
            .map_err(|e| format!("args.{name}: {e}"))?
            .eval(&profile::ArgsScope(&args));
        args.insert(name.clone(), value);
    }
    Ok(args)
}

/// `tag_mappings`: `name: type`, or `name: {type, input}` to read another
/// tag.
fn parse_tag_mappings(node: Option<&Node>) -> Result<BTreeMap<String, TagMapping>, String> {
    let entries = match node {
        None | Some(Node::Null) => return Ok(BTreeMap::new()),
        Some(Node::Map(entries)) => entries,
        Some(_) => return Err("tag_mappings must be a map of tags to types".into()),
    };
    entries
        .iter()
        .map(|(name, value)| {
            let at = format!("tag_mappings.{name}");
            let (kind, input) = match value {
                Node::Map(_) => {
                    check_keys(value, &at, &["type", "input"])?;
                    let text = |key: &str| value.get(key).filter(|n| !n.is_null()).map(Node::text);
                    (
                        text("type").unwrap_or_else(|| "string".into()),
                        text("input"),
                    )
                }
                other => (other.text(), None),
            };
            let data_type = value::DataType::from_name(&kind)
                .ok_or_else(|| format!("{at}: unknown type '{kind}'"))?;
            let input = input.unwrap_or_else(|| name.clone());
            Ok((name.clone(), TagMapping { input, data_type }))
        })
        .collect()
}

fn parse_sources(node: Option<&Node>, base: &Path) -> Result<Vec<SourceDef>, String> {
    let Some(Node::Map(entries)) = node else {
        return Err("the schema needs its sources, such as `osm: {type: osm}`".into());
    };
    let mut sources = Vec::new();
    for (id, definition) in entries {
        let at = format!("sources.{id}");
        let kind = definition.get("type").map(Node::text).unwrap_or_default();
        let water = ["url", "local_path"].iter().any(|key| {
            definition
                .get(key)
                .is_some_and(|n| n.text().contains("water-polygons-split"))
        });
        let mut relations = None;
        let (input, file) = match kind.as_str() {
            "osm" => {
                check_keys(
                    definition,
                    &at,
                    &["type", "url", "local_path", "projection", "relations"],
                )?;
                if let Some(test) = definition.get("relations").filter(|n| !n.is_null()) {
                    let test = Cond::parse(test).map_err(|e| format!("{at}.relations: {e}"))?;
                    if !test.is_tag_test() {
                        return Err(format!(
                            "{at}.relations: test the relations' tags, without scripts"
                        ));
                    }
                    relations = Some(test);
                }
                (SourceInput::Osm, None)
            }
            "shapefile" | "geopackage" if water => {
                check_keys(
                    definition,
                    &at,
                    &["type", "url", "local_path", "projection"],
                )?;
                (SourceInput::WaterPolygons, None)
            }
            "shapefile" | "geopackage" | "geojson" | "flatgeobuf" | "geoparquet" | "csv" => (
                SourceInput::File,
                Some(files::parse_file_source(definition, &kind, base, &at)?),
            ),
            other => {
                return Err(format!(
                    "{at}: unknown source type '{other}'; the types are osm, geojson, \
                     geopackage, shapefile, flatgeobuf, geoparquet and csv"
                ));
            }
        };
        if input == SourceInput::Osm
            && sources
                .iter()
                .any(|s: &SourceDef| s.input == SourceInput::Osm)
        {
            return Err(format!("{at}: a schema reads one OSM extract"));
        }
        sources.push(SourceDef {
            id: id.clone(),
            input,
            file,
            relations,
        });
    }
    if sources.is_empty() {
        return Err("the schema needs at least one source".into());
    }
    Ok(sources)
}

fn parse_feature(
    node: &Node,
    layer: usize,
    buffer: Option<f64>,
    sources: &[SourceDef],
    tag_mappings: &BTreeMap<String, TagMapping>,
) -> Result<FeatureDef, String> {
    check_keys(
        node,
        "the feature",
        &[
            "source",
            "id",
            "min_zoom",
            "max_zoom",
            "min_size",
            "min_size_at_max_zoom",
            "tolerance",
            "tolerance_at_max_zoom",
            "geometry",
            "include_when",
            "exclude_when",
            "attributes",
            "sort_key",
            "sort_key_descending",
        ],
    )?;
    let source_ids = match node.get("source") {
        None | Some(Node::Null) => Vec::new(),
        Some(Node::List(items)) => items.iter().map(Node::text).collect(),
        Some(other) => vec![other.text()],
    };
    let source_indexes = source_ids
        .iter()
        .map(|id| {
            sources
                .iter()
                .position(|s| s.id == *id)
                .ok_or_else(|| format!("unknown source '{id}'"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let geometry = match node.get("geometry") {
        None | Some(Node::Null) => GeometryKind::Any,
        Some(g) => GeometryKind::from_name(&g.text())?,
    };
    let mut test = match node.get("include_when") {
        None => Cond::True,
        Some(n) => Cond::parse(n).map_err(|e| format!("include_when: {e}"))?,
    };
    if let Some(exclude) = node.get("exclude_when") {
        let exclude = Cond::parse(exclude).map_err(|e| format!("exclude_when: {e}"))?;
        test = Cond::And(vec![test, Cond::Not(Box::new(exclude))]);
    }
    let required_keys = test.required_keys().map(|keys| {
        let tag = |key: String| tag_mappings.get(&key).map_or(key, |m| m.input.clone());
        keys.into_iter().map(tag).collect()
    });
    let expression = |key: &str, output| -> Result<Option<ValueExpr>, String> {
        match node.get(key) {
            None | Some(Node::Null) => Ok(None),
            Some(n) => ValueExpr::parse(n, output)
                .map(Some)
                .map_err(|e| format!("{key}: {e}")),
        }
    };
    let attributes = match node.get("attributes") {
        None | Some(Node::Null) => Vec::new(),
        Some(Node::List(items)) => items
            .iter()
            .enumerate()
            .map(|(i, a)| parse_attribute(a).map_err(|e| format!("attributes[{i}]: {e}")))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("attributes must be a list".into()),
    };
    let sort_key = expression("sort_key", Output::Any)?;
    let descending = expression("sort_key_descending", Output::Any)?;
    if sort_key.is_some() && descending.is_some() {
        return Err("give sort_key or sort_key_descending, not both".into());
    }
    Ok(FeatureDef {
        layer,
        sources: source_indexes,
        geometry,
        test,
        required_keys,
        attributes,
        id: expression("id", Output::Any)?,
        min_zoom: expression("min_zoom", Output::Integer)?,
        max_zoom: expression("max_zoom", Output::Integer)?,
        min_size: expression("min_size", Output::Double)?,
        min_size_at_max_zoom: expression("min_size_at_max_zoom", Output::Double)?,
        tolerance: expression("tolerance", Output::Double)?,
        tolerance_at_max_zoom: expression("tolerance_at_max_zoom", Output::Double)?,
        buffer,
        sort_descending: descending.is_some(),
        sort_key: sort_key.or(descending),
    })
}

fn parse_attribute(node: &Node) -> Result<AttributeDef, String> {
    check_keys(
        node,
        "the attribute",
        &[
            "key",
            "include_when",
            "exclude_when",
            "min_zoom",
            "min_zoom_by_value",
            "min_tile_cover_size",
            "else",
            "value",
            "tag_value",
            "arg_value",
            "type",
            "coalesce",
        ],
    )?;
    let key = node
        .get("key")
        .filter(|k| !k.is_null())
        .map(Node::text)
        .ok_or("an attribute needs a key")?;
    if key.starts_with('_') {
        return Err(format!(
            "attribute key '{key}': keys starting with '_' are reserved for the compiler"
        ));
    }
    let tag_text = node.get("tag_value").and_then(Node::as_str);
    let per_language = languages::PerLanguage::parse(&key, tag_text)?;
    if per_language.is_some()
        && let Some(other) = ["value", "arg_value", "type", "coalesce", "else"]
            .iter()
            .find(|k| node.get(k).is_some())
    {
        return Err(format!(
            "attribute key '{key}' takes each language's tag as it is, without '{other}'"
        ));
    }
    // As Planetiler: `type: match_key` and `type: match_value` set the value;
    // another type converts whichever of coalesce, value, tag_value or
    // arg_value is given, or else the tag of the attribute's key.
    let kind = node.get("type").filter(|t| !t.is_null()).map(Node::text);
    let mut value = Vec::new();
    match kind.as_deref() {
        Some("match_key") => value.push(("value".to_string(), Node::Str("${match_key}".into()))),
        Some("match_value") => {
            value.push(("value".to_string(), Node::Str("${match_value}".into())));
        }
        _ => {
            if let Some(kind) = &kind {
                value.push(("type".to_string(), Node::Str(kind.clone())));
            }
            let source = ["coalesce", "value", "tag_value", "arg_value"]
                .into_iter()
                .find_map(|k| node.get(k).filter(|v| !v.is_null()).map(|v| (k, v.clone())));
            match source {
                Some((k, v)) => value.push((k.to_string(), v)),
                None => value.push(("tag_value".to_string(), Node::Str(key.clone()))),
            }
        }
    }
    let value = ValueExpr::parse(&Node::Map(value), Output::Any)?;
    let include = match node.get("include_when") {
        None => Cond::True,
        Some(n) => Cond::parse(n).map_err(|e| format!("include_when: {e}"))?,
    };
    let exclude = match node.get("exclude_when") {
        None => Cond::True,
        Some(n) => Cond::Not(Box::new(
            Cond::parse(n).map_err(|e| format!("exclude_when: {e}"))?,
        )),
    };
    let min_zoom = match node.get("min_zoom") {
        None | Some(Node::Null) => None,
        Some(n) => {
            let expr =
                ValueExpr::parse(n, Output::Integer).map_err(|e| format!("min_zoom: {e}"))?;
            (expr.constant() != Some(&Val::Int(0))).then_some(expr)
        }
    };
    let min_zoom_by_value = match node.get("min_zoom_by_value") {
        None | Some(Node::Null) => Vec::new(),
        Some(Node::Map(entries)) => entries
            .iter()
            .map(|(value, zoom)| match zoom {
                Node::Int(z) if (0..=255).contains(z) => Ok((value.clone(), *z as u8)),
                _ => Err(format!("min_zoom_by_value.{value} must be a zoom")),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("min_zoom_by_value must be a map".into()),
    };
    let min_tile_cover_size = match node.get("min_tile_cover_size") {
        None | Some(Node::Null) => None,
        Some(n) => Some(number_of(n).ok_or("min_tile_cover_size must be a number")?),
    }
    .filter(|_| node.get("include_when").is_some());
    Ok(AttributeDef {
        key,
        per_language,
        value,
        test: Cond::And(vec![include, exclude]),
        fallback: node.get("else").map_or(Val::Null, Node::to_val),
        min_zoom,
        min_zoom_by_value,
        min_tile_cover_size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_shortbread_schema_loads() {
        let schema = shortbread();
        assert_eq!(schema.name(), "Shortbread");
        assert_eq!(schema.layers().len(), 26);
        assert!(schema.reads_water_polygons());
        assert_eq!(schema.examples.len(), 96);
        assert!(schema.warnings.is_empty(), "{:?}", schema.warnings);
    }

    #[test]
    fn schema_errors_name_the_place() {
        let error = |yaml: &str| Schema::from_yaml(yaml).unwrap_err();
        let sources = "sources: {osm: {type: osm}}\n";
        assert!(error("layers: []").contains("sources"));
        assert!(error(&format!("{sources}layers: []")).contains("no layers"));
        assert!(
            error(&format!(
                "{sources}layers: [{{id: a, features: [{{source: x}}]}}]"
            ))
            .contains("unknown source 'x'")
        );
        assert!(
            error(&format!("{sources}layers: [{{id: a, feature: []}}]"))
                .contains("unknown key 'feature'")
        );
        assert!(
            error(&format!(
                "{sources}layers: [{{id: a, features: [{{include_when: '${{ 1 + }}'}}]}}]"
            ))
            .contains("invalid script")
        );
        assert!(
            error(&format!(
                "{sources}layers: [{{id: a, features: [{{attributes: [{{key: _x}}]}}]}}]"
            ))
            .contains("reserved")
        );
        assert!(
            error("sources: {o: {type: geopackage, url: 'https://x/a.gpkg'}}\nlayers: [{id: a}]")
                .contains("local_path")
        );
        assert!(
            error("sources: {o: {type: geojson, local_path: a.geojson, colour: red}}\nlayers: [{id: a}]")
                .contains("sources.o: unknown key 'colour'")
        );
        assert!(
            error("sources: {o: {type: kml, local_path: a.kml}}\nlayers: [{id: a}]")
                .contains("unknown source type 'kml'")
        );
    }
}
