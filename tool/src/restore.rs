//! `prime restore`: write a backup back, but only the blocks that changed.
//!
//! 1. Check the backup file (its SHA-256).
//! 2. Start the helper Linux and copy the NAND as it is now.
//! 3. Compare block by block. Show what differs and ask.
//! 4. Erase and write only those blocks, then read them back and compare.
//!
//! Blocks that Linux treats as bad (marker byte not 0xFF) are never touched;
//! if one of them differs, it is reported.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::Result;
use crate::format::{Block, Geometry, HEADER_SIZE, Header, block_list, compare_block, plan_runs};
use crate::session::{IF_STUCK, RECOVERY_STEPS, Session, report_restart};
use crate::util::{ask, hex, mib};
use crate::uuu::{self, Script};

struct Options {
    file: PathBuf,
    dry_run: bool,
    yes: bool,
    other_calculator: bool,
}

fn options(args: &[String]) -> Result<Options> {
    let mut options = Options {
        file: PathBuf::new(),
        dry_run: false,
        yes: false,
        other_calculator: false,
    };
    for arg in args {
        match arg.as_str() {
            "--dry-run" => options.dry_run = true,
            "--yes" => options.yes = true,
            "--other-calculator" => options.other_calculator = true,
            file if !file.starts_with('-') && options.file.as_os_str().is_empty() => {
                options.file = file.into()
            }
            _ => return Err(USAGE.into()),
        }
    }
    if options.file.as_os_str().is_empty() {
        return Err(USAGE.into());
    }
    Ok(options)
}

const USAGE: &str = "usage: prime restore FILE [--dry-run] [--yes] [--other-calculator]";

/// The backup file: header and access to its blocks.
struct Backup {
    file: File,
    header: Header,
}

impl Backup {
    fn open(path: &Path) -> Result<Backup> {
        let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut bytes = vec![0; HEADER_SIZE];
        file.read_exact(&mut bytes)
            .map_err(|_| format!("{} is not a backup file", path.display()))?;
        let header = Header::parse(&bytes)?;
        let expected = (HEADER_SIZE as u64) + header.geometry.raw_size();
        if file.metadata()?.len() != expected {
            return Err(format!("{} is incomplete or too long", path.display()).into());
        }
        Ok(Backup { file, header })
    }

    fn check(&mut self) -> Result<()> {
        self.file.seek(SeekFrom::Start(HEADER_SIZE as u64))?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 1 << 20];
        loop {
            let n = self.file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            hasher.update(&buffer[..n]);
        }
        if hex(&hasher.finalize()) == self.header.sha256 {
            Ok(())
        } else {
            Err("the backup file is damaged: its SHA-256 does not match".into())
        }
    }

    /// `count` blocks from `first`.
    fn blocks(&mut self, first: u32, count: u32) -> Result<Vec<u8>> {
        let geometry = self.header.geometry;
        let mut data = vec![0; geometry.raw_block() * count as usize];
        self.file.seek(SeekFrom::Start(
            HEADER_SIZE as u64 + geometry.raw_block() as u64 * first as u64,
        ))?;
        self.file.read_exact(&mut data)?;
        Ok(data)
    }
}

/// Compare what the calculator has now (in `parts`) with the backup.
struct Comparison {
    changed: Vec<u32>,
    stuck: Vec<u32>,
    noisy_pages: u32,
}

fn compare(
    session: &Session,
    backup: &mut Backup,
    parts: &[crate::session::Part],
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
    let mut backup = Backup::open(&options.file)?;
    let geometry: Geometry = backup.header.geometry;
    println!(
        "Checking {} (made {}) ...",
        options.file.display(),
        backup.header.created
    );
    backup.check()?;

    println!(
        "\nRestore: the calculator's NAND is compared with the backup, and only\n\
         the blocks that differ are written back. You are asked before anything\n\
         is written.\n\n{RECOVERY_STEPS}{}{IF_STUCK}",
        uuu::sudo_note()
    );
    let session = Session::start()?;
    if session.geometry != geometry {
        session.finish();
        return Err(format!(
            "this calculator's NAND ({:?}) is not the one in the backup ({geometry:?})",
            session.geometry
        )
        .into());
    }
    match (session.info.soc_uid(), backup.header.soc_uid.as_deref()) {
        (Some(now), Some(then)) if now != then && !options.other_calculator => {
            session.finish();
            return Err(format!(
                "the backup was made on another calculator (chip ID {then}, this one is {now}).\n\
                 Restoring it here also copies that calculator's data. If you really want\n\
                 that, add --other-calculator."
            )
            .into());
        }
        (None, _) | (_, None) => {
            println!("Note: can't tell whether the backup is from this calculator.")
        }
        _ => {}
    }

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
    let comparison = compare(&session, &mut backup, &parts)?;

    if comparison.noisy_pages > 0 {
        println!(
            "\n{} pages differ in one or two bits only. That is normal for raw reads\n\
             and corrected by the firmware's ECC; they are left alone.",
            comparison.noisy_pages
        );
    }
    if !comparison.stuck.is_empty() {
        println!(
            "\nThese blocks differ but are marked bad, Linux will not erase them, so\n\
             they stay as they are: {}",
            block_list(&comparison.stuck)
        );
    }
    let changed = &comparison.changed;
    if changed.is_empty() {
        println!("\nNo block differs from the backup. Nothing to do.");
        session.finish();
        return Ok(());
    }
    println!(
        "\n{} blocks differ from the backup ({} of data): {}",
        changed.len(),
        mib(geometry.offset(changed.len() as u32)),
        block_list(changed)
    );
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

    write(&session, &mut backup, changed)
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
    let result = match compare(session, backup, &checks) {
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
