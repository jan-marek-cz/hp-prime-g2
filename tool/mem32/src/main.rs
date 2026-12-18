//! `mem32 ADDRESS [VALUE]`: read a 32-bit register, or write it and read it
//! back, and print the value as `0x12345678`. Like busybox's `devmem`, which
//! the helper Linux doesn't have. Numbers are hexadecimal with `0x`, or decimal.
//!
//! `prime` sends this program to the helper Linux, see `tool/src/uuu.rs`. It
//! runs without a C library: Linux starts it at `_start`, and it talks to the
//! kernel with system calls.

#![no_std]
#![no_main]

use core::arch::{asm, naked_asm};
use core::ptr;

// System calls of 32-bit ARM Linux (EABI).
const EXIT: u32 = 1;
const WRITE: u32 = 4;
const OPEN: u32 = 5;
const MMAP2: u32 = 192;

const O_RDWR: u32 = 2;
/// The page is mapped uncached, as a register needs.
const O_SYNC: u32 = 0o4010000;
const PROT_READ_WRITE: u32 = 1 | 2;
const MAP_SHARED: u32 = 1;
const PAGE: u32 = 4096;

/// Linux starts here, with the number of arguments and pointers to them on the
/// stack.
#[unsafe(naked)]
#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    naked_asm!("mov r0, sp", "bl {main}", main = sym main)
}

extern "C" fn main(stack: *const usize) -> ! {
    // Safety: the stack holds argc, then argc pointers to C strings.
    let argument = |n: usize| unsafe { c_string(*stack.add(1 + n) as *const u8) };
    let argc = unsafe { *stack };
    let result = match argc {
        2 => run(argument(1), None),
        3 => run(argument(1), Some(argument(2))),
        _ => Err("usage: mem32 ADDRESS [VALUE]"),
    };
    match result {
        Ok(value) => {
            let mut line = *b"0x00000000\n";
            for (i, digit) in line[2..10].iter_mut().enumerate() {
                *digit = b"0123456789abcdef"[(value >> (28 - 4 * i) & 0xF) as usize];
            }
            write(1, &line);
            exit(0)
        }
        Err(message) => {
            write(2, b"mem32: ");
            write(2, message.as_bytes());
            write(2, b"\n");
            exit(1)
        }
    }
}

fn run(address: &[u8], value: Option<&[u8]>) -> Result<u32, &'static str> {
    let address = number(address).ok_or("not a number")?;
    if address % 4 != 0 {
        return Err("the address is not a multiple of 4");
    }
    let value = match value {
        Some(text) => Some(number(text).ok_or("not a number")?),
        None => None,
    };
    let fd = syscall(
        OPEN,
        [c"/dev/mem".as_ptr() as u32, O_RDWR | O_SYNC, 0, 0, 0, 0],
    );
    if failed(fd) {
        return Err("can't open /dev/mem");
    }
    let page = address & !(PAGE - 1);
    // mmap2 counts the offset in pages.
    let mapped = syscall(
        MMAP2,
        [0, PAGE, PROT_READ_WRITE, MAP_SHARED, fd, page / PAGE],
    );
    if failed(mapped) {
        return Err("can't map the register");
    }
    let register = (mapped + (address - page)) as *mut u32;
    // Safety: a page of registers, mapped just now.
    unsafe {
        if let Some(value) = value {
            ptr::write_volatile(register, value);
        }
        Ok(ptr::read_volatile(register))
    }
}

/// `0x...` in hexadecimal, otherwise decimal.
fn number(text: &[u8]) -> Option<u32> {
    let (digits, radix) = match text {
        [b'0', b'x' | b'X', rest @ ..] => (rest, 16),
        _ => (text, 10),
    };
    if digits.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for &c in digits {
        let digit = (c as char).to_digit(radix)?;
        value = value.checked_mul(radix)?.checked_add(digit)?;
    }
    Some(value)
}

/// The bytes of a C string, without the 0 at the end.
///
/// # Safety
/// `start` points to a string that ends with 0.
unsafe fn c_string<'a>(start: *const u8) -> &'a [u8] {
    let mut length = 0;
    while unsafe { *start.add(length) } != 0 {
        length += 1;
    }
    unsafe { core::slice::from_raw_parts(start, length) }
}

/// Linux returns errors as -1 to -4095.
fn failed(result: u32) -> bool {
    result > u32::MAX - 4095
}

fn write(fd: u32, bytes: &[u8]) {
    syscall(
        WRITE,
        [fd, bytes.as_ptr() as u32, bytes.len() as u32, 0, 0, 0],
    );
}

fn exit(code: u32) -> ! {
    syscall(EXIT, [code, 0, 0, 0, 0, 0]);
    loop {
        core::hint::spin_loop();
    }
}

fn syscall(number: u32, a: [u32; 6]) -> u32 {
    let result;
    // Safety: the kernel only reads the arguments it needs for `number`.
    unsafe {
        asm!(
            "svc 0",
            in("r7") number,
            inlateout("r0") a[0] => result,
            in("r1") a[1],
            in("r2") a[2],
            in("r3") a[3],
            in("r4") a[4],
            in("r5") a[5],
            options(nostack),
        );
    }
    result
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    exit(2)
}
