//! Channel 0 of the APBH DMA engine, which drives the GPMI. A chain is a list
//! of descriptors; each writes three GPMI registers (CTRL0, COMPARE,
//! ECCCTRL) and then moves bytes between memory and the NAND. The CPU starts
//! a chain and polls until it is done.

use core::cell::UnsafeCell;
use core::mem;

use embassy_time::Duration;

use super::registers::*;
use super::{Failure, Opcode, poll, wait_until};
use crate::regs::{clear, dmb, dsb, read, set, write};

/// One descriptor of a chain.
pub enum Step<'a> {
    /// Sends `Opcode` with CLE, then the address bytes with ALE.
    Command(Opcode, &'a [u8]),
    /// Reads `buf.len()` bytes from the chip into `buf`. It has to lie in the
    /// uncached `.dma` section ([`holds`]): the DMA goes past the cache.
    Read(&'a mut [u8]),
    /// Reads that many bytes into the driver's own buffer, see [`reply`].
    Reply(u16),
}

/// The longest chain: a command and its answer.
const STEPS: usize = 2;

/// What the DMA reads for one step.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Descriptor {
    /// The next descriptor, if `command` has CHAIN.
    next: u32,
    /// See `dma_command`.
    command: u32,
    /// Where the bytes come from or go to.
    buffer: u32,
    /// For GPMI CTRL0, COMPARE and ECCCTRL; ECCCTRL = 0 keeps the ECC off.
    pio: [u32; PIO_WORDS],
}

/// A cache line of its own, as the reference drivers align DMA buffers.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Line([u8; 64]);

#[repr(C)]
struct Memory {
    descriptors: [Descriptor; STEPS],
    /// The bytes of each command step. Each step needs its own: the DMA
    /// reads them only when it gets there.
    commands: [Line; STEPS],
    /// The answers to READ ID and READ STATUS.
    reply: Line,
}

struct Shared(UnsafeCell<Memory>);

// Safety: only the one `Nand` uses it (`Nand::init` makes sure there is only
// one), from one task.
unsafe impl Sync for Shared {}

const EMPTY_DESCRIPTOR: Descriptor = Descriptor {
    next: 0,
    command: 0,
    buffer: 0,
    pio: [0; PIO_WORDS],
};
const EMPTY_LINE: Line = Line([0; 64]);

/// All zeros, as everything in `.dma` starts: the section is cleared at
/// startup, not loaded. Uncached, so the DMA and the CPU see the same bytes.
#[unsafe(link_section = ".dma")]
static MEMORY: Shared = Shared(UnsafeCell::new(Memory {
    descriptors: [EMPTY_DESCRIPTOR; STEPS],
    commands: [EMPTY_LINE; STEPS],
    reply: EMPTY_LINE,
}));

// The DMA takes physical addresses, which are the same as the CPU's (the MMU
// maps every address to itself).

fn descriptor(index: usize) -> *mut Descriptor {
    // Safety: only computes an address in MEMORY; nothing is accessed.
    unsafe { &raw mut (*MEMORY.0.get()).descriptors[index] }
}

fn command_line(index: usize) -> *mut Line {
    // Safety: as above.
    unsafe { &raw mut (*MEMORY.0.get()).commands[index] }
}

fn reply_line() -> *mut Line {
    // Safety: as above.
    unsafe { &raw mut (*MEMORY.0.get()).reply }
}

unsafe extern "C" {
    /// Start and end of the `.dma` section, from memory.x.
    static __sdma: u8;
    static __edma: u8;
}

/// Whether `length` bytes at `address` lie in the `.dma` section.
pub fn holds(address: usize, length: usize) -> bool {
    let start = &raw const __sdma as usize;
    let end = &raw const __edma as usize;
    address >= start && address.checked_add(length).is_some_and(|stop| stop <= end)
}

/// Sets the engine up after its soft reset.
pub fn configure() {
    set(
        APBH_CTRL0,
        APBH_CTRL0_AHB_BURST8_EN | APBH_CTRL0_APB_BURST_EN,
    );
    clear(APBH_CTRL0, APBH_CTRL0_CLKGATE_CHANNEL0);
    clear_flags();
    // The completion flag is polled. Its interrupt stays off at the interrupt
    // controller; Linux and U-Boot enable it here as well, and it isn't
    // known whether the flag is set without.
    set(APBH_CTRL1, APBH_CTRL1_CH0_CMDCMPLT_IRQ_EN);
}

fn clear_flags() {
    clear(APBH_CTRL1, APBH_CTRL1_CH0_CMDCMPLT_IRQ);
    clear(
        APBH_CTRL2,
        APBH_CTRL2_CH0_ERROR_IRQ | APBH_CTRL2_CH0_ERROR_STATUS,
    );
}

/// The channel's semaphore: 1 while a chain runs, 0 when it has ended.
fn semaphore() -> u32 {
    read(APBH_CH0_SEMA) >> APBH_SEMA_PHORE_SHIFT & APBH_SEMA_PHORE_MASK
}

