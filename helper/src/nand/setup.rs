//! Getting the controller ready: clocks, soft resets, settings and pins.
//! The order matters: a block whose clock is off never finishes its reset.

use embassy_time::{Duration, block_for};

use super::registers::*;
use super::wait_until;
use crate::regs::{clear, modify, read, set, write};

/// Dividers (value + 1). GPMI and BCH: 396 / 4 = 99 MHz, as U-Boot on the
/// G2. The NAND bus: 396 / 3 / 6 = 22 MHz, as Linux on the G2; TIMING0
/// counts in its cycles.
const GPMI_PODF: u32 = 3;
const BCH_PODF: u32 = 3;
const ENFC_PRED: u32 = 2;
const ENFC_PODF: u32 = 5;

/// Clocks the GPMI, the BCH and the APBH from PLL2 PFD2 (396 MHz), and the
/// NAND bus at 22 MHz. Every field is changed alone: PFD2 also clocks the
/// memory, so it is only read, and the other fields of these registers
/// belong to other blocks. The gates are off while the dividers change,
/// because a divider may glitch.
///
/// Returns the bus clock in kHz (0 if PFD2 looks off) and CS2CDR as the
/// boot ROM left it, for the screen.
pub fn clocks() -> (u32, u32) {
    let pfd = read(CCM_ANALOG_PFD_528);
    let frac = pfd >> PFD_528_PFD2_FRAC_SHIFT & PFD_528_PFD2_FRAC_MASK;
    let bus_khz = if pfd & PFD_528_PFD2_CLKGATE != 0 || frac == 0 {
        0
    } else {
        528_000 * 18 / frac / (ENFC_PRED + 1) / (ENFC_PODF + 1)
    };
    let old_cs2cdr = read(CCM_CS2CDR);

    modify(CCM_CCGR4, CCGR4_NAND, 0);
    modify(CCM_CCGR0, CCGR0_APBHDMA, 0);
    modify(CCM_CSCMR1, CSCMR1_GPMI_CLK_SEL | CSCMR1_BCH_CLK_SEL, 0);
    modify(
        CCM_CSCDR1,
        CSCDR1_PODF_MASK << CSCDR1_GPMI_PODF_SHIFT | CSCDR1_PODF_MASK << CSCDR1_BCH_PODF_SHIFT,
        GPMI_PODF << CSCDR1_GPMI_PODF_SHIFT | BCH_PODF << CSCDR1_BCH_PODF_SHIFT,
    );
    modify(
        CCM_CS2CDR,
        CS2CDR_ENFC_MASK,
        ENFC_PODF << CS2CDR_ENFC_CLK_PODF_SHIFT
            | ENFC_PRED << CS2CDR_ENFC_CLK_PRED_SHIFT
            | ENFC_CLK_SEL_PLL2_PFD2 << CS2CDR_ENFC_CLK_SEL_SHIFT,
    );
    // No handshake covers these dividers; give them a moment.
    block_for(Duration::from_micros(10));
    modify(CCM_CCGR4, 0, CCGR4_NAND);
    modify(CCM_CCGR0, 0, CCGR0_APBHDMA);
    (bus_khz, old_cs2cdr)
}

/// The soft reset of APBH, GPMI or BCH, through the CTRL register at `ctrl`.
/// Afterwards the block is as after power-on, with its clock running. On a
/// timeout returns the step (1 to 4) that did not finish.
pub async fn reset_block(ctrl: usize) -> Result<(), u8> {
    const TIMEOUT: Duration = Duration::from_millis(1);
    clear(ctrl, CTRL_SFTRST);
    if !wait_until(TIMEOUT, || read(ctrl) & CTRL_SFTRST == 0).await {
        return Err(1);
    }
    clear(ctrl, CTRL_CLKGATE);
    set(ctrl, CTRL_SFTRST);
    // The reset takes a few cycles of the block's clock.
    block_for(Duration::from_micros(2));
    // When done, the block gates its own clock.
    if !wait_until(TIMEOUT, || read(ctrl) & CTRL_CLKGATE != 0).await {
        return Err(2);
    }
    clear(ctrl, CTRL_SFTRST);
    if !wait_until(TIMEOUT, || read(ctrl) & CTRL_SFTRST == 0).await {
        return Err(3);
    }
    clear(ctrl, CTRL_CLKGATE);
    if !wait_until(TIMEOUT, || read(ctrl) & CTRL_CLKGATE == 0).await {
        return Err(4);
    }
    Ok(())
}

/// Lets a block out of reset and ungates it, after `reset_block` failed: at
/// least it isn't held in reset then.
pub fn release_block(ctrl: usize) {
    clear(ctrl, CTRL_SFTRST | CTRL_CLKGATE);
}

/// The GPMI's settings, after its reset: see the values' documentation.
/// Returns whether they read back as written.
pub fn configure_gpmi() -> bool {
    write(GPMI_CTRL1, GPMI_CTRL1_VALUE);
    write(GPMI_TIMING0, GPMI_TIMING0_VALUE);
    write(GPMI_TIMING1, GPMI_TIMING1_VALUE);
    // The DMA writes ECCCTRL = 0 with every transfer as well.
    write(GPMI_ECCCTRL, 0);
    read(GPMI_CTRL1) & GPMI_CTRL1_CHECKED == GPMI_CTRL1_VALUE
        && read(GPMI_TIMING0) & GPMI_TIMING0_MASK == GPMI_TIMING0_VALUE
        && read(GPMI_TIMING1) & GPMI_TIMING1_MASK == GPMI_TIMING1_VALUE
}

/// The pads of the NAND bus: mux register, pad register and pad setting, as
/// offsets in the IOMUXC. The pads Linux used on the G2, chip enable 1
/// included (no chip there). Not DQS, and not chip enables 2 and 3, which
/// share pads with the camera interface; the framework uses some of those
/// for the display.
const PADS: [(usize, usize, u32); 16] = [
    (0x1B4, 0x440, PAD_NAND),       // CLE
    (0x1A0, 0x42C, PAD_NAND),       // ALE
    (0x1A4, 0x430, PAD_NAND),       // WP_B
    (0x1A8, 0x434, PAD_NAND_READY), // READY_B
    (0x1AC, 0x438, PAD_NAND),       // CE0_B
    (0x1B0, 0x43C, PAD_NAND),       // CE1_B
    (0x178, 0x404, PAD_NAND),       // RE_B
    (0x17C, 0x408, PAD_NAND),       // WE_B
    (0x180, 0x40C, PAD_NAND),       // DATA00
    (0x184, 0x410, PAD_NAND),       // DATA01
    (0x188, 0x414, PAD_NAND),       // DATA02
    (0x18C, 0x418, PAD_NAND),       // DATA03
    (0x190, 0x41C, PAD_NAND),       // DATA04
    (0x194, 0x420, PAD_NAND),       // DATA05
    (0x198, 0x424, PAD_NAND),       // DATA06
    (0x19C, 0x428, PAD_NAND),       // DATA07
];

/// Connects the NAND pads to the GPMI. Called after `configure_gpmi`, so
/// that WP# is low from the moment its pad is connected.
pub fn pins() {
    for (mux, pad, setting) in PADS {
        write(IOMUXC + pad, setting);
        write(IOMUXC + mux, MUX_MODE_RAWNAND);
    }
}
