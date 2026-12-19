//! The NAND flash, read raw: data and spare bytes as they are on the chip,
//! without the ECC. Through the GPMI controller and channel 0 of its DMA
//! engine, the APBH.
//!
//! **Write protected, except during one erase or program.** The driver holds
//! the chip's write-protect pin WP# low. It raises it only around one ERASE
//! or PROGRAM, and lowers it again only once the chip is ready (`PLAN.md`
//! rule 1, see [`Writable`]). Which blocks may be erased or written is
//! decided before, in `prime_protocol::device::serve`. The commands are all
//! in [`Opcode`], and which bytes go out as commands is decided in
//! `transfer`; the address bytes come from `address`. The tests of both run
//! on the computer.
//!
//! A page is read in three steps, as Linux and U-Boot did on the G2:
//! 1. a DMA chain sends READ (0x00), five address bytes and READ START (0x30);
//! 2. the CPU waits until the chip is ready again (R/B#, seen in GPMI STAT);
//! 3. a second chain moves the 2112 bytes into the caller's buffer.
//!
//! Every wait has a timeout and lets other tasks run. After a failed transfer
//! the driver resets the DMA channel, the GPMI and the chip, so that the next
//! read can work, and a page that failed gets a second try (see
//! [`Nand::read_page`]). An erase or program that fails is not tried again:
//! the computer is told, and decides. Reading has worked on the G2 since
//! 2026-12-18; erasing and programming have not run on it yet.
//!
//! On the screen: the setup's steps on the NAND row (if one hangs, the row
//! says where), what each step found on debug rows 0 to 3, and when
//! something fails, the details on rows 4 and 5. `main` leaves the debug
//! rows to this driver until the setup has worked. A page that failed shows
//! on the NAND row, with its second try and counts.

mod address;
mod dma;
mod registers;
mod setup;
mod transfer;

use core::fmt::{self, Display, Formatter};
use core::mem;
use core::sync::atomic::{AtomicBool, Ordering::Relaxed};

use embassy_futures::yield_now;
use embassy_time::{Duration, Instant, block_for};
use prime_protocol::Geometry;
use prime_protocol::device::{Done, NandError, RawNand};

use crate::regs::{clear, read, set};
use crate::screen::{Row, show};
use registers::*;
use transfer::{Opcode, Step};

// Error codes. They reach the computer (in `Info::nand_error` and in a
// block's trailer) and the screen; see `describe`.

const IN_USE: u16 = 1;
const APBH_RESET: u16 = 2;
const GPMI_RESET: u16 = 3;
const GPMI_SETUP: u16 = 4;
const NO_CHIP: u16 = 5;
// A failed transfer: the operation (tens) plus the failure (ones).
const RESET: u16 = 10;
const READ_ID: u16 = 20;
const READ_STATUS: u16 = 30;
const PAGE_COMMAND: u16 = 40;
const PAGE_DATA: u16 = 50;
const ERASE: u16 = 80;
const PROGRAM: u16 = 90;
const TIMED_OUT: u16 = 0;
const STOPPED: u16 = 1;
const BUS_ERROR: u16 = 2;
const BUSY: u16 = 3;
// `read_page` refused.
const BUFFER_LENGTH: u16 = 60;
const BUFFER_OUTSIDE: u16 = 61;
const BUFFER_ALIGNMENT: u16 = 62;
const PAGE_RANGE: u16 = 63;
const CHANNEL_BUSY: u16 = 64;
const STUCK: u16 = 70;

