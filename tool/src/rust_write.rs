//! Writing blocks with the Rust helper, for `prime install --rust` and
//! `prime restore --rust`. It keeps to the safety rules of `PLAN.md` (2.1),
//! which the comments name by number:
//!
//! - Never blocks 0-3, which need a way of their own (rule 5), and never
//!   data that would make a block look bad.
//! - Before the first erase, the helper learns all the blocks that will be
//!   written: until each of them is, it does not restart the calculator,
//!   whatever happens in between (rule 13).
//! - Up to [`PER_COMMAND`] blocks go in one command, right after an unlock.
//!   The helper erases, programs and checks each of them.
//! - Then the computer reads each block back itself, and compares it with
//!   what it sent: every bit has to be the same (rule 10).
//! - A block that failed, or did not read back the same, gets one second
//!   try (rule 6). If that fails too, or too many blocks need one, the
//!   writing stops.
//! - After an error the calculator is not restarted (rule 13): the helper
//!   keeps running, and the same command goes on, since both commands
//!   compare first and write what still differs (rule 12).
//!
//! Every error from here is [`Advice`]: it says whether the flash changed,
//! and what to do next.

use std::collections::HashSet;
use std::error::Error;
use std::io::Write;

use prime_protocol::{BlockResult, MAX_ERASES, Status};

use crate::Result;
use crate::format::{FCB_BLOCKS, Geometry, consecutive, differing_bits, linux_bad};
use crate::rust_helper::{
    self, Advice, NandRefused, ReadFailed, RustHelper, SAME_COMMAND, Transport, failure,
};
use crate::usb::UsbLink;
use crate::util::{Meter, plural, times, wrapped};

/// Blocks per write command, about 3 seconds.
const PER_COMMAND: u32 = 16;

/// So many blocks may need a second try in one run. More than that is not
/// about worn-out blocks, but about the whole chip, or its driver.
const MAX_SECOND_TRIES: usize = 3;

/// Which command writes: its errors say what to do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Install,
    Restore,
}

impl Job {
    /// How to do the same without the Rust helper.
    fn linux_way(self) -> &'static str {
        match self {
            Job::Install => "`prime install` (or `prime restore` with your backup) without --rust",
            Job::Restore => "`prime restore` without --rust (and without --only and --skip)",
        }
    }
}

/// Start the Rust helper, or use the one that runs, and make sure that it
/// may write.
pub fn start(job: Job) -> Result<RustHelper<UsbLink>> {
    let helper = rust_helper::start().map_err(|e| nothing_written(job, e))?;
    may_write(&helper, job)?;
    Ok(helper)
}

/// Test A of `PLAN.md` found the NAND's status 0x60 when the helper started:
/// ready, and write-protected, so WP# reaches the chip. The helper's checks
/// of every erase and program rely on that (rule 1).
fn may_write<T: Transport>(helper: &RustHelper<T>, job: Job) -> Result<()> {
    if helper.info.nand_status & 0xC0 == 0x40 {
        return Ok(());
    }
    Err(advice(format!(
        "the NAND's status when the helper started:\n  {}\n\
         To write, the Rust helper needs a chip that is ready and write-protected then (0x60). \
         Nothing was written.\n{}",
        helper.nand_status(),
        without_rust(job)
    )))
}

/// What to do when the Rust helper is no use here.
fn without_rust(job: Job) -> String {
    format!(
        "To go on with the helper Linux: get to recovery mode again (with the tweezers, if Esc \
         does not work), then {}.",
        job.linux_way()
    )
}

/// An error that says itself what to do, in lines that fit a terminal.
fn advice(text: String) -> Box<dyn Error> {
    Advice(wrapped(&text)).into()
}

/// An error before this run wrote anything, with what to do next: the same
/// command again, or the helper Linux if the NAND is none for the Rust
/// helper. [`Advice`] says that itself.
pub fn nothing_written(job: Job, e: Box<dyn Error>) -> Box<dyn Error> {
    if e.is::<Advice>() {
        e
    } else if e.is::<NandRefused>() {
        // It ends with "Nothing was read or written."
        advice(format!("{e}\n{}", without_rust(job)))
    } else if e.is::<ReadFailed>() {
        advice(format!(
            "{e}\nNothing was written in this run.\nRun the same command again. If it stops there \
             again, the Rust helper can't read this NAND. {}",
            without_rust(job)
        ))
    } else {
        advice(format!(
            "{e}\nNothing was written in this run.\n{SAME_COMMAND}"
        ))
    }
}

