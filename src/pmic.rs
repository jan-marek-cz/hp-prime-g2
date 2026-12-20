//! The PF1550 power management chip on I2C1. Its LDO1 output powers the LCD,
//! and it switches the calculator off and on when the processor asks it to.

use crate::gpio::mux;
use crate::i2c::{self, I2c};
use crate::mmio::{I2C1, IOMUXC, write};

const ADDRESS: u8 = 0x08;
const DEVICE_ID: u8 = 0x00;
const LDO1_VOLT: u8 = 0x4C;
const LDO1_CTRL: u8 = 0x4D;
const PWRCTRL1: u8 = 0x59;
/// In PWRCTRL1: On held for some seconds resets the chip.
const ONKEY_RST_EN: u8 = 1 << 7;
const PWRCTRL3: u8 = 0x5B;
/// In PWRCTRL3: once off, go on to the state CORE_OFF.
const GOTO_CORE_OFF: u8 = 1 << 1;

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
    let mut chip = chip()?;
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

/// Make sure that a press on On turns the calculator on again after
/// [`crate::system::power_off`], on battery too.
///
/// Off means that the power chip has switched off everything but the
/// processor's power button input, and waits for the processor to ask for power
/// again (the chip's state REGS_DISABLE). A press on On makes the processor ask.
/// On battery, the chip can go one step further, to CORE_OFF. There it no longer
/// looks at the processor: only On held for over a second, or the USB cable,
/// brings it back. Two settings lead there, and HP's firmware uses neither:
/// - GOTO_CORE_OFF, right after turning off. Older versions of this crate set
///   it, and the chip may still have it.
/// - ONKEY_RST_EN, when On is held for long. The chip comes with it.
pub(crate) fn let_on_key_turn_on() -> Result<(), Error> {
    let mut chip = chip()?;
    for (register, setting) in [(PWRCTRL1, ONKEY_RST_EN), (PWRCTRL3, GOTO_CORE_OFF)] {
        let value = read_register(&mut chip, register)?;
        if value & setting != 0 {
            chip.write(&[register], &[value & !setting])?;
        }
    }
    Ok(())
}

/// The power chip on its bus, with the pins set up: I2C1 (ALT2) with SION (bit
/// 4), then these pads selected as the bus's inputs.
fn chip() -> Result<I2c, Error> {
    mux(0x0B4, 0x340, 2 | 1 << 4, 0x1B8B0); // UART4_TX = SCL
    mux(0x0B8, 0x344, 2 | 1 << 4, 0x1B8B0); // UART4_RX = SDA
    write(IOMUXC + 0x5A4, 1);
    write(IOMUXC + 0x5A8, 2);
    let mut chip = I2c::new(I2C1, ADDRESS);
    match read_register(&mut chip, DEVICE_ID)? {
        0x7C => Ok(chip),
        id => Err(Error::UnknownChip(id)),
    }
}

fn read_register(chip: &mut I2c, register: u8) -> Result<u8, i2c::Error> {
    let mut value = [0];
    chip.read(&[register], &mut value)?;
    Ok(value[0])
}
