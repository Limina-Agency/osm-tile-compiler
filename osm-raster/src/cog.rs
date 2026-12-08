//! A Cloud Optimized GeoTIFF writer for one float32 band, built for speed:
//! blocks arrive a row at a time, are compressed in parallel (DEFLATE with
//! the floating-point predictor) and spooled to a scratch file, and each
//! overview is made from the level below as its rows complete (two by two
//! averages, skipping NaN), so the raster is read once. `finish` writes the
//! COG layout GDAL's driver writes: the IFDs first, then the tiles from the
//! smallest overview to the full image.

use crate::{RasterError, Result};
use rayon::prelude::*;
use std::fs::File;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Where the raster lies and in which system: written as GeoTIFF tags.
#[derive(Debug, Clone, Copy)]
pub struct Georeference {
    /// Top left corner.
    pub origin: (f64, f64),
    /// Pixel size; rows run south.
    pub resolution: f64,
    pub epsg: u16,
    pub geographic: bool,
}

struct Level {
    width: usize,
    height: usize,
    across: usize,
    down: usize,
    /// Spool offset and length of each block, row by row.
    blocks: Vec<(u64, u64)>,
    /// A row of uncompressed blocks waiting for the row below it, to make
    /// the next level's row.
    pending: Option<Vec<Option<Vec<f32>>>>,
    rows_done: usize,
}

pub struct CogWriter {
    spool: BufWriter<File>,
    spool_path: PathBuf,
    spool_len: u64,
    block: usize,
    levels: Vec<Level>,
    geo: Georeference,
}

fn io(path: &Path) -> impl Fn(std::io::Error) -> RasterError + '_ {
    move |e| RasterError(format!("{}: {e}", path.display()))
}

/// The DEFLATE stream of a block, after TIFF's floating-point predictor
/// (predictor 3): each row's bytes split into planes, most significant
/// first, then differenced.
fn compress(pixels: &[f32], size: usize) -> Vec<u8> {
    let mut bytes = vec![0u8; pixels.len() * 4];
    let row_bytes = size * 4;
    for (row, out) in pixels
        .chunks_exact(size)
        .zip(bytes.chunks_exact_mut(row_bytes))
    {
        for (i, value) in row.iter().enumerate() {
            let b = value.to_be_bytes();
            for (plane, byte) in b.iter().enumerate() {
                out[plane * size + i] = *byte;
            }
        }
        for i in (1..row_bytes).rev() {
            out[i] = out[i].wrapping_sub(out[i - 1]);
        }
    }
    let mut encoder = flate2::write::ZlibEncoder::new(
        Vec::with_capacity(bytes.len() / 3),
        flate2::Compression::new(6),
    );
    encoder.write_all(&bytes).expect("writing to memory");
    encoder.finish().expect("writing to memory")
}

