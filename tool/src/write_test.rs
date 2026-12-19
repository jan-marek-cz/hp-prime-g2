//! `prime write-test`: the first tests of erasing and writing with the Rust
//! helper on a calculator, tests A and B of `PLAN.md` (2.7). Not in
//! `prime help`: it is for these tests only.
//!
//! - `prime write-test BLOCKS --check-only` (test A): the bad-block marks of
//!   BLOCKS, as the helper checks them before it erases a block. Nothing is
//!   written.
//! - `prime write-test BLOCK` (test B): a test pattern into one empty block,
//!   read back exactly; then the block is erased and read back as erased.
//!   The block has to be erased, or hold only parts of the pattern from a
//!   test that stopped half way: then the same command finishes it. The
//!   test erases the block twice, so it runs only while the helper may
//!   still do that (`prime_protocol::MAX_ERASES` per block until it starts
//!   again); with one erase left, it only erases the pattern's rest.
//!
//! Both leave the helper running, so that the next `prime backup --rust`
//! uses it without recovery mode. Test B runs only with a `prime` built from
//! the sources as they are now (`rust_helper::check_build`).

use std::error::Error;
use std::io::{self, Write};

use prime_protocol::{
    BlockResult, Geometry as NandGeometry, MAX_ERASES, RESULT_FCB, RESULT_UNREADABLE, Status,
};

use crate::Result;
use crate::format::{block_list, parse_block_list};
use crate::rust_helper::{
    self, Advice, NandRefused, ReadFailed, RustHelper, Transport, status_text,
};
use crate::session::RECOVERY_STEPS;
use crate::uuu;

const USAGE: &str = "usage: prime write-test BLOCKS --check-only, or prime write-test BLOCK";

/// The pages of a block that get the test pattern. The others stay erased,
/// as in a block that HP left half written: the helper must leave them so.
const PATTERN_PAGES: usize = 48;

/// Blocks at either end that test B leaves alone: the boot ROM's FCB and
/// DBBT blocks at the start, room for bad-block tables at the end.
const KEEP_CLEAR: u32 = 8;

/// How many differing bytes an error lists.
const SHOWN: usize = 4;

const STILL_RUNS: &str = "\
The helper still runs on the calculator: the next `prime backup --rust` uses
it. Or press RESET on the calculator's back.";

/// For a fresh helper, whose erase counts start at 0.
const RESTART: &str = "\
Press RESET on the calculator's back, put it into recovery mode again, and
run the same command.";

/// What to do after an error of test B that says nothing itself about the
/// block (`main` adds it, in place of `rust_helper::AFTER_ERROR`). Not RESET:
/// an earlier run may have left the test pattern in the block, and the same
/// command is what erases it.
pub const AFTER_ERROR: &str = "\
Run the same command again. If the helper no longer runs on the calculator
(its screen says so), put the calculator into recovery mode first.";

pub fn run(args: &[String]) -> Result<()> {
    // Nothing was started yet: no advice about the helper.
    let (blocks, check_only) = parse_args(args).map_err(|e| Advice(e.to_string()))?;
    let mut out = io::stdout();
    if check_only {
        println!(
            "Check of the bad-block marks of blocks {}, with the Rust helper.\n\
             Nothing is written to the calculator.\n\n{RECOVERY_STEPS}{}{}",
            block_list(&blocks),
            uuu::sudo_note(),
            rust_helper::IF_STUCK
        );
        let mut helper = rust_helper::start()?;
        check(&mut helper, &blocks, &mut out)?;
    } else {
        let block = blocks[0];
        // Test B writes with this prime's code, and its helper.
        rust_helper::check_build()?;
        println!(
            "Test of writing with the Rust helper: block {block} gets a test pattern, is\n\
             read back, erased, and read back again. Nothing else is written.\n\
             This prime may write: {}\n\n\
             {RECOVERY_STEPS}{}{}",
            rust_helper::installed(),
            uuu::sudo_note(),
            rust_helper::IF_STUCK
        );
        let mut helper = rust_helper::start().map_err(|e| nothing_written(block, e))?;
        write_and_erase(&mut helper, block, &mut out)?;
    }
    println!("\n{STILL_RUNS}");
    Ok(())
}

/// The blocks, and whether only to check them.
fn parse_args(args: &[String]) -> Result<(Vec<u32>, bool)> {
    let mut list = None;
    let mut check_only = false;
    for arg in args {
        match arg.as_str() {
            "--check-only" => check_only = true,
            other if !other.starts_with('-') && list.is_none() => list = Some(other),
            _ => return Err(USAGE.into()),
        }
    }
    let blocks = parse_block_list(list.ok_or(USAGE)?)?;
    if !check_only {
        match blocks[..] {
            [block] if block >= KEEP_CLEAR => {}
            [block] => {
                return Err(format!(
                    "block {block}: the test writes no block before block {KEEP_CLEAR}"
                )
                .into());
            }
            _ => return Err("the test writes one block: give one block number".into()),
        }
    }
    Ok((blocks, check_only))
}

/// Test A: the marks of `blocks`, as the helper sees them, then a summary.
fn check<T: Transport>(
    helper: &mut RustHelper<T>,
    blocks: &[u32],
    out: &mut impl Write,
) -> Result<()> {
    let total = helper.info.geometry.blocks;
    if let Some(&beyond) = blocks.iter().find(|&&block| block >= total) {
        return Err(format!("block {beyond} is not on the NAND: it has {total} blocks").into());
    }
    writeln!(out, "\nThe helper's check of each block:")?;
    let (mut good, mut marked, mut fcb, mut other) = (vec![], vec![], vec![], vec![]);
    for (first, count) in consecutive(blocks) {
        for result in helper.check_blocks(first, count)? {
            writeln!(out, "  block {:>4}: {}", result.block, describe(&result))?;
            match result.status {
                Status::Ok => good.push(result.block),
                Status::MarkedBad => marked.push(result.block),
                _ => other.push(result.block),
            }
            if result.bits & RESULT_FCB != 0 {
                fcb.push(result.block);
            }
        }
    }
    writeln!(out)?;
    for (what, list) in [
        ("Marked bad", &marked),
        ("With an FCB", &fcb),
        ("Good", &good),
        ("Other answers", &other),
    ] {
        if !list.is_empty() {
            writeln!(out, "{what}: {}.", block_list(list))?;
        }
    }
    writeln!(
        out,
        "The NAND's status when the helper started: {}.",
        helper.nand_status()
    )?;
    Ok(())
}

/// Sorted blocks as runs of consecutive ones: first and count.
fn consecutive(blocks: &[u32]) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &block in blocks {
        match runs.last_mut() {
            Some((first, count)) if *first + *count == block => *count += 1,
            _ => runs.push((block, 1)),
        }
    }
    runs
}

/// A block's marks and what the helper makes of them.
fn describe(result: &BlockResult) -> String {
    let [a, b] = result.marks;
    let mut text = match result.status {
        Status::Ok => format!("good (marks {a:02x} {b:02x})"),
        Status::MarkedBad if result.bits & RESULT_UNREADABLE != 0 => format!(
            "marked bad: page 0 or 1 could not be read (the helper's NAND error {})",
            result.error
        ),
        Status::MarkedBad => format!("marked bad (marks {a:02x} {b:02x})"),
        status => format!("{} (marks {a:02x} {b:02x})", status_text(status)),
    };
    if result.bits & RESULT_FCB != 0 {
        text.push_str(", an FCB");
    }
    text
}

/// Test B on `block`. Its errors fit a terminal of 80 columns
/// ([`wrapped`]).
fn write_and_erase<T: Transport>(
    helper: &mut RustHelper<T>,
    block: u32,
    out: &mut impl Write,
) -> Result<()> {
    try_write_and_erase(helper, block, out).map_err(|e| {
        let text = wrapped(&e.to_string());
        if e.is::<Advice>() {
            Advice(text).into()
        } else {
            text.into()
        }
    })
}

