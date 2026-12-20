//! What the controller reads and writes by DMA: a queue head per endpoint
//! and direction, the transfer descriptors (dTDs) and two small buffers.
//! It all lives in `.dma`, which is uncached, so the CPU and the controller
//! see the same bytes without cache maintenance. A `dsb` makes the CPU's
//! writes complete before the controller is told to look (priming), and
//! orders the CPU's reads after the controller said it is done. Fields the
//! controller may change are only read and written as volatile.
//!
//! Layouts from the reference manual as U-Boot, Linux, TamaGo and
//! imxrt-usbd use them (research report usb.md, section 6).

use core::ptr;

use embassy_time::Duration;

use super::chain::{self, Piece};
use super::registers::{ENDPTFLUSH, ENDPTPRIME, ENDPTSTAT, EP0_IN, EP0_OUT, EP1_IN, EP1_OUT};
use super::requests::{CONTROL_BYTES, CONTROL_PACKET};
use super::wait_until;
use crate::regs;

/// dTDs for one go of a bulk IN transfer: up to 15 with data (each at least
/// 16 KiB) and a zero-length one. Longer data goes in several goes.
pub const BULK_IN_TDS: usize = 16;
/// The command buffer: one high-speed packet. Commands are 16 bytes.
pub const COMMAND_BYTES: usize = 512;
/// dTDs for a block of a write from the computer, in one go: each holds at
/// least 16 KiB, so these hold 256 KiB, more than a block and its trailer
/// (132 KiB).
pub const BULK_OUT_TDS: usize = 16;

/// The controller takes a primed dTD within microseconds.
const PRIME_LIMIT: Duration = Duration::from_millis(2);
const FLUSH_LIMIT: Duration = Duration::from_millis(10);

// Queue head capabilities: no automatic zero-length packets (ZLT, they
// would follow every dTD that ends on a whole packet; this driver adds them
// itself), the max packet size, and "interrupt" on SETUP for endpoint 0.
const ZLT: u32 = 1 << 29;
const PACKET_SHIFT: u32 = 16;
const IOS: u32 = 1 << 15;

// dTD next pointers and tokens. After the controller is done with a dTD,
// the length field holds the bytes it did not move.
const TERMINATE: u32 = 1;
const LENGTH_SHIFT: u32 = 16;
const LENGTH: u32 = 0x7FFF;
const IOC: u32 = 1 << 15;
const ACTIVE: u32 = 1 << 7;
/// Halted, data buffer error, transaction error.
const ERRORS: u32 = 1 << 6 | 1 << 5 | 1 << 3;

// The queue heads, in the controller's order: endpoint 0 OUT, 0 IN, 1 OUT,
// 1 IN, ...
const HEADS: usize = 16;
const CONTROL_OUT: usize = 0;
const CONTROL_IN: usize = 1;
const BULK_OUT: usize = 2;
const BULK_IN: usize = 3;

/// A queue head (dQH).
#[repr(C, align(64))]
struct Head {
    capabilities: u32,
    _current: u32,
    /// The overlay: the controller's copy of the dTD it works on. Software
    /// sets `next` and clears `token` to start a list.
    next: u32,
    token: u32,
    _pages: [u32; 5],
    _reserved: u32,
    /// The last SETUP packet (endpoint 0 OUT only).
    setup: [u32; 2],
    _spare: [u32; 4],
}

/// A transfer descriptor (dTD).
#[repr(C, align(32))]
struct Td {
    next: u32,
    token: u32,
    pages: [u32; 5],
    _spare: u32,
}

#[repr(C, align(64))]
struct ControlBuffer([u8; CONTROL_BYTES]);

/// Aligned to its size, so it never crosses a page.
#[repr(C, align(512))]
struct CommandBuffer([u8; COMMAND_BYTES]);

#[repr(C, align(4096))]
struct Memory {
    /// First, so the list is 4 KiB aligned: the controller needs 2 KiB.
    heads: [Head; HEADS],
    /// A reply and maybe a zero-length packet after it; or the status stage.
    control_in: [Td; 2],
    control_out: Td,
    command: Td,
    bulk_in: [Td; BULK_IN_TDS],
    bulk_out: [Td; BULK_OUT_TDS],
    control_buffer: ControlBuffer,
    command_buffer: CommandBuffer,
}

