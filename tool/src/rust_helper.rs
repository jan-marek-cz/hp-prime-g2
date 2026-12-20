//! The helper: `prime`'s own program for the calculator (`../helper`), for
//! `prime backup`, `prime restore`, `prime install` and `prime write-test`.
//! Restore and install write through `rust_write.rs`.
//!
//! `prime` starts it from RAM through recovery mode, the way `prime flash`
//! starts a program. It then shows up on USB as a device of its own and
//! answers the commands of `prime_protocol`: which NAND it found, and the
//! NAND's blocks, raw (data and spare bytes in the order they are on the chip,
//! no ECC), each with a CRC-32. For a backup every page is turned into
//! Linux's raw view (`nand::LINUX`), as backup files hold it (`format.rs`).
//! Erasing and writing need an unlock right before each command, and the
//! helper answers each block with a [`BlockResult`].

use std::borrow::Cow;
use std::env;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use nusb::DeviceInfo;
use prime_protocol::{
    BlockResult, Command, Geometry as NandGeometry, HEADER_LEN, Header, INFO_LEN, Info, PID,
    RESULT_LEN, RESULT_UNREADABLE, Status, Trailer, VERSION, VID, WRITE_FCB, WriteTrailer,
    build_id, crc32,
};

use crate::Result;
use crate::flash;
use crate::format::{Geometry, consecutive};
use crate::nand::LINUX;
use crate::tree;
use crate::usb::{self, UsbLink};
use crate::util::{plural, times, work_dir, wrapped};
use crate::uuu;

/// The helper's boot image, built by `helper/build.sh` and kept with the
/// sources.
pub const IMAGE: &[u8] = include_bytes!("../../helper/prime-helper.imx");
const IMAGE_NAME: &str = "prime-helper.imx";

/// The build ID that the helper in [`IMAGE`] reports (`Info::build`): the
/// start of the hash of the sources it was built from, which
/// `helper/build.sh` recorded next to the image (`build.rs`). All zero if
/// the record is not about this image.
pub const HELPER_BUILD: [u8; 8] = build_id(Some(env!("PRIME_HELPER_BUILD")));

/// How long to look for a calculator before uuu waits for one: time enough
/// to get it into recovery mode.
const LOOK_TIMEOUT: Duration = Duration::from_secs(60);
const LOOK_AGAIN: Duration = Duration::from_millis(300);
/// From `uuu SDP: boot` until the helper is on USB. It sets up the screen
/// and the NAND first, about a second.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to look for recovery mode at the end of a command. It shows up on
/// USB a few seconds after a restart.
const REPORT_TIMEOUT: Duration = Duration::from_secs(10);
/// For the answer to a command. The helper answers right away.
const REPLY_TIMEOUT: Duration = Duration::from_secs(5);
/// For each block: the helper reads its 64 pages, then sends them.
const BLOCK_TIMEOUT: Duration = Duration::from_secs(10);
/// What `Info` is read with: more than it needs, so that a newer helper's
/// longer answer still comes in whole and its version can be told.
const INFO_READ: usize = 4096;

/// The USB connection, as [`RustHelper`] uses it. A trait, so that the tests
/// can put the helper's own command loop (`prime_protocol::device::serve`)
/// behind it instead of a calculator.
pub trait Transport {
    /// Send one transfer (a command) to the helper.
    fn send(&mut self, data: &[u8]) -> Result<()>;

    /// The next transfer from the helper, at most `max` bytes. `max` is a
    /// multiple of 512 and larger than what is expected, so that the
    /// transfer ends with a short packet (see [`read_size`]). `ahead` says
    /// how many more transfers of the same size come right after this one:
    /// the USB side may ask for them already, so that the helper never waits.
    fn receive(&mut self, max: usize, ahead: usize, timeout: Duration) -> Result<Vec<u8>>;

    /// Drop whatever is queued for the current command, here and on the
    /// helper ([`prime_protocol::REQUEST_RESET`]), and start the connection
    /// over (on USB: both endpoints, data toggles included). The helper then
    /// waits for the next command.
    fn reset(&mut self) -> Result<()>;
}

/// What to read a transfer of `expected` bytes with: a multiple of 512, the
/// high-speed packet size, and larger than `expected`. Every transfer from
/// the helper ends with a short packet, a zero-length one if needed; with
/// room to spare, that packet ends this transfer and not the next one.
pub fn read_size(expected: usize) -> usize {
    (expected / 512 + 1) * 512
}

/// An error that says itself what to do next. Running the same command
/// again would not help, so `main` adds no advice of its own.
#[derive(Debug)]
pub struct Advice(pub String);

impl std::fmt::Display for Advice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Advice {}

/// What the helper found of the NAND rules it out: it could not set the
/// NAND up, or it is another chip, or another layout, than the Prime G2's.
/// Ends with "Nothing was read or written."; what to do next depends on the
/// command. `main` adds [`AFTER_NAND_REFUSED`]; a test that writes stops
/// there, and keeps what the calculator's screen shows (RESET would clear
/// it).
#[derive(Debug)]
pub struct NandRefused(pub String);

impl std::fmt::Display for NandRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for NandRefused {}

/// A page that the helper could not read, in a block it sent: a fault of the
/// NAND or of its driver, not of the connection. A check of what was written
/// counts it as a failure, like a byte that differs.
#[derive(Debug)]
pub struct ReadFailed {
    pub block: u32,
    /// The page in the block.
    pub page: u32,
    /// The helper's NAND error code (`nand::describe` in the helper).
    pub code: u16,
    /// The page's number on the NAND.
    nand_page: u64,
}

impl std::fmt::Display for ReadFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "block {}, page {} (page {} of the NAND) could not be read:\n\
             the helper's NAND error {}. The calculator's screen may say more.",
            self.block, self.page, self.nand_page, self.code
        )
    }
}

impl std::error::Error for ReadFailed {}

/// The helper refused to restart the calculator ([`Status::Unfinished`]): a
/// command that writes, of this `prime` or an earlier one, did not finish all
/// its blocks, so the flash may hold a half-written program (`PLAN.md` rule
/// 13).
#[derive(Debug)]
pub struct Unfinished;

impl std::fmt::Display for Unfinished {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&status_text(Status::Unfinished))
    }
}

impl std::error::Error for Unfinished {}

/// Where the helper that answers comes from: which one `prime` expects, and
/// the advice when it is another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// It already ran on the calculator, started by an earlier `prime`.
    Running,
    /// This `prime` just started the one built into it.
    Started,
    /// `PRIME_HELPER_IMAGE` names a helper to try out, from any sources (see
    /// [`image`]): this `prime` just started it, or found a helper running
    /// while it is set. Any build ID goes.
    Custom(String),
}

/// The helper, running on the calculator, and what it found there.
pub struct RustHelper<T: Transport> {
    link: T,
    pub info: Info,
    /// The NAND's layout, as backups store it.
    pub geometry: Geometry,
}

impl<T: Transport> RustHelper<T> {
    /// Start a session: drop whatever an earlier run left half done, then
    /// ask the helper what it found. Fails unless it is a helper of this
    /// protocol version, the one built into `prime` ([`HELPER_BUILD`]; any
    /// for [`Origin::Custom`]), with a NAND `prime` can make a backup of.
    /// `origin`: who started the helper.
    pub fn connect(mut link: T, origin: &Origin) -> Result<RustHelper<T>> {
        let what = "asking the helper what it found";
        link.reset()
            .map_err(|e| format!("{what}: starting the connection over: {e}"))?;
        link.send(&Command::Info.encode())
            .map_err(|e| format!("{what}: sending the command: {e}"))?;
        let reply = link
            .receive(INFO_READ, 0, REPLY_TIMEOUT)
            .map_err(|e| format!("{what}: {e}"))?;
        let header = reply_header(&reply, what)?;
        // Check the version before the lengths: another version may have
        // another `Info`.
        let mut body = reply[HEADER_LEN..].to_vec();
        body.resize(body.len().max(INFO_LEN), 0);
        let info = Info::decode(&body).map_err(|_| not_the_helper(&reply))?;
        if info.version != VERSION {
            return Err(other_version(info.version, origin).into());
        }
        if header.length as usize != INFO_LEN || reply.len() != HEADER_LEN + INFO_LEN {
            return Err(not_the_helper(&reply).into());
        }
        if let Some(refusal) = build_refusal(&info.build, &HELPER_BUILD, origin) {
            return Err(refusal.into());
        }
        let geometry = geometry(&info)?;
        Ok(RustHelper {
            link,
            info,
            geometry,
        })
    }

    /// For the tests: act as if the NAND ended after `blocks` blocks, so that
    /// a whole copy takes a few blocks and not 512 MiB.
    #[cfg(test)]
    pub fn pretend_blocks(&mut self, blocks: u32) {
        self.info.geometry.blocks = blocks;
        self.geometry.blocks = blocks;
    }

    /// The chip's unique ID, as backups store it (as Linux prints it).
    pub fn soc_uid(&self) -> Option<String> {
        let uid = self.info.soc_uid();
        (uid != 0).then(|| format!("{uid:016X}"))
    }

    /// Notes for the backup header: what made the backup, and what it found
    /// of the NAND.
    pub fn notes(&self) -> Vec<(String, String)> {
        vec![
            (
                "helper".to_owned(),
                format!("prime-helper (Rust), protocol {VERSION}, raw reads without ECC"),
            ),
            ("nand-id".to_owned(), spaced_hex(&self.info.nand_id)),
            ("nand-status".to_owned(), self.nand_status()),
        ]
    }

    /// The NAND's status byte after its reset (READ STATUS), in words. Bit 7
    /// is 1 only when the chip is not write-protected. The helper holds the
    /// chip's WP# pin low, so a 0 there shows that the pin reaches the chip;
    /// writing relies on that.
    pub fn nand_status(&self) -> String {
        status_words(self.info.nand_status)
    }

