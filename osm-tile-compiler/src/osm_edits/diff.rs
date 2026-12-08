//! What each feature of an edits file changes: its layer's features against
//! the `otc_original` rows, one [`Unit`] of object edits per changed,
//! new or deleted feature.
use super::read::{EditsFile, Feature, Original, parse_tags};
use super::{Issue, OsmType};
use geo_types::{Coord, Geometry};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// A position in units of 1e-7 degrees, the precision OSM stores and that
/// geometries are compared at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct P {
    pub lat: i32,
    pub lon: i32,
}

impl P {
    pub fn from_coord(coord: Coord<f64>) -> Self {
        Self {
            lat: (coord.y * 1e7).round() as i32,
            lon: (coord.x * 1e7).round() as i32,
        }
    }

    fn distance2(self, other: Self) -> i128 {
        let dlat = i128::from(self.lat) - i128::from(other.lat);
        let dlon = i128::from(self.lon) - i128::from(other.lon);
        dlat * dlat + dlon * dlon
    }
}

/// A way's node: one the extract holds, or a new one at a position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum NodeRef {
    Existing(i64),
    New(P),
}

pub(super) type TagMap = BTreeMap<String, String>;

/// Tags set and removed.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct TagOps {
    pub set: TagMap,
    pub remove: BTreeSet<String>,
}

impl TagOps {
    /// What turns `from` into `to`.
    pub fn between(from: &TagMap, to: &TagMap) -> Self {
        Self {
            set: to
                .iter()
                .filter(|(key, value)| from.get(*key) != Some(*value))
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            remove: from
                .keys()
                .filter(|key| !to.contains_key(*key))
                .cloned()
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.set.is_empty() && self.remove.is_empty()
    }

    pub fn apply(&self, tags: &mut TagMap) {
        for key in &self.remove {
            tags.remove(key);
        }
        for (key, value) in &self.set {
            tags.insert(key.clone(), value.clone());
        }
    }

    /// Whether `other` sets or removes no key this one sets differently.
    pub fn agrees(&self, other: &Self) -> bool {
        self.set.iter().all(|(key, value)| {
            !other.remove.contains(key) && other.set.get(key).is_none_or(|v| v == value)
        }) && self.remove.iter().all(|key| !other.set.contains_key(key))
    }

    pub fn merge(&mut self, other: &Self) {
        self.set
            .extend(other.set.iter().map(|(k, v)| (k.clone(), v.clone())));
        self.remove.extend(other.remove.iter().cloned());
    }
}

/// The edit of one object the extract holds.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Edit {
    pub tags: TagOps,
    /// A node's new position.
    pub position: Option<P>,
    /// A way's new nodes.
    pub nodes: Option<Vec<NodeRef>>,
    pub delete: bool,
}

impl Edit {
    /// Whether the two can both be applied.
    pub fn agrees(&self, other: &Self) -> bool {
        if self.delete || other.delete {
            return self.delete == other.delete;
        }
        self.tags.agrees(&other.tags)
            && (self.position.is_none()
                || other.position.is_none()
                || self.position == other.position)
            && (self.nodes.is_none() || other.nodes.is_none() || self.nodes == other.nodes)
    }

    pub fn merge(&mut self, other: &Self) {
        self.tags.merge(&other.tags);
        self.position = self.position.or(other.position);
        if self.nodes.is_none() {
            self.nodes.clone_from(&other.nodes);
        }
        self.delete |= other.delete;
    }
}

#[derive(Debug, Clone)]
pub(super) struct NewWay {
    pub nodes: Vec<NodeRef>,
    pub tags: TagMap,
}

