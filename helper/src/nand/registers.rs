//! Addresses and fields of the registers the NAND driver uses, and the values
//! it writes. APBH, GPMI and BCH have SET and CLR copies of their registers
//! (`regs::set`, `regs::clear`). Nothing of this has been checked on a real
//! G2 yet: the values are the ones Linux and U-Boot used on it.

// Clock controller (CCM)

const CCM: usize = 0x020C_4000;
pub const CCM_CSCMR1: usize = CCM + 0x1C;
pub const CCM_CSCDR1: usize = CCM + 0x24;
pub const CCM_CS2CDR: usize = CCM + 0x2C;
pub const CCM_CCGR0: usize = CCM + 0x68;
pub const CCM_CCGR4: usize = CCM + 0x78;
/// PLL2's fractional dividers, in the CCM's analog part. Only read: PFD2
/// also clocks the memory.
pub const CCM_ANALOG_PFD_528: usize = 0x020C_8100;

/// CSCMR1: parents of the GPMI clock and of the BCH clock; 0 = PLL2 PFD2.
pub const CSCMR1_GPMI_CLK_SEL: u32 = 1 << 19;
pub const CSCMR1_BCH_CLK_SEL: u32 = 1 << 18;
/// CSCDR1: dividers (value + 1) of the GPMI clock and of the BCH clock, which
/// also clocks the APBH and the GPMI's registers.
pub const CSCDR1_GPMI_PODF_SHIFT: u32 = 22;
pub const CSCDR1_BCH_PODF_SHIFT: u32 = 19;
pub const CSCDR1_PODF_MASK: u32 = 0b111;
/// CS2CDR: the GPMI's I/O clock (ENFC), which times the NAND bus: its parent
/// and two dividers (value + 1).
pub const CS2CDR_ENFC_CLK_SEL_SHIFT: u32 = 15;
pub const CS2CDR_ENFC_CLK_PRED_SHIFT: u32 = 18;
pub const CS2CDR_ENFC_CLK_PODF_SHIFT: u32 = 21;
/// All three ENFC fields (bits 26:15).
pub const CS2CDR_ENFC_MASK: u32 = 0x07FF_8000;
pub const ENFC_CLK_SEL_PLL2_PFD2: u32 = 3;
/// CCGR0: the APBH DMA's clock gate.
pub const CCGR0_APBHDMA: u32 = 0b11 << 4;
/// CCGR4: the gates of per_bch (13:12), gpmi_bch_apb (25:24), gpmi_bch
/// (27:26), gpmi_io (29:28) and gpmi_apb (31:30).
pub const CCGR4_NAND: u32 = 0b11 << 12 | 0xFF << 24;
/// PFD_528: PFD2 runs at 528 MHz × 18 / FRAC, unless gated.
pub const PFD_528_PFD2_FRAC_SHIFT: u32 = 16;
pub const PFD_528_PFD2_FRAC_MASK: u32 = 0x3F;
pub const PFD_528_PFD2_CLKGATE: u32 = 1 << 23;

// Pins

pub const IOMUXC: usize = 0x020E_0000;
/// The NAND pads' first function: the GPMI ("RAWNAND").
pub const MUX_MODE_RAWNAND: u32 = 0;
/// The NAND bus pins, as Linux and U-Boot set them on the G2: 100 kΩ
/// pull-up and keeper, medium speed, drive strength 6 (about 40 Ω), fast
/// slew rate.
pub const PAD_NAND: u32 = 0xB0B1;
/// R/B#, an open-drain input: the same pull-up, no output driver.
pub const PAD_NAND_READY: u32 = 0xB000;

// The CTRL register (offset 0) of APBH, GPMI and BCH

pub const CTRL_SFTRST: u32 = 1 << 31;
pub const CTRL_CLKGATE: u32 = 1 << 30;

// APBH, the DMA engine. Channel 0 serves the chip on chip select 0.

