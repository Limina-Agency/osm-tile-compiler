//! The supplemental datasets the OpenMapTiles layers draw on besides the
//! OSM extract, and their download.
//!
//! Downloads stream to disk; only completed files are published. Inputs with
//! a pinned SHA-256 must match it; the mutable upstream input keeps its
//! actual SHA-256 as provenance.
//!
//! A compile can leave any of them out ([`crate::BasemapRequest::omit_sources`]);
//! [`SupplementalDataset::without_warning`] says what the map then lacks.
use crate::control::{CANCELLED, CompileError};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, Instant},
};

/// One of the three supplemental datasets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SupplementalDataset {
    /// OSM-derived ocean polygons from osmdata.openstreetmap.de, about 1 GB.
    WaterPolygons,
    /// Natural Earth's vector data as SQLite, 434 MB.
    NaturalEarth,
    /// Lake centerlines (osm-lakelines), 81 MB.
    LakeCenterlines,
}

impl SupplementalDataset {
    /// All three, in the order they are fetched.
    pub const ALL: [Self; 3] = [
        Self::LakeCenterlines,
        Self::NaturalEarth,
        Self::WaterPolygons,
    ];

    /// A stable identifier: `water_polygons`, `natural_earth` or
    /// `lake_centerlines`. The archive's metadata and the compile's result
    /// list omitted datasets by it.
    pub fn id(self) -> &'static str {
        match self {
            Self::WaterPolygons => "water_polygons",
            Self::NaturalEarth => "natural_earth",
            Self::LakeCenterlines => "lake_centerlines",
        }
    }

    /// The dataset with this [`id`](Self::id).
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|dataset| dataset.id() == id)
    }

    /// Its archive's name in a sources directory.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::WaterPolygons => "water-polygons-split-3857.zip",
            Self::NaturalEarth => "natural_earth_vector.sqlite.zip",
            Self::LakeCenterlines => "lake_centerline.shp.zip",
        }
    }

    /// Where it is downloaded from.
    pub fn url(self) -> &'static str {
        match self {
            Self::WaterPolygons => {
                "https://osmdata.openstreetmap.de/download/water-polygons-split-3857.zip"
            }
            Self::NaturalEarth => {
                "https://naciscdn.org/naturalearth/packages/natural_earth_vector.sqlite.zip"
            }
            Self::LakeCenterlines => {
                "https://github.com/acalcutt/osm-lakelines/releases/download/v12/lake_centerline.shp.zip"
            }
        }
    }

    /// The SHA-256 its download must have. The lake centerlines (a release
    /// asset) and Natural Earth have not changed since 2022, and their
    /// hashes match the inputs of the Planetiler reference runs in
    /// `benchmarks/compiler-parity/`. The water polygons are regenerated
    /// daily, so they cannot be pinned.
    pub fn pinned_sha256(self) -> Option<&'static str> {
        match self {
            Self::WaterPolygons => None,
            Self::NaturalEarth => {
                Some("375da61836d4779dffa8b87887bc4faa94dac77745ba0ee3914bd7cbedf40a02")
            }
            Self::LakeCenterlines => {
                Some("6c900507c88fc9f5b5a386f90fd0a42d0495e8755a03d075538fb9a6801a3192")
            }
        }
    }

    /// The download's approximate size in bytes, as of November 2026. The
    /// first compile that reads a dataset also extracts it beside the
    /// download (`<sources>/.extracted/`), which takes about twice as much
    /// again; later compiles reuse it.
    pub fn approximate_bytes(self) -> u64 {
        match self {
            Self::WaterPolygons => 1_000_000_000,
            Self::NaturalEarth => 434_210_731,
            Self::LakeCenterlines => 80_906_805,
        }
    }

    /// What a map compiled without this dataset lacks, in a sentence an app
    /// can show as it is. Everything the OSM extract itself holds (lakes,
    /// rivers, roads, buildings, places, borders from zoom 5) is unaffected.
    ///
    /// - Water polygons: OpenMapTiles takes the sea from them, not from the
    ///   OSM coastline, so from zoom 6 in there is no sea at all.
    /// - Natural Earth: the only source of zooms 0 to 5 for oceans, lakes,
    ///   rivers, glaciers, urban areas and country and state borders (0 to
    ///   4), and of the ranks that decide from which zoom country, state,
    ///   city and sea labels show. Without it, state and province labels are
    ///   left out, cities show only from their OSM default zooms, and seas
    ///   are named from zoom 8, bays from 13.
    /// - Lake centerlines: large lakes are named along a line through them;
    ///   without it, each lake is named at one point inside it.
    pub fn without_warning(self) -> &'static str {
        match self {
            Self::WaterPolygons => {
                "No seas or oceans from zoom 6 in: the sea is drawn as land, so coastlines \
                 and islands do not show. Lakes and rivers are not affected."
            }
            Self::NaturalEarth => {
                "Little to see when zoomed out (zooms 0 to 5): no oceans, large lakes, \
                 rivers, glaciers or country and state borders there. State and province \
                 names are missing, and city and sea names appear only when zoomed further in."
            }
            Self::LakeCenterlines => {
                "Lake names are placed at one point in each lake instead of along it, \
                 which suits long, narrow lakes less well."
            }
        }
    }

    /// Whether its archive is in `directory` (unchecked).
    pub fn is_present(self, directory: &Path) -> bool {
        directory.join(self.file_name()).is_file()
    }
}

