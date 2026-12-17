//! Restarting, the watchdog and the Esc key.
//!
//! **Esc restarts the calculator** in every program, unless the program turns
//! that off with [`set_esc_restarts`]. After a start with the tweezers, a
//! restart leads back to recovery mode, ready for the next upload.
//!
//! The watchdog restarts the calculator when a task runs for 5 seconds without
//! an `.await`. A program that needs longer can raise the limit with
//! [`set_watchdog_timeout`].

use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering::Relaxed};

use critical_section::Mutex;
use embassy_time::Timer;

use crate::keypad;
use crate::mmio::{SRC, WDOG1, WDOG2, WDOG3, modify, read, write16};
use crate::pmic;

pub use crate::pmic::Error as PowerError;

// Restarting
//
// The chip only looks at the boot mode pads during a full reset (power-on or the
// RESET button) and remembers what it saw. A watchdog reset keeps that, so a
// program that was started with the tweezers can restart into recovery mode as
// often as it likes.
//
// U-Boot's `bmode usb` has another way, the SRC_GPR9 and SRC_GPR10 registers.
// It is not used here: Lefony OS tried it on a real Prime and only ever got a
// dead calculator until the next RESET.

const WCR: usize = WDOG1;
const WSR: usize = WDOG1 + 0x02;

const SOFTWARE_RESET: u16 = 1 << 4; // active low
const FLAGS: u16 = 1 << 5 // active low: leave the external reset pin alone
    | SOFTWARE_RESET
    | 1 << 2; // enable, can't be undone

static ESC_RESTARTS: AtomicBool = AtomicBool::new(true);
/// Set when Esc restarts are switched on: the next restart needs a new press.
static ESC_REARMED: AtomicBool = AtomicBool::new(false);
/// The watchdog control register, see `control_value`.
static CONTROL: AtomicU16 = AtomicU16::new(control_value(5));
static LCD_POWER: Mutex<Cell<Option<PowerError>>> = Mutex::new(Cell::new(None));

/// The timeout is in steps of half a second. `seconds` is 1 to 127.
const fn control_value(seconds: u8) -> u16 {
    (2 * seconds as u16 - 1) << 8 | FLAGS
}

/// Start the watchdog.
pub(crate) fn init() {
    // The watchdogs pull their reset output 16 s after power-on, unless told
    // not to.
    for watchdog in [WDOG1, WDOG2, WDOG3] {
        write16(watchdog + 0x08, 0); // WMCR
    }
    // Make a watchdog reset a cold reset, like Linux and U-Boot do. A warm reset
    // tries to preserve the RAM. After one, recovery mode starts but does not
    // answer to the upload, which begins with setting up the RAM.
    modify(SRC, 1 << 0, 0); // SCR: warm reset enable
    write16(WCR, CONTROL.load(Relaxed));
    feed_watchdog();
}

/// Restart the calculator right now: into recovery mode if the program was
/// started from there, see [`restarts_into_recovery`].
pub fn restart() -> ! {
    aarch32_cpu::interrupt::disable();
    // Three times like in Linux, because of the chip erratum ERR004346.
    for _ in 0..3 {
        write16(WCR, CONTROL.load(Relaxed) & !SOFTWARE_RESET);
    }
    // Should that fail, the watchdog runs out because nobody feeds it any more.
    loop {
        core::hint::spin_loop();
    }
}

/// Whether [`restart`] leads to recovery mode, and not to the HP firmware.
pub fn restarts_into_recovery() -> bool {
    let boot_mode_register = read(SRC + 0x1C); // SBMR2
    let fuses_programmed = boot_mode_register & 1 << 4 != 0;
    match boot_mode_register >> 24 & 0b11 {
        0b01 => true,
        // "Boot as configured by fuses". Without those it is recovery too.
        0b00 => !fuses_programmed,
        _ => false,
    }
}

/// Whether pressing Esc restarts the calculator. On by default. When switched
/// on, a press that is still going on does not count.
pub fn set_esc_restarts(on: bool) {
    ESC_RESTARTS.store(on, Relaxed);
    ESC_REARMED.store(true, Relaxed);
}

/// See [`set_esc_restarts`].
pub fn esc_restarts() -> bool {
    ESC_RESTARTS.load(Relaxed)
}

/// How long a task may run without an `.await` before the watchdog restarts
/// the calculator: 1 to 127 seconds, 5 by default.
pub fn set_watchdog_timeout(seconds: u8) {
    let control = control_value(seconds.clamp(1, 127));
    CONTROL.store(control, Relaxed);
    feed_watchdog();
    write16(WCR, control);
}

/// Restart the watchdog's countdown. The framework does this in the
/// background; call it yourself only inside long calculations.
pub fn feed_watchdog() {
    write16(WSR, 0x5555);
    write16(WSR, 0xAAAA);
}

/// Whether switching on the LCD supply worked at startup. On a Prime that was
/// running the HP firmware before, the screen works even if this failed.
pub fn lcd_power() -> Result<(), PowerError> {
    match critical_section::with(|cs| LCD_POWER.borrow(cs).get()) {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

pub(crate) fn set_lcd_power(result: Result<(), pmic::Error>) {
    critical_section::with(|cs| LCD_POWER.borrow(cs).set(result.err()));
}

/// Feeds the watchdog as long as the executor runs, and restarts on Esc.
#[embassy_executor::task]
pub(crate) async fn supervise() {
    // Esc being down at the start only counts after it was released.
    let mut released = false;
    let mut down_for = 0;
    loop {
        Timer::after_millis(10).await;
        feed_watchdog();
        if ESC_REARMED.swap(false, Relaxed) {
            released = false;
        }
        if !keypad::esc_down() {
            released = true;
            down_for = 0;
        } else if released {
            // Contacts bounce: only two scans in a row count.
            down_for += 1;
            if down_for >= 2 && ESC_RESTARTS.load(Relaxed) {
                restart();
            }
        }
    }
}