/// Write `blocks`, in the order given. `contents` gives each block in
/// Linux's raw view, as backups hold it. `show`: the progress, on the
/// terminal; everything else goes to `out`. Returns the blocks that needed
/// a second try.
pub fn write<T: Transport>(
    helper: &mut RustHelper<T>,
    job: Job,
    blocks: &[u32],
    mut contents: impl FnMut(u32) -> Result<Vec<u8>>,
    show: bool,
    out: &mut impl Write,
) -> Result<Vec<u32>> {
    let geometry = helper.geometry;
    check_blocks(&geometry, blocks)
        .and_then(|()| helper.announce(blocks))
        .map_err(|e| nothing_written(job, e))?;
    let mut writer = Writer {
        meter: Meter::new(blocks.len() as u32, geometry.raw_block(), show),
        helper,
        job,
        changed: false,
        second_tries: Vec::new(),
        out,
    };
    for (first, count) in consecutive(blocks, PER_COMMAND) {
        let mut data = Vec::new();
        for block in first..first + count {
            let raw = contents(block).and_then(|raw| check_data(&geometry, block, raw));
            data.push(raw.map_err(|e| writer.interrupted(e))?);
        }
        // A command ends with the first block that the helper could not
        // write: the next one starts after it.
        let mut from = 0;
        while from < data.len() {
            from += writer.run(first + from as u32, &data[from..])?;
        }
    }
    writer.meter.finish();
    Ok(writer.second_tries)
}

/// Moves `block` to the end of `blocks`, if it is there: the block where the
/// boot program starts is written last, so that what was there before can
/// start as long as possible.
pub fn put_last(blocks: &mut Vec<u32>, block: u32) {
    if let Some(at) = blocks.iter().position(|&b| b == block) {
        blocks.remove(at);
        blocks.push(block);
    }
}

/// The blocks have to be on the NAND, each once, and none of the FCB's: the
/// callers' lists never have any of that.
fn check_blocks(geometry: &Geometry, blocks: &[u32]) -> Result<()> {
    let mut seen = HashSet::new();
    let wrong = blocks.iter().find(|&&block| {
        FCB_BLOCKS.contains(&block) || block >= geometry.blocks || !seen.insert(block)
    });
    match wrong {
        Some(block) => Err(format!("internal: block {block} is not one to write").into()),
        None => Ok(()),
    }
}

/// The data of a block must be a whole block, and must not carry a bad-block
/// mark: the block would never be written again.
fn check_data(geometry: &Geometry, block: u32, raw: Vec<u8>) -> Result<Vec<u8>> {
    if raw.len() != geometry.raw_block() {
        Err(format!("internal: {} bytes for block {block}", raw.len()).into())
    } else if linux_bad(geometry, &raw) {
        Err(format!("internal: the data for block {block} has a bad-block mark").into())
    } else {
        Ok(raw)
    }
}

/// What a block's status means for the next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    /// The helper wrote and checked it. Now read it back.
    ReadBack,
    /// A second try may help: the block is erased and written again, from
    /// its first page (rules 6 and 7).
    TryAgain,
    /// The helper has to start again first (rule 6).
    FreshHelper,
    /// Trying again would be wrong.
    Stop,
}

/// All statuses are listed, so that a new one has to be sorted here.
fn next(status: Status) -> Next {
    match status {
        Status::Ok => Next::ReadBack,
        Status::BadTransfer
        | Status::EraseFailed
        | Status::ProgramFailed
        | Status::VerifyFailed
        | Status::Unknown => Next::TryAgain,
        Status::TooManyErases => Next::FreshHelper,
        // MarkedBad: the block was not marked when it was read before.
        // WriteProtect: the chip's write protection can't be trusted.
        // The others don't come for a block.
        Status::MarkedBad
        | Status::WriteProtect
        | Status::Reserved
        | Status::Locked
        | Status::BadCommand
        | Status::OutOfRange
        | Status::NoNand
        | Status::Internal
        | Status::Unfinished
        | Status::Other(_) => Next::Stop,
    }
}

/// Whether the helper left a block with this status alone: it refused it
/// before the erase.
fn untouched(status: Status) -> bool {
    matches!(
        status,
        Status::MarkedBad | Status::BadTransfer | Status::TooManyErases | Status::Reserved
    )
}

/// One run of [`write`].
struct Writer<'a, T: Transport, W: Write> {
    helper: &'a mut RustHelper<T>,
    job: Job,
    /// This run may have changed the flash.
    changed: bool,
    /// The blocks that got a second try.
    second_tries: Vec<u32>,
    meter: Meter,
    out: &'a mut W,
}