const _: () = assert!(size_of::<Head>() == 64 && size_of::<Td>() == 32);

#[unsafe(link_section = ".dma")]
static mut MEMORY: Memory = unsafe { core::mem::zeroed() };

/// Bulk IN data handed to the controller in one go.
pub struct Batch {
    /// dTDs in use, and how many of them the controller is done with.
    tds: usize,
    retired: usize,
    /// The offset in the data after this go.
    pub end: usize,
}

/// A transfer from the computer straight into a buffer, see
/// [`Queue::prime_bulk_out`].
pub struct OutBatch {
    tds: usize,
    retired: usize,
    /// What each dTD was set up to take.
    lengths: [u32; BULK_OUT_TDS],
    /// What the retired dTDs took.
    received: usize,
}

/// How a transfer into an [`OutBatch`] ended.
pub struct Received {
    pub length: usize,
    /// A short packet ended it before its last dTD: the dTDs after that one
    /// are still primed, and would take the next transfer.
    pub early: bool,
}

/// The DMA memory. There is one, for the one `Usb`.
pub struct Queue {
    memory: *mut Memory,
}

impl Queue {
    /// Takes the memory: every queue head empty, endpoint 0 ready for
    /// SETUP packets. Only while the controller does not use it.
    pub fn take() -> Queue {
        let queue = Queue {
            memory: &raw mut MEMORY,
        };
        // Safety: only `Usb` uses MEMORY, through this one Queue.
        unsafe { ptr::write_bytes(queue.memory, 0, 1) };
        for index in 0..HEADS {
            let capabilities = match index {
                CONTROL_OUT | CONTROL_IN => ZLT | (CONTROL_PACKET as u32) << PACKET_SHIFT | IOS,
                _ => 0,
            };
            queue.reset_head(index, capabilities);
        }
        queue
    }

    /// For ENDPTLISTADDR.
    pub fn list_address(&self) -> u32 {
        address(self.head(0))
    }

    /// The SETUP packet in endpoint 0's queue head. The controller may
    /// overwrite it any time: read it inside the setup tripwire.
    pub fn setup_bytes(&self) -> [u8; 8] {
        let head = self.head(CONTROL_OUT);
        // Safety: in MEMORY.
        let (first, second) = unsafe {
            (
                load(&raw const (*head).setup[0]),
                load(&raw const (*head).setup[1]),
            )
        };
        let mut bytes = [0; 8];
        bytes[..4].copy_from_slice(&first.to_le_bytes());
        bytes[4..].copy_from_slice(&second.to_le_bytes());
        bytes
    }

    /// Sets the bulk endpoints' queue heads up for `packet`-byte packets.
    /// Only while they are not primed.
    pub fn open_bulk(&self, packet: usize) {
        for index in [BULK_OUT, BULK_IN] {
            self.reset_head(index, ZLT | (packet as u32) << PACKET_SHIFT);
        }
    }

    /// Copies a reply for the control endpoint to its buffer (at most
    /// [`CONTROL_BYTES`]).
    pub fn write_control(&self, bytes: &[u8]) {
        let length = bytes.len().min(CONTROL_BYTES);
        // Safety: the buffer in MEMORY has room; the controller does not
        // use it while no control transfer is primed.
        unsafe { ptr::copy_nonoverlapping(bytes.as_ptr(), self.control_buffer(), length) };
    }

    /// Sends the first `length` bytes of the control buffer on endpoint 0
    /// IN (0: a zero-length packet), and a zero-length packet after them if
    /// `zlp`. Returns the number of dTDs used, and false if the controller
    /// did not take them in time.
    pub fn prime_control_in(&self, length: usize, zlp: bool) -> (usize, bool) {
        let buffer = address(self.control_buffer());
        let length = length.min(CONTROL_BYTES) as u32;
        let (first, second) = (self.control_in_td(0), self.control_in_td(1));
        if zlp {
            fill(first, buffer, length, address(second), false);
            fill(second, buffer, 0, TERMINATE, true);
        } else {
            fill(first, buffer, length, TERMINATE, true);
        }
        let tds = 1 + usize::from(zlp);
        (tds, self.prime(CONTROL_IN, first, EP0_IN))
    }

