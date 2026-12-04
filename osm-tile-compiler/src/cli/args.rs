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

/// A size in bytes from "16G", "16GiB", "12000M", "512MB" or a plain number
/// of MiB, all binary.
pub(super) fn parse_memory(text: &str) -> Option<u64> {
    let text = text.trim();
    let digits = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(digits);
    let number: f64 = number.parse().ok()?;
    let unit = unit.trim().to_ascii_lowercase();
    let unit = unit.trim_end_matches('b').trim_end_matches('i');
    let scale = match unit {
        "" | "m" => 1u64 << 20,
        "k" => 1 << 10,
        "g" => 1 << 30,
        "t" => 1 << 40,
        _ => return None,
    };
    let bytes = number * scale as f64;
    (bytes.is_finite() && bytes >= 1.0 && bytes < u64::MAX as f64).then_some(bytes as u64)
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

#[cfg(test)]
mod memory_flag_tests {
    use super::parse_memory;

    #[test]
    fn reads_memory_sizes() {
        assert_eq!(parse_memory("16G"), Some(16 << 30));
        assert_eq!(parse_memory("16GiB"), Some(16 << 30));
        assert_eq!(parse_memory("1.5g"), Some(3 << 29));
        assert_eq!(parse_memory("12000M"), Some(12000 << 20));
        assert_eq!(parse_memory("512MB"), Some(512 << 20));
        assert_eq!(parse_memory("4096"), Some(4096 << 20));
        assert_eq!(parse_memory("lots"), None);
        assert_eq!(parse_memory("16X"), None);
        assert_eq!(parse_memory("0"), None);
    }
}
