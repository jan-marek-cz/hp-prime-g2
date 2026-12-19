//! Sets `TARGET` for a test, and checks that the helper image `prime` embeds
//! (`helper/prime-helper.imx`) was built from the helper's sources as they
//! are now: `helper/build.sh` records their hash (`helper/sources.sh`), and
//! the image's own, next to the image; this computes both again
//! (`src/tree.rs`). A release build (`tool/install.sh`) stops while the record
//! does not match, so that `prime` never carries a helper older than its
//! sources; other builds (the tests) only warn.
//!
//! It hands `prime`:
//!
//! - `PRIME_BUILD`: the hash of everything it is built from. Before it
//!   writes to the calculator, `prime` computes it again and refuses if the
//!   sources changed since it was built.
//! - `PRIME_HELPER_BUILD`: the hash of the sources the image was built from,
//!   whose start the helper reports as its build ID (`Info::build`).
//!   `prime` uses no helper with another one.
//! - `PRIME_FRESH`: `yes` when `tool/install.sh` builds it, from nothing, in
//!   a folder of its own. Only such a `prime` writes to the calculator: cargo
//!   tells changes by file times only, so a build that reuses older output
//!   (plain `cargo install`) could miss a file put back with an older time.
//!   The build stops if cargo builds outside that folder.
//!
//! Cargo runs this on every build, for the same reason.

#[path = "src/tree.rs"]
mod tree;

use std::env;
use std::fs;
use std::path::Path;
use std::process;

fn main() {
    // For a test that finds llvm-objcopy in the toolchain.
    println!("cargo:rustc-env=TARGET={}", env::var("TARGET").unwrap());

    // A path that never exists: cargo then runs this every time.
    let out = env::var("OUT_DIR").unwrap();
    println!("cargo:rerun-if-changed={out}/check-every-time");
    println!("cargo:rerun-if-env-changed={FRESH}");

    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap();
    let repo = Path::new(&manifest).parent().unwrap();
    println!("cargo:rustc-env=PRIME_BUILD={}", tree::build(repo));
    println!(
        "cargo:rustc-env=PRIME_HELPER_BUILD={}",
        tree::image_sources(repo)
    );
    let fresh = match env::var_os(FRESH).filter(|dir| !dir.is_empty()) {
        None => "no",
        Some(dir) if inside(Path::new(&out), Path::new(&dir)) => "yes",
        // Something builds elsewhere: a `prime` that tool/install.sh
        // installs must not say "not installed by tool/install.sh".
        Some(dir) => {
            eprintln!(
                "error: {FRESH} is {}, but cargo builds outside it, in {out}. \
                 tool/install.sh sets it to the folder it builds in, and has cargo \
                 build there (--target-dir, build.build-dir): run it as it is.",
                Path::new(&dir).display()
            );
            process::exit(1);
        }
    };
    println!("cargo:rustc-env=PRIME_FRESH={fresh}");
    if tree::helper_image(repo).1 {
        return;
    }
    let message = format!(
        "{} was not built from the helper's sources as they are now, or it \
         changed since ({} does not match them): run helper/build.sh, then \
         build prime again",
        tree::IMAGE,
        tree::RECORD
    );
    if env::var("PROFILE").as_deref() == Ok("release") {
        eprintln!("error: {message}");
        process::exit(1);
    }
    println!("cargo:warning={message}");
}

/// Set by `tool/install.sh` to the folder it builds in, which it deleted
/// first.
const FRESH: &str = "PRIME_FRESH_INSTALL";

/// Whether `out`, this build's own folder, is inside `dir`, both as they are
/// on disk.
fn inside(out: &Path, dir: &Path) -> bool {
    match (fs::canonicalize(dir), fs::canonicalize(out)) {
        (Ok(dir), Ok(out)) => out.starts_with(dir),
        _ => false,
    }
}