/// Checks a downloaded file's hash against its pin, if it has one.
fn check_pin(dataset: SupplementalDataset, sha256: &str) -> Result<(), String> {
    match dataset.pinned_sha256() {
        Some(pinned) if pinned != sha256 => Err(format!(
            "{} from {} has SHA-256 {sha256}, but {pinned} is pinned: the upstream \
             file has changed or the download is corrupt",
            dataset.file_name(),
            dataset.url()
        )),
        _ => Ok(()),
    }
}

/// Where a supplemental dataset in a compile came from: its record beside
/// the download, `<file>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct CachedInput {
    pub file: String,
    pub url: String,
    pub bytes: u64,
    pub sha256: String,
}

/// Copies `reader` to `output`, hashing it; `progress` gets the bytes so far
/// after every read, and an error stops the copy.
pub(crate) fn transfer(
    mut reader: impl Read,
    mut output: impl Write,
    expected: Option<u64>,
    mut progress: impl FnMut(u64) -> Result<(), String>,
) -> Result<(u64, String), String> {
    let mut buffer = vec![0; 256 * 1024];
    let mut hash = Sha256::new();
    let mut bytes = 0;
    loop {
        let count = reader.read(&mut buffer).map_err(|e| e.to_string())?;
        if count == 0 {
            break;
        }
        output
            .write_all(&buffer[..count])
            .map_err(|e| e.to_string())?;
        hash.update(&buffer[..count]);
        bytes += count as u64;
        progress(bytes)?;
    }
    if bytes == 0 || expected.is_some_and(|length| length != bytes) {
        return Err("The download is empty or incomplete; retry".into());
    }
    Ok((bytes, hex::encode(hash.finalize())))
}

/// What [`fetch_sources`] is doing, for progress reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum FetchEvent<'a> {
    /// Verifying a cached file against its recorded hash: `bytes` of
    /// `total` read, at most every 250 ms after the first.
    Checking {
        dataset: SupplementalDataset,
        bytes: u64,
        total: u64,
    },
    /// Starting a download from `url`.
    Downloading {
        dataset: SupplementalDataset,
        url: &'a str,
    },
    /// `bytes` received so far, at most every 250 ms.
    Received {
        dataset: SupplementalDataset,
        bytes: u64,
        total: Option<u64>,
    },
    /// The dataset is in place: freshly downloaded, or already present.
    Ready {
        dataset: SupplementalDataset,
        bytes: u64,
        downloaded: bool,
    },
}

/// How [`fetch_sources`] treats files already in the directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum FetchMode {
    /// Keep a file whose recorded hash still matches; download the others.
    Verify,
    /// Keep any file present, unchecked and left out of the returned
    /// provenance; download only the missing ones.
    OnlyMissing,
}

/// Downloads `datasets` into `directory`, as `mode` says, and returns where
/// each came from. `should_cancel` is asked after every read of 256 KB, so a
/// cancel takes effect at once while data flows; a stalled connection
/// delays it until data arrives or the connection times out. A cancelled or
/// failed download leaves no partial file; complete files stay.
pub fn fetch_sources(
    directory: &Path,
    datasets: &[SupplementalDataset],
    mode: FetchMode,
    on_event: impl FnMut(FetchEvent),
    should_cancel: impl Fn() -> bool,
) -> Result<Vec<CachedInput>, CompileError> {
    fetch(directory, datasets, mode, on_event, &should_cancel).map_err(|error| {
        if should_cancel() || error == CANCELLED {
            CompileError::Cancelled
        } else {
            CompileError::classify(error, Some(crate::CompileStage::FetchSources))
        }
    })
}

