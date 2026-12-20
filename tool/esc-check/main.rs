//! The Esc check for HP's boot program: Esc held while it starts leads to
//! recovery mode, as with every program made with this framework.
//!
//! This is the first thing that runs, before HP's program. `prime` puts it
//! into unused space of that program (`tool/src/esc.rs`) and changes its
//! header, so that the boot ROM starts this code and not HP's first
//! instruction. It looks at the Esc key:
//!
//! - **Not held**: it puts back every register it changed, and jumps to HP's
//!   first instruction. HP's program starts as always, about a millisecond
//!   later.
//! - **Held**: it flashes the green LED, then restarts the calculator into
//!   recovery mode, the way `restart_into_recovery` in `src/system.rs` does
//!   it.
//!
//! It uses no memory, not even a stack, only the processor's registers r0 to
//! r12. HP's program reads none of them before it has set them itself.
//!
//! `build.sh` makes `esc-check.img` from this file: the bare instructions,
//! which `prime` carries.

#![no_std]
#![no_main]

use core::arch::global_asm;
use core::panic::PanicInfo;

/// Where HP's program starts by itself. `prime` checks that this is so.
const HP_START: u32 = 0x8000_2000;

const IOMUXC: u32 = 0x020E_0000;
const GPIO1: u32 = 0x0209_C000;
const GPIO2: u32 = 0x020A_0000;
const WDOG1: u32 = 0x020B_C000;
const WDOG2: u32 = 0x020C_0000;
const WDOG3: u32 = 0x021E_4000;
const SRC: u32 = 0x020D_8000;

// Esc is where row 4 and column 6 of the keypad cross (`src/keypad.rs`): pins
// 8 and 13 of GPIO2.
const ROW: u32 = 1 << 8;
const COLUMN: u32 = 1 << 13;

/// How often the row has to follow the column before Esc counts as held.
const ROUNDS: u32 = 4;
/// Reads of a GPIO register, each about 0.1 microseconds: about 1 ms for the
/// row to settle, where the framework waits 10 microseconds. Nothing here
/// uses a timer, as none runs yet.
const SETTLE: u32 = 8192;
/// The same, for how long the LED is on: about half a second.
const FLASH: u32 = 4 << 20;

