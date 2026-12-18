fn main() {
    // For a test that finds llvm-objcopy in the toolchain.
    println!(
        "cargo:rustc-env=TARGET={}",
        std::env::var("TARGET").unwrap()
    );
}
