//! Columnar, block-compressed sort runs.
//!
//! A run file is `MAGIC`, then a sequence of blocks, each holding whole records, in order:
//! `[record count: u32 LE]`, then for each of `STREAMS` streams
//! `[compressed length: u32 LE][raw length: u32 LE]`, then each stream's zstd
//! frame (none for an empty stream). A record's bytes are spread over the
//! streams by kind, so that each zstd frame holds bytes that look alike: its
//! place in the sort first, in the key streams, then the payload's parts
//! (see `record_codec::split_payload`).
//!
//! The key streams say as little as a sorted run allows:
//! - `GROUPS`: per tile and layer, the tile ID less the previous group's, the
//!   layer, and how many records follow.
//! - `SORT_KEYS`: the sort key less the previous record's of the group.
//! - `IDS`: the feature ID without its last digit, less the previous record's
//!   when the two share group and sort key.
//! - `ORIGINS`: the ID's last digit, the source's ordinal and the feature's
//!   place in it, usually in one byte: an OSM object's ordinal follows from
//!   its ID (see `ingest::way_ordinal`).
//! - `RECORDS`: the record's place in its feature.
//!
//! Records reach the writer already split (`record_codec::encode_split`)
//! and leave the reader still split: a block read back (`RunBlock`) holds its
//! payload streams whole and where each record's parts start in them, which
//! `record_codec::decode_split` decodes without rebuilding the payload.
//!
//! Blocks are compressed independently so that a reader holds one raw block,
//! not a zstd window: a merge keeps up to `MERGE_FAN_IN` readers open at
//! once. The decompression context and the compressed bytes are per thread
//! and shared by every reader on it.
use super::record_codec::{
    LAYER_NAMES, PAYLOAD_STREAMS, Payload, Reader, put_part, put_varint, put_zigzag, skip_payload,
};
use super::store::{
    EncodedRecord, LAYER_VERBATIM, Layer, MAX_LAYER_BYTES, MAX_RECORD_BYTES, Seq, SortKey,
};
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

/// Raw bytes per block, give or take the last record. Larger blocks
/// compress a little better and cost each open reader as much memory.
pub(super) const BLOCK_BYTES: usize = 64 * 1024;
/// zstd's fastest level already shrinks records about as much as level 3, at
/// a fraction of the time.
const LEVEL: i32 = 1;
/// Starts every run file, so that a file of another format is refused.
const MAGIC: [u8; 4] = *b"OTR3";
/// The key streams, in the order the module documentation lists them: the
/// first and the last by place.
const KEY_STREAMS: usize = 5;
const GROUPS: usize = 0;
const RECORDS: usize = KEY_STREAMS - 1;
const STREAMS: usize = KEY_STREAMS + PAYLOAD_STREAMS;
const BLOCK_HEADER_BYTES: usize = 4 + 8 * STREAMS;
/// A stream of one block holds at most a block and one record, which
/// splitting can grow by a byte for each ring.
const MAX_STREAM_BYTES: usize = BLOCK_BYTES + 2 * MAX_RECORD_BYTES + 1024;
/// What a record's key streams take, about: with the payload it decides
/// when a block is full.
const KEY_BYTES: usize = 8;

/// An origin that does not fit one byte: the ID's last digit, the source
/// ordinal as a zigzag delta from the expected one and the feature follow.
const ORIGIN_VERBATIM: u8 = 0xff;
/// The most a one-byte origin's feature can be: below what, with the other
/// bits set, reads `ORIGIN_VERBATIM`.
const ORIGIN_MAX_FEATURE: u32 = 30;

