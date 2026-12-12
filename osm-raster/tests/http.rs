//! COGs over HTTP range requests: a local server holding the synthetic
//! raster, and (ignored by default, it needs the network) Copernicus GLO-30
//! on AWS open data. Both must give the same tiles as the file itself.
#![cfg(feature = "raster")]

mod common;

use osm_raster::dem::{DemOptions, run};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;

/// Serves `bytes` at any path, answering `Range: bytes=a-b` with 206; stops
/// when the test process ends.
fn serve(bytes: Vec<u8>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let bytes = bytes.clone();
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                loop {
                    let mut range = None;
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    let head = line.starts_with("HEAD");
                    loop {
                        let mut header = String::new();
                        if reader.read_line(&mut header).unwrap_or(0) == 0 {
                            return;
                        }
                        if header == "\r\n" {
                            break;
                        }
                        let lower = header.to_ascii_lowercase();
                        if let Some(value) = lower.strip_prefix("range: bytes=") {
                            let (a, b) = value.trim().split_once('-').unwrap();
                            let a: usize = a.parse().unwrap();
                            let b: usize = b.parse().unwrap_or(bytes.len() - 1);
                            range = Some((a, b.min(bytes.len() - 1)));
                        }
                    }
                    let (status, body) = match range {
                        Some((a, b)) => (
                            format!(
                                "206 Partial Content\r\nContent-Range: bytes {a}-{b}/{}",
                                bytes.len()
                            ),
                            &bytes[a..=b],
                        ),
                        None => ("200 OK".to_string(), &bytes[..]),
                    };
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nETag: \"fixture\"\r\n\r\n",
                        body.len()
                    );
                    if stream.write_all(response.as_bytes()).is_err() {
                        return;
                    }
                    if !head && stream.write_all(body).is_err() {
                        return;
                    }
                }
            });
        }
    });
    format!("http://{address}/utm.tif")
}

fn tiles(path: &Path) -> Vec<(i64, i64, i64, Vec<u8>)> {
    let db = rusqlite::Connection::open(path).unwrap();
    let mut statement = db
        .prepare("SELECT zoom_level, tile_column, tile_row, tile_data FROM tiles ORDER BY 1, 2, 3")
        .unwrap();
    statement
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn same_tiles_as_the_file(url: &str, file: &Path, bounds: Option<[f64; 4]>) {
    let dir = tempfile::tempdir().unwrap();
    let mut outputs = Vec::new();
    for (name, source) in [
        ("http.mbtiles", url.to_string()),
        ("file.mbtiles", file.to_string_lossy().into_owned()),
    ] {
        let options = DemOptions {
            sources: vec![source],
            output: dir.path().join(name),
            scratch: Some(dir.path().to_owned()),
            bounds,
            ..DemOptions::default()
        };
        let report = run(&options, &|_| {}, &|| false).unwrap();
        if name == "http.mbtiles" {
            assert!(report.http_requests > 0);
        }
        outputs.push(tiles(&options.output));
    }
    assert!(!outputs[0].is_empty());
    assert!(outputs[0] == outputs[1], "the tiles differ");
}

#[test]
fn a_cog_over_http_gives_the_same_tiles() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("utm.tif");
    common::write_fixture(&file);
    let url = serve(std::fs::read(&file).unwrap());
    same_tiles_as_the_file(&url, &file, None);
}

/// One Copernicus GLO-30 tile, read from AWS and from a copy downloaded
/// once into the temporary directory.
#[test]
#[ignore = "needs the network"]
fn copernicus_glo30_over_http() {
    let url = "https://copernicus-dem-30m.s3.amazonaws.com/Copernicus_DSM_COG_10_N49_00_E019_00_DEM/Copernicus_DSM_COG_10_N49_00_E019_00_DEM.tif";
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("glo30.tif");
    let mut bytes = Vec::new();
    ureq::get(url)
        .call()
        .unwrap()
        .into_body()
        .into_reader()
        .read_to_end(&mut bytes)
        .unwrap();
    std::fs::write(&file, bytes).unwrap();
    same_tiles_as_the_file(url, &file, Some([19.9, 49.2, 20.0, 49.3]));
}
