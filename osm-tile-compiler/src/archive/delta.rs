//! Delta archives (experimental): the bytes that turn one PMTiles archive into
//! a newer one, so a device holding the old archive downloads only what
//! changed.
//!
//! A delta rebuilds the new archive byte for byte. It doesn't re-encode
//! anything: every part of the new archive (its header, directories,
//! metadata and each distinct tile) is either copied from the old archive,
//! where the old one holds the same bytes anywhere, or carried in the delta.
//! So it works for any PMTiles v3 archive, whichever writer made it, and the
//! result is checked against the new archive's SHA-256 before it is kept.
//!
//! The file, all integers little-endian:
//!
//! ```text
//! magic        8 bytes  "OTCDELTA"
//! version      u32      DELTA_VERSION
//! manifest     u32 length, then that many bytes of JSON (`DeltaManifest`)
//! operations   until the end operation, each led by a tag byte:
//!   0x00 end
//!   0x01 copy     varint offset, varint length: bytes of the old archive
//!   0x02 literal  varint length, then that many bytes
//!   0x03 patch    varint offset, varint length: an old tile's stored bytes;
//!                 u8 its compression (1 none, 2 gzip); u8 how the new tile
//!                 is stored: 255 for no compression, 0 to 9 for zlib-rs
//!                 gzip at that level (as compilers up to 0.7 stored tiles),
//!                 or (version 3) 64 + a level, 0 to 9, for libdeflate gzip;
//!                 varint the new tile's stored length; varint patch length,
//!                 then the patch (`tile_patch`)
//! signatures   (version 2 on) each 97 bytes: u8 algorithm (1 ed25519), the
//!              32-byte public key, the 64-byte signature
//! count        (version 2 on) u32, the number of signatures
//! magic        (version 2 on) 8 bytes "OTCSIGNS"
//! ```
//!
//! The operations, run in order, write the new archive from its first byte to
//! its last.
//!
//! Everything before the signatures, from the magic to the end operation, is
//! what is signed: each signature signs `osm-tile-compiler delta v2`, a zero
//! byte and that span's SHA-256. The manifest is part of it, so a valid
//! signature vouches for both archives' SHA-256 as well as every operation;
//! the footer stands outside it so that a delta can be signed after it is
//! written, and by more than one key. `apply` with trusted keys reads the
//! delta once to check its signatures before it writes anything, and checks
//! the span again as it applies it. A version 1 delta, which has no footer,
//! still applies, as an unsigned delta. Version 3 added the libdeflate
//! levels, so that an older build refuses a delta whose tiles it could not
//! gzip as the new archive stores them, rather than calling it corrupt.
//!
//! A changed tile travels as a patch against the old tile at the same
//! position when the new tile's stored bytes can be reproduced from its
//! decoded bytes, as they can for archives this compiler wrote, and the
//! patch is smaller. Edits rarely change more than a little of a tile, so
//! this is what keeps a delta small.
use super::reader::{ArchiveReader, Entry};
use super::signing::{self, PublicKey, Record, SecretKey, SignatureCheck};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// The manifest's `format`.
pub const DELTA_FORMAT: &str = "osm-tile-compiler-delta";
/// The file layout's version; see `docs/formats.md` for when it changes.
pub const DELTA_VERSION: u32 = 3;
const MAGIC: &[u8; 8] = b"OTCDELTA";
const FOOTER_MAGIC: &[u8; 8] = b"OTCSIGNS";
/// A signature in the footer: algorithm, public key, signature.
const RECORD_BYTES: u64 = 1 + 32 + 64;
/// The footer's signature count and magic.
const FOOTER_TAIL_BYTES: u64 = 4 + 8;
/// More signatures than anyone adds: the footer of a delta claiming more is
/// corrupt.
const MAX_SIGNATURES: u32 = 64;
/// A manifest is a few hundred bytes; anything far larger is not a delta.
const MAX_MANIFEST_BYTES: u32 = 1 << 20;
const TAG_END: u8 = 0;
const TAG_COPY: u8 = 1;
const TAG_LITERAL: u8 = 2;
const TAG_PATCH: u8 = 3;
const BUFFER_BYTES: usize = 1 << 20;

/// An archive a delta names: its size and SHA-256, in lowercase hex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ArchiveDigest {
    pub bytes: u64,
    pub sha256: String,
}

/// How the tiles changed between the two archives, counted by tile ID: a
/// tile is changed when both archives address it with different bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct TileChanges {
    pub unchanged: u64,
    pub changed: u64,
    pub added: u64,
    pub removed: u64,
}

/// What a delta describes, stored at its start.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct DeltaManifest {
    /// Always `DELTA_FORMAT`.
    pub format: String,
    /// The layout's version: `DELTA_VERSION` for deltas this build writes,
    /// or an earlier one.
    pub version: u32,
    /// The archive the delta applies to.
    pub base: ArchiveDigest,
    /// The archive applying it writes.
    pub target: ArchiveDigest,
    /// Bytes of the target copied from the base.
    pub copied_bytes: u64,
    /// Bytes of the target the delta carries as they are.
    pub literal_bytes: u64,
    /// Bytes of the target rebuilt from tiles of the base and patches.
    #[serde(default)]
    pub patched_bytes: u64,
    /// How many tiles were rebuilt from patches.
    #[serde(default)]
    pub patched_tiles: u64,
    pub tiles: TileChanges,
}

/// What `diff` should do besides writing the delta.
#[derive(Debug, Clone, Default)]
#[non_exhaustive]
pub struct DiffOptions {
    /// Sign the delta with this key.
    pub sign_with: Option<SecretKey>,
    /// Also write the tiles that differ (changed, added or removed), one
    /// `z/x/y` per line, to this file, which must not exist yet.
    pub changed_tiles: Option<PathBuf>,
}

/// What `diff` wrote.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct DiffReport {
    pub delta_bytes: u64,
    #[serde(flatten)]
    pub manifest: DeltaManifest,
    /// The public keys, in hex, the delta is signed with.
    pub signed_by: Vec<String>,
    /// Where the list of tiles that differ was written, and how many it holds.
    pub changed_tiles: Option<(PathBuf, u64)>,
}

/// What `apply` wrote.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct ApplyReport {
    pub delta_bytes: u64,
    #[serde(flatten)]
    pub manifest: DeltaManifest,
    /// The public keys, in hex, whose valid signatures the delta carries.
    pub signed_by: Vec<String>,
    /// Whether one of them is a key the caller trusts.
    pub trusted: bool,
}

/// What checking a delta's signatures found, without applying it.
#[derive(Debug, Clone, Serialize)]
#[non_exhaustive]
pub struct DeltaVerification {
    pub delta_bytes: u64,
    #[serde(flatten)]
    pub manifest: DeltaManifest,
    /// The public keys, in hex, whose valid signatures the delta carries.
    pub signed_by: Vec<String>,
    /// Whether one of them is a key the caller trusts.
    pub trusted: bool,
}

type Key = [u8; 16];

fn key(bytes: &[u8]) -> Key {
    Sha256::digest(bytes)[..16].try_into().unwrap()
}

/// A part of an archive file: the header, a directory, the metadata or a
/// tile's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Segment {
    offset: u64,
    length: u64,
}

/// An archive's parts and its tile entries, in tile ID order.
struct Layout {
    file_length: u64,
    tile_compression: u8,
    segments: Vec<Segment>,
    /// Tile entries, each with its data offset made absolute.
    tiles: Vec<Entry>,
}

fn layout(path: &Path) -> Result<Layout, String> {
    let mut reader = ArchiveReader::open(path)?;
    let header = reader.header.clone();
    let mut segments = vec![
        Segment {
            offset: 0,
            length: 127,
        },
        Segment {
            offset: header.root_offset,
            length: header.root_length,
        },
        Segment {
            offset: header.metadata_offset,
            length: header.metadata_length,
        },
    ];
    let mut tiles = Vec::new();
    reader.walk(|_, entry, leaf| {
        let (section_offset, section_length, section) = if leaf {
            (header.leaf_offset, header.leaf_length, "leaf directories")
        } else {
            (header.data_offset, header.data_length, "data section")
        };
        let length = u64::from(entry.length);
        let offset = entry
            .offset
            .checked_add(length)
            .filter(|&end| end <= section_length)
            .and_then(|_| section_offset.checked_add(entry.offset))
            .ok_or_else(|| format!("an entry at {} lies beyond the {section}", entry.offset))?;
        if !leaf {
            tiles.push(Entry { offset, ..entry });
        }
        segments.push(Segment { offset, length });
        Ok(())
    })?;
    segments.retain(|s| s.length > 0);
    segments.sort_unstable();
    segments.dedup();
    if segments.iter().any(|s| {
        s.offset
            .checked_add(s.length)
            .is_none_or(|end| end > reader.file_length)
    }) {
        return Err(format!("{} is truncated", path.display()));
    }
    tiles.sort_unstable_by_key(|e| e.tile_id);
    Ok(Layout {
        file_length: reader.file_length,
        tile_compression: header.tile_compression,
        segments,
        tiles,
    })
}

/// Reads parts of a file mostly in order, without a system call per part.
struct Cursor {
    inner: BufReader<File>,
    position: u64,
    /// The file's length, where the caller needs it.
    length: u64,
}