/// The HTTP client downloads use: a connection must open within 30 s and
/// answer within 60 s, and a download may take two hours.
pub(crate) fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        .timeout_global(Some(Duration::from_secs(7200)))
        .build()
        .into()
}

pub(crate) fn fetch(
    directory: &Path,
    datasets: &[SupplementalDataset],
    mode: FetchMode,
    mut on_event: impl FnMut(FetchEvent),
    should_cancel: &dyn Fn() -> bool,
) -> Result<Vec<CachedInput>, String> {
    let cancelled = || -> Result<(), String> {
        if should_cancel() {
            Err(CANCELLED.into())
        } else {
            Ok(())
        }
    };
    fs::create_dir_all(directory).map_err(|e| e.to_string())?;
    let agent = agent();
    let mut inputs = Vec::new();
    for dataset in SupplementalDataset::ALL {
        if !datasets.contains(&dataset) {
            continue;
        }
        cancelled()?;
        let (file, url) = (dataset.file_name(), dataset.url());
        let destination = directory.join(file);
        let record = directory.join(format!("{file}.json"));
        if mode == FetchMode::OnlyMissing
            && let Ok(metadata) = fs::metadata(&destination)
        {
            on_event(FetchEvent::Ready {
                dataset,
                bytes: metadata.len(),
                downloaded: false,
            });
            continue;
        }
        let cached = fs::read(&record)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<CachedInput>(&bytes).ok())
            .filter(|cached| cached.url == url && cached.file == file);
        if let Some(cached) = cached
            && let Ok(input) = File::open(&destination)
        {
            on_event(FetchEvent::Checking {
                dataset,
                bytes: 0,
                total: cached.bytes,
            });
            let mut last = Instant::now();
            let checked = transfer(input, std::io::sink(), Some(cached.bytes), |bytes| {
                cancelled()?;
                if last.elapsed() >= Duration::from_millis(250) {
                    last = Instant::now();
                    on_event(FetchEvent::Checking {
                        dataset,
                        bytes,
                        total: cached.bytes,
                    });
                }
                Ok(())
            });
            cancelled()?;
            if let Ok((_bytes, hash)) = checked
                && hash == cached.sha256
                && check_pin(dataset, &hash).is_ok()
            {
                on_event(FetchEvent::Ready {
                    dataset,
                    bytes: cached.bytes,
                    downloaded: false,
                });
                inputs.push(cached);
                continue;
            }
        }
        on_event(FetchEvent::Downloading { dataset, url });
        let partial = directory.join(format!("{file}.part"));
        let mut last = Instant::now() - Duration::from_secs(1);
        let received = download(
            &agent,
            url,
            &partial,
            RANGED_MIN_BYTES,
            &mut |bytes, total| {
                cancelled()?;
                if last.elapsed() >= Duration::from_millis(250) {
                    last = Instant::now();
                    on_event(FetchEvent::Received {
                        dataset,
                        bytes,
                        total,
                    });
                }
                Ok(())
            },
            &cancelled,
        )
        .map_err(|e| {
            if e == CANCELLED {
                e
            } else {
                format!("Could not download {file}: {e}")
            }
        })
        .and_then(|received| {
            check_pin(dataset, &received.1)?;
            Ok(received)
        });
        let (bytes, sha256) = match received {
            Ok(received) => received,
            Err(error) => {
                let _ = fs::remove_file(&partial);
                return Err(error);
            }
        };
        fs::rename(partial, &destination).map_err(|e| e.to_string())?;
        let input = CachedInput {
            file: file.into(),
            url: url.into(),
            bytes,
            sha256,
        };
        let temporary_record = record.with_extension("json.part");
        fs::write(
            &temporary_record,
            serde_json::to_vec_pretty(&input).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        fs::rename(temporary_record, record).map_err(|e| e.to_string())?;
        on_event(FetchEvent::Ready {
            dataset,
            bytes,
            downloaded: true,
        });
        inputs.push(input);
    }
    Ok(inputs)
}

