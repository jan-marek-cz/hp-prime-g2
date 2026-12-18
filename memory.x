/* HP Prime G2: 256 MiB of DDR3 at 0x8000_0000.
 *
 * The i.MX6ULL boot ROM expects the image header (IVT) 0x400 bytes after the
 * start of the image. The .imx file begins at the IVT.
 */
MEMORY {
    HEADER      (r)   : ORIGIN = 0x80000400, LENGTH = 0xC00
    DDR         (rwx) : ORIGIN = 0x80001000, LENGTH = 255M - 4K
    /* Its own 1 MiB MMU section, mapped uncached for DMA: the LCD's, and the
       `.dma` section below. */
    FRAMEBUFFER (rw)  : ORIGIN = 0x8FF00000, LENGTH = 1M
}

REGION_ALIAS("VECTORS", DDR);
REGION_ALIAS("CODE", DDR);
REGION_ALIAS("DATA", DDR);
REGION_ALIAS("STACKS", DDR);

/* Interrupt handlers run on the SYS stack, as does all normal code. */
PROVIDE(_sys_stack_size = 1M);

/* Parts of hp-prime-g2 that nothing calls. Without these lines the linker
 * would leave them out when the library is split into several object files. */
EXTERN(HP_PRIME_G2_IVT);
EXTERN(_irq_handler);

SECTIONS {
    .imx_header ORIGIN(HEADER) : {
        KEEP(*(.imx_header.ivt))
        KEEP(*(.imx_header.*))
    } > HEADER
} INSERT BEFORE .vector_table;

SECTIONS {
    .framebuffer (NOLOAD) : { *(.framebuffer) } > FRAMEBUFFER
    /* Buffers and descriptors that other DMA engines read and write (USB,
       NAND), in the same uncached MiB: `#[unsafe(link_section = ".dma")]`.
       Not part of the image; zeroed at the start (mmu::clear_dma), so a
       static here must start as all zeros. No atomics in here. */
    .dma (NOLOAD) : ALIGN(4096) {
        __sdma = .;
        *(.dma .dma.*)
        . = ALIGN(64);
        __edma = .;
    } > FRAMEBUFFER
} INSERT AFTER .uninit;

/* Used by the boot data in src/boot.rs. */
__image_start = ORIGIN(HEADER) - 0x400;
__image_size = LOADADDR(.data) + SIZEOF(.data) - __image_start;
