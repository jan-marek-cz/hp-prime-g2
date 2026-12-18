//! Addresses and bits of the USB OTG1 controller (a ChipIdea core), its PHY
//! (USBPHY1), the glue next to it (USBNC) and the analog part of the CCM.
//! From the i.MX6ULL device tree and the Linux, U-Boot, TamaGo and Lefony OS
//! sources, see the research report usb.md, section 3. Registers of the PHY
//! and of the analog part have SET and CLR copies at +4 and +8, for
//! `regs::set` and `regs::clear`.

// The controller, OTG1.
const USB: usize = 0x0218_4000;
pub const SBUSCFG: usize = USB + 0x090;
pub const USBCMD: usize = USB + 0x140;
pub const USBSTS: usize = USB + 0x144;
pub const USBINTR: usize = USB + 0x148;
pub const DEVICEADDR: usize = USB + 0x154;
pub const ENDPTLISTADDR: usize = USB + 0x158;
pub const BURSTSIZE: usize = USB + 0x160;
pub const PORTSC1: usize = USB + 0x184;
pub const OTGSC: usize = USB + 0x1A4;
pub const USBMODE: usize = USB + 0x1A8;
pub const ENDPTSETUPSTAT: usize = USB + 0x1AC;
pub const ENDPTPRIME: usize = USB + 0x1B0;
pub const ENDPTFLUSH: usize = USB + 0x1B4;
pub const ENDPTSTAT: usize = USB + 0x1B8;
pub const ENDPTCOMPLETE: usize = USB + 0x1BC;
pub const ENDPTCTRL0: usize = USB + 0x1C0;
pub const ENDPTCTRL1: usize = USB + 0x1C4;

// USBCMD: run (attached), controller reset, setup tripwire, interrupt
// threshold. Always changed with read-modify-write.
pub const RS: u32 = 1 << 0;
pub const RST: u32 = 1 << 1;
pub const SUTW: u32 = 1 << 13;
pub const ITC: u32 = 0xFF << 16;

// USBSTS, write 1 to clear: a transfer ended, a transfer failed, the port
// is enabled (the speed is known, also after a resume), bus reset, suspend.
// USBINTR has the enables at the same places.
pub const UI: u32 = 1 << 0;
pub const UEI: u32 = 1 << 1;
pub const PCI: u32 = 1 << 2;
pub const URI: u32 = 1 << 6;
pub const SLI: u32 = 1 << 8;
/// The USBSTS bits the driver polls, also enabled in USBINTR. As in EHCI they
/// should be set without (U-Boot's ci_udc polls them with USBINTR at 0), but
/// nothing proves that for this chip, and Lefony OS polled them with these
/// enables on a real G2. The interrupt goes nowhere: the framework leaves it
/// (GIC ID 75) disabled at the GIC.
pub const POLLED: u32 = UI | UEI | PCI | URI | SLI;

// DEVICEADDR: the address in bits 31:25. With USBADRA the controller only
// takes it after the status stage of SET_ADDRESS, as USB wants.
pub const USBADR_SHIFT: u32 = 25;
pub const USBADRA: u32 = 1 << 24;

// PORTSC1
/// Write 1 to clear: connect, enable and over-current changes. A
/// read-modify-write must leave them out.
pub const PORT_CHANGES: u32 = 1 << 1 | 1 << 3 | 1 << 5;
/// The PHY clock off. Must stay 0.
pub const PHCD: u32 = 1 << 23;
/// Force full speed. 0: high speed is allowed.
pub const PFSC: u32 = 1 << 24;
/// 0: 8-bit UTMI.
pub const PTW: u32 = 1 << 28;
/// Transceiver: 0 is UTMI, the internal PHY.
pub const PTS: u32 = 3 << 30;
/// The speed after the bus reset: 0 full, 1 low, 2 high.
pub const PSPD: u32 = 3 << 26;
pub const PSPD_HIGH: u32 = 2 << 26;

// OTGSC
/// B-session valid: VBUS is there, says the controller.
pub const BSV: u32 = 1 << 11;
/// Clears the OTG status bits; OTG interrupts, OT and IDPU off. What Lefony
/// OS wrote on a real G2.
pub const OTGSC_START: u32 = 0x007F_0000;

// USBMODE. The controller mode can be chosen once after each controller
// reset.
pub const CM: u32 = 3;
pub const CM_DEVICE: u32 = 2;
/// Setup lockout off, which the setup tripwire needs.
pub const SLOM: u32 = 1 << 3;
/// Streaming off: erratum ERR007881, which mainline Linux works around on
/// the 6UL this way.
pub const SDIS: u32 = 1 << 4;

// SBUSCFG and BURSTSIZE: AHB bursts as BURSTSIZE says (AHBBRST = 0), 16 words
// each way, like the device tree's ahb-burst-config and *-burst-size-dword.
pub const AHBBRST: u32 = 7;
pub const BURSTS: u32 = 16 << 8 | 16;

