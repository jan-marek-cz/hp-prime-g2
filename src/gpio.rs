//! Pin multiplexing, GPIO inputs and outputs.

use crate::mmio::{IOMUXC, modify, write};

/// Route a pad to one of its alternate functions and set its electrical config.
/// The offsets are the ones from Linux' `imx6ul-pinfunc.h`.
pub fn mux(mux_offset: usize, pad_offset: usize, function: u32, pad_config: u32) {
    write(IOMUXC + mux_offset, function);
    write(IOMUXC + pad_offset, pad_config);
}

/// Make a pin an input.
pub fn input(port: usize, pin: u32) {
    modify(port + 0x04, 1 << pin, 0); // GDIR
}

/// A push-pull GPIO output.
pub struct Output {
    port: usize,
    mask: u32,
}

impl Output {
    /// Set the level first and only then enable the driver, so that the pin
    /// never glitches to whatever was left in the data register.
    pub fn new(port: usize, pin: u32, high: bool) -> Self {
        let mut output = Self {
            port,
            mask: 1 << pin,
        };
        output.set(high);
        modify(port + 0x04, 0, output.mask); // GDIR
        output
    }

    pub fn set(&mut self, high: bool) {
        let set = if high { self.mask } else { 0 };
        modify(self.port, self.mask, set); // DR
    }
}