/// The source ordinal to expect for a record of feature ID `id`, after a
/// record of source `previous`: an OSM object's follows from its ID, and a
/// supplement's record mostly comes after another of the same source.
fn expected_source(id: u64, previous: u64) -> u64 {
    match super::ingest::ordinal_of_feature_id(id) {
        Some(ordinal) => ordinal,
        None => previous,
    }
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// The key of the previous record of a block.
#[derive(Default)]
struct Previous {
    tile_id: u64,
    layer: Option<Layer>,
    sort_key: i64,
    id: u64,
    source: u64,
    /// The records of the group so far.
    group: u32,
}

/// Writes a run. `finish` writes the last block; a writer dropped without it
/// leaves a truncated file, which the caller deletes.
pub(super) struct RunWriter<W: Write = BufWriter<File>> {
    out: W,
    streams: [Vec<u8>; STREAMS],
    records: u32,
    /// The size of the block so far, about.
    filled: usize,
    previous: Previous,
    /// The block header, then the compressed streams.
    block: Vec<u8>,
    /// One compressed stream.
    frame: Vec<u8>,
    compressor: zstd::bulk::Compressor<'static>,
    raw_bytes: u64,
}

impl RunWriter {
    pub(super) fn create(path: &Path) -> Result<Self, String> {
        let file =
            File::create(path).map_err(|e| format!("Failed to create {}: {e}", path.display()))?;
        Self::new(BufWriter::with_capacity(BLOCK_BYTES, file))
    }
}

impl<W: Write> RunWriter<W> {
    pub(super) fn new(mut out: W) -> Result<Self, String> {
        out.write_all(&MAGIC).map_err(|e| e.to_string())?;
        let compressor = zstd::bulk::Compressor::new(LEVEL).map_err(|e| e.to_string())?;
        Ok(Self {
            out,
            streams: Default::default(),
            records: 0,
            filled: 0,
            previous: Previous::default(),
            block: Vec::new(),
            frame: Vec::new(),
            compressor,
            raw_bytes: 0,
        })
    }

    /// Appends `record`, which sorts after the previous one.
    pub(super) fn write(&mut self, record: &EncodedRecord) -> Result<(), String> {
        self.write_split(&record.key, record.payload.parts())
    }

    /// Appends the record of `key` whose payload `parts` hold, one per
    /// payload stream, as `split_payload` would split it; it sorts after the
    /// previous one.
    pub(super) fn write_split(
        &mut self,
        key: &SortKey,
        parts: [&[u8]; PAYLOAD_STREAMS],
    ) -> Result<(), String> {
        let lens = parts.map(<[u8]>::len);
        let stored = lens.iter().sum::<usize>();
        if stored == 0 || stored > MAX_RECORD_BYTES {
            return Err("OMT record exceeds bounded frame limit".into());
        }
        if let Layer::Other(name) = &key.layer
            && name.len() > MAX_LAYER_BYTES
        {
            return Err("OMT record exceeds bounded frame limit".into());
        }
        #[cfg(feature = "benchmark-profiling")]
        payload_dump::record(key.tile_id, parts);
        let [groups, sort_keys, ids, origins, records, payload @ ..] = &mut self.streams;
        for (stream, part) in payload.iter_mut().zip(parts) {
            put_part(stream, part);
        }
        let previous = &mut self.previous;
        let mut id_base = previous.id / 10;
        if previous.group == 0
            || previous.tile_id != key.tile_id
            || previous.layer.as_ref() != Some(&key.layer)
        {
            if previous.group > 0 {
                put_varint(groups, u64::from(previous.group));
            }
            put_varint(groups, key.tile_id.wrapping_sub(previous.tile_id));
            match &key.layer {
                Layer::Known(id) => groups.push(*id),
                Layer::Other(name) => {
                    groups.push(LAYER_VERBATIM);
                    put_varint(groups, name.len() as u64);
                    groups.extend_from_slice(name.as_bytes());
                }
            }
            previous.tile_id = key.tile_id;
            previous.layer = Some(key.layer.clone());
            previous.sort_key = 0;
            previous.group = 0;
            id_base = 0;
        } else if previous.sort_key != key.sort_key {
            id_base = 0;
        }
        put_zigzag(sort_keys, key.sort_key.wrapping_sub(previous.sort_key));
        put_varint(ids, (key.id / 10).wrapping_sub(id_base));
        let digit = (key.id % 10) as u8;
        let source = key
            .seq
            .source
            .wrapping_sub(expected_source(key.id, previous.source));
        if digit < 4 && source < 2 && key.seq.feature <= ORIGIN_MAX_FEATURE {
            origins.push(digit << 6 | (source as u8) << 5 | key.seq.feature as u8);
        } else {
            origins.extend_from_slice(&[ORIGIN_VERBATIM, digit]);
            put_zigzag(origins, source as i64);
            put_varint(origins, u64::from(key.seq.feature));
        }
        put_varint(records, u64::from(key.seq.record));
        previous.sort_key = key.sort_key;
        previous.id = key.id;
        previous.source = key.seq.source;
        previous.group += 1;
        self.records += 1;
        self.filled += stored + KEY_BYTES;
        if self.filled >= BLOCK_BYTES {
            self.write_block().map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn write_block(&mut self) -> io::Result<()> {
        if self.records == 0 {
            return Ok(());
        }
        put_varint(&mut self.streams[GROUPS], u64::from(self.previous.group));
        self.block.clear();
        self.block.resize(BLOCK_HEADER_BYTES, 0);
        self.block[..4].copy_from_slice(&self.records.to_le_bytes());
        for (index, stream) in self.streams.iter_mut().enumerate() {
            let mut compressed = 0;
            if !stream.is_empty() {
                // The frame replaces the buffer's contents.
                self.frame
                    .reserve(zstd::zstd_safe::compress_bound(stream.len()));
                compressed = self
                    .compressor
                    .compress_to_buffer(stream, &mut self.frame)?;
                self.block.extend_from_slice(&self.frame);
            }
            let at = 4 + 8 * index;
            let compressed = compressed as u32;
            self.block[at..at + 4].copy_from_slice(&compressed.to_le_bytes());
            self.block[at + 4..at + 8].copy_from_slice(&(stream.len() as u32).to_le_bytes());
            self.raw_bytes += stream.len() as u64;
            stream.clear();
        }
        self.out.write_all(&self.block)?;
        self.records = 0;
        self.filled = 0;
        self.previous = Previous::default();
        Ok(())
    }

    /// Writes the last block and returns the size of the blocks'
    /// uncompressed streams, the measure the progress counts in.
    pub(super) fn finish(mut self) -> Result<u64, String> {
        self.write_block()
            .and_then(|_| self.out.flush())
            .map_err(|e| e.to_string())?;
        Ok(self.raw_bytes)
    }

    #[cfg(test)]
    pub(super) fn into_inner(mut self) -> W {
        self.write_block().unwrap();
        self.out
    }
}

/// With the `benchmark-profiling` feature and `OTC_PAYLOAD_DUMP=<path>`, the
/// first two million record payloads written to runs are appended to that
/// file, each as its tile ID and length (`u64`, `u32`, little-endian) and its
/// bytes, for the codec replay (`codec_replay` in `record_codec`).
#[cfg(feature = "benchmark-profiling")]
mod payload_dump {
    use std::io::Write;
    use std::sync::{Mutex, OnceLock};

    type Dump = Mutex<(std::io::BufWriter<std::fs::File>, usize)>;
    static FILE: OnceLock<Option<Dump>> = OnceLock::new();

    pub(super) fn record(tile_id: u64, parts: [&[u8]; super::PAYLOAD_STREAMS]) {
        let mut payload = Vec::new();
        let mut readers = parts.map(super::Reader::new);
        if super::super::record_codec::join_payload(&mut readers, &mut payload).is_err() {
            return;
        }
        let payload = &payload[..];
        let Some(file) = FILE.get_or_init(|| {
            std::env::var_os("OTC_PAYLOAD_DUMP").map(|p| {
                let file = std::fs::File::create(p).expect("payload dump file");
                Mutex::new((std::io::BufWriter::new(file), 0))
            })
        }) else {
            return;
        };
        let mut dump = file.lock().unwrap();
        if dump.1 >= 2_000_000 {
            return;
        }
        dump.1 += 1;
        dump.0.write_all(&tile_id.to_le_bytes()).unwrap();
        dump.0
            .write_all(&(payload.len() as u32).to_le_bytes())
            .unwrap();
        dump.0.write_all(payload).unwrap();
        if dump.1 == 2_000_000 {
            dump.0.flush().unwrap();
        }
    }
}

thread_local! {
    static DECOMPRESS: RefCell<Option<Decompress>> = const { RefCell::new(None) };
}

/// What every reader on a thread shares: the decompression context, a
/// compressed stream, and a block's key streams.
struct Decompress {
    context: zstd::bulk::Decompressor<'static>,
    frame: Vec<u8>,
    keys: Vec<u8>,
}

/// How many bytes of a run the final merge reads before it gives them back
/// to the file system (`RunFile`). Runs are tens of MiB (Germany: 95 runs of
/// ~45 MiB), so a coarser step would hold most of each run until late in
/// the merge; a hole punch per 4 MiB costs next to nothing.
const RELEASE_BYTES: u64 = 4 * 1024 * 1024;

/// A run file read front to back. A releasing one gives the bytes already
/// read back to the file system as it goes (Linux: `FALLOC_FL_PUNCH_HOLE`),
/// so that the final merge's runs shrink while the archive grows: Europe's
/// 33 GiB of runs no longer sit beside the whole 28 GiB archive. Only a run
/// read once and then deleted can release; a file system that can't punch
/// holes keeps the bytes, as before.
pub(super) struct RunFile {
    file: File,
    read: u64,
    released: u64,
    release: bool,
    /// Bytes read between releases: `RELEASE_BYTES`.
    chunk: u64,
}

impl RunFile {
    fn open(path: &Path, release: bool) -> Result<Self, String> {
        // A read-only descriptor can't punch holes.
        let file = if release {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .or_else(|_| File::open(path))
        } else {
            File::open(path)
        }
        .map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
        Ok(Self {
            file,
            read: 0,
            released: 0,
            release,
            chunk: RELEASE_BYTES,
        })
    }

    /// Releases the whole pages read so far.
    fn release_read(&mut self) {
        const PAGE: u64 = 4096;
        let end = self.read / PAGE * PAGE;
        if end <= self.released {
            return;
        }
        if punch_hole(&self.file, self.released, end - self.released) {
            self.released = end;
        } else {
            self.release = false;
        }
    }
}

impl Read for RunFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let read = self.file.read(buf)?;
        self.read += read as u64;
        if self.release && self.read - self.released >= self.chunk {
            self.release_read();
        }
        Ok(read)
    }
}

/// Frees `len` bytes of `file` from `offset` without changing its size;
/// false where the platform or file system can't.
#[cfg(target_os = "linux")]
fn punch_hole(file: &File, offset: u64, len: u64) -> bool {
    use std::os::fd::AsRawFd;
    let (Ok(offset), Ok(len)) = (libc::off_t::try_from(offset), libc::off_t::try_from(len)) else {
        return false;
    };
    // SAFETY: fallocate reads no memory; the descriptor is open for writing.
    unsafe {
        libc::fallocate(
            file.as_raw_fd(),
            libc::FALLOC_FL_PUNCH_HOLE | libc::FALLOC_FL_KEEP_SIZE,
            offset,
            len,
        ) == 0
    }
}

#[cfg(not(target_os = "linux"))]
fn punch_hole(_file: &File, _offset: u64, _len: u64) -> bool {
    false
}

/// The records of one tile's layer in a block.
pub(super) struct Group {
    pub tile_id: u64,
    pub layer: Layer,
    /// Their places in the block.
    pub records: Range<u32>,
}

/// What orders a record within its tile's layer.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct RecordKey {
    pub sort_key: i64,
    pub id: u64,
    pub seq: Seq,
}