#[derive(Debug, Clone)]
pub(super) struct NewRelation {
    /// Ways of the unit's `new_ways`, with their roles.
    pub members: Vec<(usize, &'static str)>,
    pub tags: TagMap,
}

/// What one feature of one file changes, applied whole or not at all.
#[derive(Debug, Clone)]
pub(super) struct Unit {
    pub file: usize,
    pub layer: String,
    /// The feature's object; `None` for a new feature.
    pub subject: Option<(OsmType, i64)>,
    pub edits: BTreeMap<(OsmType, i64), Edit>,
    pub new_points: Vec<(P, TagMap)>,
    pub new_ways: Vec<NewWay>,
    pub new_relations: Vec<NewRelation>,
    /// Nodes the edit may leave unused, deleted if it does and they have
    /// no tags.
    pub orphans: Vec<i64>,
    /// A way whose geometry changed, and the nodes it had when exported:
    /// the edit is applied only if the extract's way still has them.
    pub way_nodes_before: Option<(i64, Vec<i64>)>,
}

impl Unit {
    fn new(file: usize, layer: &str, subject: Option<(OsmType, i64)>) -> Self {
        Self {
            file,
            layer: layer.to_string(),
            subject,
            edits: BTreeMap::new(),
            new_points: Vec::new(),
            new_ways: Vec::new(),
            new_relations: Vec::new(),
            orphans: Vec::new(),
            way_nodes_before: None,
        }
    }

    fn is_empty(&self) -> bool {
        self.edits.is_empty()
            && self.new_points.is_empty()
            && self.new_ways.is_empty()
            && self.new_relations.is_empty()
    }
}

/// The positions new vertices may take from known nodes: those of the
/// candidates' geometries that their originals lack.
pub(super) fn new_positions(files: &[EditsFile]) -> HashSet<P> {
    let mut wanted = HashSet::new();
    for candidate in files
        .iter()
        .flat_map(|f| &f.layers)
        .flat_map(|l| &l.candidates)
    {
        let Some(geometry) = &candidate.feature.geometry else {
            continue;
        };
        let before: HashSet<P> = candidate
            .original
            .as_ref()
            .and_then(|o| o.geometry.as_ref())
            .map(|g| Shape::of(g).positions().into_iter().flatten().collect())
            .unwrap_or_default();
        wanted.extend(
            Shape::of(geometry)
                .positions()
                .into_iter()
                .flatten()
                .filter(|p| !before.contains(p)),
        );
    }
    wanted
}

/// A geometry in positions: what edits are compared and built from.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Shape {
    Point(P),
    Line(Vec<P>),
    Lines(Vec<Vec<P>>),
    /// Polygons, each its rings, outer first; rings are closed.
    Polygons(Vec<Vec<Vec<P>>>),
    Empty,
    Other,
}

impl Shape {
    pub fn of(geometry: &Geometry<f64>) -> Self {
        let line = |l: &geo_types::LineString<f64>| l.0.iter().map(|c| P::from_coord(*c)).collect();
        let polygon = |p: &geo_types::Polygon<f64>| {
            std::iter::once(p.exterior())
                .chain(p.interiors())
                .map(|ring| {
                    let mut ring: Vec<P> = line(ring);
                    if ring.first() != ring.last() {
                        ring.push(ring[0]);
                    }
                    ring
                })
                .collect::<Vec<_>>()
        };
        match geometry {
            Geometry::Point(p) => Self::Point(P::from_coord(p.0)),
            Geometry::MultiPoint(m) if m.0.len() == 1 => Self::Point(P::from_coord(m.0[0].0)),
            Geometry::MultiPoint(m) if m.0.is_empty() => Self::Empty,
            Geometry::LineString(l) if l.0.is_empty() => Self::Empty,
            Geometry::LineString(l) => Self::Line(line(l)),
            Geometry::MultiLineString(m) => match m.0.as_slice() {
                [] => Self::Empty,
                [only] => Self::Line(line(only)),
                many => Self::Lines(many.iter().map(line).collect()),
            },
            Geometry::Polygon(p) if p.exterior().0.is_empty() => Self::Empty,
            Geometry::Polygon(p) => Self::Polygons(vec![polygon(p)]),
            Geometry::MultiPolygon(m) if m.0.is_empty() => Self::Empty,
            Geometry::MultiPolygon(m) => Self::Polygons(m.0.iter().map(polygon).collect()),
            _ => Self::Other,
        }
    }

    /// Every point, line and ring's positions.
    pub fn positions(&self) -> Vec<Vec<P>> {
        match self {
            Self::Point(p) => vec![vec![*p]],
            _ => self.lines().into_iter().map(<[P]>::to_vec).collect(),
        }
    }

    /// Every line and ring.
    fn lines(&self) -> Vec<&[P]> {
        match self {
            Self::Line(line) => vec![line.as_slice()],
            Self::Lines(lines) => lines.iter().map(Vec::as_slice).collect(),
            Self::Polygons(polygons) => polygons.iter().flatten().map(Vec::as_slice).collect(),
            _ => Vec::new(),
        }
    }