impl CogWriter {
    /// A writer for a `width` × `height` raster in blocks of `block`
    /// pixels, with `overviews` levels each half the one before, spooling
    /// into `scratch`.
    pub fn new(
        scratch: &Path,
        width: usize,
        height: usize,
        block: usize,
        overviews: usize,
        geo: Georeference,
    ) -> Result<Self> {
        if block == 0 || !block.is_multiple_of(16) {
            return Err("the block size must be a multiple of 16".into());
        }
        let spool_path = scratch.join(format!(
            "osm-raster-cog-{}-{}.spool",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let file = File::create(&spool_path).map_err(io(&spool_path))?;
        let mut levels = Vec::new();
        let (mut w, mut h) = (width, height);
        for _ in 0..=overviews {
            levels.push(Level {
                width: w,
                height: h,
                across: w.div_ceil(block),
                down: h.div_ceil(block),
                blocks: Vec::new(),
                pending: None,
                rows_done: 0,
            });
            w = w.div_ceil(2);
            h = h.div_ceil(2);
        }
        Ok(Self {
            spool: BufWriter::with_capacity(1 << 20, file),
            spool_path,
            spool_len: 0,
            block,
            levels,
            geo,
        })
    }

    pub fn blocks_across(&self) -> usize {
        self.levels[0].across
    }

    pub fn blocks_down(&self) -> usize {
        self.levels[0].down
    }

    /// Adds the next row of full-resolution blocks, each `block` × `block`
    /// pixels (padded with NaN past the raster's edge), `None` where empty.
    pub fn add_row(&mut self, blocks: Vec<Option<Vec<f32>>>) -> Result<()> {
        self.add_level_row(0, blocks)
    }

    fn add_level_row(&mut self, level: usize, blocks: Vec<Option<Vec<f32>>>) -> Result<()> {
        let size = self.block;
        let state = &self.levels[level];
        if blocks.len() != state.across || state.rows_done >= state.down {
            return Err(RasterError(format!(
                "level {level}: a row of {} blocks after {} rows, for {} × {} blocks",
                blocks.len(),
                state.rows_done,
                state.across,
                state.down
            )));
        }
        let empty = vec![f32::NAN; size * size];
        let compressed: Vec<Vec<u8>> = blocks
            .par_iter()
            .map(|block| compress(block.as_deref().unwrap_or(&empty), size))
            .collect();
        for bytes in compressed {
            self.spool.write_all(&bytes).map_err(io(&self.spool_path))?;
            self.levels[level]
                .blocks
                .push((self.spool_len, bytes.len() as u64));
            self.spool_len += bytes.len() as u64;
        }
        let has_next = level + 1 < self.levels.len();
        let state = &mut self.levels[level];
        state.rows_done += 1;
        let last = state.rows_done == state.down;
        if has_next {
            match state.pending.take() {
                None if !last => state.pending = Some(blocks),
                pending => {
                    let (top, bottom) = match pending {
                        Some(top) => (top, Some(blocks)),
                        None => (blocks, None),
                    };
                    let row = self.reduce(level, &top, bottom.as_deref());
                    self.add_level_row(level + 1, row)?;
                }
            }
        }
        Ok(())
    }

    /// The next level's row of blocks from two rows of this level.
    fn reduce(
        &self,
        level: usize,
        top: &[Option<Vec<f32>>],
        bottom: Option<&[Option<Vec<f32>>]>,
    ) -> Vec<Option<Vec<f32>>> {
        let size = self.block;
        let across = self.levels[level + 1].across;
        (0..across)
            .into_par_iter()
            .map(|col| {
                let pick = |row: &[Option<Vec<f32>>], c: usize| row.get(c).cloned().flatten();
                let children = [
                    pick(top, 2 * col),
                    pick(top, 2 * col + 1),
                    bottom.and_then(|b| pick(b, 2 * col)),
                    bottom.and_then(|b| pick(b, 2 * col + 1)),
                ];
                children
                    .iter()
                    .any(Option::is_some)
                    .then(|| crate::dem::downsample(&children, size))
            })
            .collect()
    }

    /// Writes the COG to `path` (through `<path>.partial`) and removes the
    /// spool. Every row of the full image must have been added.
    pub fn finish(mut self, path: &Path) -> Result<u64> {
        if self.levels[0].rows_done != self.levels[0].down {
            return Err("the raster is incomplete".into());
        }
        self.spool.flush().map_err(io(&self.spool_path))?;
        let partial = path.with_extension(format!(
            "{}.partial",
            path.extension().and_then(|e| e.to_str()).unwrap_or("tif")
        ));
        let result = self.write(&partial);
        let _ = std::fs::remove_file(&self.spool_path);
        match result {
            Ok(bytes) => {
                std::fs::rename(&partial, path).map_err(io(path))?;
                Ok(bytes)
            }
            Err(e) => {
                let _ = std::fs::remove_file(&partial);
                Err(e)
            }
        }
    }

    fn write(&self, path: &Path) -> Result<u64> {
        // BigTIFF once offsets may pass 4 GiB.
        let big = self.spool_len > 4_000_000_000;
        // GDAL's ghost area, which says the layout is a COG's; its length
        // is even, so the first IFD starts on a word boundary.
        let body =
            "LAYOUT=IFDS_BEFORE_DATA\nBLOCK_ORDER=ROW_MAJOR\nKNOWN_INCOMPATIBLE_EDITION=NO\n ";
        let ghost = format!(
            "GDAL_STRUCTURAL_METADATA_SIZE={:06} bytes\n{body}",
            body.len()
        );
        debug_assert_eq!(ghost.len() % 2, 0);
        let ghost = ghost.as_bytes();
        let header_len: u64 = if big { 16 } else { 8 };
        // Each IFD's entries, with placeholder tile offsets, to size them.
        let mut ifds: Vec<Ifd> = (0..self.levels.len())
            .map(|i| self.ifd(i, big, &vec![0; self.levels[i].blocks.len()]))
            .collect();
        let mut at = header_len + ghost.len() as u64;
        let mut ifd_offsets = Vec::new();
        for ifd in &ifds {
            ifd_offsets.push(at);
            at += ifd.len(big);
        }
        // Tile data: smallest overview first, the full image last.
        let mut data_start = vec![0u64; self.levels.len()];
        for level in (0..self.levels.len()).rev() {
            data_start[level] = at;
            at += self.levels[level].blocks.iter().map(|b| b.1).sum::<u64>();
        }
        let total = at;
        for (level, ifd) in ifds.iter_mut().enumerate() {
            let mut offset = data_start[level];
            let offsets: Vec<u64> = self.levels[level]
                .blocks
                .iter()
                .map(|&(_, len)| {
                    let here = offset;
                    offset += len;
                    here
                })
                .collect();
            *ifd = self.ifd(level, big, &offsets);
        }

        let file = File::create(path).map_err(io(path))?;
        let mut out = BufWriter::with_capacity(1 << 20, file);
        let w = |out: &mut BufWriter<File>, bytes: &[u8]| out.write_all(bytes).map_err(io(path));
        if big {
            w(&mut out, b"II\x2b\x00\x08\x00\x00\x00")?;
            w(&mut out, &ifd_offsets[0].to_le_bytes())?;
        } else {
            w(&mut out, b"II\x2a\x00")?;
            w(&mut out, &(ifd_offsets[0] as u32).to_le_bytes())?;
        }
        w(&mut out, ghost)?;
        for (i, ifd) in ifds.iter().enumerate() {
            let next = ifd_offsets.get(i + 1).copied().unwrap_or(0);
            w(&mut out, &ifd.encode(big, ifd_offsets[i], next))?;
        }
        let mut spool = File::open(&self.spool_path).map_err(io(&self.spool_path))?;
        let mut buffer = Vec::new();
        for level in (0..self.levels.len()).rev() {
            for &(offset, len) in &self.levels[level].blocks {
                buffer.resize(len as usize, 0);
                spool
                    .seek(SeekFrom::Start(offset))
                    .and_then(|_| spool.read_exact(&mut buffer))
                    .map_err(io(&self.spool_path))?;
                w(&mut out, &buffer)?;
            }
        }
        out.flush().map_err(io(path))?;
        Ok(total)
    }

    fn ifd(&self, level: usize, big: bool, offsets: &[u64]) -> Ifd {
        let state = &self.levels[level];
        let block = self.block as u32;
        let mut ifd = Ifd::default();
        ifd.long(254, u32::from(level > 0));
        ifd.long(256, state.width as u32);
        ifd.long(257, state.height as u32);
        ifd.short(258, &[32]);
        ifd.short(259, &[8]); // Adobe DEFLATE
        ifd.short(262, &[1]); // BlackIsZero
        ifd.short(277, &[1]);
        ifd.short(284, &[1]);
        ifd.short(317, &[3]); // floating-point predictor
        ifd.long(322, block);
        ifd.long(323, block);
        let counts: Vec<u64> = state.blocks.iter().map(|b| b.1).collect();
        if big {
            ifd.long8(324, offsets);
            ifd.long8(325, &counts);
        } else {
            ifd.longs(324, &offsets.iter().map(|&o| o as u32).collect::<Vec<_>>());
            ifd.longs(325, &counts.iter().map(|&c| c as u32).collect::<Vec<_>>());
        }
        ifd.short(339, &[3]); // IEEE float
        if level == 0 {
            let geo = self.geo;
            ifd.doubles(33550, &[geo.resolution, geo.resolution, 0.0]);
            ifd.doubles(33922, &[0.0, 0.0, 0.0, geo.origin.0, geo.origin.1, 0.0]);
            // GeoKeyDirectory: version 1.1.0; model type, PixelIsArea and
            // the EPSG code.
            let (model, key) = if geo.geographic { (2, 2048) } else { (1, 3072) };
            ifd.short(
                34735,
                &[
                    1, 1, 0, 3, 1024, 0, 1, model, 1025, 0, 1, 1, key, 0, 1, geo.epsg,
                ],
            );
        }
        ifd.ascii(42113, "nan");
        ifd
    }
}

impl Drop for CogWriter {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.spool_path);
    }
}

