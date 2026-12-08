//! A GeoTIFF on an HTTP server, read by byte ranges: any server or object
//! store that answers `Range` requests with `206 Partial Content`, which
//! includes S3, GCS and Azure through public or presigned HTTPS URLs.
//!
//! The decoder asks for many small spans while it parses the header and
//! the IFDs, and for one span per compressed block afterwards. Small reads
//! are served from aligned chunks kept in a small cache, so the header
//! costs a handful of requests; large reads go straight to the server.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tiff_reader::TiffError;
use tiff_reader::source::TiffSource;

/// The size of the cached chunks small reads are served from.
const CHUNK: u64 = 64 * 1024;
/// Reads at least this long skip the chunk cache.
const DIRECT: usize = 256 * 1024;
/// Chunks kept; the header and IFDs of a COG fit in a few.
const CACHED_CHUNKS: usize = 256;
/// Attempts per range before a transient failure is reported.
const ATTEMPTS: u32 = 4;

pub(crate) struct HttpSource {
    agent: ureq::Agent,
    url: String,
    length: u64,
    etag: Option<String>,
    chunks: Mutex<ChunkCache>,
    pub(crate) requests: AtomicU64,
    pub(crate) bytes_read: AtomicU64,
}

#[derive(Default)]
struct ChunkCache {
    chunks: HashMap<u64, Arc<Vec<u8>>>,
    order: Vec<u64>,
}

impl ChunkCache {
    fn get(&self, index: u64) -> Option<Arc<Vec<u8>>> {
        self.chunks.get(&index).cloned()
    }

    fn insert(&mut self, index: u64, bytes: Arc<Vec<u8>>) {
        if self.chunks.insert(index, bytes).is_none() {
            self.order.push(index);
        }
        if self.order.len() > CACHED_CHUNKS {
            let evicted = self.order.remove(0);
            self.chunks.remove(&evicted);
        }
    }
}

/// One response: its bytes, the file's length and its ETag.
struct Part {
    bytes: Vec<u8>,
    length: u64,
    etag: Option<String>,
}

fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_recv_body(Some(Duration::from_secs(120)))
        .build()
        .into()
}

/// `bytes <first>-<last>/<length>`.
fn content_range(value: &str) -> Option<(u64, u64, u64)> {
    let (range, length) = value.trim().strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    Some((
        first.trim().parse().ok()?,
        last.trim().parse().ok()?,
        length.trim().parse().ok()?,
    ))
}

fn transient(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::StatusCode(code) => *code == 408 || *code == 429 || *code >= 500,
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::ConnectionFailed
        | ureq::Error::HostNotFound => true,
        _ => false,
    }
}

fn get(agent: &ureq::Agent, url: &str, first: u64, last: u64) -> Result<Part, String> {
    let mut delay = Duration::from_millis(500);
    let mut attempt = 1;
    loop {
        match get_once(agent, url, first, last) {
            Ok(part) => return Ok(part),
            Err(Some(error)) if attempt < ATTEMPTS && transient(&error) => {
                std::thread::sleep(delay);
                delay *= 2;
                attempt += 1;
            }
            Err(Some(error)) => return Err(format!("Could not read {url}: {error}")),
            Err(None) => {
                return Err(format!(
                    "{url} does not answer range requests, which reading a remote GeoTIFF needs"
                ));
            }
        }
    }
}

/// `Err(None)` when the server ignores the range.
fn get_once(
    agent: &ureq::Agent,
    url: &str,
    first: u64,
    last: u64,
) -> Result<Part, Option<ureq::Error>> {
    let mut response = agent
        .get(url)
        .header("Range", format!("bytes={first}-{last}"))
        .call()
        .map_err(Some)?;
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let etag = header("etag");
    let status = response.status().as_u16();
    let (limit, length) = if status == 206 {
        let (start, end, length) = header("content-range")
            .as_deref()
            .and_then(content_range)
            .ok_or(None)?;
        if start != first || end < start {
            return Err(None);
        }
        (end - start + 1, length)
    } else {
        // A server may answer a range over a small file with all of it.
        let length = header("content-length")
            .and_then(|v| v.parse::<u64>().ok())
            .ok_or(None)?;
        if first != 0 || length > CHUNK {
            return Err(None);
        }
        (length, length)
    };
    let bytes = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_vec()
        .map_err(Some)?;
    Ok(Part {
        bytes,
        length,
        etag,
    })
}

impl HttpSource {
    pub(crate) fn open(url: &str) -> Result<Self, String> {
        let agent = agent();
        let part = get(&agent, url, 0, CHUNK - 1)?;
        let mut chunks = ChunkCache::default();
        let length = part.length;
        chunks.insert(0, Arc::new(part.bytes));
        Ok(Self {
            agent,
            url: url.to_owned(),
            length,
            etag: part.etag,
            chunks: Mutex::new(chunks),
            requests: AtomicU64::new(1),
            bytes_read: AtomicU64::new(CHUNK.min(length)),
        })
    }

    fn fetch(&self, first: u64, last: u64) -> Result<Vec<u8>, String> {
        let part = get(&self.agent, &self.url, first, last)?;
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.bytes_read
            .fetch_add(part.bytes.len() as u64, Ordering::Relaxed);
        if part.length != self.length
            || (part.etag.is_some() && self.etag.is_some() && part.etag != self.etag)
        {
            return Err(format!("{} changed while it was read", self.url));
        }
        if part.bytes.len() as u64 != last - first + 1 {
            return Err(format!(
                "{} returned {} bytes for a range of {}",
                self.url,
                part.bytes.len(),
                last - first + 1
            ));
        }
        Ok(part.bytes)
    }

    fn chunk(&self, index: u64) -> Result<Arc<Vec<u8>>, String> {
        if let Some(chunk) = self.chunks.lock().unwrap().get(index) {
            return Ok(chunk);
        }
        let first = index * CHUNK;
        let last = (first + CHUNK).min(self.length) - 1;
        let bytes = Arc::new(self.fetch(first, last)?);
        self.chunks.lock().unwrap().insert(index, bytes.clone());
        Ok(bytes)
    }
}

fn source_error(message: String) -> TiffError {
    TiffError::Other(message)
}

impl TiffSource for HttpSource {
    fn len(&self) -> u64 {
        self.length
    }

    fn read_exact_at(&self, offset: u64, len: usize) -> tiff_reader::error::Result<Vec<u8>> {
        let end = offset
            .checked_add(len as u64)
            .filter(|&end| end <= self.length)
            .ok_or_else(|| {
                source_error(format!(
                    "{}: a read of {len} bytes at {offset} runs past its {} bytes",
                    self.url, self.length
                ))
            })?;
        if len == 0 {
            return Ok(Vec::new());
        }
        if len >= DIRECT {
            return self.fetch(offset, end - 1).map_err(source_error);
        }
        let mut out = Vec::with_capacity(len);
        let mut position = offset;
        while position < end {
            let index = position / CHUNK;
            let chunk = self.chunk(index).map_err(source_error)?;
            let start = (position - index * CHUNK) as usize;
            let take = ((end - position) as usize).min(chunk.len() - start);
            out.extend_from_slice(&chunk[start..start + take]);
            position += take as u64;
        }
        Ok(out)
    }
}
