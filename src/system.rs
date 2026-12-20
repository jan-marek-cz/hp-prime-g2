//! Turning off, restarting, the watchdog.
//!
//! - **Shift and then On turns the calculator off**: press Shift, then On, or
//!   hold Shift and press On. On turns it on again, and the program in the
//!   flash starts, as after RESET. See [`power_off`]. A program that wants
//!   Shift and On for itself switches this off with
//!   [`set_shift_on_turns_off`]`(false)`, and reads On with [`on_key_down`]. On
//!   always turns the calculator on: then no program runs yet.
//! - **Holding Esc while the calculator starts** leads to recovery mode, ready
//!   for the next upload, when a program made with this crate is in the flash:
//!   the way back to the computer without tweezers. No program can switch this
//!   off. Otherwise Esc is a key like any other.
//!
//! The watchdog restarts the calculator when a task runs for 5 seconds without
//! an `.await`. A program that needs longer can raise the limit with
//! [`set_watchdog_timeout`].

use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicBool, AtomicU16, Ordering::Relaxed};

use critical_section::Mutex;
use embassy_time::{Duration, Instant, Timer, block_for};

use crate::display;
use crate::keypad::{self, Key};
use crate::mmio::{SNVS, SRC, WDOG1, WDOG2, WDOG3, modify, read, write, write16};
use crate::pmic;

pub use crate::pmic::Error as PowerError;

// Restarting
//
// The chip only looks at the boot mode pads during a full reset (power-on or the
// RESET button) and remembers what it saw. A watchdog reset keeps that, so a
// program that was started with the tweezers can restart into recovery mode as
// often as it likes.
//
// A program started from the flash gets there like U-Boot's `bmode` command
// does: after a watchdog reset, the boot ROM takes its settings from SRC_GPR9
// when bit 28 of SRC_GPR10 is set. GPR9 then names an SD card, and the Prime has
// no card slot. The boot ROM finds no card and falls back to recovery mode, as on
// any board with an empty slot. A full reset clears both registers.
//
// This works on a real G2. Lefony OS tried the same registers with `bmode
// usb`'s value, a boot device that doesn't exist, and got a black screen with
// no USB every time. Their system ran its own USB driver, though. So did the
// small Linux that `prime` used at first, and its watchdog restart missed
// recovery mode too. Programs built with this crate leave USB alone, and their
// restart has reached recovery mode on a real Prime.

const GPR9: usize = SRC + 0x40;
const GPR10: usize = SRC + 0x44;
/// In GPR10: boot with the settings in GPR9.
const USE_GPR9: u32 = 1 << 28;
/// Boot from an SD card in the first slot, 4 bits wide: `bmode esdhc1`.
const SD_CARD: u32 = 0x2040;

const WCR: usize = WDOG1;
const WSR: usize = WDOG1 + 0x02;

const SOFTWARE_RESET: u16 = 1 << 4; // active low
const FLAGS: u16 = 1 << 5 // active low: leave the external reset pin alone
    | SOFTWARE_RESET
    | 1 << 2; // enable, can't be undone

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
/// started from there, otherwise the program in the flash starts again. See
/// [`restarts_into_recovery`].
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

/// Restart the calculator into recovery mode, also when the program was started
/// from the flash. Esc held at the start does this.
pub fn restart_into_recovery() -> ! {
    if !restarts_into_recovery() {
        write(GPR9, SD_CARD);
        modify(GPR10, 0, USE_GPR9);
    }
    restart()
}

/// Restart the calculator into the program in the flash, also when Esc at the
/// start chose recovery mode before (this clears what
/// [`restart_into_recovery`] set). After the tweezers the chip still goes to
/// recovery mode, until RESET.
///
/// A program that used USB has to restart this way: after USB the boot ROM's
/// recovery mode has hung with a black screen (see "Restarting" above).
pub fn restart_into_flash() -> ! {
    modify(GPR10, USE_GPR9, 0);
    write(GPR9, 0);
    restart()
}

/// Whether [`restart`] leads to recovery mode, and not to the program in the
/// flash.
pub fn restarts_into_recovery() -> bool {
    let boot_mode_register = read(SRC + 0x1C); // SBMR2
    let fuses_programmed = boot_mode_register & 1 << 4 != 0;
    match boot_mode_register >> 24 & 0b11 {
        0b01 => true,
        // "Boot as configured by fuses". Without those it is recovery too.
        0b00 if !fuses_programmed => true,
        // From the flash, unless `restart_into_recovery` changed the settings.
        0b00 | 0b10 => read(GPR10) & USE_GPR9 != 0 && read(GPR9) == SD_CARD,
        _ => false,
    }
}

/// Go to recovery mode if Esc is down while a program in the flash starts.
/// Called once at startup, before anything that could hang.
pub(crate) fn check_esc_at_start() {
    // After an upload, the program came from recovery mode: nothing to do.
    if restarts_into_recovery() {
        return;
    }
    // Contacts bounce: two scans in a row.
    if keypad::key_down(Key::Esc) {
        block_for(Duration::from_millis(10));
        if keypad::key_down(Key::Esc) {
            restart_into_recovery();
        }
    }
}

