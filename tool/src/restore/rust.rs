//! `prime restore --rust`: the same as `restore.rs`, through the Rust
//! helper. What is different:
//!
//! - **Blocks 0-3**, the boot ROM's table (FCB), are not written yet
//!   (milestone 2d of `PLAN.md`). If they differ, nothing is written, unless
//!   `--skip` leaves them out: the helper Linux's way restores them.
//! - **Blocks that are never written** (rule 4): those marked bad on the
//!   calculator or in the backup, and those in the boot ROM's list of bad
//!   blocks (DBBT), the calculator's or the backup's.
//! - **The list of bad blocks itself**, blocks 4-7, stays as it is if it
//!   names blocks that the backup's list doesn't (rule 6), and with a backup
//!   from another calculator.
//! - `--only` writes some blocks only, `--skip` leaves some out. If that
//!   leaves a boot program in pieces, the restore says so before it asks
//!   ([`Starts`]).
//! - What was written has to read back bit for bit (`rust_write.rs`). Blocks
//!   that differ in a flipped bit or two only are left alone, as always;
//!   `--rewrite` writes them.
//! - After `--dry-run` the helper keeps running, for the restore itself.

use std::collections::BTreeSet;
use std::io::{self, Read, Seek, Write};
use std::ops::Range;

use super::{Calculator, Options, UNKNOWN_CALCULATOR, compare_calculators, open_backup};
use crate::Result;
use crate::format::{
    Backup, Block, FCB_BLOCKS, Geometry, block_list, compare_block, consecutive, linux_bad,
};
use crate::nand::{self, TABLE_BLOCKS, Tables};
use crate::rust_helper::{self, Advice, RustHelper, Transport};
use crate::rust_write::{self, Job};
use crate::util::{Meter, ask, mib, plural, wrapped};

/// Blocks per read command, as for a backup.
const PER_COMMAND: u32 = 64;

/// After `--dry-run`; [`RustHelper::leave`] comes after it.
const STILL_RUNS: &str = "\
The helper still runs on the calculator: the same command without --dry-run uses it, with no \
recovery mode before.";