    /// Read `count` blocks from block `first` on. `each` gets every block in
    /// Linux's raw view, as backup files hold it, in order. Each block is
    /// checked: its number, the helper's status for its pages, and the CRC-32
    /// of its raw pages.
    pub fn read_blocks(
        &mut self,
        first: u32,
        count: u32,
        mut each: impl FnMut(u32, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        self.guarded(|helper| helper.try_read_blocks(first, count, false, &mut each))
    }

    /// Like [`RustHelper::read_blocks`], with the pages in the order they
    /// are on the chip, as the helper sends them and writes them.
    pub fn read_chip_blocks(
        &mut self,
        first: u32,
        count: u32,
        mut each: impl FnMut(u32, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        self.guarded(|helper| helper.try_read_blocks(first, count, true, &mut each))
    }

    /// Runs `f`. After an error the helper may still be busy with the
    /// command: stop it, so that the next command starts clean. (A block it
    /// has begun to erase or write, it finishes first.) The first error is
    /// the one to tell.
    fn guarded<R>(&mut self, f: impl FnOnce(&mut Self) -> Result<R>) -> Result<R> {
        let result = f(self);
        if result.is_err() {
            let _ = self.link.reset();
        }
        result
    }

    fn try_read_blocks(
        &mut self,
        first: u32,
        count: u32,
        chip_order: bool,
        each: &mut impl FnMut(u32, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let g = self.info.geometry;
        if count == 0 || first.checked_add(count).is_none_or(|end| end > g.blocks) {
            return Err(format!("internal: blocks {first}+{count} are not on the NAND").into());
        }
        let what = format!("reading blocks {first} to {}", first + count - 1);
        self.link
            .send(&Command::ReadBlocks { first, count }.encode())
            .map_err(|e| format!("{what}: sending the command: {e}"))?;
        let reply = self
            .link
            .receive(read_size(HEADER_LEN), 0, REPLY_TIMEOUT)
            .map_err(|e| format!("{what}: {e}"))?;
        let header = reply_header(&reply, &what)?;
        if reply.len() != HEADER_LEN {
            return Err(format!(
                "{what}: the helper's answer has {} bytes, expected {HEADER_LEN}",
                reply.len()
            )
            .into());
        }
        let expected = g.chunk() as u64 * count as u64;
        if header.length as u64 != expected {
            return Err(format!(
                "{what}: the helper announced {} bytes, expected {expected}",
                header.length
            )
            .into());
        }
        let size = read_size(g.chunk());
        for (i, block) in (first..first + count).enumerate() {
            let ahead = (count - 1) as usize - i;
            let data = self
                .link
                .receive(size, ahead, BLOCK_TIMEOUT)
                .map_err(|e| format!("block {block}: {e}"))?;
            let pages = self.checked_pages(block, &data)?;
            let block_data = if chip_order {
                pages.to_vec()
            } else {
                self.raw_view(pages)
            };
            each(block, block_data)?;
        }
        Ok(())
    }

    /// Check the transfer of one block: its pages.
    fn checked_pages<'d>(&self, block: u32, data: &'d [u8]) -> Result<&'d [u8]> {
        let g = self.info.geometry;
        if data.len() != g.chunk() {
            return Err(format!(
                "block {block}: {} bytes came from the helper, expected {}",
                data.len(),
                g.chunk()
            )
            .into());
        }
        let (pages, trailer) = data.split_at(g.raw_block());
        let trailer = Trailer::decode(trailer)
            .map_err(|_| format!("block {block}: the helper's data has no trailer at its end"))?;
        if trailer.block != block {
            return Err(format!(
                "block {block}: the helper sent block {} instead",
                trailer.block
            )
            .into());
        }
        if let Some((page, code)) = trailer.failed_page() {
            return Err(ReadFailed {
                block,
                page,
                code,
                nand_page: block as u64 * g.pages_per_block as u64 + page as u64,
            }
            .into());
        }
        if crc32(pages) != trailer.crc {
            return Err(format!(
                "block {block} was damaged on the way to the computer: its CRC-32 does not match"
            )
            .into());
        }
        Ok(pages)
    }

    /// A block's pages in Linux's raw view.
    fn raw_view(&self, pages: &[u8]) -> Vec<u8> {
        let g = self.info.geometry;
        let page_size = g.page_size as usize;
        let mut raw = Vec::with_capacity(pages.len());
        for page in pages.chunks(g.raw_page()) {
            raw.extend(LINUX.raw_from_physical(page, page_size));
        }
        raw
    }

    /// A block in Linux's raw view, as backups hold it, in the order its
    /// bytes are on the chip: what [`RustHelper::write_blocks`] takes.
    pub fn chip_order(&self, raw: &[u8]) -> Vec<u8> {
        let g = self.info.geometry;
        let page_size = g.page_size as usize;
        let mut pages = Vec::with_capacity(raw.len());
        for page in raw.chunks(g.raw_page()) {
            pages.extend(LINUX.physical_from_raw(page, page_size));
        }
        pages
    }

    /// The bad-block marks of `count` blocks from `first` on, as the helper
    /// checks them before it erases a block. Writes nothing.
    pub fn check_blocks(&mut self, first: u32, count: u32) -> Result<Vec<BlockResult>> {
        let what = format!("checking blocks {first} to {}", last(first, count));
        self.guarded(|helper| {
            helper.start_blocks(Command::CheckBlocks { first, count }, count, &what)?;
            (first..first + count)
                .map(|block| helper.block_result(block, REPLY_TIMEOUT, &what))
                .collect()
        })
    }

    /// Erase `count` blocks from `first` on. The helper stops at the first
    /// block that fails, whose result is then the last one.
    pub fn erase_blocks(&mut self, first: u32, count: u32) -> Result<Vec<BlockResult>> {
        let what = format!("erasing blocks {first} to {}", last(first, count));
        self.guarded(|helper| {
            helper.unlock()?;
            helper.start_blocks(Command::EraseBlocks { first, count }, count, &what)?;
            let mut results = Vec::new();
            for block in first..first + count {
                let result = helper.block_result(block, BLOCK_TIMEOUT, &what)?;
                results.push(result);
                if result.status != Status::Ok {
                    break;
                }
            }
            Ok(results)
        })
    }

    /// Write `blocks`, each a whole block of raw pages in the order they are
    /// on the chip, from block `first` on. `fcb`: one of the boot ROM's FCB
    /// blocks 0-3, one at a time. The helper stops at the first block that
    /// fails, whose result is then the last one.
    pub fn write_blocks(
        &mut self,
        first: u32,
        blocks: &[Vec<u8>],
        fcb: bool,
    ) -> Result<Vec<BlockResult>> {
        let g = self.info.geometry;
        if let Some(wrong) = blocks.iter().find(|pages| pages.len() != g.raw_block()) {
            return Err(format!(
                "internal: {} bytes for a block of {}",
                wrong.len(),
                g.raw_block()
            )
            .into());
        }
        let count = u32::try_from(blocks.len()).map_err(|_| "internal: too many blocks")?;
        let what = format!("writing blocks {first} to {}", last(first, count));
        let flags = if fcb { u32::from(WRITE_FCB) } else { 0 };
        self.guarded(|helper| {
            helper.unlock()?;
            let command = Command::WriteBlocks { first, count, fcb };
            helper.start_blocks(command, count, &what)?;
            let mut results = Vec::new();
            for (block, pages) in (first..).zip(blocks) {
                // The helper takes the next block only after it answered the
                // one before (`PLAN.md` rule 8).
                let mut transfer = Vec::with_capacity(g.write_chunk());
                transfer.extend_from_slice(pages);
                transfer.extend(WriteTrailer::new(pages, block, flags).encode());
                helper.link.send(&transfer).map_err(|e| {
                    format!(
                        "{what}, block {block}: sending its {} bytes: {e}",
                        transfer.len()
                    )
                })?;
                let result = helper.block_result(block, BLOCK_TIMEOUT, &what)?;
                results.push(result);
                if result.status != Status::Ok {
                    break;
                }
            }
            Ok(results)
        })
    }

    /// Tells the helper which `blocks` this command of `prime` is about to
    /// write, all of them, before the first one is erased. Until each is
    /// written, the helper does not restart the calculator, also if the
    /// connection is lost between two write commands, and whatever else
    /// `prime` runs with it then (`PLAN.md` rule 13).
    pub fn announce(&mut self, blocks: &[u32]) -> Result<()> {
        self.guarded(|helper| {
            for (first, count) in consecutive(blocks, u32::MAX) {
                let what = format!("announcing blocks {first} to {}", last(first, count));
                helper.start_blocks(Command::Announce { first, count }, 0, &what)?;
            }
            Ok(())
        })
    }

    /// Allows the next command, and only it, to erase or write (`PLAN.md`
    /// rule 2). A refusal is [`Advice`]: the same command would be refused
    /// again.
    fn unlock(&mut self) -> Result<()> {
        let what = "unlocking the helper for writing";
        let soc_uid = self.info.soc_uid();
        self.link
            .send(&Command::Unlock { soc_uid }.encode())
            .map_err(|e| format!("{what}: {e}"))?;
        let reply = self
            .link
            .receive(read_size(HEADER_LEN), 0, REPLY_TIMEOUT)
            .map_err(|e| format!("{what}: {e}"))?;
        if Header::decode(&reply).is_ok_and(|header| header.status == Status::Locked) {
            return Err(Advice(LOCKED.to_owned()).into());
        }
        reply_header(&reply, what)?;
        if reply.len() != HEADER_LEN {
            return Err(format!(
                "unlocking the helper: its answer has {} bytes, expected {HEADER_LEN}",
                reply.len()
            )
            .into());
        }
        Ok(())
    }

    /// Sends a command about some blocks, and checks the header of its
    /// answer, which announces `results` [`BlockResult`]s.
    fn start_blocks(&mut self, command: Command, results: u32, what: &str) -> Result<()> {
        self.link
            .send(&command.encode())
            .map_err(|e| format!("{what}: sending the command: {e}"))?;
        let reply = self
            .link
            .receive(read_size(HEADER_LEN), 0, REPLY_TIMEOUT)
            .map_err(|e| format!("{what}: {e}"))?;
        let header = reply_header(&reply, what)?;
        let expected = u64::from(results) * RESULT_LEN as u64;
        if reply.len() != HEADER_LEN || u64::from(header.length) != expected {
            return Err(format!(
                "{what}: the helper's answer does not fit ({} bytes, announcing {})",
                reply.len(),
                header.length
            )
            .into());
        }
        Ok(())
    }

    /// The helper's result for `block`.
    fn block_result(&mut self, block: u32, timeout: Duration, what: &str) -> Result<BlockResult> {
        let reply = self
            .link
            .receive(read_size(RESULT_LEN), 0, timeout)
            .map_err(|e| format!("{what}, block {block}: {e}"))?;
        let result = match BlockResult::decode(&reply) {
            Ok(result) if reply.len() == RESULT_LEN => result,
            _ => return Err(format!("{what}, block {block}: {}", not_the_helper(&reply)).into()),
        };
        if result.block != block {
            return Err(format!(
                "{what}: the helper answered for block {} instead of {block}",
                result.block
            )
            .into());
        }
        Ok(result)
    }

    /// Have the helper restart the calculator, so that the program in the
    /// flash starts (normally the HP system). It answers first. It refuses
    /// while a block is left to write, or half written: [`Unfinished`].
    pub fn restart(&mut self) -> Result<()> {
        let what = "restarting the calculator";
        self.link
            .send(&Command::Restart.encode())
            .map_err(|e| format!("{what}: sending the command: {e}"))?;
        let reply = self
            .link
            .receive(read_size(HEADER_LEN), 0, REPLY_TIMEOUT)
            .map_err(|e| format!("{what}: {e}"))?;
        if Header::decode(&reply).is_ok_and(|header| header.status == Status::Unfinished) {
            return Err(Unfinished.into());
        }
        reply_header(&reply, what)?;
        Ok(())
    }

    /// The end of a command that did what it should: restart the calculator
    /// and say what it does then. `program` starts from the flash,
    /// `complete` says what was done: a restart that fails does not change
    /// that.
    pub fn finish(mut self, program: &str, complete: &str) {
        match self.restart() {
            Ok(()) => report_restart_into(program),
            Err(e) => println!("\n{}", self.not_restarted(e.as_ref(), complete)),
        }
    }

    /// What to say when the restart at the end failed with `e`, for
    /// [`RustHelper::finish`].
    fn not_restarted(&mut self, e: &(dyn std::error::Error + 'static), complete: &str) -> String {
        wrapped(&if e.is::<Unfinished>() {
            format!(
                "The helper did not restart the calculator, but {complete}. It refuses to restart \
                 because an earlier command did not finish all its blocks: the flash may hold a \
                 half-written program.\n\
                 If a `prime restore` or `prime install` was interrupted, run it again now: the \
                 helper still runs. Otherwise press RESET on the calculator's back."
            )
        } else {
            let next = self.leave();
            format!("The restart at the end did not work ({e}), but {complete}.\n{next}")
        })
    }

    /// What to do about the calculator when a command of `prime` is over and
    /// the helper runs on: RESET starts the program in the flash, but not
    /// while some command has left that half written.
    pub fn leave(&mut self) -> &'static str {
        match self.unfinished() {
            Some(0) => PRESS_RESET,
            Some(_) => NO_RESET,
            None => LOOK_AT_SCREEN,
        }
    }

    /// How many blocks are left to write, by what the helper says now
    /// ([`Info::unfinished`]). `None`: it does not answer.
    pub fn unfinished(&mut self) -> Option<u32> {
        self.link.send(&Command::Info.encode()).ok()?;
        let reply = self.link.receive(INFO_READ, 0, REPLY_TIMEOUT).ok()?;
        let info = Info::decode(reply.get(HEADER_LEN..)?).ok()?;
        Some(info.unfinished)
    }
}

/// [`RustHelper::leave`]: nothing is left to write.
const PRESS_RESET: &str = "\
To leave it at that, press RESET on the calculator's back: it then starts the program in its \
flash.";

/// [`RustHelper::leave`]: blocks are left to write.
const NO_RESET: &str = "\
Don't press RESET yet: an earlier command stopped half way through its writing, so the program \
in the flash may not start. Run that command again first.";

/// [`RustHelper::leave`]: the helper did not say. Its screen does.
const LOOK_AT_SCREEN: &str = "\
If the calculator's screen says that blocks are left to write, run the command that stopped half \
way again. Otherwise press RESET on its back: it then starts the program in its flash.";

/// After a restart was sent: say what the calculator does now. `program`
/// starts from the flash. Looks for recovery mode, which shows up on USB
/// within a few seconds if it comes, then for a helper that still runs. On a
/// real G2 recovery mode doesn't come: the helper clears the way to it that
/// Esc at the start takes, so the program in the flash starts; after the
/// tweezers the screen stays black until RESET.
fn report_restart_into(program: &str) {
    if uuu::wait_for_recovery_mode(REPORT_TIMEOUT) {
        println!(
            "\nThe calculator restarted into recovery mode. Press RESET on its back for\n\
             {program}, or start a program with `prime flash`."
        );
    } else if usb::present() {
        println!("\n{DID_NOT_RESTART}");
    } else {
        println!(
            "\nThe calculator restarted: {program} should start by itself. If the\n\
             screen stays black, press RESET on its back. The next `prime` command\n\
             needs recovery mode again (README.md, step 2)."
        );
    }
}

/// The helper said that it restarts, and is still on USB.
const DID_NOT_RESTART: &str = "\
The calculator did not restart: the helper still runs on it, and the next
command uses it as it is. Press RESET on its back: the calculator then starts
the program in its flash.";

/// For the start of a command, when an earlier one left `blocks` to write.
fn unfinished_note(blocks: u32) -> String {
    wrapped(&format!(
        "Note: an earlier command stopped half way through its writing, with {} left. The program \
         in the flash may not start now, so don't press RESET. Run that command again, if this is \
         not it: it writes what is still missing.",
        plural(blocks as usize, "block")
    ))
}

/// The last of `count` blocks from `first` on.
fn last(first: u32, count: u32) -> u32 {
    first.saturating_add(count.saturating_sub(1))
}

/// The header at the start of a reply, if it says Ok.
fn reply_header(reply: &[u8], what: &str) -> Result<Header> {
    let header = Header::decode(reply).map_err(|_| format!("{what}: {}", not_the_helper(reply)))?;
    if header.status == Status::Ok {
        return Ok(header);
    }
    let why = status_text(header.status);
    Err(format!("{what}: the helper refused: {why}").into())
}

/// What a status from the helper means, for a refused command and for a
/// block's result.
pub fn status_text(status: Status) -> String {
    let text = match status {
        Status::Ok => "done",
        Status::BadCommand => "it did not understand the command",
        Status::OutOfRange => "the blocks are not on its NAND",
        Status::NoNand => "it could not set up the NAND",
        Status::Internal => "its buffers are too small for this NAND",
        Status::Locked => "it is locked: wrong chip ID, or writing is off",
        Status::MarkedBad => "the block carries a bad-block mark",
        Status::BadTransfer => "the block's data did not arrive whole",
        Status::EraseFailed => "the chip reported a failed erase: the block went bad",
        Status::ProgramFailed => "the chip reported a failed program: the block went bad",
        Status::VerifyFailed => "the block did not read back as it should",
        Status::TooManyErases => "the block was erased too often in this session",
        Status::Unknown => {
            "the erase or program did not finish (the chip stayed busy, or the NAND \
             controller or its DMA failed): the block's state is unknown"
        }
        Status::WriteProtect => "the write protection did not follow WP#: writing is off",
        Status::Reserved => {
            "blocks 0-3 take only a copy of the boot ROM's table, one at a time, over \
             another copy or an erased block"
        }
        Status::Unfinished => {
            "blocks are left to write, so the flash may hold a half-written program: \
             it does not restart"
        }
        Status::Other(n) => return format!("status {n}"),
    };
    text.to_owned()
}

/// A block that failed, in words: what the helper says, and the details it
/// gives.
pub fn failure(result: &BlockResult) -> String {
    let mut details = Vec::new();
    if let Some(page) = result.page {
        details.push(format!("page {page}"));
    }
    // The chip's status wherever it was asked, 0x00 too.
    let asked = matches!(
        result.status,
        Status::EraseFailed | Status::ProgramFailed | Status::VerifyFailed | Status::WriteProtect
    );
    if asked || result.nand_status != 0 {
        details.push(format!("NAND status {:#04x}", result.nand_status));
    }
    if result.error != 0 {
        details.push(format!("the helper's NAND error {}", result.error));
    }
    details.push(format!(
        "erased {} since the helper started",
        times(result.erases)
    ));
    let what = if result.status == Status::MarkedBad && result.bits & RESULT_UNREADABLE != 0 {
        "page 0 or 1 could not be read for the bad-block mark".to_owned()
    } else {
        status_text(result.status)
    };
    format!("{what} ({})", details.join(", "))
}

/// See [`RustHelper::nand_status`].
fn status_words(status: u8) -> String {
    let what = match (status & 0x40 != 0, status & 0x80 != 0) {
        (false, _) => "not ready",
        (true, false) => "write-protected: WP# works",
        (true, true) => "not write-protected: WP# does not reach the chip",
    };
    format!("{status:#04x}, {what}")
}

fn not_the_helper(reply: &[u8]) -> String {
    format!(
        "the answer ({} bytes) is not one from prime's helper. The USB ID \
         {VID:04x}:{PID:04x} is shared by test devices: is another one plugged in?",
        reply.len()
    )
}

/// Why a helper of another protocol version can't be used, and what to do.
fn other_version(version: u16, origin: &Origin) -> Advice {
    Advice(match origin {
        Origin::Running => format!(
            "a different helper runs on the calculator: it speaks protocol {version}, this\n\
             prime speaks {VERSION}. Nothing was read or written. Press RESET on the\n\
             calculator's back, put it into recovery mode again (with the tweezers, if\n\
             Esc does not work), and run the same command: then prime starts its own\n\
             helper."
        ),
        // Starting it again would not help.
        Origin::Started => format!(
            "the helper prime started (the one built into prime) speaks protocol\n\
             {version}, but this prime speaks {VERSION}: the two were built from\n\
             different sources. Run `sh helper/build.sh`, then `sh tool/install.sh`.\n\
             Nothing was read or written. Press RESET on the calculator's back: it\n\
             then starts the program in its flash."
        ),
        Origin::Custom(path) => format!(
            "the helper speaks protocol {version}, but this prime speaks {VERSION}.\n\
             PRIME_HELPER_IMAGE is set, to\n  {path}\n\
             Point it to a helper built from the same sources as prime, or unset it.\n\
             Nothing was read or written. Then press RESET on the calculator's back,\n\
             put it into recovery mode again, and run the same command."
        ),
    })
}

/// "0bc1feed744db75a": a build ID as `helper/prime-helper.imx.sources`
/// starts.
pub fn build_hex(build: &[u8; 8]) -> String {
    build.iter().map(|b| format!("{b:02x}")).collect()
}

/// Why [`RustHelper::connect`] can't use a helper of the right protocol
/// version that reports the build `build`, when `prime` carries the build
/// `expected` ([`HELPER_BUILD`]), and what to do. Any build goes for one to
/// try out ([`Origin::Custom`]). A helper built without `helper/build.sh`
/// reports zeros, never the build of one that `prime` carries.
fn build_refusal(build: &[u8; 8], expected: &[u8; 8], origin: &Origin) -> Option<Advice> {
    if matches!(origin, Origin::Custom(_)) {
        None
    } else if *expected == [0; 8] {
        Some(unknown_build())
    } else {
        (build != expected).then(|| other_build(build, expected, origin))
    }
}

/// `prime` was built while its helper image did not match the image's
/// record: it carries no build ID ([`HELPER_BUILD`] is zeros), so it can't
/// tell its own helper from another one.
fn unknown_build() -> Advice {
    Advice(format!(
        "this prime can't tell which helper it carries: when it was built,\n\
         {} was not the image its record\n\
         ({}) describes. Run `sh helper/build.sh`, then\n\
         `sh tool/install.sh`. Nothing was read or written. Press RESET on the\n\
         calculator's back: it then starts the program in its flash.",
        tree::IMAGE,
        tree::RECORD
    ))
}

/// Why a helper of the right protocol version but another build than
/// `expected` can't be used, and what to do.
fn other_build(build: &[u8; 8], expected: &[u8; 8], origin: &Origin) -> Advice {
    let (theirs, ours) = (build_hex(build), build_hex(expected));
    Advice(match origin {
        Origin::Started => format!(
            "the helper prime started (the one built into prime) reports the build\n\
             {theirs}, but prime's record of it says {ours}:\n\
             helper/build.sh did not make the two together. Run `sh helper/build.sh`,\n\
             then `sh tool/install.sh`. Nothing was read or written. Press RESET on the\n\
             calculator's back: it then starts the program in its flash."
        ),
        _ => format!(
            "a different helper runs on the calculator: it reports the build\n\
             {theirs}, but the one built into this prime is {ours}.\n\
             Nothing was read or written. Press RESET on the calculator's back, put it\n\
             into recovery mode again (with the tweezers, if Esc does not work), and run\n\
             the same command: then prime starts its own helper."
        ),
    })
}

/// The Prime G2's NAND, by the first four bytes of its ID: the Hynix
/// H27U4G8F2DTR. (The fifth byte is left out: it is not certain.)
const PRIME_G2_NAND: [u8; 4] = [0xad, 0xdc, 0x90, 0x95];

/// The NAND's layout from what the helper found, if `prime` can make a
/// backup of this NAND.
///
/// Only of the Prime G2's own chip. `nand::LINUX`, the order in which backup
/// files hold the bytes of a raw page, holds for it alone: Linux picks that
/// order (its ECC layout) by the chip's ECC requirement (NXP's Linux 4.14,
/// `common_nfc_set_geometry`). For another chip it would be another one, and
/// a backup made here would not be in the format it claims, with nothing to
/// show it. The layout has to be the one the chip's ID gives, the number of
/// blocks too: that is the size of the backup.
fn geometry(info: &Info) -> Result<Geometry> {
    let id = spaced_hex(&info.nand_id);
    if info.nand_error != 0 {
        return Err(NandRefused(format!(
            "the helper could not set up the NAND: error code {}\n\
             (NAND ID {id}). The calculator's screen says more.\n\
             Nothing was read or written.",
            info.nand_error
        ))
        .into());
    }
    if info.nand_id[..4] != PRIME_G2_NAND {
        return Err(NandRefused(format!(
            "the calculator's NAND answers {id}, not ad dc 90 95\n\
             like the Prime G2's Hynix H27U4G8F2DTR. prime knows only that chip: the\n\
             order of the bytes in a backup depends on it. Nothing was read or written."
        ))
        .into());
    }
    let g = info.geometry;
    if NandGeometry::from_id(&info.nand_id) != Some(g) {
        return Err(NandRefused(format!(
            "the helper reports a NAND layout that does not fit its chip\n\
             (ID {id}):\n  \
             {} pages of {} + {} bytes in a block, {} blocks.\n\
             Nothing was read or written.",
            g.pages_per_block, g.page_size, g.oob_size, g.blocks
        ))
        .into());
    }
    Ok(Geometry {
        page_size: g.page_size,
        oob_size: g.oob_size,
        block_size: g.page_size * g.pages_per_block,
        blocks: g.blocks,
    })
}

/// "ad dc 90 95"
pub fn spaced_hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The boot image to start: `$PRIME_HELPER_IMAGE`, an ELF file or an `.imx`
/// boot image (to try a helper out without reinstalling `prime`; not for
/// writing, see [`check_build`]), or the one built into `prime`. Also says
/// where it is from.
fn image() -> Result<(Cow<'static, [u8]>, Origin)> {
    let Some(path) = custom_image() else {
        return Ok((Cow::Borrowed(IMAGE), Origin::Started));
    };
    let path = Path::new(&path);
    let bytes =
        fs::read(path).map_err(|e| format!("PRIME_HELPER_IMAGE: {}: {e}", path.display()))?;
    let image = if bytes.starts_with(b"\x7fELF") {
        flash::elf_to_image(&bytes)?
    } else if bytes.starts_with(&flash::IVT_HEADER) {
        bytes
    } else {
        return Err(format!(
            "PRIME_HELPER_IMAGE: {} is neither a boot image nor an ELF file",
            path.display()
        )
        .into());
    };
    Ok((
        Cow::Owned(image),
        Origin::Custom(path.display().to_string()),
    ))
}

/// `$PRIME_HELPER_IMAGE`, a helper to try out, if it is set and not empty.
fn custom_image() -> Option<std::ffi::OsString> {
    env::var_os("PRIME_HELPER_IMAGE").filter(|path| !path.is_empty())
}

/// The repository `prime` was built from.
fn repo() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("prime's sources are in a repository")
}