/// What an error code of this driver means, for the screen. For the people
/// who see a code on the computer:
///
/// | Code | Meaning |
/// |---|---|
/// | 1 | `Nand::init` was called while a `Nand` exists |
/// | 2 | the APBH (DMA engine) did not come out of its soft reset |
/// | 3 | the GPMI did not come out of its soft reset |
/// | 4 | the GPMI did not keep its settings (CTRL1, TIMING0, TIMING1) |
/// | 5 | no chip answered READ ID (all bytes 0x00 or all 0xFF) |
/// | 1x | RESET (0xFF) failed, see x |
/// | 2x | READ ID (0x90) failed, see x |
/// | 3x | READ STATUS (0x70) failed, see x |
/// | 4x | a page read's command (0x00, address, 0x30) failed, see x |
/// | 5x | a page read's data transfer (2112 bytes) failed, see x |
/// | 60 | `read_page`, `program_page`: the buffer is not 2112 bytes long |
/// | 61 | the same: the buffer is not in the uncached `.dma` section |
/// | 62 | the same: the buffer does not start on a 64-byte boundary |
/// | 63 | no such page or block, or a chip this driver can't read |
/// | 64 | the DMA channel was still busy before a start (a driver bug) |
/// | 70 | an earlier failure could not be repaired: restart the helper |
/// | 8x | ERASE (0x60, 3 row bytes, 0xD0) failed, see x |
/// | 9x | PROGRAM (0x80, 5 address bytes, 2112 bytes, 0x10) failed, see x |
///
/// x: 0 the DMA did not finish in time, 1 the GPMI ended the DMA early, 2
/// the DMA could not reach the memory (bus error), 3 the chip stayed busy
/// (R/B# low).
///
/// A page read that fails gets a second try; a 4x or 5x code for a page is
/// that of its last try (see [`Nand::read_page`]). After an 8x or 9x code,
/// the block's state is unknown: it was erased or programmed in part, or
/// not at all.
pub fn describe(error: NandError) -> &'static str {
    let code = error.0;
    match code {
        IN_USE => "driver started twice",
        APBH_RESET => "APBH DMA reset timed out",
        GPMI_RESET => "GPMI reset timed out",
        GPMI_SETUP => "GPMI did not keep its settings",
        NO_CHIP => "no chip answered READ ID",
        BUFFER_LENGTH => "page buffer is not 2112 bytes",
        BUFFER_OUTSIDE => "page buffer is not in .dma",
        BUFFER_ALIGNMENT => "page buffer is not aligned",
        PAGE_RANGE => "no such page or block",
        CHANNEL_BUSY => "DMA channel busy before start",
        STUCK => "stuck since an earlier error",
        _ => describe_transfer(code / 10 * 10, code % 10),
    }
}

fn describe_transfer(operation: u16, failure: u16) -> &'static str {
    match (operation, failure) {
        (RESET, TIMED_OUT) => "RESET: DMA timed out",
        (RESET, STOPPED) => "RESET: DMA ended early",
        (RESET, BUS_ERROR) => "RESET: DMA bus error",
        (RESET, BUSY) => "RESET: chip stayed busy",
        (READ_ID, TIMED_OUT) => "READ ID: DMA timed out",
        (READ_ID, STOPPED) => "READ ID: DMA ended early",
        (READ_ID, BUS_ERROR) => "READ ID: DMA bus error",
        (READ_STATUS, TIMED_OUT) => "READ STATUS: DMA timed out",
        (READ_STATUS, STOPPED) => "READ STATUS: DMA ended early",
        (READ_STATUS, BUS_ERROR) => "READ STATUS: DMA bus error",
        (PAGE_COMMAND, TIMED_OUT) => "page command: DMA timed out",
        (PAGE_COMMAND, STOPPED) => "page command: DMA ended early",
        (PAGE_COMMAND, BUS_ERROR) => "page command: DMA bus error",
        (PAGE_COMMAND, BUSY) => "page read: chip stayed busy",
        (PAGE_DATA, TIMED_OUT) => "page data: DMA timed out",
        (PAGE_DATA, STOPPED) => "page data: DMA ended early",
        (PAGE_DATA, BUS_ERROR) => "page data: DMA bus error",
        (ERASE, TIMED_OUT) => "ERASE: DMA timed out",
        (ERASE, STOPPED) => "ERASE: DMA ended early",
        (ERASE, BUS_ERROR) => "ERASE: DMA bus error",
        (ERASE, BUSY) => "ERASE: chip stayed busy",
        (PROGRAM, TIMED_OUT) => "PROGRAM: DMA timed out",
        (PROGRAM, STOPPED) => "PROGRAM: DMA ended early",
        (PROGRAM, BUS_ERROR) => "PROGRAM: DMA bus error",
        (PROGRAM, BUSY) => "PROGRAM: chip stayed busy",
        _ => "unknown",
    }
}

/// What went wrong in a transfer.
#[derive(Clone, Copy)]
enum Failure {
    /// The DMA did not finish in time.
    TimedOut,
    /// The GPMI ended the DMA early.
    Stopped,
    /// The DMA could not reach the memory.
    BusError,
    /// The chip stayed busy.
    Busy,
    /// The DMA channel had not ended the previous chain.
    NotIdle,
}