const APBH: usize = 0x0180_4000;
pub const APBH_CTRL0: usize = APBH;
pub const APBH_CTRL1: usize = APBH + 0x10;
pub const APBH_CTRL2: usize = APBH + 0x20;
pub const APBH_CHANNEL_CTRL: usize = APBH + 0x30;
pub const APBH_CH0_CURCMDAR: usize = APBH + 0x100;
pub const APBH_CH0_NXTCMDAR: usize = APBH + 0x110;
pub const APBH_CH0_SEMA: usize = APBH + 0x140;
pub const APBH_CH0_DEBUG1: usize = APBH + 0x150;
pub const APBH_VERSION: usize = APBH + 0x800;

pub const APBH_CTRL0_AHB_BURST8_EN: u32 = 1 << 29;
pub const APBH_CTRL0_APB_BURST_EN: u32 = 1 << 28;
pub const APBH_CTRL0_CLKGATE_CHANNEL0: u32 = 1 << 0;
pub const APBH_CTRL1_CH0_CMDCMPLT_IRQ_EN: u32 = 1 << 16;
/// Set when a descriptor with IRQONCMPLT is done.
pub const APBH_CTRL1_CH0_CMDCMPLT_IRQ: u32 = 1 << 0;
/// With ERROR_IRQ: 1 = AHB bus error, 0 = terminated by the GPMI.
pub const APBH_CTRL2_CH0_ERROR_STATUS: u32 = 1 << 16;
pub const APBH_CTRL2_CH0_ERROR_IRQ: u32 = 1 << 0;
pub const APBH_CHANNEL_CTRL_RESET_CHANNEL0: u32 = 1 << 16;
/// SEMA: writing adds to the count (INCREMENT_SEMA, bits 7:0); PHORE is the
/// count now.
pub const APBH_SEMA_PHORE_SHIFT: u32 = 16;
pub const APBH_SEMA_PHORE_MASK: u32 = 0xFF;
pub const APBH_DEBUG1_STATEMACHINE_MASK: u32 = 0x1F;
pub const APBH_DEBUG1_STATEMACHINE_READ_FLUSH: u32 = 0x08;

// A descriptor's command word. Careful, the names are the DMA's view:
// DMA_READ reads memory (bytes to the NAND), DMA_WRITE writes it (bytes from
// the NAND).

pub const CMD_COMMAND_DMA_WRITE: u32 = 1;
pub const CMD_COMMAND_DMA_READ: u32 = 2;
pub const CMD_CHAIN: u32 = 1 << 2;
pub const CMD_IRQONCMPLT: u32 = 1 << 3;
pub const CMD_SEMAPHORE: u32 = 1 << 6;
/// Done only when the GPMI says its command has ended.
pub const CMD_WAIT4ENDCMD: u32 = 1 << 7;
pub const CMD_HALTONTERMINATE: u32 = 1 << 8;
pub const CMD_TERMINATEFLUSH: u32 = 1 << 9;
pub const CMD_CMDWORDS_SHIFT: u32 = 12;
pub const CMD_XFER_COUNT_SHIFT: u32 = 16;
/// Words every descriptor writes to the GPMI before its transfer: CTRL0,
/// COMPARE and ECCCTRL.
pub const PIO_WORDS: usize = 3;

/// The command word of a descriptor that moves `count` bytes in `direction`.
/// The last one of a chain sets the completion flag and counts the semaphore
/// down, the others go on to the next descriptor.
pub const fn dma_command(direction: u32, last: bool, count: u32) -> u32 {
    let flow = if last {
        CMD_IRQONCMPLT | CMD_SEMAPHORE
    } else {
        CMD_CHAIN
    };
    direction
        | flow
        | CMD_WAIT4ENDCMD
        | CMD_HALTONTERMINATE
        | CMD_TERMINATEFLUSH
        | (PIO_WORDS as u32) << CMD_CMDWORDS_SHIFT
        | count << CMD_XFER_COUNT_SHIFT
}