/// `text` as `main` prints an error (after "Error: "), in a terminal of 80
/// columns: a line too wide for it is broken at spaces, and goes on
/// indented as it was, 2 more if it was indented.
fn wrapped(text: &str) -> String {
    const WIDTH: usize = 80;
    let mut wrapped = String::new();
    let mut width = WIDTH - "Error: ".len();
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            wrapped.push('\n');
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let more = if indent > 0 { indent + 2 } else { 0 };
        let mut column = 0;
        for (i, word) in line[indent..].split(' ').enumerate() {
            let len = word.chars().count();
            if i == 0 {
                wrapped.push_str(&line[..indent]);
                column = indent;
            } else if column + 1 + len > width {
                wrapped.push('\n');
                wrapped.push_str(&" ".repeat(more));
                column = more;
                width = WIDTH;
            } else {
                wrapped.push(' ');
                column += 1;
            }
            wrapped.push_str(word);
            column += len;
        }
        width = WIDTH;
    }
    wrapped
}

/// [`write_and_erase`], its errors as they come.
fn try_write_and_erase<T: Transport>(
    helper: &mut RustHelper<T>,
    block: u32,
    out: &mut impl Write,
) -> Result<()> {
    let g = helper.info.geometry;
    let end = g.blocks.saturating_sub(KEEP_CLEAR);
    if block < KEEP_CLEAR || block >= end {
        return Err(Advice(format!(
            "block {block}: the test takes a block from {KEEP_CLEAR} to {}. Nothing was written.",
            end.saturating_sub(1)
        ))
        .into());
    }
    // What test A showed: the NAND ready, and WP# reaching it.
    if helper.info.nand_status & 0xC0 != 0x40 {
        return Err(Advice(format!(
            "the NAND's status when the helper started:\n  {}\n\
             Test B needs 0x60, as test A showed it.\n{}\n\
             Stop the tests here and keep this output.",
            helper.nand_status(),
            not_written(block)
        ))
        .into());
    }
    let pattern = pattern(g, block);

    // The block must be good, and erased, or hold only parts of the pattern.
    // The tests take a block that the backup shows empty and test A good:
    // anything else stops them, for a look at what the helper or the NAND
    // did there. A block this helper erased before may hold the pattern
    // from an earlier run.
    let check = only(
        helper
            .check_blocks(block, 1)
            .map_err(|e| nothing_written(block, e))?,
    )?;
    let stop = format!(
        "{}\nStop the tests here and keep this output.",
        match check.erases {
            0 => not_written(block),
            erases => earlier_run(block, erases),
        }
    );
    if check.status != Status::Ok || check.bits != 0 {
        return Err(Advice(format!(
            "the helper's check of block {block}:\n  {}\n{stop}",
            describe(&check)
        ))
        .into());
    }
    let now = match read_block(helper, block) {
        Ok(now) => now,
        // The NAND or its driver failed, not the connection.
        Err(e) if e.is::<ReadFailed>() => return Err(Advice(format!("{e}\n{stop}")).into()),
        Err(e) => return Err(nothing_written(block, e)),
    };
    let empty = now.iter().all(|&byte| byte == 0xFF);
    if !empty && let Some(at) = foreign(&now, &pattern) {
        let (page, byte) = (at / g.raw_page(), at % g.raw_page());
        return Err(Advice(format!(
            "block {block} is not empty: page {page}, byte {byte} reads {:#04x}, which the\n\
             test pattern can't leave there.\n{stop}",
            now[at]
        ))
        .into());
    }

    // Rule 6: until it starts again, the helper erases a block at most
    // MAX_ERASES times. The test takes two: the write's, and the last one.
    let left = MAX_ERASES.saturating_sub(check.erases);
    if empty {
        if left < 2 {
            return Err(Advice(format!(
                "{}\nNothing was written.\n{RESTART}",
                erased_too_often(block, check.erases)
            ))
            .into());
        }
        writeln!(out, "\nBlock {block} is good and erased.")?;
    } else {
        writeln!(
            out,
            "\nBlock {block} holds part of the test pattern, from a test that stopped\n\
             half way."
        )?;
        if left == 0 {
            return Err(Advice(format!(
                "{}\nIt still holds part of the test pattern: the same command then erases it.\n\
                 {RESTART}",
                erased_too_often(block, check.erases)
            ))
            .into());
        }
    }

    // From here on the block may hold the pattern, until the helper has
    // erased it at the end. Every error says where the block stands.
    if left == 1 {
        return clean_up(helper, block, out);
    }
    if !empty {
        writeln!(out, "This test finishes it.")?;
    }
    finish(helper, block, &pattern, out)
}

/// An error before this run wrote anything to `block`, as test B gives it:
/// [`Advice`], each line fitting a terminal ([`wrapped`]). Advice passes as
/// it is. The helper's NAND not the one test A found ([`NandRefused`]):
/// stop, and keep what the calculator's screen says, which RESET would
/// clear. Any other error is the connection's: the same command can run
/// again ([`AFTER_ERROR`]), and finds whatever is in the block.
fn nothing_written(block: u32, e: Box<dyn Error>) -> Box<dyn Error> {
    if e.is::<Advice>() {
        return e;
    }
    let text = if e.is::<NandRefused>() {
        // It ends with "Nothing was read or written."
        format!(
            "{e}\n{}\nTake a photo of the calculator's screen too: it shows what the helper \
             found.\nStop the tests here and keep this output.",
            still_may(block)
        )
    } else {
        format!("{e}\nNothing was written in this run.\n{AFTER_ERROR}")
    };
    Advice(wrapped(&text)).into()
}

/// For a stop before this run wrote anything to `block`, which this helper
/// did not erase yet (see [`earlier_run`] for one it did). Its lines may be
/// too long: test B's errors are [`wrapped`].
fn not_written(block: u32) -> String {
    format!("Nothing was written in this run. {}", still_may(block))
}

/// What runs of test B before the helper last started left in `block`, the
/// helper can't tell: its erase counts started at 0.
fn still_may(block: u32) -> String {
    format!(
        "If an earlier run of test B said that block {block} may hold the test pattern, it \
         still may."
    )
}

/// For a block that this helper erased before: an earlier run of test B may
/// have left the pattern in it.
fn earlier_run(block: u32, erases: u8) -> String {
    format!(
        "Nothing was written in this run. But the helper erased block {block} {}\n\
         since it started, so an earlier run may have left the test pattern there.",
        times(erases)
    )
}

/// How far the end of test B got, for the advice after an error.
#[derive(Default)]
struct Progress {
    /// What went wrong so far, in words: then test B failed.
    problems: Vec<String>,
    /// The helper erased the block at the end, and checked that it reads
    /// 0xFF.
    erased: bool,
}

/// What to do when `block` may hold the test pattern after an error of the
/// connection: not the chip's, nor its driver's (those are problems of the
/// test, or come as [`Advice`] from [`stopped`]).
fn again(block: u32) -> String {
    format!(
        "Block {block} may hold the test pattern now. Run the same command and do what\n\
         it says: it erases the block, and runs test B again if the helper may still\n\
         erase the block twice. If the helper no longer runs, put the calculator into\n\
         recovery mode first."
    )
}

/// Why the helper can't erase `block` twice more.
fn erased_too_often(block: u32, erases: u8) -> String {
    format!(
        "block {block} was erased {} since the helper started, and the helper\n\
         erases a block at most {MAX_ERASES} times until it starts again: test B needs 2 more.",
        times(erases)
    )
}

/// Test B from the write on: write, read back, erase, read back.
fn finish<T: Transport>(
    helper: &mut RustHelper<T>,
    block: u32,
    pattern: &[u8],
    out: &mut impl Write,
) -> Result<()> {
    let mut progress = Progress::default();
    if let Err(e) = write_and_check(helper, block, pattern, out, &mut progress) {
        return Err(finish_failed(block, e, &progress));
    }
    if progress.problems.is_empty() {
        writeln!(
            out,
            "\nTest B passed: block {block} was written, read back exactly, and erased."
        )?;
        return Ok(());
    }
    Err(Advice(format!(
        "test B failed on block {block}:\n  {}\n\
         The block was erased at the end, and the helper checked that it reads 0xFF.\n\
         Stop the tests here and keep this output.\n{STILL_RUNS}",
        progress.problems.join("\n  ")
    ))
    .into())
}

