//! Sets `TARGET` for a test, and checks that the helper image `prime` embeds
//! (`helper/prime-helper.imx`) was built from the sources as they are now.
//! `helper/build.sh` writes the SHA-256 of those sources
//! (`helper/sources.sh`), and the image's own, next to it; this computes both
//! again. A release build (`cargo install`) stops while either differs, so
//! that `prime` never carries a helper older than its sources; other builds
//! (the tests) only warn. The sources' hash also goes to the tests
//! (`PRIME_HELPER_SOURCES`): one checks that `helper/sources.sh` computes the
//! same.

use std::env;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process;

use sha2::{Digest, Sha256};

/// What the helper's build uses, relative to the repository: the same list
/// as `sources` in `helper/sources.sh`.
const SOURCES: [&str; 12] = [
    ".cargo/config.toml",
    "Cargo.lock",
    "Cargo.toml",
    "build.rs",
    "helper",
    "macros",
    "memory.x",
    "rust-toolchain.toml",
    "src",
    "tool/protocol/Cargo.toml",
    "tool/protocol/src",
    "tools/run.sh",
];

const IMAGE: &str = "helper/prime-helper.imx";
const RECORD: &str = "helper/prime-helper.imx.sources";

fn main() {
    // For a test that finds llvm-objcopy in the toolchain.
    println!("cargo:rustc-env=TARGET={}", env::var("TARGET").unwrap());

    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap();
    let repo = Path::new(&manifest).parent().unwrap();
    for source in SOURCES.iter().chain([&IMAGE, &RECORD]) {
        println!("cargo:rerun-if-changed={}", repo.join(source).display());
    }
    println!("cargo:rerun-if-changed=build.rs");
    let release = env::var("PROFILE").as_deref() == Ok("release");
    if release {
        // Cargo tells changes by the files' times only, and a file put back
        // with an older time looks unchanged. A path that never exists makes
        // it run this every time.
        let out = env::var("OUT_DIR").unwrap();
        println!("cargo:rerun-if-changed={out}/check-every-time");
    }

    let sources = sources_hash(repo);
    println!("cargo:rustc-env=PRIME_HELPER_SOURCES={sources}");
    let image = fs::read(repo.join(IMAGE))
        .map(|bytes| hex(&Sha256::digest(bytes)))
        .unwrap_or_default();
    let recorded = fs::read_to_string(repo.join(RECORD)).unwrap_or_default();
    let mut lines = recorded.lines();
    let matches = lines.next() == Some(sources.as_str())
        && lines.next() == Some(image.as_str())
        && lines.next().is_none();
    if matches {
        return;
    }
    let message = format!(
        "{IMAGE} was not built from the helper's sources as they are now, or it \
         changed since ({RECORD} does not match them): run helper/build.sh, then \
         build prime again"
    );
    if release {
        eprintln!("error: {message}");
        process::exit(1);
    }
    println!("cargo:warning={message}");
}

/// As `helper/sources.sh` computes it: a "<hash>  <path>" line for each file,
/// sorted by path, then the hash of those lines.
fn sources_hash(repo: &Path) -> String {
    let mut files = Vec::new();
    for source in SOURCES {
        collect(repo, source, &mut files);
    }
    files.sort();
    let mut lines = String::new();
    for file in &files {
        let bytes = fs::read(repo.join(file)).unwrap_or_default();
        let _ = writeln!(lines, "{}  {file}", hex(&Sha256::digest(bytes)));
    }
    hex(&Sha256::digest(lines.as_bytes()))
}

/// The files at `path`, or under it, as `find` lists them in
/// `helper/sources.sh`: no links, and nothing whose name starts with a dot or
/// with `prime-helper.imx` (the image and its record), the listed paths
/// included.
fn collect(repo: &Path, path: &str, files: &mut Vec<String>) {
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.starts_with('.') || name.starts_with("prime-helper.imx") {
        return;
    }
    let Ok(meta) = fs::symlink_metadata(repo.join(path)) else {
        return;
    };
    if meta.is_file() {
        files.push(path.to_owned());
    } else if meta.is_dir() {
        let Ok(entries) = fs::read_dir(repo.join(path)) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            collect(repo, &format!("{path}/{}", name.to_string_lossy()), files);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
