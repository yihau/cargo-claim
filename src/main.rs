use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;

use clap::{ArgGroup, Parser};
use flate2::write::GzEncoder;
use flate2::Compression;
use tar::{Builder, Header};

const VERSION: &str = "0.0.0";
const REGISTRY: &str = "https://crates.io/api/v1/crates/new";
const USER_AGENT: &str = concat!("cargo-claim/", env!("CARGO_PKG_VERSION"));

/// Reserve a crate name on crates.io by publishing an empty 0.0.0 placeholder.
///
/// The registry token is taken from the CARGO_REGISTRY_TOKEN environment
/// variable, or from `cargo login`'s credentials file; it cannot be passed on
/// the command line.
#[derive(Parser, Debug)]
#[command(name = "cargo-claim", bin_name = "cargo claim", version)]
#[command(group(ArgGroup::new("target").required(true).args(["crate_name", "here"])))]
struct Args {
    /// Crate name to reserve.
    #[arg(value_name = "CRATE")]
    crate_name: Option<String>,

    /// Use the current directory's name as the crate name.
    #[arg(long)]
    here: bool,

    /// Build the request but don't upload anything to crates.io.
    #[arg(short = 'n', long)]
    dry_run: bool,

    /// Skip the confirmation prompt and publish immediately.
    #[arg(short = 'y', long)]
    yes: bool,
}

fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), Box<dyn Error>> {
    let args = Args::parse_from(cleaned_args());

    // The ArgGroup guarantees exactly one of these is set.
    let name = match args.crate_name {
        Some(name) => name,
        None => current_dir_name()?,
    };

    println!("Claiming `{name}` v{VERSION} on crates.io...");

    let body = build_publish_body(&name)?;

    if args.dry_run {
        println!("dry run: prepared {} byte request for `{name}`, not uploading", body.len());
        return Ok(());
    }

    let (token, token_source) = resolve_token()?;

    // Disable ureq's status-as-error handling so we can read the response body
    // on 4xx/5xx — crates.io returns its error details there.
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();

    if !args.yes {
        let proceed = confirm(&format!(
            "About to reserve `{name}` v{VERSION} on crates.io (token from {token_source}). Proceed?"
        ))?;
        if !proceed {
            println!("Aborted.");
            return Ok(());
        }
    }

    let mut resp = agent
        .put(REGISTRY)
        .header("Authorization", &token)
        .header("User-Agent", USER_AGENT)
        .header("Content-Type", "application/octet-stream")
        .send(&body[..])
        .map_err(|e| format!("request to crates.io failed: {e}"))?;

    let status = resp.status();
    let text = resp.body_mut().read_to_string().unwrap_or_default();

    if status.is_success() {
        report_warnings(&text);
        println!("Reserved `{name}` v{VERSION}.");
        println!("https://crates.io/crates/{name}");
        Ok(())
    } else {
        let detail = extract_errors(&text).unwrap_or(text);
        Err(format!(
            "crates.io rejected the request (HTTP {}): {detail}",
            status.as_u16()
        )
        .into())
    }
}

/// Normalize argv so clap sees the same arguments whether the tool is invoked
/// as a cargo subcommand (`cargo claim ...`) or directly (`cargo-claim ...`).
///
/// When run as a cargo subcommand, cargo passes `claim` as the first argument;
/// we drop it so it isn't mistaken for the crate name.
fn cleaned_args() -> Vec<OsString> {
    let mut argv: Vec<OsString> = std::env::args_os().collect();
    if argv.get(1).is_some_and(|a| a == "claim") {
        argv.remove(1);
    }
    argv
}

/// Ask the user to confirm an action, defaulting to "no". Returns true only on
/// an explicit yes.
fn confirm(prompt: &str) -> Result<bool, Box<dyn Error>> {
    print!("{prompt} [y/N] ");
    io::stdout().flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let answer = input.trim();
    Ok(answer.eq_ignore_ascii_case("y") || answer.eq_ignore_ascii_case("yes"))
}

/// Resolve the crates.io token the same way cargo does: the
/// `CARGO_REGISTRY_TOKEN` environment variable takes precedence, otherwise fall
/// back to the token stored by `cargo login` in `$CARGO_HOME/credentials.toml`.
fn resolve_token() -> Result<(String, &'static str), Box<dyn Error>> {
    if let Ok(token) = std::env::var("CARGO_REGISTRY_TOKEN") {
        if !token.is_empty() {
            return Ok((token, "CARGO_REGISTRY_TOKEN"));
        }
    }

    if let Some(token) = token_from_credentials()? {
        return Ok((token, "cargo credentials"));
    }

    Err("no registry token found; set CARGO_REGISTRY_TOKEN or run `cargo login`".into())
}

