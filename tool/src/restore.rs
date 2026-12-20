//! `prime restore`: write a backup back, but only the blocks that differ.
//!
//! 1. Check the backup file (its SHA-256).
//! 2. Start the helper, and compare the NAND with the backup, block by block.
//! 3. Say what differs and what will be written, and ask.
//! 4. Erase and write only those blocks, and read each back (`rust_write.rs`).
//!
//! What it takes care of; the rules are those of `PLAN.md` (2.1):
//!
//! - **Blocks 0-3**, the four copies of the boot ROM's table (FCB), are
//!   written last and one at a time, so that the calculator can start from
//!   one of them at any moment (rule 5). The backup has to be this
//!   calculator's, and its copy has to say the same as the calculator's
//!   table. If one of them can't be written, nothing is, unless `--skip`
//!   leaves it out ([`TableCopy`]).
//! - **Blocks that are never written** (rule 4): those marked bad on the
//!   calculator or in the backup, and those in the boot ROM's list of bad
//!   blocks (DBBT), the calculator's or the backup's.
//! - **The list of bad blocks itself**, blocks 4-7, stays as it is if it
//!   names blocks that the backup's list doesn't (rule 6), and with a backup
//!   from another calculator.
//! - `--only` writes some blocks only, `--skip` leaves some out. If that
//!   leaves a boot program in pieces, the restore says so before it asks
//!   ([`Starts`]).
//! - What was written has to read back bit for bit. Blocks that differ in a
//!   flipped bit or two only are left alone; `--rewrite` writes them.
//! - After `--dry-run` the helper keeps running, for the restore itself.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Read, Seek, Write};
use std::ops::Range;
use std::path::PathBuf;

use prime_protocol::fcb_signature;

use crate::Result;
use crate::esc;
use crate::format::{
    Backup, Block, FCB_BLOCKS, Geometry, Header, block_list, compare_block, consecutive, linux_bad,
    parse_block_list,
};
use crate::nand::{self, Fcb, TABLE_BLOCKS, Tables};
use crate::rust_helper::{self, Advice, RustHelper, Transport};
use crate::rust_write::{self, Job, LAST_RESORT, nothing_written};
use crate::util::{Meter, ask, mib, plural, wrapped};

const USAGE: &str = "\
usage: prime restore FILE [--dry-run] [--yes] [--other-calculator]
         [--only BLOCKS] [--skip BLOCKS] [--rewrite BLOCKS]";

/// Blocks per read command, as for a backup.
const PER_COMMAND: u32 = 64;

/// After `--dry-run`; [`RustHelper::leave`] comes after it.
const STILL_RUNS: &str = "\
The helper still runs on the calculator: the same command without --dry-run uses it, with no \
recovery mode before.";

#[derive(Default)]
struct Options {
    file: PathBuf,
    dry_run: bool,
    yes: bool,
    other_calculator: bool,
    /// Write to no other blocks than these.
    only: Option<Vec<u32>>,
    /// Leave these blocks as they are.
    skip: Vec<u32>,
    /// Blocks to write even if they are the same as in the backup.
    rewrite: Vec<u32>,
}

fn options(args: &[String]) -> Result<Options> {
    let mut options = Options::default();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let mut list = || parse_block_list(args.next().ok_or(USAGE)?);
        match arg.as_str() {
            "--dry-run" => options.dry_run = true,
            "--yes" => options.yes = true,
            "--other-calculator" => options.other_calculator = true,
            "--only" => options.only = Some(list()?),
            "--skip" => options.skip = list()?,
            "--rewrite" => options.rewrite = list()?,
            file if !file.starts_with('-') && options.file.as_os_str().is_empty() => {
                options.file = file.into()
            }
            _ => return Err(USAGE.into()),
        }
    }
    if options.file.as_os_str().is_empty() {
        return Err(USAGE.into());
    }
    // What makes no sense together.
    if let Some(only) = &options.only
        && let Some(block) = options.rewrite.iter().find(|block| !only.contains(block))
    {
        return Err(format!("--rewrite: block {block} is not in --only").into());
    }
    Ok(options)
}

impl Options {
    /// The blocks given must be on the NAND.
    fn check_blocks(&self, geometry: &Geometry) -> Result<()> {
        let only = self.only.as_deref().unwrap_or_default();
        for (option, blocks) in [
            ("--rewrite", &self.rewrite[..]),
            ("--only", only),
            ("--skip", &self.skip),
        ] {
            // Sorted: the last one is the largest.
            if blocks.last().is_some_and(|&block| block >= geometry.blocks) {
                return Err(
                    format!("{option}: the NAND has blocks 0 to {}", geometry.blocks - 1).into(),
                );
            }
        }
        Ok(())
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    rust_helper::check_build()?;
    let mut backup = open_backup(&options)?;
    println!(
        "\nRestore: the calculator's NAND is compared with the backup, and only\n\
         the blocks that differ are written back. You are asked before anything\n\
         is written.\n\
         This prime may write: {}",
        rust_helper::installed()
    );
    let mut helper = rust_write::start()?;
    let confirm = |question: &str| Ok(options.yes || ask(question)? == "yes");
    let end = restore(
        &mut helper,
        &mut backup,
        &options,
        confirm,
        true,
        &mut io::stdout(),
    )?;
    const PROGRAM: &str = "the program in the flash";
    match end {
        End::DryRun => {
            let text = format!("{STILL_RUNS}\n{}", helper.leave());
            println!("\n{}", wrapped(&text));
        }
        End::NothingToDo | End::Declined => helper.finish(PROGRAM, "nothing was written"),
        End::Written { hp } => {
            let program = if hp { "the HP system" } else { PROGRAM };
            helper.finish(
                program,
                "the blocks of this restore are written and checked",
            );
        }
    }
    Ok(())
}

/// The backup file, checked against its SHA-256, with the blocks given on the
/// command line on its NAND.
fn open_backup(options: &Options) -> Result<Backup> {
    let mut backup = Backup::open(&options.file)?;
    options.check_blocks(&backup.header.geometry)?;
    println!(
        "Checking {} (made {}) ...",
        options.file.display(),
        backup.header.created
    );
    backup.check()?;
    Ok(backup)
}

/// Whether the backup is from this calculator, which has the chip ID
/// `soc_uid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Calculator {
    Same,
    Other,
    /// The backup or the calculator gives no chip ID.
    Unknown,
}

/// Compares the calculator with the one in the backup. An error if the NAND
/// is another, or, unless `other` allows it, if the calculator is.
fn compare_calculators(
    geometry: &Geometry,
    soc_uid: Option<&str>,
    header: &Header,
    other: bool,
) -> Result<Calculator> {
    if *geometry != header.geometry {
        return Err(format!(
            "this calculator's NAND ({geometry:?}) is not the one in the backup ({:?})",
            header.geometry
        )
        .into());
    }
    match (soc_uid, header.soc_uid.as_deref()) {
        (Some(now), Some(then)) if now == then => Ok(Calculator::Same),
        (Some(_), Some(_)) if other => Ok(Calculator::Other),
        (Some(now), Some(then)) => Err(format!(
            "the backup was made on another calculator (chip ID {then}, this one is {now}).\n\
             Restoring it here also copies that calculator's data. If you really want\n\
             that, add --other-calculator."
        )
        .into()),
        _ => Ok(Calculator::Unknown),
    }
}

/// When HP's boot program comes back as it was.
const NO_ESC_CHECK: &str = "\
Note: the HP system of this backup has no Esc check, so after this restore only the tweezers lead \
to recovery mode. `prime install` with this backup puts its boot program into the flash with the \
check.";

const UNKNOWN_CALCULATOR: &str = "Note: can't tell whether the backup is from this calculator.";

/// How [`restore`] ended.
#[derive(Debug, PartialEq, Eq)]
enum End {
    DryRun,
    NothingToDo,
    /// The answer was not "yes".
    Declined,
    /// Written, read back and compared. `hp`: what starts now is the HP
    /// system, the backup's.
    Written {
        hp: bool,
    },
}