/// The error code for `failure` during `operation`.
fn code(operation: u16, failure: Failure) -> NandError {
    NandError(match failure {
        Failure::TimedOut => operation + TIMED_OUT,
        Failure::Stopped => operation + STOPPED,
        Failure::BusError => operation + BUS_ERROR,
        Failure::Busy => operation + BUSY,
        Failure::NotIdle => CHANNEL_BUSY,
    })
}

/// Bytes of a raw page of the G2's chip: 2048 data and 64 spare.
const RAW_PAGE: usize = 2048 + 64;
/// Page buffers start on a cache line, like every buffer of the reference
/// drivers: whether the DMA needs less isn't known.
const ALIGNMENT: usize = 64;

/// A chain without a wait for the chip: a few bytes, microseconds.
const COMMAND_TIMEOUT: Duration = Duration::from_millis(10);
/// 2112 bytes at 227 ns each take 0.5 ms.
const DATA_TIMEOUT: Duration = Duration::from_millis(20);
/// The chip loads a page in at most 25 µs (tR).
const READ_READY_TIMEOUT: Duration = Duration::from_millis(5);
/// A reset takes at most 500 µs (tRST, when it stops an erase).
const RESET_READY_TIMEOUT: Duration = Duration::from_millis(10);
/// The chip pulls R/B# low at most 100 ns after a command (tWB). Polled
/// before that, it would still look ready.
const BUSY_DELAY: Duration = Duration::from_micros(2);
/// Programming a page takes at most 700 µs (tPROG), erasing a block 10 ms
/// (tBERS).
const PROGRAM_READY_TIMEOUT: Duration = Duration::from_millis(10);
const ERASE_READY_TIMEOUT: Duration = Duration::from_millis(50);
/// After WP# changes: before the chip may see an erase or program (tWW,
/// 100 ns), and before its status shows the change.
const WP_SETTLE: Duration = Duration::from_micros(2);

/// Set while a `Nand` exists: the DMA memory is there only once.
static STARTED: AtomicBool = AtomicBool::new(false);

/// The NAND chip on chip select 0, write protected.
pub struct Nand {
    id: [u8; 8],
    status: u8,
    /// The chip's layout, if this driver can read and write it: one with
    /// 2112-byte raw pages.
    layout: Option<Geometry>,
    /// Pages this driver can read: all of such a chip, or none.
    pages: u32,
    /// A failure could not be repaired: the controller is in an unknown
    /// state, and no more reads are tried.
    stuck: bool,
    /// A page failed on its second try as well, and none has read fine
    /// since: see `read_page`.
    lasting: bool,
    /// For the screen: pages read a second time, and pages that failed for
    /// good (with or without a second try).
    retried: u32,
    failed: u32,
}

impl Nand {
    /// Clocks, pins, controller and DMA reset and set up, then the chip's
    /// reset, its ID and its status. The write-protect pin is low from the
    /// start.
    pub async fn init() -> Result<Nand, NandError> {
        if STARTED.swap(true, Relaxed) {
            return Err(NandError(IN_USE));
        }
        start().await.inspect_err(|&error| {
            STARTED.store(false, Relaxed);
            show(
                Row::Nand,
                format_args!("error {}: {}", error.0, describe(error)),
            );
        })
    }

    /// The 8 bytes the chip answered to READ ID (0x90, address 0x00).
    pub fn id(&self) -> [u8; 8] {
        self.id
    }

    /// The status byte (0x70) after the chip's reset.
    pub fn status(&self) -> u8 {
        self.status
    }
}

// Erasing and programming (`PLAN.md` rule 1).

/// WP# high (GPMI CTRL1 DEV_RESET) while it lives, for one erase or
/// program. [`Writable::lower`] ends it, once the chip is ready. If it is
/// dropped instead (an early return, or the future dropped half way), the
/// CPU first waits until the chip is ready, as long as an erase may take:
/// WP# going low while the chip is busy would stop the operation half done
/// (datasheet §4.3).
struct Writable;

impl Writable {
    fn raise() -> Writable {
        set(GPMI_CTRL1, GPMI_CTRL1_DEV_RESET);
        settle();
        Writable
    }

    /// The chip must be ready.
    fn lower(self) {
        mem::forget(self);
        protect();
    }
}