    /// Takes the computer's zero-length status packet on endpoint 0 OUT,
    /// after a reply. False if the controller did not take the dTD in time.
    pub fn prime_status_out(&self) -> bool {
        let td = self.control_out_td();
        fill(td, address(self.control_buffer()), 0, TERMINATE, true);
        self.prime(CONTROL_OUT, td, EP0_OUT)
    }

    /// Whether the `tds` dTDs of a control IN transfer are done: `None`
    /// while the controller still works on them, else `Ok`, or the token of
    /// one that failed.
    pub fn control_in_done(&self, tds: usize) -> Option<Result<(), u32>> {
        for n in 0..tds.min(2) {
            let token = retired(self.control_in_td(n))?;
            if token & ERRORS != 0 {
                return Some(Err(token));
            }
        }
        Some(Ok(()))
    }

    /// Like [`Queue::control_in_done`], for the status packet on endpoint 0
    /// OUT.
    pub fn control_out_done(&self) -> Option<Result<(), u32>> {
        let token = retired(self.control_out_td())?;
        Some(if token & ERRORS != 0 {
            Err(token)
        } else {
            Ok(())
        })
    }

    /// Lets the computer send one packet of at most `packet` bytes (the bulk
    /// packet size) to the command buffer on the bulk OUT endpoint. Room for
    /// one packet, so that every packet ends the dTD: with room for more, a
    /// transfer that ends on a whole packet would leave the dTD waiting.
    /// False if the controller did not take the dTD in time.
    pub fn prime_command(&self, packet: usize) -> bool {
        let td = self.command_td();
        let length = packet.min(COMMAND_BYTES) as u32;
        fill(td, address(self.command_buffer()), length, TERMINATE, true);
        self.prime(BULK_OUT, td, EP1_OUT)
    }

    /// How many bytes came in the packet [`Queue::prime_command`] was called
    /// for, with the same `packet`: `None` while none came, or the token if
    /// it failed. A 16-byte command comes as it is; a whole packet may be a
    /// part of a longer transfer.
    pub fn command_done(&self, packet: usize) -> Option<Result<usize, u32>> {
        let token = retired(self.command_td())?;
        if token & ERRORS != 0 {
            return Some(Err(token));
        }
        let left = (token >> LENGTH_SHIFT & LENGTH) as usize;
        Some(Ok(packet.min(COMMAND_BYTES).saturating_sub(left)))
    }

    /// Copies the first `length` bytes of the command buffer to `buf`, as
    /// many as fit; returns how many.
    pub fn read_command(&self, buf: &mut [u8], length: usize) -> usize {
        let length = length.min(buf.len()).min(COMMAND_BYTES);
        let source = self.command_buffer();
        for (n, byte) in buf[..length].iter_mut().enumerate() {
            // Safety: inside the buffer in MEMORY, which the controller is
            // done with.
            *byte = unsafe { source.add(n).read_volatile() };
        }
        length
    }

    /// Hands the controller the next part of `data` for the bulk IN
    /// endpoint, from offset `from` on: as much as [`BULK_IN_TDS`] dTDs
    /// hold. If that reaches the end and `zlp`, a zero-length packet
    /// follows. The second value is false if the controller did not take the
    /// dTDs in time.
    pub fn prime_bulk_in(&self, data: &[u8], from: usize, zlp: bool) -> (Batch, bool) {
        let start = address(data.as_ptr());
        let length = data.len() as u32;
        let mut pieces = [Piece::default(); BULK_IN_TDS];
        let (mut tds, end) = chain::cut(start, length, from as u32, &mut pieces[..BULK_IN_TDS - 1]);
        if zlp && end == length {
            pieces[tds] = Piece {
                address: start,
                length: 0,
            };
            tds += 1;
        }
        for (n, piece) in pieces[..tds].iter().enumerate() {
            let last = n + 1 == tds;
            let next = if last {
                TERMINATE
            } else {
                address(self.bulk_in_td(n + 1))
            };
            fill(self.bulk_in_td(n), piece.address, piece.length, next, last);
        }
        let primed = tds == 0 || self.prime(BULK_IN, self.bulk_in_td(0), EP1_IN);
        let batch = Batch {
            tds,
            retired: 0,
            end: end as usize,
        };
        (batch, primed)
    }