/// Before `prime` writes to the calculator: it must have been installed by
/// `tool/install.sh` (built from nothing, see `build.rs`), from the sources
/// as they are now, with a helper image built from them too ([`tree`]); and
/// it starts only that helper (no `PRIME_HELPER_IMAGE`). A `prime` installed
/// before the sources last changed would write with older code, or start an
/// older helper; one built while the image did not match the helper's
/// sources (other than release builds only warn) would start a helper that
/// nobody checked. A refusal is [`Advice`], given before anything is done on
/// the calculator.
pub fn check_build() -> Result<()> {
    check_build_at(&Build {
        repo: repo(),
        built: env!("PRIME_BUILD"),
        fresh: env!("PRIME_FRESH") == "yes",
        custom: custom_image().is_some(),
    })
}

/// A `prime` as [`check_build_at`] checks it.
struct Build<'a> {
    /// The repository it was built from.
    repo: &'a Path,
    /// Its `PRIME_BUILD`: the hash of what it was built from ([`tree::build`]).
    built: &'a str,
    /// Whether `tool/install.sh` built it (`PRIME_FRESH`).
    fresh: bool,
    /// Whether `PRIME_HELPER_IMAGE` is set.
    custom: bool,
}

/// What `prime` says when [`check_build`] lets it write: which sources it
/// was built from. "tool/install.sh installed it from the sources in ...".
pub fn installed() -> String {
    format!(
        "tool/install.sh installed it from the sources in\n  {}\nas they are now.",
        repo().display()
    )
}