/// Write `backup` back through `helper`. Its errors are [`Advice`].
/// `confirm` asks, if it has to; `show`: the progress, on the terminal;
/// everything else goes to `out`.
fn restore<T: Transport, F: Read + Seek>(
    helper: &mut RustHelper<T>,
    backup: &mut Backup<F>,
    options: &Options,
    confirm: impl FnOnce(&str) -> Result<bool>,
    show: bool,
    out: &mut impl Write,
) -> Result<End> {
    let geometry = helper.geometry;
    let calculator = compare_calculators(
        &geometry,
        helper.soc_uid().as_deref(),
        &backup.header,
        options.other_calculator,
    )
    .map_err(|e| refused(helper, e))?;
    if calculator == Calculator::Unknown {
        writeln!(out, "{UNKNOWN_CALCULATOR}")?;
    }

    let data = backup.blocks(0, TABLE_BLOCKS).map_err(nothing_written)?;
    let then = Tables::read(&geometry, &data).map_err(|e| {
        let e = format!("the backup's tables for the boot ROM: {e}.\n{ANOTHER_BACKUP}");
        refused(helper, e)
    })?;
    let whole = (data.chunks(geometry.raw_block()).take(FCB_BLOCKS.len()))
        .all(|copy| nand::check_new_boot_table(&geometry, copy, &then.fcb).is_ok());
    // What a restore does not do about the boot ROM's tables.
    let not_here = |helper: &mut RustHelper<T>, e: String| {
        if calculator == Calculator::Other {
            refused(helper, e)
        } else if whole {
            refused(helper, format!("{e}\n{LAST_RESORT}"))
        } else {
            refused(helper, format!("{e}\n{ANOTHER_BACKUP}"))
        }
    };
    let mut data = Vec::new();
    helper
        .read_blocks(0, TABLE_BLOCKS, |_, raw| {
            data.extend(raw);
            Ok(())
        })
        .map_err(nothing_written)?;
    let now = Tables::read(&geometry, &data).map_err(|e| {
        let e = format!("the calculator's tables for the boot ROM: {e}.");
        not_here(helper, e)
    })?;

    // The tables' blocks in any case: their marks and differences count. Those
    // of the boot program, if some of them are restored: whether it starts
    // then depends on the others too.
    let place = then.fcb.firmware_blocks(0, &geometry);
    let blocks: Vec<u32> = match &options.only {
        None => (0..geometry.blocks).collect(),
        Some(only) => {
            let mut blocks: BTreeSet<u32> = (0..TABLE_BLOCKS).chain(only.iter().copied()).collect();
            if only.iter().any(|block| place.contains(block)) {
                blocks.extend(place.start..place.end.min(geometry.blocks));
            }
            blocks.into_iter().collect()
        }
    };
    writeln!(
        out,
        "\nReading {} to compare ({}) ...",
        match &options.only {
            None => "the NAND".to_owned(),
            Some(_) => plural(blocks.len(), "block"),
        },
        mib(blocks.len() as u64 * geometry.raw_block() as u64)
    )?;
    let mut meter = Meter::new(blocks.len() as u32, geometry.raw_block(), show);
    let found = compare(helper, backup, &blocks, &now.fcb, &mut meter);
    meter.finish();
    let found = found.map_err(nothing_written)?;

    let first_page = boot_page(&geometry, backup, &then).map_err(nothing_written)?;
    let first_page = then.fcb.layout.decode(&first_page);
    let programs = Programs {
        now: found.boot_page.as_ref().and_then(|page| {
            let page = now.fcb.layout.decode(page);
            now.fcb.program_blocks(&page, &geometry)
        }),
        then: then.fcb.program_blocks(&first_page, &geometry),
        hp: then.fcb.is_hps(&first_page, &geometry) == Some(true),
    };
    let tables = (&now, &then);
    let plan = Plan::new(&geometry, options, calculator, &found, tables, &programs);
    write!(out, "{}", plan.report(options, &found))?;
    if programs.hp && plan.write.contains(&place.start) && !esc::has_check(&first_page) {
        writeln!(out, "{}", wrapped(NO_ESC_CHECK))?;
    }

    if !plan.refused.is_empty() {
        return Err(not_here(helper, plan.refusal(&options.skip)));
    }
    if plan.write.is_empty() {
        writeln!(out, "\nNothing to write.")?;
        return Ok(if options.dry_run {
            End::DryRun
        } else {
            End::NothingToDo
        });
    }
    if options.dry_run {
        writeln!(out, "--dry-run: nothing written.")?;
        return Ok(End::DryRun);
    }
    let count = plural(plan.write.len(), "block");
    let these = if plan.write.len() == 1 {
        "this"
    } else {
        "these"
    };
    let question = format!("\nErase {these} {count} and write the backup there? Type yes: ");
    if !confirm(&question).map_err(nothing_written)? {
        writeln!(out, "Nothing written.")?;
        return Ok(End::Declined);
    }

    writeln!(out, "\nWriting {count}, reading each back ...")?;
    let second_tries = rust_write::write(
        helper,
        Job::Restore,
        &plan.write,
        Some(&now.fcb),
        |block| backup.blocks(block, 1),
        show,
        out,
    )?;
    writeln!(
        out,
        "\nDone: {count} written, read back and compared: as in the backup, bit for bit."
    )?;
    if !second_tries.is_empty() {
        let text = format!(
            "Blocks {} needed a second try: if they do again, they are wearing out.",
            block_list(&sorted(second_tries))
        );
        writeln!(out, "{}", wrapped(&text))?;
    }
    Ok(End::Written {
        hp: programs.hp && plan.starts == Starts::Backups,
    })
}

/// An error about what is on the calculator or in the backup, before anything
/// was written: the same command would find it again.
fn refused<T: Transport>(
    helper: &mut RustHelper<T>,
    e: impl std::fmt::Display,
) -> Box<dyn std::error::Error> {
    let next = helper.leave();
    Advice(wrapped(&format!(
        "{e}\nNothing was written in this run.\n{next}"
    )))
    .into()
}

const ANOTHER_BACKUP: &str = "This backup is damaged there: use another one.";

/// The first page of the boot program in the backup, as it is on the chip.
fn boot_page<F: Read + Seek>(
    geometry: &Geometry,
    backup: &mut Backup<F>,
    tables: &Tables,
) -> Result<Vec<u8>> {
    let first = tables.fcb.firmware_blocks(0, geometry).start;
    if first >= geometry.blocks {
        return Err("the backup's boot table points beyond the NAND".into());
    }
    Ok(nand::physical_page(geometry, &backup.blocks(first, 1)?, 0))
}

/// What the comparison found.
#[derive(Debug, Default, PartialEq, Eq)]
struct Found {
    /// Blocks with a page that differs in more bits than a raw read may.
    differ: Vec<u32>,
    /// The other blocks with flipped bits, and how many of their pages have
    /// any.
    noisy: Vec<u32>,
    noisy_pages: u32,
    /// Blocks with a bad-block mark now, and in the backup. Those of the
    /// boot table look marked too, but are not listed.
    marked_now: Vec<u32>,
    marked_then: Vec<u32>,
    /// Blocks 0-3, which are always compared.
    copies: Vec<TableCopy>,
    /// The first page of the boot program on the calculator, as it is on
    /// the chip, if its block was compared.
    boot_page: Option<Vec<u8>>,
}

/// One of blocks 0-3, the copies of the boot ROM's table, before a restore
/// (rule 5).
#[derive(Debug, PartialEq, Eq)]
struct TableCopy {
    /// The calculator's copy can be read, and says what its table says.
    good: bool,
    /// The calculator's block is erased: nothing in it can be lost.
    erased: bool,
    /// Why the backup's copy can't be written here, if so.
    refusal: Option<String>,
}

impl TableCopy {
    /// From what the block holds on the calculator (`now`) and in the backup
    /// (`then`), in Linux's raw view. `table`: the calculator's boot table.
    fn new(geometry: &Geometry, table: &Fcb, now: &[u8], then: &[u8]) -> TableCopy {
        let refusal = match nand::check_new_boot_table(geometry, then, table) {
            Err(e) => Some(format!("the backup's copy can't be used: {e}")),
            Ok(()) if !takes_boot_table(geometry, now) => Some(NOT_A_COPY.to_owned()),
            Ok(()) => None,
        };
        TableCopy {
            good: nand::check_boot_table(geometry, now, table).is_ok(),
            erased: is_erased(now),
            refusal,
        }
    }
}

/// Whether the helper writes a copy of the boot table over a block 0-3 that
/// holds `now`: only over another copy, or if it is erased. It checks that
/// itself (`write_block` in `tool/protocol`), this is to know it before
/// anything is written. Another block might be one that the factory marked
/// bad: then pages 0 and 1 are marked, and an FCB has no mark in page 1.
fn takes_boot_table(geometry: &Geometry, now: &[u8]) -> bool {
    let [first, second] = [0, 1].map(|page| nand::physical_page(geometry, now, page));
    is_erased(now) || fcb_signature(&first) && second[geometry.page_size as usize] == 0xFF
}

fn is_erased(block: &[u8]) -> bool {
    block.iter().all(|&b| b == 0xFF)
}

/// The boot programs: the one in the flash, and the backup's.
#[derive(Debug, Default)]
struct Programs {
    /// The blocks that each needs to start (`Fcb::program_blocks`). `None`:
    /// the boot ROM finds no program there, or (`now`) it was not compared.
    now: Option<Range<u32>>,
    then: Option<Range<u32>>,
    /// The backup's is HP's.
    hp: bool,
}

/// Compare `blocks`, 0-3 among them, on the calculator with the backup. Each
/// is dropped as soon as it is compared, but for the first page of the boot
/// program. `table`: the calculator's boot table, which says where that is.
fn compare<T: Transport, F: Read + Seek>(
    helper: &mut RustHelper<T>,
    backup: &mut Backup<F>,
    blocks: &[u32],
    table: &Fcb,
    meter: &mut Meter,
) -> Result<Found> {
    let geometry = helper.geometry;
    let boot_block = table.firmware_blocks(0, &geometry).start;
    let mut found = Found::default();
    for (first, count) in consecutive(blocks, PER_COMMAND) {
        helper.read_blocks(first, count, |block, now| {
            let then = backup.blocks(block, 1)?;
            match compare_block(&geometry, &now, &then) {
                Block::Same { noisy_pages: 0 } => {}
                Block::Same { noisy_pages } => {
                    found.noisy.push(block);
                    found.noisy_pages += noisy_pages;
                }
                Block::Changed => found.differ.push(block),
            }
            if FCB_BLOCKS.contains(&block) {
                let copy = TableCopy::new(&geometry, table, &now, &then);
                found.copies.push(copy);
            } else {
                if linux_bad(&geometry, &now) {
                    found.marked_now.push(block);
                }
                if linux_bad(&geometry, &then) {
                    found.marked_then.push(block);
                }
            }
            if block == boot_block {
                found.boot_page = Some(nand::physical_page(&geometry, &now, 0));
            }
            meter.block();
            Ok(())
        })?;
    }
    Ok(found)
}

/// What a restore does.
#[derive(Debug, Default, PartialEq, Eq)]
struct Plan {
    /// The blocks to write, in this order.
    write: Vec<u32>,
    /// Blocks that differ (or are given with `--rewrite`) but are not
    /// written: why, and which.
    left: Reasons,
    /// Copies of the boot table, blocks 0-3, that should be written but can't
    /// be: then nothing is written.
    refused: Reasons,
    starts: Starts,
}

/// Blocks, sorted by the reason why they are not written.
#[derive(Debug, Default, PartialEq, Eq)]
struct Reasons(Vec<(String, Vec<u32>)>);