/// Downloads `url` to `partial` and returns its length and SHA-256: in
/// parts at once (`download_parts`) when it is at least `ranged_min` bytes
/// and the server takes byte ranges, else in one stream. `progress` gets the
/// bytes received so far and the total, when known; an error from it or
/// from `cancelled` stops the download.
fn download(
    agent: &ureq::Agent,
    url: &str,
    partial: &Path,
    ranged_min: u64,
    progress: &mut dyn FnMut(u64, Option<u64>) -> Result<(), String>,
    cancelled: &dyn Fn() -> Result<(), String>,
) -> Result<(u64, String), String> {
    let mut response = agent.get(url).call().map_err(|e| e.to_string())?;
    cancelled()?;
    let header = |name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
    };
    let expected = header("content-length").and_then(|v| v.parse::<u64>().ok());
    // A large file from a server that takes byte ranges comes in parts at
    // once, each part only from the same version of the file.
    let ranged = expected
        .filter(|&total| total >= ranged_min)
        .filter(|_| header("accept-ranges").as_deref() == Some("bytes"))
        .zip(header("etag").or_else(|| header("last-modified")));
    let mut progress = |bytes| progress(bytes, expected);
    let whole = |reader: &mut dyn Read, progress: &mut dyn FnMut(u64) -> Result<(), String>| {
        let mut output = File::create(partial).map_err(|e| e.to_string())?;
        let received = transfer(reader, &mut output, expected, progress)?;
        output.sync_all().map_err(|e| e.to_string())?;
        Ok(received)
    };
    let Some((total, validator)) = ranged else {
        return whole(&mut response.body_mut().as_reader(), &mut progress);
    };
    download_parts(
        agent,
        url,
        &validator,
        response.body_mut().as_reader(),
        partial,
        total,
        &mut progress,
    )
    .and_then(|()| {
        // Hashed once whole, as the parts arrive out of order.
        let input = File::open(partial).map_err(|e| e.to_string())?;
        transfer(input, std::io::sink(), Some(total), |_| cancelled())
    })
    .or_else(|error| {
        if error == CANCELLED {
            return Err(error);
        }
        // A server or proxy that gets ranges wrong still serves the whole
        // file.
        drop(response);
        let mut retry = agent.get(url).call().map_err(|e| e.to_string())?;
        whole(&mut retry.body_mut().as_reader(), &mut progress)
    })
}

/// Downloads of at least this many bytes come in `RANGED_PARTS` parts at
/// once, when the server takes byte ranges. osmdata.openstreetmap.de sends
/// one connection 8 to 14 MB/s, so the 935 MB water polygons took 110 s of a
/// GitHub runner's compile; in four parts they take 18 s on a cloud box that
/// took 66 s for one stream.
const RANGED_MIN_BYTES: u64 = 256 << 20;
const RANGED_PARTS: u64 = 4;