/// [`check_build`] for `prime`.
fn check_build_at(prime: &Build) -> Result<()> {
    let repo = prime.repo.display();
    let why = if prime.custom {
        "PRIME_HELPER_IMAGE is set: prime writes only with the helper built into\n\
         it. Unset it (`unset PRIME_HELPER_IMAGE`), then run the same command."
            .to_owned()
    } else if !prime.repo.join(tree::RECORD).is_file() {
        format!(
            "this prime can't find the sources it was built from:\n  {repo}\n\
             so it can't tell whether it is up to date. Install it again from where\n\
             they are now: `sh tool/install.sh` there."
        )
    } else if !prime.fresh {
        format!(
            "this prime was not installed by tool/install.sh, which builds it from\n\
             nothing: `cargo install` may reuse older parts of an earlier build.\n\
             Install it again: `sh tool/install.sh` in\n  {repo}\n\
             then run the same command."
        )
    } else if !tree::helper_image(prime.repo).1 {
        format!(
            "{} was not built from the helper's sources as\n\
             they are now ({} does not match them).\n\
             Run `sh helper/build.sh`, then `sh tool/install.sh`, then the same command.",
            tree::IMAGE,
            tree::RECORD
        )
    } else if tree::build(prime.repo) != prime.built {
        format!(
            "this prime was built from other sources than\n  {repo}\n\
             holds now: they changed since. Install it again: `sh tool/install.sh`\n\
             there, then run the same command."
        )
    } else {
        return Ok(());
    };
    Err(Advice(format!("{why}\nNothing was done on the calculator.")).into())
}

/// What runs on the calculator, as far as USB shows it.
#[derive(Debug, PartialEq, Eq)]
enum OnUsb<D> {
    /// The helper, since an earlier command.
    Helper(D),
    /// The boot ROM, in recovery mode.
    Recovery,
    Nothing,
}

/// Looks for a calculator on USB, for at most `timeout`, and says what to do
/// if none is there at once. After the cable was out, a helper that runs on
/// takes a moment to show up again. uuu, which waits for recovery mode only,
/// would never see it.
fn look<D>(
    helper: impl Fn() -> Result<Option<D>>,
    recovery: impl Fn() -> bool,
    timeout: Duration,
) -> Result<OnUsb<D>> {
    let start = Instant::now();
    let mut said = false;
    loop {
        if let Some(device) = helper()? {
            return Ok(OnUsb::Helper(device));
        }
        if recovery() {
            return Ok(OnUsb::Recovery);
        }
        if start.elapsed() >= timeout {
            return Ok(OnUsb::Nothing);
        }
        if !said {
            println!("\n{}", nothing_yet());
            said = true;
        }
        thread::sleep(LOOK_AGAIN);
    }
}

/// Start the helper on the calculator (needs recovery mode), or use the one
/// that already runs there, and ask it what it found. Says what to do on the
/// calculator, if anything.
pub fn start() -> Result<RustHelper<UsbLink>> {
    let (device, origin) = match look(usb::find, uuu::recovery_mode, LOOK_TIMEOUT)? {
        OnUsb::Helper(device) => {
            println!("\nThe helper already runs on the calculator, using it ...");
            let origin = match custom_image() {
                Some(path) => Origin::Custom(Path::new(&path).display().to_string()),
                None => Origin::Running,
            };
            (device, origin)
        }
        OnUsb::Recovery => boot()?,
        OnUsb::Nothing => {
            println!("\n{NOT_THERE}");
            boot()?
        }
    };
    let helper = RustHelper::connect(usb::open(&device)?, &origin)?;
    let g = helper.info.geometry;
    println!(
        "The helper found the NAND: ID {}, {} blocks of {} pages of {} + {} bytes.\n\
         Its status: {}.\n\
         Chip ID {}.",
        spaced_hex(&helper.info.nand_id[..4]),
        g.blocks,
        g.pages_per_block,
        g.page_size,
        g.oob_size,
        helper.nand_status(),
        helper.soc_uid().as_deref().unwrap_or("unknown"),
    );
    if helper.info.unfinished > 0 {
        println!("\n{}", unfinished_note(helper.info.unfinished));
    }
    Ok(helper)
}

/// Start the helper from RAM, like `prime flash` starts a program, and wait
/// for it on USB.
fn boot() -> Result<(DeviceInfo, Origin)> {
    let (image, origin) = image()?;
    let from = match &origin {
        Origin::Custom(path) => path.as_str(),
        _ => "the one built into prime",
    };
    let dir = work_dir()?;
    fs::write(dir.join(IMAGE_NAME), &image)?;
    // A device of someone else's on the shared USB ID, or a helper whose
    // name the system could not read: either is left alone.
    if let Some(note) = usb::strangers_note() {
        println!("\n{note}");
    }
    println!(
        "\nStarting the helper on the calculator ({from}) ...\n{}{IF_STUCK}",
        uuu::sudo_note()
    );
    uuu::run(&dir, &["SDP:", "boot", "-f", IMAGE_NAME])?;
    println!("Waiting for the helper on USB ...");
    let hint = if cfg!(target_os = "macos") {
        "If macOS asks whether to allow the accessory to connect, click Allow."
    } else {
        ""
    };
    let Some(device) = usb::wait_for(START_TIMEOUT, hint)? else {
        let mut message = not_on_usb();
        if let Some(note) = usb::strangers_note() {
            message = format!("{message}\n{note}");
        }
        return Err(message.into());
    };
    Ok((device, origin))
}

/// The helper did not show up after `boot`. What to do next comes after it
/// (`main`): this says nothing of RESET.
fn not_on_usb() -> String {
    format!(
        "the helper did not show up on USB within {} s. Look at the calculator's\n\
         screen: the helper says there what it is doing, or what went wrong.\n\
         On macOS, a dialog may ask whether to allow the accessory: click Allow,\n\
         then run the same command again, it uses the helper that runs.",
        START_TIMEOUT.as_secs()
    )
}

/// What to do after a [`NandRefused`], but in test B (`main` adds it).
pub const AFTER_NAND_REFUSED: &str =
    "Press RESET on the calculator's back: it then starts the program in its flash.";

/// Nothing on USB yet. A helper that still runs may have blocks to write,
/// and RESET would stop it: only without one is recovery mode the way on.
fn nothing_yet() -> String {
    format!(
        "No calculator shows up on USB yet, waiting for one.\n\
         If the helper still runs on it (its screen says so), don't press RESET:\n\
         check the USB cable. Otherwise:\n{RECOVERY_STEPS}"
    )
}

const RECOVERY_STEPS: &str = "\
The calculator has to be in recovery mode (black screen):
  - press RESET with the tweezers on the pads, see README.md, or
  - with a program from `prime install`, or the HP system with the Esc check,
    in the flash: hold Esc, press RESET, and keep holding Esc for 5 seconds.";

/// Nothing on USB for [`LOOK_TIMEOUT`]: from here on, uuu waits.
const NOT_THERE: &str = "\
Still no calculator on USB. From now on uuu waits for one in recovery mode.
If the helper still runs on the calculator (its screen says so), don't press
RESET: press Ctrl-C here, check the USB cable, and run the same command again.";

