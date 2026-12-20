//! Flat (virtual = physical) memory map with caches enabled.
//!
//! This is not only about speed: the atomics used by Embassy compile to
//! LDREX/STREX, which are only guaranteed to work on *normal* memory. With the
//! MMU off, the Cortex-A7 treats all data as strongly-ordered memory.

use core::arch::asm;
use core::cell::UnsafeCell;

// Short-descriptor 1 MiB sections, full access, domain 0.
const SECTION: u32 = 0b10 | (0b11 << 10);
const EXECUTE_NEVER: u32 = 1 << 4;
/// Device memory (TEX=0 C=0 B=1)
const DEVICE: u32 = SECTION | EXECUTE_NEVER | (1 << 2);
/// Normal memory, write-back write-allocate (TEX=1 C=1 B=1)
const CACHED: u32 = SECTION | (1 << 12) | (1 << 3) | (1 << 2);
/// Normal memory, not cacheable (TEX=1 C=0 B=0)
const UNCACHED: u32 = SECTION | EXECUTE_NEVER | (1 << 12);

#[repr(C, align(16384))]
struct Table(UnsafeCell<[u32; 4096]>);
unsafe impl Sync for Table {}

static TABLE: Table = Table(UnsafeCell::new([0; 4096]));

/// Build the translation table and switch on the MMU and the caches.
///
/// Everything that is not mapped, including address 0, causes an abort.
///
/// # Safety
/// Must be called once, before anything else, with the MMU and caches off.
pub unsafe fn enable(framebuffer: usize) {
    let table = TABLE.0.get().cast::<u32>();
    let map = |first_mib: usize, count: usize, attributes: u32| {
        for mib in first_mib..first_mib + count {
            unsafe {
                table
                    .add(mib)
                    .write_volatile((mib as u32) << 20 | attributes)
            };
        }
    };
    map(0x00A, 1, DEVICE); // interrupt controller
    map(0x018, 1, DEVICE); // NAND: its DMA (APBH), controller (GPMI) and ECC (BCH)
    map(0x020, 3, DEVICE); // peripherals (AIPS 1-3)
    map(0x800, 256, CACHED); // DDR
    map(framebuffer >> 20, 1, UNCACHED);

    unsafe {
        // Drop whatever the boot ROM left in the caches. Cortex-A7 in the
        // i.MX6ULL: L1 is 4 ways x 128 sets, L2 is 8 ways x 256 sets.
        invalidate_data_cache(0, 4, 30, 128);
        invalidate_data_cache(1, 8, 29, 256);

        asm!(
            "dsb",
            "mcr p15, 0, {zero}, c7, c5, 0",    // ICIALLU: instruction cache
            "mcr p15, 0, {zero}, c7, c5, 6",    // BPIALL: branch predictor
            "mcr p15, 0, {zero}, c8, c7, 0",    // TLBIALL
            "mrc p15, 0, {tmp}, c1, c0, 1",     // ACTLR.SMP: without it the A7
            "orr {tmp}, {tmp}, #(1 << 6)",      // does not use its data cache
            "mcr p15, 0, {tmp}, c1, c0, 1",
            "mcr p15, 0, {zero}, c2, c0, 2",    // TTBCR: only use TTBR0
            "mcr p15, 0, {table}, c2, c0, 0",   // TTBR0
            "mcr p15, 0, {client}, c3, c0, 0",  // DACR: domain 0 checks permissions
            "dsb",
            "isb",
            "mrc p15, 0, {tmp}, c1, c0, 0",     // SCTLR
            "bic {tmp}, {tmp}, #(3 << 28)",     // no TEX remap, no access flag
            "orr {tmp}, {tmp}, #(3 << 11)",     // instruction cache, branch predictor
            "orr {tmp}, {tmp}, #(1 << 2 | 1)",  // data cache, MMU
            "mcr p15, 0, {tmp}, c1, c0, 0",
            "isb",
            zero = in(reg) 0,
            table = in(reg) table,
            client = in(reg) 1,
            tmp = out(reg) _,
            options(nostack),
        );
    }
}

/// Fill the `.dma` section with zeros. It is not part of the image (like the
/// framebuffer), so it holds whatever was in the RAM before.
///
/// # Safety
/// Must be called once, before anything uses `.dma`.
pub unsafe fn clear_dma() {
    unsafe extern "C" {
        static mut __sdma: u8;
        static mut __edma: u8;
    }
    let start = &raw mut __sdma;
    let end = &raw mut __edma;
    unsafe { core::ptr::write_bytes(start, 0, end as usize - start as usize) };
}

/// Invalidate one cache level by set/way. Both levels have 64-byte lines.
unsafe fn invalidate_data_cache(level: u32, ways: u32, way_shift: u32, sets: u32) {
    for way in 0..ways {
        for set in 0..sets {
            let line = (way << way_shift) | (set << 6) | (level << 1);
            unsafe { asm!("mcr p15, 0, {}, c7, c6, 2", in(reg) line, options(nostack)) }; // DCISW
        }
    }
}
