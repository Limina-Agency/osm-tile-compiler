//! The objects of the extract an edit touches, and what refers to them:
//! one pass over the extract with osm-pbf-ingest, keeping only the tagged
//! nodes, ways and relations asked for, the ways that use the nodes asked
//! for and the relations that have any of them as a member.
use super::OsmType;
use super::diff::TagMap;
use crate::CompileError;
use osm_pbf_ingest::{
    IngestBuildProfile, NodeBatch, Pass2Options, Pass2Sink, RelationBatch, RelationMemberType,
    Tags, WayBatch, run_pass2_with_options,
};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// The objects asked for, by type.
#[derive(Debug, Default)]
pub(super) struct Interest {
    pub nodes: HashSet<i64>,
    pub ways: HashSet<i64>,
    pub relations: HashSet<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Member {
    pub kind: OsmType,
    pub id: i64,
    pub role: String,
}

#[derive(Debug, Default)]
pub(super) struct Context {
    /// The tags of the nodes asked for that have any.
    pub node_tags: HashMap<i64, TagMap>,
    /// The ways that use each node asked for.
    pub node_users: HashMap<i64, Vec<i64>>,
    /// The ways asked for: their nodes and tags.
    pub ways: HashMap<i64, (Vec<i64>, TagMap)>,
    /// The relations asked for: their members and tags.
    pub relations: HashMap<i64, (Vec<Member>, TagMap)>,
    /// The relations each object asked for is a member of.
    pub parents: HashMap<(OsmType, i64), Vec<i64>>,
}

fn tag_map(tags: &Tags) -> TagMap {
    tags.iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

pub(super) fn member_type(kind: RelationMemberType) -> OsmType {
    match kind {
        RelationMemberType::Node => OsmType::Node,
        RelationMemberType::Way => OsmType::Way,
        RelationMemberType::Relation => OsmType::Relation,
    }
}

struct Sink {
    interest: Arc<Interest>,
    context: Context,
}

impl Pass2Sink for Sink {
    fn on_node_batch(&mut self, batch: NodeBatch) -> Result<(), String> {
        for node in batch.nodes {
            if self.interest.nodes.contains(&node.node_id) {
                self.context
                    .node_tags
                    .insert(node.node_id, tag_map(&node.tags));
            }
        }
        Ok(())
    }

    fn on_way_batch(&mut self, batch: WayBatch) -> Result<(), String> {
        for way in batch.ways {
            for node in &way.node_ids {
                if self.interest.nodes.contains(node) {
                    let users = self.context.node_users.entry(*node).or_default();
                    if users.last() != Some(&way.way_id) {
                        users.push(way.way_id);
                    }
                }
            }
            if self.interest.ways.contains(&way.way_id) {
                self.context
                    .ways
                    .insert(way.way_id, (way.node_ids, tag_map(&way.tags)));
            }
        }
        Ok(())
    }

    fn on_relation_batch(&mut self, batch: RelationBatch) -> Result<(), String> {
        let interest = &self.interest;
        for relation in batch.relations {
            for member in &relation.members {
                let kind = member_type(member.member_type);
                let wanted = match kind {
                    OsmType::Node => &interest.nodes,
                    OsmType::Way => &interest.ways,
                    OsmType::Relation => &interest.relations,
                };
                if wanted.contains(&member.member_id) {
                    let parents = self
                        .context
                        .parents
                        .entry((kind, member.member_id))
                        .or_default();
                    if !parents.contains(&relation.relation_id) {
                        parents.push(relation.relation_id);
                    }
                }
            }
            if interest.relations.contains(&relation.relation_id) {
                let members = relation
                    .members
                    .iter()
                    .map(|m| Member {
                        kind: member_type(m.member_type),
                        id: m.member_id,
                        role: m.role.as_str().to_string(),
                    })
                    .collect();
                self.context
                    .relations
                    .insert(relation.relation_id, (members, tag_map(&relation.tags)));
            }
        }
        Ok(())
    }
}

pub(super) fn read(
    extract: &Path,
    interest: Interest,
    threads: usize,
    progress: &mut dyn FnMut(Option<f64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<Context, CompileError> {
    let interest = Arc::new(interest);
    let filter = {
        let interest = interest.clone();
        move |way: &osm_pbf_ingest::WayRef<'_>| {
            interest.ways.contains(&way.way_id)
                || way
                    .node_ids
                    .iter()
                    .any(|node| interest.nodes.contains(node))
        }
    };
    let options = Pass2Options::new()
        .worker_threads(threads)
        .keep_ways_where(Arc::new(filter));
    let mut sink = Sink {
        interest,
        context: Context::default(),
    };
    run_pass2_with_options(
        extract,
        IngestBuildProfile::DesktopFull,
        options,
        &mut sink,
        |report| progress(report.fraction),
        cancelled,
    )
    .map_err(|e| crate::osm_layers::ingest_error(e, cancelled))?;
    Ok(sink.context)
}