impl<T: Transport, W: Write> Writer<'_, T, W> {
    /// Writes blocks from `first` on, `data` in Linux's raw view, with one
    /// command, then a second one for each block that failed. The command
    /// ends with the first block that the helper could not write. Returns
    /// how many blocks are done.
    fn run(&mut self, first: u32, data: &[Vec<u8>]) -> Result<usize> {
        let results = self.command(first, data)?;
        let mut failed = Vec::new();
        for (result, raw) in results.iter().zip(data) {
            match self.check(result, raw)? {
                None => self.meter.block(),
                Some(why) => {
                    self.note(&format!("Block {} failed: {why}.", result.block))?;
                    failed.push((result.block, raw, why));
                }
            }
        }
        for (block, raw, why) in failed {
            self.second_try(block, raw, &why)?;
        }
        Ok(results.len())
    }

    /// The one second try of a block (rule 6), after a first one that failed
    /// for `why`.
    fn second_try(&mut self, block: u32, raw: &[u8], why: &str) -> Result<()> {
        if self.second_tries.len() == MAX_SECOND_TRIES {
            return Err(self.too_many(block, why));
        }
        self.second_tries.push(block);
        self.note(&format!("Writing block {block} once more ..."))?;
        let results = self.command(block, &[raw.to_vec()])?;
        let [result] = results[..] else {
            return Err(self.interrupted("internal: not one result for one block".into()));
        };
        if let Some(again) = self.check(&result, raw)? {
            return Err(self.failed_twice(block, why, &again));
        }
        self.note(&format!("Block {block} is written and checked now."))?;
        self.meter.block();
        Ok(())
    }

    /// Prints a line of its own between the progress.
    fn note(&mut self, text: &str) -> Result<()> {
        self.meter.finish();
        writeln!(self.out, "{}", wrapped(&format!("  {text}")))
            .map_err(|e| self.interrupted(e.into()))
    }

    /// Sends one write command. The results: at least one, and at most one
    /// for each block.
    fn command(&mut self, first: u32, data: &[Vec<u8>]) -> Result<Vec<BlockResult>> {
        let pages: Vec<Vec<u8>> = data.iter().map(|raw| self.helper.chip_order(raw)).collect();
        match self.helper.write_blocks(first, &pages, false) {
            Ok(results) if !results.is_empty() && results.len() <= data.len() => {
                self.changed |= results.iter().any(|result| !untouched(result.status));
                Ok(results)
            }
            Ok(results) => {
                self.changed = true;
                let e = format!(
                    "internal: {} results for {} blocks",
                    results.len(),
                    data.len()
                );
                Err(self.interrupted(e.into()))
            }
            // The only one that says itself what to do: the helper refused to
            // unlock, so this command wrote nothing.
            Err(e) if e.is::<Advice>() => Err(self.locked()),
            Err(e) => {
                self.changed = true;
                Err(self.interrupted(e))
            }
        }
    }

    /// Whether a block is written now: what the helper says, and what the
    /// computer reads back. `Some`: why a second try is due.
    fn check(&mut self, result: &BlockResult, raw: &[u8]) -> Result<Option<String>> {
        match next(result.status) {
            Next::ReadBack => self.read_back(result.block, raw),
            Next::TryAgain => Ok(Some(failure(result))),
            Next::FreshHelper => Err(self.fresh_helper(result)),
            Next::Stop => Err(self.stopped(result)),
        }
    }

    /// Reads `block` back, the computer's own check (rule 10): it has to be
    /// `raw`, bit for bit. A page that the helper can't read is a failure
    /// of the block too; any other error is the connection's.
    fn read_back(&mut self, block: u32, raw: &[u8]) -> Result<Option<String>> {
        let mut found = Vec::new();
        let read = self.helper.read_blocks(block, 1, |_, data| {
            found = data;
            Ok(())
        });
        match read {
            Ok(()) => Ok(differences(&self.helper.geometry, &found, raw)),
            Err(e) => match e.downcast::<ReadFailed>() {
                Ok(failed) => Ok(Some(format!(
                    "page {} could not be read back (the helper's NAND error {})",
                    failed.page, failed.code
                ))),
                Err(e) => Err(self.interrupted(e)),
            },
        }
    }

    /// Whether the flash changed in this run.
    fn state(&self) -> &'static str {
        if self.changed {
            "The flash may be written only in part now: the program in it may not start."
        } else {
            "Nothing was written in this run."
        }
    }

    /// An error of the connection: the same command goes on from here.
    fn interrupted(&mut self, e: Box<dyn Error>) -> Box<dyn Error> {
        self.meter.finish();
        if !self.changed {
            return nothing_written(self.job, e);
        }
        advice(format!(
            "{e}\nThe flash may be written only in part now, so don't press RESET. Check the USB \
             cable, then run the same command again: it compares first, and writes what still \
             differs.\n\
             If the helper no longer runs on the calculator (its screen is dark, or says so), get \
             to recovery mode first. Esc may not work now; the tweezers always do."
        ))
    }

    /// For an error that another try would not help.
    fn stop(&self) -> String {
        format!(
            "{}\nStop here: keep this output, and take a photo of the calculator's screen, which \
             may say more.\nTo go on with the helper Linux later: get to recovery mode (with the \
             tweezers, if Esc does not work), then {}.",
            self.state(),
            self.job.linux_way()
        )
    }

    /// The helper refused to unlock, see `rust_helper`'s text for test B.
    fn locked(&mut self) -> Box<dyn Error> {
        self.meter.finish();
        advice(format!(
            "the helper refused to unlock for writing: its NAND was not ready when it started, or \
             it turned writing off after a block's write protection did not follow WP#. It stays \
             so until the helper starts again.\n{}\n\
             If an earlier message said to stop, stop here. Otherwise {FRESH_HELPER}",
            self.state()
        ))
    }

    fn fresh_helper(&mut self, result: &BlockResult) -> Box<dyn Error> {
        self.meter.finish();
        advice(format!(
            "block {} was erased {} since the helper started, and the helper erases a block at \
             most {MAX_ERASES} times until it starts again.\n{}\nStart it again: {FRESH_HELPER}",
            result.block,
            times(result.erases),
            self.state()
        ))
    }

    fn stopped(&mut self, result: &BlockResult) -> Box<dyn Error> {
        self.meter.finish();
        advice(format!(
            "writing block {}: {}.\n{}",
            result.block,
            failure(result),
            self.stop()
        ))
    }

    fn failed_twice(&mut self, block: u32, first: &str, then: &str) -> Box<dyn Error> {
        self.meter.finish();
        let go_on = match self.job {
            Job::Install => format!("The program has to go there. {}", self.stop()),
            Job::Restore => format!(
                "{}\nThe block may be worn out: keep this output, and take a photo of the \
                 calculator's screen. To write the other blocks, run the same command with \
                 --skip {block} (or add {block} to its list): it leaves the block as it is now. \
                 The helper still runs.",
                self.state()
            ),
        };
        advice(format!(
            "block {block} failed twice:\n  {first}\n  then: {then}\n{go_on}"
        ))
    }

    fn too_many(&mut self, block: u32, why: &str) -> Box<dyn Error> {
        advice(format!(
            "block {block} failed: {why}.\n\
             {} before it needed a second try: so many are not just worn out.\n{}",
            plural(self.second_tries.len(), "block"),
            self.stop()
        ))
    }
}