impl Drop for Writable {
    fn drop(&mut self) {
        let deadline = Instant::now() + ERASE_READY_TIMEOUT;
        while !chip_ready() && Instant::now() < deadline {}
        protect();
    }
}

/// WP# low: the chip refuses to erase or program.
fn protect() {
    clear(GPMI_CTRL1, GPMI_CTRL1_DEV_RESET);
    settle();
}

/// Lets a change of WP# reach the pin and the chip.
fn settle() {
    // The write has reached the GPMI once a read from it returns.
    read(GPMI_CTRL1);
    block_for(WP_SETTLE);
}

/// R/B# is high.
fn chip_ready() -> bool {
    read(GPMI_STAT) & GPMI_STAT_READY_BUSY_CS0 != 0
}

impl Nand {
    /// One erase or program: WP# high, `steps` (the command, the address,
    /// and for PROGRAM the page), the wait until the chip is ready, its
    /// status; then WP# low, and the status again. A failure on the way is
    /// cleaned up by [`Nand::abandon`], and shown on the NAND row: the
    /// computer gets only its code. `target`: the block or page, for the
    /// screen.
    async fn change(
        &mut self,
        operation: u16,
        target: Target,
        steps: &mut [Step<'_>],
        timeout: Duration,
    ) -> Result<Done, NandError> {
        let writable = Writable::raise();
        let ready = match run_change(operation, steps, timeout).await {
            Ok(status) => status,
            Err(error) => {
                self.abandon(writable, error).await;
                self.show_failure(target, error);
                return Err(error);
            }
        };
        writable.lower();
        match read_status().await {
            Ok(protected) => Ok(Done { ready, protected }),
            Err(error) => {
                show_registers();
                self.restore(error).await;
                self.show_failure(target, error);
                Err(error)
            }
        }
    }

    /// An erase or program that failed, on the NAND row; unless `restore`
    /// has put there that the driver is stuck.
    fn show_failure(&self, target: Target, error: NandError) {
        if !self.stuck {
            show(
                Row::Nand,
                format_args!("{target}: error {}\n{}", error.0, describe(error)),
            );
        }
    }

    /// After an erase or program failed on the way: WP# goes low only once
    /// the chip is ready. The chip gets as long as an erase may take; if it
    /// is still busy then, RESET stops it. The block is half done either
    /// way, which the caller reports. Then the controller is brought back as
    /// after a failed read. Never the read path's second try: `recover`
    /// resets the GPMI, which lowers WP#.
    async fn abandon(&mut self, writable: Writable, error: NandError) {
        show_registers();
        // Stops the DMA; WP# stays as it is.
        let channel = dma::reset_channel().await;
        if wait_ready(ERASE_READY_TIMEOUT).await.is_err() && channel {
            let _ = reset_chip().await;
        }
        writable.lower();
        self.restore(error).await;
    }
}

/// `steps`, then the wait until the chip is ready, then its status.
async fn run_change(
    operation: u16,
    steps: &mut [Step<'_>],
    timeout: Duration,
) -> Result<u8, NandError> {
    dma::run(steps, DATA_TIMEOUT)
        .await
        .map_err(|failure| code(operation, failure))?;
    wait_ready(timeout)
        .await
        .map_err(|failure| code(operation, failure))?;
    read_status().await
}

impl RawNand for Nand {
    /// A page that fails is read once more, after [`recover`] has reset the
    /// controller and the chip: one passing fault (a DMA cut short, say)
    /// should not end a backup, and the computer stops one at the first page
    /// that can't be read. If the second try fails too, its error is
    /// returned.
    ///
    /// Then the fault looks lasting: the next pages that fail get no second
    /// try until one reads fine, so that a broken controller does not double
    /// the time a block takes (the computer waits 10 s for one).
    async fn read_page(&mut self, page: u32, buf: &mut [u8]) -> Result<(), NandError> {
        check_buffer(buf)?;
        if page >= self.pages {
            return Err(NandError(PAGE_RANGE));
        }
        if self.stuck {
            return Err(NandError(STUCK));
        }
        let Err(error) = read_raw(page, buf).await else {
            self.lasting = false;
            return Ok(());
        };
        if self.lasting {
            self.note(page, error, Retry::Skipped);
            self.repair(error).await?;
            return Err(error);
        }
        self.repair(error).await?;
        match read_raw(page, buf).await {
            Ok(()) => {
                self.note(page, error, Retry::Worked);
                Ok(())
            }
            Err(again) => {
                self.lasting = true;
                self.note(page, error, Retry::Failed(again));
                self.repair(again).await?;
                Err(again)
            }
        }
    }

    async fn erase_block(&mut self, block: u32) -> Result<Done, NandError> {
        let Some(layout) = self.layout.filter(|layout| block < layout.blocks) else {
            return Err(NandError(PAGE_RANGE));
        };
        if self.stuck {
            return Err(NandError(STUCK));
        }
        let row = address::block_row(block, layout.pages_per_block);
        let mut steps = [
            Step::Command(Opcode::Erase, &row),
            Step::Command(Opcode::EraseStart, &[]),
        ];
        let target = Target::Block(block);
        self.change(ERASE, target, &mut steps, ERASE_READY_TIMEOUT)
            .await
    }

    async fn program_page(&mut self, page: u32, data: &[u8]) -> Result<Done, NandError> {
        check_buffer(data)?;
        if page >= self.pages {
            return Err(NandError(PAGE_RANGE));
        }
        if self.stuck {
            return Err(NandError(STUCK));
        }
        let address = address::page_address(page);
        let mut steps = [
            Step::Command(Opcode::Program, &address),
            Step::Write(data),
            Step::Command(Opcode::ProgramStart, &[]),
        ];
        let target = Target::Page(page);
        self.change(PROGRAM, target, &mut steps, PROGRAM_READY_TIMEOUT)
            .await
    }
}

/// What an erase or program was about, for the screen.
#[derive(Clone, Copy)]
enum Target {
    Block(u32),
    Page(u32),
}

impl Display for Target {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Target::Block(block) => write!(f, "erase of block {block}"),
            Target::Page(page) => write!(f, "program of page {page}"),
        }
    }
}

