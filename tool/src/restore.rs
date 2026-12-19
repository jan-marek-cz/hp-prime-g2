//! `prime restore`: write a backup back, but only the blocks that changed.
//!
//! With the helper Linux, as follows; `rust.rs` does it with the Rust helper
//! (`--rust`).
//!
//! 1. Check the backup file (its SHA-256).
//! 2. Start the helper Linux and copy the NAND as it is now.
//! 3. Compare block by block. Show what differs and ask.
//! 4. Erase and write only those blocks, then read them back and compare.
//!
//! Linux won't erase blocks it treats as bad (marker byte not 0xFF). Blocks
//! 0-3 look bad to it because they hold the boot ROM's FCB: if one of them
//! differs, the calculator restarts once more and U-Boot erases them before
//! Linux starts (see `Session::start_scrubbing`); then they are written like
//! the others. Other bad blocks are never touched; if one differs, it is
//! reported.

mod rust;

use std::fs;
use std::path::PathBuf;

use crate::Result;
use crate::format::{
    Backup, Block, FCB_BLOCKS, Geometry, Header, block_list, compare_block, linux_bad,
    parse_block_list, plan_runs,
};
use crate::session::{IF_STUCK, RECOVERY_STEPS, RESTART_TIMEOUT, Session, report_restart};
use crate::util::{ask, mib};
use crate::uuu::{self, Mode, Script};

#[derive(Default)]
struct Options {
    file: PathBuf,
    dry_run: bool,
    yes: bool,
    other_calculator: bool,
    /// Blocks to write even if they are the same as in the backup.
    rewrite: Vec<u32>,
    /// With the Rust helper instead of the helper Linux.
    rust: bool,
    /// Only with `rust`: look at no other blocks than these.
    only: Option<Vec<u32>>,
    /// Only with `rust`: leave these blocks as they are.
    skip: Vec<u32>,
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
            "--rewrite" => options.rewrite = list()?,
            "--rust" => options.rust = true,
            "--only" => options.only = Some(list()?),
            "--skip" => options.skip = list()?,
            file if !file.starts_with('-') && options.file.as_os_str().is_empty() => {
                options.file = file.into()
            }
            _ => return Err(USAGE.into()),
        }
    }
    if options.file.as_os_str().is_empty() {
        return Err(USAGE.into());
    }
    if options.rust {
        options.check_rust()?;
    } else if options.only.is_some() || !options.skip.is_empty() {
        return Err("--only and --skip work only with the Rust helper: add --rust".into());
    }
    Ok(options)
}

impl Options {
    /// What the Rust helper's way does not do, and what makes no sense.
    fn check_rust(&self) -> Result<()> {
        let only = self.only.as_deref().unwrap_or_default();
        for (option, blocks) in [("--rewrite", &self.rewrite[..]), ("--only", only)] {
            if blocks.iter().any(|block| FCB_BLOCKS.contains(block)) {
                return Err(format!(
                    "{option}: blocks 0-3 hold the boot ROM's table, which the Rust helper\n\
                     does not write yet. `prime restore` without --rust does."
                )
                .into());
            }
        }
        let outside = |block: &&u32| self.only.is_some() && !only.contains(block);
        if let Some(block) = self.rewrite.iter().find(outside) {
            return Err(format!("--rewrite: block {block} is not in --only").into());
        }
        if let Some(block) = self.rewrite.iter().find(|block| self.skip.contains(block)) {
            return Err(format!("block {block} is both in --rewrite and in --skip").into());
        }
        Ok(())
    }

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

const USAGE: &str = "\
usage: prime restore FILE [--dry-run] [--yes] [--other-calculator]
         [--rewrite BLOCKS] [--rust [--only BLOCKS] [--skip BLOCKS]]";

/// Compare what the calculator has now (in `parts`) with the backup.
struct Comparison {
    changed: Vec<u32>,
    stuck: Vec<u32>,
    noisy_pages: u32,
}

/// `force`: blocks that count as changed even if they are the same.
fn compare(
    session: &Session,
    backup: &mut Backup,
    parts: &[crate::session::Part],
    force: &[u32],
) -> Result<Comparison> {
    let geometry = session.geometry;
    let mut result = Comparison {
        changed: Vec::new(),
        stuck: Vec::new(),
        noisy_pages: 0,
    };
    for part in parts {
        let now = session.take_part(part)?;
        let then = backup.blocks(part.first, part.count)?;
        let size = geometry.raw_block();
        for (i, (now, then)) in now.chunks(size).zip(then.chunks(size)).enumerate() {
            let block = part.first + i as u32;
            match compare_block(&geometry, now, then) {
                Block::Same { .. } if force.contains(&block) => {
                    if linux_bad(&geometry, now) {
                        result.stuck.push(block)
                    } else {
                        result.changed.push(block)
                    }
                }
                Block::Same { noisy_pages } => result.noisy_pages += noisy_pages,
                Block::Changed => result.changed.push(block),
                Block::Stuck => result.stuck.push(block),
            }
        }
    }
    Ok(result)
}

pub fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    if options.rust {
        return rust::run(&options);
    }
    let mut backup = open_backup(&options)?;
    let geometry: Geometry = backup.header.geometry;