/// A block read back: its records' keys, in sorted order, and their payloads
/// as the block's payload streams hold them.
pub(super) struct RunBlock {
    pub groups: Vec<Group>,
    pub keys: Vec<RecordKey>,
    /// Where each record's parts start in `payload`, then where the last
    /// one's end.
    bounds: Vec<[u32; PAYLOAD_STREAMS]>,
    /// The payload streams, one after another.
    payload: Arc<Vec<u8>>,
    /// The size of the block's uncompressed streams, as `RunWriter::finish`
    /// counts it.
    pub raw_bytes: u64,
}

impl RunBlock {
    /// What a record takes in memory besides its payload.
    pub(super) const RECORD_BYTES: usize =
        size_of::<RecordKey>() + size_of::<[u32; PAYLOAD_STREAMS]>();

    fn ranges(&self, record: u32) -> [(u32, u32); PAYLOAD_STREAMS] {
        let record = record as usize;
        let (starts, ends) = (self.bounds[record], self.bounds[record + 1]);
        std::array::from_fn(|i| (starts[i], ends[i]))
    }

    /// The parts of a record's payload, one per payload stream.
    pub(super) fn parts(&self, record: u32) -> [&[u8]; PAYLOAD_STREAMS] {
        self.ranges(record)
            .map(|(start, end)| &self.payload[start as usize..end as usize])
    }

