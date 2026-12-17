//! Everything that happens before `main`: the header for the i.MX6ULL boot ROM
//! and the very first instructions.
//!
//! The boot ROM reads the IVT, executes the DCD (a list of register writes that
//! brings up the DDR3 memory), and then jumps to `_start`. No U-Boot is needed.

use core::ptr::{addr_of, null};

unsafe extern "C" {
    fn _start();
    static __image_start: u8;
    static __image_size: u8;
}

/// Image Vector Table, see "Program image" in the i.MX6ULL reference manual.
#[repr(C)]
struct Ivt {
    header: [u8; 4],
    entry: unsafe extern "C" fn(),
    reserved1: u32,
    dcd: *const Dcd,
    boot_data: *const BootData,
    self_: *const Ivt,
    csf: *const u8,
    reserved2: u32,
}

#[repr(C)]
struct BootData {
    start: *const u8,
    /// The *address* of this linker symbol is the image size.
    size: *const u8,
    plugin: u32,
}

#[repr(C)]
struct Dcd {
    header: [u8; 4],
    write_command: [u8; 4],
    writes: [[u32; 2]; DDR_INIT.len()],
}

// Safety: constant data that is only read by the boot ROM.
unsafe impl Sync for Ivt {}
unsafe impl Sync for BootData {}

// `memory.x` names it, so that the linker always keeps it.
#[used]
#[unsafe(no_mangle)]
#[unsafe(link_section = ".imx_header.ivt")]
static HP_PRIME_G2_IVT: Ivt = Ivt {
    header: [0xD1, 0x00, 0x20, 0x40],
    entry: _start,
    reserved1: 0,
    dcd: addr_of!(DCD),
    boot_data: addr_of!(BOOT_DATA),
    self_: addr_of!(HP_PRIME_G2_IVT),
    csf: null(), // not signed
    reserved2: 0,
};

#[used]
#[unsafe(link_section = ".imx_header.boot_data")]
static BOOT_DATA: BootData = BootData {
    start: addr_of!(__image_start),
    size: addr_of!(__image_size),
    plugin: 0,
};

#[used]
#[unsafe(link_section = ".imx_header.dcd")]
static DCD: Dcd = {
    let command_len = (4 + size_of::<[[u32; 2]; DDR_INIT.len()]>()) as u16;
    let [cmd_hi, cmd_lo] = command_len.to_be_bytes();
    let [len_hi, len_lo] = (command_len + 4).to_be_bytes();

    // The DCD is big-endian.
    let mut writes = [[0; 2]; DDR_INIT.len()];
    let mut i = 0;
    while i < writes.len() {
        writes[i] = [DDR_INIT[i].0.to_be(), DDR_INIT[i].1.to_be()];
        i += 1;
    }

    Dcd {
        header: [0xD2, len_hi, len_lo, 0x40],
        write_command: [0xCC, cmd_hi, cmd_lo, 0x04], // 32-bit writes
        writes,
    }
};

/// Clock gates, DDR pads and DDR controller setup for the Prime's DDR3 chip.
/// Values from zephray's U-Boot port, `board/hp/mx6ull_prime/imximage.cfg`.
#[rustfmt::skip]
const DDR_INIT: [(u32, u32); 60] = [
    // CCM: ungate all peripheral clocks
    (0x020C_4068, 0xFFFF_FFFF), (0x020C_406C, 0xFFFF_FFFF), (0x020C_4070, 0xFFFF_FFFF),
    (0x020C_4074, 0xFFFF_FFFF), (0x020C_4078, 0xFFFF_FFFF), (0x020C_407C, 0xFFFF_FFFF),
    (0x020C_4080, 0xFFFF_FFFF),
    // IOMUXC: DDR pads
    (0x020E_04B4, 0x000C_0000), (0x020E_04AC, 0x0000_0000), (0x020E_027C, 0x0000_0030),
    (0x020E_0250, 0x0000_0030), (0x020E_024C, 0x0000_0030), (0x020E_0490, 0x0000_0030),
    (0x020E_0288, 0x000C_0030), (0x020E_0270, 0x0000_0000), (0x020E_0260, 0x0000_0030),
    (0x020E_0264, 0x0000_0030), (0x020E_04A0, 0x0000_0030), (0x020E_0494, 0x0002_0000),
    (0x020E_0280, 0x0000_0030), (0x020E_0284, 0x0000_0030), (0x020E_04B0, 0x0002_0000),
    (0x020E_0498, 0x0000_0030), (0x020E_04A4, 0x0000_0030), (0x020E_0244, 0x0000_0030),
    (0x020E_0248, 0x0000_0030),
    // MMDC: calibration, timing, DDR3 mode registers
    (0x021B_001C, 0x0000_8000), (0x021B_0800, 0xA139_0003), (0x021B_080C, 0x0015_0019),
    (0x021B_083C, 0x4155_0153), (0x021B_0848, 0x4040_3A3E), (0x021B_0850, 0x4040_2F2A),
    (0x021B_081C, 0x3333_3333), (0x021B_0820, 0x3333_3333), (0x021B_082C, 0xF333_3333),
    (0x021B_0830, 0xF333_3333), (0x021B_08C0, 0x0094_4009), (0x021B_08B8, 0x0000_0800),
    (0x021B_0004, 0x0002_002D), (0x021B_0008, 0x1B33_3030), (0x021B_000C, 0x3F43_54F3),
    (0x021B_0010, 0xB66D_0B63), (0x021B_0014, 0x01FF_00DB), (0x021B_0018, 0x0021_1740),
    (0x021B_001C, 0x0000_8000), (0x021B_002C, 0x0000_26D2), (0x021B_0030, 0x0043_1023),
    (0x021B_0040, 0x0000_0047), (0x021B_0000, 0x8318_0000), (0x021B_0890, 0x0040_0A38),
    (0x021B_001C, 0x0200_8032), (0x021B_001C, 0x0000_8033), (0x021B_001C, 0x0004_8031),
    (0x021B_001C, 0x1520_8030), (0x021B_001C, 0x0400_8040), (0x021B_0020, 0x0000_7800),
    (0x021B_0818, 0x0000_0227), (0x021B_0004, 0x0002_556D), (0x021B_0404, 0x0001_1006),
    (0x021B_001C, 0x0000_0000),
];

// The ROM may leave the MMU, caches or high vectors enabled. Get back to a known
// state and continue in aarch32-rt, which installs its vector table and sets up
// .bss, the stacks and the FPU.
core::arch::global_asm!(
    r#"
    .pushsection .text._start, "ax"
    .arm
    .global _start
    .type _start, %function
    .p2align 2
    _start:
        cpsid   aif, #0x13              // supervisor mode, all interrupts masked
        mrc     p15, 0, r0, c1, c0, 0   // SCTLR
        bic     r0, r0, #0x0007         // MMU, alignment check, data cache off
        bic     r0, r0, #0x3800         // branch predictor, instruction cache, high vectors off
        mcr     p15, 0, r0, c1, c0, 0
        isb
        b       _default_start
    .size _start, . - _start
    .popsection
    "#
);