    /// Whether the computer took all of `batch`: `None` while not, else
    /// `Ok`, or the token of a dTD that failed.
    pub fn bulk_in_done(&self, batch: &mut Batch) -> Option<Result<(), u32>> {
        while batch.retired < batch.tds {
            let token = retired(self.bulk_in_td(batch.retired))?;
            if token & ERRORS != 0 || token >> LENGTH_SHIFT & LENGTH != 0 {
                return Some(Err(token));
            }
            batch.retired += 1;
        }
        Some(Ok(()))
    }

    /// Lets the computer send one transfer of up to `buf.len()` bytes
    /// straight into `buf` (in `.dma`) on the bulk OUT endpoint: dTDs for
    /// all of it, in one go, each but the last a whole number of packets.
    /// `None` if they can't hold it all; the bool is false if the controller
    /// did not take the dTDs in time.
    pub fn prime_bulk_out(&self, buf: &mut [u8]) -> Option<(OutBatch, bool)> {
        let start = address(buf.as_mut_ptr());
        let length = buf.len() as u32;
        let mut pieces = [Piece::default(); BULK_OUT_TDS];
        let (tds, end) = chain::cut(start, length, 0, &mut pieces);
        if tds == 0 || end != length {
            return None;
        }
        let mut batch = OutBatch {
            tds,
            retired: 0,
            lengths: [0; BULK_OUT_TDS],
            received: 0,
        };
        for (n, piece) in pieces[..tds].iter().enumerate() {
            let last = n + 1 == tds;
            let next = if last {
                TERMINATE
            } else {
                address(self.bulk_out_td(n + 1))
            };
            fill(self.bulk_out_td(n), piece.address, piece.length, next, last);
            batch.lengths[n] = piece.length;
        }
        let primed = self.prime(BULK_OUT, self.bulk_out_td(0), EP1_OUT);
        Some((batch, primed))
    }

    /// Whether the transfer into `batch` has ended: `None` while it goes
    /// on, else how, or the token of a dTD that failed.
    pub fn bulk_out_done(&self, batch: &mut OutBatch) -> Option<Result<Received, u32>> {
        while batch.retired < batch.tds {
            let n = batch.retired;
            let token = retired(self.bulk_out_td(n))?;
            if token & ERRORS != 0 {
                return Some(Err(token));
            }
            let left = token >> LENGTH_SHIFT & LENGTH;
            batch.received += batch.lengths[n].saturating_sub(left) as usize;
            batch.retired += 1;
            // A short packet ends the transfer.
            if left != 0 {
                return Some(Ok(Received {
                    length: batch.received,
                    early: batch.retired < batch.tds,
                }));
            }
        }
        Some(Ok(Received {
            length: batch.received,
            early: false,
        }))
    }

    /// Starts the list of dTDs at `first` on the endpoint of queue head
    /// `index` (ENDPTPRIME `bit`), which is idle. False if the controller
    /// did not take it in time.
    fn prime(&self, index: usize, first: *mut Td, bit: u32) -> bool {
        let head = self.head(index);
        // Safety: in MEMORY. Clearing the token also clears a halt left
        // from an earlier error.
        unsafe {
            store(&raw mut (*head).next, address(first));
            store(&raw mut (*head).token, 0);
        }
        regs::dsb();
        regs::write(ENDPTPRIME, bit);
        wait_until(PRIME_LIMIT, || regs::read(ENDPTPRIME) & bit == 0)
    }

    fn reset_head(&self, index: usize, capabilities: u32) {
        let head = self.head(index);
        // Safety: in MEMORY.
        unsafe {
            store(&raw mut (*head).capabilities, capabilities);
            store(&raw mut (*head).next, TERMINATE);
            store(&raw mut (*head).token, 0);
        }
    }

