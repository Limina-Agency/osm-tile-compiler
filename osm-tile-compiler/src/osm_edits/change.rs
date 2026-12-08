//! The OSM change the settled units make: each edit applied to the object
//! as the extract holds it, new objects with negative ids, and what the
//! edits leave unused deleted.
use super::context::{Context, Member};
use super::diff::{Edit, NodeRef, P, TagMap, Unit};
use super::ids::IdScan;
use super::{Issue, OsmType};
use std::collections::{BTreeMap, HashMap, HashSet};

/// An object as a change writes it.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Object {
    Node {
        id: i64,
        position: P,
        tags: TagMap,
    },
    Way {
        id: i64,
        nodes: Vec<i64>,
        tags: TagMap,
    },
    Relation {
        id: i64,
        members: Vec<Member>,
        tags: TagMap,
    },
}

impl Object {
    pub fn kind(&self) -> OsmType {
        match self {
            Self::Node { .. } => OsmType::Node,
            Self::Way { .. } => OsmType::Way,
            Self::Relation { .. } => OsmType::Relation,
        }
    }

    pub fn id(&self) -> i64 {
        match self {
            Self::Node { id, .. } | Self::Way { id, .. } | Self::Relation { id, .. } => *id,
        }
    }

    pub fn tags(&self) -> &TagMap {
        match self {
            Self::Node { tags, .. } | Self::Way { tags, .. } | Self::Relation { tags, .. } => tags,
        }
    }

    fn tags_mut(&mut self) -> &mut TagMap {
        match self {
            Self::Node { tags, .. } | Self::Way { tags, .. } | Self::Relation { tags, .. } => tags,
        }
    }

    /// The objects it refers to.
    pub fn references(&self) -> Vec<(OsmType, i64)> {
        match self {
            Self::Node { .. } => Vec::new(),
            Self::Way { nodes, .. } => nodes.iter().map(|n| (OsmType::Node, *n)).collect(),
            Self::Relation { members, .. } => members.iter().map(|m| (m.kind, m.id)).collect(),
        }
    }

