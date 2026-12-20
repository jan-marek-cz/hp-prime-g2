//! Taking the controller over from the boot ROM, and giving it back: the
//! ordered register sequences of the research report usb.md (sections 4 and
//! 5), which follow Linux, U-Boot and what Lefony OS did on a real G2.
//!
//! PLL3 also clocks the LCD (the pixel clock comes from its PFD1): nothing
//! here powers it down or changes its frequency. Every wait has a limit.

use embassy_time::{Duration, Instant};

use super::queue;
use super::registers::*;
use super::wait_until;
use crate::regs;

/// Linux gives the controller reset 10 ms.
const RESET_LIMIT: Duration = Duration::from_millis(10);
/// For the PLL and the PHY reset steps, which take microseconds.
const STEP_LIMIT: Duration = Duration::from_millis(2);

/// Why a step failed, for the screen.
pub type Failure = &'static str;

/// Stops the ROM's device: no interrupts, nothing primed (its DMA stops),
/// run/stop cleared, so the pull-up is off and the computer sees it go.
/// Returns when. The controller's clock gate goes on first (the ROM left it
/// on), because a peripheral without its clock may hang the bus.
pub fn detach() -> Instant {
    regs::modify(CCGR6, 0, USBOH3);
    regs::write(USBINTR, 0);
    // Does not matter if this times out: the controller reset follows.
    let _ = queue::flush(ALL_ENDPOINTS);
    regs::modify(USBCMD, RS, 0);
    Instant::now()
}

/// Resets the controller, which also leaves it stopped and detached. Needs
/// a clocked PHY. False if it does not finish.
pub fn reset_controller() -> bool {
    // Stopped first, in a write of its own, as Linux does it.
    regs::modify(USBCMD, RS, 0);
    regs::modify(USBCMD, 0, RST);
    wait_until(RESET_LIMIT, || regs::read(USBCMD) & RST == 0)
}

/// PLL3's clock for the PHY. After recovery mode PLL3 runs at 480 MHz
/// already (the ROM needs it for USB, the display for the LCD); if it does
/// not, it is started as the display starts it, keeping its frequency
/// setting.
pub fn clocks() -> Result<(), Failure> {
    let running = LOCK | POWER | ENABLE;
    if regs::read(PLL_USB1) & (running | BYPASS) != running {
        regs::set(PLL_USB1, POWER | ENABLE);
        if !wait_until(STEP_LIMIT, || regs::read(PLL_USB1) & LOCK != 0) {
            return Err("PLL3 does not lock");
        }
        regs::clear(PLL_USB1, BYPASS);
    }
    regs::set(PLL_USB1, EN_USB_CLKS);
    Ok(())
}

/// The PHY's 3.0 V supply on (before the PHY powers up), the charger
/// detector off, and Linux's forced-disconnect test bits off.
pub fn analog() {
    regs::set(REG_3P0, ENABLE_LINREG);
    regs::set(CHRG_DETECT, EN_B | CHK_CHRG_B);
    regs::clear(LOOPBACK, UTMI_DIG_TST1 | TSTI_TX_EN);
}

/// Resets the PHY like Linux's `stmp_reset_block`, which drops whatever the
/// ROM set: out of reset, ungated, into reset (the PHY gates its clock), out
/// of reset, ungated.
pub fn reset_phy() -> Result<(), Failure> {
    let control = || regs::read(PHY_CTRL);
    regs::clear(PHY_CTRL, SFTRST);
    if !wait_until(STEP_LIMIT, || control() & SFTRST == 0) {
        return Err("PHY stays in reset");
    }
    regs::clear(PHY_CTRL, CLKGATE);
    regs::set(PHY_CTRL, SFTRST);
    if !wait_until(STEP_LIMIT, || control() & CLKGATE != 0) {
        return Err("PHY reset does not start");
    }
    regs::clear(PHY_CTRL, SFTRST);
    if !wait_until(STEP_LIMIT, || control() & SFTRST == 0) {
        return Err("PHY stays in reset");
    }
    regs::clear(PHY_CTRL, CLKGATE);
    if !wait_until(STEP_LIMIT, || control() & CLKGATE == 0) {
        return Err("PHY clock stays off");
    }
    Ok(())
}

/// Powers every part of the PHY up, with the settings Linux uses for the
/// Prime G2 (device tree): automatic clocks for resume, UTMI levels 2 and
/// 3, TX calibration. Its clock needs about 1 ms to settle after this.
pub fn power_phy() {
    regs::write(PHY_PWD, 0);
    regs::set(PHY_CTRL, PHY_RUN);
    regs::modify(PHY_TX, D_CAL, D_CAL_PRIME);
}

/// The glue around the controller, as Linux's usbmisc sets it for the
/// i.MX6: non-burst setting on, no wakeups (the helper never sleeps).
pub fn usbnc() {
    regs::modify(USBNC_CTRL, WAKEUPS, NON_BURST);
    regs::modify(USBNC_PHY_CTRL0, VBUS_WAKEUP, VBUS_WAKEUP_BVALID);
}

/// Device mode, right after a controller reset (the mode can be chosen once
/// after each), and the bus and port settings: AHB bursts, UTMI PHY, high
/// speed allowed, the PHY clock on, the OTG status cleared. USBMODE is
/// written step by step, as Linux does it.
pub fn device_mode() -> Result<(), Failure> {
    regs::write(USBMODE, 0);
    regs::write(USBMODE, CM_DEVICE);
    regs::modify(USBMODE, 0, SLOM);
    if regs::read(USBMODE) & CM != CM_DEVICE {
        return Err("device mode refused");
    }
    regs::modify(USBMODE, 0, SDIS);
    regs::modify(SBUSCFG, AHBBRST, 0);
    regs::write(BURSTSIZE, BURSTS);
    let port = regs::read(PORTSC1) & !(PORT_CHANGES | PTS | PTW | PFSC | PHCD);
    regs::write(PORTSC1, port);
    regs::write(OTGSC, OTGSC_START);
    Ok(())
}

/// Gives the controller the queue heads at `list`, address 0, no old
/// status. The status bits the driver polls are enabled ([`POLLED`] says
/// why); the GIC keeps their interrupt from the CPU.
pub fn start(list: u32) -> Result<(), Failure> {
    regs::dsb();
    regs::write(ENDPTLISTADDR, list);
    if regs::read(ENDPTLISTADDR) != list {
        return Err("queue head list refused");
    }
    regs::write(DEVICEADDR, 0);
    regs::write(USBSTS, u32::MAX);
    regs::write(USBINTR, POLLED);
    Ok(())
}

/// Attaches: the pull-up goes on and the computer sees a new device. The
/// interrupt threshold 0 sets the status bits at once, as Lefony OS and
/// imxrt-usbd have it.
pub fn attach() {
    // Whatever the port reported while detached is old news.
    regs::write(USBSTS, u32::MAX);
    regs::modify(USBCMD, ITC, RS);
}

/// Detaches and stops the controller, then powers the PHY down as Linux
/// does. PLL3 and the controller's clock gate stay on. False if a wait timed
/// out (it all happens anyway).
pub fn stop() -> bool {
    regs::write(USBINTR, 0);
    let flushed = queue::flush(ALL_ENDPOINTS);
    regs::modify(USBCMD, RS, 0);
    let reset = reset_controller();
    regs::clear(PHY_CTRL, PHY_WAKE);
    regs::write(PHY_PWD, u32::MAX);
    regs::set(PHY_CTRL, CLKGATE);
    flushed && reset
}