impl Nand {
    /// After a failed transfer: the registers on the screen, then
    /// [`Nand::restore`]. Returns `error` if that failed.
    async fn repair(&mut self, error: NandError) -> Result<(), NandError> {
        show_registers();
        self.restore(error).await;
        if self.stuck { Err(error) } else { Ok(()) }
    }

    /// [`recover`], which also stops the DMA before a buffer goes back to
    /// the caller. If that fails, nothing more is tried.
    async fn restore(&mut self, error: NandError) {
        let Err(step) = recover().await else {
            return;
        };
        self.stuck = true;
        show(
            Row::Nand,
            format_args!("stuck after error {}: {step} failed", error.0),
        );
    }

    /// Counts a page that failed with `error` and shows it on the NAND row,
    /// with what its second try did.
    fn note(&mut self, page: u32, error: NandError, retry: Retry) {
        if !matches!(retry, Retry::Skipped) {
            self.retried = self.retried.saturating_add(1);
        }
        if !matches!(retry, Retry::Worked) {
            self.failed = self.failed.saturating_add(1);
        }
        show(
            Row::Nand,
            format_args!(
                "page {page}: error {}, {retry}\npages retried: {}, failed: {}",
                error.0, self.retried, self.failed
            ),
        );
    }
}

/// What the second try of a page that failed did.
#[derive(Clone, Copy)]
enum Retry {
    /// There was none: an earlier page failed on its second try as well, and
    /// none has read fine since.
    Skipped,
    Worked,
    Failed(NandError),
}

impl Display for Retry {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        match self {
            Retry::Skipped => f.write_str("not retried"),
            Retry::Worked => f.write_str("retry ok"),
            Retry::Failed(error) => write!(f, "retry error {}", error.0),
        }
    }
}