    /// The one ring of a polygon without holes.
    fn single_ring(&self) -> Option<&[P]> {
        match self {
            Self::Polygons(polygons) => match polygons.as_slice() {
                [rings] if rings.len() == 1 => Some(&rings[0]),
                _ => None,
            },
            _ => None,
        }
    }
}

/// The units of one file, and the features it skips.
pub(super) fn diff_file(
    index: usize,
    file: &EditsFile,
    snap: &HashMap<P, i64>,
    issues: &mut Vec<Issue>,
) -> Vec<Unit> {
    let mut units = Vec::new();
    for layer in &file.layers {
        for candidate in &layer.candidates {
            let feature = &candidate.feature;
            let issue = |kind: Option<OsmType>, id: Option<i64>, reason: String| Issue {
                file: index,
                layer: layer.name.clone(),
                osm_type: kind,
                osm_id: id,
                reason,
            };
            let kind = feature.osm_type.as_deref().and_then(OsmType::parse);
            let result = match (feature.osm_id, kind) {
                (None, _) => new_feature(index, &layer.name, feature, snap),
                (Some(id), None) => Err(issue(
                    None,
                    Some(id),
                    format!(
                        "feature {}: osm_type must be node, way or relation, got {:?}",
                        feature.fid,
                        feature.osm_type.as_deref().unwrap_or("NULL")
                    ),
                )),
                (Some(id), Some(kind)) if candidate.duplicate => Err(issue(
                    Some(kind),
                    Some(id),
                    format!(
                        "feature {} has the osm_type and osm_id of another feature of the \
                         layer; to add a copy, empty its osm_id",
                        feature.fid
                    ),
                )),
                (Some(id), Some(kind)) => match &candidate.original {
                    None => Err(issue(
                        Some(kind),
                        Some(id),
                        format!(
                            "feature {}: {} {id} has no otc_original row in this layer; to \
                             add it as a new feature, empty its osm_id",
                            feature.fid,
                            kind.name()
                        ),
                    )),
                    Some(original) => changed_feature(
                        index,
                        &layer.name,
                        feature,
                        kind,
                        id,
                        original,
                        snap,
                        issues,
                    ),
                },
            };
            match result {
                Ok(Some(unit)) => units.push(unit),
                Ok(None) => {}
                Err(issue) => issues.push(issue),
            }
        }
        for deleted in &layer.deleted {
            let key = (deleted.kind, deleted.id);
            let mut unit = Unit::new(index, &layer.name, Some(key));
            unit.edits.insert(
                key,
                Edit {
                    delete: true,
                    ..Edit::default()
                },
            );
            if deleted.kind == OsmType::Way {
                unit.orphans = deleted
                    .node_refs
                    .iter()
                    .flatten()
                    .flatten()
                    .copied()
                    .collect();
            }
            units.push(unit);
        }
    }
    units
}

/// A feature's tags now: its `tags` JSON (or, in a layer without one, the
/// original's tags), with each tag column that differs from the original
/// over it. A NULL column where the original had the tag removes it.
fn edited_tags(feature: &Feature, original: Option<&Original>) -> Result<TagMap, String> {
    let mut tags = match &feature.tags {
        Some(Some(json)) => parse_tags(json)?,
        Some(None) if original.is_some_and(|o| !o.tags.is_empty()) => {
            return Err("its tags column is NULL; write {} in it to remove every tag".into());
        }
        Some(None) => TagMap::new(),
        None => original.map(|o| o.tags.clone()).unwrap_or_default(),
    };
    for (key, value) in &feature.columns {
        match original {
            None => {
                if let Some(value) = value {
                    tags.insert(key.clone(), value.clone());
                }
            }
            Some(original) => {
                if value.as_ref() != original.tags.get(key) {
                    match value {
                        Some(value) => tags.insert(key.clone(), value.clone()),
                        None => tags.remove(key),
                    };
                }
            }
        }
    }
    Ok(tags)
}