/// After [`Writer::locked`] and [`Writer::fresh_helper`].
const FRESH_HELPER: &str = "\
press RESET, get to recovery mode (with the tweezers, if Esc does not work now), and run the \
same command: it compares first, and writes what still differs.";

/// How `found` differs from `expected`, both a block in Linux's raw view, if
/// it does.
fn differences(geometry: &Geometry, found: &[u8], expected: &[u8]) -> Option<String> {
    if found.len() != expected.len() {
        return Some(format!("{} bytes read back", found.len()));
    }
    let pages: Vec<(usize, u32)> = found
        .chunks(geometry.raw_page())
        .zip(expected.chunks(geometry.raw_page()))
        .map(|(found, expected)| differing_bits(found, expected))
        .enumerate()
        .filter(|&(_, bits)| bits > 0)
        .collect();
    let (first, _) = *pages.first()?;
    let total: u32 = pages.iter().map(|(_, bits)| bits).sum();
    Some(format!(
        "{} in {} when read back, the first in page {first}",
        plural(total as usize, "wrong bit"),
        plural(pages.len(), "page")
    ))
}

/// A calculator with the small NAND of `nand::testing`, for the tests of
/// `install` and `restore`. Its helper keeps running from one command of
/// `prime` to the next.
#[cfg(test)]
pub mod testing {
    use prime_protocol::fake::{FakeChip, Op};

    use super::*;
    use crate::nand::testing::{BLOCKS, on_chip};
    use crate::rust_helper::Origin;
    use crate::rust_helper::testing::{Chip, TestLink, calculator_with, g2_info};
    use crate::util::testing::{args, narrow};

    pub struct Bench {
        pub link: TestLink,
        pub chip: Chip,
    }

    impl Bench {
        pub fn new(chip: FakeChip) -> Bench {
            let (link, _thread, chip) = calculator_with(g2_info(), chip);
            Bench { link, chip }
        }

        /// One command of `prime`: it connects to the helper, then runs `f`.
        /// Returns the result and what was printed.
        pub fn run<R>(
            &mut self,
            job: Job,
            f: impl FnOnce(&mut RustHelper<&mut TestLink>, &mut Vec<u8>) -> Result<R>,
        ) -> (Result<R>, String) {
            let mut out = Vec::new();
            let result = RustHelper::connect(&mut self.link, &Origin::Running)
                .map_err(|e| nothing_written(job, e))
                .and_then(|mut helper| {
                    may_write(&helper, job)?;
                    helper.pretend_blocks(BLOCKS);
                    f(&mut helper, &mut out)
                });
            let out = String::from_utf8(out).unwrap();
            narrow(&out);
            (result, out)
        }

        /// Waits until the helper has done what it received before the cable
        /// was pulled: it runs on a thread of its own.
        pub fn settle(&mut self) {
            RustHelper::connect(&mut self.link, &Origin::Running).unwrap();
        }

        /// The restart at the end of a command that did what it should.
        pub fn restart(&mut self) -> Result<()> {
            RustHelper::connect(&mut self.link, &Origin::Running)?.restart()
        }

        /// What the NAND holds, in Linux's raw view. The chip must not have
        /// seen anything it never should.
        pub fn nand(&self) -> Vec<u8> {
            let chip = self.chip.lock().unwrap();
            assert!(chip.violations.is_empty(), "{:?}", chip.violations);
            on_chip(&chip)
        }

        /// The blocks erased so far, in order.
        pub fn erased(&self) -> Vec<u32> {
            let erase = |op| match op {
                Op::Erase(block) => Some(block),
                _ => None,
            };
            let chip = self.chip.lock().unwrap();
            chip.changes().into_iter().filter_map(erase).collect()
        }
    }

