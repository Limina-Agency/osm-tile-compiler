//! The ways relations join, kept from pass 2 until the relations are
//! assembled: each way's node IDs as zigzag varint deltas in a few large
//! chunks, rather than a vector of 8-byte IDs apiece. A way's consecutive
//! nodes mostly have nearby IDs, so a node takes two to three bytes, and the
//! chunks spare the allocation per way.

use super::input_area::Extent;
use std::collections::HashMap;
use std::sync::Mutex;

/// Bytes per chunk. A way holds at most 2,000 nodes, at most 10 bytes each,
/// so a chunk holds hundreds of the longest; a longer record gets a chunk of
/// its own.
const CHUNK_BYTES: usize = 16 << 20;

/// Where a way's nodes are, and the ordinal of the way that put them there.
#[derive(Clone, Copy)]
struct Entry {
    ordinal: u64,
    chunk: u32,
    offset: u32,
    count: u32,
}

#[derive(Default)]
struct Packed {
    chunks: Vec<Vec<u8>>,
    entries: HashMap<i64, Entry>,
    /// Each way's extent, in an area-only compile.
    extents: HashMap<i64, Extent>,
}

/// The member ways that pass 2's workers add to.
pub(super) struct MemberWayCollector {
    packed: Mutex<Packed>,
    /// Whether to keep each way's extent.
    extents: bool,
}

/// One worker's member ways: `(way_id, ordinal, node_ids, extent)`.
pub(super) type NewMemberWay = (i64, u64, Vec<i64>, Extent);

impl MemberWayCollector {
    pub(super) fn new(extents: bool) -> Self {
        Self {
            packed: Mutex::new(Packed::default()),
            extents,
        }
    }

    /// Adds a batch's member ways. A repeated way ID keeps the way with the
    /// later ordinal, as a serial read in file order would.
    pub(super) fn add(&self, ways: Vec<NewMemberWay>) {
        // Encoded before the lock, which then only copies.
        let mut bytes = Vec::new();
        let mut records = Vec::with_capacity(ways.len());
        for (way_id, ordinal, nodes, extent) in ways {
            let start = bytes.len();
            encode(&nodes, &mut bytes);
            records.push((way_id, ordinal, start..bytes.len(), nodes.len(), extent));
        }
        let mut packed = self.packed.lock().unwrap_or_else(|e| e.into_inner());
        for (way_id, ordinal, range, count, extent) in records {
            if packed
                .entries
                .get(&way_id)
                .is_some_and(|old| old.ordinal > ordinal)
            {
                continue;
            }
            let (chunk, offset) = packed.append(&bytes[range]);
            let count = u32::try_from(count).expect("a way's node count fits u32");
            packed.entries.insert(
                way_id,
                Entry {
                    ordinal,
                    chunk,
                    offset,
                    count,
                },
            );
            if self.extents {
                packed.extents.insert(way_id, extent);
            }
        }
    }

    /// Everything added, for the relations to read.
    pub(super) fn take(&self) -> MemberWays {
        let packed = std::mem::take(&mut *self.packed.lock().unwrap_or_else(|e| e.into_inner()));
        MemberWays(packed)
    }
}

impl Packed {
    fn append(&mut self, record: &[u8]) -> (u32, u32) {
        let fits = self
            .chunks
            .last()
            .is_some_and(|chunk| chunk.capacity() - chunk.len() >= record.len());
        if !fits {
            self.chunks
                .push(Vec::with_capacity(CHUNK_BYTES.max(record.len())));
        }
        let index = self.chunks.len() - 1;
        let chunk = &mut self.chunks[index];
        let offset = chunk.len();
        chunk.extend_from_slice(record);
        (
            u32::try_from(index).expect("chunk count fits u32"),
            u32::try_from(offset).expect("chunk offset fits u32"),
        )
    }
}

/// The ways relations join, collected while pass 2 read the ways.
pub(super) struct MemberWays(Packed);

impl MemberWays {
    pub(super) fn contains(&self, way_id: i64) -> bool {
        self.0.entries.contains_key(&way_id)
    }