impl Cursor {
    fn open(path: &Path) -> Result<Self, String> {
        let file =
            File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
        Ok(Self {
            inner: BufReader::with_capacity(BUFFER_BYTES, file),
            position: 0,
            length: 0,
        })
    }

    fn seek(&mut self, offset: u64) -> std::io::Result<()> {
        if offset != self.position {
            let ahead = offset.wrapping_sub(self.position);
            if offset > self.position && ahead < BUFFER_BYTES as u64 {
                self.inner.seek_relative(ahead as i64)?;
            } else {
                self.inner.seek(SeekFrom::Start(offset))?;
            }
            self.position = offset;
        }
        Ok(())
    }

    fn read(&mut self, offset: u64, length: u64) -> std::io::Result<Vec<u8>> {
        self.seek(offset)?;
        let mut bytes = vec![0; length as usize];
        self.inner.read_exact(&mut bytes)?;
        self.position += length;
        Ok(bytes)
    }

    /// Copies `length` bytes at `offset` to `out`.
    fn copy_to(&mut self, offset: u64, length: u64, out: &mut impl Write) -> std::io::Result<()> {
        self.seek(offset)?;
        let copied = std::io::copy(&mut (&mut self.inner).take(length), out)?;
        self.position += copied;
        if copied != length {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(())
    }
}

fn digest(path: &Path) -> Result<ArchiveDigest, String> {
    let mut file =
        File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hasher = HashingWriter::new(std::io::sink());
    let bytes = std::io::copy(&mut file, &mut hasher)
        .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    Ok(ArchiveDigest {
        bytes,
        sha256: hasher.finish(),
    })
}

/// Hashes and counts what passes through it.
struct HashingWriter<W> {
    inner: W,
    hasher: Sha256,
    bytes: u64,
}

impl<W: Write> HashingWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hasher: Sha256::new(),
            bytes: 0,
        }
    }

    fn finish(self) -> String {
        hex::encode(self.hasher.finalize())
    }
}

impl<W: Write> Write for HashingWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let written = self.inner.write(bytes)?;
        self.hasher.update(&bytes[..written]);
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Operation {
    /// Bytes of the base.
    Copy { offset: u64, length: u64 },
    /// Bytes of the target, carried in the delta.
    Literal { offset: u64, length: u64 },
    /// A tile of the target, rebuilt from a tile of the base and a patch.
    Patch(TilePatch),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TilePatch {
    /// Where the base tile's stored bytes are.
    base: Segment,
    /// The base tile's compression, as the PMTiles header codes it.
    base_compression: u8,
    /// How the rebuilt tile is stored: a level code (see `encode_tile`), or
    /// `STORED`.
    level: u8,
    /// The rebuilt tile's stored size.
    target_length: u64,
    patch: Vec<u8>,
}

/// A patch's `level` for tiles stored without compression.
const STORED: u8 = 255;
/// A patch's `level` for libdeflate at level 0 (`crate::tile_gzip`); 1 to 9
/// follow it. Levels 0 to 9 are zlib-rs (`flate2`) at that level.
const LIBDEFLATE: u8 = 64;
/// How many gzip level codes there are: zlib-rs and libdeflate, 0 to 9.
const LEVEL_CODES: usize = 20;
/// Where a gzip level code's answer goes in a `[_; LEVEL_CODES]`, or `None`
/// for a code no tile is stored with.
fn level_slot(level: u8) -> Option<usize> {
    match level {
        0..=9 => Some(usize::from(level)),
        _ if (LIBDEFLATE..=LIBDEFLATE + 9).contains(&level) => {
            Some(10 + usize::from(level - LIBDEFLATE))
        }
        _ => None,
    }
}
/// No tile, decoded, is larger; a delta asking for more is corrupt.
const MAX_TILE_BYTES: usize = 256 << 20;

/// Appends `next`, merging it into the last operation when they continue
/// each other.
fn push(operations: &mut Vec<Operation>, next: Operation) {
    use Operation::{Copy, Literal};
    if let (
        Some(Copy { offset, length }),
        Copy {
            offset: next_offset,
            length: next_length,
        },
    )
    | (
        Some(Literal { offset, length }),
        Literal {
            offset: next_offset,
            length: next_length,
        },
    ) = (operations.last_mut(), &next)
        && *offset + *length == *next_offset
    {
        *length += *next_length;
        return;
    }
    operations.push(next);
}

/// A tile's decoded bytes, for the compressions patches support.
fn decode_tile(bytes: &[u8], compression: u8) -> Option<Vec<u8>> {
    match compression {
        1 | 2 => super::reader::decompress(bytes, compression).ok(),
        _ => None,
    }
}

/// Stores a decoded tile as a compiler does: as it is (`STORED`), gzipped
/// by libdeflate at `level - LIBDEFLATE` as this compiler gzips tiles, or by
/// zlib-rs at `level` as compilers up to 0.7 did. `level` is one
/// `level_slot` knows.
fn encode_tile(raw: &[u8], level: u8) -> Vec<u8> {
    if level == STORED {
        return raw.to_vec();
    }
    if level >= LIBDEFLATE {
        return crate::tile_gzip::gzip(raw, u32::from(level - LIBDEFLATE))
            .expect("libdeflate's output buffer holds its bound");
    }
    let mut encoder = flate2::write::GzEncoder::new(
        Vec::with_capacity(raw.len() / 2),
        flate2::Compression::new(u32::from(level)),
    );
    encoder.write_all(raw).unwrap();
    encoder.finish().unwrap()
}

/// Reads `length` bytes at `offset` without a shared position, so many
/// threads can read one file at once.
fn read_at(file: &File, offset: u64, length: u64) -> std::io::Result<Vec<u8>> {
    let mut bytes = vec![0; length as usize];
    #[cfg(unix)]
    std::os::unix::fs::FileExt::read_exact_at(file, &mut bytes, offset)?;
    #[cfg(windows)]
    {
        let mut done = 0;
        while done < bytes.len() {
            let read = std::os::windows::fs::FileExt::seek_read(
                file,
                &mut bytes[done..],
                offset + done as u64,
            )?;
            if read == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += read;
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _held = LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = file;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(&mut bytes)?;
    }
    Ok(bytes)
}

/// The first gzip level code, tried in the order `first`, libdeflate at the
/// default level, then at 0 to 9, then zlib-rs at 6, then at 0 to 9, that
/// `reproduces`; `tried` remembers each code's answer so no code is encoded
/// twice for a tile.
fn find_level(
    first: Option<u8>,
    tried: &mut [Option<bool>; LEVEL_CODES],
    mut reproduces: impl FnMut(u8) -> bool,
) -> Option<u8> {
    let default = LIBDEFLATE + crate::tile_gzip::DEFAULT_LEVEL as u8;
    first
        .into_iter()
        .chain([default])
        .chain(LIBDEFLATE..=LIBDEFLATE + 9)
        .chain([6])
        .chain(0..=9)
        .find(|&level| {
            level_slot(level)
                .is_some_and(|slot| *tried[slot].get_or_insert_with(|| reproduces(level)))
        })
}

/// What patching one changed tile would give, worked out without the
/// patcher's running state so that tiles can be tried in parallel.
/// `Patcher::settle` then takes the trials in tile order and decides each
/// exactly as trying the tiles one after another would.
enum Trial {
    /// Not tried: the patcher had given up, or the part is no tile.
    Skipped,
    /// No base tile at the position, or a tile that can't be decoded.
    Unpatchable,
    /// Reading the base tile failed.
    Failed(String),
    /// No gzip level stores the decoded tile as the target stores it.
    Unreproducible,
    Reproducible {
        base: Segment,
        /// Each gzip level code's answer, for the codes tried so far.
        tried: [Option<bool>; LEVEL_CODES],
        /// The patch, when it is smaller than the tile and rebuilds it.
        patch: Option<Vec<u8>>,
    },
}

/// Finds patches for the target's changed tiles. A patch needs the target's
/// stored bytes to be reproducible from the decoded tile, which holds for
/// archives this compiler wrote; for others it soon stops trying.
struct Patcher<'a> {
    base_tiles: &'a [Entry],
    base_file: &'a File,
    base_compression: u8,
    target_compression: u8,
    /// The gzip level that last reproduced a tile.
    level: Option<u8>,
    hits: u32,
    misses: u32,
}

impl Patcher<'_> {
    fn base_tile(&self, tile_id: u64) -> Option<Segment> {
        let at = self.base_tiles.partition_point(|e| e.tile_id <= tile_id);
        let entry = self.base_tiles.get(at.checked_sub(1)?)?;
        (tile_id < entry.tile_id + u64::from(entry.run_length)).then_some(Segment {
            offset: entry.offset,
            length: u64::from(entry.length),
        })
    }

    /// Whether it has stopped trying: 16 tiles in, none reproducible.
    fn given_up(&self) -> bool {
        self.hits == 0 && self.misses >= 16
    }

    /// Tries a patch for the target tile `tile_id`, stored as `stored`,
    /// trying the gzip level `guess` first. Changes nothing, so it can run on
    /// many tiles at once.
    fn trial(&self, guess: Option<u8>, tile_id: u64, stored: &[u8]) -> Trial {
        let Some(base) = self.base_tile(tile_id) else {
            return Trial::Unpatchable;
        };
        let old = match read_at(self.base_file, base.offset, base.length) {
            Ok(old) => old,
            Err(e) => return Trial::Failed(format!("Failed to read the old archive: {e}")),
        };
        let (Some(old), Some(new)) = (
            decode_tile(&old, self.base_compression),
            decode_tile(stored, self.target_compression),
        ) else {
            return Trial::Unpatchable;
        };
        let mut tried = [None; LEVEL_CODES];
        if self.target_compression != 1
            && find_level(guess, &mut tried, |level| {
                encode_tile(&new, level) == stored
            })
            .is_none()
        {
            return Trial::Unreproducible;
        }
        let patch = super::tile_patch::encode(&old, &new);
        let patch = (patch.len() + 32 < stored.len()
            && super::tile_patch::decode(&old, &patch, new.len()).as_deref() == Ok(&new[..]))
        .then_some(patch);
        Trial::Reproducible { base, tried, patch }
    }

    /// Decides the patch for a tile stored as `stored` from its trial, in
    /// tile order: the patch, if any, that trying the tiles one after
    /// another would have found.
    fn settle(&mut self, trial: Trial, stored: &[u8]) -> Result<Option<TilePatch>, String> {
        if self.given_up() {
            return Ok(None);
        }
        let (base, mut tried, patch) = match trial {
            Trial::Skipped | Trial::Unpatchable => return Ok(None),
            Trial::Failed(error) => return Err(error),
            Trial::Unreproducible => {
                self.misses += 1;
                return Ok(None);
            }
            Trial::Reproducible { base, tried, patch } => (base, tried, patch),
        };
        let level = if self.target_compression == 1 {
            STORED
        } else {
            // The trial guessed which level the tiles before would leave
            // here; when it guessed wrong, try the levels in this order,
            // encoding those the trial didn't.
            let mut new = None;
            let level = find_level(self.level, &mut tried, |level| {
                let new = new.get_or_insert_with(|| {
                    decode_tile(stored, self.target_compression).unwrap_or_default()
                });
                encode_tile(new, level) == stored
            })
            .ok_or("a tile's gzip level was lost between trying and settling")?;
            self.level = Some(level);
            level
        };
        let Some(patch) = patch else {
            return Ok(None);
        };
        self.hits += 1;
        Ok(Some(TilePatch {
            base,
            base_compression: self.base_compression,
            level,
            target_length: stored.len() as u64,
            patch,
        }))
    }
}