// Turning off
//
// The On key is not part of the keypad. It reaches the processor's power button
// input (SNVS), which shows it in SNVS_HPSR, and the power chip. Turning off
// works like in HP's firmware and like Linux's `snvs_poweroff`: the processor
// stops asking the power chip for power (SNVS_LPCR: DP_EN and TOP), and the chip
// switches everything off but that input. On then makes the processor ask again,
// and the calculator starts like after RESET. `let_on_key_turn_on` makes sure
// that a short press is enough for that, and that the chip listens.

const SNVS_HPSR: usize = SNVS + 0x14;
/// In HPSR: whether the On key is down.
const ON_KEY: u32 = 1 << 6;
const SNVS_LPCR: usize = SNVS + 0x38;
/// In LPCR: "dumb" power chip mode (DP_EN), and turn off power (TOP).
const TURN_OFF: u32 = 1 << 5 | 1 << 6;
/// In LPCR: how long On has to be down to turn on (ON_TIME). Both bits 0 are
/// 500 ms, and that is what the chip starts with.
const ON_TIME: u32 = 3 << 20;
const ON_TIME_50_MS: u32 = 1 << 20;
/// How long after Shift the On key still turns off.
const AFTER_SHIFT: Duration = Duration::from_secs(2);

static SHIFT_ON_TURNS_OFF: AtomicBool = AtomicBool::new(true);
static OFF_KEYS: Mutex<RefCell<OffKeys>> = Mutex::new(RefCell::new(OffKeys::NEW));

/// Watches for Shift and then On.
struct OffKeys {
    /// When Shift was last seen down.
    shift_at: Option<Instant>,
    /// Starts as `true`: an On press that is already going on doesn't count.
    on_was_down: bool,
}

impl OffKeys {
    const NEW: OffKeys = OffKeys {
        shift_at: None,
        on_was_down: true,
    };
}

/// Whether Shift and then On turns the calculator off. On by default. A
/// program that needs Shift and On for itself switches it off; it can still
/// call [`power_off`] itself. When switched on, a press of On that is still
/// going on doesn't count. On the panic screen it always works.
pub fn set_shift_on_turns_off(on: bool) {
    critical_section::with(|cs| {
        SHIFT_ON_TURNS_OFF.store(on, Relaxed);
        *OFF_KEYS.borrow_ref_mut(cs) = OffKeys::NEW;
    });
}

/// See [`set_shift_on_turns_off`].
pub fn shift_on_turns_off() -> bool {
    SHIFT_ON_TURNS_OFF.load(Relaxed)
}

/// Whether the On key is down right now. It is not part of the keypad, so
/// [`crate::keypad::Keypad`] doesn't report it.
pub fn on_key_down() -> bool {
    read(SNVS_HPSR) & ON_KEY != 0
}

/// Turn off if Shift and then On were pressed, and the program didn't switch
/// that off. The framework calls this about every 10 ms, also while Python
/// runs.
pub(crate) fn check_off_keys() {
    if shift_on_turns_off() && off_keys_pressed() {
        power_off();
    }
}

/// Look at Shift and On: whether On was just pressed, at most two seconds after
/// Shift.
pub(crate) fn off_keys_pressed() -> bool {
    let now = Instant::now();
    critical_section::with(|cs| {
        let mut keys = OFF_KEYS.borrow_ref_mut(cs);
        if keypad::key_down(Key::Shift) {
            keys.shift_at = Some(now);
        }
        let on = on_key_down();
        let pressed = on && !keys.on_was_down;
        keys.on_was_down = on;
        pressed && keys.shift_at.is_some_and(|at| now - at <= AFTER_SHIFT)
    })
}

/// Make sure that a short press on On turns the calculator on again after
/// [`power_off`]. The processor keeps this setting while it is off.
pub(crate) fn let_on_key_turn_on() {
    modify(SNVS_LPCR, ON_TIME, ON_TIME_50_MS);
    // Should this fail, On may have to be held for more than a second.
    let _ = pmic::let_on_key_turn_on();
}

/// Turn the calculator off. On turns it on again, and then the program in the
/// flash starts. A program that was uploaded is gone then: it only lived in
/// RAM. Shift and then On does this, see [`set_shift_on_turns_off`].
pub fn power_off() -> ! {
    aarch32_cpu::interrupt::disable();
    display::backlight_off();
    // The press that turned it off must not turn it on again.
    while on_key_down() {
        feed_watchdog();
        block_for(Duration::from_millis(10));
    }
    modify(SNVS_LPCR, 0, TURN_OFF);
    // The power is gone within milliseconds. Should it stay on, start again
    // rather than sit there with a dark screen.
    block_for(Duration::from_secs(2));
    restart()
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

/// Feeds the watchdog as long as the executor runs, and turns the calculator
/// off on Shift and then On.
#[embassy_executor::task]
pub(crate) async fn supervise() {
    loop {
        Timer::after_millis(10).await;
        feed_watchdog();
        check_off_keys();
    }
}
