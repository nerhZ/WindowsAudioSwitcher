//! Minimal minisign release signer compatible with Tauri's `.sig` format.
//!
//! Reads `TAURI_SIGNING_PRIVATE_KEY` (either a path to a key file, raw
//! minisign key text, or base64-encoded minisign key text) and optional
//! `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`, signs each file argument, and writes
//! `<file>.sig` containing the base64-encoded minisign signature block.

use std::env;
use std::fs::{self, File};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine;
use minisign::SecretKeyBox;

fn load_secret_key_text(raw_env: &str) -> Result<String, String> {
    let trimmed = raw_env.trim();
    let content = if !trimmed.contains('\n') && Path::new(trimmed).is_file() {
        fs::read_to_string(trimmed)
            .map_err(|err| format!("failed to read key file '{trimmed}': {err}"))?
    } else {
        trimmed.to_string()
    };

    if content.contains("untrusted comment:") {
        return Ok(content);
    }

    let decoded = base64::engine::general_purpose::STANDARD
        .decode(content.trim())
        .map_err(|err| format!("failed to base64-decode signing key: {err}"))?;
    String::from_utf8(decoded).map_err(|err| format!("signing key is not valid UTF-8: {err}"))
}

fn sign_file(sk: &minisign::SecretKey, path: &Path) -> Result<(), String> {
    let mut file =
        File::open(path).map_err(|err| format!("failed to open '{}': {err}", path.display()))?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("artifact");
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let trusted_comment = format!("timestamp:{ts}\tfile:{file_name}");

    let sig_box = minisign::sign(None, sk, &mut file, Some(&trusted_comment), None)
        .map_err(|err| format!("minisign failed for '{}': {err}", path.display()))?;

    let b64_sig = base64::engine::general_purpose::STANDARD.encode(sig_box.into_string());
    let sig_path = format!("{}.sig", path.display());
    fs::write(&sig_path, b64_sig)
        .map_err(|err| format!("failed to write '{sig_path}': {err}"))?;
    println!("Signed: {sig_path}");
    Ok(())
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("Usage: release-signer <file> [file ...]");
        std::process::exit(2);
    }

    let key_env = env::var("TAURI_SIGNING_PRIVATE_KEY").unwrap_or_else(|_| {
        eprintln!("error: TAURI_SIGNING_PRIVATE_KEY is not set");
        std::process::exit(1);
    });
    let password = env::var("TAURI_SIGNING_PRIVATE_KEY_PASSWORD").ok();

    let key_text = load_secret_key_text(&key_env).unwrap_or_else(|err| {
        eprintln!("error: {err}");
        std::process::exit(1);
    });
    let sk_box = SecretKeyBox::from_string(&key_text).unwrap_or_else(|err| {
        eprintln!("error: invalid minisign secret key: {err}");
        std::process::exit(1);
    });
    let sk = sk_box
        .into_secret_key(password.or_else(|| Some(String::new())))
        .unwrap_or_else(|err| {
            eprintln!("error: failed to unlock secret key: {err}");
            std::process::exit(1);
        });

    for arg in &args {
        if let Err(err) = sign_file(&sk, Path::new(arg)) {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}