/// The steps of [`finish`]. What they find goes to `progress`; an error
/// ends them.
fn write_and_check<T: Transport>(
    helper: &mut RustHelper<T>,
    block: u32,
    pattern: &[u8],
    out: &mut impl Write,
    progress: &mut Progress,
) -> Result<()> {
    writeln!(
        out,
        "Writing the test pattern into block {block}, pages 0-{} ...",
        PATTERN_PAGES - 1
    )?;
    let written = only(helper.write_blocks(block, &[pattern.to_vec()], false)?)?;
    match written.status {
        Status::Ok => writeln!(out, "  {}", done(&written))?,
        // The pattern is there, mostly: erase it all the same.
        Status::VerifyFailed => {
            let what = format!("the helper's check after writing: {}", failure(&written));
            writeln!(out, "  {what}")?;
            progress.problems.push(what);
        }
        _ => return Err(stopped(block, "writing", &written, true)),
    }

    read_back(
        helper,
        block,
        pattern,
        ("after writing", "the same as written, bit for bit."),
        out,
        progress,
    )?;
    erase(helper, block, out, progress)
}

/// The error when [`finish`] stopped half way, with where the block stands
/// and what to do next.
fn finish_failed(block: u32, e: Box<dyn Error>, progress: &Progress) -> Box<dyn Error> {
    // From `stopped`, or the helper refused to unlock: it says itself
    // where the block stands and what to do.
    let advice = e.is::<Advice>();
    if progress.problems.is_empty() {
        if advice {
            return e;
        }
        let next = if progress.erased {
            format!(
                "Block {block} was written, read back exactly, erased, and the helper checked\n\
                 that it reads 0xFF: only the computer's last read back failed.\n\
                 `prime backup --rust after.bin`, then `prime compare before.bin after.bin`,\n\
                 checks the whole NAND."
            )
        } else {
            again(block)
        };
        return Advice(format!("{e}\n{next}")).into();
    }
    // Test B failed already; this came on top.
    let then = if advice {
        e.to_string()
    } else if progress.erased {
        format!(
            "{e}\nThe block was erased at the end, and the helper checked that it reads 0xFF.\n\
             Stop the tests here and keep this output."
        )
    } else {
        format!(
            "{e}\nBlock {block} may still hold the test pattern.\n\
             Stop the tests here and keep this output."
        )
    };
    Advice(format!(
        "test B failed on block {block}:\n  {}\nThen {then}",
        progress.problems.join("\n  ")
    ))
    .into()
}

/// Erases `block`, which holds part of the pattern, when the helper erases
/// it only once more: too few for test B.
fn clean_up<T: Transport>(
    helper: &mut RustHelper<T>,
    block: u32,
    out: &mut impl Write,
) -> Result<()> {
    let mut progress = Progress::default();
    let not_run = format!(
        "test B did not run:\n\
         the helper erases a block at most {MAX_ERASES} times until it starts again, and the\n\
         test needs 2 more.\n{RESTART}"
    );
    let advice = match erase(helper, block, out, &mut progress) {
        Ok(()) if progress.problems.is_empty() => {
            format!("block {block} is erased again, but {not_run}")
        }
        Ok(()) => format!(
            "block {block} was erased again, and the helper checked that it reads 0xFF.\n\
             But:\n  {}\nStop the tests here and keep this output.",
            progress.problems.join("\n  ")
        ),
        Err(e) if e.is::<Advice>() => return Err(e),
        Err(e) if progress.erased => format!(
            "{e}\nBlock {block} was erased, and the helper checked that it reads 0xFF: only the\n\
             computer's read back failed. But {not_run}"
        ),
        Err(e) => format!("{e}\n{}", again(block)),
    };
    Err(Advice(advice).into())
}

/// The end of test B: `block` erased, then read back as erased. Sets
/// `progress.erased` once the helper has erased it and checked it; what the
/// read back finds goes to `progress.problems`.
fn erase<T: Transport>(
    helper: &mut RustHelper<T>,
    block: u32,
    out: &mut impl Write,
    progress: &mut Progress,
) -> Result<()> {
    let g = helper.info.geometry;
    writeln!(out, "Erasing block {block} ...")?;
    let result = only(helper.erase_blocks(block, 1)?)?;
    if result.status != Status::Ok {
        return Err(stopped(block, "erasing", &result, true));
    }
    progress.erased = true;
    writeln!(out, "  {}", done(&result))?;
    read_back(
        helper,
        block,
        &vec![0xFF; g.raw_block()],
        ("after erasing", "erased: every byte reads 0xFF."),
        out,
        progress,
    )
}

/// Reads `block` back, for a check of test B, and compares it with
/// `expected`. A byte that differs, or a page the helper could not read (the
/// NAND or its driver failed), is a problem of the test; an error of the
/// connection ends the steps. `(when, same)`: which read back it is, and
/// what it says when all is well.
fn read_back<T: Transport>(
    helper: &mut RustHelper<T>,
    block: u32,
    expected: &[u8],
    (when, same): (&str, &str),
    out: &mut impl Write,
    progress: &mut Progress,
) -> Result<()> {
    writeln!(out, "Reading it back ...")?;
    let problem = match read_block(helper, block) {
        Ok(found) => differences(&found, expected, helper.info.geometry),
        Err(e) => {
            // Any other error is the connection's: it ends the steps.
            let failed = e.downcast::<ReadFailed>()?;
            Some(format!(
                "the helper could not read page {} (NAND error {})",
                failed.page, failed.code
            ))
        }
    };
    match problem {
        None => writeln!(out, "  {same}")?,
        Some(problem) => {
            let problem = format!("read back {when}: {problem}");
            writeln!(out, "  {problem}")?;
            progress.problems.push(problem);
        }
    }
    Ok(())
}

/// The test pattern for `block`, in the order the bytes are on the chip:
/// made-up bytes in the first pages, but 0xFF at the bad-block mark
/// (physical byte 2048) of every page, so that the block never looks bad;
/// the other pages stay erased.
fn pattern(g: NandGeometry, block: u32) -> Vec<u8> {
    let raw_page = g.raw_page();
    let mut data = vec![0xFF; g.raw_block()];
    // xorshift32, never 0.
    let mut x = (0x2545_F491 ^ block.wrapping_mul(0x9E37_79B9)) | 1;
    for page in data.chunks_mut(raw_page).take(PATTERN_PAGES) {
        for byte in page.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *byte = (x >> 24) as u8;
        }
        page[g.page_size as usize] = 0xFF;
    }
    data
}

/// Where `now` holds what is neither erased nor part of `pattern`: a 0 bit
/// where the pattern has a 1. Programming only clears bits, and an erase
/// that stopped half way only sets some.
fn foreign(now: &[u8], pattern: &[u8]) -> Option<usize> {
    now.iter()
        .zip(pattern)
        .position(|(&now, &pattern)| !now & pattern != 0)
}

/// How `found` differs from `expected`, if it does.
fn differences(found: &[u8], expected: &[u8], g: NandGeometry) -> Option<String> {
    let differ: Vec<usize> = (0..expected.len())
        .filter(|&i| found[i] != expected[i])
        .collect();
    if differ.is_empty() {
        return None;
    }
    let bits: u32 = differ
        .iter()
        .map(|&i| (found[i] ^ expected[i]).count_ones())
        .sum();
    let shown: Vec<String> = differ
        .iter()
        .take(SHOWN)
        .map(|&i| {
            format!(
                "page {} byte {}: {:#04x}, not {:#04x}",
                i / g.raw_page(),
                i % g.raw_page(),
                found[i],
                expected[i]
            )
        })
        .collect();
    let more = if differ.len() > SHOWN { "; ..." } else { "" };
    Some(format!(
        "{} in {} ({}{more})",
        plural(bits as usize, "differing bit"),
        plural(differ.len(), "byte"),
        shown.join("; ")
    ))
}

/// "1 byte", "2 bytes".
fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// The raw pages of `block`, in the order they are on the chip.
fn read_block<T: Transport>(helper: &mut RustHelper<T>, block: u32) -> Result<Vec<u8>> {
    let mut pages = Vec::new();
    helper.read_chip_blocks(block, 1, |_, data| {
        pages = data;
        Ok(())
    })?;
    Ok(pages)
}

/// The one result of a command about one block.
fn only(results: Vec<BlockResult>) -> Result<BlockResult> {
    match results[..] {
        [result] => Ok(result),
        _ => Err(format!("internal: {} results for one block", results.len()).into()),
    }
}