// ENDPTCTRLn: stall, data toggle reset, enable; OUT (RX) in the low half,
// IN (TX) in the high half.
pub const RXS: u32 = 1 << 0;
pub const RXR: u32 = 1 << 6;
pub const RXE: u32 = 1 << 7;
pub const TXS: u32 = 1 << 16;
pub const TXR: u32 = 1 << 22;
pub const TXE: u32 = 1 << 23;
/// Both directions of type bulk, and not enabled.
pub const BULK: u32 = 2 << 2 | 2 << 18;

// Endpoint bits of ENDPTSETUPSTAT, ENDPTPRIME, ENDPTFLUSH, ENDPTSTAT and
// ENDPTCOMPLETE: OUT endpoints in the low half, IN endpoints in the high.
pub const EP0_OUT: u32 = 1 << 0;
pub const EP0_IN: u32 = 1 << 16;
pub const EP1_OUT: u32 = 1 << 1;
pub const EP1_IN: u32 = 1 << 17;
/// Every endpoint, as Linux, TamaGo and Lefony OS write it.
pub const ALL_ENDPOINTS: u32 = u32::MAX;

// USBNC: the glue around the controller.
const USBNC: usize = 0x0218_4800;
pub const USBNC_CTRL: usize = USBNC;
pub const USBNC_PHY_CTRL0: usize = USBNC + 0x18;
/// USBNC_CTRL: the SoC's non-burst setting (Linux sets it on every i.MX6).
pub const NON_BURST: u32 = 1 << 1;
/// USBNC_CTRL: the wakeup interrupt and the ID, VBUS and D+/D- wakeups.
pub const WAKEUPS: u32 = 1 << 10 | 1 << 16 | 1 << 17 | 1 << 29;
/// USBNC_PHY_CTRL0: which signal is VBUS for wakeups, here B-session valid.
pub const VBUS_WAKEUP: u32 = 3 << 8;
pub const VBUS_WAKEUP_BVALID: u32 = 2 << 8;

// USBPHY1
const PHY: usize = 0x020C_9000;
pub const PHY_PWD: usize = PHY;
pub const PHY_TX: usize = PHY + 0x10;
pub const PHY_CTRL: usize = PHY + 0x30;
pub const SFTRST: u32 = 1 << 31;
pub const CLKGATE: u32 = 1 << 30;
/// PHY_CTRL while running, as Linux and Lefony OS set it: the automatic
/// clock and power bits for resume (26, 25, 20, 19, 18) and UTMI levels 2
/// and 3 (15, 14), which full speed needs.
pub const PHY_RUN: u32 = 0x061C_C000;
/// PHY_CTRL bits Linux clears before powering the PHY down: the automatic
/// ones and the wakeups (26, 25, 23 to 18).
pub const PHY_WAKE: u32 = 0x06FC_0000;
/// PHY_TX D_CAL: 5, from the device tree's fsl,tx-d-cal = 106 (percent).
pub const D_CAL: u32 = 0xF;
pub const D_CAL_PRIME: u32 = 5;

// CCM
pub const CCGR6: usize = 0x020C_4080;
/// CCGR6: the controller's clock (usboh3).
pub const USBOH3: u32 = 3;

// The analog part of the CCM.
const ANATOP: usize = 0x020C_8000;
/// PLL3. It also clocks the LCD (PFD1): never power it down or change it.
pub const PLL_USB1: usize = ANATOP + 0x10;
pub const LOCK: u32 = 1 << 31;
pub const BYPASS: u32 = 1 << 16;
pub const ENABLE: u32 = 1 << 13;
pub const POWER: u32 = 1 << 12;
/// The PLL's clock for the USB PHY.
pub const EN_USB_CLKS: u32 = 1 << 6;
/// The PHY's 3.0 V regulator.
pub const REG_3P0: usize = ANATOP + 0x120;
pub const ENABLE_LINREG: u32 = 1 << 0;
/// The charger detector, which spoils D+ when it is on (U-Boot, Linux).
pub const CHRG_DETECT: usize = ANATOP + 0x1B0;
pub const EN_B: u32 = 1 << 20;
pub const CHK_CHRG_B: u32 = 1 << 19;
/// VBUS above the valid threshold, from the analog comparator.
pub const VBUS_DET_STAT: usize = ANATOP + 0x1C0;
pub const VBUS_VALID: u32 = 1 << 3;
/// Test bits that Linux uses to force D+ and D- into a disconnect.
pub const LOOPBACK: usize = ANATOP + 0x1E0;
pub const UTMI_DIG_TST1: u32 = 1 << 2;
pub const TSTI_TX_EN: u32 = 1 << 5;