/// Everything up to a chip that answers.
async fn start() -> Result<Nand, NandError> {
    show(Row::Nand, format_args!("clocks"));
    let (bus_khz, old_cs2cdr) = setup::clocks();
    show(
        Row::Debug(0),
        format_args!("NAND bus {bus_khz} kHz; CS2CDR was {old_cs2cdr:08x}"),
    );

    show(Row::Nand, format_args!("soft resets"));
    if !reset("APBH", APBH_CTRL0).await {
        return Err(NandError(APBH_RESET));
    }
    if !reset("GPMI", GPMI_CTRL0).await {
        return Err(NandError(GPMI_RESET));
    }
    // Clears what the boot ROM left in the ECC engine, as Linux does. Raw
    // reads don't use it, so a failure is only shown.
    let bch = setup::reset_block(BCH_CTRL).await;
    if bch.is_err() {
        setup::release_block(BCH_CTRL);
    }
    show(
        Row::Debug(1),
        format_args!(
            "versions APBH {:08x} GPMI {:08x} BCH {:08x}",
            read(APBH_VERSION),
            read(GPMI_VERSION),
            read(BCH_VERSION)
        ),
    );

    show(Row::Nand, format_args!("GPMI settings"));
    dma::configure();
    let kept = setup::configure_gpmi();
    show(
        Row::Debug(2),
        format_args!(
            "GPMI CTRL1 {:08x} T0 {:08x} T1 {:08x}",
            read(GPMI_CTRL1),
            read(GPMI_TIMING0),
            read(GPMI_TIMING1)
        ),
    );
    if !kept {
        show_clocks();
        return Err(NandError(GPMI_SETUP));
    }

    show(Row::Nand, format_args!("pins"));
    setup::pins();
    let stat = read(GPMI_STAT);
    match bch {
        Ok(()) => show(Row::Debug(3), format_args!("STAT {stat:08x}; BCH reset")),
        Err(step) => show(
            Row::Debug(3),
            format_args!("STAT {stat:08x}; BCH reset stuck at step {step}"),
        ),
    }

    show(Row::Nand, format_args!("RESET (ff)"));
    reset_chip().await.inspect_err(|_| show_registers())?;
    show(Row::Nand, format_args!("READ ID (90)"));
    let id = read_id().await.inspect_err(|_| show_registers())?;
    if id == [0x00; 8] || id == [0xFF; 8] {
        // Nothing drives the bus: the pins, the chip select, the bus clock?
        show(Row::Debug(4), format_args!("ID {}", Hex(&id)));
        show_gpmi();
        return Err(NandError(NO_CHIP));
    }
    show(Row::Nand, format_args!("READ STATUS (70)"));
    let status = read_status().await.inspect_err(|_| show_registers())?;
    show(
        Row::Nand,
        format_args!("ID {}, status {status:02x}", Hex(&id)),
    );
    let layout = Geometry::from_id(&id).filter(|layout| layout.raw_page() == RAW_PAGE);
    Ok(Nand {
        id,
        status,
        layout,
        pages: layout.map_or(0, |layout| layout.blocks * layout.pages_per_block),
        stuck: false,
        lasting: false,
        retried: 0,
        failed: 0,
    })
}

/// The soft reset of the block whose CTRL register is at `ctrl`. On a failure
/// shows where it got stuck: a block whose clock is off never finishes.
async fn reset(name: &str, ctrl: usize) -> bool {
    let Err(step) = setup::reset_block(ctrl).await else {
        return true;
    };
    show(
        Row::Debug(4),
        format_args!("{name} reset stuck at step {step}: CTRL {:08x}", read(ctrl)),
    );
    show_clocks();
    false
}

/// The clock gates and the bus clock's dividers, as they are now.
fn show_clocks() {
    show(
        Row::Debug(5),
        format_args!(
            "CCGR0 {:08x} CCGR4 {:08x} CS2CDR {:08x}",
            read(CCM_CCGR0),
            read(CCM_CCGR4),
            read(CCM_CS2CDR)
        ),
    );
}

/// Where the DMA and the GPMI are after a failed transfer.
fn show_registers() {
    show(
        Row::Debug(4),
        format_args!(
            "DMA DEBUG1 {:08x} CMDAR {:08x} SEMA {:08x}",
            read(APBH_CH0_DEBUG1),
            read(APBH_CH0_CURCMDAR),
            read(APBH_CH0_SEMA)
        ),
    );
    show_gpmi();
}

fn show_gpmi() {
    show(
        Row::Debug(5),
        format_args!(
            "GPMI CTRL0 {:08x} STAT {:08x} DEBUG {:08x}",
            read(GPMI_CTRL0),
            read(GPMI_STAT),
            read(GPMI_DEBUG)
        ),
    );
}

fn check_buffer(buf: &[u8]) -> Result<(), NandError> {
    let address = buf.as_ptr() as usize;
    let code = if buf.len() != RAW_PAGE {
        BUFFER_LENGTH
    } else if !dma::holds(address, buf.len()) {
        BUFFER_OUTSIDE
    } else if !address.is_multiple_of(ALIGNMENT) {
        BUFFER_ALIGNMENT
    } else {
        return Ok(());
    };
    Err(NandError(code))
}

