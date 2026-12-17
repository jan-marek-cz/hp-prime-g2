//! Part of the build script, for the `python` feature: compiles MicroPython.

use std::{
    env,
    path::{Path, PathBuf},
    process::Command,
};

pub fn build(_out: &Path) {
    let here = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("src/python");
    let micropython = here.join("micropython");
    println!("cargo:rerun-if-changed={}", here.display());
    if !micropython.join("py").is_dir() {
        panic!(
            "MicroPython's sources are missing in {}. Generate them with src/python/regenerate.sh",
            micropython.display()
        );
    }

    let mut sources = Vec::new();
    for directory in ["py", "shared/runtime", "port"] {
        for entry in micropython.join(directory).read_dir().unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|extension| extension == "c") {
                sources.push(path);
            }
        }
    }
    sources.push(here.join("libc.c"));
    sources.sort();

    let mut build = cc::Build::new();
    build
        .compiler("clang")
        .archiver(llvm_tool("llvm-ar"))
        .files(&sources)
        .include(here.join("include"))
        .include(&here)
        .include(&micropython)
        .warnings(false)
        .opt_level(2)
        .define("NDEBUG", None)
        // GNU C: MicroPython uses `asm` and other GNU extensions.
        .flag("-std=gnu99")
        // No C library headers from the computer, only ours in include/.
        .flag("-nostdlibinc")
        .flag("-ffreestanding")
        .flag("-fno-common")
        // The Prime G2's CPU. Without it cc's target `arm-none-eabihf` means an
        // ARMv4T: no Thumb-2, and MicroPython's exception handling would then
        // not keep the floating point registers.
        .flag("-mcpu=cortex-a7")
        // MicroPython's fast exception handling for ARM needs Thumb-2.
        .flag("-mthumb")
        .flag("-mfloat-abi=hard")
        .flag("-mfpu=vfpv3-d16")
        .flag("-mno-unaligned-access");
    build.compile("micropython");
}

/// A tool from rustup's `llvm-tools` component, see rust-toolchain.toml.
fn llvm_tool(name: &str) -> PathBuf {
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let output = |args: &[&str]| {
        let out = Command::new(&rustc).args(args).output().unwrap().stdout;
        String::from_utf8(out).unwrap()
    };
    let sysroot = output(&["--print", "sysroot"]);
    let host = output(&["-vV"])
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .unwrap()
        .to_owned();
    PathBuf::from(sysroot.trim()).join(format!("lib/rustlib/{host}/bin/{name}"))
}
