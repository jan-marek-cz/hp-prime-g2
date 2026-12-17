//! Python 3 with MicroPython: run a program given as text.
//!
//! ```ignore
//! let mut python = Python::new();
//! python.run("print('Hello, world!')", |text| console.push_str(text));
//! ```
//!
//! Only with the `python` feature, which needs clang to compile MicroPython:
//! `cargo run --release --example python --features python`.
//!
//! [`Python::run`] returns when the program has ended; other tasks wait
//! meanwhile. Each run starts from scratch, with nothing left from the last one.
//! Esc stops the program with `KeyboardInterrupt` instead of restarting the
//! calculator.
//!
//! Included: the language with integers of any size, floats, strings, lists,
//! dicts, sets, classes, exceptions and f-strings, and the modules `math` and
//! `gc`. MicroPython's configuration is `mpconfigport.h` next to this file.

use alloc::{boxed::Box, vec, vec::Vec};
use core::ffi::{c_char, c_void};
use core::ptr;

use embassy_time::{Duration, Instant};

use crate::{keypad, system};

mod libm_exports;

unsafe extern "C" {
    fn mp_embed_init(gc_heap: *mut c_void, gc_heap_size: usize, stack_top: *mut c_void);
    fn mp_embed_deinit();
    fn mp_embed_exec_str(source: *const c_char);
    fn mp_stack_set_limit(limit: usize);
    fn mp_sched_keyboard_interrupt();
}

/// The memory Python programs get by default.
pub const DEFAULT_HEAP: usize = 8 * 1024 * 1024;
/// How much of the 1 MiB stack Python may use.
const STACK_LIMIT: usize = 768 * 1024;

/// Where `print` goes while a program runs.
static mut OUTPUT: Option<*mut dyn FnMut(&str)> = None;
/// See `hp_prime_g2_python_poll`.
static mut POLL: Poll = Poll {
    last: None,
    esc_down: false,
};

struct Poll {
    /// When the keypad was looked at last.
    last: Option<Instant>,
    /// Whether Esc was down then.
    esc_down: bool,
}

/// The MicroPython interpreter.
pub struct Python {
    heap: Box<[u8]>,
}

impl Python {
    /// An interpreter with `DEFAULT_HEAP` bytes for Python's objects.
    pub fn new() -> Self {
        Self::with_heap(DEFAULT_HEAP)
    }

    /// An interpreter with `size` bytes for Python's objects, taken from the
    /// heap of the Rust program.
    pub fn with_heap(size: usize) -> Self {
        Self {
            heap: vec![0; size].into_boxed_slice(),
        }
    }

    /// Run a program. Whatever it prints, including the message of an
    /// exception that ends it, is passed to `output` piece by piece.
    pub fn run(&mut self, program: &str, mut output: impl FnMut(&str)) {
        let mut source: Vec<u8> = program.bytes().filter(|&byte| byte != 0).collect();
        source.push(0);

        // Esc is for KeyboardInterrupt now, see `hp_prime_g2_python_poll`.
        let esc_restarts = system::esc_restarts();
        system::set_esc_restarts(false);

        // Everything that Python allocates lies on the stack below this, or on
        // its heap.
        let stack_top = 0u8;
        let output: &mut dyn FnMut(&str) = &mut output;
        // Safety: `OUTPUT` is only used during this call, from this task.
        // Erasing the lifetime is fine because it is cleared before returning.
        unsafe {
            OUTPUT = Some(core::mem::transmute::<
                *mut dyn FnMut(&str),
                *mut dyn FnMut(&str),
            >(output));
            POLL = Poll {
                last: None,
                esc_down: false,
            };
            mp_embed_init(
                self.heap.as_mut_ptr().cast(),
                self.heap.len(),
                ptr::from_ref(&stack_top).cast_mut().cast(),
            );
            mp_stack_set_limit(STACK_LIMIT);
            mp_embed_exec_str(source.as_ptr().cast());
            mp_embed_deinit();
            OUTPUT = None;
        }

        // Only a new press of Esc restarts, not the one that stopped Python.
        system::set_esc_restarts(esc_restarts);
    }
}

impl Default for Python {
    fn default() -> Self {
        Self::new()
    }
}

/// MicroPython's output, with `\n` for line ends.
#[unsafe(no_mangle)]
extern "C" fn mp_hal_stdout_tx_strn_cooked(text: *const c_char, len: usize) {
    // Safety: MicroPython passes a valid buffer.
    let bytes = unsafe { core::slice::from_raw_parts(text.cast::<u8>(), len) };
    // Safety: set by `Python::run` for the duration of the program.
    let Some(output) = (unsafe { OUTPUT }) else {
        return;
    };
    for chunk in bytes.utf8_chunks() {
        // Safety: see above.
        unsafe { (*output)(chunk.valid()) };
        if !chunk.invalid().is_empty() {
            unsafe { (*output)("\u{FFFD}") };
        }
    }
}

/// Called by the interpreter every 1000 steps, see `mpconfigport.h`.
#[unsafe(no_mangle)]
extern "C" fn hp_prime_g2_python_poll() {
    system::feed_watchdog();
    // Look at the keypad at most every 10 ms. Esc has to be down for two looks
    // in a row, because contacts bounce.
    let now = Instant::now();
    let poll = &raw mut POLL;
    // Safety: only used from the task that runs Python, never at the same time.
    let poll = unsafe { &mut *poll };
    if poll
        .last
        .is_some_and(|last| now - last < Duration::from_millis(10))
    {
        return;
    }
    poll.last = Some(now);
    let esc_down = keypad::esc_down();
    if esc_down && poll.esc_down {
        // Safety: MicroPython is running, this only sets a flag in it.
        unsafe { mp_sched_keyboard_interrupt() };
        poll.esc_down = false;
    } else {
        poll.esc_down = esc_down;
    }
}

/// `micropython.kbd_intr()`: which character stops the program. Here it is
/// always the Esc key, so that a program can never take away the only way to
/// stop it.
#[unsafe(no_mangle)]
extern "C" fn mp_hal_set_interrupt_char(_char: core::ffi::c_int) {}