/// Bytes of the target between its parts, such as a writer's padding: copied
/// when the base holds the same bytes at the same place.
fn gap(
    base: &mut Cursor,
    target: &mut Cursor,
    offset: u64,
    length: u64,
) -> Result<Operation, String> {
    let failed = |e: std::io::Error| format!("Failed to read an archive: {e}");
    if offset + length <= base.length
        && length <= BUFFER_BYTES as u64
        && base.read(offset, length).map_err(failed)?
            == target.read(offset, length).map_err(failed)?
    {
        return Ok(Operation::Copy { offset, length });
    }
    Ok(Operation::Literal { offset, length })
}

/// Counts tile changes by walking both archives' entries in tile ID order;
/// with `differing`, also lists the tile IDs changed, added or removed.
fn tile_changes(
    base: &[Entry],
    base_keys: &HashMap<Segment, Key>,
    target: &[Entry],
    target_keys: &HashMap<Segment, Key>,
    mut differing: Option<&mut Vec<u64>>,
) -> TileChanges {
    let mut differs = |id: u64| {
        if let Some(list) = differing.as_deref_mut() {
            list.push(id);
        }
    };
    let expand = |entries: &[Entry], keys: &HashMap<Segment, Key>| {
        let keyed: Vec<(Entry, Key)> = entries
            .iter()
            .map(|e| {
                let segment = Segment {
                    offset: e.offset,
                    length: u64::from(e.length),
                };
                (*e, keys.get(&segment).copied().unwrap_or_default())
            })
            .collect();
        keyed.into_iter().flat_map(|(e, k)| {
            (e.tile_id..e.tile_id + u64::from(e.run_length)).map(move |id| (id, k))
        })
    };
    let mut changes = TileChanges::default();
    let mut base = expand(base, base_keys).peekable();
    let mut target = expand(target, target_keys).peekable();
    loop {
        match (base.peek().copied(), target.peek().copied()) {
            (None, None) => break,
            (Some((b, _)), None) => {
                changes.removed += 1;
                differs(b);
                base.next();
            }
            (None, Some((t, _))) => {
                changes.added += 1;
                differs(t);
                target.next();
            }
            (Some((b, bk)), Some((t, tk))) => {
                if b < t {
                    changes.removed += 1;
                    differs(b);
                    base.next();
                } else if t < b {
                    changes.added += 1;
                    differs(t);
                    target.next();
                } else {
                    if bk == tk {
                        changes.unchanged += 1;
                    } else {
                        changes.changed += 1;
                        differs(b);
                    }
                    base.next();
                    target.next();
                }
            }
        }
    }
    changes
}

fn write_varint(out: &mut impl Write, mut value: u64) -> std::io::Result<()> {
    while value >= 0x80 {
        out.write_all(&[(value as u8) | 0x80])?;
        value >>= 7;
    }
    out.write_all(&[value as u8])
}

fn read_varint(input: &mut impl Read) -> Result<u64, String> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let mut byte = [0u8];
        input
            .read_exact(&mut byte)
            .map_err(|_| "the delta ends inside an operation".to_string())?;
        value |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] < 0x80 {
            return Ok(value);
        }
    }
    Err("the delta holds a varint longer than 10 bytes".into())
}

/// A file written beside its destination and moved into place only once it
/// is complete; dropped unfinished, it is removed.
struct PendingFile {
    temporary: PathBuf,
    destination: PathBuf,
    kept: bool,
    /// Whether the file may replace one already at `destination`: the
    /// rename then swaps it in at once, so a server reading the old file
    /// sees either it or the new one, never a mix.
    replace: bool,
}

/// Where [`diff`] and [`apply`] write `output` until it is complete:
/// `<output>.partial`, removed if they fail.
pub fn partial_path(output: &Path) -> PathBuf {
    let mut name = output.file_name().unwrap_or_default().to_os_string();
    name.push(".partial");
    output.with_file_name(name)
}

impl PendingFile {
    fn create(destination: &Path) -> Result<(Self, File), String> {
        Self::create_with(destination, false)
    }

    fn create_with(destination: &Path, replace: bool) -> Result<(Self, File), String> {
        if !replace && destination.exists() {
            return Err(format!("{} already exists", destination.display()));
        }
        if destination.file_name().is_none() {
            return Err(format!("{} is not a file path", destination.display()));
        }
        let temporary = partial_path(destination);
        let file = File::options()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(|e| format!("Failed to create {}: {e}", temporary.display()))?;
        Ok((
            Self {
                temporary,
                destination: destination.to_owned(),
                kept: false,
                replace,
            },
            file,
        ))
    }

    fn keep(mut self, file: File) -> Result<(), String> {
        file.sync_all()
            .map_err(|e| format!("Failed to write {}: {e}", self.temporary.display()))?;
        drop(file);
        if !self.replace && self.destination.exists() {
            return Err(format!("{} already exists", self.destination.display()));
        }
        std::fs::rename(&self.temporary, &self.destination)
            .map_err(|e| format!("Failed to write {}: {e}", self.destination.display()))?;
        self.kept = true;
        Ok(())
    }
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if !self.kept {
            let _ = std::fs::remove_file(&self.temporary);
        }
    }
}

/// Target bytes `diff` reads before trying a batch's tiles, and `apply`
/// before rebuilding a batch's patched tiles: enough to keep every thread
/// busy, little enough to hold.
const BATCH_BYTES: u64 = 32 << 20;

/// A part of the target in a batch `diff` is working on.
enum Part {
    /// Its operation is already known: a gap or an overlap.
    Ready(Operation),
    /// A part read, waiting to be hashed and perhaps patched.
    Read { segment: Segment, bytes: Vec<u8> },
}

