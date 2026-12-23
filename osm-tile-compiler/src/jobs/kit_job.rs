//! `kit` and `verify_kit`: one area as one signed folder, and its check.

use super::archive_jobs::trusted_keys;
use super::kinds::read_basemap_request;
use super::{JobError, Progress, Reporter, Work, request, to_json};
use crate::archive::SecretKey;
use crate::{KitRequest, run_kit, verify_kit};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::PathBuf;

/// `kit`'s request, a mirror of [`KitRequest`]. Only `directory` and
/// `basemap` are required.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct KitJson {
    directory: PathBuf,
    name: Option<String>,
    /// `compile_basemap`'s request without `output` and `format`, which the
    /// kit chooses; `sar` defaults to true.
    basemap: serde_json::Map<String, Value>,
    /// Whether to write the search index [default: yes].
    search_index: Option<bool>,
    #[cfg(feature = "raster")]
    terrain: Option<crate::KitTerrain>,
    glyphs: Option<String>,
    sprite: Option<String>,
    base_url: Option<String>,
    /// The secret key file to sign with [default: unsigned].
    sign_key: Option<PathBuf>,
}

fn kit_request(value: Value) -> Result<KitRequest, JobError> {
    let mut json: KitJson = request("kit", value)?;
    for field in ["output", "format"] {
        if json.basemap.contains_key(field) {
            return Err(JobError::invalid_request(format!(
                "Invalid kit request: the kit chooses its basemap's {field}; leave it out"
            )));
        }
    }
    json.basemap.insert("output".into(), json!(json.directory));
    json.basemap.entry("sar").or_insert(true.into());
    let basemap = read_basemap_request(json.basemap.into())
        .map_err(|e| JobError::invalid_request(format!("kit basemap: {}", e.message)))?;
    let mut request = KitRequest::new("", json.directory, "", "");
    request.basemap = basemap;
    request.basemap.search_index = json.search_index.unwrap_or(true);
    request.name = json.name;
    #[cfg(feature = "raster")]
    {
        request.terrain = json.terrain;
    }
    if let Some(glyphs) = json.glyphs {
        request.glyphs = glyphs;
    }
    if let Some(sprite) = json.sprite {
        request.sprite = sprite;
    }
    request.base_url = json.base_url;
    request.sign_with = json
        .sign_key
        .map(|path| SecretKey::read(&path))
        .transpose()
        .map_err(JobError::invalid_request)?;
    request.validate()?;
    Ok(request)
}

fn report(reporter: &Reporter, stage: &str, message: &str, fraction: Option<f64>) {
    reporter.report(Progress {
        stage: Some(stage.to_owned().into()),
        message: message.to_owned(),
        fraction,
        overall: None,
    });
}

pub(super) fn kit_work(value: Value) -> Result<Work, JobError> {
    let request = kit_request(value)?;
    Ok(Box::new(move |reporter| {
        let written = run_kit(
            &request,
            &mut |stage, message, fraction| report(reporter, stage, message, fraction),
            &|| reporter.is_cancelled(),
        )?;
        to_json(written)
    }))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VerifyKitJson {
    directory: PathBuf,
    /// Public keys, one of which must have signed the kit: 64 hex digits
    /// each, or files holding them.
    #[serde(default)]
    trusted_keys: Vec<String>,
}

pub(super) fn verify_kit_work(value: Value) -> Result<Work, JobError> {
    let json: VerifyKitJson = request("verify_kit", value)?;
    let trusted = trusted_keys(&json.trusted_keys)?;
    Ok(Box::new(move |reporter| {
        let verified = verify_kit(
            &json.directory,
            &trusted,
            &mut |stage, message, fraction| report(reporter, stage, message, fraction),
            &|| reporter.is_cancelled(),
        )?;
        to_json(verified)
    }))
}
