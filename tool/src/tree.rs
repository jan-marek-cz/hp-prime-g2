//! The hashes that tie `prime` to the sources it is built from. `build.rs`
//! uses this file too (`#[path]`), so that both compute them alike.
//!
//! - **The helper's sources** ([`HELPER`]), hashed the way
//!   `helper/sources.sh` hashes them. `helper/build.sh` records that hash,
//!   and the image's own, next to the image ([`RECORD`]);
//!   [`helper_image`] checks the record.
//! - **The whole build** ([`build`]): the helper's sources, `prime`'s own
//!   ([`PRIME`]), the image and its record. `build.rs` hands it to `prime`,
//!   which computes it again before it writes to the calculator
//!   (`rust_helper::check_build`).

use std::fmt::Write;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

/// What the helper's build uses, relative to the repository: the same list
/// as `sources` in `helper/sources.sh`.
pub const HELPER: [&str; 12] = [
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

/// What else goes into `prime`: its own code, how it is built and
/// installed, and the `mem32` program it carries. (`tool/protocol` is among
/// the helper's sources.)
pub const PRIME: [&str; 7] = [
    "tool/.cargo/config.toml",
    "tool/Cargo.lock",
    "tool/Cargo.toml",
    "tool/build.rs",
    "tool/install.sh",
    "tool/mem32/mem32.elf",
    "tool/src",
];

/// The helper's boot image, which `prime` carries.
pub const IMAGE: &str = "helper/prime-helper.imx";

/// What `helper/build.sh` built the image from: the hash of [`HELPER`],
/// then the image's own SHA-256, a line each.
pub const RECORD: &str = "helper/prime-helper.imx.sources";

/// As `helper/sources.sh` computes it: a "<hash>  <path>" line for each file
/// at or under `paths`, sorted by path, then the hash of those lines.
pub fn hash(repo: &Path, paths: &[&str]) -> String {
    let mut files = Vec::new();
    for path in paths {
        collect(repo, path, &mut files);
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

/// The SHA-256 of the file at `path`, if it can be read.
fn file_hash(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| hex(&Sha256::digest(bytes)))
}

/// The hash of [`HELPER`], and whether [`RECORD`] holds it and the image's
/// SHA-256, and nothing more: then the image was built from the helper's
/// sources as they are now.
pub fn helper_image(repo: &Path) -> (String, bool) {
    let sources = hash(repo, &HELPER);
    let image = file_hash(&repo.join(IMAGE));
    let recorded = fs::read_to_string(repo.join(RECORD)).unwrap_or_default();
    let mut lines = recorded.lines();
    let matches = image.is_some()
        && lines.next() == Some(sources.as_str())
        && lines.next() == image.as_deref()
        && lines.next().is_none();
    (sources, matches)
}

/// The first line of [`RECORD`], the hash of the sources the image was built
/// from, if the record is about the image as it is (its second line the
/// image's SHA-256); empty otherwise. The helper reports that hash's start
/// as its build ID (`Info::build`). For `build.rs`, and a test.
#[cfg_attr(not(test), allow(dead_code))]
pub fn image_sources(repo: &Path) -> String {
    let recorded = fs::read_to_string(repo.join(RECORD)).unwrap_or_default();
    let mut lines = recorded.lines();
    match (lines.next(), lines.next(), file_hash(&repo.join(IMAGE))) {
        (Some(sources), Some(image), Some(hash)) if image == hash => sources.to_owned(),
        _ => String::new(),
    }
}

/// The hash of everything `prime` is built from: [`HELPER`], [`PRIME`], the
/// image and its record.
pub fn build(repo: &Path) -> String {
    let parts = [
        hash(repo, &HELPER),
        hash(repo, &PRIME),
        file_hash(&repo.join(IMAGE)).unwrap_or_default(),
        file_hash(&repo.join(RECORD)).unwrap_or_default(),
    ];
    hex(&Sha256::digest(parts.join("\n").as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
