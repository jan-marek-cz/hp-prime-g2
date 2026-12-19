//! The Rust helper (`../../helper`) only builds for the calculator, so the
//! parts of it that need no hardware are built here, for the computer, and
//! their tests run with `cargo test --workspace` in `tool`.

// The helper uses these files' items; here only their tests do.
#![allow(dead_code)]

/// The NAND's address bytes: READ, PROGRAM and ERASE.
#[path = "../../../helper/src/nand/address.rs"]
mod address;
/// How bulk transfers are cut into transfer descriptors.
#[path = "../../../helper/src/usb/chain.rs"]
mod chain;
/// The NAND driver's register values; their `const` checks run here too.
#[path = "../../../helper/src/nand/registers.rs"]
mod registers;
/// SETUP packets and the USB descriptors.
#[path = "../../../helper/src/usb/requests.rs"]
mod requests;
/// Which steps of a NAND DMA chain send with CLE (`PLAN.md` rule 9).
#[path = "../../../helper/src/nand/transfer.rs"]
mod transfer;
