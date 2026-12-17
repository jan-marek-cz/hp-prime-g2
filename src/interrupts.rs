//! Minimal driver for the GICv2 interrupt controller.

use crate::mmio::{GICC, GICD, read, write};
use crate::time;

/// GPT1 is shared peripheral interrupt 55; those start at ID 32.
const GPT1_IRQ: u32 = 32 + 55;

/// Enable the interrupts used by this example.
pub fn init() {
    write(GICD, 0); // CTLR: off while configuring
    for i in 0..5 {
        write(GICD + 0x180 + i * 4, 0xFFFF_FFFF); // ICENABLER: disable everything
    }
    enable(GPT1_IRQ);
    write(GICD, 1);

    write(GICC + 0x04, 0xFF); // PMR: accept all priorities
    write(GICC, 1); // CTLR
    unsafe { aarch32_cpu::interrupt::enable() };
}

fn enable(irq: u32) {
    let irq = irq as usize;
    // The priority and target registers have one byte per interrupt.
    unsafe {
        ((GICD + 0x400 + irq) as *mut u8).write_volatile(0x80); // IPRIORITYR
        ((GICD + 0x800 + irq) as *mut u8).write_volatile(0x01); // ITARGETSR: CPU 0
    }
    write(GICD + 0x100 + irq / 32 * 4, 1 << (irq % 32)); // ISENABLER
}

#[aarch32_rt::irq]
fn irq_handler() {
    let acknowledge = read(GICC + 0x0C); // IAR
    match acknowledge & 0x3FF {
        GPT1_IRQ => time::on_interrupt(),
        1020..=1023 => return, // spurious
        irq => panic!("unexpected interrupt {irq}"),
    }
    write(GICC + 0x10, acknowledge); // EOIR
}