    /// The object without its tags: its position, nodes or members.
    fn same_shape(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Node { position: a, .. }, Self::Node { position: b, .. }) => a == b,
            (Self::Way { nodes: a, .. }, Self::Way { nodes: b, .. }) => a == b,
            (Self::Relation { members: a, .. }, Self::Relation { members: b, .. }) => a == b,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Modified {
    pub before: Object,
    pub after: Object,
}

/// Objects created (negative ids), modified and deleted, each list in
/// type then id order.
#[derive(Debug, Clone, Default)]
pub(super) struct Change {
    pub create: Vec<Object>,
    pub modify: Vec<Modified>,
    pub delete: Vec<Object>,
}

/// Where a note or skip about an object comes from.
type Origin = (usize, String);

/// What [`build`] gives.
pub(super) struct Built {
    pub change: Change,
    pub notes: Vec<Issue>,
}

/// Units that cannot apply to the extract as it is, with the reason.
pub(super) fn check(unit: &Unit, context: &Context, ids: &IdScan) -> Result<(), String> {
    for (&(kind, id), edit) in &unit.edits {
        let present = match kind {
            OsmType::Node => ids.positions.contains_key(&id),
            OsmType::Way => context.ways.contains_key(&id),
            OsmType::Relation => context.relations.contains_key(&id),
        };
        if !present {
            return Err(format!("{} {id} is not in the extract", kind.name()));
        }
        let parents = context.parents.get(&(kind, id)).filter(|p| !p.is_empty());
        if edit.delete
            && let Some(parents) = parents
        {
            let used_by_ways =
                kind == OsmType::Node && context.node_users.get(&id).is_some_and(|u| !u.is_empty());
            if !used_by_ways {
                return Err(format!(
                    "{} {id} is a member of relation {}; delete it there first",
                    kind.name(),
                    list(parents)
                ));
            }
        }
    }
    let existing = unit
        .edits
        .values()
        .filter_map(|e| e.nodes.as_ref())
        .flatten()
        .chain(unit.new_ways.iter().flat_map(|w| &w.nodes));
    for node in existing {
        if let NodeRef::Existing(id) = node
            && !ids.positions.contains_key(id)
        {
            return Err(format!("node {id} is not in the extract"));
        }
    }
    if let Some((way, before)) = &unit.way_nodes_before
        && context.ways.get(way).map(|(nodes, _)| nodes) != Some(before)
    {
        return Err(format!(
            "way {way} has other nodes in the extract than when the layers were \
             extracted; extract them again"
        ));
    }
    Ok(())
}

fn list(ids: &[i64]) -> String {
    ids.iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// New ids, negative, by type.
struct NewIds {
    next: [i64; 3],
    /// New vertices by position.
    vertices: HashMap<P, i64>,
}

impl NewIds {
    fn take(&mut self, kind: OsmType) -> i64 {
        let slot = &mut self.next[kind.index()];
        *slot -= 1;
        *slot
    }
}

/// The change the units make to the extract.
pub(super) fn build(units: &[Unit], context: &Context, ids: &IdScan) -> Built {
    let mut notes = Vec::new();
    // Every unit's edits, merged: they agree, as conflicts were settled.
    let mut edits: BTreeMap<(OsmType, i64), Edit> = BTreeMap::new();
    let mut origin: HashMap<(OsmType, i64), Origin> = HashMap::new();
    for unit in units {
        for (key, edit) in &unit.edits {
            edits.entry(*key).or_default().merge(edit);
            origin
                .entry(*key)
                .or_insert_with(|| (unit.file, unit.layer.clone()));
        }
    }
    let mut new_ids = NewIds {
        next: [0; 3],
        vertices: HashMap::new(),
    };
    let mut created_vertices = Vec::new();
    let mut resolve = |nodes: &[NodeRef], new_ids: &mut NewIds| -> Vec<i64> {
        let mut resolved: Vec<i64> = nodes
            .iter()
            .map(|node| match node {
                NodeRef::Existing(id) => *id,
                NodeRef::New(p) => {
                    if let Some(id) = new_ids.vertices.get(p) {
                        return *id;
                    }
                    let id = new_ids.take(OsmType::Node);
                    new_ids.vertices.insert(*p, id);
                    created_vertices.push(Object::Node {
                        id,
                        position: *p,
                        tags: TagMap::new(),
                    });
                    id
                }
            })
            .collect();
        resolved.dedup();
        resolved
    };

    // The ways after the change, and the new objects.
    let mut way_nodes: HashMap<i64, Vec<i64>> = HashMap::new();
    for (&(kind, id), edit) in &edits {
        if kind == OsmType::Way
            && let Some(nodes) = &edit.nodes
        {
            way_nodes.insert(id, resolve(nodes, &mut new_ids));
        }
    }
    let mut create = Vec::new();
    for unit in units {
        for (p, tags) in &unit.new_points {
            create.push(Object::Node {
                id: new_ids.take(OsmType::Node),
                position: *p,
                tags: tags.clone(),
            });
        }
        let mut way_ids = Vec::new();
        for way in &unit.new_ways {
            let id = new_ids.take(OsmType::Way);
            way_ids.push(id);
            create.push(Object::Way {
                id,
                nodes: resolve(&way.nodes, &mut new_ids),
                tags: way.tags.clone(),
            });
        }
        for relation in &unit.new_relations {
            create.push(Object::Relation {
                id: new_ids.take(OsmType::Relation),
                members: relation
                    .members
                    .iter()
                    .map(|(way, role)| Member {
                        kind: OsmType::Way,
                        id: way_ids[*way],
                        role: (*role).to_string(),
                    })
                    .collect(),
                tags: relation.tags.clone(),
            });
        }
    }
    create.extend(created_vertices);

    // Which ways use a node after the change.
    let deleted = |kind: OsmType, id: i64| edits.get(&(kind, id)).is_some_and(|e| e.delete);
    let mut used_in_change: HashMap<i64, Vec<i64>> = HashMap::new();
    for (&way, nodes) in &way_nodes {
        for node in nodes {
            used_in_change.entry(*node).or_default().push(way);
        }
    }
    for object in &create {
        if let Object::Way { id, nodes, .. } = object {
            for node in nodes {
                used_in_change.entry(*node).or_default().push(*id);
            }
        }
    }
    let users_after = |node: i64| -> Vec<i64> {
        let mut users: Vec<i64> = context
            .node_users
            .get(&node)
            .into_iter()
            .flatten()
            .copied()
            .filter(|way| !deleted(OsmType::Way, *way) && !way_nodes.contains_key(way))
            .chain(used_in_change.get(&node).into_iter().flatten().copied())
            .collect();
        users.sort_unstable();
        users.dedup();
        users
    };
    let in_relation = |kind: OsmType, id: i64| {
        context
            .parents
            .get(&(kind, id))
            .is_some_and(|parents| parents.iter().any(|r| !deleted(OsmType::Relation, *r)))
    };

    let mut modify = Vec::new();
    let mut delete = Vec::new();
    let node_object = |id: i64| Object::Node {
        id,
        position: ids.positions[&id],
        tags: context.node_tags.get(&id).cloned().unwrap_or_default(),
    };
    for (&(kind, id), edit) in &edits {
        let before = match kind {
            OsmType::Node => node_object(id),
            OsmType::Way => {
                let (nodes, tags) = &context.ways[&id];
                Object::Way {
                    id,
                    nodes: nodes.clone(),
                    tags: tags.clone(),
                }
            }
            OsmType::Relation => {
                let (members, tags) = &context.relations[&id];
                Object::Relation {
                    id,
                    members: members.clone(),
                    tags: tags.clone(),
                }
            }
        };
        let (file, layer) = origin[&(kind, id)].clone();
        let note = |reason: String| Issue {
            file,
            layer: layer.clone(),
            osm_type: Some(kind),
            osm_id: Some(id),
            reason,
        };
        if edit.delete {
            let users = if kind == OsmType::Node {
                users_after(id)
            } else {
                Vec::new()
            };
            if users.is_empty() {
                delete.push(before);
                continue;
            }
            // A deleted point that is a way's vertex loses its tags instead.
            notes.push(note(format!(
                "the node is a vertex of way {}, so its tags were removed instead of \
                 deleting it",
                list(&users)
            )));
            let mut after = before.clone();
            after.tags_mut().clear();
            if after != before {
                modify.push(Modified { before, after });
            }
            continue;
        }
        let mut after = before.clone();
        edit.tags.apply(after.tags_mut());
        match &mut after {
            Object::Node { position, .. } => {
                if let Some(p) = edit.position {
                    *position = p;
                    // Ways that use the node and were not reshaped move with it.
                    let others: Vec<i64> = users_after(id)
                        .into_iter()
                        .filter(|way| !way_nodes.contains_key(way) && *way > 0)
                        .collect();
                    if !others.is_empty() {
                        notes.push(note(format!(
                            "the moved node is also a vertex of way {}, which moves with it",
                            list(&others)
                        )));
                    }
                }
            }
            Object::Way { nodes, .. } => {
                if let Some(new) = way_nodes.get(&id) {
                    nodes.clone_from(new);
                }
            }
            Object::Relation { .. } => {}
        }
        if after != before {
            modify.push(Modified { before, after });
        }
    }

    // Nodes the change leaves unused and untagged.
    let mut orphans: Vec<i64> = units
        .iter()
        .flat_map(|u| u.orphans.iter().copied())
        .collect();
    orphans.sort_unstable();
    orphans.dedup();
    for node in orphans {
        if edits.contains_key(&(OsmType::Node, node))
            || !ids.positions.contains_key(&node)
            || context.node_tags.get(&node).is_some_and(|t| !t.is_empty())
            || in_relation(OsmType::Node, node)
            || !users_after(node).is_empty()
        {
            continue;
        }
        delete.push(node_object(node));
    }
    let order = |o: &Object| (o.kind(), o.id());
    create.sort_by_key(|o| (o.kind(), std::cmp::Reverse(o.id())));
    modify.sort_by_key(|m| order(&m.after));
    delete.sort_by_key(order);
    delete.dedup_by_key(|o| order(o));
    Built {
        change: Change {
            create,
            modify,
            delete,
        },
        notes,
    }
}

/// Whether a key is one of the team's own tags, which never leave it.
pub(super) fn field_key(key: &str) -> bool {
    key.starts_with("field:")
}

fn strip(tags: &TagMap) -> TagMap {
    tags.iter()
        .filter(|(key, _)| !field_key(key))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// What the upload change leaves out.
#[derive(Debug, Default)]
pub(super) struct UploadFilter {
    /// Objects whose only changes were `field:*` tags.
    pub field_only: u64,
    /// Changes to objects an earlier run created in the extract, which OSM
    /// does not have.
    pub local: Vec<(OsmType, i64)>,
}

/// The change for OSM: every `field:*` tag removed, and without the objects
/// whose only changes were `field:*` tags or that refer to objects created
/// by an earlier run (ids from `local_from`).
pub(super) fn upload_change(change: &Change, local_from: i64) -> (Change, UploadFilter) {
    let mut filter = UploadFilter::default();
    let local = |object: &Object| {
        object.id() >= local_from || object.references().iter().any(|(_, id)| *id >= local_from)
    };
    let mut upload = Change::default();
    for modified in &change.modify {
        if local(&modified.after) || local(&modified.before) {
            filter
                .local
                .push((modified.after.kind(), modified.after.id()));
            continue;
        }
        let mut after = modified.after.clone();
        let mut before = modified.before.clone();
        *after.tags_mut() = strip(after.tags());
        *before.tags_mut() = strip(before.tags());
        if after.same_shape(&before) && after.tags() == before.tags() {
            filter.field_only += 1;
            continue;
        }
        upload.modify.push(Modified { before, after });
    }
    for object in &change.delete {
        if local(object) {
            filter.local.push((object.kind(), object.id()));
            continue;
        }
        let mut object = object.clone();
        *object.tags_mut() = strip(object.tags());
        upload.delete.push(object);
    }
    // New objects: those with OSM tags left, and what they and the kept
    // modifications refer to.
    let mut created: Vec<Object> = Vec::new();
    for object in &change.create {
        if local(object) {
            filter.local.push((object.kind(), object.id()));
            continue;
        }
        let mut object = object.clone();
        *object.tags_mut() = strip(object.tags());
        created.push(object);
    }
    let mut needed: HashSet<(OsmType, i64)> = upload
        .modify
        .iter()
        .flat_map(|m| m.after.references())
        .collect();
    let mut keep = vec![false; created.len()];
    // Relations first, then ways, then nodes, so references are known.
    for kind in [OsmType::Relation, OsmType::Way, OsmType::Node] {
        for (index, object) in created.iter().enumerate() {
            if object.kind() != kind {
                continue;
            }
            let tagged = object
                .tags()
                .keys()
                .any(|key| !(kind == OsmType::Relation && key == "type"));
            if tagged || needed.contains(&(kind, object.id())) {
                keep[index] = true;
                needed.extend(object.references());
            } else {
                filter.field_only += 1;
            }
        }
    }
    upload.create = created
        .into_iter()
        .zip(keep)
        .filter_map(|(object, keep)| keep.then_some(object))
        .collect();
    (upload, filter)
}