impl Reasons {
    fn add(&mut self, why: &str, block: u32) {
        match self.0.iter_mut().find(|(reason, _)| reason == why) {
            Some((_, blocks)) => blocks.push(block),
            None => self.0.push((why.to_owned(), vec![block])),
        }
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Which program starts after the restore.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Starts {
    /// The backup's: the boot ROM's tables, and all blocks that the program
    /// needs, are as in the backup then.
    Backups,
    /// The one that is in the flash now: the restore does not write the
    /// block where it starts, nor anything else that it needs.
    SameAsNow,
    /// Maybe none: blocks that one of them needs stay as they are, or change,
    /// or the backup holds no program that could start.
    #[default]
    Unsure,
}

const MARKED: &str = "marked bad on the calculator and in the backup";
const MARKED_SINCE: &str = "marked bad on the calculator since the backup";
const MARK_LOST: &str = "\
marked bad in the backup, but not on the calculator: their marks were lost";
const MARKED_THEN: &str = "marked bad on the calculator of the backup";
const LISTED: &str = "in the boot ROM's list of bad blocks";
const LIST_OF_THE_OTHER: &str = "the other calculator's list of bad blocks";
const LIST_GROWN: &str = "\
the boot ROM's list of bad blocks, which names more blocks now than in the backup";
const SKIPPED: &str = "given with --skip";

// Why a copy of the boot table can't be written (rule 5).
const NOT_A_COPY: &str = "\
the calculator has neither a copy of the table there nor an erased block, and the helper does not \
write over anything else";
const NOT_THIS_CALCULATORS: &str = "\
the backup is another calculator's, or does not say whose it is";

impl Plan {
    /// What to write, from what was `found`, under rules 4 and 6. `now` and
    /// `then`: the boot ROM's tables on the calculator and in the backup.
    fn new(
        geometry: &Geometry,
        options: &Options,
        calculator: Calculator,
        found: &Found,
        (now, then): (&Tables, &Tables),
        programs: &Programs,
    ) -> Plan {
        let other = calculator == Calculator::Other;
        let grown: Vec<u32> = now
            .bad
            .iter()
            .copied()
            .filter(|block| !then.bad.contains(block))
            .collect();
        let in_only = |block: &u32| {
            options
                .only
                .as_ref()
                .is_none_or(|only| only.contains(block))
        };
        let wanted: BTreeSet<u32> = found
            .differ
            .iter()
            .chain(&options.rewrite)
            .copied()
            .filter(in_only)
            .collect();

        let mut plan = Plan::default();
        let mut copies = Vec::new();
        for block in wanted {
            let (is, was) = (
                found.marked_now.contains(&block),
                found.marked_then.contains(&block),
            );
            let listed = now.bad.contains(&block) || then.bad.contains(&block);
            let why = if options.skip.contains(&block) {
                SKIPPED
            } else if FCB_BLOCKS.contains(&block) && !listed {
                copies.push(block);
                continue;
            } else if is && was {
                MARKED
            } else if is {
                MARKED_SINCE
            } else if was && other {
                MARKED_THEN
            } else if was {
                MARK_LOST
            } else if listed {
                LISTED
            } else if (FCB_BLOCKS.end..TABLE_BLOCKS).contains(&block) && other {
                LIST_OF_THE_OTHER
            } else if (FCB_BLOCKS.end..TABLE_BLOCKS).contains(&block) && !grown.is_empty() {
                LIST_GROWN
            } else {
                plan.write.push(block);
                continue;
            };
            plan.left.add(why, block);
        }
        let copies = plan.boot_table(&copies, &found.copies, calculator);

        let place = then.fcb.firmware_blocks(0, geometry);
        // HP's program needs all its blocks: the one where it starts comes
        // last, so that a small program that is there now starts until then,
        // and with it Esc at the start leads to recovery mode. A small
        // program needs only its first block or two, which are soon written
        // if they come first.
        if programs.hp {
            rust_write::put_last(&mut plan.write, place.start);
        }
        // Any program needs the boot table. Its copies come when all the
        // other blocks have shown that writing works.
        plan.write.extend(copies);
        plan.starts = plan.starts(options, found, programs, &place);
        plan
    }

    /// The order to write `copies` in, the blocks 0-3 that should be written
    /// (rule 5). If one of them can't be, none are, nor anything else. `now`:
    /// what is there.
    fn boot_table(
        &mut self,
        copies: &[u32],
        now: &[TableCopy],
        calculator: Calculator,
    ) -> Vec<u32> {
        // First those that are no good now, so that the others are erased
        // only when these are whole again; of them, the erased ones, which
        // have nothing to lose. Blocks 1 and 0 last: the boot ROM looks
        // there.
        let mut order = copies.to_vec();
        order.sort_by_key(|&block| {
            let copy = &now[block as usize];
            (copy.good, !copy.erased, Reverse(block))
        });
        let mut good: Vec<bool> = now.iter().map(|copy| copy.good).collect();
        let mut refused = BTreeMap::new();
        for &block in &order {
            let copy = &now[block as usize];
            let mut stand_ins = rust_write::stand_ins(block).into_iter();
            let why = if calculator != Calculator::Same {
                NOT_THIS_CALCULATORS.to_owned()
            } else if let Some(why) = &copy.refusal {
                why.clone()
            } else if !copy.erased && !stand_ins.any(|other| good[other as usize]) {
                rust_write::no_stand_in(block)
            } else {
                good[block as usize] = true;
                continue;
            };
            refused.insert(block, why);
        }
        for (block, why) in refused {
            self.refused.add(&why, block);
        }
        if !self.refused.is_empty() {
            self.write.clear();
            order.clear();
        }
        order
    }

    /// Why nothing is written, when some of blocks 0-3 can't be. `skip`: the
    /// blocks that the command already leaves out.
    fn refusal(&self, skip: &[u32]) -> String {
        let mut text = "blocks 0-3 hold the boot ROM's table, and not all of them that should be \
                        written can be:"
            .to_owned();
        let mut all = skip.to_vec();
        for (why, blocks) in &self.refused.0 {
            text += &format!("\n  {}: {why}.", block_list(blocks));
            all.extend(blocks);
        }
        let all = block_list(&sorted(all)).replace(' ', "");
        text + &format!("\nSo nothing else is written either. With --skip {all} the rest is.")
    }

    /// Which program starts once [`Plan::write`] is written. `place`: the
    /// blocks that the boot table gives the boot program.
    fn starts(
        &self,
        options: &Options,
        found: &Found,
        programs: &Programs,
        place: &Range<u32>,
    ) -> Starts {
        let writes = |block: u32| self.write.contains(&block);
        let differs = |block: u32| found.differ.contains(&block);
        let as_in_backup = |block: u32| writes(block) || !differs(block);
        if options.only.is_some() && !place.clone().any(writes) {
            // Nothing there changes. It may not even have been compared.
            Starts::SameAsNow
        } else if as_in_backup(place.start) {
            // The boot ROM needs its tables, and all blocks of the program.
            match &programs.then {
                Some(needed) if (0..TABLE_BLOCKS).chain(needed.clone()).all(as_in_backup) => {
                    Starts::Backups
                }
                _ => Starts::Unsure,
            }
        } else {
            let changes = |block: u32| writes(block) && differs(block);
            match &programs.now {
                Some(needed) if !needed.clone().any(changes) => Starts::SameAsNow,
                _ => Starts::Unsure,
            }
        }
    }

    /// What was found and what will be done, for the user.
    fn report(&self, options: &Options, found: &Found) -> String {
        let mut text = String::new();
        let mut line = |line: String| text += &format!("{}\n", wrapped(&line));
        if found.noisy_pages > 0 {
            line(format!(
                "\n{} in blocks {} differ in one or two bits only. That is normal for raw reads, \
                 and the firmware's ECC corrects it: they are left alone, unless given with \
                 --rewrite.",
                plural(found.noisy_pages as usize, "page"),
                block_list(&found.noisy)
            ));
        }
        let outside: Vec<u32> = match &options.only {
            None => Vec::new(),
            Some(only) => (found.differ.iter().copied())
                .filter(|block| !only.contains(block))
                .collect(),
        };
        if !outside.is_empty() {
            line(format!(
                "\nBlocks {} differ too, but are not in --only.",
                block_list(&outside)
            ));
        }
        for (why, blocks) in &self.left.0 {
            line(format!("\nNot written: {}, {why}.", block_list(blocks)));
        }
        match self.starts {
            // Nothing is written: what starts now still does.
            _ if !self.refused.is_empty() => {}
            Starts::Unsure => line(
                "\nWarning: the calculator needs some of these blocks to start. After this \
                 restore its program may not start. Recovery mode with the tweezers always works."
                    .to_owned(),
            ),
            Starts::SameAsNow if options.only.is_none() => line(
                "\nThe boot program of the backup is not restored, so the program that is in the \
                 flash now stays."
                    .to_owned(),
            ),
            Starts::SameAsNow | Starts::Backups => {}
        }
        if !self.write.is_empty() {
            line(format!(
                "\nTo write: {} ({}, different from the backup{}).",
                block_list(&sorted(self.write.clone())),
                plural(self.write.len(), "block"),
                if options.rewrite.is_empty() {
                    ""
                } else {
                    " or given with --rewrite"
                }
            ));
        }
        if self.write.iter().any(|block| FCB_BLOCKS.contains(block)) {
            line(
                "Blocks 0-3 hold copies of the boot ROM's table: they come last, one at a time, \
                 so that at any moment another copy can be read."
                    .to_owned(),
            );
        }
        text
    }
}

fn sorted(mut blocks: Vec<u32>) -> Vec<u32> {
    blocks.sort_unstable();
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nand::testing::{
        BAD, CHIP_ID, FIRMWARE, G, backup, bad_block_list, boot_table_block, chip, data_block,
        get_block, installed, nand, program, set_block,
    };
    use crate::rust_helper::{Origin, Unfinished};
    use crate::rust_write::testing::{Bench, printed};
    use crate::util::testing::{args, flat, narrow};

    const COMMAND: &str = "restore x.bin";

    /// `prime restore x.bin` with `more` options, where x.bin holds `then`.
    /// The answer to the question is yes.
    fn restore_to(bench: &mut Bench, then: &[u8], more: &str) -> (Result<End>, String) {
        restore_asking(bench, then, more, |_| Ok(true))
    }

    fn restore_asking(
        bench: &mut Bench,
        then: &[u8],
        more: &str,
        confirm: impl FnOnce(&str) -> Result<bool>,
    ) -> (Result<End>, String) {
        let options = options(&args(&format!("x.bin {more}"))).unwrap();
        bench.run(|helper, out| restore(helper, &mut backup(then), &options, confirm, false, out))
    }

    /// The error of a restore that writes nothing, on one line.
    fn refusal(now: &[u8], then: &[u8], more: &str) -> String {
        let mut bench = Bench::new(chip(now));
        let (result, out) = restore_to(&mut bench, then, more);
        let e = result.unwrap_err();
        assert_eq!(bench.erased(), []);
        assert!(!out.contains("To write"), "{out}");
        assert!(!out.contains("Warning"), "{out}");
        bench.restart().unwrap();
        flat(&printed(COMMAND, e.as_ref()))
    }

    /// The NAND with a small program installed, and some of HP's data
    /// changed: blocks 12, 16, 18, 26 and 31 are not as in [`nand`].
    fn changed() -> Vec<u8> {
        let mut raw = nand();
        set_block(&mut raw, 12, &installed(&program(20, 7)));
        set_block(&mut raw, 16, &data_block(64, 116));
        set_block(&mut raw, 18, &data_block(20, 118));
        set_block(&mut raw, 26, &data_block(0, 0));
        set_block(&mut raw, 31, &data_block(5, 131));
        raw
    }

    #[test]
    fn arguments() {
        let parse = |text: &str| options(&args(text));
        let options = parse("a.bin --only 12-14,20 --skip 20 --rewrite 13").unwrap();
        assert_eq!(options.only, Some(vec![12, 13, 14, 20]));
        assert_eq!((options.skip, options.rewrite), (vec![20], vec![13]));
        assert_eq!(options.file, PathBuf::from("a.bin"));
        assert!(!(options.dry_run || options.yes || options.other_calculator));
        let options = parse("--dry-run --yes --other-calculator a.bin").unwrap();
        assert!(options.dry_run && options.yes && options.other_calculator);
        assert_eq!(
            (options.only, options.skip, options.rewrite),
            (None, vec![], vec![])
        );
        assert!(parse("a.bin --only 12").is_ok());
        assert!(parse("a.bin --skip 0-3").is_ok());
        assert!(parse("a.bin --only 0-12 --rewrite 0-3").is_ok());
        assert!(parse("a.bin --rewrite 0-3").is_ok());
        // The advice for a block that fails twice: --skip comes first.
        assert!(parse("a.bin --only 3 --rewrite 3 --skip 3").is_ok());
        for (wrong, why) in [
            ("", "usage"),
            ("--dry-run", "usage"),
            ("a.bin b.bin", "usage"),
            ("a.bin --fast", "usage"),
            ("a.bin --only", "usage"),
            ("a.bin --only 12 --rewrite 12,14", "block 14 is not in"),
            ("a.bin --only x", "not a block number"),
        ] {
            let e = parse(wrong).err().unwrap().to_string();
            assert!(e.contains(why), "{wrong}: {e}");
            narrow(&format!("Error: {e}"));
        }
        for option in ["--only", "--skip", "--rewrite"] {
            let options = parse(&format!("a.bin {option} 31-32")).unwrap();
            let e = options.check_blocks(&G).unwrap_err().to_string();
            assert_eq!(e, format!("{option}: the NAND has blocks 0 to 31"));
            let options = parse(&format!("a.bin {option} 31")).unwrap();
            options.check_blocks(&G).unwrap();
        }
    }

    /// Compare only, then the same without `--dry-run`, then once more.
    #[test]
    fn whole_restore() {
        let mut bench = Bench::new(chip(&changed()));
        let (result, out) = restore_to(&mut bench, &nand(), "--dry-run");
        assert_eq!(result.unwrap(), End::DryRun);
        assert_eq!(
            out,
            "\nReading the NAND to compare (4 MiB) ...\n\n\
             To write: 12, 16, 18, 26, 31 (5 blocks, different from the backup).\n\
             Note: the HP system of this backup has no Esc check, so after this\n\
             restore only the tweezers lead to recovery mode. `prime install` with this\n\
             backup puts its boot program into the flash with the check.\n\
             --dry-run: nothing written.\n"
        );
        assert_eq!(bench.erased(), []);

        let mut asked = String::new();
        let (result, out) = restore_asking(&mut bench, &nand(), "", |question| {
            asked = question.to_owned();
            Ok(true)
        });
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert_eq!(
            asked,
            "\nErase these 5 blocks and write the backup there? Type yes: "
        );
        assert!(
            out.ends_with(
                "\nWriting 5 blocks, reading each back ...\n\n\
                 Done: 5 blocks written, read back and compared: as in the backup, bit for bit.\n"
            ),
            "{out}"
        );
        assert!(bench.nand() == nand());
        // HP's boot program starts in block 12: that comes last.
        assert_eq!(bench.erased(), [16, 18, 26, 31, 12]);

        let (result, out) = restore_to(&mut bench, &nand(), "");
        assert_eq!(result.unwrap(), End::NothingToDo);
        assert!(out.ends_with("\nNothing to write.\n"), "{out}");
        assert_eq!(bench.erased().len(), 5);
        bench.restart().unwrap();
    }

    /// What `prime restore` says of the Esc check: only when HP's boot program
    /// comes back without one.
    #[test]
    fn esc_check() {
        let mut with_check = nand();
        let hp = esc::FromBackup::read(&mut backup(&nand())).unwrap();
        set_block(&mut with_check, 12, &hp.program.raw);
        for (now, then, more, says) in [
            (changed(), nand(), "", true),
            (with_check.clone(), nand(), "", true),
            (changed(), with_check.clone(), "", false),
            (nand(), with_check, "", false),
            // Not that block, not HP's program, nothing to write.
            (changed(), nand(), "--skip 12", false),
            (changed(), nand(), "--only 16,31", false),
            (nand(), changed(), "", false),
            (nand(), nand(), "", false),
        ] {
            let mut bench = Bench::new(chip(&now));
            let (result, out) = restore_to(&mut bench, &then, more);
            result.unwrap();
            let note = flat(&out).contains("no Esc check, so after this restore only the tweezers");
            assert_eq!(note, says, "{more}: {out}");
            if more.is_empty() {
                assert!(bench.nand() == then);
            }
        }
    }

    /// The other way round: a backup with a small program, whose one block
    /// comes first.
    #[test]
    fn small_program_first() {
        let mut bench = Bench::new(chip(&nand()));
        let (result, _) = restore_to(&mut bench, &changed(), "");
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(bench.nand() == changed());
        assert_eq!(bench.erased(), [12, 16, 18, 26, 31]);
        bench.restart().unwrap();
    }

    #[test]
    fn declined() {
        let mut bench = Bench::new(chip(&changed()));
        let (result, out) = restore_asking(&mut bench, &nand(), "", |_| Ok(false));
        assert_eq!(result.unwrap(), End::Declined);
        assert!(out.ends_with("Nothing written.\n"), "{out}");
        let (result, _) = restore_asking(&mut bench, &nand(), "", |_| Err("no input".into()));
        let e = result.unwrap_err();
        assert!(printed(COMMAND, e.as_ref()).contains("no input\nNothing was written"));
        assert!(bench.nand() == changed());
        bench.restart().unwrap();
    }

    /// Another calculator's backup, and another NAND's.
    #[test]
    fn other_calculators() {
        let mut other = backup(&nand());
        other.header.soc_uid = Some("1111".into());
        let run = |more: &str, backup: &mut Backup<_>| {
            let options = options(&args(&format!("x.bin {more}"))).unwrap();
            let mut now = changed();
            // Its own list of bad blocks.
            for n in 4..8 {
                set_block(&mut now, n, &bad_block_list(&[]));
            }
            let mut bench = Bench::new(chip(&now));
            let (result, out) = bench
                .run(|helper, out| restore(helper, backup, &options, |_| Ok(true), false, out));
            (result, out, bench)
        };
        let (result, _, bench) = run("", &mut other);
        let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
        assert_eq!(
            text,
            format!(
                "Error: the backup was made on another calculator (chip ID 1111, this one is \
                 {CHIP_ID}). Restoring it here also copies that calculator's data. If you really \
                 want that, add --other-calculator. Nothing was written in this run. To leave it \
                 at that, press RESET on the calculator's back: it then starts the program in its \
                 flash."
            )
        );
        assert_eq!(bench.erased(), []);

        // Allowed: but this calculator keeps its own list of bad blocks.
        let (result, out, bench) = run("--other-calculator", &mut other);
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(
            flat(&out).contains(
                "Not written: 4-7, the other calculator's list of bad blocks. Warning: the \
                 calculator needs some of these blocks to start."
            ),
            "{out}"
        );
        assert_eq!(bench.erased(), [16, 18, 26, 31, 12]);

        // No chip ID in the backup.
        other.header.soc_uid = None;
        let (result, out, _) = run("", &mut other);
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert!(out.starts_with(UNKNOWN_CALCULATOR), "{out}");

        other.header.geometry.blocks = 4096;
        let (result, _, _) = run("", &mut other);
        let e = result.unwrap_err();
        let text = flat(&printed(COMMAND, e.as_ref()));
        assert!(text.contains("is not the one in the backup"), "{text}");
    }

    /// A NAND with these blocks erased.
    fn erased(mut raw: Vec<u8>, blocks: impl IntoIterator<Item = u32>) -> Vec<u8> {
        for n in blocks {
            set_block(&mut raw, n, &data_block(0, 0));
        }
        raw
    }

    /// `raw` with a wrong byte in page 0 of `block`.
    fn damage(mut raw: Vec<u8>, block: usize, at: usize) -> Vec<u8> {
        raw[block * G.raw_block() + at] ^= 0xFF;
        raw
    }

    /// `raw` with a boot table in `blocks` that says something else.
    fn other_table(mut raw: Vec<u8>, blocks: impl IntoIterator<Item = u32>) -> Vec<u8> {
        for n in blocks {
            set_block(&mut raw, n, &boot_table_block([(768, 190), FIRMWARE[1]]));
        }
        raw
    }

    /// Copies of the boot table are restored: last, one at a time, those
    /// that can be read now after the others.
    #[test]
    fn boot_table_copies() {
        let damaged = |block: usize, at: usize| damage(nand(), block, at);
        let cases: [(Vec<u8>, &str, &[u32]); 17] = [
            (nand(), "--rewrite 0-3", &[3, 2, 1, 0]),
            (nand(), "--only 0 --rewrite 0", &[0]),
            (nand(), "--rewrite 1,16", &[16, 1]),
            (erased(nand(), [0]), "", &[0]),
            (damaged(2, 100), "", &[2]),
            // What `prime` needs of the copy is right, but not its parity.
            (damaged(1, 1000), "--rewrite 0-3", &[1, 3, 2, 0]),
            // An interrupted restore left block 1 erased.
            (erased(changed(), [1]), "", &[16, 18, 26, 31, 12, 1]),
            (erased(nand(), [0, 2]), "--rewrite 0-3", &[2, 0, 3, 1]),
            (erased(nand(), 0..3), "", &[2, 1, 0]),
            (erased(nand(), 0..3), "--rewrite 3", &[2, 1, 0, 3]),
            (other_table(nand(), [2]), "", &[2]),
            (other_table(nand(), [1]), "--rewrite 0-3", &[1, 3, 2, 0]),
            // Those that are erased come before the damaged ones, which may
            // need them.
            (damage(erased(nand(), [0]), 1, 1000), "", &[0, 1]),
            (damage(erased(nand(), [1]), 0, 100), "", &[1, 0]),
            (damage(erased(nand(), [0]), 2, 100), "", &[0, 2]),
            (
                damage(erased(nand(), [2]), 3, 100),
                "--rewrite 0-3",
                &[2, 3, 1, 0],
            ),
            (damage(erased(nand(), 0..3), 3, 1000), "", &[2, 1, 0, 3]),
        ];
        for (now, more, blocks) in cases {
            let mut bench = Bench::new(chip(&now));
            let (result, _) = restore_to(&mut bench, &nand(), &format!("{more} --dry-run"));
            assert_eq!(result.unwrap(), End::DryRun);
            assert_eq!(bench.erased(), []);

            let (result, out) = restore_to(&mut bench, &nand(), more);
            let hp = !more.contains("--only");
            assert_eq!(result.unwrap(), End::Written { hp }, "{more}: {out}");
            assert_eq!(bench.erased(), blocks, "{more}");
            assert!(bench.nand() == nand(), "{more}");
            assert!(
                flat(&out).contains(
                    "Blocks 0-3 hold copies of the boot ROM's table: they come last, one at a \
                     time, so that at any moment another copy can be read."
                ),
                "{out}"
            );
            assert!(!out.contains("Warning"), "{out}");
            bench.restart().unwrap();
        }

        // Each is whole again before the next one is erased.
        let mut bench = Bench::new(chip(&nand()));
        restore_to(&mut bench, &nand(), "--rewrite 0-3").0.unwrap();
        use prime_protocol::fake::Op::{Erase, Program};
        assert_eq!(
            bench.chip.lock().unwrap().changes(),
            [
                Erase(3),
                Program(3 * 64),
                Erase(2),
                Program(2 * 64),
                Erase(1),
                Program(64),
                Erase(0),
                Program(0)
            ]
        );
        // What counts is the calculator's table, not the backup's first copy.
        let mut bench = Bench::new(chip(&erased(nand(), [2])));
        let then = other_table(nand(), [0]);
        let (result, _) = restore_to(&mut bench, &then, "--skip 0");
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(bench.nand() == nand());
        // Without them, nothing is said about them.
        let mut bench = Bench::new(chip(&changed()));
        let (_, out) = restore_to(&mut bench, &nand(), "");
        assert!(!out.contains("boot ROM"), "{out}");
    }

    /// Copies of the boot table that can't be written: then nothing is,
    /// unless they are skipped.
    #[test]
    fn boot_table_refusals() {
        // The calculator's table, in block 0, is not the backup's.
        let now = other_table(changed(), [0, 2, 3]);
        let text = refusal(&now, &nand(), "");
        assert_eq!(
            text,
            "Error: blocks 0-3 hold the boot ROM's table, and not all of them that should be \
             written can be: 0, 2-3: the backup's copy can't be used: it says something else than \
             the calculator's boot table. So nothing else is written either. With --skip 0,2-3 \
             the rest is. README.md, \"When prime can't go on\", says what is left to try. \
             Nothing was written in this run. To leave it at that, press RESET on the \
             calculator's back: it then starts the program in its flash."
        );
        assert!(refusal(&now, &nand(), "--dry-run") == text);
        assert!(refusal(&now, &nand(), "--skip 0-2").contains("can be: 3: the backup's copy"));

        let mut bench = Bench::new(chip(&now));
        let (result, out) = restore_to(&mut bench, &nand(), "--skip 0,2-3");
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(
            flat(&out).contains(
                "Not written: 0, 2-3, given with --skip. Warning: the calculator needs some of \
                 these blocks to start. After this restore its program may not start. Recovery \
                 mode with the tweezers always works. To write: 12, 16, 18, 26, 31 (5 blocks,"
            ),
            "{out}"
        );
        assert!(bench.nand() == other_table(nand(), [0, 2, 3]));

        // With --only they don't matter, but they are named.
        let mut bench = Bench::new(chip(&now));
        let (result, out) = restore_to(&mut bench, &nand(), "--only 16");
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(
            out.contains("\nBlocks 0, 2-3 differ too, but are not in --only.\n"),
            "{out}"
        );
        assert_eq!(bench.erased(), [16]);
        bench.restart().unwrap();

        // Each block has its own reason: the backup's copy is none, or has
        // company; the calculator's block holds something else, without a
        // mark or with those of a block that the factory marked bad.
        let mut then = erased(nand(), [2]);
        then[3 * G.raw_block() + 7 * 2112] = 0;
        let mut now = changed();
        set_block(&mut now, 0, &data_block(1, 5));
        let text = refusal(&now, &then, "");
        assert!(
            text.contains(
                "can be: 0: the calculator has neither a copy of the table there nor an erased \
                 block, and the helper does not write over anything else. 2: the backup's copy \
                 can't be used: no boot table (FCB) of the known kind. 3: the backup's copy can't \
                 be used: there is more than the boot table in its block. So nothing else is \
                 written either. With --skip 0,2-3 the rest is. This backup is damaged there: use \
                 another one. Nothing was written in this run. To leave it at that, press RESET"
            ),
            "{text}"
        );
        // Nothing else is wrong with this backup.
        let then = damage(nand(), 3, 7 * 2112);
        assert!(refusal(&nand(), &then, "").contains(
            "can be: 3: the backup's copy can't be used: there is more than the boot table in its \
             block. So nothing else is written either. With --skip 3 the rest is. This backup is \
             damaged there: use another one."
        ));
        let then = damage(nand(), 0, 1000);
        assert!(refusal(&nand(), &then, "--rewrite 0").contains(
            "0: the backup's copy can't be used: the boot table (FCB) is damaged: wrong \
             error-correction bits. So"
        ));
        let mut now = nand();
        now[G.raw_block()..][..2 * 2112].fill(0);
        assert!(refusal(&now, &nand(), "").contains("1: the calculator has neither"));
        // Something after the first pages, which are erased.
        let mut now = erased(nand(), [1]);
        now[2 * G.raw_block() - 1] = 0;
        assert!(refusal(&now, &nand(), "").contains("1: the calculator has neither"));
        // A copy, but for the mark in page 1: the helper leaves that alone.
        let mut now = nand();
        now[G.raw_block() + 2112 + 2048] = 0;
        assert!(refusal(&now, &nand(), "").contains("1: the calculator has neither"));

        // Copies that the calculator may need to start stay, if no other one
        // can be written before: those in the backup are no better, or not
        // to be written, or no order would do.
        let only = |block: u32| {
            format!(
                "{block}: the copy of the boot table in block {} is not good, and the calculator \
                 needs one of these two to start.",
                1 - block
            )
        };
        let one = erased(nand(), 1..4);
        let first_two = damage(damage(nand(), 0, 100), 1, 1000);
        let all = damage(damage(first_two.clone(), 2, 100), 3, 1000);
        for (now, then, more, skip, why) in [
            (&one, &one, "--rewrite 0", "0", only(0)),
            (&one, &nand(), "--rewrite 0 --skip 1-3", "0-3", only(0)),
            (&one, &nand(), "--rewrite 0 --only 0", "0", only(0)),
            // Blocks 2 and 3 are good, but the boot ROM may not look there.
            (
                &damage(nand(), 1, 1000),
                &nand(),
                "--rewrite 0 --skip 1",
                "0-1",
                only(0),
            ),
            (
                &damage(nand(), 0, 100),
                &nand(),
                "--only 1 --rewrite 1",
                "1",
                only(1),
            ),
            (&first_two, &nand(), "", "0-1", [only(0), only(1)].join(" ")),
            (
                &all,
                &nand(),
                "",
                "0-3",
                [
                    only(0),
                    only(1),
                    "2-3: none of the calculator's other copies of the boot table is good, and it \
                     needs one to start."
                        .into(),
                ]
                .join(" "),
            ),
        ] {
            let text = refusal(now, then, more);
            let mut start = format!(
                "Error: blocks 0-3 hold the boot ROM's table, and not all of them that should be \
                 written can be: {why} So nothing else is written either. With --skip {skip} the \
                 rest is. "
            );
            // The last resort only helps with a backup that is whole.
            start += if then == &nand() {
                LAST_RESORT
            } else {
                ANOTHER_BACKUP
            };
            start += " Nothing was written in this run. To leave it at that, press RESET";
            assert!(text.starts_with(&start), "{more}: {text}");
        }
    }

    /// Every state that the four copies can be in, and every choice of those
    /// to write: the order keeps to rule 5, and is refused only if none does.
    #[test]
    fn boot_table_orders() {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum State {
            Good,
            Erased,
            Damaged,
        }
        use State::{Damaged, Erased, Good};
        fn orders(blocks: &[u32]) -> Vec<Vec<u32>> {
            if blocks.is_empty() {
                return vec![Vec::new()];
            }
            let mut all = Vec::new();
            for &first in blocks {
                let others: Vec<u32> = blocks.iter().copied().filter(|&n| n != first).collect();
                all.extend(
                    orders(&others)
                        .iter()
                        .map(|rest| [&[first], &rest[..]].concat()),
                );
            }
            all
        }
        let allowed = |mut now: [State; 4], order: &[u32]| {
            order.iter().all(|&block| {
                let good = |other: usize| now[other] == Good;
                let another = match block {
                    0 => good(1),
                    1 => good(0),
                    2 => good(0) || good(1) || good(3),
                    _ => good(0) || good(1) || good(2),
                };
                let may_go = another || now[block as usize] == Erased;
                now[block as usize] = Good;
                may_go
            })
        };
        let mut refused = 0;
        for n in 0..81 {
            let now = [1, 3, 9, 27].map(|place| [Good, Erased, Damaged][n / place % 3]);
            let found = now.map(|state| TableCopy {
                good: state == Good,
                erased: state == Erased,
                refusal: None,
            });
            for choice in 0..16 {
                let copies: Vec<u32> = (0..4).filter(|block| choice >> block & 1 == 1).collect();
                let mut plan = Plan {
                    write: vec![16],
                    ..Plan::default()
                };
                let order = plan.boot_table(&copies, &found, Calculator::Same);
                if orders(&copies).iter().any(|order| allowed(now, order)) {
                    assert!(plan.refused.is_empty(), "{now:?} {copies:?}");
                    assert!(allowed(now, &order), "{now:?} {copies:?}: {order:?}");
                    assert_eq!(sorted(order), copies);
                    assert_eq!(plan.write, [16]);
                } else {
                    assert!(!plan.refused.is_empty(), "{now:?} {copies:?}");
                    assert_eq!((order, plan.write), (vec![], vec![]));
                    refused += 1;
                }
            }
        }
        assert!(refused > 100, "{refused}");
    }

    /// A refusal while the helper waits for blocks that an earlier command
    /// left half written: what it says about RESET.
    #[test]
    fn refused_half_way() {
        let now = other_table(changed(), [0, 2, 3]);
        let refused = |then: &[u8], unplug: Option<usize>| {
            let mut bench = Bench::new(chip(&now));
            let (result, _) = bench.run(|helper, _| {
                helper.announce(&[16, 17])?;
                helper.erase_blocks(16, 1)
            });
            result.unwrap();
            bench.link.unplug = unplug;
            let (result, _) = restore_to(&mut bench, then, "");
            assert_eq!(bench.erased(), [16]);
            let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
            (text, bench.link.transfers())
        };
        const NO_RESET: &str = "Nothing was written in this run. Don't press RESET yet: an earlier \
                                command stopped half way through its writing, so the program in \
                                the flash may not start. Run that command again first.";
        let (text, transfers) = refused(&nand(), None);
        assert!(
            text.ends_with(&format!("{LAST_RESORT} {NO_RESET}")),
            "{text}"
        );
        // The helper does not answer when it is asked.
        let (text, _) = refused(&nand(), Some(transfers - 1));
        let end = "Nothing was written in this run. If the calculator's screen says that blocks \
                   are left to write, run the command that stopped half way again. Otherwise press \
                   RESET on its back: it then starts the program in its flash.";
        assert!(text.ends_with(&format!("{LAST_RESORT} {end}")), "{text}");
        let (text, _) = refused(&damage(nand(), 3, 1000), None);
        assert!(
            text.ends_with(&format!("{ANOTHER_BACKUP} {NO_RESET}")),
            "{text}"
        );
    }

    /// Block 1 can't be written. The advice leaves it as it is, and does not
    /// lead to an erase of block 0, the only good copy that the boot ROM
    /// looks at then.
    #[test]
    fn worn_out_copy() {
        // Both differ from the backup where the boot ROM does not look.
        let mut now = nand();
        for block in 0..2 {
            now[block * G.raw_block() + 1700..][..2].fill(7);
        }
        let mut nand_chip = chip(&now);
        nand_chip.weak.insert(64);
        let mut bench = Bench::new(nand_chip);
        let (result, _) = restore_to(&mut bench, &nand(), "");
        let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
        assert!(
            text.contains("The calculator can start without it, from the copy in block 0."),
            "{text}"
        );
        assert!(
            text.contains("run the same command with --skip 1"),
            "{text}"
        );
        assert_eq!(bench.erased(), [1, 1]);
        let (result, _) = restore_to(&mut bench, &nand(), "--skip 1");
        let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
        assert!(
            text.contains(
                "can be: 0: the copy of the boot table in block 1 is not good, and the calculator \
                 needs one of these two to start. So nothing else is written either. With --skip \
                 0-1 the rest is."
            ),
            "{text}"
        );
        // The same command as before, with that list.
        for more in ["--skip 0-1", "--only 0-3 --rewrite 1 --skip 0-1"] {
            let (result, out) = restore_to(&mut bench, &nand(), more);
            assert_eq!(result.unwrap(), End::NothingToDo);
            assert!(
                out.contains("\nNot written: 0-1, given with --skip.\n"),
                "{out}"
            );
        }
        assert_eq!(bench.erased(), [1, 1]);
        assert!(get_block(&bench.nand(), 0) == get_block(&now, 0));
        assert!(bench.restart().unwrap_err().is::<Unfinished>());
    }

    /// Only this calculator's own copies of the boot table are written.
    #[test]
    fn boot_table_of_another() {
        for (id, more) in [(Some("1111"), "--other-calculator"), (None, "")] {
            let mut other = backup(&nand());
            other.header.soc_uid = id.map(str::to_owned);
            for (option, hp) in [("", None), ("--skip 1", Some(false))] {
                let line = format!("x.bin {more} {option}");
                let options = options(&args(&line)).unwrap();
                let mut bench = Bench::new(chip(&erased(changed(), [1])));
                let (result, _) = bench.run(|helper, out| {
                    restore(helper, &mut other, &options, |_| Ok(true), false, out)
                });
                let Some(hp) = hp else {
                    let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
                    assert!(
                        text.contains(
                            "can be: 1: the backup is another calculator's, or does not say \
                             whose it is. So nothing else is written either. With --skip 1 the \
                             rest is."
                        ),
                        "{text}"
                    );
                    // The last resort would write that calculator's table.
                    assert_eq!(text.contains(LAST_RESORT), id.is_none(), "{text}");
                    assert!(text.contains("To leave it at that, press"), "{text}");
                    assert_eq!(bench.erased(), []);
                    continue;
                };
                assert_eq!(result.unwrap(), End::Written { hp });
                assert_eq!(bench.erased(), [16, 18, 26, 31, 12]);
                bench.restart().unwrap();
            }
        }
    }

    /// Tables that don't read, here or in the backup.
    #[test]
    fn no_tables() {
        let text = refusal(&erased(nand(), 0..4), &nand(), "");
        assert!(
            text.starts_with(
                "Error: the calculator's tables for the boot ROM: the boot table in blocks 0-3 \
                 can't be read: no boot table (FCB) of the known kind. README.md, \"When prime \
                 can't go on\", says what is left to try. Nothing was written in this run. To"
            ),
            "{text}"
        );
        const DAMAGED: &str = "This backup is damaged there: use another one. Nothing was written \
                               in this run. To leave it at that, press RESET";
        let text = refusal(&erased(nand(), 0..4), &damage(nand(), 2, 1000), "");
        assert!(
            text.starts_with(&format!(
                "Error: the calculator's tables for the boot ROM: the boot table in blocks 0-3 \
                 can't be read: no boot table (FCB) of the known kind. {DAMAGED}"
            )),
            "{text}"
        );
        for (blocks, why) in [
            (4..8, "no list of bad blocks"),
            (0..4, "the boot table in blocks 0-3 can't be read"),
        ] {
            let text = refusal(&nand(), &erased(nand(), blocks), "");
            let start = format!("Error: the backup's tables for the boot ROM: {why}");
            assert!(text.starts_with(&start), "{text}");
            assert!(text.contains(DAMAGED), "{text}");
        }
    }

    /// Blocks that are bad, or may be, are never erased (rule 4).
    #[test]
    fn bad_blocks() {
        // Block 17 went bad since the backup; block 18 is only listed; 26
        // was marked in the backup, but is not now; the factory's bad block
        // reads differently in a place that does not matter.
        let mut now = changed();
        now[17 * G.raw_block() + 2048] = 0;
        now[BAD as usize * G.raw_block() + 9 * 2112] = 0x0F;
        let mut then = nand();
        then[26 * G.raw_block() + 2112 + 2048] = 0x00;
        set_block(&mut then, 6, &bad_block_list(&[18, BAD]));
        set_block(&mut now, 6, &bad_block_list(&[18, BAD]));
        let mut bench = Bench::new(chip(&now));
        let (result, out) = restore_to(&mut bench, &then, "");
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert_eq!(
            flat(&out).split("Writing").next().unwrap().trim(),
            "Reading the NAND to compare (4 MiB) ... \
             Not written: 17, marked bad on the calculator since the backup. \
             Not written: 18, in the boot ROM's list of bad blocks. \
             Not written: 25, marked bad on the calculator and in the backup. \
             Not written: 26, marked bad in the backup, but not on the calculator: their marks \
             were lost. \
             To write: 12, 16, 31 (3 blocks, different from the backup). \
             Note: the HP system of this backup has no Esc check, so after this restore only the \
             tweezers lead to recovery mode. `prime install` with this backup puts its boot \
             program into the flash with the check."
        );
        assert_eq!(bench.erased(), [16, 31, 12]);
        bench.nand();

        // Not with --rewrite either, and never block 25, whatever it holds.
        let (result, out) = restore_to(&mut bench, &then, "--rewrite 16-18,25,26 --only 16-26");
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(out.contains("\nTo write: 16 (1 block, different from the backup or given with"));
        assert_eq!(bench.erased(), [16, 31, 12, 16]);
        bench.nand();
        bench.restart().unwrap();
    }

    /// The list of bad blocks stays if it has grown (rule 6); if it has not,
    /// it is restored like any other block.
    #[test]
    fn grown_list() {
        let mut now = nand();
        set_block(&mut now, 5, &bad_block_list(&[BAD, 30]));
        let mut bench = Bench::new(chip(&now));
        let (result, out) = restore_to(&mut bench, &nand(), "");
        assert_eq!(result.unwrap(), End::NothingToDo);
        assert!(
            flat(&out).contains(
                "Not written: 5, the boot ROM's list of bad blocks, which names more blocks now \
                 than in the backup. Warning:"
            ),
            "{out}"
        );
        assert_eq!(bench.erased(), []);

        let mut now = nand();
        set_block(&mut now, 5, &data_block(0, 0));
        let mut bench = Bench::new(chip(&now));
        let (result, _) = restore_to(&mut bench, &nand(), "");
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert_eq!(bench.erased(), [5]);
        assert!(bench.nand() == nand());
        bench.restart().unwrap();
    }

    /// Blocks that only a list names as bad, the calculator's or the
    /// backup's, are not written either.
    #[test]
    fn listed_blocks() {
        let with_list = |mut raw: Vec<u8>, bad: &[u32]| {
            (4..8).for_each(|n| set_block(&mut raw, n, &bad_block_list(bad)));
            raw
        };
        // The calculator's: one of them in HP's program.
        let mut now = with_list(changed(), &[14, 16, BAD]);
        set_block(&mut now, 14, &data_block(64, 114));
        let mut bench = Bench::new(chip(&now));
        let (result, out) = restore_to(&mut bench, &nand(), "");
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(
            flat(&out).contains(
                "Not written: 4-7, the boot ROM's list of bad blocks, which names more blocks now \
                 than in the backup. Not written: 14, 16, in the boot ROM's list of bad blocks. \
                 Warning: the calculator needs some of these blocks to start."
            ),
            "{out}"
        );
        assert_eq!(bench.erased(), [18, 26, 31, 12]);
        bench.restart().unwrap();

        // The backup's: then its list is restored too.
        let mut bench = Bench::new(chip(&changed()));
        let (result, out) = restore_to(&mut bench, &with_list(nand(), &[16, BAD]), "");
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert!(
            out.contains("\nNot written: 16, in the boot ROM's list of bad blocks.\n\nTo write: "),
            "{out}"
        );
        assert_eq!(bench.erased(), [4, 5, 6, 7, 18, 26, 31, 12]);
        bench.restart().unwrap();

        // Copies of the boot table are no exception.
        let now = erased(nand(), [2]);
        for (now, then, more, written) in [
            (with_list(now.clone(), &[2, BAD]), nand(), "", &[][..]),
            (now, with_list(nand(), &[2, BAD]), "--skip 4-7", &[]),
            (
                with_list(nand(), &[2, BAD]),
                nand(),
                "--rewrite 0-3",
                &[3, 1, 0],
            ),
        ] {
            let mut bench = Bench::new(chip(&now));
            let (result, out) = restore_to(&mut bench, &then, more);
            result.unwrap();
            assert!(
                out.contains("\nNot written: 2, in the boot ROM's list of bad blocks.\n"),
                "{out}"
            );
            assert_eq!(bench.erased(), written);
            bench.restart().unwrap();
        }
    }

    /// A page that the helper can't read while the restore compares.
    #[test]
    fn unreadable_page() {
        let mut nand_chip = chip(&changed());
        nand_chip.read_errors.insert(17 * 64 + 5, (0, 1, 7));
        let mut bench = Bench::new(nand_chip);
        let (result, _) = restore_to(&mut bench, &nand(), "");
        let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
        assert!(
            text.ends_with(
                "Nothing was written in this run. Run the same command again. If it stops there \
                 again, the helper can't read this NAND. README.md, \"When prime can't go on\", \
                 says what is left to try."
            ),
            "{text}"
        );
        assert_eq!(bench.erased(), []);
        // It does not stop there again.
        let (result, _) = restore_to(&mut bench, &nand(), "");
        assert_eq!(result.unwrap(), End::Written { hp: true });
        bench.restart().unwrap();
    }

    /// A flipped bit or two in a page are left alone; three are a
    /// difference.
    #[test]
    fn flipped_bits() {
        let mut now = nand();
        let at = |block: usize, page: usize| block * G.raw_block() + page * 2112 + 700;
        now[at(16, 3)] ^= 0b11;
        now[at(16, 9)] ^= 0b1;
        now[at(17, 0)] ^= 0b1;
        now[at(18, 2)] ^= 0b111;
        let mut bench = Bench::new(chip(&now));
        let (result, out) = restore_to(&mut bench, &nand(), "");
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert!(
            flat(&out).contains(
                "3 pages in blocks 16-17 differ in one or two bits only. That is normal for raw \
                 reads, and the firmware's ECC corrects it: they are left alone, unless given \
                 with --rewrite. To write: 18 (1 block, different from the backup)."
            ),
            "{out}"
        );
        assert_eq!(bench.erased(), [18]);
        let (result, _) = restore_to(&mut bench, &nand(), "--rewrite 16,17");
        result.unwrap();
        assert_eq!(bench.erased(), [18, 16, 17]);
        assert!(bench.nand() == nand());
        bench.restart().unwrap();
    }

    /// Only some blocks, some not, some in any case.
    #[test]
    fn chosen_blocks() {
        // The boot ROM's tables are compared in any case, and the blocks of
        // the boot program if some of them are chosen, but not written.
        let mut now = changed();
        set_block(&mut now, 5, &data_block(0, 0));
        let mut bench = Bench::new(chip(&now));
        let reads = |bench: &Bench| {
            let mut blocks: Vec<u32> = Vec::new();
            for op in &bench.chip.lock().unwrap().log {
                if let prime_protocol::fake::Op::Read(page) = op {
                    blocks.push(page / 64);
                }
            }
            sorted(
                blocks
                    .into_iter()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect(),
            )
        };
        let (result, out) = restore_to(
            &mut bench,
            &nand(),
            "--only 14-18 --skip 18 --rewrite 14,15",
        );
        assert_eq!(result.unwrap(), End::Written { hp: false });
        assert!(
            out.starts_with("\nReading 15 blocks to compare (2 MiB) ...\n"),
            "{out}"
        );
        assert!(
            out.contains("\nBlocks 5, 12 differ too, but are not in --only.\n"),
            "{out}"
        );
        assert!(
            out.contains("\nNot written: 18, given with --skip.\n"),
            "{out}"
        );
        assert!(
            out.contains(
                "\nTo write: 14-16 (3 blocks, different from the backup or given with --rewrite).\n"
            ),
            "{out}"
        );
        assert_eq!(bench.erased(), [14, 15, 16]);
        assert_eq!(reads(&bench), (0..8).chain(12..19).collect::<Vec<u32>>());

        let mut target = now;
        set_block(&mut target, 16, get_block(&nand(), 16));
        assert!(bench.nand() == target);
        bench.restart().unwrap();
    }

    /// The NAND with a program of two blocks installed: blocks 12 and 13
    /// are not as in [`nand`].
    fn two_blocks() -> Vec<u8> {
        let mut raw = nand();
        set_block(&mut raw, 12, &installed(&program(100, 8)));
        raw
    }

    /// The same, with more flipped bits in `block` than a raw read may have.
    fn flipped(mut raw: Vec<u8>, block: usize) -> Vec<u8> {
        raw[block * G.raw_block() + 5 * 2112 + 70] ^= 0b111;
        raw
    }

    const WARNING: &str = "Warning: the calculator needs some of these blocks to start. After \
                           this restore its program may not start. Recovery mode with the \
                           tweezers always works.";
    const STAYS: &str = "The boot program of the backup is not restored, so the program that is \
                         in the flash now stays.";

    /// A restore leaves out part of a boot program, or writes over part of
    /// the one in the flash: it says so before it asks, and only then.
    #[test]
    fn part_of_a_program() {
        // What is written: HP's program starts then, or another one.
        let (hp, other) = (true, false);
        let backups = None;
        type Case<'a> = (Vec<u8>, Vec<u8>, &'a str, Option<&'a str>, bool, &'a [u32]);
        let cases: &[Case] = &[
            // Everything but the program in the flash, which needs one block.
            (
                changed(),
                nand(),
                "--skip 12-15",
                Some(STAYS),
                other,
                &[16, 18, 26, 31],
            ),
            (
                changed(),
                nand(),
                "--skip 12",
                Some(STAYS),
                other,
                &[16, 18, 26, 31],
            ),
            // One that needs two: block 13 is HP's then.
            (
                two_blocks(),
                nand(),
                "--skip 12",
                Some(WARNING),
                other,
                &[13],
            ),
            (
                two_blocks(),
                nand(),
                "--skip 13",
                Some(WARNING),
                other,
                &[12],
            ),
            (
                two_blocks(),
                changed(),
                "--skip 12-13",
                Some(STAYS),
                other,
                &[16, 18, 26, 31],
            ),
            // The start of HP's program, with the tail of the other one.
            (
                two_blocks(),
                nand(),
                "--only 12",
                Some(WARNING),
                other,
                &[12],
            ),
            // Only the tail of HP's: the other one does not start then.
            (
                two_blocks(),
                nand(),
                "--only 13",
                Some(WARNING),
                other,
                &[13],
            ),
            // All of HP's program that differs, in one command or the rest.
            (two_blocks(), nand(), "--only 12-13", backups, hp, &[13, 12]),
            (changed(), nand(), "--only 12", backups, hp, &[12]),
            // A small program of the backup needs only its one block.
            (two_blocks(), changed(), "--only 12", backups, other, &[12]),
            // Nothing that the boot program needs.
            (two_blocks(), changed(), "--only 16", None, other, &[16]),
            (
                two_blocks(),
                nand(),
                "--only 14 --rewrite 14",
                None,
                other,
                &[14],
            ),
            // The same data again: nothing changes.
            (
                two_blocks(),
                flipped(two_blocks(), 12),
                "--skip 12 --rewrite 13",
                Some(STAYS),
                other,
                &[13],
            ),
            (
                nand(),
                nand(),
                "--only 13-14 --rewrite 13-14",
                backups,
                hp,
                &[13, 14],
            ),
        ];
        for (now, then, more, says, hp, erased) in cases {
            let mut bench = Bench::new(chip(now));
            let (result, out) = restore_to(&mut bench, then, more);
            let text = flat(&out);
            let end = End::Written { hp: *hp };
            assert_eq!(result.unwrap(), end, "{more}: {out}");
            assert_eq!(bench.erased(), *erased, "{more}");
            for said in [WARNING, STAYS] {
                assert_eq!(text.contains(said), Some(said) == *says, "{more}: {out}");
            }
            // It comes before the question.
            let question = text.find("To write: ").unwrap();
            assert!(says.is_none_or(|says| text.find(says).unwrap() < question));
            bench.restart().unwrap();
        }

        // The boot ROM's tables are not as in the backup either.
        let mut now = two_blocks();
        set_block(&mut now, 1, &boot_table_block([(768, 190), FIRMWARE[1]]));
        let mut bench = Bench::new(chip(&now));
        let (result, out) = restore_to(&mut bench, &nand(), "--only 12-13");
        assert_eq!(result.unwrap(), End::Written { hp: other });
        assert!(flat(&out).contains(WARNING), "{out}");
    }

    /// A backup whose boot program the boot ROM would not find, then a
    /// calculator with none: nothing starts.
    #[test]
    fn no_program() {
        let mut none = nand();
        set_block(&mut none, 12, &data_block(0, 0));
        for more in ["", "--only 12"] {
            let mut bench = Bench::new(chip(&changed()));
            let (result, out) = restore_to(&mut bench, &none, more);
            assert_eq!(result.unwrap(), End::Written { hp: false });
            assert!(flat(&out).contains(WARNING), "{more}: {out}");

            let (result, out) = restore_to(&mut bench, &two_blocks(), "--skip 12");
            assert_eq!(result.unwrap(), End::Written { hp: false });
            assert!(flat(&out).contains(WARNING), "{more}: {out}");
            let (result, out) = restore_to(&mut bench, &nand(), "--only 12-15");
            assert_eq!(result.unwrap(), End::Written { hp: true });
            assert!(!out.contains("Warning"), "{more}: {out}");
            bench.restart().unwrap();
        }
    }

    /// A block that fails twice: the same command with `--skip` writes the
    /// others.
    #[test]
    fn worn_out_block() {
        let mut nand_chip = chip(&changed());
        nand_chip.fail_program.insert(18 * 64 + 2);
        let mut bench = Bench::new(nand_chip);
        let (result, _) = restore_to(&mut bench, &nand(), "");
        let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
        assert!(
            text.contains("run the same command with --skip 18"),
            "{text}"
        );
        assert_eq!(bench.erased(), [16, 18, 18]);

        let (result, out) = restore_to(&mut bench, &nand(), "--skip 18");
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert!(
            out.contains("\nNot written: 18, given with --skip.\n"),
            "{out}"
        );
        assert_eq!(bench.erased(), [16, 18, 18, 26, 31, 12]);
        // The helper knows that block 18 is not whole: no restart.
        assert!(bench.restart().unwrap_err().is::<Unfinished>());
    }

    /// The cable is pulled before each transfer in turn. The same command,
    /// with the cable back in, always finishes the restore, and then the
    /// helper restarts the calculator.
    #[test]
    fn unplugged_anywhere() {
        const MORE: &str = "--only 12-18";
        let mut target = nand();
        for n in [26, 31] {
            set_block(&mut target, n, get_block(&changed(), n));
        }
        let mut bench = Bench::new(chip(&changed()));
        restore_to(&mut bench, &nand(), MORE).0.unwrap();
        assert!(bench.nand() == target);
        let transfers = bench.link.transfers();
        let (mut before, mut after) = (0, 0);
        for at in 0..transfers {
            let mut bench = Bench::new(chip(&changed()));
            bench.link.unplug = Some(at);
            let (result, _) = restore_to(&mut bench, &nand(), MORE);
            assert!(bench.link.unplugged(), "{at}");
            let text = flat(&printed(COMMAND, result.unwrap_err().as_ref()));
            let written = text.contains("may be written only in part now, so don't press RESET.");
            assert_ne!(
                written,
                text.contains("Nothing was written in this run. Check the USB cable, then run"),
                "{at}: {text}"
            );
            *(if written { &mut after } else { &mut before }) += 1;
            // Whatever is in the flash now, block 12 is the last to change.
            let erased = bench.erased();
            assert!([16, 18, 12].starts_with(&erased), "{at}: {erased:?}");

            bench.link.plug_in();
            let (result, _) = restore_to(&mut bench, &nand(), MORE);
            let end = result.unwrap();
            assert!(bench.nand() == target, "{at}");
            assert!(written || end == End::Written { hp: true }, "{at}");
            bench.restart().unwrap_or_else(|e| panic!("{at}: {e}"));
        }
        assert!(before > 20 && after > 10, "{before} {after}");
    }

    /// The same while copies of the boot table are written: the boot ROM
    /// finds one whenever the cable is pulled, and the helper does not
    /// restart the calculator while copies are left to write.
    #[test]
    fn boot_table_unplugged() {
        const MORE: &str = "--only 0-3 --rewrite 0-3";
        const ORDER: [u32; 4] = [2, 3, 1, 0];
        let now = erased(nand(), [2]);
        let mut bench = Bench::new(chip(&now));
        restore_to(&mut bench, &nand(), MORE).0.unwrap();
        assert_eq!(bench.erased(), ORDER);
        let mut seen = [0; 5];
        for at in 0..bench.link.transfers() {
            let mut bench = Bench::new(chip(&now));
            bench.link.unplug = Some(at);
            restore_to(&mut bench, &nand(), MORE).0.unwrap_err();
            bench.link.plug_in();
            bench.settle();
            // The helper finished the copy it had begun, and began no other.
            let begun = bench.erased();
            assert!(ORDER.starts_with(&begun), "{at}: {begun:?}");
            let as_before = begun.is_empty();
            assert!(bench.nand() == if as_before { now.clone() } else { nand() });
            let helper = RustHelper::connect(&mut bench.link, &Origin::Running).unwrap();
            let left = if as_before { 0 } else { 4 - begun.len() };
            assert_eq!(helper.info.unfinished as usize, left, "{at}");
            seen[begun.len()] += 1;

            let (result, _) = restore_to(&mut bench, &nand(), MORE);
            assert_eq!(result.unwrap(), End::Written { hp: false });
            assert!(bench.nand() == nand(), "{at}");
            bench.restart().unwrap_or_else(|e| panic!("{at}: {e}"));
        }
        assert!(seen.iter().all(|&n| n >= 4), "{seen:?}");
    }

    /// The same, but another command of `prime` comes first: it restarts the
    /// calculator only if the flash is as it was, or the restore is
    /// complete. Nothing in between, whatever was lost: also between two
    /// write commands.
    #[test]
    fn no_restart_half_way() {
        let mut bench = Bench::new(chip(&changed()));
        restore_to(&mut bench, &nand(), "").0.unwrap();
        let mut seen = [0; 3];
        for at in 0..bench.link.transfers() {
            let mut bench = Bench::new(chip(&changed()));
            bench.link.unplug = Some(at);
            restore_to(&mut bench, &nand(), "").0.unwrap_err();
            bench.link.plug_in();
            bench.settle();
            let now = bench.nand();
            let state = match now {
                now if now == changed() => 0,
                now if now == nand() => 2,
                _ => 1,
            };
            seen[state] += 1;
            // Another restore, answered with no, or with nothing to write.
            let (result, _) = restore_asking(&mut bench, &nand(), "", |_| Ok(false));
            let end = result.unwrap();
            assert_eq!(end == End::NothingToDo, state == 2, "{at}");
            match bench.restart() {
                Ok(()) => assert_ne!(state, 1, "{at}"),
                Err(e) => assert!(state == 1 && e.is::<Unfinished>(), "{at}: {e}"),
            }
        }
        assert!(seen[0] > 20 && seen[1] > 20 && seen[2] > 1, "{seen:?}");
    }

    /// A restore that is interrupted between two blocks of a command, then
    /// another command: the helper does not restart the calculator until the
    /// restore has run to its end.
    #[test]
    fn unfinished() {
        let mut now = changed();
        set_block(&mut now, 17, &data_block(64, 117));
        let mut bench = Bench::new(chip(&now));
        restore_to(&mut bench, &nand(), "--dry-run").0.unwrap();
        // The same again up to the question, then the announcement of 4 runs,
        // the unlock and the command for blocks 16-18, block 16 and its
        // result: block 17 is lost.
        bench.link.unplug = Some(2 * bench.link.transfers() + 4 * 2 + 4 + 2);
        restore_to(&mut bench, &nand(), "").0.unwrap_err();
        assert_eq!(bench.erased(), [16]);
        bench.link.plug_in();
        let (result, _) = restore_to(&mut bench, &nand(), "--only 20");
        assert_eq!(result.unwrap(), End::NothingToDo);
        assert!(bench.restart().unwrap_err().is::<Unfinished>());

        let (result, _) = restore_to(&mut bench, &nand(), "");
        assert_eq!(result.unwrap(), End::Written { hp: true });
        assert!(bench.nand() == nand());
        assert_eq!(bench.erased(), [16, 17, 18, 26, 31, 12]);
        bench.restart().unwrap();
    }
}
