//! Register access, like the framework's own (`src/mmio.rs`). Only ever used
//! with peripheral addresses, which the framework maps as device memory.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

pub fn read(address: usize) -> u32 {
    unsafe { read_volatile(address as *const u32) }
}

pub fn write(address: usize, value: u32) {
    unsafe { write_volatile(address as *mut u32, value) }
}

pub fn modify(address: usize, clear: u32, set: u32) {
    write(address, (read(address) & !clear) | set);
}

/// For registers with SET, CLR and TOG copies at +4, +8 and +0xC (the CCM's
/// analog part, the USB PHY, APBH, GPMI, BCH): sets `bits`, the others stay.
pub fn set(address: usize, bits: u32) {
    write(address + 4, bits);
}

/// Like [`set`], through the CLR copy.
pub fn clear(address: usize, bits: u32) {
    write(address + 8, bits);
}

/// Waits until earlier memory accesses are complete: before handing memory to
/// a DMA engine, and after a DMA engine said it is done.
pub fn dsb() {
    unsafe { asm!("dsb", options(nostack, preserves_flags)) };
}

/// Keeps the order of memory accesses before and after it.
pub fn dmb() {
    unsafe { asm!("dmb", options(nostack, preserves_flags)) };
}
