//! Sets `TARGET` for a test, and checks that the helper image `prime` embeds
//! (`helper/prime-helper.imx`) was built from the helper's sources as they
//! are now: `helper/build.sh` records their hash (`helper/sources.sh`), and
//! the image's own, next to the image; this computes both again
//! (`src/tree.rs`). A release build (`cargo install`) stops while the record
//! does not match, so that `prime` never carries a helper older than its
//! sources; other builds (the tests) only warn.
//!
//! It also hands `prime` the hash of everything it is built from
//! (`PRIME_BUILD`). Before it writes to the calculator, `prime` computes it
//! again and refuses if the sources changed since it was built.
//!
//! Cargo runs this on every build: it tells changes by file times only, and a
//! file put back with an older time would look unchanged.

#[path = "src/tree.rs"]
mod tree;

use std::env;
use std::path::Path;
use std::process;

fn main() {
    // For a test that finds llvm-objcopy in the toolchain.
    println!("cargo:rustc-env=TARGET={}", env::var("TARGET").unwrap());

    // A path that never exists: cargo then runs this every time.
    let out = env::var("OUT_DIR").unwrap();
    println!("cargo:rerun-if-changed={out}/check-every-time");

    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap();
    let repo = Path::new(&manifest).parent().unwrap();
    println!("cargo:rustc-env=PRIME_BUILD={}", tree::build(repo));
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