/// Writes the delta that turns the archive `base` into `target` to `output`,
/// which must not exist yet. Before keeping it, rebuilds `target` from it
/// and checks the result.
pub(super) fn diff(
    base: &Path,
    target: &Path,
    output: &Path,
    options: &DiffOptions,
) -> Result<DiffReport, String> {
    if let Some(list) = &options.changed_tiles
        && list.exists()
    {
        return Err(format!("{} already exists", list.display()));
    }
    let ((base_digest, target_digest), (base_layout, target_layout)) = rayon::join(
        || rayon::join(|| digest(base), || digest(target)),
        || rayon::join(|| layout(base), || layout(target)),
    );
    let (base_digest, target_digest) = (base_digest?, target_digest?);
    let (base_layout, target_layout) = (base_layout?, target_layout?);

    // Every distinct part of the base, by content. The parts are read in
    // order, hashed in parallel and indexed in order, so the first of equal
    // parts is the one kept.
    let mut base_index: HashMap<Key, Segment> = HashMap::with_capacity(base_layout.segments.len());
    let mut base_keys: HashMap<Segment, Key> = HashMap::with_capacity(base_layout.segments.len());
    let mut cursor = Cursor::open(base)?;
    for batch in base_layout.segments.chunks(4096) {
        let parts = batch
            .iter()
            .map(|segment| cursor.read(segment.offset, segment.length))
            .collect::<std::io::Result<Vec<_>>>()
            .map_err(|e| format!("Failed to read {}: {e}", base.display()))?;
        let keys: Vec<Key> = parts.par_iter().map(|bytes| key(bytes)).collect();
        for (&segment, k) in batch.iter().zip(keys) {
            base_index.entry(k).or_insert(segment);
            base_keys.insert(segment, k);
        }
    }

    // Cover the target from its first byte to its last. Its parts are read
    // in order a batch at a time; each batch's parts are hashed and its
    // changed tiles tried as patches in parallel, then the batch is settled
    // in order, so the operations are those one thread would choose.
    let mut operations = Vec::new();
    let mut target_keys: HashMap<Segment, Key> =
        HashMap::with_capacity(target_layout.segments.len());
    let mut cursor = Cursor::open(target)?;
    let mut base_cursor = Cursor::open(base)?;
    base_cursor.length = base_layout.file_length;
    let base_file =
        File::open(base).map_err(|e| format!("Failed to open {}: {e}", base.display()))?;
    let target_tile_of: HashMap<Segment, u64> = target_layout
        .tiles
        .iter()
        .rev()
        .map(|e| {
            let segment = Segment {
                offset: e.offset,
                length: u64::from(e.length),
            };
            (segment, e.tile_id)
        })
        .collect();
    let mut patcher = Patcher {
        base_tiles: &base_layout.tiles,
        base_file: &base_file,
        base_compression: base_layout.tile_compression,
        target_compression: target_layout.tile_compression,
        level: None,
        hits: 0,
        misses: 0,
    };
    // A batch starts small, so an archive whose tiles can't be patched is
    // given up on after a few tiles' work, as one thread would, and grows to
    // keep every thread busy.
    let mut batch_parts = 64;
    let mut parts: Vec<Part> = Vec::new();
    let mut batch_bytes = 0u64;
    let mut covered = 0u64;
    let mut segments = target_layout.segments.iter().peekable();
    while let Some(&segment) = segments.next() {
        let end = segment.offset + segment.length;
        if end > covered {
            if segment.offset < covered {
                // Overlaps the previous part: carry the rest as it is.
                parts.push(Part::Ready(Operation::Literal {
                    offset: covered,
                    length: end - covered,
                }));
            } else {
                if segment.offset > covered {
                    let gap = gap(
                        &mut base_cursor,
                        &mut cursor,
                        covered,
                        segment.offset - covered,
                    )?;
                    parts.push(Part::Ready(gap));
                }
                let bytes = cursor
                    .read(segment.offset, segment.length)
                    .map_err(|e| format!("Failed to read {}: {e}", target.display()))?;
                batch_bytes += segment.length;
                parts.push(Part::Read { segment, bytes });
            }
            covered = end;
        }
        if segments.peek().is_some() && parts.len() < batch_parts && batch_bytes < BATCH_BYTES {
            continue;
        }
        let guess = patcher.level;
        let given_up = patcher.given_up();
        let tried: Vec<Option<(Key, Trial)>> = parts
            .par_iter()
            .map(|part| {
                let Part::Read { segment, bytes } = part else {
                    return None;
                };
                let k = key(bytes);
                let trial = match (base_index.get(&k), target_tile_of.get(segment)) {
                    (Some(found), _) if found.length == segment.length => Trial::Skipped,
                    (_, Some(&tile_id)) if !given_up => patcher.trial(guess, tile_id, bytes),
                    _ => Trial::Skipped,
                };
                Some((k, trial))
            })
            .collect();
        for (part, tried) in parts.drain(..).zip(tried) {
            let operation = match (part, tried) {
                (Part::Ready(operation), _) => operation,
                (Part::Read { segment, bytes }, Some((k, trial))) => {
                    target_keys.insert(segment, k);
                    match base_index.get(&k) {
                        Some(found) if found.length == segment.length => Operation::Copy {
                            offset: found.offset,
                            length: found.length,
                        },
                        _ => patcher.settle(trial, &bytes)?.map_or(
                            Operation::Literal {
                                offset: segment.offset,
                                length: segment.length,
                            },
                            Operation::Patch,
                        ),
                    }
                }
                (Part::Read { .. }, None) => unreachable!("every part read is hashed"),
            };
            push(&mut operations, operation);
        }
        batch_bytes = 0;
        batch_parts = (batch_parts * 2).min(1 << 16);
    }
    if covered < target_layout.file_length {
        let gap = gap(
            &mut base_cursor,
            &mut cursor,
            covered,
            target_layout.file_length - covered,
        )?;
        push(&mut operations, gap);
    }
    if target_layout.file_length != target_digest.bytes
        || base_layout.file_length != base_digest.bytes
    {
        return Err("an archive changed while it was being read".into());
    }

    let (mut copied_bytes, mut literal_bytes, mut patched_bytes, mut patched_tiles) = (0, 0, 0, 0);
    for operation in &operations {
        match operation {
            Operation::Copy { length, .. } => copied_bytes += length,
            Operation::Literal { length, .. } => literal_bytes += length,
            Operation::Patch(patch) => {
                patched_bytes += patch.target_length;
                patched_tiles += 1;
            }
        }
    }
    let manifest = DeltaManifest {
        format: DELTA_FORMAT.into(),
        version: DELTA_VERSION,
        base: base_digest,
        target: target_digest,
        copied_bytes,
        literal_bytes,
        patched_bytes,
        patched_tiles,
        tiles: TileChanges::default(),
    };
    let mut differing = options.changed_tiles.as_ref().map(|_| Vec::new());
    let manifest = DeltaManifest {
        tiles: tile_changes(
            &base_layout.tiles,
            &base_keys,
            &target_layout.tiles,
            &target_keys,
            differing.as_mut(),
        ),
        ..manifest
    };

    let (pending, file) = PendingFile::create(output)?;
    let failed = |e: std::io::Error| format!("Failed to write {}: {e}", output.display());
    let mut out = HashingWriter::new(BufWriter::with_capacity(BUFFER_BYTES, file));
    let manifest_json = serde_json::to_vec(&manifest).map_err(|e| e.to_string())?;
    out.write_all(MAGIC).map_err(failed)?;
    out.write_all(&DELTA_VERSION.to_le_bytes())
        .map_err(failed)?;
    out.write_all(&(manifest_json.len() as u32).to_le_bytes())
        .map_err(failed)?;
    out.write_all(&manifest_json).map_err(failed)?;
    for operation in &operations {
        match *operation {
            Operation::Patch(ref patch) => {
                out.write_all(&[TAG_PATCH]).map_err(failed)?;
                write_varint(&mut out, patch.base.offset).map_err(failed)?;
                write_varint(&mut out, patch.base.length).map_err(failed)?;
                out.write_all(&[patch.base_compression, patch.level])
                    .map_err(failed)?;
                write_varint(&mut out, patch.target_length).map_err(failed)?;
                write_varint(&mut out, patch.patch.len() as u64).map_err(failed)?;
                out.write_all(&patch.patch).map_err(failed)?;
            }
            Operation::Copy { offset, length } => {
                out.write_all(&[TAG_COPY]).map_err(failed)?;
                write_varint(&mut out, offset).map_err(failed)?;
                write_varint(&mut out, length).map_err(failed)?;
            }
            Operation::Literal { offset, length } => {
                out.write_all(&[TAG_LITERAL]).map_err(failed)?;
                write_varint(&mut out, length).map_err(failed)?;
                cursor
                    .copy_to(offset, length, &mut out)
                    .map_err(|e| format!("Failed to read {}: {e}", target.display()))?;
            }
        }
    }
    out.write_all(&[TAG_END]).map_err(failed)?;
    let HashingWriter {
        inner: mut out,
        hasher,
        bytes: signed_bytes,
    } = out;
    let signed: [u8; 32] = hasher.finalize().into();
    let mut records = Vec::new();
    if let Some(key) = &options.sign_with {
        signing::add(&mut records, key, &signing::delta_message(&signed));
    }
    write_footer(&mut out, &records).map_err(failed)?;
    let file = out.into_inner().map_err(|e| failed(e.into_error()))?;
    let delta_bytes = file.metadata().map_err(failed)?.len();

    // Rebuild the target from what was written, without keeping it, and
    // check the signatures.
    let written = open_delta(&pending.temporary)?;
    if written.signed_end != signed_bytes
        || signed_digest(&pending.temporary, signed_bytes)? != signed
    {
        return Err("the delta was not written as it was made".into());
    }
    let checked = signing::check(
        &written.records,
        &signing::delta_message(&signed),
        &[],
        "the delta",
    )?;
    let mut delta = BufReader::with_capacity(
        BUFFER_BYTES,
        File::open(&pending.temporary).map_err(failed)?,
    );
    read_manifest_from(&mut delta)?;
    let mut rebuilt = HashingWriter::new(std::io::sink());
    let mut operations = (&mut delta).take(written.signed_end - written.header_bytes);
    run(base, &written.manifest, &mut operations, &mut rebuilt)?;
    if operations.limit() != 0
        || rebuilt.bytes != written.manifest.target.bytes
        || rebuilt.finish() != written.manifest.target.sha256
    {
        return Err(format!(
            "the delta does not rebuild {}; nothing was written",
            target.display()
        ));
    }
    // The archives' tile IDs are checked before the delta is kept: a
    // crafted archive may hold one past PMTiles' highest.
    let changed = match (&options.changed_tiles, differing) {
        (Some(path), Some(ids)) => {
            let mut tiles = ids
                .into_iter()
                .map(|id| {
                    let tile = pmtiles::TileId::new(id)
                        .map_err(|e| format!("tile ID {id} in the archives: {e}"))?;
                    let coord = pmtiles::TileCoord::from(tile);
                    Ok((coord.z(), coord.x(), coord.y()))
                })
                .collect::<Result<Vec<_>, String>>()?;
            tiles.sort_unstable();
            Some((path, tiles))
        }
        _ => None,
    };
    // Leave the delta staged until the optional list has been written.
    let changed_tiles = match changed {
        Some((path, tiles)) => Some((path.clone(), crate::tile_list::write(path, tiles)?)),
        None => None,
    };
    if let Err(error) = pending.keep(file) {
        // write uses create_new, so only a list created by this invocation
        // needs rolling back.
        if let Some((path, _)) = &changed_tiles
            && let Err(cleanup) = std::fs::remove_file(path)
        {
            return Err(format!(
                "{error}; failed to remove {}: {cleanup}",
                path.display()
            ));
        }
        return Err(error);
    }
    Ok(DiffReport {
        delta_bytes,
        manifest,
        signed_by: checked.signed_by,
        changed_tiles,
    })
}