    /// What `prime` prints for `e` from `command`: the error's own text and
    /// nothing else, as it is [`Advice`]; no line wider than a terminal.
    pub fn printed(command: &str, e: &(dyn Error + 'static)) -> String {
        assert!(e.is::<Advice>(), "{e}");
        let text = crate::error_text(&args(command), e);
        assert_eq!(text, format!("\nError: {e}\n"));
        narrow(&text);
        text
    }
}

#[cfg(test)]
mod tests {
    use prime_protocol::fake::FakeChip;

    use super::testing::{Bench, printed};
    use super::*;
    use crate::nand::testing::{BLOCKS, G, chip, data_block, get_block, nand, set_block};
    use crate::rust_helper::testing::{calculator_with, g2_info};
    use crate::rust_helper::{Origin, Unfinished};
    use crate::util::testing::flat;

    /// New data for block `n`, not the same length everywhere.
    fn new_data(n: u32) -> Vec<u8> {
        data_block([64, 3, 17, 0][n as usize % 4], 100 + n)
    }

    /// Writes [`new_data`] to `blocks`.
    fn write_new(bench: &mut Bench, job: Job, blocks: &[u32]) -> (Result<Vec<u32>>, String) {
        bench.run(job, |helper, out| {
            write(helper, job, blocks, |n| Ok(new_data(n)), false, out)
        })
    }

    /// The model NAND with [`new_data`] in `blocks`.
    fn with_new(blocks: impl IntoIterator<Item = u32>) -> Vec<u8> {
        let mut raw = nand();
        for n in blocks {
            set_block(&mut raw, n, &new_data(n));
        }
        raw
    }

    fn page(block: u32, n: u32) -> u32 {
        block * 64 + n
    }

    /// Runs longer than a command, in the order given, and nothing else.
    #[test]
    fn many_blocks() {
        let mut bench = Bench::new(chip(&nand()));
        let blocks: Vec<u32> = (8..12).chain(13..25).chain(26..32).chain([4, 12]).collect();
        let sent = bench.link.sent();
        let (result, out) = write_new(&mut bench, Job::Restore, &blocks);
        assert_eq!(result.unwrap(), []);
        assert_eq!(out, "");
        assert!(bench.nand() == with_new(blocks.iter().copied()));
        // Each once, in the order given.
        assert_eq!(bench.erased(), blocks);
        // 1 for `connect`; 5 runs, each with its announcement, an unlock and
        // a command; a transfer and a read command for each block.
        let runs = consecutive(&blocks, PER_COMMAND).len();
        assert_eq!(runs, 5);
        assert_eq!(bench.link.sent() - sent, 1 + 3 * runs + 2 * blocks.len());
        bench.restart().unwrap();

        // 17 blocks in a row need two commands.
        assert_eq!(
            consecutive(&(2000..2017).collect::<Vec<_>>(), PER_COMMAND),
            [(2000, 16), (2016, 1)]
        );
    }

    /// Nothing that should never be written gets as far as the helper.
    #[test]
    fn guards() {
        let all = |n| Ok(new_data(n));
        let refused = |blocks: &[u32], contents: &dyn Fn(u32) -> Result<Vec<u8>>| {
            let mut bench = Bench::new(chip(&nand()));
            let (result, _) = bench.run(Job::Restore, |helper, out| {
                write(helper, Job::Restore, blocks, contents, false, out)
            });
            let e = result.unwrap_err();
            printed("restore x --rust", e.as_ref());
            assert_eq!(bench.erased(), []);
            assert!(bench.nand() == nand());
            bench.restart().unwrap();
            e.to_string()
        };
        for blocks in [&[14, 3][..], &[0], &[14, BLOCKS], &[14, 15, 14]] {
            let e = refused(blocks, &all);
            let wrong = blocks[blocks.len() - 1];
            let start = format!("internal: block {wrong} is not one to write\nNothing was written");
            assert!(e.starts_with(&start), "{e}");
        }
        let e = refused(&[14, 15], &|n| Ok(new_data(n)[..2112].to_vec()));
        assert!(e.starts_with("internal: 2112 bytes for block 14\n"), "{e}");
        for page in 0..2 {
            let marked = |n| {
                let mut raw = new_data(n);
                raw[page * 2112 + 2048] = 0xFE;
                Ok(raw)
            };
            let e = refused(&[16], &marked);
            assert!(
                e.starts_with("internal: the data for block 16 has a bad-block mark\n"),
                "{e}"
            );
        }
        // The backup file went away.
        let e = refused(&[14, 15], &|_| Err("no such file".into()));
        assert!(e.starts_with("no such file\nNothing was written"), "{e}");
    }

