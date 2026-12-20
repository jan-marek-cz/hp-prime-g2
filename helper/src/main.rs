//! The helper: `prime` starts it from RAM through recovery mode, and it reads
//! the NAND flash for `prime backup`, and erases and writes it for `prime`
//! once unlocked (`PLAN.md`, step 2). See `tool/protocol` for what it says
//! over USB, and the rules for writing.
//!
//! In this order, everything on the screen as it happens: what the chip says
//! about itself and the USB registers as the boot ROM left them are read,
//! the NAND is set up, then USB is taken over. Then the helper answers the
//! computer until it is told to restart, and restarts into the program in
//! the flash. Nothing here panics on purpose: whatever fails, the screen says
//! so, and if USB works, the computer learns it too.

#![no_std]
#![no_main]

mod nand;
mod regs;
mod screen;
mod usb;

use core::cell::UnsafeCell;
use core::convert::Infallible;
use core::fmt;

use embassy_time::{Duration, Instant, Timer, with_timeout};
use hp_prime_g2::leds::{Led, Leds};
use hp_prime_g2::{Board, Spawner, system};
use prime_protocol::device::{
    Buffers, Done, Event, Finish, Kind, Link, LinkError, NandError, REPLY_LEN, RawNand, Ui, Wait,
    serve,
};
use prime_protocol::{Geometry, Info, Status, VERSION};

use screen::{Row, ScreenUi, show};

/// Room for one block of the NAND (64 pages of 2112 bytes) and its trailer,
/// rounded up: a block read and sent, or received and written.
const BUFFER: usize = 136 * 1024;
/// One raw page, for reading back what was erased or written.
const PAGE: usize = 2112;
/// Headers, the `Info` and block results.
const REPLY: usize = 128;
/// One erase count and one "unfinished" flag per block of the G2's chip
/// (`PLAN.md` rules 6 and 13).
const BLOCKS: usize = 4096;

const _: () = assert!(REPLY >= REPLY_LEN);

/// Where the DMA of both USB and the NAND reaches: in `.dma`, uncached.
/// The block buffer comes first, page aligned; the page buffer starts on a
/// cache line, as the NAND driver wants.
#[repr(C, align(4096))]
struct DmaBuffers {
    block: [u8; BUFFER],
    page: [u8; PAGE],
    reply: [u8; REPLY],
}

struct Memory(UnsafeCell<DmaBuffers>);

// Safety: only `main` uses it, once.
unsafe impl Sync for Memory {}

#[unsafe(link_section = ".dma")]
static MEMORY: Memory = Memory(UnsafeCell::new(DmaBuffers {
    block: [0; BUFFER],
    page: [0; PAGE],
    reply: [0; REPLY],
}));

const _: () = assert!(BUFFER.is_multiple_of(64) && PAGE.is_multiple_of(64));

struct Erases(UnsafeCell<[u8; BLOCKS]>);

// Safety: as for `Memory`.
unsafe impl Sync for Erases {}

static ERASES: Erases = Erases(UnsafeCell::new([0; BLOCKS]));

struct Unfinished(UnsafeCell<[bool; BLOCKS]>);

// Safety: as for `Memory`.
unsafe impl Sync for Unfinished {}

static UNFINISHED: Unfinished = Unfinished(UnsafeCell::new([false; BLOCKS]));

// The drivers end their own waits with an error. These limits are the last
// resort, so that the computer still hears from the helper, and the restart
// still happens, should a driver wait for good.
const NAND_TIME: Duration = Duration::from_secs(5);
const USB_TIME: Duration = Duration::from_secs(10);
const SHUT_DOWN_TIME: Duration = Duration::from_secs(1);

/// The error code in `Info::nand_error` when `Nand::init` did not finish
/// within `NAND_TIME`. The NAND driver's own codes are small numbers.
const NAND_TOO_SLOW: NandError = NandError(0xFFFF);