/// Writes the `total` bytes at `url` to `partial`, in `RANGED_PARTS` parts
/// at once: the first is the start of `first`, the body of a whole-file
/// request already made, and each other one a range request that the
/// server answers only if the file is still the version `validator` (its
/// ETag or Last-Modified) names. `progress` gets the bytes received so far
/// in all parts, and an error from it stops every part.
fn download_parts(
    agent: &ureq::Agent,
    url: &str,
    validator: &str,
    first: impl Read,
    partial: &Path,
    total: u64,
    progress: &mut dyn FnMut(u64) -> Result<(), String>,
) -> Result<(), String> {
    let output = File::create(partial).map_err(|e| e.to_string())?;
    output.set_len(total).map_err(|e| e.to_string())?;
    let part = total.div_ceil(RANGED_PARTS);
    let received = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    // Copies `length` bytes from `reader` to `partial` at `start`.
    let copy = |mut reader: Box<dyn Read + '_>, start: u64, length: u64| {
        let mut output = fs::OpenOptions::new()
            .write(true)
            .open(partial)
            .map_err(|e| e.to_string())?;
        output
            .seek(SeekFrom::Start(start))
            .map_err(|e| e.to_string())?;
        let mut buffer = vec![0; 256 * 1024];
        let mut left = length;
        while left > 0 {
            if stop.load(Ordering::Relaxed) {
                return Err(CANCELLED.to_string());
            }
            let want = buffer
                .len()
                .min(usize::try_from(left).unwrap_or(usize::MAX));
            let count = reader
                .read(&mut buffer[..want])
                .map_err(|e| e.to_string())?;
            if count == 0 {
                return Err("The download is empty or incomplete; retry".into());
            }
            output
                .write_all(&buffer[..count])
                .map_err(|e| e.to_string())?;
            left -= count as u64;
            received.fetch_add(count as u64, Ordering::Relaxed);
        }
        output.sync_all().map_err(|e| e.to_string())
    };
    let fetch_part = |index: u64| -> Result<(), String> {
        let start = index * part;
        let end = (start + part).min(total) - 1;
        let mut response = agent
            .get(url)
            .header("Range", format!("bytes={start}-{end}"))
            .header("If-Range", validator)
            .call()
            .map_err(|e| format!("Could not download part of {url}: {e}"))?;
        let range = response
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok());
        if response.status() != 206 || range != Some(&format!("bytes {start}-{end}/{total}")) {
            return Err(format!(
                "{url} changed during the download, or the server sent another \
                 range than asked for; retry"
            ));
        }
        copy(
            Box::new(response.body_mut().as_reader()),
            start,
            end + 1 - start,
        )
    };
    std::thread::scope(|scope| {
        let parts = (1..RANGED_PARTS)
            .filter(|&index| index * part < total)
            .map(|index| {
                let fetch_part = &fetch_part;
                let stop = &stop;
                scope.spawn(move || {
                    let result = fetch_part(index);
                    if result.is_err() {
                        stop.store(true, Ordering::Relaxed);
                    }
                    result
                })
            })
            .collect::<Vec<_>>();
        let result: Result<(), String> = (|| {
            // The first part reports progress for all of them as it goes.
            let reader = ProgressReader {
                inner: first,
                progress: &mut *progress,
                received: &received,
            };
            copy(Box::new(reader), 0, part.min(total))?;
            while !parts.iter().all(|part| part.is_finished()) {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                progress(received.load(Ordering::Relaxed))?;
                std::thread::sleep(Duration::from_millis(50));
            }
            Ok(())
        })();
        let mut result = result;
        if result.is_err() {
            stop.store(true, Ordering::Relaxed);
        }
        for part in parts {
            let joined = part
                .join()
                .unwrap_or_else(|_| Err("A download thread panicked".into()));
            // A part stopped because another failed says so as a cancel:
            // the failure is the error to report.
            if let Err(error) = joined
                && result.as_ref().err().is_none_or(|e| e == CANCELLED)
            {
                result = Err(error);
            }
        }
        result
    })
}