/// RESET: the chip stops whatever it does, and is ready again within tRST.
async fn reset_chip() -> Result<(), NandError> {
    let mut steps = [Step::Command(Opcode::Reset, &[])];
    dma::run(&mut steps, COMMAND_TIMEOUT)
        .await
        .map_err(|failure| code(RESET, failure))?;
    wait_ready(RESET_READY_TIMEOUT)
        .await
        .map_err(|failure| code(RESET, failure))
}

async fn read_id() -> Result<[u8; 8], NandError> {
    let mut steps = [Step::Command(Opcode::ReadId, &[0x00]), Step::Reply(8)];
    dma::run(&mut steps, COMMAND_TIMEOUT)
        .await
        .map_err(|failure| code(READ_ID, failure))?;
    Ok(dma::reply())
}

async fn read_status() -> Result<u8, NandError> {
    let mut steps = [Step::Command(Opcode::ReadStatus, &[]), Step::Reply(1)];
    dma::run(&mut steps, COMMAND_TIMEOUT)
        .await
        .map_err(|failure| code(READ_STATUS, failure))?;
    let [status] = dma::reply();
    Ok(status)
}

/// READ PAGE, raw: all 2112 bytes of `page` into `buf`.
async fn read_raw(page: u32, buf: &mut [u8]) -> Result<(), NandError> {
    let address = address::page_address(page);
    let mut steps = [
        Step::Command(Opcode::Read, &address),
        Step::Command(Opcode::ReadStart, &[]),
    ];
    dma::run(&mut steps, COMMAND_TIMEOUT)
        .await
        .map_err(|failure| code(PAGE_COMMAND, failure))?;
    wait_ready(READ_READY_TIMEOUT)
        .await
        .map_err(|failure| code(PAGE_COMMAND, failure))?;
    dma::run(&mut [Step::Read(buf)], DATA_TIMEOUT)
        .await
        .map_err(|failure| code(PAGE_DATA, failure))
}

/// Waits until the chip is ready again after a command that makes it busy.
async fn wait_ready(timeout: Duration) -> Result<(), Failure> {
    block_for(BUSY_DELAY);
    if wait_until(timeout, chip_ready).await {
        Ok(())
    } else {
        Err(Failure::Busy)
    }
}

/// Brings the DMA channel, the GPMI and the chip back to a known state after
/// a failed transfer, so that the next read can work: first only the
/// channel, and if anything still fails, the whole DMA engine. Returns what
/// failed in the end.
async fn recover() -> Result<(), &'static str> {
    if dma::reset_channel().await && restart_gpmi().await.is_ok() {
        return Ok(());
    }
    // Linux: a channel reset can stall the channel, and only a reset of the
    // whole engine gets it going again.
    setup::reset_block(APBH_CTRL0)
        .await
        .map_err(|_| "APBH reset")?;
    dma::configure();
    restart_gpmi().await
}

/// Resets the GPMI, which may hang in the middle of a command, sets it up
/// again and resets the chip.
async fn restart_gpmi() -> Result<(), &'static str> {
    setup::reset_block(GPMI_CTRL0)
        .await
        .map_err(|_| "GPMI reset")?;
    if !setup::configure_gpmi() {
        return Err("GPMI settings");
    }
    reset_chip().await.map_err(|_| "chip RESET")
}

/// Bytes in hex, separated by spaces.
struct Hex<'a>(&'a [u8]);

impl Display for Hex<'_> {
    fn fmt(&self, f: &mut Formatter) -> fmt::Result {
        for (index, byte) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(" ")?;
            }
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Calls `check` until it has an answer, at most for `timeout`, and lets
/// other tasks run in between. `check` runs once more after the deadline,
/// so that time spent in other tasks is never taken for a timeout.
async fn poll<T>(timeout: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        let late = Instant::now() > deadline;
        if let Some(answer) = check() {
            return Some(answer);
        }
        if late {
            return None;
        }
        yield_now().await;
    }
}

/// Waits until `done` holds, at most for `timeout`; false if it never did.
async fn wait_until(timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    poll(timeout, || done().then_some(())).await.is_some()
}