/// The fuses' shadow registers (OCOTP), which the chip fills from the fuses
/// at reset. CFG0 and CFG1, words 1 and 2 of bank 0, hold the chip's unique
/// ID: U-Boot's `fuse_bank0_regs` (uid_low, uid_high), TamaGo's `UniqueID`.
const OCOTP_CFG0: usize = 0x021B_C410;
const OCOTP_CFG1: usize = 0x021B_C420;
/// The OCOTP's clock gate, CG6 in CCM_CCGR2 (Linux `clk-imx6ul.c`). The DCD
/// of the boot image switches all gates on; it is checked anyway, because a
/// peripheral without its clock may hang the bus instead of answering.
const CCM_CCGR2: usize = 0x020C_4070;
const OCOTP_CLOCK: u32 = 0b11 << 12;
/// In the SRC: the reset reason and the boot mode.
const SRC_SRSR: usize = 0x020D_8008;
const SRC_SBMR2: usize = 0x020D_801C;

/// The blue LED blinks this fast while blocks go out.
const BLINK: Duration = Duration::from_millis(100);
/// The pause after a failed receive, see [`Paced`].
const RETRY: Duration = Duration::from_millis(10);
/// How long the NAND's and the USB registers each stay on the screen when
/// they take turns, see [`take_turns`]: time enough for a photo.
const TURN: Duration = Duration::from_secs(4);

#[hp_prime_g2::main]
async fn main(_spawner: Spawner, board: Board) {
    screen::init(board.display);
    let mut leds = board.leds;

    let mut info = chip_info();
    // Before anything touches USB.
    let rom_usb = usb::snapshot();

    // The NAND driver puts its steps and registers on the debug rows. After
    // a failure they explain it, and stay (should USB fail too, `halt` lets
    // them take turns with the USB registers); otherwise they make room for
    // the chip and USB. (The computer gets the chip's ID and boot mode
    // anyway.)
    let mut flash = start_nand(&mut info).await;
    match flash {
        Flash::Ready(_) => {
            show_usb_registers(&rom_usb);
            show_chip(&info);
        }
        Flash::Missing(_) => leds.set(Led::Red, true),
    }

    // The USB row is the driver's; `serve` replaces this with its own state.
    show(
        Row::Command,
        format_args!("taking USB over from the boot ROM"),
    );
    let mut link = match with_timeout(USB_TIME, usb::Usb::take_over(info.soc_uid())).await {
        Ok(Ok(usb)) => Paced(usb),
        Ok(Err(error)) => {
            show(Row::Error, format_args!("USB: {}", error.0));
            match halt(&mut leds, &flash, &rom_usb).await {}
        }
        Err(_) => {
            let seconds = USB_TIME.as_secs();
            show(Row::Error, format_args!("USB set-up took over {seconds} s"));
            match halt(&mut leds, &flash, &rom_usb).await {}
        }
    };

    // Safety: the only references to these buffers.
    let memory = unsafe { &mut *MEMORY.0.get() };
    let erases = unsafe { &mut *ERASES.0.get() };
    let unfinished = unsafe { &mut *UNFINISHED.0.get() };
    let buffers = Buffers {
        block: &mut memory.block,
        page: &mut memory.page,
        reply: &mut memory.reply,
        erases,
        unfinished,
    };
    let mut ui = Activity {
        screen: ScreenUi,
        leds,
        blinked: Instant::now(),
    };
    let Finish::Restart = serve(&mut link, &mut flash, &mut ui, &info, buffers).await;

    let Paced(usb) = link;
    if with_timeout(SHUT_DOWN_TIME, usb.shut_down()).await.is_err() {
        show(
            Row::Error,
            format_args!("USB did not shut down, restarting anyway"),
        );
    }
    // After USB, the boot ROM's recovery mode hangs: start the program in the
    // flash instead.
    system::restart_into_flash();
}

/// The USB link, with a short pause after a failed receive. `serve` asks for
/// the next command right away, so a driver that failed without waiting
/// (while the cable is out, say) would keep every other task from running,
/// the watchdog's too.
struct Paced(usb::Usb);

impl Link for Paced {
    async fn receive(&mut self, buf: &mut [u8], wait: Wait) -> Result<usize, LinkError> {
        let result = self.0.receive(buf, wait).await;
        if result.is_err() {
            Timer::after(RETRY).await;
        }
        result
    }

    async fn receive_block(&mut self, buf: &mut [u8]) -> Result<usize, LinkError> {
        let result = self.0.receive_block(buf).await;
        if result.is_err() {
            Timer::after(RETRY).await;
        }
        result
    }

