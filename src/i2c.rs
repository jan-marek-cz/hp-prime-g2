//! Minimal I2C master at 100 kHz. It waits for every byte instead of using
//! interrupts; reading a few bytes takes less than a millisecond.

use embassy_time::{Duration, Instant, block_for};

use crate::mmio::{read16, write16};

// Register offsets
const IFDR: usize = 0x04;
const I2CR: usize = 0x08;
const I2SR: usize = 0x0C;
const I2DR: usize = 0x10;

// I2CR bits
const ENABLE: u16 = 1 << 7;
const MASTER: u16 = 1 << 5;
const TRANSMIT: u16 = 1 << 4;
const NO_ACK: u16 = 1 << 3;
const REPEATED_START: u16 = 1 << 2;

/// An error on the I2C bus.
#[derive(Debug, Clone, Copy)]
pub enum Error {
    Timeout,
    /// The chip did not acknowledge a byte.
    Nack,
}

/// One chip on an I2C bus.
pub struct I2c {
    base: usize,
    address: u8,
}

impl I2c {
    /// Set up the controller at `base`. Its pins have to be configured already.
    pub fn new(base: usize, address: u8) -> Self {
        write16(base + IFDR, 0x0F); // 24 MHz / 240 = 100 kHz
        write16(base + I2SR, 0);
        write16(base + I2CR, ENABLE);
        block_for(Duration::from_micros(100));
        Self { base, address }
    }

    /// Read consecutive registers. `data` must not be empty.
    pub fn read(&mut self, register: &[u8], data: &mut [u8]) -> Result<(), Error> {
        self.transaction(|bus| {
            bus.send(&[bus.address << 1])?;
            bus.send(register)?;
            bus.control(MASTER | TRANSMIT | REPEATED_START);
            bus.send(&[bus.address << 1 | 1])?;
            bus.receive(data)
        })
    }

    /// Write consecutive registers.
    pub fn write(&mut self, register: &[u8], data: &[u8]) -> Result<(), Error> {
        self.transaction(|bus| {
            bus.send(&[bus.address << 1])?;
            bus.send(register)?;
            bus.send(data)
        })
    }

    fn transaction(
        &mut self,
        body: impl FnOnce(&mut Self) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.control(MASTER); // start condition
        let result = self.wait_status(BUS_BUSY, true).and_then(|()| {
            self.control(MASTER | TRANSMIT);
            body(self)
        });
        self.control(0); // stop condition
        result.and(self.wait_status(BUS_BUSY, false))
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), Error> {
        for byte in bytes {
            write16(self.base + I2DR, *byte as u16);
            self.wait_byte()?;
            if read16(self.base + I2SR) & NOT_ACKNOWLEDGED != 0 {
                return Err(Error::Nack);
            }
        }
        Ok(())
    }

    /// Reading a byte from the data register makes the controller fetch the next
    /// one. So each byte is announced one step ahead: no acknowledge for the last
    /// one, and the stop condition before it is taken out.
    fn receive(&mut self, data: &mut [u8]) -> Result<(), Error> {
        let len = data.len();
        self.control(if len == 1 { MASTER | NO_ACK } else { MASTER });
        read16(self.base + I2DR); // dummy read, fetches the first byte
        for (i, byte) in data.iter_mut().enumerate() {
            self.wait_byte()?;
            match len - i {
                1 => self.control(0),
                2 => self.control(MASTER | NO_ACK),
                _ => {}
            }
            *byte = read16(self.base + I2DR) as u8;
        }
        Ok(())
    }

    fn control(&mut self, bits: u16) {
        write16(self.base + I2CR, ENABLE | bits);
    }

    fn wait_byte(&mut self) -> Result<(), Error> {
        self.wait_status(BYTE_DONE, true)?;
        write16(self.base + I2SR, 0);
        Ok(())
    }

    fn wait_status(&self, bit: u16, set: bool) -> Result<(), Error> {
        let deadline = Instant::now() + Duration::from_millis(2);
        while (read16(self.base + I2SR) & bit != 0) != set {
            if Instant::now() > deadline {
                return Err(Error::Timeout);
            }
        }
        Ok(())
    }
}

// I2SR bits
const BUS_BUSY: u16 = 1 << 5;
const BYTE_DONE: u16 = 1 << 1;
const NOT_ACKNOWLEDGED: u16 = 1 << 0;