    /// A block that fails once is written again, alone.
    #[test]
    fn second_try() {
        type Wrong = fn(&mut FakeChip);
        // Reads of page 5 of block 14: the check after the erase, the one
        // after the program, the whole block, then the computer's.
        let cases: [(Wrong, &str); 4] = [
            (
                |chip| {
                    chip.flips.insert(page(14, 5), (1, 2));
                },
                "Block 14 failed: the block did not read back as it should (page 5, NAND status \
                 0xe0, erased once since the helper started).",
            ),
            (
                |chip| {
                    chip.flips.insert(page(14, 5), (3, 1));
                },
                "Block 14 failed: 1 wrong bit in 1 page when read back, the first in page 5.",
            ),
            (
                |chip| {
                    chip.read_errors.insert(page(14, 5), (3, 1, 7));
                },
                "Block 14 failed: page 5 could not be read back (the helper's NAND error 7).",
            ),
            (
                |chip| {
                    chip.read_errors.insert(page(14, 5), (0, 2, 9));
                },
                "Block 14 failed: the block did not read back as it should (page 5, NAND status \
                 0xe0, the helper's NAND error 9, erased once since the helper started).",
            ),
        ];
        for (wrong, why) in cases {
            let mut nand_chip = chip(&nand());
            wrong(&mut nand_chip);
            let mut bench = Bench::new(nand_chip);
            let (result, out) = write_new(&mut bench, Job::Restore, &[12, 13, 14, 15, 16]);
            assert_eq!(result.unwrap(), [14], "{out}");
            assert_eq!(
                flat(&out),
                format!(
                    "{why} Writing block 14 once more ... Block 14 is written and checked now."
                )
            );
            assert!(bench.nand() == with_new(12..17));
            let mut erased = bench.erased();
            erased.sort_unstable();
            assert_eq!(erased, [12, 13, 14, 14, 15, 16]);
            bench.restart().unwrap();
        }
    }

    /// Damaged on the way to the helper: it writes nothing then, and the
    /// second try does.
    #[test]
    fn damaged_transfer() {
        let mut bench = Bench::new(chip(&nand()));
        // After the commands of `connect`, the announcement, the unlock and
        // the write: the second block.
        bench.link.damage_sent = Some(bench.link.sent() + 5);
        let (result, out) = write_new(&mut bench, Job::Restore, &[12, 13, 14]);
        assert_eq!(result.unwrap(), [13]);
        assert!(
            flat(&out).starts_with("Block 13 failed: the block's data did not arrive whole ("),
            "{out}"
        );
        assert!(bench.nand() == with_new(12..15));
        assert_eq!(bench.erased(), [12, 13, 14]);
        bench.restart().unwrap();
    }

    /// Two failures in a row of one block end the writing, with both
    /// reasons, and what to do depends on the command.
    #[test]
    fn failed_twice() {
        let failing = || {
            let mut chip = chip(&nand());
            chip.fail_program.insert(page(14, 2));
            chip
        };
        let mut bench = Bench::new(failing());
        let (result, out) = write_new(&mut bench, Job::Restore, &[12, 13, 14, 15]);
        let e = result.unwrap_err();
        let text = flat(&printed("restore x --rust", e.as_ref()));
        assert_eq!(
            text,
            "Error: block 14 failed twice: the chip reported a failed program: the block went bad \
             (page 2, NAND status 0xe1, erased once since the helper started) then: the chip \
             reported a failed program: the block went bad (page 2, NAND status 0xe1, erased 2 \
             times since the helper started) The flash may be written only in part now: the \
             program in it may not start. The block may be worn out: keep this output, and take a \
             photo of the calculator's screen. To write the other blocks, run the same command \
             with --skip 14 (or add 14 to its list): it leaves the block as it is now. The helper \
             still runs."
        );
        assert!(
            flat(&out).ends_with("Writing block 14 once more ..."),
            "{out}"
        );
        assert_eq!(bench.erased(), [12, 13, 14, 14]);
        // The helper does not restart the calculator now.
        assert!(bench.restart().unwrap_err().is::<Unfinished>());
        bench.nand();

        let mut bench = Bench::new(failing());
        let (result, _) = write_new(&mut bench, Job::Install, &[14]);
        let e = result.unwrap_err();
        let text = flat(&printed("install x --rust", e.as_ref()));
        assert!(
            text.ends_with(
                "The program has to go there. The flash may be written only in part now: the \
                 program in it may not start. Stop here: keep this output, and take a photo of \
                 the calculator's screen, which may say more. To go on with the helper Linux \
                 later: get to recovery mode (with the tweezers, if Esc does not work), then \
                 `prime install` (or `prime restore` with your backup) without --rust."
            ),
            "{text}"
        );
    }

    /// An erase that fails, an erase and a program that never end.
    #[test]
    fn other_failures() {
        type Wrong = fn(&mut FakeChip);
        let cases: [(Wrong, &str); 3] = [
            (
                |chip| {
                    chip.fail_erase.insert(14);
                },
                "a failed erase: the block went bad (NAND status 0xe1,",
            ),
            (
                |chip| {
                    chip.timeout_erase.insert(14);
                },
                "the block's state is unknown (the helper's NAND error 83,",
            ),
            (
                |chip| {
                    chip.timeout_program.insert(page(14, 1));
                },
                "the block's state is unknown (page 1, the helper's NAND error 93,",
            ),
        ];
        for (wrong, why) in cases {
            let mut nand_chip = chip(&nand());
            wrong(&mut nand_chip);
            let mut bench = Bench::new(nand_chip);
            let (result, _) = write_new(&mut bench, Job::Restore, &[14]);
            let e = result.unwrap_err();
            let text = flat(&printed("restore x --rust", e.as_ref()));
            assert_eq!(text.matches(why).count(), 2, "{text}");
            assert_eq!(bench.erased(), [14, 14]);
        }
    }

