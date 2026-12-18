//! The Rust helper (`../../helper`) only builds for the calculator, so the
//! parts of it that need no hardware are built here, for the computer, and
//! their tests run with `cargo test --workspace` in `tool`.

// The helper uses these files' items; here only their tests do.
#![allow(dead_code)]

/// How bulk IN transfers are cut into transfer descriptors.
#[path = "../../../helper/src/usb/chain.rs"]
mod chain;
/// SETUP packets and the USB descriptors.
#[path = "../../../helper/src/usb/requests.rs"]
mod requests;