    /// The payload bytes of `records` together.
    pub(super) fn payload_bytes(&self, records: &Range<u32>) -> usize {
        let starts = &self.bounds[records.start as usize];
        let ends = &self.bounds[records.end as usize];
        starts
            .iter()
            .zip(ends)
            .map(|(start, end)| (end - start) as usize)
            .sum()
    }

    /// The record at `record`, of `group`, on its own.
    fn record(&self, group: &Group, record: u32) -> EncodedRecord {
        let key = &self.keys[record as usize];
        EncodedRecord {
            key: SortKey {
                tile_id: group.tile_id,
                layer: group.layer.clone(),
                sort_key: key.sort_key,
                id: key.id,
                seq: key.seq,
            },
            payload: Payload::new(self.payload.clone(), self.ranges(record)),
        }
    }

    /// A block of `records`, in their order, as if read from a run.
    #[cfg(test)]
    pub(super) fn of_records(records: Vec<EncodedRecord>) -> Self {
        let mut block = Self {
            groups: Vec::new(),
            keys: Vec::new(),
            bounds: Vec::new(),
            payload: Arc::default(),
            raw_bytes: 0,
        };
        let mut streams: [Vec<u8>; PAYLOAD_STREAMS] = Default::default();
        let mut starts = Vec::new();
        for (index, record) in records.into_iter().enumerate() {
            let (key, index) = (record.key, index as u32);
            starts.push(streams.each_ref().map(|stream| stream.len() as u32));
            for (stream, part) in streams.iter_mut().zip(record.payload.parts()) {
                stream.extend_from_slice(part);
            }
            match block.groups.last_mut() {
                Some(group) if group.tile_id == key.tile_id && group.layer == key.layer => {
                    group.records.end = index + 1;
                }
                _ => block.groups.push(Group {
                    tile_id: key.tile_id,
                    layer: key.layer,
                    records: index..index + 1,
                }),
            }
            block.keys.push(RecordKey {
                sort_key: key.sort_key,
                id: key.id,
                seq: key.seq,
            });
        }
        starts.push(streams.each_ref().map(|stream| stream.len() as u32));
        let mut base = 0;
        let bases = streams.each_ref().map(|stream| {
            base += stream.len() as u32;
            base - stream.len() as u32
        });
        block.bounds = starts
            .into_iter()
            .map(|starts| std::array::from_fn(|i| bases[i] + starts[i]))
            .collect();
        block.payload = Arc::new(streams.concat());
        block
    }
}

