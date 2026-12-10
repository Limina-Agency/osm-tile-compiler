//! `compile --data` and `--data-layers`: layers of other vector data.

use super::Command;
use super::args::{option, print_json};
use osm_tile_compiler::{DataFormat, DataInput, DataLayer};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The options a `--data` value takes after its file.
const KEYS: [&str; 15] = [
    "format",
    "table",
    "crs",
    "min-zoom",
    "max-zoom",
    "attributes",
    "exclude",
    "rename",
    "lon",
    "lat",
    "geometry",
    "delimiter",
    "id",
    "attribution",
    "zoom",
];

/// A `--data LAYER=FILE[,KEY=VALUE...]` value. A comma not followed by a
/// known key belongs to the value before it, so paths, WKT and PROJ
/// strings may hold commas; lists inside a value are separated by `|`.
pub(super) fn parse(spec: &str) -> Result<DataLayer, String> {
    let (layer, rest) = spec
        .split_once('=')
        .ok_or_else(|| format!("--data takes LAYER=FILE[,KEY=VALUE...], got '{spec}'"))?;
    let mut parts: Vec<(Option<&str>, String)> = Vec::new();
    for token in rest.split(',') {
        let option = token
            .split_once('=')
            .filter(|(key, _)| KEYS.contains(key) && !parts.is_empty());
        match option {
            Some((key, value)) => parts.push((Some(key), value.to_string())),
            None => match parts.last_mut() {
                Some((_, value)) => {
                    value.push(',');
                    value.push_str(token);
                }
                None => parts.push((None, token.to_string())),
            },
        }
    }
    let mut parts = parts.into_iter();
    let path = parts
        .next()
        .map(|(_, path)| path)
        .filter(|path| !path.is_empty())
        .ok_or_else(|| format!("--data {layer}= needs a file"))?;
    let mut input = DataInput::new(PathBuf::from(path));
    let mut data = DataLayer::new(layer, input.clone());
    let list = |value: &str| {
        value
            .split('|')
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(String::from)
            .collect::<Vec<_>>()
    };
    let zoom = |key: &str, value: &str| {
        value
            .parse::<u8>()
            .map_err(|_| format!("--data {layer}: {key} must be a zoom, got '{value}'"))
    };
    for (key, value) in parts {
        let key = key.unwrap_or_default();
        match key {
            "format" => {
                input.format = Some(DataFormat::from_id(&value).ok_or_else(|| {
                    format!(
                        "--data {layer}: unknown format '{value}'; the formats are {}",
                        DataFormat::ALL.map(DataFormat::id).join(", ")
                    )
                })?);
            }
            "table" => input.table = Some(value),
            "crs" => input.crs = Some(value),
            "lon" => input.csv.longitude = Some(value),
            "lat" => input.csv.latitude = Some(value),
            "geometry" => input.csv.geometry = Some(value),
            "delimiter" => {
                let delimiter = match value.as_str() {
                    "tab" | "\\t" => '\t',
                    _ => {
                        let mut chars = value.chars();
                        match (chars.next(), chars.next()) {
                            (Some(c), None) => c,
                            _ => {
                                return Err(format!(
                                    "--data {layer}: delimiter must be one character or tab"
                                ));
                            }
                        }
                    }
                };
                input.csv.delimiter = Some(delimiter);
            }
            "id" => input.id_attribute = Some(value),
            "min-zoom" => data.min_zoom = Some(zoom(key, &value)?),
            "max-zoom" => data.max_zoom = Some(zoom(key, &value)?),
            "zoom" => {
                let (min, max) = value.split_once('-').unwrap_or((&value, &value));
                data.min_zoom = Some(zoom(key, min)?);
                data.max_zoom = Some(zoom(key, max)?);
            }
            "attributes" => data.attributes = Some(list(&value)),
            "exclude" => data.exclude_attributes = list(&value),
            "rename" => {
                for pair in list(&value) {
                    let (from, to) = pair.split_once(':').ok_or_else(|| {
                        format!("--data {layer}: rename takes FROM:TO|..., got '{pair}'")
                    })?;
                    data.rename_attributes.insert(from.into(), to.into());
                }
            }
            "attribution" => data.attribution = Some(value),
            _ => unreachable!("only known keys are split off"),
        }
    }
    data.source = input;
    Ok(data)
}

