//! The helper Linux running on the calculator, and copying the NAND with it.

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use crate::format::{Geometry, Info, MAX_RUN};
use crate::helper::{self, Helper};
use sha2::{Digest, Sha256};

use crate::Result;
use crate::util::hex;
use crate::uuu::{self, Mode, Script};

pub struct Session {
    /// Where uuu runs and puts the files it copies from the calculator.
    pub dir: PathBuf,
    pub info: Info,
    pub geometry: Geometry,
}

/// Part of the NAND that is copied in one go: at most `MAX_RUN` blocks,
/// 32 MiB of data, so that it fits into the helper Linux's RAM.
#[derive(Clone, Debug)]
pub struct Part {
    pub first: u32,
    pub count: u32,
    pub name: String,
}

impl Session {
    /// Start the helper Linux from RAM and look at the NAND. The calculator has
    /// to be in recovery mode, or still run the helper Linux from a run that
    /// stopped half way: then that is used.
    pub fn start() -> Result<Session> {
        let helper = Helper::get()?;
        let dir = helper::work_dir()?;
        let mut script = Script::new(
            "Written by `prime`: start the helper Linux from RAM and look at the NAND.\n\
             Nothing is written to the NAND.",
        );
        if uuu::connected().contains(&Mode::Helper) {
            println!("\nThe helper Linux already runs on the calculator, using it ...");
        } else {
            println!("\nStarting the helper Linux on the calculator ...");
            script.start_helper(&helper);
        }
        uuu::send_device_scripts(&dir, &mut script)?;
        script
            .command("sh /tmp/check.sh")
            .fetch("/tmp/info.txt", "info.txt");
        uuu::run_script(&dir, &script)?;

        let info = Info::parse(&fs::read_to_string(dir.join("info.txt"))?);
        let geometry = info.geometry()?;
        Ok(Session {
            dir,
            info,
            geometry,
        })
    }

    /// The whole NAND, cut into parts.
    pub fn parts(&self, prefix: &str) -> Vec<Part> {
        self.range(prefix, 0, self.geometry.blocks)
    }

    /// `count` blocks from `first`, cut into parts.
    pub fn range(&self, prefix: &str, first: u32, count: u32) -> Vec<Part> {
        (first..first + count)
            .step_by(MAX_RUN as usize)
            .map(|start| Part {
                first: start,
                count: MAX_RUN.min(first + count - start),
                name: format!("{prefix}-{start:04}"),
            })
            .collect()
    }

    /// Add the lines that copy a part to the computer, as `<name>.bin`.
    pub fn add_dump(&self, script: &mut Script, part: &Part) {
        let start = self.geometry.offset(part.first);
        let length = self.geometry.offset(part.count);
        script
            .command(&format!("sh /tmp/dump.sh {start} {length}"))
            .fetch("/tmp/part.bin", &format!("{}.bin", part.name))
            .fetch("/tmp/part.sha256", &format!("{}.sha256", part.name));
    }

    /// A copied part, checked against the SHA-256 the calculator computed.
    /// The files are deleted.
    pub fn take_part(&self, part: &Part) -> Result<Vec<u8>> {
        let bin = self.dir.join(format!("{}.bin", part.name));
        let sum = self.dir.join(format!("{}.sha256", part.name));
        let expected = fs::read_to_string(&sum)
            .map_err(|e| format!("{}: {e}", sum.display()))?
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_owned();
        let data = fs::read(&bin).map_err(|e| format!("{}: {e}", bin.display()))?;
        if data.len() != part.count as usize * self.geometry.raw_block() {
            return Err(
                format!("{} has the wrong size: {} bytes", bin.display(), data.len()).into(),
            );
        }
        if hex(&Sha256::digest(&data)) != expected {
            return Err(format!(
                "blocks {} to {} were damaged on the way to the computer",
                part.first,
                part.first + part.count - 1
            )
            .into());
        }
        fs::remove_file(&bin)?;
        fs::remove_file(&sum)?;
        Ok(data)
    }

    /// Restart the calculator into recovery mode and leave the helper Linux.
    /// Whatever happens is reported, not returned: the work is done by then.
    pub fn finish(&self) {
        let mut script = Script::new("Written by `prime`: restart the calculator.");
        script.restart();
        // Even when uuu reports an error, the restart may have happened.
        let _ = uuu::run_script(&self.dir, &script);
        report_restart();
    }

    /// Kernel messages about the NAND, for the backup header.
    pub fn kernel_lines(&self) -> Vec<(String, String)> {
        let mut notes = vec![(
            "mtd-name".to_owned(),
            self.info.get("mtd-name").unwrap_or_default().to_owned(),
        )];
        for line in self.info.all("kernel") {
            notes.push(("kernel".to_owned(), line.clone()));
        }
        notes
    }
}

pub const RECOVERY_STEPS: &str = "\
The calculator has to be in recovery mode (black screen):
  - in a program started with `prime flash` or `cargo run`, press Esc, or
  - press RESET with the tweezers on the pads, see README.md.
";

/// After a restart was sent: say what the calculator does now. Looks for
/// recovery mode, which shows up on USB within a few seconds.
pub fn report_restart() {
    if uuu::wait_for(Mode::Recovery, Duration::from_secs(20)) {
        println!("\n{AFTER}");
    } else {
        println!("\n{NOT_RESTARTED}");
    }
}

const AFTER: &str = "\
The calculator restarted into recovery mode. Press RESET on its back for
the HP firmware, or start a program with `prime flash`.";

const NOT_RESTARTED: &str = "\
The calculator did not come back in recovery mode. The helper Linux may
still run on it: `prime backup` and `prime restore` use it as it is.
Press RESET on its back for the HP firmware.";

pub const IF_STUCK: &str = "\
If uuu waits for the calculator, check the USB cable and recovery mode.
If macOS says a disk is not readable, click Ignore: the helper Linux shows
a small empty disk.";