/// Reads a run written by `RunWriter`, block by block or record by record.
pub(super) struct RunReader<R: Read = RunFile> {
    input: R,
    started: bool,
    /// The block `next` reads from, and the places of its next group and
    /// record in it.
    block: Option<RunBlock>,
    group: usize,
    record: u32,
    /// The uncompressed bytes of the blocks read since `take_bytes_read`.
    bytes_read: u64,
}

impl RunReader {
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        Ok(Self::new(RunFile::open(path, false)?))
    }

    /// Opens a run that is read once, to its end, and then deleted: the
    /// bytes read are given back as the reader goes (`RunFile`).
    pub(super) fn open_releasing(path: &Path) -> Result<Self, String> {
        Ok(Self::new(RunFile::open(path, true)?))
    }
}

impl<R: Read> RunReader<R> {
    pub(super) fn new(input: R) -> Self {
        Self {
            input,
            started: false,
            block: None,
            group: 0,
            record: 0,
            bytes_read: 0,
        }
    }

    /// Reads the next block, or `None` at the end of the run.
    pub(super) fn next_block(&mut self) -> Result<Option<RunBlock>, String> {
        let block = DECOMPRESS.with_borrow_mut(|state| {
            let state = match state {
                Some(state) => state,
                None => state.insert(Decompress {
                    context: zstd::bulk::Decompressor::new().map_err(|e| e.to_string())?,
                    frame: Vec::new(),
                    keys: Vec::new(),
                }),
            };
            match self.read_streams(state).map_err(|e| e.to_string())? {
                Some(streams) => streams.parse(&state.keys).map(Some),
                None => Ok(None),
            }
        })?;
        if let Some(block) = &block {
            self.bytes_read += block.raw_bytes;
        }
        Ok(block)
    }