/// A block that went well. Its NAND status was read with WP# high, so
/// bit 7 is set: 0xe0, where test A (WP# low) shows 0x60.
fn done(result: &BlockResult) -> String {
    format!(
        "done (NAND status {:#04x} while unlocked, no failure; erased {} since the helper started)",
        result.nand_status,
        times(result.erases)
    )
}

/// A block that failed, in words.
fn failure(result: &BlockResult) -> String {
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

/// "once", "2 times".
fn times(n: u8) -> String {
    match n {
        1 => "once".to_owned(),
        n => format!("{n} times"),
    }
}

/// The error for a block the helper could not erase or write. `pattern`:
/// the block may hold (part of) the test pattern.
fn stopped(block: u32, doing: &str, result: &BlockResult, pattern: bool) -> Box<dyn Error> {
    let holds = if pattern {
        format!("Block {block} may still hold the test pattern.")
    } else {
        format!("Nothing was written to block {block}.")
    };
    let next = match result.status {
        Status::TooManyErases => format!(
            "{holds}\nThe helper erases a block at most {MAX_ERASES} times until it starts \
             again.\n{RESTART}"
        ),
        Status::BadTransfer => {
            format!("The helper did nothing to the block.\n{holds}\nThe same command tries again.")
        }
        _ => format!(
            "{holds}\nStop the tests here and keep this output. The helper still runs on the\n\
             calculator: its screen says more."
        ),
    };
    Advice(format!(
        "{doing} block {block}: {}.\n{next}",
        failure(result)
    ))
    .into()
}

#[cfg(test)]
mod tests {
    use std::mem;

    use prime_protocol::fake::{FakeChip, G2_BAD, Op};
    use prime_protocol::{Info, VERSION};

    use super::*;
    use crate::rust_helper::testing::{Chip, TestLink, calculator_with};
    use crate::rust_helper::{HELPER_BUILD, Origin};

    /// What the helper reports on a Prime G2.
    fn info() -> Info {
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

    type Helper = RustHelper<TestLink>;

    /// What a test did.
    struct Ran<R> {
        /// What the test function returned.
        result: R,
        /// What it printed.
        out: String,
        chip: FakeChip,
        /// The helper's answer to a restart at the end.
        restart: std::result::Result<(), String>,
    }

    /// Runs `test` with a helper on `chip`, then asks it to restart.
    fn with_helper<R>(chip: FakeChip, test: impl FnOnce(&mut Helper, &mut Vec<u8>) -> R) -> Ran<R> {
        let (link, _thread, chip) = calculator_with(info(), chip);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let mut out = Vec::new();
        let result = test(&mut helper, &mut out);
        let restart = helper.restart().map_err(|e| e.to_string());
        Ran {
            result,
            out: String::from_utf8(out).unwrap(),
            chip: taken(&chip),
            restart,
        }
    }

    /// The helper's NAND, once it has answered the last command: it touches
    /// it no more.
    fn taken(chip: &Chip) -> FakeChip {
        let chip = mem::take(&mut *chip.lock().unwrap());
        assert!(chip.violations.is_empty(), "{:?}", chip.violations);
        chip
    }

    const BLOCK: u32 = 2000;

    fn page(n: u32) -> u32 {
        BLOCK * 64 + n
    }

    /// The erases and programs of a whole test B on [`BLOCK`].
    fn whole_test() -> Vec<Op> {
        let mut ops = vec![Op::Erase(BLOCK)];
        ops.extend((0..PATTERN_PAGES as u32).map(|n| Op::Program(page(n))));
        ops.push(Op::Erase(BLOCK));
        ops
    }

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn arguments() {
        assert_eq!(parse_args(&args("2000")).unwrap(), (vec![2000], false));
        assert_eq!(
            parse_args(&args("0-3,1215 --check-only")).unwrap(),
            (vec![0, 1, 2, 3, 1215], true)
        );
        for (wrong, why) in [
            ("", "usage"),
            ("7", "before block 8"),
            ("2000-2001", "one block"),
            ("2000 --force", "usage"),
            ("2000 2001", "usage"),
        ] {
            let e = parse_args(&args(wrong)).unwrap_err().to_string();
            assert!(e.contains(why), "{wrong}: {e}");
        }
    }

    #[test]
    fn test_a() {
        let blocks = parse_block_list("0-5,1215,1664,3159,3592,4095").unwrap();
        let ran = with_helper(FakeChip::g2(), |helper, out| check(helper, &blocks, out));
        ran.result.unwrap();
        for line in [
            "block    0: marked bad (marks 00 ff), an FCB",
            "block    3: marked bad (marks 00 ff), an FCB",
            "block    4: good (marks ff ff)",
            "block 1215: marked bad (marks 00 00)",
            "block 4095: good (marks ff ff)",
            "Marked bad: 0-3, 1215, 1664, 3159, 3592.",
            "With an FCB: 0-3.",
            "Good: 4-5, 4095.",
            "started: 0x60, write-protected: WP# works.",
        ] {
            assert!(ran.out.contains(line), "{line}\n{}", ran.out);
        }
        assert!(!ran.out.contains("Other answers"), "{}", ran.out);
        assert_eq!(ran.chip.changes(), []);
        assert_eq!(ran.restart, Ok(()));

        let ran = with_helper(FakeChip::g2(), |helper, out| check(helper, &[4096], out));
        let e = ran.result.unwrap_err().to_string();
        assert!(e.contains("block 4096 is not on the NAND"), "{e}");
    }

    /// What `prime` prints for `e` from `prime write-test`: no line wider
    /// than a terminal.
    fn printed(e: &(dyn Error + 'static)) -> String {
        let text = crate::error_text(&args("write-test 2000"), e);
        narrow(&text);
        text
    }

    #[test]
    fn unreadable_marks() {
        let unreadable = || {
            let mut chip = FakeChip::g2();
            chip.read_errors.insert(page(1), (0, u32::MAX, 7));
            chip
        };
        let ran = with_helper(unreadable(), |helper, out| check(helper, &[BLOCK], out));
        ran.result.unwrap();
        assert!(
            ran.out.contains(
                "block 2000: marked bad: page 0 or 1 could not be read (the helper's NAND error 7)"
            ),
            "{}",
            ran.out
        );
        let ran = with_helper(unreadable(), |helper, out| {
            write_and_erase(helper, BLOCK, out)
        });
        let e = ran.result.unwrap_err();
        let text = e.to_string();
        assert!(
            text.contains(
                "the helper's check of block 2000:\n  marked bad: page 0 or 1 could not be \
                 read (the helper's NAND error 7)\n"
            ),
            "{text}"
        );
        assert!(flat(&text).ends_with(&stop(BLOCK)), "{text}");
        narrow(&printed(e.as_ref()));
        assert_eq!(ran.chip.changes(), []);
    }

    /// How test B stops before it wrote anything, on one line ([`flat`]).
    fn stop(block: u32) -> String {
        format!(
            "Nothing was written in this run. If an earlier run of test B said that block \
             {block} may hold the test pattern, it still may. Stop the tests here and keep \
             this output."
        )
    }

    /// No line wider than a terminal of 80 columns.
    fn narrow(text: &str) {
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "{line}\n{text}");
        }
    }

    /// `text` on one line, its spaces and line breaks one space each: for
    /// what [`wrapped`] may break.
    fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// Before the write: a NAND that is not the one test A found stops the
    /// tests; an error of the connection says to run the same command.
    #[test]
    fn before_the_write() {
        // No RESET: it would clear the calculator's screen.
        let refused = NandRefused(
            "the helper could not set up the NAND: error code 3\n\
             (NAND ID ad dc 90 95 56 00 00 00). The calculator's screen says more.\n\
             Nothing was read or written."
                .to_owned(),
        );
        let e = nothing_written(BLOCK, refused.into());
        assert!(e.is::<Advice>(), "{e}");
        let text = printed(e.as_ref());
        assert!(
            text.starts_with(
                "\nError: the helper could not set up the NAND: error code 3\n\
                 (NAND ID ad dc 90 95 56 00 00 00). The calculator's screen says more.\n\
                 Nothing was read or written.\n"
            ),
            "{text}"
        );
        assert!(
            flat(&text).ends_with(
                "Nothing was read or written. If an earlier run of test B said that block \
                 2000 may hold the test pattern, it still may. Take a photo of the \
                 calculator's screen too: it shows what the helper found. Stop the tests here \
                 and keep this output."
            ),
            "{text}"
        );
        assert!(!text.contains("RESET"), "{text}");

        let e = nothing_written(BLOCK, "no answer".into());
        assert!(e.is::<Advice>(), "{e}");
        assert_eq!(
            printed(e.as_ref()),
            format!("\nError: no answer\nNothing was written in this run.\n{AFTER_ERROR}\n")
        );
        // Too long for a line: wrapped, like test B's other errors.
        let long = format!("no answer: {}", "word ".repeat(20).trim_end());
        let e = nothing_written(BLOCK, long.clone().into());
        let text = printed(e.as_ref());
        assert_eq!(
            flat(&text),
            flat(&format!(
                "Error: {long} Nothing was written in this run. {AFTER_ERROR}"
            ))
        );
        // Advice says itself what to do.
        let e = nothing_written(BLOCK, Advice("as it is".to_owned()).into());
        assert_eq!(printed(e.as_ref()), "\nError: as it is\n");
    }

    #[test]
    fn wrapping() {
        let narrow_enough = "first line\n  an item\nlast line";
        assert_eq!(wrapped(narrow_enough), narrow_enough);
        // The first line comes after "Error: ": 73 columns.
        let fits = format!("{} {}", "a".repeat(70), "bb");
        assert_eq!(wrapped(&fits), fits);
        let first = format!("{} {}", "a".repeat(71), "bb");
        assert_eq!(wrapped(&first), format!("{}\nbb", "a".repeat(71)));
        // The others have 80.
        let second = format!("x\n{} {}", "a".repeat(77), "bb");
        assert_eq!(wrapped(&second), second);
        let second = format!("x\n{} {}", "a".repeat(78), "bb");
        assert_eq!(wrapped(&second), format!("x\n{}\nbb", "a".repeat(78)));
        // 2 + 60 + 1 + 18 columns: too many.
        let item = format!("start\n  {} {} end", "c".repeat(60), "d".repeat(18));
        assert_eq!(
            wrapped(&item),
            format!("start\n  {}\n    {} end", "c".repeat(60), "d".repeat(18))
        );
        // A word too long for a line stays whole, on a line of its own.
        let long = format!("x\nshort {} short", "e".repeat(90));
        assert_eq!(
            wrapped(&long),
            format!("x\nshort\n{}\nshort", "e".repeat(90))
        );
        // Spaces as they were, where no line breaks.
        assert_eq!(wrapped("a  b \n"), "a  b \n");
        for text in [first, item, long] {
            assert_eq!(flat(&wrapped(&text)), flat(&text));
        }
    }

    #[test]
    fn test_b() {
        let ran = with_helper(FakeChip::g2(), |helper, out| {
            write_and_erase(helper, BLOCK, out)
        });
        ran.result.unwrap();
        let out = &ran.out;
        assert!(out.contains("Block 2000 is good and erased."), "{out}");
        assert!(out.contains("the same as written, bit for bit."), "{out}");
        assert!(out.contains("erased: every byte reads 0xFF."), "{out}");
        assert!(out.contains("Test B passed"), "{out}");
        assert!(out.contains("erased 2 times since"), "{out}");
        assert_eq!(ran.chip.changes(), whole_test());
        assert!(ran.chip.erased(BLOCK));
        assert_eq!(ran.chip.erases[&BLOCK], 2);
        assert_eq!(ran.restart, Ok(()));
    }

    #[test]
    fn the_pattern() {
        let g = info().geometry;
        let data = pattern(g, BLOCK);
        assert_eq!(data.len(), g.raw_block());
        for (n, page) in data.chunks(g.raw_page()).enumerate() {
            // The bad-block mark stays 0xFF in every page.
            assert_eq!(page[2048], 0xFF, "page {n}");
            let erased = page.iter().all(|&b| b == 0xFF);
            assert_eq!(erased, n >= PATTERN_PAGES, "page {n}");
        }
        assert_ne!(pattern(g, BLOCK + 1), data);
        assert_eq!(foreign(&data, &data), None);
        assert_eq!(foreign(&[0xFF; 4], &data[..4]), None);
        // A 0 bit where the pattern has a 1.
        let at = data.iter().position(|&b| b != 0).unwrap();
        let mut other = data.clone();
        other[at] = 0;
        assert_eq!(foreign(&other, &data), Some(at));
    }

    #[test]
    fn runs_of_blocks() {
        assert_eq!(
            consecutive(&[0, 1, 2, 3, 1215, 1664, 1665, 4095]),
            [(0, 4), (1215, 1), (1664, 2), (4095, 1)]
        );
    }

    /// Test B takes a block that the backups show empty and test A good:
    /// anything else stops the tests, as nothing else is expected there.
    #[test]
    fn only_empty_good_blocks() {
        let refused = |chip: FakeChip, block: u32| -> String {
            let ran = with_helper(chip, |helper, out| write_and_erase(helper, block, out));
            assert_eq!(ran.chip.changes(), [], "block {block}");
            assert_eq!(ran.restart, Ok(()), "block {block}");
            let e = ran.result.unwrap_err();
            assert!(e.is::<Advice>(), "{e}");
            let text = printed(e.as_ref());
            narrow(&text);
            assert_eq!(text, format!("\nError: {e}\n"));
            e.to_string()
        };
        let e = refused(FakeChip::g2(), G2_BAD[0]);
        assert!(
            e.starts_with("the helper's check of block 1215:\n  marked bad (marks 00 00)\n"),
            "{e}"
        );
        assert!(flat(&e).ends_with(&stop(G2_BAD[0])), "{e}");
        let e = refused(FakeChip::g2(), 4088);
        assert!(e.contains("from 8 to 4087. Nothing was written."), "{e}");

        let mut chip = FakeChip::g2();
        let mut data = vec![0xFF; 64 * 2112];
        data[3 * 2112 + 7] = 0x00;
        chip.set_block(BLOCK, &data);
        let e = refused(chip, BLOCK);
        assert!(
            e.starts_with(
                "block 2000 is not empty: page 3, byte 7 reads 0x00, which the\n\
                 test pattern can't leave there.\n"
            ),
            "{e}"
        );
        assert!(flat(&e).ends_with(&stop(BLOCK)), "{e}");

        // Like the pattern, but with a 0 bit where the pattern has a 1.
        let mut chip = FakeChip::g2();
        let mut data = pattern(info().geometry, BLOCK);
        let at = 5 * 2112 + data[5 * 2112..].iter().position(|&b| b != 0).unwrap();
        data[at] = 0;
        chip.set_block(BLOCK, &data);
        let e = refused(chip, BLOCK);
        let place = format!("not empty: page 5, byte {} reads 0x00", at - 5 * 2112);
        assert!(
            e.contains(&place) && flat(&e).ends_with(&stop(BLOCK)),
            "{e}"
        );
    }

    /// A test that stopped half way left part of the pattern: the same
    /// command finishes it.
    #[test]
    fn finishes_what_stopped() {
        let mut chip = FakeChip::g2();
        let mut data = pattern(info().geometry, BLOCK);
        data[10 * 2112..].fill(0xFF);
        chip.set_block(BLOCK, &data);
        let ran = with_helper(chip, |helper, out| write_and_erase(helper, BLOCK, out));
        ran.result.unwrap();
        assert!(
            ran.out.contains("holds part of the test pattern"),
            "{}",
            ran.out
        );
        assert_eq!(ran.chip.changes(), whole_test());
        assert!(ran.chip.erased(BLOCK));
    }

    /// The connection fails after the write: the block keeps the pattern,
    /// and running the test again finishes it.
    #[test]
    fn again_after_an_error() {
        let (mut link, _thread, chip) = calculator_with(info(), FakeChip::g2());
        // Info, the check's header and result, the read's header and block,
        // unlock, the write's header and result, then the read back: its
        // header and block.
        link.damage = Some(9);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let mut out = Vec::new();
        let e = write_and_erase(&mut helper, BLOCK, &mut out).unwrap_err();
        let text = printed(e.as_ref());
        assert!(text.contains("damaged on the way"), "{text}");
        assert!(
            text.contains("may hold the test pattern now. Run the same command"),
            "{text}"
        );
        // Its own advice only: no other way out.
        assert!(!text.contains("Or press RESET"), "{text}");
        let mut out = Vec::new();
        write_and_erase(&mut helper, BLOCK, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("holds part of the test pattern"), "{out}");
        assert!(out.contains("erased 3 times since"), "{out}");
        helper.restart().unwrap();
        let chip = taken(&chip);
        assert!(chip.erased(BLOCK));
        assert_eq!(chip.erases[&BLOCK], 3);
    }

    #[test]
    fn failures() {
        let failed = |set: fn(&mut FakeChip)| -> Ran<String> {
            let mut chip = FakeChip::g2();
            set(&mut chip);
            let ran = with_helper(chip, |helper, out| write_and_erase(helper, BLOCK, out));
            Ran {
                result: ran.result.unwrap_err().to_string(),
                out: ran.out,
                chip: ran.chip,
                restart: ran.restart,
            }
        };

        // The chip says the program failed: stop at once. The flash may hold
        // a half-written block, so the helper does not restart.
        let ran = failed(|chip| {
            chip.fail_program.insert(page(5));
        });
        let e = &ran.result;
        assert!(
            e.contains("writing block 2000: the chip reported a failed program"),
            "{e}"
        );
        assert!(e.contains("page 5, NAND status 0xe1"), "{e}");
        assert!(e.contains("Stop the tests here"), "{e}");
        assert_eq!(ran.chip.changes(), whole_test()[..7]);
        let refused = ran.restart.unwrap_err();
        assert!(refused.contains("it does not restart"), "{refused}");

        // A bit that does not program: the helper's check finds it, and the
        // block is erased all the same.
        let ran = failed(|chip| {
            chip.weak.insert(page(3));
        });
        let e = &ran.result;
        assert!(e.contains("test B failed on block 2000"), "{e}");
        assert!(e.contains("did not read back as it should"), "{e}");
        assert!(flat(e).contains("page 3 byte 100: 0xff, not"), "{e}");
        narrow(&format!("Error: {e}"));
        assert!(
            ran.out.contains("erased: every byte reads 0xFF."),
            "{}",
            ran.out
        );
        assert!(ran.chip.erased(BLOCK));
        assert_eq!(ran.restart, Ok(()));

        // Only the computer's read back differs: a bit flipped on the way
        // from the chip. Page 10 is read for the check before (0), by the
        // erase (1), after its program (2), for the block's CRC (3), then
        // for the computer (4).
        let ran = failed(|chip| {
            chip.flips.insert(page(10), (4, 1));
        });
        let e = &ran.result;
        assert!(
            e.contains("read back after writing: 1 differing bit in 1 byte (page 10 byte 0:"),
            "{e}"
        );
        assert_eq!(ran.chip.changes(), whole_test());
        assert!(ran.chip.erased(BLOCK));

        // The chip does not finish an erase: the driver's code goes along.
        let ran = failed(|chip| {
            chip.timeout_erase.insert(BLOCK);
        });
        let e = &ran.result;
        assert!(
            e.contains("writing block 2000: the erase or program did not finish"),
            "{e}"
        );
        assert!(e.contains("the helper's NAND error 83, erased once"), "{e}");
        assert!(
            e.contains("may still hold the test pattern.\nStop the tests"),
            "{e}"
        );
        assert_eq!(ran.chip.changes(), [Op::Erase(BLOCK)]);
        assert!(ran.restart.is_err());
    }

    /// A second test with the same helper would need erases 3 and 4: it is
    /// refused before anything is written.
    #[test]
    fn erases_used_up() {
        let (link, _thread, chip) = calculator_with(info(), FakeChip::g2());
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let mut out = Vec::new();
        write_and_erase(&mut helper, BLOCK, &mut out).unwrap();
        let e = write_and_erase(&mut helper, BLOCK, &mut out).unwrap_err();
        narrow(&printed(e.as_ref()));
        let e = e.to_string();
        assert!(
            e.contains("block 2000 was erased 2 times since the helper started"),
            "{e}"
        );
        assert!(e.contains("Nothing was written.\nPress RESET"), "{e}");
        helper.restart().unwrap();
        let chip = taken(&chip);
        assert_eq!(chip.changes(), whole_test());
        assert!(chip.erased(BLOCK));
    }

    /// The last read back fails, after the helper erased the block and
    /// checked it: no advice that would write the pattern again.
    #[test]
    fn read_back_fails_after_the_erase() {
        let (mut link, _thread, chip) = calculator_with(info(), FakeChip::g2());
        // As in `again_after_an_error`, then the erase: unlock, its header
        // and result; then the read back's header and block.
        link.damage = Some(14);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let mut out = Vec::new();
        let e = write_and_erase(&mut helper, BLOCK, &mut out).unwrap_err();
        let text = printed(e.as_ref());
        assert!(text.contains("damaged on the way"), "{text}");
        assert!(
            text.contains("only the computer's last read back failed"),
            "{text}"
        );
        assert!(!text.contains("the same command"), "{text}");
        assert!(!text.contains("same\ncommand"), "{text}");
        let e = write_and_erase(&mut helper, BLOCK, &mut out)
            .unwrap_err()
            .to_string();
        assert!(e.contains("Nothing was written"), "{e}");
        helper.restart().unwrap();
        let chip = taken(&chip);
        assert_eq!(chip.changes(), whole_test());
        assert!(chip.erased(BLOCK));
    }

    /// Test B failed, and then the connection too: the advice is to stop,
    /// not a way on.
    #[test]
    fn failed_then_lost() {
        // The last read back's block, or the last erase's result, is damaged
        // (the helper's result then says what failed), or that result is
        // cut short: an error of the connection, which says nothing itself.
        for (damage, cut, erased) in [
            (Some(14), None, true),
            (Some(12), None, false),
            (None, Some(12), false),
        ] {
            let mut chip = FakeChip::g2();
            chip.weak.insert(page(3));
            let (mut link, _thread, chip) = calculator_with(info(), chip);
            link.damage = damage;
            link.cut = cut;
            let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
            let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
            let text = printed(e.as_ref());
            assert!(e.is::<Advice>(), "{text}");
            assert!(text.contains("test B failed on block 2000:"), "{text}");
            assert!(text.contains("did not read back as it should"), "{text}");
            assert!(text.contains("Stop the tests here"), "{text}");
            assert!(!text.contains("only the computer's"), "{text}");
            assert!(!text.contains("Run the same command"), "{text}");
            let stands = if erased {
                "\nThe block was erased at the end, and the helper checked that it reads 0xFF.\n"
            } else {
                "\nBlock 2000 may still hold the test pattern.\n"
            };
            assert!(text.contains(stands), "{damage:?} {cut:?}: {text}");
            if damage != Some(12) {
                // Where the block stands, in finish_failed's words.
                assert!(
                    text.ends_with(&format!(
                        "{stands}Stop the tests here and keep this output.\n"
                    )),
                    "{text}"
                );
            }
            helper.restart().unwrap();
            assert!(taken(&chip).erased(BLOCK));
        }
    }

    /// The clean-up's read back fails: test B still did not run.
    #[test]
    fn clean_up_read_back_fails() {
        let (mut link, _thread, chip) = calculator_with(info(), FakeChip::g2());
        // A whole test B (15 transfers from the helper), then the check's
        // header and result, the read's header and block, unlock, the
        // erase's header and result, and the read back's header and block.
        link.damage = Some(23);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap();
        let mut rest = pattern(info().geometry, BLOCK);
        rest[10 * 2112..].fill(0xFF);
        chip.lock().unwrap().set_block(BLOCK, &rest);
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        let text = printed(e.as_ref());
        assert!(text.contains("damaged on the way"), "{text}");
        assert!(
            text.contains("only the\ncomputer's read back failed. But test B did not run"),
            "{text}"
        );
        assert!(text.contains("Press RESET"), "{text}");
        assert!(!text.contains("prime backup"), "{text}");
        helper.restart().unwrap();
        assert!(taken(&chip).erased(BLOCK));
    }

    /// Reads that do nothing don't make a block look erased, even on a
    /// fresh helper (rule 10).
    #[test]
    fn lazy_reads_on_a_fresh_helper() {
        let mut chip = FakeChip::g2();
        let mut data = vec![0xFF; 64 * 2112];
        data[2 * 2112..].fill(0x00);
        chip.set_block(BLOCK, &data);
        for n in 2..64 {
            chip.lazy.insert(page(n));
        }
        let ran = with_helper(chip, |helper, out| write_and_erase(helper, BLOCK, out));
        let e = ran.result.unwrap_err().to_string();
        // The first byte of the page that the pattern does not allow.
        assert!(e.contains("not empty: page 2, byte "), "{e}");
        assert!(e.contains(" reads 0x5a, which"), "{e}");
        assert!(
            e.ends_with("\nStop the tests here and keep this output."),
            "{e}"
        );
        assert_eq!(ran.chip.changes(), []);
    }

    /// The rest of a pattern, and only one erase left: it is erased, and
    /// test B waits for a fresh helper. With none left, nothing happens.
    #[test]
    fn one_erase_left() {
        let (link, _thread, chip) = calculator_with(info(), FakeChip::g2());
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let mut out = Vec::new();
        write_and_erase(&mut helper, BLOCK, &mut out).unwrap();
        let mut rest = pattern(info().geometry, BLOCK);
        rest[10 * 2112..].fill(0xFF);
        chip.lock().unwrap().set_block(BLOCK, &rest);

        let mut out = Vec::new();
        let e = write_and_erase(&mut helper, BLOCK, &mut out).unwrap_err();
        narrow(&printed(e.as_ref()));
        let e = e.to_string();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("holds part of the test pattern"), "{out}");
        assert!(out.contains("erased 3 times since"), "{out}");
        assert!(out.contains("erased: every byte reads 0xFF."), "{out}");
        assert!(e.contains("is erased again, but test B did not run"), "{e}");
        assert!(e.contains("Press RESET"), "{e}");
        assert!(chip.lock().unwrap().erased(BLOCK));

        chip.lock().unwrap().set_block(BLOCK, &rest);
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        narrow(&printed(e.as_ref()));
        let e = e.to_string();
        assert!(e.contains("erased 3 times"), "{e}");
        assert!(e.contains("It still holds part of the test pattern"), "{e}");
        helper.restart().unwrap();
        let chip = taken(&chip);
        let mut changes = whole_test();
        changes.push(Op::Erase(BLOCK));
        assert_eq!(chip.changes(), changes);
    }

    /// Test B only after test A's 0x60: ready, and WP# reaches the chip.
    #[test]
    fn needs_wp() {
        for (status, words) in [
            (0xE0, "0xe0, not write-protected"),
            (0x00, "0x00, not ready"),
        ] {
            let (link, _thread, chip) = calculator_with(
                Info {
                    nand_status: status,
                    ..info()
                },
                FakeChip::g2(),
            );
            let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
            let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
            let text = printed(e.as_ref());
            assert!(text.contains(&format!("started:\n  {words}")), "{text}");
            assert!(
                flat(&text).ends_with(&format!(
                    "Test B needs 0x60, as test A showed it. {}",
                    stop(BLOCK)
                )),
                "{text}"
            );
            helper.restart().unwrap();
            assert!(taken(&chip).log.is_empty());
        }
    }

    /// After the write protection failed, the helper writes nothing more:
    /// a second run says so, without advice to run it again.
    #[test]
    fn writing_off() {
        let mut chip = FakeChip::g2();
        chip.wp_ignored = true;
        let (link, _thread, chip) = calculator_with(info(), chip);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(e.contains("the write protection did not follow WP#"), "{e}");
        assert!(e.contains("NAND status 0x60"), "{e}");
        assert!(e.contains("Stop the tests here"), "{e}");
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new())
            .unwrap_err()
            .to_string();
        assert!(e.contains("refused to unlock"), "{e}");
        assert!(!e.contains("may hold"), "{e}");
        // Block 2000's erase began, and never ended well.
        let refused = helper.restart().unwrap_err().to_string();
        assert!(refused.contains("it does not restart"), "{refused}");
        assert_eq!(taken(&chip).changes(), [Op::Erase(BLOCK)]);
    }

    /// What the computer reads back, when the helper could not read a page
    /// of it: test B failed (the NAND or its driver did), and the advice is
    /// to stop, never to run the same command.
    #[test]
    fn read_back_cannot_read() {
        // Page 10 is read for the check before (0), by the erase (1), after
        // its program (2), for the block's CRC (3), for the computer (4),
        // by the last erase (5), then for the computer again (6).
        for (skip, when) in [(4, "after writing"), (6, "after erasing")] {
            let mut chip = FakeChip::g2();
            chip.read_errors.insert(page(10), (skip, 1, 52));
            let ran = with_helper(chip, |helper, out| write_and_erase(helper, BLOCK, out));
            let e = ran.result.unwrap_err();
            assert!(e.is::<Advice>(), "{e}");
            let text = printed(e.as_ref());
            for part in [
                "test B failed on block 2000:\n".to_owned(),
                format!("  read back {when}: the helper could not read page 10 (NAND error 52)\n"),
                "The block was erased at the end, and the helper checked that it reads 0xFF.\n\
                 Stop the tests here"
                    .to_owned(),
            ] {
                assert!(text.contains(&part), "{when}: {text}");
            }
            assert!(!text.contains("same command"), "{text}");
            assert!(!text.contains("only the computer's"), "{text}");
            narrow(&printed(e.as_ref()));
            assert_eq!(ran.chip.changes(), whole_test());
            assert!(ran.chip.erased(BLOCK));
            assert_eq!(ran.restart, Ok(()));
        }
    }

    /// The NAND driver fails for good after the write: the read back finds
    /// it, then the erase. A second run with the same helper does not send
    /// the user to another block: the pattern is still there.
    #[test]
    fn stuck_after_the_write() {
        let mut chip = FakeChip::g2();
        // Pages 0 and 1 are read for the check (0), the check before (1),
        // the erase's marks (2), by the erase (3), after their program (4),
        // for the block's CRC (5); then they fail.
        for n in [0, 1] {
            chip.read_errors.insert(page(n), (6, u32::MAX, 70));
        }
        let (link, _thread, chip) = calculator_with(info(), chip);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        assert!(e.is::<Advice>(), "{e}");
        let text = printed(e.as_ref());
        for part in [
            "test B failed on block 2000:\n  read back after writing: the helper could not read \
             page 0 (NAND error 70)\nThen erasing block 2000:",
            "Block 2000 may still hold the test pattern.\nStop the tests here",
        ] {
            assert!(text.contains(part), "{text}");
        }
        assert!(!text.contains("same command"), "{text}");
        assert!(!text.contains("only the computer's"), "{text}");
        narrow(&text);

        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        assert!(e.is::<Advice>(), "{e}");
        let text = printed(e.as_ref());
        assert!(
            text.contains(
                "the helper's check of block 2000:\n  marked bad: page 0 or 1 could not be \
                 read (the helper's NAND error 70)\nNothing was written in this run. But the \
                 helper erased block 2000 once\nsince it started, so an earlier run may have \
                 left the test pattern there.\nStop the tests here"
            ),
            "{text}"
        );
        assert!(!text.contains("another one"), "{text}");
        narrow(&text);
        let _ = helper.restart();
        let mut changes = whole_test();
        changes.pop();
        assert_eq!(taken(&chip).changes(), changes);
    }

    /// The helper can't read the block before anything was written: stop.
    #[test]
    fn stuck_before_the_write() {
        let mut chip = FakeChip::g2();
        chip.read_errors.insert(page(10), (0, 1, 52));
        let ran = with_helper(chip, |helper, out| write_and_erase(helper, BLOCK, out));
        let e = ran.result.unwrap_err();
        assert!(e.is::<Advice>(), "{e}");
        let text = printed(e.as_ref());
        assert!(
            flat(&text).ends_with(&format!(
                "the helper's NAND error 52. The calculator's screen may say more. {}",
                stop(BLOCK)
            )),
            "{text}"
        );
        assert!(!text.contains("same command"), "{text}");
        assert_eq!(ran.chip.changes(), []);
        assert_eq!(ran.restart, Ok(()));
    }

    /// A run lost its connection after the write, and the helper started
    /// again: the block holds the pattern, but the fresh helper did not
    /// erase it, and can't tell. A stop says that the pattern of an earlier
    /// run may still be there.
    #[test]
    fn lost_then_restarted() {
        // As in `after_a_lost_run`.
        const LOST: usize = 9;
        let (mut link, _thread, chip) = calculator_with(info(), FakeChip::g2());
        link.damage = Some(LOST);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        assert!(
            flat(&printed(e.as_ref())).contains("Block 2000 may hold the test pattern now"),
            "{e}"
        );
        helper.restart().unwrap();
        let mut chip = taken(&chip);
        let mut written = whole_test();
        written.pop();
        assert_eq!(chip.changes(), written);

        // The block's page 1 can't be read now: a fresh helper stops.
        chip.read_errors.insert(page(1), (0, u32::MAX, 7));
        let ran = with_helper(chip, |helper, out| write_and_erase(helper, BLOCK, out));
        let e = ran.result.unwrap_err();
        assert!(e.is::<Advice>(), "{e}");
        let text = printed(e.as_ref());
        assert!(text.contains("could not be read"), "{text}");
        assert!(flat(&text).ends_with(&stop(BLOCK)), "{text}");
        assert_eq!(ran.chip.changes(), written);
        assert_eq!(ran.restart, Ok(()));
    }

    /// The first run lost the read back after the write: the block holds the
    /// pattern. Each error of the next run keeps to that.
    #[test]
    fn after_a_lost_run() {
        // As in `again_after_an_error`.
        const LOST: usize = 9;
        let lost = |also: fn(&mut TestLink, &Chip)| {
            let (mut link, thread, chip) = calculator_with(info(), FakeChip::g2());
            link.damage = Some(LOST);
            also(&mut link, &chip);
            let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
            let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
            assert!(printed(e.as_ref()).contains("Run the same command"), "{e}");
            (helper, thread, chip)
        };

        // The next run's check result is cut short: nothing written, and
        // the way on is the same command, not RESET. The run after that
        // finishes the test.
        let (mut helper, _thread, chip) = lost(|link, _| link.cut = Some(LOST + 2));
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        let text = printed(e.as_ref());
        assert!(
            flat(&text).contains("is not one from prime's helper"),
            "{text}"
        );
        assert!(
            text.contains("Nothing was written in this run.\nRun the same command again."),
            "{text}"
        );
        narrow(&text);
        assert!(!text.contains("RESET"), "{text}");
        let mut out = Vec::new();
        write_and_erase(&mut helper, BLOCK, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("holds part of the test pattern"), "{out}");
        helper.restart().unwrap();
        let chip = taken(&chip);
        assert!(chip.erased(BLOCK));
        assert_eq!(chip.erases[&BLOCK], 3);

        // A bit of an erased page now reads 0: not something the pattern
        // leaves, and not a block to leave behind.
        let (mut helper, _thread, chip) = lost(|_, _| {});
        {
            let mut chip = chip.lock().unwrap();
            let mut data = pattern(info().geometry, BLOCK);
            data[50 * 2112] = 0xFE;
            chip.set_block(BLOCK, &data);
        }
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        let text = printed(e.as_ref());
        assert!(
            text.contains(
                "block 2000 is not empty: page 50, byte 0 reads 0xfe, which the\n\
                 test pattern can't leave there.\n\
                 Nothing was written in this run. But the helper erased block 2000 once\n"
            ),
            "{text}"
        );
        assert!(text.contains("Stop the tests here"), "{text}");
        assert!(!text.contains("Choose"), "{text}");
        narrow(&text);
        helper.restart().unwrap();
        taken(&chip);

        // The next run's read of the block is cut short: the same command
        // again.
        let (mut helper, _thread, chip) = lost(|link, _| link.cut = Some(LOST + 4));
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        let text = printed(e.as_ref());
        assert!(text.contains("bytes came from the helper"), "{text}");
        assert!(
            text.contains("Nothing was written in this run.\nRun the same command again."),
            "{text}"
        );
        assert!(!text.contains("RESET"), "{text}");
        // The write ended well: the helper may restart.
        helper.restart().unwrap();
        let mut changes = whole_test();
        changes.pop();
        assert_eq!(taken(&chip).changes(), changes);
    }

    /// Errors that say nothing themselves get the advice for the command:
    /// test B never offers RESET as the way on.
    #[test]
    fn after_errors() {
        let e: Box<dyn Error> = "no answer from the helper".into();
        let text = printed(e.as_ref());
        assert!(text.ends_with(&format!("\n{AFTER_ERROR}\n")), "{text}");
        assert!(!text.contains("RESET"), "{text}");
        let text = crate::error_text(&args("write-test 0-3 --check-only"), e.as_ref());
        assert!(text.contains(rust_helper::AFTER_ERROR), "{text}");
        narrow(AFTER_ERROR);
        narrow(rust_helper::AFTER_ERROR);
    }

    /// The clean-up's read back can't read a page: stop, with where the
    /// block stands.
    #[test]
    fn clean_up_cannot_read() {
        let mut chip = FakeChip::g2();
        // A whole test B reads page 10 seven times; then the check before
        // (7), the erase (8), and the computer's read back (9).
        chip.read_errors.insert(page(10), (9, 1, 52));
        let (link, _thread, chip) = calculator_with(info(), chip);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap();
        let mut rest = pattern(info().geometry, BLOCK);
        rest[20 * 2112..].fill(0xFF);
        chip.lock().unwrap().set_block(BLOCK, &rest);
        let e = write_and_erase(&mut helper, BLOCK, &mut Vec::new()).unwrap_err();
        let text = printed(e.as_ref());
        assert!(
            text.contains(
                "block 2000 was erased again, and the helper checked that it reads 0xFF.\n\
                 But:\n  read back after erasing: the helper could not read page 10 (NAND \
                 error 52)\nStop the tests here"
            ),
            "{text}"
        );
        narrow(&text);
        helper.restart().unwrap();
        assert!(taken(&chip).erased(BLOCK));
    }

    #[test]
    fn stopped_blocks() {
        let unreadable = BlockResult {
            block: BLOCK,
            status: Status::MarkedBad,
            page: None,
            nand_status: 0,
            erases: 1,
            marks: [0xFF; 2],
            bits: RESULT_UNREADABLE,
            crc: 0,
            error: 51,
        };
        // Its own lines fit; the first, with the failure, is wrapped
        // (write_and_erase) like all of test B's errors.
        let own_lines = |e: &str| {
            narrow(&format!("Error: {}", wrapped(e)));
            narrow(&e.lines().skip(1).collect::<Vec<_>>().join("\n"));
        };
        let e = stopped(BLOCK, "erasing", &unreadable, true).to_string();
        assert!(
            e.contains(
                "erasing block 2000: page 0 or 1 could not be read for the bad-block mark \
                 (the helper's NAND error 51, erased once since the helper started)."
            ),
            "{e}"
        );
        own_lines(&e);
        assert!(
            e.contains(
                "\nBlock 2000 may still hold the test pattern.\nStop the tests here and keep \
                 this output. The helper still runs on the\ncalculator: its screen says more."
            ),
            "{e}"
        );

        let used_up = BlockResult {
            status: Status::TooManyErases,
            ..unreadable
        };
        let e = stopped(BLOCK, "erasing", &used_up, true).to_string();
        assert!(
            e.ends_with(&format!(
                "\nBlock 2000 may still hold the test pattern.\nThe helper erases a block at \
                 most {MAX_ERASES} times until it starts again.\n{RESTART}"
            )),
            "{e}"
        );
        own_lines(&e);

        let short = BlockResult {
            status: Status::BadTransfer,
            bits: 0,
            error: 0,
            erases: 0,
            ..unreadable
        };
        let e = stopped(BLOCK, "writing", &short, false).to_string();
        assert!(e.contains("did not arrive whole"), "{e}");
        assert!(
            e.ends_with(
                "\nThe helper did nothing to the block.\nNothing was written to block \
                 2000.\nThe same command tries again."
            ),
            "{e}"
        );
        own_lines(&e);

        // A status of 0x00 shows too.
        let protected = BlockResult {
            status: Status::WriteProtect,
            ..short
        };
        let e = stopped(BLOCK, "writing", &protected, true).to_string();
        assert!(e.contains("NAND status 0x00"), "{e}");
    }
}
