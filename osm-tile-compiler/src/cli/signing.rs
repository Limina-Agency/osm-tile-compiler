//! `keygen`, `sign` and `verify-signature`.
use super::Command;
use super::args::{option, print_json, value};
use osm_tile_compiler::archive::{self, PublicKey, SecretKey};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A `--trusted-key` value: 64 hex digits or a public key file.
pub(super) fn trusted_key(text: &std::ffi::OsStr) -> Result<PublicKey, String> {
    PublicKey::parse(&text.to_string_lossy()).map_err(|e| format!("--trusted-key: {e}"))
}

pub(super) fn parse_keygen(args: &[OsString]) -> Result<Command, String> {
    let mut path = None;
    for arg in args {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some(flag) => return Err(format!("unknown keygen option '{flag}'")),
            None if path.is_some() => return Err("keygen takes one key file".into()),
            None => path = Some(PathBuf::from(arg)),
        }
    }
    Ok(Command::Keygen(
        path.ok_or("keygen needs a key file to write")?,
    ))
}

pub(super) fn parse_signature_command(name: &str, args: &[OsString]) -> Result<Command, String> {
    let mut file = None;
    let (mut key, mut signature, mut trusted, mut json) = (None, None, Vec::new(), false);
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match option(arg).as_deref() {
            Some("--help" | "-h") => return Ok(Command::Help),
            Some("--json") => json = true,
            Some(flag @ "--key") if name == "sign" => {
                key = Some(PathBuf::from(value(&mut args, flag)?));
            }
            Some(flag @ "--trusted-key") if name == "verify-signature" => {
                trusted.push(trusted_key(value(&mut args, flag)?)?);
            }
            Some(flag @ "--signature") if name == "verify-signature" => {
                signature = Some(PathBuf::from(value(&mut args, flag)?));
            }
            Some(flag) => return Err(format!("unknown {name} option '{flag}'")),
            None if file.is_some() => return Err(format!("{name} takes one file")),
            None => file = Some(PathBuf::from(arg)),
        }
    }
    let file = file.ok_or_else(|| format!("{name} needs a file"))?;
    Ok(if name == "sign" {
        Command::Sign {
            file,
            key: key.ok_or("sign needs --key <FILE.key>")?,
            json,
        }
    } else {
        Command::VerifySignature {
            file,
            trusted,
            signature,
            json,
        }
    })
}

pub(super) fn keygen(path: &Path) -> Result<(), String> {
    let key = SecretKey::generate()?;
    let public = key.write_pair(path)?;
    eprintln!(
        "Wrote the secret key to {} and the public key to {}; keep the secret key private",
        path.display(),
        public.display()
    );
    println!("{}", key.public_key());
    Ok(())
}

pub(super) fn sign(file: &Path, key: &Path, json: bool) -> Result<(), String> {
    let key = SecretKey::read(key)?;
    let (checked, place) = if archive::is_delta(file) {
        (archive::sign_delta(file, &key)?, file.to_path_buf())
    } else {
        (
            archive::sign_file(file, &key)?,
            archive::signature_path(file),
        )
    };
    if json {
        print_json(&checked)?;
    } else {
        eprintln!(
            "Signed {} with {}: {} now holds {} signature{}",
            file.display(),
            key.public_key(),
            place.display(),
            checked.signed_by.len(),
            if checked.signed_by.len() == 1 {
                ""
            } else {
                "s"
            }
        );
    }
    Ok(())
}

pub(super) fn verify_signature(
    file: &Path,
    trusted: &[PublicKey],
    signature: Option<&Path>,
    json: bool,
) -> Result<(), String> {
    let (json_text, signed_by, trusted) = if archive::is_delta(file) {
        if signature.is_some() {
            return Err(
                "a delta carries its own signatures; --signature is for other files".into(),
            );
        }
        let verified = archive::verify_delta(file, trusted)?;
        let text = serde_json::to_string_pretty(&verified).map_err(|e| e.to_string())?;
        (text, verified.signed_by, verified.trusted)
    } else {
        let checked = archive::verify_file_signature(file, signature, trusted)?;
        let text = serde_json::to_string_pretty(&checked).map_err(|e| e.to_string())?;
        (text, checked.signed_by, checked.trusted)
    };
    if json {
        println!("{json_text}");
    } else if signed_by.is_empty() {
        eprintln!("{}: not signed", file.display());
    } else {
        eprintln!(
            "{}: every signature matches; signed by {}{}",
            file.display(),
            signed_by.join(", "),
            if trusted { ", a trusted key" } else { "" }
        );
    }
    Ok(())
}
