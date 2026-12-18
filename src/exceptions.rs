//! A read, write or jump the memory map doesn't allow (an address that is not
//! mapped, say) shows a panic with the addresses, instead of hanging until the
//! watchdog restarts the calculator.

use core::arch::asm;

use aarch32_rt::exception;

// The handlers' argument, the address of the instruction, has to be called
// `addr`: the attribute inlines the body into a function with that parameter.

/// Fault status (DFSR, IFSR) and address (DFAR, IFAR) of the last abort.
fn fault(data: bool) -> (u32, u32) {
    let (status, address): (u32, u32);
    // Safety: reading the fault registers has no side effects.
    unsafe {
        if data {
            asm!("mrc p15, 0, {}, c5, c0, 0", "mrc p15, 0, {}, c6, c0, 0",
                 out(reg) status, out(reg) address, options(nomem, nostack));
        } else {
            asm!("mrc p15, 0, {}, c5, c0, 1", "mrc p15, 0, {}, c6, c0, 2",
                 out(reg) status, out(reg) address, options(nomem, nostack));
        }
    }
    (status, address)
}

#[exception(DataAbort)]
fn data_abort(addr: usize) -> ! {
    let (status, address) = fault(true);
    panic!(
        "data abort: the instruction at {addr:#010x} accessed {address:#010x} (DFSR {status:#x})"
    );
}

#[exception(PrefetchAbort)]
fn prefetch_abort(addr: usize) -> ! {
    let (status, address) = fault(false);
    panic!("prefetch abort at {addr:#010x}, address {address:#010x} (IFSR {status:#x})");
}

#[exception(Undefined)]
fn undefined(addr: usize) -> ! {
    panic!("undefined instruction at {addr:#010x}");
}