    println!(
        "\nRestore: the calculator's NAND is compared with the backup, and only\n\
         the blocks that differ are written back. You are asked before anything\n\
         is written.\n\n{RECOVERY_STEPS}{}{IF_STUCK}",
        uuu::sudo_note()
    );
    let session = Session::start()?;
    check_calculator(&session, &backup.header, options.other_calculator)?;

    println!(
        "\nReading the NAND to compare ({}) ...",
        mib(geometry.raw_size())
    );
    let parts = session.parts("now");
    let mut script = Script::new("Written by `prime restore`: copy the NAND to compare it.");
    for part in &parts {
        session.add_dump(&mut script, part);
    }
    uuu::run_script(&session.dir, &script)?;
    let comparison = compare(&session, &mut backup, &parts, &options.rewrite)?;
    // Bad-looking blocks there hold the FCB: U-Boot can erase them.
    let (boot, stuck): (Vec<u32>, Vec<u32>) = comparison
        .stuck
        .iter()
        .partition(|block| FCB_BLOCKS.contains(block));

    if comparison.noisy_pages > 0 {
        println!(
            "\n{} pages differ in one or two bits only. That is normal for raw reads\n\
             and corrected by the firmware's ECC; they are left alone.",
            comparison.noisy_pages
        );
    }
    if !stuck.is_empty() {
        println!(
            "\nThese blocks differ but are marked bad, Linux will not erase them, so\n\
             they stay as they are: {}",
            block_list(&stuck)
        );
    }
    let mut changed = comparison.changed.clone();
    changed.extend(&boot);
    changed.sort_unstable();
    let changed = &changed;
    if changed.is_empty() {
        println!("\nNo block differs from the backup. Nothing to do.");
        session.finish();
        return Ok(());
    }
    let what = if options.rewrite.is_empty() {
        "differ from the backup"
    } else {
        "differ from the backup or are given with --rewrite"
    };
    println!(
        "\n{} blocks {what} ({} of data): {}",
        changed.len(),
        mib(geometry.offset(changed.len() as u32)),
        block_list(changed)
    );
    if !boot.is_empty() {
        println!(
            "Blocks {} hold the boot ROM's table (FCB). Linux treats them as bad and\n\
             won't erase them, so the calculator restarts once more, and U-Boot\n\
             erases them before the helper Linux starts.",
            block_list(&boot)
        );
    }
    if options.dry_run {
        println!("--dry-run: nothing written.");
        session.finish();
        return Ok(());
    }
    if !options.yes {
        let answer = ask(&format!(
            "\nErase these {} blocks and write the backup there? Type yes: ",
            changed.len()
        ))?;
        if answer != "yes" {
            println!("Nothing written.");
            session.finish();
            return Ok(());
        }
    }