/// A TIFF directory: entries in tag order, with their values' bytes.
#[derive(Default)]
struct Ifd {
    entries: Vec<(u16, u16, u64, Vec<u8>)>,
}

impl Ifd {
    fn push(&mut self, tag: u16, kind: u16, count: u64, bytes: Vec<u8>) {
        self.entries.push((tag, kind, count, bytes));
        self.entries.sort_by_key(|e| e.0);
    }
    fn short(&mut self, tag: u16, values: &[u16]) {
        let bytes = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.push(tag, 3, values.len() as u64, bytes);
    }
    fn long(&mut self, tag: u16, value: u32) {
        self.longs(tag, &[value]);
    }
    fn longs(&mut self, tag: u16, values: &[u32]) {
        let bytes = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.push(tag, 4, values.len() as u64, bytes);
    }
    fn long8(&mut self, tag: u16, values: &[u64]) {
        let bytes = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.push(tag, 16, values.len() as u64, bytes);
    }
    fn doubles(&mut self, tag: u16, values: &[f64]) {
        let bytes = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        self.push(tag, 12, values.len() as u64, bytes);
    }
    fn ascii(&mut self, tag: u16, text: &str) {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        self.push(tag, 2, bytes.len() as u64, bytes);
    }

    fn inline(big: bool) -> usize {
        if big { 8 } else { 4 }
    }

