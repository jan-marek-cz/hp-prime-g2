//! The heap for `alloc`: `Vec`, `String`, `Box` and so on.

use core::mem::MaybeUninit;

use embedded_alloc::LlffHeap;

/// 64 MiB of the 256 MiB of RAM.
pub const SIZE: usize = 64 * 1024 * 1024;

#[global_allocator]
static HEAP: LlffHeap = LlffHeap::empty();

/// In `.uninit`, so that the startup code does not spend time zeroing it.
#[unsafe(link_section = ".uninit.heap")]
static mut MEMORY: [MaybeUninit<u8>; SIZE] = [MaybeUninit::uninit(); SIZE];

pub fn init() {
    // Safety: called once, before the first allocation.
    unsafe { HEAP.init(&raw mut MEMORY as usize, SIZE) }
}
