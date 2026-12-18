//! Register access and the peripheral addresses used by this crate.
//!
//! These helpers are only ever called with i.MX6ULL peripheral addresses, which
//! are always mapped (see `mmu.rs`), so they are exposed as safe functions.

use core::ptr::{read_volatile, write_volatile};

pub const PWM7: usize = 0x020F_8000;
pub const GPT1: usize = 0x0209_8000;
pub const GPIO1: usize = 0x0209_C000;
pub const GPIO2: usize = 0x020A_0000;
pub const GPIO3: usize = 0x020A_4000;
pub const GPIO4: usize = 0x020A_8000;
pub const WDOG1: usize = 0x020B_C000;
pub const WDOG2: usize = 0x020C_0000;
pub const CCM: usize = 0x020C_4000;
pub const ANATOP: usize = 0x020C_8000;
pub const SNVS: usize = 0x020C_C000;
pub const SRC: usize = 0x020D_8000;
pub const IOMUXC: usize = 0x020E_0000;
pub const I2C1: usize = 0x021A_0000;
pub const I2C2: usize = 0x021A_4000;
pub const LCDIF: usize = 0x021C_8000;
pub const WDOG3: usize = 0x021E_4000;
pub const GICD: usize = 0x00A0_1000;
pub const GICC: usize = 0x00A0_2000;

pub fn read(addr: usize) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

pub fn write(addr: usize, value: u32) {
    unsafe { write_volatile(addr as *mut u32, value) }
}

pub fn modify(addr: usize, clear: u32, set: u32) {
    write(addr, (read(addr) & !clear) | set);
}

pub fn read16(addr: usize) -> u16 {
    unsafe { read_volatile(addr as *const u16) }
}

pub fn write16(addr: usize, value: u16) {
    unsafe { write_volatile(addr as *mut u16, value) }
}