#[allow(clippy::too_many_arguments)]
fn changed_feature(
    file: usize,
    layer: &str,
    feature: &Feature,
    kind: OsmType,
    id: i64,
    original: &Original,
    snap: &HashMap<P, i64>,
    issues: &mut Vec<Issue>,
) -> Result<Option<Unit>, Issue> {
    let issue = |reason: String| Issue {
        file,
        layer: layer.to_string(),
        osm_type: Some(kind),
        osm_id: Some(id),
        reason,
    };
    let tags = edited_tags(feature, Some(original)).map_err(issue)?;
    let ops = TagOps::between(&original.tags, &tags);
    let before = original.geometry.as_ref().map_or(Shape::Empty, Shape::of);
    let after = feature.geometry.as_ref().map_or(Shape::Empty, Shape::of);
    let mut unit = Unit::new(file, layer, Some((kind, id)));
    let mut edit = Edit {
        tags: ops,
        ..Edit::default()
    };
    if before != after {
        let geometry_issue = match (kind, &after) {
            (_, Shape::Empty) => Some(
                "its geometry was removed, which is not applied; delete the feature to \
                 delete the object"
                    .to_string(),
            ),
            (OsmType::Relation, _) => Some(
                "relation geometry edits are not applied; edit the member ways in the lines \
                 or polygons layer instead"
                    .to_string(),
            ),
            (OsmType::Node, Shape::Point(p)) => {
                edit.position = Some(*p);
                None
            }
            (OsmType::Node, _) => Some("a node's geometry must stay a point".to_string()),
            (OsmType::Way, _) => match reshape_way(&before, &after, original, snap) {
                Ok(reshaped) => {
                    for (node, p) in reshaped.moved {
                        unit.edits.insert(
                            (OsmType::Node, node),
                            Edit {
                                position: Some(p),
                                ..Edit::default()
                            },
                        );
                    }
                    unit.orphans = reshaped.removed;
                    unit.way_nodes_before = Some((
                        id,
                        original
                            .node_refs
                            .iter()
                            .flatten()
                            .flatten()
                            .copied()
                            .collect(),
                    ));
                    edit.nodes = Some(reshaped.nodes);
                    None
                }
                Err(reason) => Some(reason),
            },
        };
        if let Some(reason) = geometry_issue {
            if kind == OsmType::Relation || edit.tags.is_empty() {
                issues.push(issue(reason));
            } else {
                // The tags are a separate edit and still apply.
                issues.push(issue(format!("{reason} (its tag edits are applied)")));
            }
        }
    }
    if edit != Edit::default() {
        unit.edits.insert((kind, id), edit);
    }
    Ok((!unit.is_empty()).then_some(unit))
}

/// A way's nodes after a geometry edit.
#[derive(Debug, PartialEq)]
pub(super) struct Reshaped {
    pub nodes: Vec<NodeRef>,
    /// Nodes kept at a new position.
    pub moved: Vec<(i64, P)>,
    /// Nodes no longer in the way.
    pub removed: Vec<i64>,
}

fn reshape_way(
    before: &Shape,
    after: &Shape,
    original: &Original,
    snap: &HashMap<P, i64>,
) -> Result<Reshaped, String> {
    let refs = match original.node_refs.as_deref() {
        Some([refs]) => refs,
        _ => return Err("otc_original holds no node_refs for this way".into()),
    };
    let (old, new, closed) = match (before, after) {
        (Shape::Line(old), Shape::Line(new)) => (old.as_slice(), new.as_slice(), false),
        (Shape::Line(_), _) => return Err("a way's geometry must stay one line".into()),
        (Shape::Polygons(_), _) => match (before.single_ring(), after.single_ring()) {
            (Some(old), Some(new)) => (old, new, true),
            (Some(_), None) => {
                return Err(
                    "a closed way's polygon cannot gain holes or more parts; draw \
                     those as new features"
                        .into(),
                );
            }
            _ => return Err("the original geometry is not a way's".into()),
        },
        _ => return Err("the original geometry is not a way's".into()),
    };
    if old.len() != refs.len() {
        return Err("otc_original's node_refs do not match its geometry".into());
    }
    let reshaped = reshape(refs, old, new, closed, snap);
    let distinct: HashSet<_> = reshaped.nodes.iter().collect();
    if closed && distinct.len() < 3 {
        return Err("the edited polygon has fewer than three corners".into());
    }
    if distinct.len() < 2 {
        return Err("the edited line has fewer than two vertices".into());
    }
    Ok(reshaped)
}

