//! How the compiler gzips tiles: libdeflate, at the archive's gzip level.
//!
//! libdeflate gzips a tile 30-40% faster than zlib-rs did at level 6, and at
//! level 4 its output is still a little smaller. It compresses a whole
//! buffer at once, so it needs no streaming state, and its output depends
//! only on the input, the level and libdeflate's version: the same on every
//! platform and thread count, so archives stay reproducible. Moving to
//! another libdeflate version (`Cargo.lock`) can change the stored bytes of
//! a tile, never what they decode to.
use libdeflater::{CompressionLvl, Compressor};
use std::cell::RefCell;

/// The gzip level of tiles when a compile asks for none.
pub(crate) const DEFAULT_LEVEL: u32 = 4;
/// The highest level a compile takes. libdeflate goes up to 12; 10 to 12
/// are far slower for little gain, and a delta records levels up to 9.
pub(crate) const MAX_LEVEL: u32 = 9;

/// A gzip compressor for one level, kept across tiles: libdeflate's state
/// for the higher levels is a few hundred kilobytes, and tiles are small.
pub(crate) struct TileGzip {
    level: u32,
    compressor: Compressor,
    /// The output of the last tile, at least as large as the bound of the
    /// largest so far.
    buffer: Vec<u8>,
}

impl TileGzip {
    /// A compressor for `level`, 0 (stored) to `MAX_LEVEL`; levels above
    /// libdeflate's highest compress at its highest.
    pub(crate) fn new(level: u32) -> Self {
        let lvl = i32::try_from(level)
            .ok()
            .and_then(|level| CompressionLvl::new(level).ok())
            .unwrap_or_else(CompressionLvl::best);
        Self {
            level,
            compressor: Compressor::new(lvl),
            buffer: Vec::new(),
        }
    }

    pub(crate) fn level(&self) -> u32 {
        self.level
    }

    /// `bytes` as one gzip member: no file name or time, so equal tiles
    /// give equal bytes.
    pub(crate) fn gzip(&mut self, bytes: &[u8]) -> std::io::Result<Vec<u8>> {
        let bound = self.compressor.gzip_compress_bound(bytes.len());
        if self.buffer.len() < bound {
            self.buffer.resize(bound, 0);
        }
        let length = self
            .compressor
            .gzip_compress(bytes, &mut self.buffer)
            .map_err(|e| std::io::Error::other(format!("libdeflate: {e:?}")))?;
        Ok(self.buffer[..length].to_vec())
    }
}

thread_local! {
    /// Each thread's compressors, by level, for `gzip`.
    static COMPRESSORS: RefCell<Vec<TileGzip>> = const { RefCell::new(Vec::new()) };
}

/// `bytes` gzipped at `level` as the compiler gzips tiles, with a
/// compressor this thread keeps for the level.
pub(crate) fn gzip(bytes: &[u8], level: u32) -> std::io::Result<Vec<u8>> {
    COMPRESSORS.with(|compressors| {
        let mut compressors = compressors.borrow_mut();
        let index = match compressors.iter().position(|c| c.level() == level) {
            Some(index) => index,
            None => {
                compressors.push(TileGzip::new(level));
                compressors.len() - 1
            }
        };
        compressors[index].gzip(bytes)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;
    use std::io::Read;

    fn gunzip(bytes: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .read_to_end(&mut out)
            .unwrap();
        out
    }

    fn samples() -> Vec<Vec<u8>> {
        let mut text = Vec::new();
        for i in 0..20_000u32 {
            text.extend_from_slice(format!("road {} {}\n", i % 97, i / 13).as_bytes());
        }
        let mut noise = Vec::new();
        let mut state = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..100_000 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            noise.push(state as u8);
        }
        vec![Vec::new(), b"x".to_vec(), text, noise]
    }

    #[test]
    fn round_trips_at_every_level() {
        for level in 0..=MAX_LEVEL {
            let mut gzip_state = TileGzip::new(level);
            for bytes in samples() {
                let gzipped = gzip_state.gzip(&bytes).unwrap();
                assert_eq!(&gzipped[..3], &[0x1f, 0x8b, 8], "level {level}");
                assert_eq!(gunzip(&gzipped), bytes, "level {level}");
            }
        }
    }

    #[test]
    fn a_kept_compressor_gives_the_bytes_of_a_new_one() {
        // Tiles of every size through one compressor, in an order where a
        // small one follows a large one, give what a new compressor gives.
        let samples = samples();
        for level in [0, 1, DEFAULT_LEVEL, 6, MAX_LEVEL] {
            let mut kept = TileGzip::new(level);
            for bytes in samples.iter().chain(samples.iter().rev()) {
                let fresh = TileGzip::new(level).gzip(bytes).unwrap();
                assert_eq!(kept.gzip(bytes).unwrap(), fresh);
                assert_eq!(gzip(bytes, level).unwrap(), fresh);
            }
        }
    }

    #[test]
    fn output_is_pinned() {
        // The bytes a tile is stored as are part of the archive: this pins
        // them for the libdeflate version in Cargo.lock. A change here
        // changes every compiled archive's bytes (not its tiles' contents)
        // and wants a CHANGELOG entry.
        let bytes: Vec<u8> = (0..4096u32).map(|i| (i * i % 251) as u8).collect();
        let gzipped = gzip(&bytes, DEFAULT_LEVEL).unwrap();
        assert_eq!(
            hex::encode(sha2::Sha256::digest(&gzipped)),
            "6ac637450f19a5c20726484d4fa6077bb3ca27435728d8fa829450007dfed742"
        );
    }
}