/// Before uuu runs.
const IF_STUCK: &str = "\
If uuu waits for the calculator, check the USB cable and recovery mode.
The helper itself needs no sudo; on Linux it needs a udev rule (README.md,
\"The helper\").";

/// The helper refused to unlock: it writes nothing more until it starts
/// again.
const LOCKED: &str = "\
the helper refused to unlock for writing: its NAND was not ready when it
started, or it turned writing off after a block's write protection did not
follow WP#. Nothing was written, and it stays so until the helper starts
again. If an earlier message said to stop the tests, stop here. Otherwise
press RESET on the calculator's back, put it into recovery mode again, and
run the same command.";

/// What to do after an error of the connection, for a command that writes,
/// before it wrote anything. Not RESET: an earlier run may have left the
/// flash half written, and the same command goes on from there.
pub const SAME_COMMAND: &str = "\
Check the USB cable, then run the same command again. If the helper no longer
runs on the calculator (its screen says so), put the calculator into recovery
mode first.";

/// After an error of a command that writes nothing: what to do next.
pub const AFTER_ERROR: &str = "\
If the helper still runs on the calculator (its screen says so), the same
command uses it again. Or press RESET on its back: the calculator then
starts the program in its flash. But if the screen says that blocks are left
to write, first run the command again that stopped half way.";

/// A helper on a thread for the tests: the real command loop from
/// `prime_protocol`, a NAND in memory, and a [`Transport`] to it.
#[cfg(test)]
pub mod testing {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::thread::{self, JoinHandle};
    use std::time::Duration;

    use prime_protocol::device::{
        Buffers, Done, Event, Finish, Link, LinkError, NandError, RawNand, Ui, Wait, serve,
    };
    use prime_protocol::fake::FakeChip;
    use prime_protocol::{Info, VERSION};

    use super::{HELPER_BUILD, Transport};
    use crate::Result;

    /// What the helper of this `prime` reports on a Prime G2, where the
    /// NAND's status was as in test A.
    pub fn g2_info() -> Info {
        Info {
            version: VERSION,
            nand_id: [0xad, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
            geometry: FakeChip::new().geometry,
            nand_status: 0x60,
            ocotp_cfg0: 0x89AB_CDEF,
            ocotp_cfg1: 0x0123_4567,
            build: HELPER_BUILD,
            ..Info::default()
        }
    }

    enum ToHelper {
        /// A transfer, and the epoch the computer sent it in.
        Transfer(u64, Vec<u8>),
        Reset,
        Unplugged,
    }

    /// The computer's end. A reset counts up `epoch`; what the helper sends
    /// in answer to a transfer of an earlier epoch is dropped, as the helper
    /// flushes its endpoint. So does pulling the cable.
    pub struct TestLink {
        to_helper: Sender<ToHelper>,
        from_helper: Receiver<(u64, Vec<u8>)>,
        epoch: Arc<AtomicU64>,
        /// Flip a bit in this transfer from the helper (counted from 0):
        /// damage on the way.
        pub damage: Option<usize>,
        /// Lose the last byte of this transfer from the helper (counted the
        /// same way).
        pub cut: Option<usize>,
        /// Flip a bit in this transfer to the helper (counted from 0).
        pub damage_sent: Option<usize>,
        /// Pull the cable just before this transfer, in either direction
        /// (counted from 0 in both together): it is lost, and so is every
        /// one after it until [`TestLink::plug_in`].
        pub unplug: Option<usize>,
        received: usize,
        sent: usize,
        transfers: usize,
        unplugged: bool,
    }

    impl TestLink {
        /// Transfers so far, in both directions together.
        pub fn transfers(&self) -> usize {
            self.transfers
        }

        /// Transfers to the helper so far.
        pub fn sent(&self) -> usize {
            self.sent
        }

        /// Whether the cable is out.
        pub fn unplugged(&self) -> bool {
            self.unplugged
        }

        pub fn plug_in(&mut self) {
            self.unplugged = false;
        }

        /// Counts a transfer. An error if the cable is out by now.
        fn count(&mut self) -> Result<()> {
            if self.unplug == Some(self.transfers) {
                self.unplug = None;
                self.unplugged = true;
                self.epoch.fetch_add(1, Ordering::SeqCst);
                let _ = self.to_helper.send(ToHelper::Unplugged);
            }
            self.transfers += 1;
            self.connected()
        }

        fn connected(&self) -> Result<()> {
            if self.unplugged {
                return Err("the cable is out".into());
            }
            Ok(())
        }
    }

    impl Transport for TestLink {
        fn send(&mut self, data: &[u8]) -> Result<()> {
            self.count()?;
            let epoch = self.epoch.load(Ordering::SeqCst);
            let mut data = data.to_vec();
            if self.damage_sent == Some(self.sent) {
                let at = data.len() / 3;
                data[at] ^= 0x10;
            }
            self.sent += 1;
            self.to_helper
                .send(ToHelper::Transfer(epoch, data))
                .map_err(|_| "the helper is gone".into())
        }

        fn receive(&mut self, max: usize, _ahead: usize, timeout: Duration) -> Result<Vec<u8>> {
            assert!(
                max > 0 && max.is_multiple_of(512),
                "not whole packets: {max}"
            );
            self.count()?;
            loop {
                let (epoch, mut data) = self
                    .from_helper
                    .recv_timeout(timeout)
                    .map_err(|_| "no answer from the helper")?;
                if epoch != self.epoch.load(Ordering::SeqCst) {
                    continue;
                }
                assert!(
                    data.len() < max,
                    "{} bytes need more than {max}",
                    data.len()
                );
                if self.damage == Some(self.received) {
                    let at = data.len() / 3;
                    data[at] ^= 0x10;
                }
                if self.cut == Some(self.received) {
                    data.pop();
                }
                self.received += 1;
                return Ok(data);
            }
        }

        fn reset(&mut self) -> Result<()> {
            self.connected()?;
            self.epoch.fetch_add(1, Ordering::SeqCst);
            self.to_helper
                .send(ToHelper::Reset)
                .map_err(|_| "the helper is gone".into())
        }
    }

    /// So that a test can end a session and connect again over the same link,
    /// as the next `prime` does with a helper that still runs.
    impl<T: Transport> Transport for &mut T {
        fn send(&mut self, data: &[u8]) -> Result<()> {
            (**self).send(data)
        }

        fn receive(&mut self, max: usize, ahead: usize, timeout: Duration) -> Result<Vec<u8>> {
            (**self).receive(max, ahead, timeout)
        }

        fn reset(&mut self) -> Result<()> {
            (**self).reset()
        }
    }

    /// The helper's end.
    struct HelperLink {
        from_computer: Receiver<ToHelper>,
        to_computer: SyncSender<(u64, Vec<u8>)>,
        epoch: Arc<AtomicU64>,
        /// The epoch the computer sent the last transfer in: the answers
        /// belong to it, also if the computer has reset the connection since.
        current: u64,
    }

    impl Link for HelperLink {
        async fn receive(
            &mut self,
            buf: &mut [u8],
            _: Wait,
        ) -> std::result::Result<usize, LinkError> {
            self.next(buf)
        }

        async fn receive_block(&mut self, buf: &mut [u8]) -> std::result::Result<usize, LinkError> {
            self.next(buf)
        }

        async fn send(&mut self, data: &[u8], _: Wait) -> std::result::Result<(), LinkError> {
            if self.epoch.load(Ordering::SeqCst) != self.current {
                return Err(LinkError::Reset);
            }
            self.to_computer
                .send((self.current, data.to_vec()))
                .map_err(|_| LinkError::Disconnected)
        }
    }

    impl HelperLink {
        /// The next transfer from the computer.
        fn next(&mut self, buf: &mut [u8]) -> std::result::Result<usize, LinkError> {
            match self.from_computer.recv() {
                Ok(ToHelper::Transfer(epoch, data)) => {
                    self.current = epoch;
                    let n = data.len().min(buf.len());
                    buf[..n].copy_from_slice(&data[..n]);
                    Ok(n)
                }
                Ok(ToHelper::Reset) => Err(LinkError::Reset),
                Ok(ToHelper::Unplugged) => Err(LinkError::Disconnected),
                // The test is over: wait here until the process ends.
                Err(_) => loop {
                    thread::park();
                },
            }
        }
    }

    struct NoScreen;

    impl Ui for NoScreen {
        fn event(&mut self, _: Event) {}
    }

    /// Polls until done; the fakes above block instead of waiting.
    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        let mut context = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
                return output;
            }
            thread::yield_now();
        }
    }

    /// What joining a [`calculator`]'s thread gives: how `serve` ended.
    pub type Calculator = JoinHandle<Finish>;

    /// The NAND of a calculator from [`calculator_with`]. The test can look
    /// at it between commands, also when the helper never ends.
    pub type Chip = Arc<Mutex<FakeChip>>;

    struct Shared(Chip);

    impl RawNand for Shared {
        async fn read_page(
            &mut self,
            page: u32,
            buf: &mut [u8],
        ) -> std::result::Result<(), NandError> {
            let mut chip = self.0.lock().unwrap();
            block_on(chip.read_page(page, buf))
        }

        async fn erase_block(&mut self, block: u32) -> std::result::Result<Done, NandError> {
            let mut chip = self.0.lock().unwrap();
            block_on(chip.erase_block(block))
        }

        async fn program_page(
            &mut self,
            page: u32,
            data: &[u8],
        ) -> std::result::Result<Done, NandError> {
            let mut chip = self.0.lock().unwrap();
            block_on(chip.program_page(page, data))
        }
    }

    /// Start a helper with `info` and a NAND whose first pages are
    /// `physical`, the others erased; page `fail.0` can't be read, with the
    /// error code `fail.1`.
    pub fn calculator(
        info: Info,
        physical: Vec<u8>,
        fail: Option<(u32, u16)>,
    ) -> (TestLink, Calculator) {
        let geometry = info.geometry;
        let mut chip = FakeChip::with(geometry);
        if geometry.is_known() {
            for (n, page) in physical.chunks(geometry.raw_page()).enumerate() {
                chip.set_page(n as u32, page);
            }
        }
        if let Some((page, code)) = fail {
            chip.read_errors.insert(page, (0, u32::MAX, code));
        }
        let (link, thread, _) = calculator_with(info, chip);
        (link, thread)
    }

    /// Start a helper with `info` and the NAND `chip`.
    pub fn calculator_with(info: Info, chip: FakeChip) -> (TestLink, Calculator, Chip) {
        let chip = Arc::new(Mutex::new(chip));
        let mut nand = Shared(chip.clone());
        let (to_helper, from_computer) = mpsc::channel();
        // Room for two transfers, like the helper's buffers on USB.
        let (to_computer, from_helper) = mpsc::sync_channel(2);
        let epoch = Arc::new(AtomicU64::new(0));
        let mut link = HelperLink {
            from_computer,
            to_computer,
            epoch: epoch.clone(),
            current: 0,
        };
        let thread = thread::spawn(move || {
            let geometry = info.geometry;
            let mut block = vec![0; geometry.chunk()];
            let mut page = vec![0; geometry.raw_page()];
            let mut reply = vec![0; prime_protocol::device::REPLY_LEN];
            let mut erases = vec![0; geometry.blocks as usize];
            let mut unfinished = vec![false; geometry.blocks as usize];
            let buffers = Buffers {
                block: &mut block,
                page: &mut page,
                reply: &mut reply,
                erases: &mut erases,
                unfinished: &mut unfinished,
            };
            block_on(serve(&mut link, &mut nand, &mut NoScreen, &info, buffers))
        });
        let link = TestLink {
            to_helper,
            from_helper,
            epoch,
            damage: None,
            cut: None,
            damage_sent: None,
            unplug: None,
            received: 0,
            sent: 0,
            transfers: 0,
            unplugged: false,
        };
        (link, thread, chip)
    }

    /// Replies from a list, for answers no helper would give. Keeps the
    /// commands and counts the resets.
    #[derive(Default)]
    pub struct Scripted {
        pub replies: VecDeque<Vec<u8>>,
        pub sent: Vec<Vec<u8>>,
        pub resets: usize,
    }

    impl Scripted {
        pub fn new(replies: impl IntoIterator<Item = Vec<u8>>) -> Scripted {
            Scripted {
                replies: replies.into_iter().collect(),
                ..Scripted::default()
            }
        }
    }

    impl Transport for Scripted {
        fn send(&mut self, data: &[u8]) -> Result<()> {
            self.sent.push(data.to_vec());
            Ok(())
        }

        fn receive(&mut self, max: usize, _: usize, _: Duration) -> Result<Vec<u8>> {
            let reply = self.replies.pop_front().ok_or("no answer")?;
            // USB would not have ended the transfer there.
            assert!(
                reply.len() < max,
                "{} bytes need more than {max}",
                reply.len()
            );
            Ok(reply)
        }

        fn reset(&mut self) -> Result<()> {
            self.resets += 1;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use prime_protocol::device::Finish;
    use sha2::{Digest, Sha256};

    use super::testing::{Scripted, calculator};
    use super::*;
    use crate::usb::PRODUCT;
    use crate::util::testing::{flat, narrow, narrow_error};

    /// What is on USB before a command, also if it shows up only after a
    /// moment.
    #[test]
    fn looking() {
        use std::cell::Cell;
        let some = Duration::from_secs(60);
        let look = |helper: Option<u32>, recovery, timeout| {
            look(|| Ok(helper), || recovery, timeout).unwrap()
        };
        assert_eq!(look(Some(7), false, some), OnUsb::Helper(7));
        assert_eq!(look(Some(7), true, some), OnUsb::Helper(7));
        assert_eq!(look(None, true, some), OnUsb::Recovery);
        assert_eq!(look(None, false, Duration::ZERO), OnUsb::Nothing);
        // What the system says of a device that it can't look at.
        let fails = || Err::<Option<u32>, _>("no access".into());
        let e = super::look(fails, || true, some).unwrap_err();
        assert_eq!(e.to_string(), "no access");

        // The third time it is there.
        let looks = Cell::new(0);
        let third = || {
            looks.set(looks.get() + 1);
            looks.get() == 3
        };
        let helper = || Ok(third().then_some(7));
        let found = super::look(helper, || false, some).unwrap();
        assert_eq!((found, looks.get()), (OnUsb::Helper(7), 3));
        looks.set(0);
        let found = super::look(|| Ok(None::<u32>), third, some).unwrap();
        assert_eq!((found, looks.get()), (OnUsb::Recovery, 3));
        for text in [NOT_THERE, IF_STUCK, AFTER_ERROR, DID_NOT_RESTART] {
            narrow(text);
        }

        // RESET only where no helper runs: it may have blocks to write.
        let text = nothing_yet();
        narrow(&text);
        let running = text.find("still runs on it (its screen says so), don't press RESET");
        let recovery = text.find("recovery mode (black screen):\n  - press RESET with");
        assert!(running.is_some() && running < recovery, "{text}");
    }

    /// What a command says when all went well but the restart at its end.
    #[test]
    fn restart_at_the_end() {
        let (link, thread) = calculator(info(), Vec::new(), None);
        let mut helper = connect(link).unwrap();
        let mut say = |e: &(dyn std::error::Error + 'static), complete: &str| {
            let text = helper.not_restarted(e, complete);
            narrow(&text);
            flat(&text)
        };
        assert_eq!(
            say(&Unfinished, "the copy is complete"),
            "The helper did not restart the calculator, but the copy is complete. It refuses to \
             restart because an earlier command did not finish all its blocks: the flash may hold \
             a half-written program. If a `prime restore` or `prime install` was interrupted, \
             run it again now: the helper still runs. Otherwise press RESET on the calculator's \
             back."
        );
        let e: Box<dyn std::error::Error> = "no answer".into();
        assert_eq!(
            say(e.as_ref(), "nothing was written"),
            format!(
                "The restart at the end did not work (no answer), but nothing was written. \
                 {PRESS_RESET}"
            )
        );

        // An announcement alone changes nothing. Once its first block is
        // erased, the others are left to write: no RESET. They are counted as
        // they are now, not as they were when `prime` connected.
        helper.announce(&[13, 14, 12]).unwrap();
        assert_eq!(helper.leave(), PRESS_RESET);
        helper.erase_blocks(13, 1).unwrap();
        assert_eq!(helper.info.unfinished, 0);
        assert_eq!(helper.leave(), NO_RESET);
        assert!(helper.restart().unwrap_err().is::<Unfinished>());
        let mut helper = connect(helper.link).unwrap();
        assert_eq!(helper.info.unfinished, 2);
        helper.erase_blocks(14, 1).unwrap();
        assert_eq!(helper.leave(), NO_RESET);
        helper.erase_blocks(12, 1).unwrap();
        assert_eq!(helper.leave(), PRESS_RESET);

        // The helper does not answer.
        helper.link.unplug = Some(helper.link.transfers());
        let e = helper.restart().unwrap_err();
        assert_eq!(
            flat(&helper.not_restarted(e.as_ref(), "the copy is complete")),
            format!(
                "The restart at the end did not work (restarting the calculator: sending the \
                 command: the cable is out), but the copy is complete. {LOOK_AT_SCREEN}"
            )
        );
        helper.link.plug_in();
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);

        for text in [unfinished_note(1), unfinished_note(62)] {
            narrow(&text);
        }
        assert!(flat(&unfinished_note(62)).contains("with 62 blocks left. The program"));
    }

    /// An answer to an announcement that no helper should give.
    #[test]
    fn wrong_answers_to_an_announcement() {
        let refused = Header {
            status: Status::OutOfRange,
            length: 0,
        };
        for (answer, why) in [
            (refused.encode().to_vec(), "not on its NAND"),
            (header(RESULT_LEN), "answer does not fit"),
            (b"hello".to_vec(), "not one from prime's helper"),
        ] {
            let replies = [info_reply(&info()), header(0), answer];
            let mut helper = connect(Scripted::new(replies)).unwrap();
            let e = helper.announce(&[13, 14, 12, 15]).unwrap_err().to_string();
            assert!(e.starts_with("announcing blocks 12 to 12: "), "{e}");
            assert!(e.contains(why), "{e}");
            let sent = [(13, 2), (12, 1)]
                .map(|(first, count)| Command::Announce { first, count }.encode().to_vec());
            assert_eq!(helper.link.sent[1..], sent);
        }
    }

    fn noise(len: usize, seed: u32) -> Vec<u8> {
        let mut x = seed;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    }

    /// What the helper reports on a Prime G2: its Hynix chip, 4096 blocks.
    fn info() -> Info {
        Info {
            version: VERSION,
            nand_id: [0xad, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
            geometry: NandGeometry {
                page_size: 2048,
                oob_size: 64,
                pages_per_block: 64,
                blocks: 4096,
            },
            nand_status: 0x60,
            ocotp_cfg0: 0x89AB_CDEF,
            ocotp_cfg1: 0x0123_4567,
            build: HELPER_BUILD,
            ..Info::default()
        }
    }

    /// The physical pages of the first `blocks` blocks: the tests read no
    /// others.
    fn physical(blocks: u32) -> Vec<u8> {
        noise(blocks as usize * 64 * 2112, 5)
    }

    fn connect<T: Transport>(link: T) -> Result<RustHelper<T>> {
        RustHelper::connect(link, &Origin::Running)
    }

    #[test]
    fn nand_status_in_words() {
        assert_eq!(status_words(0x60), "0x60, write-protected: WP# works");
        assert_eq!(
            status_words(0xE0),
            "0xe0, not write-protected: WP# does not reach the chip"
        );
        assert_eq!(status_words(0x00), "0x00, not ready");
    }

    #[test]
    fn read_sizes() {
        for expected in [16, 80, 511, 512, 2112, 135_184, 135_168] {
            let size = read_size(expected);
            assert!(size > expected && size.is_multiple_of(512) && size - expected <= 512);
        }
        assert_eq!(read_size(135_184), 135_680);
    }

    #[test]
    fn info_and_restart() {
        let (link, thread) = calculator(info(), physical(4), None);
        let mut helper = connect(link).unwrap();
        assert_eq!(helper.info, info());
        assert_eq!(
            helper.geometry,
            Geometry {
                page_size: 2048,
                oob_size: 64,
                block_size: 128 * 1024,
                blocks: 4096
            }
        );
        assert_eq!(helper.soc_uid().as_deref(), Some("0123456789ABCDEF"));
        assert_eq!(helper.notes()[1].1, "ad dc 90 95 56 00 00 00");
        assert_eq!(helper.notes()[2].1, "0x60, write-protected: WP# works");
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    #[test]
    fn blocks_in_linux_raw_view() {
        let physical = physical(4);
        let (link, thread) = calculator(info(), physical.clone(), None);
        let mut helper = connect(link).unwrap();
        let mut seen = Vec::new();
        helper
            .read_blocks(1, 3, |block, raw| {
                for (n, page) in raw.chunks(2112).enumerate() {
                    let at = (block as usize * 64 + n) * 2112;
                    assert!(LINUX.physical_from_raw(page, 2048) == physical[at..at + 2112]);
                }
                seen.push(block);
                Ok(())
            })
            .unwrap();
        assert_eq!(seen, [1, 2, 3]);
        let e = helper.read_blocks(4095, 2, |_, _| Ok(())).unwrap_err();
        assert!(e.to_string().contains("not on the NAND"), "{e}");
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    #[test]
    fn page_that_fails() {
        // Page 5 of block 2.
        let (link, thread) = calculator(info(), physical(4), Some((2 * 64 + 5, 7)));
        let mut helper = connect(link).unwrap();
        let mut seen = Vec::new();
        let e = helper
            .read_blocks(0, 4, |block, _| {
                seen.push(block);
                Ok(())
            })
            .unwrap_err()
            .to_string();
        assert!(e.contains("block 2, page 5 (page 133 of the NAND)"), "{e}");
        assert!(e.contains("NAND error 7"), "{e}");
        assert_eq!(seen, [0, 1]);
        // The helper was reset in the middle of the read: the next command
        // gets its own answer.
        helper.read_blocks(3, 1, |_, _| Ok(())).unwrap();
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    #[test]
    fn damaged_on_the_way() {
        let (mut link, thread) = calculator(info(), physical(4), None);
        // Info, the read's header, blocks 0 and 1: block 1 is damaged.
        link.damage = Some(3);
        let mut helper = connect(link).unwrap();
        let e = helper
            .read_blocks(0, 4, |_, _| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(e.contains("block 1 was damaged on the way"), "{e}");
        helper.read_blocks(0, 4, |_, _| Ok(())).unwrap();
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);
    }

    /// The error `connect` gives for what a helper reports.
    fn refused(info: Info, origin: Origin) -> Box<dyn std::error::Error> {
        let (link, _thread) = calculator(info, Vec::new(), None);
        match RustHelper::connect(link, &origin) {
            Ok(_) => panic!("accepted"),
            Err(e) => e,
        }
    }

    /// The error `connect` gives for what a helper reports, and whether it
    /// is [`Advice`]. No line of it is wider than a terminal.
    fn refusal(info: Info, origin: Origin) -> (String, bool) {
        let e = refused(info, origin);
        narrow_error(&e.to_string());
        (e.to_string(), e.is::<Advice>())
    }

    #[test]
    fn other_versions() {
        let newer = Info {
            version: VERSION + 1,
            ..info()
        };
        let (e, advice) = refusal(newer, Origin::Running);
        assert!(
            e.contains("a different helper runs") && e.contains("Press RESET"),
            "{e}"
        );
        assert!(e.contains(&format!("protocol {}", VERSION + 1)), "{e}");
        assert!(advice);
        // prime's own helper: starting it again would not help.
        let (e, advice) = refusal(newer, Origin::Started);
        assert!(
            e.contains("(the one built into prime) speaks protocol"),
            "{e}"
        );
        assert!(
            e.contains("helper/build.sh") && !e.contains("run the same command"),
            "{e}"
        );
        assert!(advice);
        // One to try out.
        let custom = Origin::Custom("/tmp/helper.elf".to_owned());
        let (e, advice) = refusal(newer, custom);
        assert!(
            e.contains("PRIME_HELPER_IMAGE is set, to\n  /tmp/helper.elf\n"),
            "{e}"
        );
        assert!(e.contains("run the same command") && advice, "{e}");
        // A helper of protocol 3 sends no build: its version is what tells.
        let older = Info {
            version: 3,
            build: [0; 8],
            ..info()
        };
        let (e, advice) = refusal(older, Origin::Running);
        assert!(e.contains("it speaks protocol 3, this"), "{e}");
        assert!(e.contains("Press RESET") && !e.contains("build"), "{e}");
        assert!(advice);
    }

    /// Only the helper built into `prime`: one of the same protocol version
    /// may still be built from other sources.
    #[test]
    fn other_builds() {
        let mut other = HELPER_BUILD;
        other[7] ^= 1;
        let theirs = Info {
            build: other,
            ..info()
        };
        let (e, advice) = refusal(theirs, Origin::Running);
        assert!(
            e.contains("a different helper runs") && e.contains("Press RESET"),
            "{e}"
        );
        assert!(e.contains(&format!("reports the build\n{}, but", build_hex(&other))));
        assert!(e.contains(&build_hex(&HELPER_BUILD)), "{e}");
        assert!(e.contains("Nothing was read or written") && advice, "{e}");
        // Built without helper/build.sh: it reports none.
        let none = Info {
            build: [0; 8],
            ..info()
        };
        let (e, advice) = refusal(none, Origin::Running);
        assert!(e.contains("0000000000000000") && advice, "{e}");
        // prime's own: its image and record don't belong together.
        let (e, advice) = refusal(theirs, Origin::Started);
        assert!(
            e.contains("(the one built into prime) reports the build"),
            "{e}"
        );
        assert!(
            e.contains("helper/build.sh") && !e.contains("run the same command"),
            "{e}"
        );
        assert!(advice);
        // One to try out: any build goes.
        for build in [other, [0; 8]] {
            let (link, thread) = calculator(Info { build, ..info() }, Vec::new(), None);
            let custom = Origin::Custom("/tmp/helper.elf".to_owned());
            let mut helper = RustHelper::connect(link, &custom).unwrap();
            helper.restart().unwrap();
            assert_eq!(thread.join().unwrap(), Finish::Restart);
        }
    }

    /// A `prime` built while its image did not match the image's record
    /// carries no build ID: it takes no helper but one to try out, not even
    /// one that reports no build either.
    #[test]
    fn unknown_build() {
        let custom = Origin::Custom("/tmp/helper.elf".to_owned());
        for build in [HELPER_BUILD, [0; 8]] {
            for origin in [Origin::Running, Origin::Started] {
                let e = build_refusal(&build, &[0; 8], &origin).unwrap().0;
                assert!(
                    e.starts_with("this prime can't tell which helper it carries"),
                    "{e}"
                );
                assert!(
                    e.contains("helper/prime-helper.imx was not the image its record"),
                    "{e}"
                );
                assert!(
                    e.contains("Nothing was read or written. Press RESET"),
                    "{e}"
                );
                narrow_error(&e);
            }
            assert!(build_refusal(&build, &[0; 8], &custom).is_none());
        }
        // prime's own build goes, whoever started the helper.
        for origin in [Origin::Running, Origin::Started, custom] {
            assert!(build_refusal(&HELPER_BUILD, &HELPER_BUILD, &origin).is_none());
        }
    }

    /// `connect` expects the build ID that `helper/build.sh` recorded for
    /// the image built into `prime`.
    #[test]
    fn helper_build_recorded() {
        let record = fs::read_to_string(repo().join(tree::RECORD)).unwrap();
        let sources = record.lines().next().unwrap();
        assert_eq!(tree::image_sources(repo()), sources);
        assert_eq!(HELPER_BUILD, build_id(Some(sources)));
        assert_ne!(HELPER_BUILD, [0; 8]);
        assert_eq!(build_hex(&HELPER_BUILD), sources[..16]);
    }

    /// The helper in [`IMAGE`] reports [`HELPER_BUILD`]: it puts the two
    /// words of it into `Info::build` with `movw` and `movt` (A32), so both
    /// pairs, or the words or bytes themselves, must be in the image. A helper
    /// built without `PRIME_HELPER_SOURCES` (`helper/build.sh`) reports
    /// zeros, and `connect` would refuse prime's own helper.
    #[test]
    fn image_reports_helper_build() {
        let words: Vec<u32> = IMAGE
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&w| u32::from_le_bytes(w))
            .collect();
        // The 16-bit immediate of `movw`/`movt`: imm4 (bits 19-16), imm12.
        let imm = |w: u32| (w >> 4 & 0xf000) | (w & 0xfff);
        // A32, not unconditional (0xF: other instructions).
        let is = |w: u32, op: u32| w >> 28 != 0xf && w & 0x0ff0_0000 == op;
        let (movw, movt) = (0x0300_0000, 0x0340_0000);
        // `movw rd, #low` and, within 16 words after it, `movt rd, #high`.
        let pair = |value: u32| {
            words.iter().enumerate().any(|(i, &w)| {
                is(w, movw)
                    && imm(w) == value & 0xffff
                    && words[i + 1..(i + 16).min(words.len())].iter().any(|&t| {
                        is(t, movt) && t >> 12 & 0xf == w >> 12 & 0xf && imm(t) == value >> 16
                    })
            })
        };
        let halves: Vec<u32> = HELPER_BUILD
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&h| u32::from_le_bytes(h))
            .collect();
        let as_bytes = IMAGE.windows(8).any(|w| w == HELPER_BUILD);
        let as_pairs = halves.iter().all(|&v| pair(v));
        let as_words = halves.iter().all(|v| words.contains(v));
        assert_ne!(HELPER_BUILD, [0; 8]);
        assert!(
            as_bytes || as_pairs || as_words,
            "helper/prime-helper.imx does not report the build {}: does helper/build.sh \
             hand PRIME_HELPER_SOURCES to the build?",
            build_hex(&HELPER_BUILD)
        );
    }

    /// Only the Prime G2's own chip: for another one, Linux's raw view, which
    /// backup files hold, has the bytes of a page in another order.
    #[test]
    fn other_nands() {
        // Micron's chip of the same size and layout asks for 4-bit ECC, so
        // Linux would use BCH4 there, where it uses BCH2 on the Hynix chip.
        let micron = Info {
            nand_id: [0x2c, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
            ..info()
        };
        assert_eq!(
            NandGeometry::from_id(&micron.nand_id),
            Some(micron.geometry)
        );
        let e = nand_refusal(micron);
        assert!(
            e.contains("answers 2c dc 90 95 56 00 00 00, not ad dc 90 95"),
            "{e}"
        );
        assert!(e.contains("prime knows only that chip"), "{e}");

        // Another Hynix chip of that size and layout, by its ID.
        let hynix = Info {
            nand_id: [0xad, 0xdc, 0x10, 0x95, 0x54, 0, 0, 0],
            ..info()
        };
        assert_eq!(NandGeometry::from_id(&hynix.nand_id), Some(hynix.geometry));
        let e = nand_refusal(hynix);
        assert!(
            e.contains("answers ad dc 10 95 54 00 00 00, not ad dc 90 95"),
            "{e}"
        );

        let unknown = Info {
            nand_id: [0xec, 0xd3, 0x51, 0x95, 0, 0, 0, 0],
            geometry: NandGeometry::default(),
            ..info()
        };
        let e = nand_refusal(unknown);
        assert!(e.contains("answers ec d3 51 95"), "{e}");

        // The right chip, with a layout that does not fit it.
        for geometry in [
            NandGeometry {
                blocks: 4,
                ..info().geometry
            },
            NandGeometry {
                page_size: 2000,
                ..info().geometry
            },
            NandGeometry::default(),
        ] {
            let e = nand_refusal(Info { geometry, ..info() });
            assert!(e.contains("does not fit its chip\n(ID ad dc 90 95"), "{e}");
            assert!(e.contains(&format!("{} blocks.", geometry.blocks)), "{e}");
        }

        let broken = Info {
            nand_error: 3,
            geometry: NandGeometry::default(),
            ..info()
        };
        let e = nand_refusal(broken);
        assert!(e.contains("error code 3") && e.contains("screen"), "{e}");
    }

    /// The error `connect` gives for a NAND that `prime` does not take: a
    /// [`NandRefused`], which leaves what to do next to the command. `main`
    /// says to press RESET (test B, which stops, makes it [`Advice`]).
    fn nand_refusal(info: Info) -> String {
        let e = refused(info, Origin::Running);
        assert!(e.is::<NandRefused>(), "{e}");
        let text = e.to_string();
        assert!(text.ends_with("Nothing was read or written."), "{text}");
        assert!(!text.contains("RESET"), "{text}");
        narrow_error(&text);
        for command in ["backup", "write-test 1-3 --check-only"] {
            let args: Vec<String> = command.split(' ').map(str::to_owned).collect();
            let printed = crate::error_text(&args, e.as_ref());
            assert_eq!(printed, format!("\nError: {text}\n{AFTER_NAND_REFUSED}\n"));
            for line in printed.lines() {
                assert!(line.chars().count() <= 80, "{line}");
            }
        }
        // Test B makes it advice of its own (`write_test::nothing_written`).
        // Should one get past that: nothing about RESET.
        let args = ["write-test", "2400"].map(str::to_owned);
        assert_eq!(
            crate::error_text(&args, e.as_ref()),
            format!("\nError: {text}\n")
        );
        text
    }

    /// The helper's answer to `Info`.
    fn info_reply(info: &Info) -> Vec<u8> {
        let mut reply = header(INFO_LEN);
        reply.extend_from_slice(&info.encode());
        reply
    }

    fn header(length: usize) -> Vec<u8> {
        Header {
            status: Status::Ok,
            length: length as u32,
        }
        .encode()
        .to_vec()
    }

    /// The transfer of block `block`: made-up pages and their trailer.
    fn block_transfer(block: u32) -> Vec<u8> {
        let mut data = noise(64 * 2112, block + 1);
        let crc = crc32(&data);
        data.extend_from_slice(
            &Trailer {
                block,
                status: 0,
                crc,
            }
            .encode(),
        );
        data
    }

    #[test]
    fn not_the_helper() {
        let answer = |reply: Vec<u8>| -> String {
            match connect(Scripted::new([reply])) {
                Ok(_) => panic!("accepted"),
                Err(e) => e.to_string(),
            }
        };
        assert!(answer(b"hello".to_vec()).contains("not one from prime's helper"));
        let refused = Header {
            status: Status::BadCommand,
            length: 0,
        }
        .encode();
        assert!(answer(refused.to_vec()).contains("did not understand"));
        // An Info cut short.
        let mut reply = info_reply(&info());
        reply.truncate(HEADER_LEN + 40);
        assert!(answer(reply).contains("not one from prime's helper"));
    }

    /// Answers to a read that no helper should give. Each error resets the
    /// connection, so that the next command starts clean.
    #[test]
    fn wrong_answers_to_a_read() {
        let chunk = info().geometry.chunk();
        let good = block_transfer(7);
        let mut helper = connect(Scripted::new([
            info_reply(&info()),
            header(chunk),
            good.clone(),
        ]))
        .unwrap();
        helper
            .read_blocks(7, 1, |block, raw| {
                assert_eq!(block, 7);
                assert!(raw[..2112] == LINUX.raw_from_physical(&good[..2112], 2048)[..]);
                Ok(())
            })
            .unwrap();
        assert_eq!(helper.link.resets, 1, "only at the start");

        let read = |answers: Vec<Vec<u8>>| -> String {
            let mut replies = vec![info_reply(&info())];
            replies.extend(answers);
            let mut helper = connect(Scripted::new(replies)).unwrap();
            let e = helper.read_blocks(7, 1, |_, _| Ok(())).unwrap_err();
            let read = Command::ReadBlocks { first: 7, count: 1 }.encode();
            assert_eq!(helper.link.sent[1], read);
            assert_eq!(helper.link.resets, 2, "at the start and after the error");
            e.to_string()
        };
        let e = read(vec![header(2 * chunk), good.clone()]);
        let announced = format!("announced {} bytes, expected {chunk}", 2 * chunk);
        assert!(e.contains(&announced), "{e}");
        let mut longer = header(chunk);
        longer.extend_from_slice(&[0; 16]);
        let e = read(vec![longer, good.clone()]);
        assert!(e.contains("answer has 32 bytes, expected 16"), "{e}");
        let e = read(vec![header(chunk), good[1..].to_vec()]);
        let short = format!("block 7: {} bytes came from the helper", chunk - 1);
        assert!(e.contains(&short), "{e}");
        let e = read(vec![header(chunk), block_transfer(8)]);
        assert!(
            e.contains("block 7: the helper sent block 8 instead"),
            "{e}"
        );
        let mut no_magic = good.clone();
        no_magic[chunk - 16] ^= 1;
        let e = read(vec![header(chunk), no_magic]);
        assert!(
            e.contains("block 7: the helper's data has no trailer"),
            "{e}"
        );
        let e = read(vec![header(chunk)]);
        assert!(e.contains("block 7: no answer"), "{e}");
    }

    /// The image built into `prime` is a boot image of the helper: it starts
    /// with the IVT (header tag 0xD1, length 0x0020, version 0x40), the rest
    /// of its header is as the boot ROM wants it, and it calls itself on USB
    /// what `prime` looks for. Its protocol version only shows when it runs;
    /// `connect` checks it.
    #[test]
    fn embedded_image() {
        assert_eq!(IMAGE[..4], [0xD1, 0x00, 0x20, 0x40]);
        assert_eq!(IMAGE[..4], flash::IVT_HEADER);
        assert!(IMAGE.len() < 1 << 20, "{} bytes", IMAGE.len());
        crate::nand::firmware_image(IMAGE).unwrap();
        assert!(
            IMAGE
                .windows(PRODUCT.len())
                .any(|w| w == PRODUCT.as_bytes()),
            "helper/prime-helper.imx does not call itself \"{PRODUCT}\": run helper/build.sh"
        );
    }

    /// `helper/sources.sh`, whose hash `helper/build.sh` records, and
    /// `tree`, which `build.rs` and `prime` check the record with, hash the
    /// helper's sources alike: otherwise every release build would stop, and
    /// running build.sh would not help.
    #[test]
    #[cfg(unix)]
    fn sources_hashed_alike() {
        let script = repo().join("helper/sources.sh");
        let output = std::process::Command::new("sh")
            .arg(script)
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        assert!(stderr.is_empty(), "{stderr}");
        let hash = String::from_utf8(output.stdout).unwrap();
        assert_eq!(hash.trim(), tree::hash(repo(), &tree::HELPER));
    }

    /// What `prime` prints when the helper did not show up: one way on, and
    /// no claim that RESET starts the HP system (FW1 may hold another
    /// program). Test B offers no RESET at all: an earlier run may have left
    /// the test pattern.
    #[test]
    fn not_on_usb_texts() {
        let e: Box<dyn std::error::Error> = not_on_usb().into();
        for command in ["backup", "write-test 0-3 --check-only", "write-test 2400"] {
            let args: Vec<String> = command.split(' ').map(str::to_owned).collect();
            let text = crate::error_text(&args, e.as_ref());
            assert!(!text.contains("HP firmware"), "{command}: {text}");
            let resets = text.matches("RESET").count();
            let expected = usize::from(!command.ends_with("2400"));
            assert_eq!(resets, expected, "{command}: {text}");
            assert!(text.contains("the same command"), "{command}: {text}");
        }
    }

    /// `prime` computes the hash of its build as `build.rs` did, a moment
    /// ago: otherwise `check_build` would refuse every time.
    #[test]
    fn build_hashed_alike() {
        assert_eq!(tree::build(repo()), env!("PRIME_BUILD"));
    }

    /// No file of `tool/` is missing in that hash, but for the tests of the
    /// helper, which run on the computer, and what builds leave there.
    #[test]
    fn everything_hashed() {
        let mut folders = vec![repo().join("tool")];
        let mut missing = Vec::new();
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let name = path.strip_prefix(repo()).unwrap().to_str().unwrap();
                let covered = |paths: &[&str]| {
                    let at = |path: &&str| Path::new(name).starts_with(path);
                    paths.iter().any(at)
                };
                if covered(&tree::PRIME) || covered(&tree::HELPER) {
                    continue;
                }
                if path.is_dir() {
                    if !["tool/target", "tool/helper-tests"].contains(&name) {
                        folders.push(path);
                    }
                } else if !name.ends_with("/.DS_Store") {
                    missing.push(name.to_owned());
                }
            }
        }
        assert_eq!(missing, Vec::<String>::new());
    }

    /// The record's hash, only while the record is about the image as it
    /// is.
    #[test]
    fn image_sources_of_the_record() {
        let sources = Sources::new("image");
        let hash = tree::hash(&sources.0, &tree::HELPER);
        assert_eq!(tree::image_sources(&sources.0), hash);
        // The sources changed: the image is still the one recorded.
        sources.write("helper/src/main.rs", "fn main() { /* changed */ }");
        assert_eq!(tree::image_sources(&sources.0), hash);
        // Another image.
        sources.write(tree::IMAGE, "another image");
        assert_eq!(tree::image_sources(&sources.0), "");
        sources.record();
        assert_eq!(
            tree::image_sources(&sources.0),
            tree::hash(&sources.0, &tree::HELPER)
        );
        fs::remove_file(sources.0.join(tree::RECORD)).unwrap();
        assert_eq!(tree::image_sources(&sources.0), "");
    }

    /// A copy of the files `tree` hashes, in the temporary folder, deleted
    /// when dropped.
    struct Sources(std::path::PathBuf);

    impl Sources {
        /// Some helper sources, prime's own, an image and its record, as
        /// `helper/build.sh` writes it.
        fn new(name: &str) -> Sources {
            let repo =
                env::temp_dir().join(format!("prime-test-sources-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&repo);
            for (path, text) in [
                ("helper/src/main.rs", "fn main() {}"),
                ("tool/src/main.rs", "fn main() {}"),
                (tree::IMAGE, "image"),
            ] {
                let path = repo.join(path);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, text).unwrap();
            }
            let sources = Sources(repo);
            sources.record();
            sources
        }

        /// What `helper/build.sh` records for the sources as they are.
        fn record(&self) {
            let image = Sha256::digest(fs::read(self.0.join(tree::IMAGE)).unwrap());
            let image: String = image.iter().map(|b| format!("{b:02x}")).collect();
            let sources = tree::hash(&self.0, &tree::HELPER);
            fs::write(self.0.join(tree::RECORD), format!("{sources}\n{image}\n")).unwrap();
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    impl Drop for Sources {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Before writing, `prime` refuses unless `tool/install.sh` built it
    /// from the sources as they are, with an image built from them, and it
    /// starts that image.
    #[test]
    fn checked_build() {
        /// tool/install.sh built it, and PRIME_HELPER_IMAGE is not set.
        const INSTALLED: (bool, bool) = (true, false);
        let check = |sources: &Sources, built: &str, (fresh, custom): (bool, bool)| {
            check_build_at(&Build {
                repo: &sources.0,
                built,
                fresh,
                custom,
            })
        };
        let refusal = |sources: &Sources, built: &str, how: (bool, bool)| {
            let e = check(sources, built, how).unwrap_err();
            assert!(e.is::<Advice>(), "{e}");
            let e = e.to_string();
            assert!(e.ends_with("\nNothing was done on the calculator."), "{e}");
            // The repository's path stands on a line of its own.
            narrow_error(&e.replace(&sources.0.display().to_string(), "REPO"));
            e
        };
        let sources = Sources::new("build");
        let built = tree::build(&sources.0);
        check(&sources, &built, INSTALLED).unwrap();

        // Not installed by tool/install.sh, or PRIME_HELPER_IMAGE is set.
        let e = refusal(&sources, &built, (false, false));
        assert!(e.contains("not installed by tool/install.sh"), "{e}");
        let path = format!("`sh tool/install.sh` in\n  {}\n", sources.0.display());
        assert!(e.contains(&path), "{e}");
        for fresh in [true, false] {
            let e = refusal(&sources, &built, (fresh, true));
            assert!(e.contains("PRIME_HELPER_IMAGE is set"), "{e}");
        }

        // prime's own code changed since it was built, or how it is built
        // and installed.
        let mut built = built;
        for path in [
            "tool/src/main.rs",
            "tool/.cargo/config.toml",
            "tool/install.sh",
        ] {
            sources.write(path, "changed");
            let e = refusal(&sources, &built, INSTALLED);
            let repo = format!("than\n  {}\nholds now", sources.0.display());
            assert!(
                e.contains("built from other sources") && e.contains(&repo),
                "{e}"
            );
            assert!(e.contains("`sh tool/install.sh`"), "{e}");
            built = tree::build(&sources.0);
            check(&sources, &built, INSTALLED).unwrap();
        }

        // The helper's sources changed, and helper/build.sh did not run.
        sources.write("helper/src/main.rs", "fn main() { /* changed */ }");
        let e = refusal(&sources, &built, INSTALLED);
        assert!(
            e.contains("Run `sh helper/build.sh`, then `sh tool/install"),
            "{e}"
        );
        // It ran, and prime was not installed again.
        sources.record();
        let e = refusal(&sources, &built, INSTALLED);
        assert!(e.contains("built from other sources than"), "{e}");
        let built = tree::build(&sources.0);
        check(&sources, &built, INSTALLED).unwrap();

        // A new image, without its record.
        sources.write(tree::IMAGE, "another image");
        let e = refusal(&sources, &built, INSTALLED);
        assert!(e.contains("`sh helper/build.sh`"), "{e}");

        // The sources are gone.
        let gone = Sources::new("gone");
        let built = tree::build(&gone.0);
        fs::remove_file(gone.0.join(tree::RECORD)).unwrap();
        let e = refusal(&gone, &built, INSTALLED);
        let path = format!(
            "can't find the sources it was built from:\n  {}\n",
            gone.0.display()
        );
        assert!(e.contains(&path), "{e}");
    }
}