    async fn send(&mut self, data: &[u8], wait: Wait) -> Result<(), LinkError> {
        self.0.send(data, wait).await
    }
}

/// Stops for good, after USB failed; the reason is on the screen already.
/// The computer times out and tells the user to look at the screen. Shift,
/// then On still turns the calculator off: the framework watches the keys.
async fn halt(leds: &mut Leds, flash: &Flash, rom_usb: &[(&'static str, u32)]) -> Infallible {
    leds.set(Led::Red, true);
    match flash {
        // The USB registers as the boot ROM left them are on the debug rows.
        Flash::Ready(_) => {
            show(
                Row::Command,
                format_args!("stopped. Shift, then On: turn off"),
            );
            core::future::pending().await
        }
        // The debug rows explain the NAND's failure. The USB registers are
        // needed too, but there is no room for both.
        Flash::Missing(_) => {
            show(
                Row::Command,
                format_args!("stopped. Below: NAND, USB in turn"),
            );
            take_turns(rom_usb).await
        }
    }
}

/// The NAND's findings on the debug rows, and every few seconds the USB
/// registers as the boot ROM left them on rows 0 to 3 instead. Rows 4 and 5
/// keep the details of the NAND's failure.
async fn take_turns(rom_usb: &[(&'static str, u32)]) -> Infallible {
    let nand = screen::DebugRows::now();
    loop {
        Timer::after(TURN).await;
        show_usb_registers(rom_usb);
        Timer::after(TURN).await;
        nand.redraw();
    }
}

/// What the chip says about itself: its unique ID, how it booted, why it
/// reset. The rest of [`Info`] comes from the NAND.
fn chip_info() -> Info {
    if regs::read(CCM_CCGR2) & OCOTP_CLOCK != OCOTP_CLOCK {
        regs::modify(CCM_CCGR2, 0, OCOTP_CLOCK);
        regs::dsb();
    }
    Info {
        version: VERSION,
        ocotp_cfg0: regs::read(OCOTP_CFG0),
        ocotp_cfg1: regs::read(OCOTP_CFG1),
        sbmr2: regs::read(SRC_SBMR2),
        srsr: regs::read(SRC_SRSR),
        build: BUILD,
        ..Info::default()
    }
}

/// Which sources this helper was built from (`Info::build`): `helper/build.sh`
/// hands their hash to the build. All zero when it was built otherwise.
const BUILD: [u8; 8] = prime_protocol::build_id(option_env!("PRIME_HELPER_SOURCES"));

/// The chip ID as backups store it (`soc-uid`: CFG1, then CFG0), so that it
/// can be compared with a backup's header; the boot mode and reset reason.
fn show_chip(info: &Info) {
    let uid = info.soc_uid();
    show(
        Row::Debug(4),
        format_args!("soc-uid {uid:016X} (fuses CFG1, CFG0)"),
    );
    let (sbmr2, srsr) = (info.sbmr2, info.srsr);
    show(
        Row::Debug(5),
        format_args!("SRC SBMR2 {sbmr2:08X}  SRSR {srsr:08X}"),
    );
}

/// The USB registers as the boot ROM left them, two to a line, on debug rows
/// 0 to 3.
fn show_usb_registers(registers: &[(&'static str, u32)]) {
    for (n, pair) in registers.chunks(2).take(4).enumerate() {
        show(Row::Debug(n as u8), format_args!("{}", Registers(pair)));
    }
}

/// Names and values: "USBCMD 00080001  USBSTS 00000088". Empty names are
/// left out.
struct Registers<'a>(&'a [(&'static str, u32)]);

impl fmt::Display for Registers<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let mut separator = "";
        for (name, value) in self.0.iter().filter(|(name, _)| !name.is_empty()) {
            write!(f, "{separator}{name} {value:08X}")?;
            separator = "  ";
        }
        Ok(())
    }
}

/// The NAND, or why it can't be read: then every read fails with that
/// error, and `Info::nand_error` tells the computer.
enum Flash {
    Ready(nand::Nand),
    Missing(NandError),
}

impl RawNand for Flash {
    async fn read_page(&mut self, page: u32, buf: &mut [u8]) -> Result<(), NandError> {
        match self {
            Flash::Ready(nand) => nand.read_page(page, buf).await,
            Flash::Missing(error) => Err(*error),
        }
    }

    async fn erase_block(&mut self, block: u32) -> Result<Done, NandError> {
        match self {
            Flash::Ready(nand) => nand.erase_block(block).await,
            Flash::Missing(error) => Err(*error),
        }
    }

    async fn program_page(&mut self, page: u32, data: &[u8]) -> Result<Done, NandError> {
        match self {
            Flash::Ready(nand) => nand.program_page(page, data).await,
            Flash::Missing(error) => Err(*error),
        }
    }
}

/// Sets the NAND up and fills in its part of `info`. Without a NAND the
/// helper still goes on to USB, so that the computer learns why.
async fn start_nand(info: &mut Info) -> Flash {
    show(Row::Command, format_args!("setting up the NAND"));
    let error = match with_timeout(NAND_TIME, nand::Nand::init()).await {
        Ok(Ok(nand)) => {
            info.nand_id = nand.id();
            info.nand_status = nand.status();
            info.geometry = Geometry::from_id(&info.nand_id).unwrap_or_default();
            show_nand(info);
            screen::set_nand_blocks(info.geometry.blocks);
            return Flash::Ready(nand);
        }
        Ok(Err(error)) => {
            let code = error.0;
            show(
                Row::Nand,
                format_args!("not usable: {} (error {code})", nand::describe(error)),
            );
            error
        }
        Err(_) => {
            // The NAND row keeps the driver's last step: where it got stuck.
            let seconds = NAND_TIME.as_secs();
            show(
                Row::Error,
                format_args!("NAND set-up took over {seconds} s"),
            );
            NAND_TOO_SLOW
        }
    };
    info.nand_error = error.0.into();
    Flash::Missing(error)
}

/// The chip's ID and status, and its layout.
fn show_nand(info: &Info) {
    let (id, status, g) = (Hex(&info.nand_id), info.nand_status, info.geometry);
    if !g.is_known() {
        show(
            Row::Nand,
            format_args!("ID {id}, status {status:02x}\nlayout unknown: reads refused"),
        );
        return;
    }
    show(
        Row::Nand,
        format_args!(
            "ID {id}, status {status:02x}\n{} blocks of {} x {}+{} bytes",
            g.blocks, g.pages_per_block, g.page_size, g.oob_size
        ),
    );
    if g.chunk() > BUFFER {
        show(
            Row::Error,
            format_args!("a NAND block is too big for the buffer"),
        );
    }
}

/// Bytes in hex, as Linux shows NAND IDs: "ad dc 90 95".
struct Hex<'a>(&'a [u8]);

impl fmt::Display for Hex<'_> {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (n, byte) in self.0.iter().enumerate() {
            let separator = if n == 0 { "" } else { " " };
            write!(f, "{separator}{byte:02x}")?;
        }
        Ok(())
    }
}

/// Shows what `serve` does on the screen and on the LEDs: blue blinks while
/// blocks go out or come in, red stays on once something failed. While the
/// helper is unlocked, Shift and On don't turn the calculator off, so that
/// no block is left half written (`PLAN.md` rule 3).
struct Activity {
    screen: ScreenUi,
    leds: Leds,
    blinked: Instant,
}

impl Activity {
    fn blink(&mut self) {
        if self.blinked.elapsed() >= BLINK {
            self.leds.toggle(Led::Blue);
            self.blinked = Instant::now();
        }
    }
}

impl Ui for Activity {
    fn event(&mut self, event: Event) {
        match event {
            Event::Unlocked => system::set_shift_on_turns_off(false),
            Event::Locked => system::set_shift_on_turns_off(true),
            Event::Read { .. } => self.blink(),
            Event::ReadError { .. } => self.leds.set(Led::Red, true),
            Event::Block { kind, result, .. } => {
                self.blink();
                // A check that finds a mark has done its job.
                let found = kind == Kind::Check && result.status == Status::MarkedBad;
                if result.status != Status::Ok && !found {
                    self.leds.set(Led::Red, true);
                }
            }
            _ => self.leds.set(Led::Blue, false),
        }
        self.screen.event(event);
    }
}
