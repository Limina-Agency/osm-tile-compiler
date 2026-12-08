//! What a PBF says about object ids that osm-pbf-ingest's passes don't: the
//! highest id of each type, every node's position (untagged ones too) and
//! the versions in its metadata, which the `version` attributes of a change
//! file need (JOSM and the OSM API want them on every modified and deleted
//! object). osm-pbf-ingest never reads metadata, so this decodes just enough
//! of each block: the blob framing, zlib or zstd, and the ids, positions and
//! `Info.version` of nodes, dense nodes, ways and relations.
use super::OsmType;
use super::diff::P;
use osm_pbf_ingest::blob_index::PbfBlobIndex;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Blobs read before they are decoded together.
const CHUNK: usize = 64;

/// What [`scan`] found.
#[derive(Debug, Default)]
pub(super) struct IdScan {
    /// The highest id of each type ([`OsmType::index`]); 0 when none.
    pub max: [i64; 3],
    /// The versions of the wanted objects that have one.
    pub versions: HashMap<(OsmType, i64), u32>,
    /// The positions of the wanted nodes the file holds.
    pub positions: HashMap<i64, P>,
}

/// One block's findings.
#[derive(Default)]
struct Found {
    max: [i64; 3],
    versions: Vec<(OsmType, i64, u32)>,
    positions: Vec<(i64, P)>,
}

impl Found {
    fn object(&mut self, kind: OsmType, id: i64, version: Option<u32>, wanted: &[HashSet<i64>; 3]) {
        let max = &mut self.max[kind.index()];
        *max = (*max).max(id);
        if let Some(version) = version
            && wanted[kind.index()].contains(&id)
        {
            self.versions.push((kind, id, version));
        }
    }
}

/// Reads every block of `path`, in parallel on `pool`.
pub(super) fn scan(
    path: &Path,
    wanted: &[HashSet<i64>; 3],
    pool: &rayon::ThreadPool,
    cancelled: &dyn Fn() -> bool,
) -> Result<IdScan, String> {
    let mut result = IdScan::default();
    let index = PbfBlobIndex::scan(path).map_err(|e| e.to_string())?;
    let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    for chunk in index.data_blobs().chunks(CHUNK) {
        if cancelled() {
            return Err("cancelled".into());
        }
        let mut payloads = Vec::with_capacity(chunk.len());
        for location in chunk {
            let mut payload = vec![0; location.payload_len as usize];
            file.seek(SeekFrom::Start(location.payload_offset))
                .and_then(|_| file.read_exact(&mut payload))
                .map_err(|e| format!("{}: {e}", path.display()))?;
            payloads.push(payload);
        }
        let decoded: Vec<Result<Found, String>> = pool.install(|| {
            payloads
                .par_iter()
                .map(|payload| block(payload, wanted))
                .collect()
        });
        for found in decoded {
            let found = found.map_err(|e| format!("{}: {e}", path.display()))?;
            for (max, block_max) in result.max.iter_mut().zip(found.max) {
                *max = (*max).max(block_max);
            }
            for (kind, id, version) in found.versions {
                result.versions.insert((kind, id), version);
            }
            result.positions.extend(found.positions);
        }
    }
    Ok(result)
}

/// The coordinates of a block: nanodegrees are `offset + granularity * v`.
#[derive(Clone, Copy)]
struct Grid {
    granularity: i64,
    lat_offset: i64,
    lon_offset: i64,
}

impl Grid {
    fn position(self, lat: i64, lon: i64) -> P {
        let decimicro =
            |offset: i64, v: i64| ((offset + self.granularity * v) as f64 / 100.0).round() as i32;
        P {
            lat: decimicro(self.lat_offset, lat),
            lon: decimicro(self.lon_offset, lon),
        }
    }
}