    /// Three blocks may need a second try in one run, not four.
    #[test]
    fn too_many_second_tries() {
        let failing = |blocks: &[u32]| {
            let mut chip = chip(&nand());
            for &block in blocks {
                // The computer's read back of page 2, which all of them have.
                chip.flips.insert(page(block, 2), (3, 1));
            }
            chip
        };
        let mut bench = Bench::new(failing(&[13, 14, 16]));
        let blocks: Vec<u32> = (12..19).collect();
        let (result, _) = write_new(&mut bench, Job::Restore, &blocks);
        assert_eq!(result.unwrap(), [13, 14, 16]);
        assert!(bench.nand() == with_new(12..19));
        bench.restart().unwrap();

        let mut bench = Bench::new(failing(&[13, 14, 16, 17]));
        let (result, _) = write_new(&mut bench, Job::Restore, &blocks);
        let e = result.unwrap_err();
        let text = flat(&printed("restore x --rust", e.as_ref()));
        assert!(
            text.starts_with(
                "Error: block 17 failed: 1 wrong bit in 1 page when read back, the first in page \
                 2. 3 blocks before it needed a second try: so many are not just worn out. The \
                 flash may be written only in part now: the program in it may not start. Stop \
                 here: keep this output, and take a photo of the calculator's screen, which may \
                 say more. To go on with the helper Linux later: get to recovery mode (with the \
                 tweezers, if Esc does not work), then `prime restore` without --rust (and \
                 without --only and --skip)."
            ),
            "{text}"
        );
        // No second try for the fourth.
        assert_eq!(bench.erased().iter().filter(|&&b| b == 17).count(), 1);
    }

    /// No second try where it would be wrong: the write protection does not
    /// work, or the block is marked bad.
    #[test]
    fn stops() {
        let mut nand_chip = chip(&nand());
        nand_chip.wp_stuck = true;
        let mut bench = Bench::new(nand_chip);
        let (result, _) = write_new(&mut bench, Job::Restore, &[12, 13]);
        let e = result.unwrap_err();
        let text = flat(&printed("restore x --rust", e.as_ref()));
        assert!(
            text.starts_with(
                "Error: writing block 12: the write protection did not follow WP#: writing is off \
                 (NAND status 0xe0, erased once since the helper started). The flash may be \
                 written only in part now: the program in it may not start. Stop here: keep this \
                 output,"
            ),
            "{text}"
        );
        assert_eq!(bench.erased(), [12]);
        // The same command again: the helper writes nothing any more.
        let (result, _) = write_new(&mut bench, Job::Restore, &[12, 13]);
        let e = result.unwrap_err();
        let text = flat(&printed("restore x --rust", e.as_ref()));
        assert!(
            text.starts_with("Error: the helper refused to unlock for writing: its NAND was not"),
            "{text}"
        );
        assert!(
            text.ends_with(
                "It stays so until the helper starts again. Nothing was written in this run. If \
                 an earlier message said to stop, stop here. Otherwise press RESET, get to \
                 recovery mode (with the tweezers, if Esc does not work now), and run the same \
                 command: it compares first, and writes what still differs."
            ),
            "{text}"
        );
        assert_eq!(bench.erased(), [12]);

        // Marked since it was compared. Nothing is written.
        let mut nand_chip = chip(&nand());
        nand_chip.mark_factory_bad(14);
        let mut bench = Bench::new(nand_chip);
        let (result, _) = write_new(&mut bench, Job::Restore, &[14, 15]);
        let e = result.unwrap_err();
        let text = flat(&printed("restore x --rust", e.as_ref()));
        assert!(
            text.starts_with(
                "Error: writing block 14: the block carries a bad-block mark (erased 0 times \
                 since the helper started). Nothing was written in this run. Stop here:"
            ),
            "{text}"
        );
        assert_eq!(bench.erased(), []);
        bench.restart().unwrap();
    }

    /// The helper erases a block three times, then it has to start again.
    #[test]
    fn erased_too_often() {
        let mut bench = Bench::new(chip(&nand()));
        for _ in 0..3 {
            write_new(&mut bench, Job::Restore, &[14]).0.unwrap();
        }
        let (result, _) = write_new(&mut bench, Job::Restore, &[13, 14]);
        let e = result.unwrap_err();
        let text = flat(&printed("restore x --rust", e.as_ref()));
        assert_eq!(
            text,
            "Error: block 14 was erased 3 times since the helper started, and the helper erases a \
             block at most 3 times until it starts again. The flash may be written only in part \
             now: the program in it may not start. Start it again: press RESET, get to recovery \
             mode (with the tweezers, if Esc does not work now), and run the same command: it \
             compares first, and writes what still differs."
        );
        assert_eq!(bench.erased(), [14, 14, 14, 13]);
        // Nothing changed if it is the first block.
        let (result, _) = write_new(&mut bench, Job::Restore, &[14]);
        let text = flat(&result.unwrap_err().to_string());
        assert!(
            text.contains("again. Nothing was written in this run. Start"),
            "{text}"
        );
    }