const _: () = assert!(dma_command(CMD_COMMAND_DMA_READ, false, 6) == 0x0006_3386);
const _: () = assert!(dma_command(CMD_COMMAND_DMA_READ, true, 1) == 0x0001_33CA);
const _: () = assert!(dma_command(CMD_COMMAND_DMA_WRITE, true, 2112) == 0x0840_33C9);
const _: () = assert!(dma_command(CMD_COMMAND_DMA_READ, false, 2112) == 0x0840_3386);

// GPMI, the NAND controller

const GPMI: usize = 0x0180_6000;
pub const GPMI_CTRL0: usize = GPMI;
pub const GPMI_ECCCTRL: usize = GPMI + 0x20;
pub const GPMI_CTRL1: usize = GPMI + 0x60;
pub const GPMI_TIMING0: usize = GPMI + 0x70;
pub const GPMI_TIMING1: usize = GPMI + 0x80;
pub const GPMI_STAT: usize = GPMI + 0xB0;
pub const GPMI_DEBUG: usize = GPMI + 0xC0;
pub const GPMI_VERSION: usize = GPMI + 0xD0;

// CTRL0, which the DMA writes for each transfer. The fields left out stay 0:
// COMMAND_MODE WRITE, chip select 0, ADDRESS = data.
pub const GPMI_CTRL0_COMMAND_MODE_READ: u32 = 1 << 24;
pub const GPMI_CTRL0_WORD_LENGTH_8_BIT: u32 = 1 << 23;
/// The ADDRESS field (bits 19:17): 0 data, 1 CLE, 2 ALE.
pub const GPMI_CTRL0_ADDRESS_MASK: u32 = 0b111 << 17;
pub const GPMI_CTRL0_ADDRESS_NAND_CLE: u32 = 1 << 17;
/// With CLE: the first byte goes out with CLE, the others with ALE.
pub const GPMI_CTRL0_ADDRESS_INCREMENT: u32 = 1 << 16;

/// CTRL0 to send `count` bytes: a command (CLE), then its address (ALE).
/// This is the only way the driver sends a byte with CLE.
pub const fn gpmi_ctrl0_command(count: u32) -> u32 {
    GPMI_CTRL0_WORD_LENGTH_8_BIT
        | GPMI_CTRL0_ADDRESS_NAND_CLE
        | GPMI_CTRL0_ADDRESS_INCREMENT
        | count
}

/// CTRL0 to read `count` data bytes.
pub const fn gpmi_ctrl0_read(count: u32) -> u32 {
    GPMI_CTRL0_COMMAND_MODE_READ | GPMI_CTRL0_WORD_LENGTH_8_BIT | count
}

/// CTRL0 to send `count` data bytes (PROGRAM's page): WRITE mode, ADDRESS
/// = data.
pub const fn gpmi_ctrl0_write(count: u32) -> u32 {
    GPMI_CTRL0_WORD_LENGTH_8_BIT | count
}

const _: () = assert!(gpmi_ctrl0_command(6) == 0x0083_0006);
const _: () = assert!(gpmi_ctrl0_command(4) == 0x0083_0004);
const _: () = assert!(gpmi_ctrl0_read(2112) == 0x0180_0840);
const _: () = assert!(gpmi_ctrl0_write(2112) == 0x0080_0840);

/// Whether a CTRL0 value sends its bytes as data: neither CLE nor ALE.
const fn data_only(ctrl0: u32) -> bool {
    ctrl0 & (GPMI_CTRL0_ADDRESS_MASK | GPMI_CTRL0_ADDRESS_INCREMENT) == 0
}