/// A `--data-layers` file: a JSON array of data layers, or an object with
/// one under `data_layers`. Relative paths in it are relative to the file.
pub(super) fn read_file(path: &Path) -> Result<Vec<DataLayer>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("--data-layers {}: {e}", path.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("--data-layers {}: {e}", path.display()))?;
    let list = match value {
        serde_json::Value::Object(mut object) => object
            .remove("data_layers")
            .or_else(|| object.remove("dataLayers"))
            .ok_or_else(|| {
                format!(
                    "--data-layers {}: expected an array, or an object with data_layers",
                    path.display()
                )
            })?,
        array => array,
    };
    let mut layers: Vec<DataLayer> = serde_json::from_value(list)
        .map_err(|e| format!("--data-layers {}: {e}", path.display()))?;
    let base = path.parent().unwrap_or(Path::new(""));
    for layer in &mut layers {
        if layer.source.path.is_relative() {
            layer.source.path = base.join(&layer.source.path);
        }
    }
    Ok(layers)
}

pub(super) fn parse_data_info(args: &[OsString]) -> Result<Command, String> {
    let mut spec = None;
    let mut json = false;
    for arg in args {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some(flag) => return Err(format!("unknown data-info option '{flag}'")),
            None if spec.is_some() => {
                return Err("data-info takes one file".into());
            }
            None => spec = Some(arg.to_string_lossy().into_owned()),
        }
    }
    let spec = spec.ok_or("data-info needs a file")?;
    Ok(Command::DataInfo { spec, json })
}

/// `data-info <FILE>[,KEY=VALUE...]`: what a data file holds, read as
/// `compile --data` would read it.
pub(super) fn info(spec: &str, json: bool) -> Result<(), String> {
    let source = parse(&format!("data-info={spec}"))?.source;
    let info = source.info().map_err(|e| e.to_string())?;
    let osm_tile_compiler::DataInfo {
        file,
        format,
        crs,
        features,
        without_geometry,
        geometries: kinds,
        bounds,
        attributes,
        ..
    } = info;
    if json {
        let value = serde_json::json!({
            "file": file,
            "format": format,
            "crs": crs,
            "features": features,
            "without_geometry": without_geometry,
            "geometries": kinds,
            "bounds": bounds,
            "attributes": attributes,
        });
        print_json(&value)?;
        return Ok(());
    }
    println!("{} ({format}, {crs})", file.display());
    println!(
        "{features} features{}",
        if without_geometry > 0 {
            format!(", and {without_geometry} without geometry")
        } else {
            String::new()
        }
    );
    for (kind, count) in &kinds {
        println!("  {count} {kind}s");
    }
    if let Some([west, south, east, north]) = bounds {
        println!("Bounds (W S E N, WGS84): {west:.6} {south:.6} {east:.6} {north:.6}");
    }
    if !attributes.is_empty() {
        println!("Attributes:");
        for (name, kinds) in &attributes {
            let kinds = kinds
                .iter()
                .map(|(kind, count)| format!("{kind} in {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            println!("  {name}: {kinds}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_values_split_on_known_keys_only() {
        let data = parse(
            "parcels=dir,with,commas/parcels.csv,lon=x,lat=y,min-zoom=12,crs=+proj=tmerc \
             +lat_0=0,attributes=name|kind,rename=kind:class,delimiter=;",
        )
        .unwrap();
        assert_eq!(data.layer.as_str(), "parcels");
        assert_eq!(
            data.source.path,
            PathBuf::from("dir,with,commas/parcels.csv")
        );
        assert_eq!(data.source.csv.longitude.as_deref(), Some("x"));
        assert_eq!(data.source.csv.delimiter, Some(';'));
        assert_eq!(data.min_zoom, Some(12));
        assert_eq!(data.source.crs.as_deref(), Some("+proj=tmerc +lat_0=0"));
        assert_eq!(
            data.attributes,
            Some(vec!["name".to_string(), "kind".to_string()])
        );
        assert_eq!(data.rename_attributes["kind"], "class");
        let zoomed = parse("x=a.fgb,zoom=4-9").unwrap();
        assert_eq!((zoomed.min_zoom, zoomed.max_zoom), (Some(4), Some(9)));
        assert!(parse("nofile").is_err());
        assert!(parse("x=a.csv,format=nope").is_err());
    }
}