    /// A lost connection before the first write, and after it.
    #[test]
    fn lost_connection() {
        // `connect` takes 2 transfers, the announcement 2, the unlock 2, the
        // command 2; then for each block its data and the result.
        for (at, changed) in [
            (0, false),
            (1, false),
            (2, false),
            (3, false),
            (4, true),
            (8, true),
            (11, true),
        ] {
            let mut bench = Bench::new(chip(&nand()));
            bench.link.unplug = Some(at);
            let (result, _) = write_new(&mut bench, Job::Restore, &[12, 13]);
            let e = result.unwrap_err();
            let text = flat(&printed("restore x --rust", e.as_ref()));
            assert!(text.contains("the cable is out"), "{text}");
            let end = if changed {
                "The flash may be written only in part now, so don't press RESET. Check the USB \
                 cable, then run the same command again: it compares first, and writes what still \
                 differs. If the helper no longer runs on the calculator (its screen is dark, or \
                 says so), get to recovery mode first. Esc may not work now; the tweezers always \
                 do."
            } else {
                "Nothing was written in this run. Check the USB cable, then run the same command \
                 again. If the helper no longer runs on the calculator (its screen says so), put \
                 the calculator into recovery mode first."
            };
            assert!(text.ends_with(end), "{at}: {text}");
            bench.link.plug_in();
            let (result, _) = write_new(&mut bench, Job::Restore, &[12, 13]);
            assert_eq!(result.unwrap(), []);
            assert!(bench.nand() == with_new([12, 13]));
            bench.restart().unwrap();
        }
    }

    /// Before anything is written: a NAND that is no good for the Rust
    /// helper, and one whose write protection was not on at the start.
    #[test]
    fn not_this_nand() {
        let refused = NandRefused("the NAND is another one.\nNothing was read or written.".into());
        let e = nothing_written(Job::Install, refused.into());
        assert_eq!(
            flat(&printed("install x --rust", e.as_ref())),
            "Error: the NAND is another one. Nothing was read or written. To go on with the \
             helper Linux: get to recovery mode again (with the tweezers, if Esc does not work), \
             then `prime install` (or `prime restore` with your backup) without --rust."
        );
        // Advice stays as it is.
        let e = nothing_written(Job::Install, Advice("as it is".into()).into());
        assert_eq!(e.to_string(), "as it is");

        for status in [0xE0, 0x20, 0xA0] {
            let mut info = g2_info();
            info.nand_status = status;
            let (link, _thread, _) = calculator_with(info, chip(&nand()));
            let helper = RustHelper::connect(link, &Origin::Running).unwrap();
            let e = may_write(&helper, Job::Restore).unwrap_err();
            let text = flat(&printed("restore x --rust", e.as_ref()));
            assert!(text.contains(&format!("{status:#04x}, ")), "{text}");
            assert!(
                text.contains("(0x60). Nothing was written. To go on with"),
                "{text}"
            );
        }
    }

    /// Every status from the helper has its next step, and its place in
    /// [`untouched`].
    #[test]
    fn statuses() {
        let next_steps: Vec<Next> = (0..17).map(|n| next(Status::from_u32(n))).collect();
        let again = [7, 8, 9, 10, 12];
        for (n, step) in next_steps.iter().enumerate() {
            let expected = match n {
                0 => Next::ReadBack,
                11 => Next::FreshHelper,
                n if again.contains(&n) => Next::TryAgain,
                _ => Next::Stop,
            };
            assert_eq!(*step, expected, "status {n}");
        }
        let left: Vec<u32> = (0..17)
            .filter(|&n| untouched(Status::from_u32(n)))
            .collect();
        assert_eq!(left, [6, 7, 11, 14]);
    }

    #[test]
    fn starts_last() {
        let mut blocks = vec![4, 12, 13, 30];
        put_last(&mut blocks, 12);
        assert_eq!(blocks, [4, 13, 30, 12]);
        put_last(&mut blocks, 5);
        assert_eq!(blocks, [4, 13, 30, 12]);
    }

    #[test]
    fn what_differs() {
        let raw = get_block(&nand(), 16).to_vec();
        assert_eq!(differences(&G, &raw, &raw), None);
        let mut other = raw.clone();
        other[3 * 2112 + 7] ^= 0b101;
        other[60 * 2112 + 2111] ^= 1;
        assert_eq!(
            differences(&G, &other, &raw).unwrap(),
            "3 wrong bits in 2 pages when read back, the first in page 3"
        );
        assert_eq!(
            differences(&G, &raw[1..], &raw).unwrap(),
            "135167 bytes read back"
        );
    }
}