pub fn run(options: &Options) -> Result<()> {
    rust_helper::check_build()?;
    let mut backup = open_backup(options)?;
    println!(
        "\nRestore, with the Rust helper: the calculator's NAND is compared with the\n\
         backup, and only the blocks that differ are written back. You are asked\n\
         before anything is written.\n\
         This prime may write: {}",
        rust_helper::installed()
    );
    let mut helper = rust_write::start(Job::Restore)?;
    let confirm = |question: &str| Ok(options.yes || ask(question)? == "yes");
    let end = restore(
        &mut helper,
        &mut backup,
        options,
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

    let nothing_written = |e| rust_write::nothing_written(Job::Restore, e);
    let mut data = Vec::new();
    helper
        .read_blocks(0, TABLE_BLOCKS, |_, raw| {
            data.extend(raw);
            Ok(())
        })
        .map_err(nothing_written)?;
    let now = Tables::read(&geometry, &data)
        .map_err(|e| linux_way(&format!("the calculator's tables for the boot ROM: {e}.")))?;
    let data = backup.blocks(0, TABLE_BLOCKS).map_err(nothing_written)?;
    let then = Tables::read(&geometry, &data)
        .map_err(|e| linux_way(&format!("the backup's tables for the boot ROM: {e}.")))?;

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
    let boot_block = now.fcb.firmware_blocks(0, &geometry).start;
    let found = compare(helper, backup, &blocks, boot_block, &mut meter);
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

    if let Some(blocks) = &plan.boot_table {
        return Err(linux_way(&format!(
            "blocks {} differ from the backup. They hold the boot ROM's table, and the Rust \
             helper does not write them yet, so nothing else is written either. --skip {} leaves \
             them as they are and goes on.",
            block_list(blocks),
            block_list(blocks).replace(' ', "")
        )));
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

/// Like [`refused`], for what only the helper Linux's way can do.
fn linux_way(text: &str) -> Box<dyn std::error::Error> {
    Advice(wrapped(&format!(
        "{text}\nNothing was written in this run.\nTo restore with the helper Linux: press RESET, \
         get to recovery mode again (with the tweezers, if Esc does not work), and run `prime \
         restore` without --rust (and without --only and --skip)."
    )))
    .into()
}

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
    /// The first page of the boot program on the calculator, as it is on
    /// the chip, if its block was compared.
    boot_page: Option<Vec<u8>>,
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

/// Compare `blocks` on the calculator with the backup. Each is dropped as
/// soon as it is compared, but for the first page of `boot_block`, where the
/// boot program starts.
fn compare<T: Transport, F: Read + Seek>(
    helper: &mut RustHelper<T>,
    backup: &mut Backup<F>,
    blocks: &[u32],
    boot_block: u32,
    meter: &mut Meter,
) -> Result<Found> {
    let geometry = helper.geometry;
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
                Block::Changed | Block::Stuck => found.differ.push(block),
            }
            if !FCB_BLOCKS.contains(&block) {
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
    left: Vec<(&'static str, Vec<u32>)>,
    /// Blocks of the boot table that differ: then nothing is written.
    boot_table: Option<Vec<u32>>,
    starts: Starts,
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
        let mut boot_table = Vec::new();
        for block in wanted {
            let (is, was) = (
                found.marked_now.contains(&block),
                found.marked_then.contains(&block),
            );
            let why = if options.skip.contains(&block) {
                SKIPPED
            } else if FCB_BLOCKS.contains(&block) {
                boot_table.push(block);
                continue;
            } else if is && was {
                MARKED
            } else if is {
                MARKED_SINCE
            } else if was && other {
                MARKED_THEN
            } else if was {
                MARK_LOST
            } else if now.bad.contains(&block) || then.bad.contains(&block) {
                LISTED
            } else if (FCB_BLOCKS.end..TABLE_BLOCKS).contains(&block) && other {
                LIST_OF_THE_OTHER
            } else if (FCB_BLOCKS.end..TABLE_BLOCKS).contains(&block) && !grown.is_empty() {
                LIST_GROWN
            } else {
                plan.write.push(block);
                continue;
            };
            match plan.left.iter_mut().find(|(reason, _)| *reason == why) {
                Some((_, blocks)) => blocks.push(block),
                None => plan.left.push((why, vec![block])),
            }
        }
        if !boot_table.is_empty() {
            plan.boot_table = Some(boot_table);
            plan.write.clear();
        }

        let place = then.fcb.firmware_blocks(0, geometry);
        plan.starts = plan.starts(options, found, programs, &place);
        // HP's program needs all its blocks: the one where it starts comes
        // last, so that a small program that is there now starts until then,
        // and with it Esc at the start leads to recovery mode. A small
        // program needs only its first block or two, which are soon written
        // if they come first.
        if programs.hp {
            rust_write::put_last(&mut plan.write, place.start);
        }
        plan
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
        for (why, blocks) in &self.left {
            line(format!("\nNot written: {}, {why}.", block_list(blocks)));
        }
        match self.starts {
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
        text
    }
}

fn sorted(mut blocks: Vec<u32>) -> Vec<u32> {
    blocks.sort_unstable();
    blocks
}

#[cfg(test)]
mod tests {
    use std::ops::RangeInclusive;

    use super::super::options;
    use super::*;
    use crate::nand::testing::{
        BAD, CHIP_ID, FIRMWARE, G, backup, bad_block_list, boot_table_block, chip, data_block,
        get_block, installed, nand, program, set_block,
    };
    use crate::rust_helper::Unfinished;
    use crate::rust_write::testing::{Bench, printed};
    use crate::util::testing::{args, flat, narrow};

    const COMMAND: &str = "restore x.bin --rust";

    /// `prime restore x.bin --rust` with `more` options, where x.bin holds
    /// `then`. The answer to the question is yes.
    fn restore_to(bench: &mut Bench, then: &[u8], more: &str) -> (Result<End>, String) {
        restore_asking(bench, then, more, |_| Ok(true))
    }

    fn restore_asking(
        bench: &mut Bench,
        then: &[u8],
        more: &str,
        confirm: impl FnOnce(&str) -> Result<bool>,
    ) -> (Result<End>, String) {
        let options = options(&args(&format!("x.bin --rust {more}"))).unwrap();
        bench.run(Job::Restore, |helper, out| {
            restore(helper, &mut backup(then), &options, confirm, false, out)
        })
    }

    /// The error of a restore that writes nothing, on one line.
    fn refusal(now: &[u8], then: &[u8], more: &str) -> String {
        let mut bench = Bench::new(chip(now));
        let (result, _) = restore_to(&mut bench, then, more);
        let e = result.unwrap_err();
        assert_eq!(bench.erased(), []);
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
        let options = parse("a.bin --rust --only 12-14,20 --skip 20 --rewrite 13").unwrap();
        assert!(options.rust);
        assert_eq!(options.only, Some(vec![12, 13, 14, 20]));
        assert_eq!((options.skip, options.rewrite), (vec![20], vec![13]));
        assert!(parse("a.bin --rust --skip 0-3").is_ok());
        assert!(parse("a.bin --rewrite 0-3").is_ok());
        for (wrong, why) in [
            ("--rust", "usage"),
            ("a.bin --rust --only", "usage"),
            ("a.bin --only 12", "add --rust"),
            ("a.bin --skip 12", "add --rust"),
            ("a.bin --rust --rewrite 3", "--rewrite: blocks 0-3 hold"),
            ("a.bin --rust --only 2-12", "--only: blocks 0-3 hold"),
            (
                "a.bin --rust --only 12 --rewrite 12,14",
                "block 14 is not in",
            ),
            ("a.bin --rust --skip 12 --rewrite 12", "block 12 is both in"),
            ("a.bin --rust --only x", "not a block number"),
        ] {
            let e = parse(wrong).err().unwrap().to_string();
            assert!(e.contains(why), "{wrong}: {e}");
            narrow(&format!("Error: {e}"));
        }
        for option in ["--only", "--skip", "--rewrite"] {
            let options = parse(&format!("a.bin --rust {option} 31-32")).unwrap();
            let e = options.check_blocks(&G).unwrap_err().to_string();
            assert_eq!(e, format!("{option}: the NAND has blocks 0 to 31"));
            let options = parse(&format!("a.bin --rust {option} 31")).unwrap();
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
            let options = options(&args(&format!("x.bin --rust {more}"))).unwrap();
            let mut now = changed();
            // Its own list of bad blocks.
            for n in 4..8 {
                set_block(&mut now, n, &bad_block_list(&[]));
            }
            let mut bench = Bench::new(chip(&now));
            let (result, out) = bench.run(Job::Restore, |helper, out| {
                restore(helper, backup, &options, |_| Ok(true), false, out)
            });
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

    /// Blocks 0-3 differ: nothing is written, unless they are skipped.
    #[test]
    fn boot_table() {
        let mut now = changed();
        for n in [0, 2, 3] {
            set_block(&mut now, n, &boot_table_block([(768, 190), FIRMWARE[1]]));
        }
        let text = refusal(&now, &nand(), "");
        assert_eq!(
            text,
            "Error: blocks 0, 2-3 differ from the backup. They hold the boot ROM's table, and the \
             Rust helper does not write them yet, so nothing else is written either. --skip \
             0,2-3 leaves them as they are and goes on. Nothing was written in this run. To \
             restore with the helper Linux: press RESET, get to recovery mode again (with the \
             tweezers, if Esc does not work), and run `prime restore` without --rust (and without \
             --only and --skip)."
        );
        assert!(refusal(&now, &nand(), "--dry-run") == text);
        assert!(refusal(&now, &nand(), "--skip 0-2").contains("Error: blocks 3 differ"));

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
        let mut target = nand();
        for n in [0, 2, 3] {
            set_block(&mut target, n, get_block(&now, n));
        }
        assert!(bench.nand() == target);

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
    }

    /// Tables that don't read, here or in the backup.
    #[test]
    fn no_tables() {
        let erase = |blocks: RangeInclusive<u32>| {
            let mut raw = nand();
            for n in blocks {
                set_block(&mut raw, n, &data_block(0, 0));
            }
            raw
        };
        let text = refusal(&erase(0..=3), &nand(), "");
        assert!(
            text.starts_with(
                "Error: the calculator's tables for the boot ROM: the boot table in blocks 0-3 \
                 can't be read: block 0 holds no boot table (FCB) of the known kind. Nothing was \
                 written in this run. To restore with the helper Linux: press RESET,"
            ),
            "{text}"
        );
        let text = refusal(&nand(), &erase(4..=7), "");
        assert!(
            text.starts_with("Error: the backup's tables for the boot ROM: no list of bad blocks"),
            "{text}"
        );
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
             To write: 12, 16, 31 (3 blocks, different from the backup)."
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
                 again, the Rust helper can't read this NAND. To go on with the helper Linux: get \
                 to recovery mode again (with the tweezers, if Esc does not work), then `prime \
                 restore` without --rust (and without --only and --skip)."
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
