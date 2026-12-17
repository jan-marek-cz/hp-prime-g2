//! Embassy time driver on top of GPT1, running from the 24 MHz crystal.
//!
//! The 32-bit counter runs at 1 MHz (Embassy's default tick rate) and is
//! extended to 64 bits by counting rollovers, which happen every 71 minutes.

use core::cell::{Cell, RefCell};
use core::task::Waker;

use critical_section::{CriticalSection, Mutex};
use embassy_time_driver::{Driver, TICK_HZ};
use embassy_time_queue_utils::Queue;

use crate::mmio::{CCM, GPT1, modify, read, write};

const CR: usize = GPT1;
const PR: usize = GPT1 + 0x04;
const SR: usize = GPT1 + 0x08;
const IR: usize = GPT1 + 0x0C;
const OCR1: usize = GPT1 + 0x10;
const CNT: usize = GPT1 + 0x24;

/// "Compare 1" and "rollover" bits, the same in SR and IR.
const COMPARE1: u32 = 1 << 0;
const ROLLOVER: u32 = 1 << 5;

const CRYSTAL_HZ: u32 = 24_000_000;

struct GptDriver {
    rollovers: Mutex<Cell<u32>>,
    queue: Mutex<RefCell<Queue>>,
}

embassy_time_driver::time_driver_impl!(static DRIVER: GptDriver = GptDriver {
    rollovers: Mutex::new(Cell::new(0)),
    queue: Mutex::new(RefCell::new(Queue::new())),
});

/// Start the timer. Also switches PERCLK, which clocks the PWM and I2C too, to
/// the crystal, like Linux does on the Prime.
pub fn init() {
    modify(CCM + 0x1C, 0x3F, 1 << 6); // CSCMR1: PERCLK = crystal / 1

    write(CR, 0);
    write(IR, 0);
    write(CR, 1 << 15); // software reset
    while read(CR) & (1 << 15) != 0 {}

    write(PR, CRYSTAL_HZ / TICK_HZ as u32 - 1);
    let config = (1 << 9) // free-running
        | (2 << 6) // clock source: PERCLK
        | (1 << 4) | (1 << 3) // keep running in doze and wait mode
        | (1 << 1); // start counting from 0
    write(CR, config);
    write(SR, 0x3F);
    write(IR, ROLLOVER);
    write(CR, config | 1);
}

pub fn on_interrupt() {
    critical_section::with(|cs| {
        if read(SR) & ROLLOVER != 0 {
            write(SR, ROLLOVER);
            let rollovers = DRIVER.rollovers.borrow(cs);
            rollovers.set(rollovers.get() + 1);
        }
        DRIVER.wake_expired(cs, &mut DRIVER.queue.borrow_ref_mut(cs));
    });
}

impl GptDriver {
    fn now_cs(&self, cs: CriticalSection) -> u64 {
        let mut rollovers = self.rollovers.borrow(cs).get();
        let count = read(CNT);
        // The counter may have rolled over without the interrupt having run yet.
        if read(SR) & ROLLOVER != 0 && count < 1 << 31 {
            rollovers += 1;
        }
        (rollovers as u64) << 32 | count as u64
    }

    /// Wake all expired timers and set the compare interrupt for the next one.
    fn wake_expired(&self, cs: CriticalSection, queue: &mut Queue) {
        loop {
            let now = self.now_cs(cs);
            let next = queue.next_expiration(now);
            // Wake up early for far-away timers, so that the 32-bit compare
            // value is never ambiguous.
            let alarm = next.min(now + (1 << 31));
            write(OCR1, alarm as u32);
            write(SR, COMPARE1);
            write(IR, ROLLOVER | COMPARE1);
            // Go again if the alarm time passed while we were setting it.
            if self.now_cs(cs) < alarm {
                return;
            }
        }
    }
}

impl Driver for GptDriver {
    fn now(&self) -> u64 {
        critical_section::with(|cs| self.now_cs(cs))
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let mut queue = self.queue.borrow_ref_mut(cs);
            if queue.schedule_wake(at, waker) {
                self.wake_expired(cs, &mut queue);
            }
        });
    }
}