/// Read the default-registry token from cargo's credentials file.
fn token_from_credentials() -> Result<Option<String>, Box<dyn Error>> {
    let cargo_home = match std::env::var_os("CARGO_HOME") {
        Some(home) => PathBuf::from(home),
        None => {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .ok_or("could not locate CARGO_HOME or HOME")?;
            PathBuf::from(home).join(".cargo")
        }
    };

    // cargo prefers credentials.toml, falling back to the legacy credentials file.
    for file in ["credentials.toml", "credentials"] {
        let contents = match std::fs::read_to_string(cargo_home.join(file)) {
            Ok(contents) => contents,
            Err(_) => continue,
        };
        let parsed: toml::Value = toml::from_str(&contents)?;
        if let Some(token) = parsed
            .get("registry")
            .and_then(|registry| registry.get("token"))
            .and_then(|token| token.as_str())
        {
            return Ok(Some(token.to_owned()));
        }
    }

    Ok(None)
}

/// Use the current directory's name as the crate name (for `--here`).
fn current_dir_name() -> Result<String, Box<dyn Error>> {
    let dir = std::env::current_dir()?;
    dir.file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .ok_or_else(|| "could not determine a crate name from the current directory".into())
}

/// Build the binary body expected by the crates.io publish API:
/// `[u32 LE json len][json][u32 LE crate len][crate.tar.gz]`.
fn build_publish_body(name: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let metadata = serde_json::json!({
        "name": name,
        "vers": VERSION,
        "deps": [],
        "features": {},
        "authors": [],
        "description": "Reserved.",
        "documentation": null,
        "homepage": null,
        "readme": null,
        "readme_file": null,
        "keywords": [],
        "categories": [],
        "license": "MIT OR Apache-2.0",
        "license_file": null,
        "repository": null,
        "badges": {},
        "links": null,
        "rust_version": null,
    });
    let json = serde_json::to_vec(&metadata)?;
    let tarball = build_crate_tarball(name)?;

    let mut body = Vec::with_capacity(8 + json.len() + tarball.len());
    body.extend_from_slice(&(json.len() as u32).to_le_bytes());
    body.extend_from_slice(&json);
    body.extend_from_slice(&(tarball.len() as u32).to_le_bytes());
    body.extend_from_slice(&tarball);
    Ok(body)
}

/// Produce a minimal gzipped `.crate` tarball containing just enough for
/// crates.io to accept the upload: a manifest and an empty lib.
fn build_crate_tarball(name: &str) -> Result<Vec<u8>, Box<dyn Error>> {
    let prefix = format!("{name}-{VERSION}");
    let manifest = format!(
        "[package]\n\
         name = \"{name}\"\n\
         version = \"{VERSION}\"\n\
         edition = \"2021\"\n\
         description = \"Reserved.\"\n\
         license = \"MIT OR Apache-2.0\"\n"
    );

    let mut builder = Builder::new(GzEncoder::new(Vec::new(), Compression::default()));
    append_file(&mut builder, &format!("{prefix}/Cargo.toml"), manifest.as_bytes())?;
    append_file(&mut builder, &format!("{prefix}/src/lib.rs"), b"")?;
    let encoder = builder.into_inner()?;
    Ok(encoder.finish()?)
}

fn append_file<W: Write>(builder: &mut Builder<W>, path: &str, data: &[u8]) -> io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_cksum();
    builder.append_data(&mut header, path, data)
}

fn report_warnings(text: &str) {
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(text) {
        if let Some(others) = json.pointer("/warnings/other").and_then(|v| v.as_array()) {
            for w in others {
                if let Some(s) = w.as_str() {
                    eprintln!("warning: {s}");
                }
            }
        }
    }
}

fn extract_errors(text: &str) -> Option<String> {
    let json = serde_json::from_str::<serde_json::Value>(text).ok()?;
    let errors = json.get("errors")?.as_array()?;
    let joined = errors
        .iter()
        .filter_map(|e| e.get("detail").and_then(|d| d.as_str()))
        .collect::<Vec<_>>()
        .join("; ");
    (!joined.is_empty()).then_some(joined)
}