/// Runs `steps` as one chain and waits until it has ended, at most
/// `timeout`, letting other tasks run meanwhile. After a failure the channel
/// may still be busy: the caller resets it ([`reset_channel`]) before it
/// lets go of the buffer of a [`Step::Read`].
pub async fn run(steps: &mut [Step<'_>], timeout: Duration) -> Result<(), Failure> {
    assert!((1..=STEPS).contains(&steps.len()));
    if semaphore() != 0 {
        return Err(Failure::NotIdle);
    }
    let total = steps.len();
    for (index, step) in steps.iter_mut().enumerate() {
        let last = index + 1 == total;
        let (direction, buffer, ctrl0, count) = match step {
            Step::Command(opcode, address) => {
                let mut bytes = EMPTY_LINE;
                bytes.0[0] = *opcode as u8;
                bytes.0[1..=address.len()].copy_from_slice(address);
                let line = command_line(index);
                // Safety: the driver's own memory, and the channel is idle.
                unsafe { line.write_volatile(bytes) };
                let count = 1 + address.len() as u32;
                (
                    CMD_COMMAND_DMA_READ,
                    line as u32,
                    gpmi_ctrl0_command(count),
                    count,
                )
            }
            Step::Read(buf) => {
                assert!(buf.len() <= u16::MAX as usize);
                let count = buf.len() as u32;
                // From the `&mut`: the DMA writes through this address.
                let to = buf.as_mut_ptr() as u32;
                (CMD_COMMAND_DMA_WRITE, to, gpmi_ctrl0_read(count), count)
            }
            Step::Reply(length) => {
                let count = u32::from(*length);
                assert!(count as usize <= size_of::<Line>());
                let to = reply_line() as u32;
                (CMD_COMMAND_DMA_WRITE, to, gpmi_ctrl0_read(count), count)
            }
        };
        let value = Descriptor {
            next: if last {
                0
            } else {
                descriptor(index + 1) as u32
            },
            command: dma_command(direction, last, count),
            buffer,
            pio: [ctrl0, 0, 0],
        };
        // Safety: as above.
        unsafe { descriptor(index).write_volatile(value) };
    }
    clear_flags();
    // The descriptors and bytes have to be in memory before the DMA looks.
    dsb();
    write(APBH_CH0_NXTCMDAR, descriptor(0) as u32);
    write(APBH_CH0_SEMA, 1);

    let running = Running;
    let outcome = poll(timeout, ended).await.unwrap_or(Err(Failure::TimedOut));
    mem::forget(running);
    // What the DMA wrote is read only after this.
    dmb();
    outcome
}

/// Whether the chain has ended, and how.
fn ended() -> Option<Result<(), Failure>> {
    let errors = read(APBH_CTRL2);
    if errors & APBH_CTRL2_CH0_ERROR_IRQ != 0 {
        // A failure even if the chain completed as well (Linux would take
        // that): a transfer cut short leaves old bytes in the buffer. A page
        // gets a second try after that (`Nand::read_page`).
        return Some(Err(if errors & APBH_CTRL2_CH0_ERROR_STATUS != 0 {
            Failure::BusError
        } else {
            Failure::Stopped
        }));
    }
    let completed = read(APBH_CTRL1) & APBH_CTRL1_CH0_CMDCMPLT_IRQ != 0;
    (completed && semaphore() == 0).then_some(Ok(()))
}

/// Stops the channel when a running chain's future is dropped, so that the
/// DMA does not go on writing into a buffer that its owner has back.
struct Running;

impl Drop for Running {
    fn drop(&mut self) {
        set(APBH_CHANNEL_CTRL, APBH_CHANNEL_CTRL_RESET_CHANNEL0);
    }
}

/// The first `N` bytes that the last [`Step::Reply`] read.
pub fn reply<const N: usize>() -> [u8; N] {
    // Safety: the driver's own memory; `run` has returned, and its `dmb`
    // keeps this read after the DMA's write.
    let line = unsafe { reply_line().read_volatile() };
    let mut bytes = [0; N];
    bytes.copy_from_slice(&line.0[..N]);
    bytes
}

/// Stops channel 0 after a failed chain and empties its semaphore. Returns
/// false if the channel did not come back; then only a reset of the whole
/// engine helps.
pub async fn reset_channel() -> bool {
    // A channel reset in the READ_FLUSH state can kill the channel. That was
    // seen on the i.MX28; Linux waits on every chip.
    wait_until(Duration::from_millis(50), || {
        read(APBH_CH0_DEBUG1) & APBH_DEBUG1_STATEMACHINE_MASK != APBH_DEBUG1_STATEMACHINE_READ_FLUSH
    })
    .await;
    set(APBH_CHANNEL_CTRL, APBH_CHANNEL_CTRL_RESET_CHANNEL0);
    let done = wait_until(Duration::from_millis(1), || {
        read(APBH_CHANNEL_CTRL) & APBH_CHANNEL_CTRL_RESET_CHANNEL0 == 0
    })
    .await;
    if !done {
        clear(APBH_CHANNEL_CTRL, APBH_CHANNEL_CTRL_RESET_CHANNEL0);
    }
    clear_flags();
    done && semaphore() == 0
}
