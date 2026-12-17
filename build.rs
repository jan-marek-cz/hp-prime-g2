use std::{env, fs, path::PathBuf};

fn main() {
    // link.x comes from aarch32-rt and INCLUDEs our memory.x. The search path
    // also reaches programs that use this crate.
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    fs::copy("memory.x", out.join("memory.x")).unwrap();
    println!("cargo:rustc-link-search={}", out.display());
    println!("cargo:rerun-if-changed=memory.x");

    #[cfg(feature = "python")]
    python::build(&out);
}

#[cfg(feature = "python")]
#[path = "src/python/build.rs"]
mod python;
