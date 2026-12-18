//! The PF1550 power management chip on I2C1. Its LDO1 output powers the LCD,
//! and it switches the calculator off and on again.

use crate::gpio::mux;
use crate::i2c::{self, I2c};
use crate::mmio::{I2C1, IOMUXC, write};

const ADDRESS: u8 = 0x08;
const DEVICE_ID: u8 = 0x00;
const LDO1_VOLT: u8 = 0x4C;
const LDO1_CTRL: u8 = 0x4D;
const PWRCTRL1: u8 = 0x59;
const PWRCTRL3: u8 = 0x5B;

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
    let mut chip = chip();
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

/// Get ready for [`crate::system::power_off`], with the settings Lefony OS
/// uses on a G2. When the processor stops asking for power, the power chip goes
/// fully off instead of to standby (PWRCTRL3 bit 1), and the On key turns it on
/// again. A long press on On, or on the power request, resets it (PWRCTRL1 bits
/// 7 and 4), and it starts again after a reset (bit 5). The other bits stay.
pub(crate) fn prepare_power_off() -> Result<(), Error> {
    let mut chip = chip();
    let id = read_register(&mut chip, DEVICE_ID)?;
    if id != 0x7C {
        return Err(Error::UnknownChip(id));
    }
    for (register, bits) in [(PWRCTRL1, 1 << 7 | 1 << 5 | 1 << 4), (PWRCTRL3, 1 << 1)] {
        let value = read_register(&mut chip, register)?;
        if value & bits != bits {
            chip.write(&[register], &[value | bits])?;
        }
    }
    Ok(())
}

/// The power chip on its bus, with the pins set up: I2C1 (ALT2) with SION (bit
/// 4), then these pads selected as the bus's inputs.
fn chip() -> I2c {
    mux(0x0B4, 0x340, 2 | 1 << 4, 0x1B8B0); // UART4_TX = SCL
    mux(0x0B8, 0x344, 2 | 1 << 4, 0x1B8B0); // UART4_RX = SDA
    write(IOMUXC + 0x5A4, 1);
    write(IOMUXC + 0x5A8, 2);
    I2c::new(I2C1, ADDRESS)
}

fn read_register(chip: &mut I2c, register: u8) -> Result<u8, i2c::Error> {
    let mut value = [0];
    chip.read(&[register], &mut value)?;
    Ok(value[0])
}
