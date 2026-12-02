//! `schema verify` and `schema layers`.
use super::Command;
use super::args::option;
use std::ffi::OsString;

/// `schema verify <SCHEMA> [--json]` and `schema layers <SCHEMA>`.
pub(super) fn parse_schema(args: &[OsString]) -> Result<Command, String> {
    let mut action = None;
    let mut name = None;
    let mut json = false;
    for arg in args {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some(flag) => return Err(format!("unknown schema option '{flag}'")),
            None if action.is_none() => action = Some(arg.to_string_lossy().into_owned()),
            None if name.is_none() => name = Some(arg.to_string_lossy().into_owned()),
            None => return Err(format!("unexpected argument '{}'", arg.to_string_lossy())),
        }
    }
    let action = action.ok_or("schema needs 'verify' or 'layers'")?;
    let name = name.ok_or_else(|| format!("schema {action} needs a schema file or name"))?;
    let schema = osm_tile_compiler::TileSchema::from_name_or_path(&name)?;
    match action.as_str() {
        "verify" if schema.configured().is_none() => {
            Err("the OpenMapTiles schema is built in and has no examples to verify".into())
        }
        "verify" => Ok(Command::SchemaVerify { schema, json }),
        "layers" if !json => Ok(Command::SchemaLayers(schema)),
        "layers" => Err("schema layers takes no --json".into()),
        other => Err(format!(
            "unknown schema action '{other}'; use verify or layers"
        )),
    }
}

/// Runs a schema's examples and prints what fails.
pub(super) fn schema_verify(
    schema: &osm_tile_compiler::TileSchema,
    json: bool,
) -> Result<(), String> {
    let schema = schema.configured().expect("checked when parsed");
    let results = schema.verify();
    let failed = results.iter().filter(|r| !r.issues.is_empty()).count();
    if json {
        let value = serde_json::json!({
            "schema": schema.name(),
            "examples": results.len(),
            "failed": failed,
            "warnings": schema.warnings(),
            "results": results
                .iter()
                .map(|r| serde_json::json!({"name": r.name, "issues": r.issues}))
                .collect::<Vec<_>>(),
        });
        println!("{value}");
    } else {
        for warning in schema.warnings() {
            eprintln!("warning: {warning}");
        }
        for result in results.iter().filter(|r| !r.issues.is_empty()) {
            println!("FAIL {}", result.name);
            for issue in &result.issues {
                println!("  {issue}");
            }
        }
        println!(
            "{}: {} of {} examples pass",
            schema.name(),
            results.len() - failed,
            results.len()
        );
    }
    if failed > 0 {
        return Err(format!("{failed} schema examples failed"));
    }
    Ok(())
}