    /// The way's node IDs, in order.
    pub(super) fn nodes(&self, way_id: i64) -> Option<Vec<i64>> {
        let entry = self.0.entries.get(&way_id)?;
        let mut nodes = Vec::with_capacity(entry.count as usize);
        let bytes = &self.0.chunks[entry.chunk as usize][entry.offset as usize..];
        decode(bytes, entry.count as usize, |id| {
            nodes.push(id);
            true
        });
        Some(nodes)
    }

    /// The way's first node ID, when it has one.
    pub(super) fn first_node(&self, way_id: i64) -> Option<i64> {
        let entry = self.0.entries.get(&way_id)?;
        let bytes = &self.0.chunks[entry.chunk as usize][entry.offset as usize..];
        let mut first = None;
        decode(bytes, entry.count.min(1) as usize, |id| {
            first = Some(id);
            false
        });
        first
    }

    /// The way's extent, in an area-only compile.
    pub(super) fn extent(&self, way_id: i64) -> Option<&Extent> {
        self.0.extents.get(&way_id)
    }
}

/// Appends `nodes` to `out` as zigzag varint deltas from the previous ID,
/// the first from 0.
fn encode(nodes: &[i64], out: &mut Vec<u8>) {
    let mut previous = 0i64;
    for &id in nodes {
        let delta = id.wrapping_sub(previous);
        previous = id;
        let mut zigzag = ((delta << 1) ^ (delta >> 63)) as u64;
        while zigzag >= 0x80 {
            out.push(zigzag as u8 | 0x80);
            zigzag >>= 7;
        }
        out.push(zigzag as u8);
    }
}

/// Hands `count` IDs decoded from `bytes` to `each`, until it returns false.
fn decode(bytes: &[u8], count: usize, mut each: impl FnMut(i64) -> bool) {
    let (mut previous, mut at) = (0i64, 0);
    for _ in 0..count {
        let (mut zigzag, mut shift) = (0u64, 0);
        loop {
            let byte = bytes[at];
            at += 1;
            zigzag |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                break;
            }
            shift += 7;
        }
        let delta = (zigzag >> 1) as i64 ^ -((zigzag & 1) as i64);
        previous = previous.wrapping_add(delta);
        if !each(previous) {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_node_ids_exactly() {
        let ways = [
            vec![1, 2, 3, 1],
            vec![],
            vec![i64::MAX, i64::MIN, 0, -5, 12_000_000_000, 11_999_999_999],
            (0..2000).map(|n| 10_000_000_000 - n * 37).collect(),
        ];
        let collector = MemberWayCollector::new(false);
        collector.add(
            ways.iter()
                .enumerate()
                .map(|(id, nodes)| (id as i64, 0, nodes.clone(), Extent::EMPTY))
                .collect(),
        );
        let member_ways = collector.take();
        for (id, nodes) in ways.iter().enumerate() {
            assert_eq!(member_ways.nodes(id as i64).as_ref(), Some(nodes));
            assert_eq!(member_ways.first_node(id as i64), nodes.first().copied());
            assert!(member_ways.contains(id as i64));
        }
        assert!(!member_ways.contains(9));
        assert_eq!(member_ways.nodes(9), None);
        assert!(member_ways.extent(0).is_none());
    }

    #[test]
    fn a_repeated_way_keeps_the_later_one_whatever_the_order_it_comes_in() {
        let collector = MemberWayCollector::new(true);
        collector.add(vec![(7, 5, vec![1, 2], Extent::EMPTY)]);
        collector.add(vec![(7, 3, vec![3, 4], Extent::EMPTY)]);
        collector.add(vec![(8, 1, vec![5], Extent::EMPTY)]);
        collector.add(vec![(8, 2, vec![6], Extent::EMPTY)]);
        let member_ways = collector.take();
        assert_eq!(member_ways.nodes(7), Some(vec![1, 2]));
        assert_eq!(member_ways.nodes(8), Some(vec![6]));
        assert!(member_ways.extent(8).is_some());
    }

    #[test]
    fn records_never_straddle_chunks() {
        let mut packed = Packed::default();
        let big = vec![1u8; CHUNK_BYTES - 3];
        assert_eq!(packed.append(&big), (0, 0));
        assert_eq!(packed.append(&[2; 4]), (1, 0));
        assert_eq!(packed.append(&vec![3; CHUNK_BYTES + 1]), (2, 0));
        assert_eq!(packed.append(&[4]), (3, 0));
        assert_eq!(packed.chunks[1], [2; 4]);
    }
}