/// A reader that reports the bytes all parts of a download have received
/// before each read, so that a stopped download stops this part too.
struct ProgressReader<'a, R> {
    inner: R,
    progress: &'a mut dyn FnMut(u64) -> Result<(), String>,
    received: &'a AtomicU64,
}
impl<R: Read> Read for ProgressReader<'_, R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        (self.progress)(self.received.load(Ordering::Relaxed)).map_err(std::io::Error::other)?;
        self.inner.read(buffer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_truncated_downloads_and_records_content_hash() {
        let ok = |_| Ok(());
        assert!(transfer(&b"short"[..], std::io::sink(), Some(20), ok).is_err());
        assert!(transfer(&b""[..], std::io::sink(), None, ok).is_err());
        let mut output = Vec::new();
        let (bytes, hash) = transfer(&b"abc"[..], &mut output, Some(3), ok).unwrap();
        assert_eq!(output, b"abc");
        assert_eq!(bytes, 3);
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let stopped = transfer(&b"abc"[..], std::io::sink(), None, |_| {
            Err(CANCELLED.to_string())
        });
        assert_eq!(stopped, Err(CANCELLED.to_string()));
    }

    #[test]
    fn pinned_sources_reject_other_content() {
        let dataset = SupplementalDataset::LakeCenterlines;
        let pin = dataset.pinned_sha256().unwrap();
        assert!(check_pin(dataset, pin).is_ok());
        let error = check_pin(dataset, "00").unwrap_err();
        assert!(error.contains(pin) && error.contains("changed"), "{error}");
        assert!(check_pin(SupplementalDataset::WaterPolygons, "anything").is_ok());
    }

    #[test]
    fn ids_round_trip() {
        for dataset in SupplementalDataset::ALL {
            assert_eq!(SupplementalDataset::from_id(dataset.id()), Some(dataset));
        }
        assert_eq!(SupplementalDataset::from_id("coastlines"), None);
    }

    /// Serves `body` over HTTP on a local port, answering byte ranges when
    /// `ranges` is set and with the whole body otherwise, and records each
    /// request's Range and If-Range headers.
    fn serve(
        body: Vec<u8>,
        ranges: bool,
    ) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/file.zip", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        let body = std::sync::Arc::new(body);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let (body, log) = (body.clone(), log.clone());
                std::thread::spawn(move || {
                    let mut stream = stream.unwrap();
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let (mut range, mut validator) = (None, None);
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                        let lower = line.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("range: bytes=") {
                            let (a, b) = value.trim().split_once('-').unwrap();
                            range =
                                Some((a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
                        }
                        if lower.starts_with("if-range:") {
                            validator = Some(line[9..].trim().to_string());
                        }
                    }
                    log.lock().unwrap().push(format!("{range:?} {validator:?}"));
                    let head = |status: &str, extra: String, length: usize| {
                        format!(
                            "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nAccept-Ranges: bytes\r\n\
                             ETag: \"v1\"\r\nConnection: close\r\n{extra}\r\n"
                        )
                    };
                    let reply = match range.filter(|_| ranges) {
                        Some((a, b)) => {
                            let extra = format!("Content-Range: bytes {a}-{b}/{}\r\n", body.len());
                            [
                                head("206 Partial Content", extra, b + 1 - a).into_bytes(),
                                body[a..=b].to_vec(),
                            ]
                            .concat()
                        }
                        None => [
                            head("200 OK", String::new(), body.len()).into_bytes(),
                            body.to_vec(),
                        ]
                        .concat(),
                    };
                    let _ = stream.write_all(&reply);
                });
            }
        });
        (url, seen)
    }

    #[test]
    fn large_downloads_come_in_parts_and_fall_back_to_one_stream() {
        let body = (0..1_000_003u32)
            .map(|i| (i * 7 % 251) as u8)
            .collect::<Vec<_>>();
        let expected = hex::encode(Sha256::digest(&body));
        for ranges in [true, false] {
            let (url, seen) = serve(body.clone(), ranges);
            let temp = tempfile::tempdir().unwrap();
            let partial = temp.path().join("file.zip.part");
            let mut last = 0;
            let (bytes, sha256) = download(
                &agent(),
                &url,
                &partial,
                1000,
                &mut |bytes, total| {
                    assert_eq!(total, Some(body.len() as u64));
                    last = bytes;
                    Ok(())
                },
                &|| Ok(()),
            )
            .unwrap();
            assert_eq!((bytes, &sha256), (body.len() as u64, &expected));
            assert_eq!(fs::read(&partial).unwrap(), body);
            let seen = seen.lock().unwrap().clone();
            // The whole-file request, then a range for each other part,
            // valid only for the version the first answer named.
            assert_eq!(
                seen.len(),
                if ranges {
                    RANGED_PARTS as usize
                } else {
                    1 + RANGED_PARTS as usize
                },
                "{seen:?}"
            );
            assert!(
                seen[1..RANGED_PARTS as usize]
                    .iter()
                    .all(|s| s.ends_with("Some(\"\\\"v1\\\"\")")),
                "{seen:?}"
            );
            if !ranges {
                // Ranges answered with the whole file: downloaded again, whole.
                assert_eq!(seen.last().unwrap(), "None None");
                assert_eq!(last, body.len() as u64);
            }
        }
        // Small files come in one stream.
        let (url, seen) = serve(body.clone(), true);
        let temp = tempfile::tempdir().unwrap();
        let partial = temp.path().join("small.part");
        let got = download(
            &agent(),
            &url,
            &partial,
            body.len() as u64 + 1,
            &mut |_, _| Ok(()),
            &|| Ok(()),
        );
        assert_eq!(got.unwrap().1, expected);
        assert_eq!(seen.lock().unwrap().len(), 1);
        // A cancel stops every part.
        let (url, _) = serve(body.clone(), true);
        let cancel = download(
            &agent(),
            &url,
            &temp.path().join("cancelled.part"),
            1000,
            &mut |bytes, _| {
                if bytes > 0 {
                    Err(CANCELLED.into())
                } else {
                    Ok(())
                }
            },
            &|| Ok(()),
        );
        assert_eq!(cancel, Err(CANCELLED.to_string()));
    }

    #[test]
    fn a_cancelled_fetch_leaves_the_directory_as_it_was() {
        let temp = tempfile::tempdir().unwrap();
        let error = fetch_sources(
            temp.path(),
            &SupplementalDataset::ALL,
            FetchMode::Verify,
            |_| {},
            || true,
        )
        .unwrap_err();
        assert_eq!(error, CompileError::Cancelled);
        assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 0);
    }
}
