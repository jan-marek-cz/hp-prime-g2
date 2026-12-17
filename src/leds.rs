//! The three LEDs on the top edge. HP's firmware uses them for the exam mode.
//!
//! ```ignore
//! let mut leds = board.leds;
//! leds.set(Led::Red, true);
//! ```

use crate::gpio::{Output, mux};
use crate::mmio::GPIO1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Led {
    Red,
    Green,
    Blue,
}

impl Led {
    pub const ALL: [Led; 3] = [Led::Red, Led::Green, Led::Blue];
}

pub struct Leds {
    pins: [Output; 3],
    on: [bool; 3],
}

impl Leds {
    /// Turns the green LED on and the others off.
    pub(crate) fn new() -> Self {
        mux(0x078, 0x304, 5, 0x17059); // GPIO1_IO07
        mux(0x064, 0x2F0, 5, 0x17059); // GPIO1_IO02
        mux(0x080, 0x30C, 5, 0x17059); // GPIO1_IO09
        // An LED is on while its pin is low.
        Self {
            pins: [
                Output::new(GPIO1, 7, true),
                Output::new(GPIO1, 2, false),
                Output::new(GPIO1, 9, true),
            ],
            on: [false, true, false],
        }
    }

    pub fn set(&mut self, led: Led, on: bool) {
        self.pins[led as usize].set(!on);
        self.on[led as usize] = on;
    }

    pub fn is_on(&self, led: Led) -> bool {
        self.on[led as usize]
    }

    pub fn toggle(&mut self, led: Led) {
        self.set(led, !self.is_on(led));
    }
}