/// The nodes of a way whose positions were `old` (with ids `refs`) and are
/// now `new`: vertices whose positions are unchanged keep their nodes,
/// matched in order along the line (a longest common subsequence). Between
/// those, a new vertex on a node the files know (another way's, snapped to)
/// reuses it; the others take over the old vertices there in order, as
/// moved nodes, where there are old vertices left; the rest are new nodes.
/// A closed way's ring may start at another vertex than before.
pub(super) fn reshape(
    refs: &[i64],
    old: &[P],
    new: &[P],
    closed: bool,
    snap: &HashMap<P, i64>,
) -> Reshaped {
    let mut refs = refs.to_vec();
    let mut old = old.to_vec();
    let mut new = new.to_vec();
    if closed {
        if old.len() > 1 && refs.first() == refs.last() {
            old.pop();
            refs.pop();
        }
        if new.len() > 1 && new.first() == new.last() {
            new.pop();
        }
        if let (Some(&first_old), Some(&first_new)) = (old.first(), new.first())
            && first_old != first_new
        {
            if let Some(at) = new.iter().position(|p| *p == first_old) {
                new.rotate_left(at);
            } else if let Some(at) = old.iter().position(|p| *p == first_new) {
                old.rotate_left(at);
                refs.rotate_left(at);
            }
        }
    }
    let matches = lcs(&old, &new);
    let mut nodes = Vec::with_capacity(new.len() + 1);
    let mut moved = Vec::new();
    let mut removed = Vec::new();
    let (mut i, mut j) = (0, 0);
    for (mi, mj) in matches.into_iter().chain([(old.len(), new.len())]) {
        // The gap old[i..mi], new[j..mj].
        let mut free_new = Vec::new();
        let mut gap = Vec::with_capacity(mj - j);
        for (k, &p) in new[j..mj].iter().enumerate() {
            match snap.get(&p) {
                Some(&id) => gap.push(Some(NodeRef::Existing(id))),
                None => {
                    gap.push(None);
                    free_new.push(k);
                }
            }
        }
        let free_old: Vec<usize> = (i..mi).collect();
        let pairs = pair_in_order(
            &free_old.iter().map(|&o| old[o]).collect::<Vec<_>>(),
            &free_new.iter().map(|&k| new[j + k]).collect::<Vec<_>>(),
        );
        let mut paired_old = vec![false; free_old.len()];
        for (a, b) in pairs {
            let id = refs[free_old[a]];
            let p = new[j + free_new[b]];
            gap[free_new[b]] = Some(NodeRef::Existing(id));
            moved.push((id, p));
            paired_old[a] = true;
        }
        for (k, slot) in gap.into_iter().enumerate() {
            nodes.push(slot.unwrap_or(NodeRef::New(new[j + k])));
        }
        for (a, &o) in free_old.iter().enumerate() {
            if !paired_old[a] {
                removed.push(refs[o]);
            }
        }
        if mi < old.len() {
            nodes.push(NodeRef::Existing(refs[mi]));
        }
        i = mi + 1;
        j = mj + 1;
    }
    nodes.dedup();
    if closed && let Some(&first) = nodes.first() {
        if nodes.len() > 1 && nodes.last() == Some(&first) {
            nodes.pop();
        }
        nodes.push(first);
    }
    // A node removed from one place may still be in the way elsewhere.
    let kept: HashSet<i64> = nodes
        .iter()
        .filter_map(|n| match n {
            NodeRef::Existing(id) => Some(*id),
            NodeRef::New(_) => None,
        })
        .collect();
    removed.retain(|id| !kept.contains(id));
    removed.sort_unstable();
    removed.dedup();
    Reshaped {
        nodes,
        moved,
        removed,
    }
}