    /// Reads and decompresses the next block's streams, the key streams into
    /// `state.keys`; `None` at the end of the input.
    fn read_streams(&mut self, state: &mut Decompress) -> io::Result<Option<Streams>> {
        if !self.started {
            let mut magic = [0u8; MAGIC.len()];
            self.input
                .read_exact(&mut magic)
                .map_err(|e| other(format!("Truncated OMT run: {e}")))?;
            if magic != MAGIC {
                return Err(other("Unsupported OMT run format"));
            }
            self.started = true;
        }
        let mut header = [0u8; BLOCK_HEADER_BYTES];
        let mut filled = 0;
        while filled < header.len() {
            match self.input.read(&mut header[filled..]) {
                Ok(0) if filled == 0 => return Ok(None),
                Ok(0) => return Err(other("Truncated OMT run block header")),
                Ok(read) => filled += read,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        let word = |at: usize| u32::from_le_bytes(header[at..at + 4].try_into().unwrap()) as usize;
        let records = word(0);
        let mut sizes = [(0usize, 0usize); STREAMS];
        for (index, size) in sizes.iter_mut().enumerate() {
            let (compressed, raw) = (word(4 + 8 * index), word(8 + 8 * index));
            if raw > MAX_STREAM_BYTES
                || (raw == 0) != (compressed == 0)
                || compressed > zstd::zstd_safe::compress_bound(raw)
            {
                return Err(other("Malformed OMT run block header"));
            }
            *size = (compressed, raw);
        }
        // Every record takes at least a byte of most key streams.
        if records == 0 || records > sizes[RECORDS].1 {
            return Err(other("Malformed OMT run block header"));
        }
        let raw = |streams: &[(usize, usize)]| streams.iter().map(|&(_, raw)| raw).sum::<usize>();
        let (key_bytes, payload_bytes) = (raw(&sizes[..KEY_STREAMS]), raw(&sizes[KEY_STREAMS..]));
        // The records of a block share its payload streams for as long as
        // any of them is in use, so each block's go into a buffer of their
        // own.
        let mut payload = vec![0u8; payload_bytes];
        state.keys.resize(key_bytes, 0);
        let mut ends = [0; STREAMS];
        let mut start = 0;
        for (index, (compressed, raw)) in sizes.into_iter().enumerate() {
            if index == KEY_STREAMS {
                start = 0;
            }
            let end = start + raw;
            ends[index] = end;
            if raw > 0 {
                state.frame.resize(compressed, 0);
                self.input
                    .read_exact(&mut state.frame)
                    .map_err(|e| other(format!("Truncated OMT run block: {e}")))?;
                let target = if index < KEY_STREAMS {
                    &mut state.keys[start..end]
                } else {
                    &mut payload[start..end]
                };
                let size = state
                    .context
                    .decompress_to_buffer(state.frame.as_slice(), target)
                    .map_err(|e| other(format!("Corrupt OMT run block: {e}")))?;
                if size != raw {
                    return Err(other("OMT run block has the wrong length"));
                }
            }
            start = end;
        }
        Ok(Some(Streams {
            records,
            payload,
            ends,
            raw_bytes: (key_bytes + payload_bytes) as u64,
        }))
    }

    /// The uncompressed bytes of the blocks read since the last call.
    pub(super) fn take_bytes_read(&mut self) -> u64 {
        std::mem::take(&mut self.bytes_read)
    }

    /// The next record, or `None` at the end of the run.
    pub(super) fn next(&mut self) -> Result<Option<EncodedRecord>, String> {
        loop {
            if let Some(block) = &self.block {
                while let Some(group) = block.groups.get(self.group) {
                    if self.record < group.records.end {
                        self.record += 1;
                        return Ok(Some(block.record(group, self.record - 1)));
                    }
                    self.group += 1;
                }
            }
            (self.group, self.record) = (0, 0);
            self.block = self.next_block()?;
            if self.block.is_none() {
                return Ok(None);
            }
        }
    }
}

/// A block's payload streams, and where each of its streams ends: the key
/// streams in the key bytes, the payload streams in `payload`.
struct Streams {
    records: usize,
    payload: Vec<u8>,
    ends: [usize; STREAMS],
    raw_bytes: u64,
}

impl Streams {
    /// Finds the block's records, whose key streams `keys` holds.
    fn parse(self, keys: &[u8]) -> Result<RunBlock, String> {
        let stream = |bytes: &'_ [u8], index: usize, first: usize| -> Range<usize> {
            let start = if index == first {
                0
            } else {
                self.ends[index - 1]
            };
            debug_assert!(self.ends[index] <= bytes.len());
            start..self.ends[index]
        };
        let [
            mut groups,
            mut sort_keys,
            mut ids,
            mut origins,
            mut record_places,
        ]: [Reader; KEY_STREAMS] = std::array::from_fn(|i| Reader::new(&keys[stream(keys, i, 0)]));
        let mut payload: [Reader; PAYLOAD_STREAMS] = std::array::from_fn(|i| {
            Reader::new(&self.payload[stream(&self.payload, KEY_STREAMS + i, KEY_STREAMS)])
        });
        let ends: [usize; PAYLOAD_STREAMS] = std::array::from_fn(|i| self.ends[KEY_STREAMS + i]);
        // Payload streams are far below 4 GiB together (`MAX_STREAM_BYTES`).
        let place = |payload: &[Reader; PAYLOAD_STREAMS]| {
            std::array::from_fn::<u32, PAYLOAD_STREAMS, _>(|i| {
                (ends[i] - payload[i].remaining()) as u32
            })
        };
        let mut block = RunBlock {
            groups: Vec::new(),
            keys: Vec::with_capacity(self.records),
            bounds: Vec::with_capacity(self.records + 1),
            payload: Arc::default(),
            raw_bytes: self.raw_bytes,
        };
        let mut from = place(&payload);
        block.bounds.push(from);
        let (mut tile_id, mut source) = (0u64, 0u64);
        while block.keys.len() < self.records {
            tile_id = tile_id.wrapping_add(groups.varint()?);
            let layer = match groups.u8()? {
                LAYER_VERBATIM => {
                    let name = groups.str()?;
                    if name.len() > MAX_LAYER_BYTES {
                        return Err("OMT record exceeds bounded frame limit".into());
                    }
                    Layer::new(name)
                }
                id if usize::from(id) < LAYER_NAMES.len() => Layer::Known(id),
                _ => return Err("Unknown OMT frame layer".into()),
            };
            let first = block.keys.len();
            let count = usize::try_from(groups.varint()?)
                .ok()
                .filter(|&count| count > 0 && count <= self.records - first)
                .ok_or("Invalid OMT run group")?;
            let (mut sort_key, mut id_base) = (0i64, 0u64);
            for _ in 0..count {
                let step = sort_keys.zigzag()?;
                if step != 0 {
                    sort_key = sort_key.wrapping_add(step);
                    id_base = 0;
                }
                id_base = id_base.wrapping_add(ids.varint()?);
                let origin = origins.u8()?;
                let (digit, step, feature) = if origin == ORIGIN_VERBATIM {
                    let digit = origins.u8()?;
                    let step = origins.zigzag()? as u64;
                    let feature = u32::try_from(origins.varint()?)
                        .map_err(|_| "Invalid OMT record sequence")?;
                    (digit, step, feature)
                } else {
                    let step = u64::from(origin >> 5 & 1);
                    (origin >> 6, step, u32::from(origin & 31))
                };
                let id = id_base.wrapping_mul(10).wrapping_add(u64::from(digit));
                source = expected_source(id, source).wrapping_add(step);
                let record = u32::try_from(record_places.varint()?)
                    .map_err(|_| "Invalid OMT record sequence")?;
                block.keys.push(RecordKey {
                    sort_key,
                    id,
                    seq: Seq {
                        source,
                        feature,
                        record,
                    },
                });
                skip_payload(&mut payload)?;
                let to = place(&payload);
                let bytes = from.iter().zip(&to).map(|(from, to)| (to - from) as usize);
                if bytes.sum::<usize>() > MAX_RECORD_BYTES {
                    return Err("OMT record exceeds bounded record limit".into());
                }
                block.bounds.push(to);
                from = to;
            }
            block.groups.push(Group {
                tile_id,
                layer,
                records: first as u32..block.keys.len() as u32,
            });
        }
        let keys_left = [groups, sort_keys, ids, origins, record_places];
        if !keys_left.iter().chain(&payload).all(Reader::is_empty) {
            return Err("Trailing bytes in OMT run block".into());
        }
        block.payload = Arc::new(self.payload);
        Ok(block)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::omt::record_codec::tests::Lcg;

    fn records(count: usize, sorted: bool) -> Vec<EncodedRecord> {
        let mut rng = Lcg(5);
        let mut records: Vec<_> = (0..count)
            .map(|index| {
                let mut record = rng.record();
                // Neighbours share tiles, layers and sort keys, as in a run.
                if index % 3 != 0 {
                    record.tile_id = index as u64 / 7;
                    record.layer = "building".into();
                    record.sort_key = (index % 2) as i64;
                }
                let seq = Seq {
                    source: index as u64 % 5,
                    feature: index as u32,
                    record: 0,
                };
                EncodedRecord::encode(&record, seq).unwrap()
            })
            .collect();
        if sorted {
            records.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        }
        records
    }

    fn write(records: &[EncodedRecord]) -> Vec<u8> {
        let mut writer = RunWriter::new(vec![]).unwrap();
        for record in records {
            writer.write(record).unwrap();
        }
        writer.into_inner()
    }

    fn read(bytes: &[u8]) -> Result<Vec<EncodedRecord>, String> {
        let mut reader = RunReader::new(bytes);
        let mut out = vec![];
        while let Some(record) = reader.next()? {
            out.push(record);
        }
        Ok(out)
    }

    #[test]
    fn round_trips_across_blocks_sorted_or_not() {
        for (count, sorted) in [(0, true), (1, true), (5000, true), (5000, false)] {
            let records = records(count, sorted);
            let bytes = write(&records);
            let payloads: usize = records.iter().map(|r| r.payload.len()).sum();
            if count == 5000 {
                assert!(payloads > 3 * BLOCK_BYTES, "{payloads} payload bytes");
            }
            let read = read(&bytes).unwrap();
            assert_eq!(read.len(), records.len());
            for (a, b) in read.iter().zip(&records) {
                assert_eq!(a.key, b.key);
                assert_eq!(a.payload, b.payload);
            }
        }
    }

    #[test]
    fn a_writer_and_its_reader_count_the_same_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("run");
        let records = records(2000, true);
        let mut writer = RunWriter::create(&path).unwrap();
        for record in &records {
            writer.write(record).unwrap();
        }
        let written = writer.finish().unwrap();
        let payloads: usize = records.iter().map(|r| r.payload.len()).sum();
        assert!(written > payloads as u64);
        let mut reader = RunReader::open(&path).unwrap();
        let (mut count, mut read) = (0, 0);
        while reader.next().unwrap().is_some() {
            count += 1;
            read += reader.take_bytes_read();
        }
        assert_eq!(count, records.len());
        assert_eq!(read, written);
        // Block by block, the same.
        let mut reader = RunReader::open(&path).unwrap();
        let (mut count, mut read) = (0, 0);
        while let Some(block) = reader.next_block().unwrap() {
            count += block.keys.len();
            read += block.raw_bytes;
        }
        assert_eq!((count, read), (records.len(), written));
    }

    #[test]
    fn a_releasing_run_file_reads_the_same_bytes_and_gives_them_back() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("run");
        let bytes = (0..3_000_000u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
            .collect::<Vec<_>>();
        std::fs::write(&path, &bytes).unwrap();
        for release in [false, true] {
            let mut file = RunFile::open(&path, release).unwrap();
            file.chunk = 1 << 20;
            let mut read = vec![];
            let mut buffer = [0u8; 70_000];
            loop {
                let n = file.read(&mut buffer).unwrap();
                if n == 0 {
                    break;
                }
                read.extend_from_slice(&buffer[..n]);
            }
            assert!(read == bytes, "release {release}");
            // Released only in whole pages, never past what was read, and
            // not at all without `release`; a file system that can't punch
            // holes turns releasing off.
            assert!(file.released <= file.read && file.released.is_multiple_of(4096));
            if !release {
                assert_eq!(file.released, 0);
            } else if file.release {
                assert!(file.released >= 2 << 20, "{} released", file.released);
                assert_eq!(std::fs::metadata(&path).unwrap().len(), bytes.len() as u64);
                #[cfg(target_os = "linux")]
                {
                    use std::os::unix::fs::MetadataExt;
                    let allocated = std::fs::metadata(&path).unwrap().blocks() * 512;
                    assert!(
                        allocated < bytes.len() as u64,
                        "{allocated} bytes allocated"
                    );
                }
            }
        }
    }

    #[test]
    fn rejects_damage() {
        let bytes = write(&records(3000, true));
        assert!(bytes.len() > 2 * BLOCK_HEADER_BYTES);
        // Cut anywhere but between blocks.
        let first_block = MAGIC.len()
            + BLOCK_HEADER_BYTES
            + (0..STREAMS)
                .map(|i| {
                    let at = MAGIC.len() + 4 + 8 * i;
                    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize
                })
                .sum::<usize>();
        for end in [
            1,
            3,
            5,
            MAGIC.len() + BLOCK_HEADER_BYTES,
            first_block - 1,
            first_block + 1,
            bytes.len() - 1,
        ] {
            assert!(read(&bytes[..end]).is_err(), "prefix {end}");
        }
        assert_eq!(
            read(&bytes[..first_block]).unwrap().len() as u32,
            u32::from_le_bytes(bytes[4..8].try_into().unwrap())
        );
        let damaged = |at: usize, value: u32| {
            let mut copy = bytes.clone();
            copy[at..at + 4].copy_from_slice(&value.to_le_bytes());
            read(&copy)
        };
        // The record count, then a stream's lengths.
        assert!(damaged(4, 0).is_err());
        assert!(damaged(4, u32::MAX).is_err());
        assert!(damaged(4, 1).is_err());
        assert!(damaged(8, 0).is_err());
        assert!(damaged(12, MAX_STREAM_BYTES as u32 + 1).is_err());
        assert!(damaged(12, 1).is_err());
        assert!(damaged(0, u32::from_le_bytes(*b"OTR1")).is_err());
        assert!(damaged(0, u32::from_le_bytes(*b"OTR2")).is_err());
        assert!(read(&[]).is_err());
        assert!(read(&MAGIC).unwrap().is_empty());
    }

    #[test]
    fn refuses_records_beyond_the_limits() {
        let mut writer = RunWriter::new(vec![]).unwrap();
        let mut long = records(1, true).pop().unwrap();
        long.key.layer = Layer::Other("z".repeat(MAX_LAYER_BYTES + 1).into());
        assert!(writer.write(&long).is_err());
        let mut empty = records(1, true).pop().unwrap();
        empty.payload = Payload::of_parts([&[]; PAYLOAD_STREAMS]);
        assert!(writer.write(&empty).is_err());
        assert!(read(&writer.into_inner()).unwrap().is_empty());
    }
}
