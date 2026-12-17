//! The touchscreen: up to 5 fingers, in pixels of the screen.
//!
//! ```ignore
//! let mut touch = board.touch;
//! loop {
//!     if let Ok(fingers) = touch.changed().await {
//!         for finger in &fingers { /* finger.position */ }
//!     }
//! }
//! ```
//!
//! The controller is a Goodix GT928 on I2C2. The reset sequence and the
//! registers are the ones from `goodix.c` in Linux.

use embassy_time::{Duration, Instant, Timer, block_for};
use embedded_graphics::prelude::Point;
use heapless::Vec;

use crate::gpio::{self, Output, mux};
use crate::i2c::{self, I2c};
use crate::mmio::{GPIO1, I2C2, IOMUXC, write};

const ADDRESS: u8 = 0x14;

const PRODUCT_ID: [u8; 2] = [0x81, 0x40];
const STATUS: [u8; 2] = [0x81, 0x4E];
const CONTACTS: [u8; 2] = [0x81, 0x4F];

const RESET_PIN: u32 = 24;
const INTERRUPT_PIN: u32 = 25;

/// How many fingers the controller reports at most.
pub const MAX_CONTACTS: usize = 5;

/// Why the touchscreen could not be read.
#[derive(Debug, Clone, Copy)]
pub enum Error {
    I2c(#[allow(dead_code)] i2c::Error),
    /// Something else than a Goodix controller answered.
    UnknownChip(#[allow(dead_code)] [u8; 4]),
}

impl From<i2c::Error> for Error {
    fn from(error: i2c::Error) -> Self {
        Error::I2c(error)
    }
}

/// A finger on the screen.
#[derive(Debug, Clone, Copy)]
pub struct Contact {
    /// Stays the same for as long as the finger is down.
    pub id: u8,
    pub position: Point,
}

/// All fingers on the screen. Empty after the last one was lifted.
pub type Contacts = Vec<Contact, MAX_CONTACTS>;

/// The touchscreen. The controller is set up on the first call to
/// [`Touch::changed`].
pub struct Touch {
    chip: Option<Chip>,
    /// After an error, wait before setting up the controller again.
    retry_at: Instant,
}

impl Touch {
    pub(crate) fn new() -> Self {
        Self {
            chip: None,
            retry_at: Instant::MIN,
        }
    }

    /// Wait until fingers touch, move or are lifted. Returns all fingers that
    /// are on the screen then; an empty list once the last one was lifted.
    ///
    /// After an error, the next call sets up the controller again, one second
    /// later.
    pub async fn changed(&mut self) -> Result<Contacts, Error> {
        loop {
            let result = match &mut self.chip {
                Some(chip) => chip.read(),
                None => {
                    Timer::at(self.retry_at).await;
                    Chip::init().await.map(|chip| {
                        self.chip = Some(chip);
                        None
                    })
                }
            };
            match result {
                Ok(Some(contacts)) => return Ok(contacts),
                Ok(None) => Timer::after_millis(10).await,
                Err(error) => {
                    self.chip = None;
                    self.retry_at = Instant::now() + Duration::from_secs(1);
                    return Err(error);
                }
            }
        }
    }
}

struct Chip {
    chip: I2c,
}

impl Chip {
    async fn init() -> Result<Self, Error> {
        mux(0x0A4, 0x330, 5, 0x17059); // UART3_TX = GPIO1_IO24
        mux(0x0A8, 0x334, 5, 0x1B0B0); // UART3_RX = GPIO1_IO25

        // Leaving reset with the interrupt pin high selects address 0x14.
        let mut reset = Output::new(GPIO1, RESET_PIN, false);
        Timer::after_millis(20).await;
        let mut interrupt = Output::new(GPIO1, INTERRUPT_PIN, true);
        block_for(Duration::from_micros(200));
        reset.set(true);
        Timer::after_millis(7).await;
        gpio::input(GPIO1, RESET_PIN); // has a pull-up
        interrupt.set(false);
        Timer::after_millis(50).await;
        gpio::input(GPIO1, INTERRUPT_PIN); // not used, `read` polls

        // Pins: I2C2 (ALT2) with SION (bit 4), then select these pads as inputs.
        mux(0x0BC, 0x348, 2 | 1 << 4, 0x1B8B0); // UART5_TX = SCL
        mux(0x0C0, 0x34C, 2 | 1 << 4, 0x1B8B0); // UART5_RX = SDA
        write(IOMUXC + 0x5AC, 2);
        write(IOMUXC + 0x5B0, 2);
        let mut chip = I2c::new(I2C2, ADDRESS);

        // The ID is a number in ASCII. The Prime's says 5688.
        let mut id = [0; 4];
        chip.read(&PRODUCT_ID, &mut id)?;
        if !id.iter().all(u8::is_ascii_digit) {
            return Err(Error::UnknownChip(id));
        }
        Ok(Self { chip })
    }

    /// Get the fingers on the screen, or `None` if nothing changed since the
    /// last call.
    fn read(&mut self) -> Result<Option<Contacts>, Error> {
        let mut status = [0];
        self.chip.read(&STATUS, &mut status)?;
        let [status] = status;
        if status & 1 << 7 == 0 {
            return Ok(None);
        }

        let mut contacts = Contacts::new();
        let count = (status as usize & 0xF).min(MAX_CONTACTS);
        if count > 0 {
            let mut data = [0; 8 * MAX_CONTACTS];
            let data = &mut data[..8 * count];
            self.chip.read(&CONTACTS, data)?;
            contacts.extend(data.as_chunks::<8>().0.iter().map(|contact| Contact {
                id: contact[0] & 0xF,
                position: Point::new(
                    u16::from_le_bytes([contact[1], contact[2]]) as i32,
                    u16::from_le_bytes([contact[3], contact[4]]) as i32,
                ),
            }));
        }
        self.chip.write(&STATUS, &[0])?; // ready for the next report
        Ok(Some(contacts))
    }
}