/// The pairs `(i, j)` of a longest common subsequence of `a` and `b`, in
/// order.
fn lcs(a: &[P], b: &[P]) -> Vec<(usize, usize)> {
    let (n, m) = (a.len(), b.len());
    // Common ends first, which most edits leave long.
    let mut start = 0;
    while start < n && start < m && a[start] == b[start] {
        start += 1;
    }
    let mut end = 0;
    while end < n - start && end < m - start && a[n - 1 - end] == b[m - 1 - end] {
        end += 1;
    }
    let (a_mid, b_mid) = (&a[start..n - end], &b[start..m - end]);
    let (rows, cols) = (a_mid.len(), b_mid.len());
    let mut table = vec![0u32; (rows + 1) * (cols + 1)];
    let at = |i: usize, j: usize| i * (cols + 1) + j;
    for i in (0..rows).rev() {
        for j in (0..cols).rev() {
            table[at(i, j)] = if a_mid[i] == b_mid[j] {
                table[at(i + 1, j + 1)] + 1
            } else {
                table[at(i + 1, j)].max(table[at(i, j + 1)])
            };
        }
    }
    let mut pairs: Vec<(usize, usize)> = (0..start).map(|k| (k, k)).collect();
    let (mut i, mut j) = (0, 0);
    while i < rows && j < cols {
        if a_mid[i] == b_mid[j] {
            pairs.push((start + i, start + j));
            i += 1;
            j += 1;
        } else if table[at(i + 1, j)] >= table[at(i, j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs.extend((0..end).rev().map(|k| (n - 1 - k, m - 1 - k)));
    pairs
}

/// As many order-keeping pairs of `old` and `new` positions as the shorter
/// list holds, nearest overall.
fn pair_in_order(old: &[P], new: &[P]) -> Vec<(usize, usize)> {
    let (k, m) = (old.len(), new.len());
    if k == 0 || m == 0 {
        return Vec::new();
    }
    if k == m {
        return (0..k).map(|i| (i, i)).collect();
    }
    // cost[i][j]: the least distance pairing old[i..] with new[j..], pairing
    // min(k - i, m - j) of them.
    let mut cost = vec![0i128; (k + 1) * (m + 1)];
    let at = |i: usize, j: usize| i * (m + 1) + j;
    for i in (0..k).rev() {
        for j in (0..m).rev() {
            let pair = old[i].distance2(new[j]) + cost[at(i + 1, j + 1)];
            cost[at(i, j)] = match (k - i).cmp(&(m - j)) {
                std::cmp::Ordering::Equal => pair,
                std::cmp::Ordering::Greater => pair.min(cost[at(i + 1, j)]),
                std::cmp::Ordering::Less => pair.min(cost[at(i, j + 1)]),
            };
        }
    }
    let mut pairs = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < k && j < m {
        let pair = old[i].distance2(new[j]) + cost[at(i + 1, j + 1)];
        if pair == cost[at(i, j)] {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if k - i > m - j {
            i += 1;
        } else {
            j += 1;
        }
    }
    pairs
}

/// Keys that make a closed way an area, as `osm-layers` decides.
fn is_area(tags: &TagMap) -> bool {
    if let Some(area) = tags.get("area") {
        return area != "no";
    }
    let tags: osm_pbf_ingest::Tags = tags.iter().collect();
    crate::osm_layers::area_tags(&tags)
}

fn new_feature(
    file: usize,
    layer: &str,
    feature: &Feature,
    snap: &HashMap<P, i64>,
) -> Result<Option<Unit>, Issue> {
    let issue = |reason: String| Issue {
        file,
        layer: layer.to_string(),
        osm_type: None,
        osm_id: None,
        reason: format!("new feature {}: {reason}", feature.fid),
    };
    let mut tags = edited_tags(feature, None).map_err(issue)?;
    if tags.is_empty() {
        return Err(issue("it has no tags".into()));
    }
    if layer == "routes" {
        return Err(issue("new routes are not created".into()));
    }
    let refs = |line: &[P]| -> Vec<NodeRef> {
        let mut nodes: Vec<NodeRef> = line
            .iter()
            .map(|p| {
                snap.get(p)
                    .map_or(NodeRef::New(*p), |&id| NodeRef::Existing(id))
            })
            .collect();
        nodes.dedup();
        nodes
    };
    let mut unit = Unit::new(file, layer, None);
    let shape = feature.geometry.as_ref().map_or(Shape::Empty, Shape::of);
    match &shape {
        Shape::Point(p) => unit.new_points.push((*p, tags)),
        Shape::Line(_) | Shape::Lines(_) => {
            for line in shape.lines() {
                let nodes = refs(line);
                if nodes.iter().collect::<HashSet<_>>().len() < 2 {
                    return Err(issue("a line needs two vertices".into()));
                }
                unit.new_ways.push(NewWay {
                    nodes,
                    tags: tags.clone(),
                });
            }
        }
        Shape::Polygons(polygons) => {
            for ring in polygons.iter().flatten() {
                if ring.iter().collect::<HashSet<_>>().len() < 3 {
                    return Err(issue("a polygon ring needs three corners".into()));
                }
            }
            if let Some(ring) = shape.single_ring() {
                if !is_area(&tags) {
                    tags.insert("area".into(), "yes".into());
                }
                unit.new_ways.push(NewWay {
                    nodes: refs(ring),
                    tags,
                });
            } else {
                let mut members = Vec::new();
                for rings in polygons {
                    for (index, ring) in rings.iter().enumerate() {
                        members.push((
                            unit.new_ways.len(),
                            if index == 0 { "outer" } else { "inner" },
                        ));
                        unit.new_ways.push(NewWay {
                            nodes: refs(ring),
                            tags: TagMap::new(),
                        });
                    }
                }
                tags.insert("type".into(), "multipolygon".into());
                unit.new_relations.push(NewRelation { members, tags });
            }
        }
        Shape::Empty => return Err(issue("it has no geometry".into())),
        Shape::Other => return Err(issue("its geometry type is not read".into())),
    }
    Ok(Some(unit))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: i32) -> P {
        P { lat: 0, lon: x }
    }

    #[test]
    fn a_moved_vertex_keeps_its_node_and_an_inserted_one_is_new() {
        let old = [p(0), p(10), p(20), p(30)];
        let refs = [1, 2, 3, 4];
        let new = [p(0), p(11), p(15), p(20), p(30)];
        let reshaped = reshape(&refs, &old, &new, false, &HashMap::new());
        assert_eq!(
            reshaped.nodes,
            [
                NodeRef::Existing(1),
                NodeRef::Existing(2),
                NodeRef::New(p(15)),
                NodeRef::Existing(3),
                NodeRef::Existing(4)
            ]
        );
        assert_eq!(reshaped.moved, [(2, p(11))]);
        assert!(reshaped.removed.is_empty());
    }

    #[test]
    fn a_removed_vertex_leaves_and_a_snapped_one_reuses_the_node() {
        let old = [p(0), p(10), p(20)];
        let snap = HashMap::from([(p(5), 99)]);
        let reshaped = reshape(&[1, 2, 3], &old, &[p(0), p(5), p(20)], false, &snap);
        assert_eq!(
            reshaped.nodes,
            [
                NodeRef::Existing(1),
                NodeRef::Existing(99),
                NodeRef::Existing(3)
            ]
        );
        assert_eq!(reshaped.removed, [2]);
        assert!(reshaped.moved.is_empty());
    }

    #[test]
    fn a_ring_may_start_elsewhere() {
        let old = [p(0), p(10), p(20), p(30), p(0)];
        let refs = [1, 2, 3, 4, 1];
        // The first corner deleted; QGIS starts the ring at the next one.
        let new = [p(10), p(20), p(30), p(10)];
        let reshaped = reshape(&refs, &old, &new, true, &HashMap::new());
        assert_eq!(
            reshaped.nodes,
            [
                NodeRef::Existing(2),
                NodeRef::Existing(3),
                NodeRef::Existing(4),
                NodeRef::Existing(2)
            ]
        );
        assert_eq!(reshaped.removed, [1]);
    }

    #[test]
    fn pairs_keep_order_and_pick_the_nearest() {
        assert_eq!(pair_in_order(&[p(10)], &[p(0), p(9), p(30)]), [(0, 1)]);
        assert_eq!(pair_in_order(&[p(0), p(100)], &[p(98)]), [(1, 0)]);
    }

    #[test]
    fn tag_ops_agree_unless_a_key_differs() {
        let a = TagOps::between(
            &TagMap::from([("name".into(), "A".into())]),
            &TagMap::from([("name".into(), "B".into())]),
        );
        let mut b = TagOps::default();
        b.set.insert("field:status".into(), "closed".into());
        assert!(a.agrees(&b) && b.agrees(&a));
        let mut c = TagOps::default();
        c.remove.insert("name".into());
        assert!(!a.agrees(&c) && !c.agrees(&a));
    }
}