    /// The directory and the values that do not fit in their entries,
    /// each padded to an even length.
    fn len(&self, big: bool) -> u64 {
        let (count, entry, next) = if big { (8, 20, 8) } else { (2, 12, 4) };
        let mut len = count + entry * self.entries.len() as u64 + next;
        for (_, _, _, bytes) in &self.entries {
            if bytes.len() > Self::inline(big) {
                len += bytes.len().next_multiple_of(2) as u64;
            }
        }
        len
    }

    fn encode(&self, big: bool, at: u64, next: u64) -> Vec<u8> {
        let (count, entry, next_len) = if big { (8, 20, 8) } else { (2, 12, 4) };
        let mut extra_at = at + count + entry * self.entries.len() as u64 + next_len;
        let mut out = Vec::new();
        let mut extra = Vec::new();
        if big {
            out.extend((self.entries.len() as u64).to_le_bytes());
        } else {
            out.extend((self.entries.len() as u16).to_le_bytes());
        }
        let inline = Self::inline(big);
        for (tag, kind, n, bytes) in &self.entries {
            out.extend(tag.to_le_bytes());
            out.extend(kind.to_le_bytes());
            if big {
                out.extend(n.to_le_bytes());
            } else {
                out.extend((*n as u32).to_le_bytes());
            }
            if bytes.len() <= inline {
                let mut field = bytes.clone();
                field.resize(inline, 0);
                out.extend(field);
            } else {
                if big {
                    out.extend(extra_at.to_le_bytes());
                } else {
                    out.extend((extra_at as u32).to_le_bytes());
                }
                let padded = bytes.len().next_multiple_of(2);
                extra.extend(bytes);
                extra.resize(extra.len() + padded - bytes.len(), 0);
                extra_at += padded as u64;
            }
        }
        if big {
            out.extend(next.to_le_bytes());
        } else {
            out.extend((next as u32).to_le_bytes());
        }
        out.extend(extra);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predictor_round_trips() {
        let size = 16;
        let pixels: Vec<f32> = (0..size * size)
            .map(|i| (i as f32).sqrt() * 3.5 - 7.0)
            .collect();
        let compressed = compress(&pixels, size);
        let mut bytes = Vec::new();
        flate2::read::ZlibDecoder::new(&compressed[..])
            .read_to_end(&mut bytes)
            .unwrap();
        // Undo: running sums, then gather the planes.
        let row_bytes = size * 4;
        for (r, row) in bytes.chunks_exact_mut(row_bytes).enumerate() {
            for i in 1..row_bytes {
                row[i] = row[i].wrapping_add(row[i - 1]);
            }
            for i in 0..size {
                let b = [row[i], row[size + i], row[2 * size + i], row[3 * size + i]];
                assert_eq!(f32::from_be_bytes(b), pixels[r * size + i]);
            }
        }
    }
}