fn write_footer(out: &mut impl Write, records: &[Record]) -> std::io::Result<()> {
    for record in records {
        out.write_all(&[signing::ED25519])?;
        out.write_all(&record.key)?;
        out.write_all(&record.signature)?;
    }
    out.write_all(&(records.len() as u32).to_le_bytes())?;
    out.write_all(FOOTER_MAGIC)
}

/// A delta's manifest and signatures, and where its parts lie.
struct DeltaFile {
    manifest: DeltaManifest,
    bytes: u64,
    /// The magic, version and manifest.
    header_bytes: u64,
    /// Where the signed span, up to and including the end operation, ends:
    /// the footer's start, or the file's end for a version 1 delta.
    signed_end: u64,
    records: Vec<Record>,
}

/// Reads a delta's manifest and footer.
fn open_delta(path: &Path) -> Result<DeltaFile, String> {
    let named = |e: String| format!("{}: {e}", path.display());
    let mut file =
        File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let bytes = file.metadata().map_err(|e| e.to_string())?.len();
    let mut input = BufReader::new(&mut file);
    let manifest = read_manifest_from(&mut input).map_err(named)?;
    let header_bytes = input.stream_position().map_err(|e| e.to_string())?;
    drop(input);
    if manifest.version == 1 {
        return Ok(DeltaFile {
            manifest,
            bytes,
            header_bytes,
            signed_end: bytes,
            records: Vec::new(),
        });
    }
    let footer_error = || named(corrupt("its signature footer is damaged"));
    let tail_at = bytes
        .checked_sub(FOOTER_TAIL_BYTES)
        .filter(|&at| at > header_bytes)
        .ok_or_else(footer_error)?;
    let tail = read_at(&file, tail_at, FOOTER_TAIL_BYTES).map_err(|e| e.to_string())?;
    let count = u32::from_le_bytes(tail[..4].try_into().unwrap());
    if &tail[4..] != FOOTER_MAGIC || count > MAX_SIGNATURES {
        return Err(footer_error());
    }
    let records_bytes = u64::from(count) * RECORD_BYTES;
    let signed_end = tail_at
        .checked_sub(records_bytes)
        .filter(|&end| end > header_bytes)
        .ok_or_else(footer_error)?;
    let raw = read_at(&file, signed_end, records_bytes).map_err(|e| e.to_string())?;
    let records = raw
        .as_chunks::<{ RECORD_BYTES as usize }>()
        .0
        .iter()
        .map(|record| {
            if record[0] != signing::ED25519 {
                return Err(named(corrupt("a signature names an unknown algorithm")));
            }
            Ok(Record {
                key: record[1..33].try_into().unwrap(),
                signature: record[33..].try_into().unwrap(),
            })
        })
        .collect::<Result<_, _>>()?;
    Ok(DeltaFile {
        manifest,
        bytes,
        header_bytes,
        signed_end,
        records,
    })
}

/// The SHA-256 of a file's first `length` bytes.
fn signed_digest(path: &Path, length: u64) -> Result<[u8; 32], String> {
    let file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let mut hashing = HashingWriter::new(std::io::sink());
    let read = std::io::copy(
        &mut BufReader::with_capacity(BUFFER_BYTES, file).take(length),
        &mut hashing,
    )
    .map_err(|e| format!("Failed to read {}: {e}", path.display()))?;
    if read != length {
        return Err(format!("{} changed while it was read", path.display()));
    }
    Ok(hashing.hasher.finalize().into())
}

/// Checks a delta's signatures: every one must be valid, and with `trusted`
/// keys, one must be by a trusted key. Returns the signed span's digest when
/// it was read.
fn check_signatures(
    path: &Path,
    delta: &DeltaFile,
    trusted: &[PublicKey],
) -> Result<(SignatureCheck, Option<[u8; 32]>), String> {
    let what = path.display().to_string();
    if delta.records.is_empty() && trusted.is_empty() {
        return Ok((
            SignatureCheck {
                signed_by: Vec::new(),
                trusted: false,
            },
            None,
        ));
    }
    if delta.records.is_empty() {
        let checked = signing::check(&[], &[], trusted, &what)?;
        return Ok((checked, None));
    }
    let digest = signed_digest(path, delta.signed_end)?;
    let checked = signing::check(
        &delta.records,
        &signing::delta_message(&digest),
        trusted,
        &what,
    )?;
    Ok((checked, Some(digest)))
}

/// Checks the delta at `path`'s signatures without applying it.
pub(super) fn verify(path: &Path, trusted: &[PublicKey]) -> Result<DeltaVerification, String> {
    let delta = open_delta(path)?;
    let (checked, _) = check_signatures(path, &delta, trusted)?;
    Ok(DeltaVerification {
        delta_bytes: delta.bytes,
        manifest: delta.manifest,
        signed_by: checked.signed_by,
        trusted: checked.trusted,
    })
}

/// Adds a signature by `key` to the delta at `path`, in place, replacing an
/// earlier one by the same key. The operations and manifest are unchanged.
pub(super) fn sign(path: &Path, key: &SecretKey) -> Result<SignatureCheck, String> {
    let delta = open_delta(path)?;
    if delta.manifest.version == 1 {
        return Err(format!(
            "{} is a version 1 delta, which has no room for signatures; write it again with diff",
            path.display()
        ));
    }
    let digest = signed_digest(path, delta.signed_end)?;
    let message = signing::delta_message(&digest);
    let mut records = delta.records;
    let what = path.display().to_string();
    signing::check(&records, &message, &[], &what)?;
    signing::add(&mut records, key, &message);
    let failed = |e: std::io::Error| format!("Failed to write {}: {e}", path.display());
    let mut file = File::options().write(true).open(path).map_err(failed)?;
    file.seek(SeekFrom::Start(delta.signed_end))
        .map_err(failed)?;
    let mut footer = Vec::new();
    write_footer(&mut footer, &records).map_err(failed)?;
    file.write_all(&footer).map_err(failed)?;
    file.set_len(delta.signed_end + footer.len() as u64)
        .map_err(failed)?;
    file.sync_all().map_err(failed)?;
    signing::check(&records, &message, &[], &what)
}

/// Hashes what is read through it.
struct HashingReader<R> {
    inner: R,
    hasher: Sha256,
}

impl<R: Read> Read for HashingReader<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let read = self.inner.read(buffer)?;
        self.hasher.update(&buffer[..read]);
        Ok(read)
    }
}

fn read_manifest_from(input: &mut impl Read) -> Result<DeltaManifest, String> {
    let mut lead = [0u8; 16];
    input
        .read_exact(&mut lead)
        .map_err(|_| "not a delta: too short".to_string())?;
    if &lead[..8] != MAGIC {
        return Err("not a delta archive".into());
    }
    let version = u32::from_le_bytes(lead[8..12].try_into().unwrap());
    if !(1..=DELTA_VERSION).contains(&version) {
        return Err(format!(
            "delta version {version} is not supported; this build reads versions 1 to {DELTA_VERSION}"
        ));
    }
    let length = u32::from_le_bytes(lead[12..16].try_into().unwrap());
    if length > MAX_MANIFEST_BYTES {
        return Err("not a delta: its manifest is too large".into());
    }
    let mut json = vec![0; length as usize];
    input
        .read_exact(&mut json)
        .map_err(|_| "the delta ends inside its manifest".to_string())?;
    let manifest: DeltaManifest =
        serde_json::from_slice(&json).map_err(|e| format!("the delta's manifest: {e}"))?;
    if manifest.format != DELTA_FORMAT || manifest.version != version {
        return Err("the delta's manifest names another format".into());
    }
    Ok(manifest)
}

/// Reads the manifest at the start of the delta at `path`.
pub(super) fn read_manifest(path: &Path) -> Result<DeltaManifest, String> {
    let file = File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    read_manifest_from(&mut BufReader::new(file)).map_err(|e| format!("{}: {e}", path.display()))
}