    let session = if boot.is_empty() {
        session
    } else {
        start_scrubbing(session, &options, &boot)?
    };
    write(&session, &mut backup, changed)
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

const UNKNOWN_CALCULATOR: &str = "Note: can't tell whether the backup is from this calculator.";

/// [`compare_calculators`] for the helper Linux, which is left on an error.
fn check_calculator(session: &Session, header: &Header, other: bool) -> Result<()> {
    let compared = compare_calculators(&session.geometry, session.info.soc_uid(), header, other);
    match compared {
        Ok(Calculator::Unknown) => println!("{UNKNOWN_CALCULATOR}"),
        Ok(_) => {}
        Err(e) => {
            session.finish();
            return Err(e);
        }
    }
    Ok(())
}

/// Restart into recovery mode and start the helper again, U-Boot erasing
/// `boot` first. Nothing has been written when this fails.
fn start_scrubbing(session: Session, options: &Options, boot: &[u32]) -> Result<Session> {
    let geometry = session.geometry;
    println!("\nRestarting the calculator for U-Boot ...");
    if !session.restart() {
        let not_there = "The calculator did not come back in recovery mode. Nothing was written.";
        if options.yes {
            return Err(not_there.into());
        }
        println!(
            "\nThe calculator did not come back in recovery mode by itself. Put it into\n\
             recovery mode again: press RESET with the tweezers on the pads, or, with a\n\
             program from `prime install` in the flash, hold Esc while pressing RESET."
        );
        ask("Then press Enter: ")?;
        if !uuu::wait_for(Mode::Recovery, RESTART_TIMEOUT) {
            return Err(not_there.into());
        }
    }
    let session = Session::start_scrubbing(&geometry, boot)?;
    if session.geometry != geometry {
        session.finish();
        return Err("the NAND looks different after the restart. Nothing was written.".into());
    }
    Ok(session)
}

fn write(session: &Session, backup: &mut Backup, changed: &[u32]) -> Result<()> {
    let geometry = session.geometry;
    let mut erased = Vec::new();
    for &block in changed {
        if backup.blocks(block, 1)?.iter().all(|&b| b == 0xFF) {
            erased.push(block);
        }
    }
    let runs = plan_runs(changed, |block| erased.binary_search(&block).is_ok());

    let mut script = Script::new(
        "Written by `prime restore`: erase and write the blocks that differ,\n\
         then copy them back to check them.",
    );
    for run in &runs {
        let start = geometry.offset(run.first);
        if run.erase_only {
            script.command(&format!("sh /tmp/write.sh {start} {}", run.count));
        } else {
            let name = format!("write-{:04}.bin", run.first);
            fs::write(
                session.dir.join(&name),
                backup.blocks(run.first, run.count)?,
            )?;
            script.send(&name, "/tmp/w.bin").command(&format!(
                "sh /tmp/write.sh {start} {} /tmp/w.bin",
                run.count
            ));
        }
    }
    let mut checks = Vec::new();
    for run in &runs {
        for part in session.range("check", run.first, run.count) {
            session.add_dump(&mut script, &part);
            checks.push(part);
        }
    }
    script.restart();

    println!("\nWriting {} blocks ...", changed.len());
    // Whether the writing worked is decided by reading the blocks back, not by
    // uuu: an error from the restart at the end must not count.
    let written = uuu::run_script(&session.dir, &script);
    let result = match compare(session, backup, &checks, &[]) {
        Ok(result) => result,
        Err(e) => {
            let e = match written {
                Err(uuu) => format!("{uuu}\n({e})"),
                Ok(()) => e.to_string(),
            };
            return Err(format!(
                "{e}\nThe NAND may be partly restored. Run the same restore again: it\n\
                 continues with what still differs."
            )
            .into());
        }
    };
    let wrong: Vec<u32> = result
        .changed
        .iter()
        .chain(&result.stuck)
        .copied()
        .collect();
    if !wrong.is_empty() {
        return Err(format!(
            "these blocks did not read back like the backup: {}\n\
             Run the same restore again. If they stay wrong, the NAND is worn there.",
            block_list(&wrong)
        )
        .into());
    }
    println!(
        "\nDone: {} blocks written and checked. The NAND is as in the backup.",
        changed.len()
    );
    report_restart();
    Ok(())
}