fn block(payload: &[u8], wanted: &[HashSet<i64>; 3]) -> Result<Found, String> {
    let block = blob_data(payload)?;
    let mut found = Found::default();
    let mut grid = Grid {
        granularity: 100,
        lat_offset: 0,
        lon_offset: 0,
    };
    let mut groups = Vec::new();
    let mut reader = Wire::new(&block);
    while let Some((field, wire)) = reader.key()? {
        match (field, wire) {
            (2, LEN) => groups.push(reader.bytes()?),
            (17, VARINT) => grid.granularity = reader.varint()? as i64,
            (19, VARINT) => grid.lat_offset = reader.varint()? as i64,
            (20, VARINT) => grid.lon_offset = reader.varint()? as i64,
            _ => reader.skip(wire)?,
        }
    }
    for bytes in groups {
        group(bytes, grid, wanted, &mut found)?;
    }
    Ok(found)
}

/// A blob's block bytes: stored raw, or zlib or zstd compressed.
fn blob_data(payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut reader = Wire::new(payload);
    let mut raw_size = 0usize;
    let mut data = None;
    while let Some((field, wire)) = reader.key()? {
        match (field, wire) {
            (1, LEN) => data = Some((1, reader.bytes()?)),
            (2, VARINT) => raw_size = reader.varint()? as usize,
            (3, LEN) => data = Some((3, reader.bytes()?)),
            (7, LEN) => data = Some((7, reader.bytes()?)),
            (4 | 5 | 6, LEN) => return Err("blobs compressed with LZMA or LZ4 are not read".into()),
            _ => reader.skip(wire)?,
        }
    }
    match data {
        Some((1, bytes)) => Ok(bytes.to_vec()),
        Some((3, bytes)) => {
            let mut out = Vec::with_capacity(raw_size);
            flate2::read::ZlibDecoder::new(bytes)
                .read_to_end(&mut out)
                .map_err(|e| e.to_string())?;
            Ok(out)
        }
        Some((_, bytes)) => zstd::stream::decode_all(bytes).map_err(|e| e.to_string()),
        None => Ok(Vec::new()),
    }
}

fn group(
    bytes: &[u8],
    grid: Grid,
    wanted: &[HashSet<i64>; 3],
    found: &mut Found,
) -> Result<(), String> {
    let mut reader = Wire::new(bytes);
    while let Some((field, wire)) = reader.key()? {
        match (field, wire) {
            (1, LEN) => object(reader.bytes()?, OsmType::Node, grid, wanted, found)?,
            (2, LEN) => dense(reader.bytes()?, grid, wanted, found)?,
            (3, LEN) => object(reader.bytes()?, OsmType::Way, grid, wanted, found)?,
            (4, LEN) => object(reader.bytes()?, OsmType::Relation, grid, wanted, found)?,
            _ => reader.skip(wire)?,
        }
    }
    Ok(())
}

/// A node, way or relation: `id` (field 1; a sint64 for nodes, an int64
/// otherwise), `info` (field 4) and a node's `lat` and `lon` (8, 9).
fn object(
    bytes: &[u8],
    kind: OsmType,
    grid: Grid,
    wanted: &[HashSet<i64>; 3],
    found: &mut Found,
) -> Result<(), String> {
    let mut reader = Wire::new(bytes);
    let mut id = None;
    let mut version = None;
    let (mut lat, mut lon) = (0, 0);
    let node = kind == OsmType::Node;
    while let Some((field, wire)) = reader.key()? {
        match (field, wire) {
            (1, VARINT) => {
                let value = reader.varint()?;
                id = Some(if node { zigzag(value) } else { value as i64 });
            }
            (4, LEN) => version = info_version(reader.bytes()?)?,
            (8, VARINT) if node => lat = zigzag(reader.varint()?),
            (9, VARINT) if node => lon = zigzag(reader.varint()?),
            _ => reader.skip(wire)?,
        }
    }
    if let Some(id) = id {
        found.object(kind, id, version, wanted);
        if node && wanted[0].contains(&id) {
            found.positions.push((id, grid.position(lat, lon)));
        }
    }
    Ok(())
}