/// One operation of a delta, read and checked, waiting to be run.
enum Step {
    Copy {
        offset: u64,
        length: u64,
    },
    Literal(Vec<u8>),
    /// A literal too large to hold: copied straight from the delta, so it
    /// is always the last step of its batch.
    LongLiteral(u64),
    Patch {
        offset: u64,
        base_length: u64,
        base_compression: u8,
        level: u8,
        length: u64,
        patch: Vec<u8>,
    },
}

fn corrupt(what: &str) -> String {
    format!("the delta is corrupt: {what}")
}

/// Reads and checks the delta's next operation, counting what it writes in
/// `written`; `None` at the end operation.
fn read_step(
    manifest: &DeltaManifest,
    delta: &mut impl Read,
    written: &mut u64,
) -> Result<Option<Step>, String> {
    let mut tag = [0u8];
    delta
        .read_exact(&mut tag)
        .map_err(|_| corrupt("it ends before its last operation"))?;
    let (step, length) = match tag[0] {
        TAG_END => return Ok(None),
        TAG_COPY => {
            let offset = read_varint(delta)?;
            let length = read_varint(delta)?;
            if offset
                .checked_add(length)
                .is_none_or(|end| end > manifest.base.bytes)
            {
                return Err(corrupt("it copies bytes beyond the old archive"));
            }
            if *written + length > manifest.target.bytes {
                return Err(corrupt("it writes past the new archive's size"));
            }
            (Step::Copy { offset, length }, length)
        }
        TAG_LITERAL => {
            let length = read_varint(delta)?;
            if *written + length > manifest.target.bytes {
                return Err(corrupt("it writes past the new archive's size"));
            }
            if length > BUFFER_BYTES as u64 {
                (Step::LongLiteral(length), length)
            } else {
                let mut bytes = vec![0; length as usize];
                delta
                    .read_exact(&mut bytes)
                    .map_err(|_| corrupt("it ends inside a literal"))?;
                (Step::Literal(bytes), length)
            }
        }
        TAG_PATCH => {
            let offset = read_varint(delta)?;
            let base_length = read_varint(delta)?;
            let mut codes = [0u8; 2];
            delta
                .read_exact(&mut codes)
                .map_err(|_| corrupt("it ends inside a patch"))?;
            let [base_compression, level] = codes;
            let length = read_varint(delta)?;
            let patch_length = read_varint(delta)?;
            if offset
                .checked_add(base_length)
                .is_none_or(|end| end > manifest.base.bytes)
                || base_length > MAX_TILE_BYTES as u64
            {
                return Err(corrupt("it patches bytes beyond the old archive"));
            }
            if *written + length > manifest.target.bytes || patch_length > length {
                return Err(corrupt("it writes past the new archive's size"));
            }
            if level != STORED && level_slot(level).is_none() {
                return Err(corrupt("a patch names an unknown compression"));
            }
            let mut patch = vec![0; patch_length as usize];
            delta
                .read_exact(&mut patch)
                .map_err(|_| corrupt("it ends inside a patch"))?;
            let step = Step::Patch {
                offset,
                base_length,
                base_compression,
                level,
                length,
                patch,
            };
            (step, length)
        }
        other => return Err(corrupt(&format!("unknown operation {other}"))),
    };
    *written += length;
    Ok(Some(step))
}

/// Rebuilds a patched tile's stored bytes from the base archive.
fn rebuild_tile(base: &Path, base_file: &File, step: &Step) -> Result<Vec<u8>, String> {
    let Step::Patch {
        offset,
        base_length,
        base_compression,
        level,
        length,
        ref patch,
    } = *step
    else {
        unreachable!("only patches are rebuilt");
    };
    let old = read_at(base_file, offset, base_length)
        .map_err(|e| format!("Failed to read {}: {e}", base.display()))?;
    let old = decode_tile(&old, base_compression)
        .ok_or_else(|| corrupt("a patch's old tile can't be decoded"))?;
    let new = super::tile_patch::decode(&old, patch, MAX_TILE_BYTES).map_err(|e| corrupt(&e))?;
    let stored = encode_tile(&new, level);
    if stored.len() as u64 != length {
        return Err(corrupt("a patched tile has the wrong size"));
    }
    Ok(stored)
}

/// Runs a delta's operations, after its manifest, writing the target to `out`.
/// Operations are read a batch at a time; a batch's patched tiles are
/// rebuilt in parallel and everything is written in order.
fn run(
    base: &Path,
    manifest: &DeltaManifest,
    delta: &mut impl Read,
    out: &mut impl Write,
) -> Result<(), String> {
    let mut cursor = Cursor::open(base)?;
    let base_file =
        File::open(base).map_err(|e| format!("Failed to open {}: {e}", base.display()))?;
    let failed = |e: std::io::Error| format!("Failed to write the archive: {e}");
    let mut written = 0u64;
    let mut steps = Vec::new();
    loop {
        // Read a batch, stopping early at the end, at a literal to copy
        // straight from the delta, or at a corrupt operation, whose error
        // comes after any error of the operations before it.
        let (mut ended, mut stopped) = (false, None);
        let batch_start = written;
        while written - batch_start < BATCH_BYTES && steps.len() < 1 << 16 {
            match read_step(manifest, delta, &mut written) {
                Ok(None) => {
                    ended = true;
                    break;
                }
                Ok(Some(step)) => {
                    let long = matches!(step, Step::LongLiteral(_));
                    steps.push(step);
                    if long {
                        break;
                    }
                }
                Err(error) => {
                    stopped = Some(error);
                    break;
                }
            }
        }
        let mut tiles: Vec<Option<Result<Vec<u8>, String>>> = steps
            .par_iter()
            .map(|step| {
                matches!(step, Step::Patch { .. }).then(|| rebuild_tile(base, &base_file, step))
            })
            .collect();
        for (step, tile) in steps.drain(..).zip(tiles.drain(..)) {
            match step {
                Step::Copy { offset, length } => cursor
                    .copy_to(offset, length, out)
                    .map_err(|e| format!("Failed to read {}: {e}", base.display()))?,
                Step::Literal(bytes) => out.write_all(&bytes).map_err(failed)?,
                Step::LongLiteral(length) => {
                    let copied = std::io::copy(&mut delta.take(length), out).map_err(failed)?;
                    if copied != length {
                        return Err(corrupt("it ends inside a literal"));
                    }
                }
                Step::Patch { .. } => {
                    let stored = tile.expect("every patch is rebuilt")?;
                    out.write_all(&stored).map_err(failed)?;
                }
            }
        }
        if let Some(error) = stopped {
            return Err(error);
        }
        if ended {
            break;
        }
    }
    out.flush().map_err(failed)?;
    Ok(())
}