// Only command steps send with CLE (`PLAN.md` rule 9): the chip has
// undocumented commands that lock it for good, and a data byte sent with
// CLE would be taken for a command. Which steps use which of these is
// decided in `transfer.rs`, whose tests check it.
const _: () = assert!(data_only(gpmi_ctrl0_read(2112)) && data_only(gpmi_ctrl0_read(1)));
const _: () = assert!(data_only(gpmi_ctrl0_write(2112)) && data_only(gpmi_ctrl0_write(1)));
const _: () = assert!(!data_only(gpmi_ctrl0_command(1)));

pub const GPMI_CTRL1_DECOUPLE_CS: u32 = 1 << 24;
pub const GPMI_CTRL1_WRN_DLY_SEL_MASK: u32 = 0b11 << 22;
pub const GPMI_CTRL1_BCH_MODE: u32 = 1 << 18;
/// Drives the NAND_WP_B pad: 0 holds WP# low, and the chip refuses to
/// program or erase; 1 raises it (Linux sets it to "disable write
/// protection").
pub const GPMI_CTRL1_DEV_RESET: u32 = 1 << 3;
/// R/B# high means ready.
pub const GPMI_CTRL1_ATA_IRQRDY_POLARITY: u32 = 1 << 2;
/// 1 would be ATA mode.
pub const GPMI_CTRL1_GPMI_MODE: u32 = 1 << 0;

/// CTRL1 for this driver: NAND mode, ready when R/B# is high, BCH mode (as
/// Linux and U-Boot set it; the ECC stays off), chip select from CTRL0
/// (DECOUPLE_CS), and DEV_RESET = 0, which holds WP# low: the chip stays
/// write protected, except during one erase or program (`Writable` in
/// `mod.rs`).
pub const GPMI_CTRL1_VALUE: u32 =
    GPMI_CTRL1_DECOUPLE_CS | GPMI_CTRL1_BCH_MODE | GPMI_CTRL1_ATA_IRQRDY_POLARITY;
/// The CTRL1 fields that must read back as written. The other bits are
/// status or unknown.
pub const GPMI_CTRL1_CHECKED: u32 = GPMI_CTRL1_DECOUPLE_CS
    | GPMI_CTRL1_WRN_DLY_SEL_MASK
    | GPMI_CTRL1_BCH_MODE
    | GPMI_CTRL1_DEV_RESET
    | GPMI_CTRL1_ATA_IRQRDY_POLARITY
    | GPMI_CTRL1_GPMI_MODE;

const _: () = assert!(GPMI_CTRL1_VALUE == 0x0104_0004);
const _: () = assert!(GPMI_CTRL1_VALUE & GPMI_CTRL1_DEV_RESET == 0);

/// TIMING0 in cycles of the 22 MHz bus clock (45 ns): address setup 1, data
/// hold 2, data setup 3, as Linux had it on the G2. The chip needs 12, 10
/// and 12 ns, and has its data out 20 ns after RE# falls (tREA). 0 would
/// mean the longest time, not none.
pub const GPMI_TIMING0_VALUE: u32 = 1 << 16 | 2 << 8 | 3;
pub const GPMI_TIMING0_MASK: u32 = 0x00FF_FFFF;
/// TIMING1: DEVICE_BUSY_TIMEOUT, 0x500 × 4096 bus cycles, about 238 ms (0
/// would time out at once). Only waits inside the GPMI use it, and this
/// driver waits on the CPU.
pub const GPMI_TIMING1_VALUE: u32 = 0x500 << 16;
pub const GPMI_TIMING1_MASK: u32 = 0xFFFF_0000;

const _: () = assert!(GPMI_TIMING0_VALUE == 0x0001_0203);
const _: () = assert!(GPMI_TIMING1_VALUE == 0x0500_0000);

/// The chip on chip select 0 is ready (R/B# high).
pub const GPMI_STAT_READY_BUSY_CS0: u32 = 1 << 24;

// BCH, the ECC engine: only reset, raw reads don't use it.

const BCH: usize = 0x0180_8000;
pub const BCH_CTRL: usize = BCH;
pub const BCH_VERSION: usize = BCH + 0x160;
