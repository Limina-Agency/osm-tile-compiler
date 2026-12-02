//! What the commands' parsers share: options, values, lists, numbers and
//! `--bounds`, and the `--json` output.
use osm_tile_compiler::CompileBounds;
use std::ffi::OsString;

/// An option is anything starting with `-`; there are no positional values
/// that could, since `--bounds` consumes its four numbers itself.
pub(super) fn option(arg: &OsString) -> Option<String> {
    let text = arg.to_string_lossy();
    text.starts_with('-').then(|| text.into_owned())
}

pub(super) fn value<'a>(
    args: &mut impl Iterator<Item = &'a OsString>,
    flag: &str,
) -> Result<&'a OsString, String> {
    args.next().ok_or_else(|| format!("{flag} needs a value"))
}

/// A comma-separated list; spaces around items and empty items are ignored.
pub(super) fn list(arg: &OsString) -> Vec<String> {
    arg.to_string_lossy()
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(String::from)
        .collect()
}

pub(super) fn number<T: std::str::FromStr>(arg: &OsString, flag: &str) -> Result<T, String> {
    let text = arg.to_string_lossy();
    text.parse()
        .map_err(|_| format!("{flag} expects a number, got '{text}'"))
}

/// Prints `value` as pretty JSON on stdout, for the commands' `--json`.
pub(super) fn print_json(value: &impl serde::Serialize) -> Result<(), String> {
    let json = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    println!("{json}");
    Ok(())
}

/// `--bounds W S E N`.
pub(super) fn parse_bounds<'a>(
    args: &mut impl Iterator<Item = &'a OsString>,
    flag: &str,
) -> Result<CompileBounds, String> {
    let mut wsen = [0.0_f64; 4];
    for slot in &mut wsen {
        let arg = args.next().ok_or("--bounds needs four numbers: W S E N")?;
        *slot = number(arg, flag)?;
    }
    let [west, south, east, north] = wsen;
    if !wsen.iter().all(|v| v.is_finite())
        || west == east
        || south >= north
        || west.abs() > 180.0
        || east.abs() > 180.0
    {
        return Err(format!(
            "--bounds must be W S E N within -180..180 with S < N and W different \
             from E (W > E crosses the antimeridian), got {west} {south} {east} \
             {north}"
        ));
    }
    Ok(CompileBounds::new(north, south, east, west))
}