/// Applies the delta at `delta` to the archive `base`, writing the new
/// archive to `output`, which must not exist yet. Checks the delta's
/// signatures first (all must be valid, and with `trusted` keys one must be
/// by a trusted key), then `base`, and the result after; on any failure
/// nothing is left at `output`.
pub(super) fn apply(
    base: &Path,
    delta: &Path,
    output: &Path,
    trusted: &[PublicKey],
    replace: bool,
) -> Result<ApplyReport, String> {
    let opened = open_delta(delta)?;
    let (checked, signed) = check_signatures(delta, &opened, trusted)?;
    let delta_file =
        File::open(delta).map_err(|e| format!("Failed to open {}: {e}", delta.display()))?;
    let delta_bytes = opened.bytes;
    let mut input = HashingReader {
        inner: BufReader::with_capacity(BUFFER_BYTES, delta_file),
        hasher: Sha256::new(),
    };
    let manifest =
        read_manifest_from(&mut input).map_err(|e| format!("{}: {e}", delta.display()))?;
    let changed = || {
        format!(
            "{} changed while it was applied; nothing was written",
            delta.display()
        )
    };
    if manifest != opened.manifest {
        return Err(changed());
    }
    let found = digest(base)?;
    if found != manifest.base {
        return Err(format!(
            "{} is not the archive this delta applies to: it needs {} bytes with SHA-256 {}, found {} bytes with SHA-256 {}",
            base.display(),
            manifest.base.bytes,
            manifest.base.sha256,
            found.bytes,
            found.sha256
        ));
    }
    let (pending, file) = PendingFile::create_with(output, replace)?;
    let mut out = HashingWriter::new(BufWriter::with_capacity(BUFFER_BYTES, file));
    let mut operations = (&mut input).take(opened.signed_end - opened.header_bytes);
    run(base, &manifest, &mut operations, &mut out)?;
    if operations.limit() != 0 {
        return Err(format!(
            "{}: {}",
            delta.display(),
            corrupt("it holds bytes after its end operation")
        ));
    }
    if let Some(signed) = signed {
        let read: [u8; 32] = input.hasher.finalize().into();
        if read != signed {
            return Err(changed());
        }
    }
    let bytes = out.bytes;
    let HashingWriter { inner, hasher, .. } = out;
    let sha256 = hex::encode(hasher.finalize());
    if bytes != manifest.target.bytes || sha256 != manifest.target.sha256 {
        return Err(format!(
            "applying {} did not give the archive it promises; nothing was written",
            delta.display()
        ));
    }
    let file = inner
        .into_inner()
        .map_err(|e| format!("Failed to write {}: {e}", output.display()))?;
    pending.keep(file)?;
    Ok(ApplyReport {
        delta_bytes,
        manifest,
        signed_by: checked.signed_by,
        trusted: checked.trusted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use pmtiles::{Compression, PmTilesWriter, TileCoord, TileId, TileType};

    fn archive(path: &Path, tiles: &[(u64, &[u8])], metadata: &str) {
        let mut writer = PmTilesWriter::new(TileType::Mvt)
            .precompressed(Compression::Gzip)
            .metadata(metadata)
            .create(File::create(path).unwrap())
            .unwrap();
        for &(id, bytes) in tiles {
            writer
                .add_tile(TileCoord::from(TileId::new(id).unwrap()), bytes)
                .unwrap();
        }
        writer.finalize().unwrap();
    }

    fn round_trip(base_tiles: &[(u64, &[u8])], target_tiles: &[(u64, &[u8])]) -> DiffReport {
        let dir = tempfile::tempdir().unwrap();
        let (base, target) = (dir.path().join("a.pmtiles"), dir.path().join("b.pmtiles"));
        archive(&base, base_tiles, r#"{"name":"a"}"#);
        archive(&target, target_tiles, r#"{"name":"b"}"#);
        let delta = dir.path().join("a-b.delta");
        let report = diff(&base, &target, &delta, &DiffOptions::default()).unwrap();
        assert_eq!(read_manifest(&delta).unwrap(), report.manifest);
        let rebuilt = dir.path().join("rebuilt.pmtiles");
        apply(&base, &delta, &rebuilt, &[], false).unwrap();
        assert_eq!(
            std::fs::read(&rebuilt).unwrap(),
            std::fs::read(&target).unwrap()
        );
        report
    }

    #[test]
    fn rebuilds_the_target_byte_for_byte() {
        let report = round_trip(
            &[
                (0, b"world"),
                (1, b"sea"),
                (2, b"sea"),
                (3, b"land"),
                (4, b"gone"),
            ],
            &[
                (0, b"world"),
                (1, b"sea"),
                (2, b"city"),
                (3, b"land"),
                (5, b"new"),
            ],
        );
        assert_eq!(
            report.manifest.tiles,
            TileChanges {
                unchanged: 3,
                changed: 1,
                added: 1,
                removed: 1
            }
        );
        // Of the tiles, only "city" and "new" travel in the delta.
        assert!(report.manifest.copied_bytes >= b"worldsealand".len() as u64);
    }

    #[test]
    fn copies_tiles_that_moved() {
        let big = vec![7u8; 10_000];
        let report = round_trip(&[(0, &big)], &[(1, &big)]);
        assert!(report.manifest.literal_bytes < 1_000, "{report:?}");
        assert_eq!(report.manifest.tiles.added, 1);
    }

    #[test]
    fn patches_changed_gzip_tiles() {
        let tile = |edit: &str, level: u8| {
            let raw: Vec<u8> = (0..5_000u32)
                .flat_map(|i| (i * 7919 % 65_521).to_le_bytes())
                .chain(edit.bytes())
                .collect();
            encode_tile(&raw, level)
        };
        for level in [LIBDEFLATE + 4, LIBDEFLATE + 1, 6, 9, 1] {
            let (a, b, c) = (tile("", 6), tile("an edit", level), tile("other", level));
            let report = round_trip(&[(0, &a), (1, &a), (2, &a)], &[(0, &a), (1, &b), (2, &c)]);
            assert_eq!(report.manifest.patched_tiles, 2, "{report:?}");
            assert!(report.delta_bytes < 1_000, "{report:?}");
        }
    }

    #[test]
    fn rebuilds_unrelated_archives() {
        round_trip(&[(0, b"a")], &[(0, b"b"), (9, b"c"), (10, b"c")]);
    }

    #[test]
    fn refuses_another_base_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, c) = (
            dir.path().join("a.pmtiles"),
            dir.path().join("b.pmtiles"),
            dir.path().join("c.pmtiles"),
        );
        archive(&a, &[(0, b"a")], "{}");
        archive(&b, &[(0, b"b")], "{}");
        archive(&c, &[(0, b"c")], "{}");
        let delta = dir.path().join("a-b.delta");
        diff(&a, &b, &delta, &DiffOptions::default()).unwrap();
        let out = dir.path().join("out.pmtiles");
        let error = apply(&c, &delta, &out, &[], false).unwrap_err();
        assert!(
            error.contains("is not the archive this delta applies to"),
            "{error}"
        );
        assert!(!out.exists());
        assert!(!dir.path().join("out.pmtiles.partial").exists());
    }

    #[test]
    fn refuses_a_corrupt_delta_and_leaves_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.pmtiles"), dir.path().join("b.pmtiles"));
        archive(&a, &[(0, b"one"), (1, b"two")], "{}");
        archive(&b, &[(0, b"one"), (1, b"three")], "{}");
        let delta = dir.path().join("a-b.delta");
        diff(&a, &b, &delta, &DiffOptions::default()).unwrap();
        let mut bytes = std::fs::read(&delta).unwrap();
        let last = bytes.len() - 2;
        bytes[last] ^= 0xff;
        std::fs::write(&delta, &bytes).unwrap();
        let out = dir.path().join("out.pmtiles");
        assert!(apply(&a, &delta, &out, &[], false).is_err());
        assert!(!out.exists());
        bytes.truncate(bytes.len() - 5);
        std::fs::write(&delta, &bytes).unwrap();
        assert!(apply(&a, &delta, &out, &[], false).is_err());
        assert!(!out.exists());
    }

    #[test]
    fn will_not_overwrite() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pmtiles");
        archive(&a, &[(0, b"a")], "{}");
        let delta = dir.path().join("a.delta");
        std::fs::write(&delta, b"keep").unwrap();
        assert!(
            diff(&a, &a, &delta, &DiffOptions::default())
                .unwrap_err()
                .contains("already exists")
        );
        assert_eq!(std::fs::read(&delta).unwrap(), b"keep");
    }

    /// Tiles at several gzip levels, some too small to patch, over more
    /// than one batch: the delta must not depend on how many threads made it.
    #[test]
    fn same_delta_on_any_number_of_threads() {
        let raw = |id: u64, edit: bool| {
            let words = if id.is_multiple_of(5) {
                4
            } else {
                1_000 + id % 300
            };
            let mut raw: Vec<u8> = (0..words)
                .flat_map(|i| ((i * 7919 + id * 31) % 65_521).to_le_bytes())
                .collect();
            if edit {
                raw.extend_from_slice(format!("edit {id}").as_bytes());
            }
            raw
        };
        let base: Vec<(u64, Vec<u8>)> = (0..400)
            .map(|id| (id, encode_tile(&raw(id, false), 6)))
            .collect();
        let target: Vec<(u64, Vec<u8>)> = (0..400)
            .map(|id| {
                let level = [1, LIBDEFLATE + 4, 9, 6, LIBDEFLATE, 0, LIBDEFLATE + 9, 3]
                    [(id / 7 % 8) as usize];
                (id, encode_tile(&raw(id, id % 4 != 0), level))
            })
            .collect();
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.pmtiles"), dir.path().join("b.pmtiles"));
        fn as_refs(tiles: &[(u64, Vec<u8>)]) -> Vec<(u64, &[u8])> {
            tiles.iter().map(|(id, t)| (*id, &t[..])).collect()
        }
        archive(&a, &as_refs(&base), "{}");
        archive(&b, &as_refs(&target), "{}");
        let deltas: Vec<Vec<u8>> = [1, 4]
            .into_iter()
            .map(|threads| {
                let delta = dir.path().join(format!("{threads}.delta"));
                rayon::ThreadPoolBuilder::new()
                    .num_threads(threads)
                    .build()
                    .unwrap()
                    .install(|| diff(&a, &b, &delta, &DiffOptions::default()))
                    .unwrap();
                std::fs::read(&delta).unwrap()
            })
            .collect();
        assert_eq!(deltas[0], deltas[1]);
        let report = read_manifest(&dir.path().join("4.delta")).unwrap();
        assert!(report.patched_tiles > 200, "{report:?}");
        let rebuilt = dir.path().join("rebuilt.pmtiles");
        apply(&a, &dir.path().join("4.delta"), &rebuilt, &[], false).unwrap();
        assert_eq!(std::fs::read(&rebuilt).unwrap(), std::fs::read(&b).unwrap());
    }

    /// Two small archives that differ in one tile, and their unsigned delta.
    fn unsigned_delta(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let (a, b) = (dir.join("a.pmtiles"), dir.join("b.pmtiles"));
        archive(&a, &[(0, b"one"), (1, b"two")], "{}");
        archive(&b, &[(0, b"one"), (1, b"three"), (2, b"four")], "{}");
        let delta = dir.join("a-b.delta");
        diff(&a, &b, &delta, &DiffOptions::default()).unwrap();
        (a, b, delta)
    }

    #[test]
    fn applies_in_place_by_swapping_the_archive() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, delta) = unsigned_delta(dir.path());
        let key = SecretKey::from_seed(&[7; 32]);
        sign(&delta, &key).unwrap();
        // Held open, as a tile server holds the archive it serves.
        let mut held = File::open(&a).unwrap();
        let old = std::fs::read(&a).unwrap();
        let report = apply(&a, &delta, &a, &[key.public_key()], true).unwrap();
        assert!(report.trusted);
        assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
        assert!(!partial_path(&a).exists());
        // The open handle still reads the old archive whole (Unix rename).
        #[cfg(unix)]
        {
            let mut read = Vec::new();
            held.read_to_end(&mut read).unwrap();
            assert_eq!(read, old);
        }
        #[cfg(not(unix))]
        let _ = (&mut held, old);
        // Applied again, the base no longer matches: refused, archive kept.
        let error = apply(&a, &delta, &a, &[], true).unwrap_err();
        assert!(error.contains("is not the archive"), "{error}");
        assert_eq!(std::fs::read(&a).unwrap(), std::fs::read(&b).unwrap());
    }

    #[test]
    fn an_untrusted_in_place_apply_leaves_the_archive_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (a, _, delta) = unsigned_delta(dir.path());
        let before = std::fs::read(&a).unwrap();
        let key = SecretKey::from_seed(&[8; 32]);
        let error = apply(&a, &delta, &a, &[key.public_key()], true).unwrap_err();
        assert!(error.contains("not signed"), "{error}");
        assert_eq!(std::fs::read(&a).unwrap(), before);
        assert!(!partial_path(&a).exists());
    }

    #[test]
    fn a_signed_delta_applies_with_a_trusted_key_only() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.pmtiles"), dir.path().join("b.pmtiles"));
        archive(&a, &[(0, b"one")], "{}");
        archive(&b, &[(0, b"two")], "{}");
        let (key, other) = (
            SecretKey::from_seed(&[1; 32]),
            SecretKey::from_seed(&[2; 32]),
        );
        let delta = dir.path().join("a-b.delta");
        let options = DiffOptions {
            sign_with: Some(key.clone()),
            ..DiffOptions::default()
        };
        let report = diff(&a, &b, &delta, &options).unwrap();
        assert_eq!(report.signed_by, [key.public_key().to_hex()]);
        let checked = verify(&delta, &[key.public_key()]).unwrap();
        assert!(checked.trusted);
        assert_eq!(checked.manifest, report.manifest);
        let refused = verify(&delta, &[other.public_key()]).unwrap_err();
        assert!(refused.contains("not trusted"), "{refused}");
        let out = dir.path().join("out.pmtiles");
        let error = apply(&a, &delta, &out, &[other.public_key()], false).unwrap_err();
        assert!(error.contains("not trusted"), "{error}");
        assert!(!out.exists() && !partial_path(&out).exists());
        let applied = apply(&a, &delta, &out, &[key.public_key()], false).unwrap();
        assert!(applied.trusted);
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&b).unwrap());
        // Without trusted keys a signed delta applies as any other.
        let plain = dir.path().join("plain.pmtiles");
        assert!(!apply(&a, &delta, &plain, &[], false).unwrap().trusted);
    }

    #[test]
    fn a_changed_signed_delta_is_refused_before_anything_is_written() {
        let dir = tempfile::tempdir().unwrap();
        let (a, _, delta) = unsigned_delta(dir.path());
        let key = SecretKey::from_seed(&[1; 32]);
        sign(&delta, &key).unwrap();
        let original = std::fs::read(&delta).unwrap();
        // A byte of the operations, and a byte of the manifest.
        let footer = (RECORD_BYTES + FOOTER_TAIL_BYTES) as usize;
        for at in [original.len() - footer - 3, 30] {
            let mut bytes = original.clone();
            bytes[at] ^= 0x01;
            std::fs::write(&delta, &bytes).unwrap();
            let out = dir.path().join("out.pmtiles");
            let error = apply(&a, &delta, &out, &[], false).unwrap_err();
            assert!(
                error.contains("does not match") || error.contains("manifest"),
                "{error}"
            );
            assert!(!out.exists() && !partial_path(&out).exists());
        }
        // The signature itself.
        let mut bytes = original.clone();
        let at = original.len() - FOOTER_TAIL_BYTES as usize - 10;
        bytes[at] ^= 0x01;
        std::fs::write(&delta, &bytes).unwrap();
        assert!(verify(&delta, &[]).unwrap_err().contains("does not match"));
    }

    #[test]
    fn signing_adds_to_a_delta_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, delta) = unsigned_delta(dir.path());
        let unsigned = std::fs::read(&delta).unwrap();
        let (one, two) = (
            SecretKey::from_seed(&[1; 32]),
            SecretKey::from_seed(&[2; 32]),
        );
        let required = verify(&delta, &[one.public_key()]).unwrap_err();
        assert!(required.contains("not signed"), "{required}");
        sign(&delta, &one).unwrap();
        sign(&delta, &two).unwrap();
        let again = sign(&delta, &one).unwrap();
        assert_eq!(
            again.signed_by,
            [two.public_key().to_hex(), one.public_key().to_hex()]
        );
        let signed = std::fs::read(&delta).unwrap();
        let span = unsigned.len() - FOOTER_TAIL_BYTES as usize;
        assert_eq!(signed[..span], unsigned[..span]);
        assert_eq!(signed.len(), unsigned.len() + 2 * RECORD_BYTES as usize);
        let out = dir.path().join("out.pmtiles");
        let applied = apply(&a, &delta, &out, &[two.public_key()], false).unwrap();
        assert_eq!(applied.signed_by.len(), 2);
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&b).unwrap());
    }

    #[test]
    fn a_version_1_delta_still_applies_unsigned() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b, delta) = unsigned_delta(dir.path());
        let mut bytes = std::fs::read(&delta).unwrap();
        bytes.truncate(bytes.len() - FOOTER_TAIL_BYTES as usize);
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let at =
            text.find(&format!(r#""version":{DELTA_VERSION}"#)).unwrap() + r#""version":"#.len();
        bytes[at] = b'1';
        std::fs::write(&delta, &bytes).unwrap();
        assert_eq!(read_manifest(&delta).unwrap().version, 1);
        let out = dir.path().join("out.pmtiles");
        assert!(
            apply(&a, &delta, &out, &[], false)
                .unwrap()
                .signed_by
                .is_empty()
        );
        assert_eq!(std::fs::read(&out).unwrap(), std::fs::read(&b).unwrap());
        let key = SecretKey::from_seed(&[1; 32]);
        assert!(sign(&delta, &key).unwrap_err().contains("version 1"));
        let required = apply(
            &a,
            &delta,
            &dir.path().join("x.pmtiles"),
            &[key.public_key()],
            false,
        );
        assert!(required.unwrap_err().contains("not signed"));
    }

    #[test]
    fn bytes_after_the_end_operation_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (a, _, delta) = unsigned_delta(dir.path());
        let mut bytes = std::fs::read(&delta).unwrap();
        let at = bytes.len() - FOOTER_TAIL_BYTES as usize;
        bytes.splice(at..at, [0u8; 3]);
        std::fs::write(&delta, &bytes).unwrap();
        let error = apply(&a, &delta, &dir.path().join("out.pmtiles"), &[], false).unwrap_err();
        assert!(error.contains("after its end operation"), "{error}");
    }

    #[test]
    fn lists_the_tiles_that_differ() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.pmtiles"), dir.path().join("b.pmtiles"));
        archive(
            &a,
            &[(0, b"world"), (1, b"x"), (2, b"y"), (3, b"gone")],
            "{}",
        );
        archive(
            &b,
            &[(0, b"world"), (1, b"x"), (2, b"z"), (5, b"new")],
            "{}",
        );
        let list = dir.path().join("tiles.txt");
        let options = DiffOptions {
            changed_tiles: Some(list.clone()),
            ..DiffOptions::default()
        };
        let report = diff(&a, &b, &dir.path().join("a-b.delta"), &options).unwrap();
        // Tile IDs 2, 3 and 5 are 1/0/1, 1/1/1 and 2/0/0.
        assert_eq!(
            std::fs::read_to_string(&list).unwrap(),
            "1/0/1\n1/1/1\n2/0/0\n"
        );
        assert_eq!(report.changed_tiles, Some((list, 3)));
    }

    /// A trial that guessed the wrong gzip level still settles on the level
    /// trying the tiles one after another would pick.
    #[test]
    fn settles_the_level_a_wrong_guess_missed() {
        let raw: Vec<u8> = (0..3_000u32)
            .flat_map(|i| (i * 7919 % 65_521).to_le_bytes())
            .collect();
        let mut edited = raw.clone();
        edited.extend_from_slice(b"an edit");
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.pmtiles");
        archive(&a, &[(0, &encode_tile(&raw, 6))], "{}");
        let base_file = File::open(&a).unwrap();
        let base_layout = layout(&a).unwrap();
        for stored_level in [1, 6, 9, LIBDEFLATE + 4, LIBDEFLATE + 9] {
            let stored = encode_tile(&edited, stored_level);
            for (guess, before) in [
                (None, Some(9)),
                (Some(1), Some(8)),
                (Some(9), None),
                (Some(LIBDEFLATE + 1), Some(LIBDEFLATE + 4)),
            ] {
                let mut patcher = Patcher {
                    base_tiles: &base_layout.tiles,
                    base_file: &base_file,
                    base_compression: 2,
                    target_compression: 2,
                    level: before,
                    hits: 0,
                    misses: 0,
                };
                let trial = patcher.trial(guess, 0, &stored);
                let patch = patcher.settle(trial, &stored).unwrap().unwrap();
                let expected = find_level(before, &mut [None; LEVEL_CODES], |level| {
                    encode_tile(&edited, level) == stored
                });
                assert_eq!(Some(patch.level), expected);
                assert_eq!(patcher.level, expected);
            }
        }
    }
}
