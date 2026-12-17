//! The PF1550 power management chip on I2C1. Its LDO1 output powers the LCD.

use crate::gpio::mux;
use crate::i2c::{self, I2c};
use crate::mmio::{I2C1, IOMUXC, write};

const ADDRESS: u8 = 0x08;
const DEVICE_ID: u8 = 0x00;
const LDO1_VOLT: u8 = 0x4C;
const LDO1_CTRL: u8 = 0x4D;

/// Why the power chip could not be set up.
#[derive(Debug, Clone, Copy)]
pub enum Error {
    I2c(#[allow(dead_code)] i2c::Error),
    /// Something else than a PF1550 answered.
    UnknownChip(#[allow(dead_code)] u8),
}

impl From<i2c::Error> for Error {
    fn from(error: i2c::Error) -> Self {
        Error::I2c(error)
    }
}

/// Make sure the LCD has its 3.3 V supply. Without it, the screen stays white.
pub fn enable_lcd_power() -> Result<(), Error> {
    // Pins: I2C1 (ALT2) with SION (bit 4), then select these pads as inputs.
    mux(0x0B4, 0x340, 2 | 1 << 4, 0x1B8B0); // UART4_TX = SCL
    mux(0x0B8, 0x344, 2 | 1 << 4, 0x1B8B0); // UART4_RX = SDA
    write(IOMUXC + 0x5A4, 1);
    write(IOMUXC + 0x5A8, 2);
    let mut chip = I2c::new(I2C1, ADDRESS);

    let id = read_register(&mut chip, DEVICE_ID)?;
    if id != 0x7C {
        return Err(Error::UnknownChip(id));
    }
    // Only write if needed: LDO1 is normally still on from the HP firmware.
    if read_register(&mut chip, LDO1_VOLT)? & 0x1F != 0x1F {
        chip.write(&[LDO1_VOLT], &[0x1F])?; // 3.3 V
    }
    let control = read_register(&mut chip, LDO1_CTRL)?;
    if control & 1 == 0 {
        chip.write(&[LDO1_CTRL], &[control | 1])?;
    }
    Ok(())
}

fn read_register(chip: &mut I2c, register: u8) -> Result<u8, i2c::Error> {
    let mut value = [0];
    chip.read(&[register], &mut value)?;
    Ok(value[0])
}