global_asm!(
    r#"
    .arm
    .section .text._start, "ax"
    .global _start

    // Waits: so many reads of a GPIO register, at r1. Changes r9 and r10.
    .macro  wait count
    ldr     r10, =\count
1:  ldr     r9, [r1, #0x08]             // PSR
    subs    r10, r10, #1
    bne     1b
    .endm

_start:
    // No interrupts, as in HP's first instruction.
    mrs     r12, cpsr
    cpsid   i

    // Everything that the check changes, as it is now.
    ldr     r0, ={IOMUXC}
    ldr     r1, ={GPIO2}
    ldr     r2, [r0, #0x0E4]            // the row's pad: its function
    ldr     r3, [r0, #0x370]            //   and its electrical settings
    ldr     r4, [r0, #0x0F8]            // the column's pad
    ldr     r5, [r0, #0x384]
    ldr     r6, [r1, #0x00]             // DR: the levels of the outputs
    ldr     r7, [r1, #0x04]             // GDIR: which pins are outputs

    // As in src/keypad.rs: the row an input with a pull-up, the column an
    // output. It starts high, and is an output only when the level is set.
    orr     r9, r6, #{COLUMN}
    str     r9, [r1, #0x00]
    bic     r9, r7, #{ROW}
    orr     r9, r9, #{COLUMN}
    str     r9, [r1, #0x04]
    ldr     r9, =0x1B010
    str     r9, [r0, #0x370]
    ldr     r9, =0x110B0
    str     r9, [r0, #0x384]
    mov     r9, #5                      // GPIO
    str     r9, [r0, #0x0E4]
    str     r9, [r0, #0x0F8]

    // Esc connects the row and the column. Only then does the row follow the
    // column, high and low: any other level ends the check, and HP's program
    // starts.
    mov     r8, #{ROUNDS}
2:  orr     r9, r6, #{COLUMN}
    str     r9, [r1, #0x00]             // the column high
    wait    {SETTLE}
    ldr     r9, [r1, #0x08]
    tst     r9, #{ROW}
    beq     3f
    bic     r9, r6, #{COLUMN}
    str     r9, [r1, #0x00]             // the column low
    wait    {SETTLE}
    ldr     r9, [r1, #0x08]
    tst     r9, #{ROW}
    bne     3f
    subs    r8, r8, #1
    bne     2b
    b       4f

    // Esc is not held: everything as it was, and on to HP's program.
3:  str     r7, [r1, #0x04]
    str     r6, [r1, #0x00]
    str     r2, [r0, #0x0E4]
    str     r3, [r0, #0x370]
    str     r4, [r0, #0x0F8]
    str     r5, [r0, #0x384]
    dsb
    msr     cpsr_c, r12
    ldr     pc, ={HP_START}

    // Esc is held. The green LED on (src/leds.rs): pin 2 of GPIO1, low.
4:  ldr     r1, ={GPIO1}
    ldr     r9, [r1, #0x00]
    bic     r9, r9, #1 << 2
    str     r9, [r1, #0x00]
    ldr     r9, [r1, #0x04]
    orr     r9, r9, #1 << 2
    str     r9, [r1, #0x04]
    ldr     r9, =0x17059
    str     r9, [r0, #0x2F0]
    mov     r9, #5
    str     r9, [r0, #0x064]
    wait    {FLASH}

    // Restart into recovery mode, as src/system.rs does, with the same values
    // in the same order. First `init`: the watchdogs don't pull their reset
    // output, the restart is a cold one, and the watchdog runs (5 seconds).
    ldr     r1, ={WDOG1}
    ldr     r2, ={WDOG2}
    ldr     r3, ={WDOG3}
    ldr     r0, ={SRC}
    mov     r9, #0
    strh    r9, [r1, #0x08]             // WMCR
    strh    r9, [r2, #0x08]
    strh    r9, [r3, #0x08]
    ldr     r9, [r0, #0x00]             // SCR: warm reset enable
    bic     r9, r9, #1
    str     r9, [r0, #0x00]
    ldr     r9, =0x0934                 // WCR
    strh    r9, [r1, #0x00]
    ldr     r9, =0x5555                 // WSR
    strh    r9, [r1, #0x02]
    ldr     r9, =0xAAAA
    strh    r9, [r1, #0x02]
    // Then `restart_into_recovery`: boot from an SD card. There is none, and
    // the boot ROM falls back to recovery mode.
    ldr     r9, =0x2040                 // GPR9
    str     r9, [r0, #0x40]
    ldr     r9, [r0, #0x44]             // GPR10: use GPR9
    orr     r9, r9, #1 << 28
    str     r9, [r0, #0x44]
    dsb
    // Three times, because of the chip erratum ERR004346.
    ldr     r9, =0x0924                 // WCR: software reset
    strh    r9, [r1, #0x00]
    strh    r9, [r1, #0x00]
    strh    r9, [r1, #0x00]
    // Should that fail, the watchdog runs out: nobody feeds it.
5:  b       5b

    .ltorg
    .asciz  "hp-prime-g2: Esc check 1"
    .balign 4, 0
    "#,
    IOMUXC = const IOMUXC,
    GPIO1 = const GPIO1,
    GPIO2 = const GPIO2,
    WDOG1 = const WDOG1,
    WDOG2 = const WDOG2,
    WDOG3 = const WDOG3,
    SRC = const SRC,
    HP_START = const HP_START,
    ROW = const ROW,
    COLUMN = const COLUMN,
    ROUNDS = const ROUNDS,
    SETTLE = const SETTLE,
    FLASH = const FLASH,
);

#[panic_handler]
fn panic(_: &PanicInfo) -> ! {
    loop {}
}