    fn head(&self, index: usize) -> *mut Head {
        // Safety: `memory` is MEMORY; no reference is made.
        unsafe { &raw mut (*self.memory).heads[index] }
    }

    fn control_in_td(&self, n: usize) -> *mut Td {
        // Safety: as in `head`.
        unsafe { &raw mut (*self.memory).control_in[n] }
    }

    fn control_out_td(&self) -> *mut Td {
        // Safety: as in `head`.
        unsafe { &raw mut (*self.memory).control_out }
    }

    fn command_td(&self) -> *mut Td {
        // Safety: as in `head`.
        unsafe { &raw mut (*self.memory).command }
    }

    fn bulk_in_td(&self, n: usize) -> *mut Td {
        // Safety: as in `head`.
        unsafe { &raw mut (*self.memory).bulk_in[n] }
    }

    fn bulk_out_td(&self, n: usize) -> *mut Td {
        // Safety: as in `head`.
        unsafe { &raw mut (*self.memory).bulk_out[n] }
    }

    fn control_buffer(&self) -> *mut u8 {
        // Safety: as in `head`.
        unsafe { (&raw mut (*self.memory).control_buffer.0).cast() }
    }

    fn command_buffer(&self) -> *mut u8 {
        // Safety: as in `head`.
        unsafe { (&raw mut (*self.memory).command_buffer.0).cast() }
    }
}

/// Cancels whatever is primed on the endpoints in `mask` (ENDPTFLUSH bits),
/// again if an endpoint got primed meanwhile, as Linux does. False if they
/// are not idle after [`FLUSH_LIMIT`].
pub fn flush(mask: u32) -> bool {
    regs::write(ENDPTFLUSH, mask);
    wait_until(FLUSH_LIMIT, || {
        if regs::read(ENDPTFLUSH) & mask != 0 {
            return false;
        }
        if (regs::read(ENDPTSTAT) | regs::read(ENDPTPRIME)) & mask == 0 {
            return true;
        }
        regs::write(ENDPTFLUSH, mask);
        false
    })
}

/// Whether `data` lies in `.dma`, where the controller's DMA sees what the
/// CPU wrote.
pub fn in_dma(data: &[u8]) -> bool {
    unsafe extern "C" {
        static __sdma: u8;
        static __edma: u8;
    }
    let (start, end) = (&raw const __sdma as usize, &raw const __edma as usize);
    let first = data.as_ptr() as usize;
    start <= first && first + data.len() <= end
}

/// The bus address of memory: the MMU maps everything 1:1.
fn address<T>(pointer: *const T) -> u32 {
    pointer as usize as u32
}

/// Sets dTD `td` up to move `length` bytes at `buffer`, then go on with the
/// dTD at `next` (or [`TERMINATE`]). `ioc`: mark the end of the transfer.
fn fill(td: *mut Td, buffer: u32, length: u32, next: u32, ioc: bool) {
    let page = buffer & !(chain::PAGE - 1);
    let ioc = if ioc { IOC } else { 0 };
    // Safety: `td` is in MEMORY, and not with the controller.
    unsafe {
        store(&raw mut (*td).next, next);
        store(&raw mut (*td).pages[0], buffer);
        for n in 1..5 {
            store(
                &raw mut (*td).pages[n],
                page.wrapping_add(n as u32 * chain::PAGE),
            );
        }
        store(&raw mut (*td).token, length << LENGTH_SHIFT | ioc | ACTIVE);
    }
}

/// The token of `td` once the controller is done with it; `None` while it
/// is active.
fn retired(td: *mut Td) -> Option<u32> {
    // Safety: `td` is in MEMORY.
    let token = unsafe { load(&raw const (*td).token) };
    if token & ACTIVE != 0 {
        return None;
    }
    // What the controller wrote before it retired the dTD is visible now.
    regs::dsb();
    Some(token)
}

/// # Safety
/// `field` points into MEMORY.
unsafe fn load(field: *const u32) -> u32 {
    unsafe { field.read_volatile() }
}

/// # Safety
/// `field` points into MEMORY.
unsafe fn store(field: *mut u32, value: u32) {
    unsafe { field.write_volatile(value) }
}