fn info_version(bytes: &[u8]) -> Result<Option<u32>, String> {
    let mut reader = Wire::new(bytes);
    let mut version = None;
    while let Some((field, wire)) = reader.key()? {
        if (field, wire) == (1, VARINT) {
            version = u32::try_from(reader.varint()? as i64).ok();
        } else {
            reader.skip(wire)?;
        }
    }
    Ok(version)
}

/// Delta-coded sint64s.
fn deltas(bytes: &[u8]) -> Result<Vec<i64>, String> {
    let mut packed = Wire::new(bytes);
    let mut values = Vec::new();
    let mut value = 0i64;
    while !packed.done() {
        value = value.wrapping_add(zigzag(packed.varint()?));
        values.push(value);
    }
    Ok(values)
}

/// Dense nodes: delta-coded ids (field 1), `lat` and `lon` (8, 9), and
/// `denseinfo` (field 5) with one version per node (its field 1, not
/// delta-coded).
fn dense(
    bytes: &[u8],
    grid: Grid,
    wanted: &[HashSet<i64>; 3],
    found: &mut Found,
) -> Result<(), String> {
    let mut reader = Wire::new(bytes);
    let (mut ids, mut lats, mut lons) = (Vec::new(), Vec::new(), Vec::new());
    let mut versions = Vec::new();
    while let Some((field, wire)) = reader.key()? {
        match (field, wire) {
            (1, LEN) => ids = deltas(reader.bytes()?)?,
            (8, LEN) => lats = deltas(reader.bytes()?)?,
            (9, LEN) => lons = deltas(reader.bytes()?)?,
            (5, LEN) => {
                let mut info = Wire::new(reader.bytes()?);
                while let Some((field, wire)) = info.key()? {
                    if (field, wire) == (1, LEN) {
                        let mut packed = Wire::new(info.bytes()?);
                        while !packed.done() {
                            versions.push(u32::try_from(packed.varint()? as i64).ok());
                        }
                    } else {
                        info.skip(wire)?;
                    }
                }
            }
            _ => reader.skip(wire)?,
        }
    }
    for (index, &id) in ids.iter().enumerate() {
        found.object(
            OsmType::Node,
            id,
            versions.get(index).copied().flatten(),
            wanted,
        );
        if wanted[0].contains(&id)
            && let (Some(&lat), Some(&lon)) = (lats.get(index), lons.get(index))
        {
            found.positions.push((id, grid.position(lat, lon)));
        }
    }
    Ok(())
}

fn zigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

const VARINT: u8 = 0;
const I64: u8 = 1;
const LEN: u8 = 2;
const I32: u8 = 5;

/// Protobuf fields from the wire.
struct Wire<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Wire<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn done(&self) -> bool {
        self.at >= self.bytes.len()
    }

    fn varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *self.bytes.get(self.at).ok_or("a PBF block ends early")?;
            self.at += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("a PBF block holds a varint over 64 bits".into())
    }

    fn key(&mut self) -> Result<Option<(u32, u8)>, String> {
        if self.done() {
            return Ok(None);
        }
        let key = self.varint()?;
        Ok(Some(((key >> 3) as u32, (key & 7) as u8)))
    }

    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let len = self.varint()? as usize;
        let end = self
            .at
            .checked_add(len)
            .filter(|end| *end <= self.bytes.len())
            .ok_or("a PBF block ends early")?;
        let bytes = &self.bytes[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn skip(&mut self, wire: u8) -> Result<(), String> {
        let skip = match wire {
            VARINT => {
                self.varint()?;
                0
            }
            I64 => 8,
            LEN => {
                self.bytes()?;
                0
            }
            I32 => 4,
            other => return Err(format!("a PBF block holds wire type {other}")),
        };
        self.at += skip;
        if self.at > self.bytes.len() {
            return Err("a PBF block ends early".into());
        }
        Ok(())
    }
}
