//! `prime backup`: copy the whole NAND into one file. Reads only.
//!
//! Two ways to the NAND, one file format: the helper Linux (`nanddump`,
//! copied in parts by uuu), or with `--rust` the Rust helper,
//! which streams the raw pages over USB. Both give the blocks in Linux's raw
//! view to [`assemble`], which writes the file.

use std::fs::{self, File};
use std::io::{self, IsTerminal, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::Result;
use crate::format::{Geometry, HEADER_SIZE, Header, linux_bad};
use crate::helper::DESCRIPTION;
use crate::rust_helper::{self, RustHelper, Transport};
use crate::session::{IF_STUCK, RECOVERY_STEPS, Session, report_restart};
use crate::util::{hex, mib, now};
use crate::uuu::{self, Script};

const USAGE: &str = "usage: prime backup [FILE] [--rust]";

/// Blocks per read command of the Rust helper: 64 blocks, 8.25 MiB.
const PER_COMMAND: u32 = 64;

pub fn run(args: &[String]) -> Result<()> {
    let (created, stamp) = now();
    let (file, rust) = parse_args(args, &stamp)?;
    if file.exists() {
        return Err(format!("{} already exists", file.display()).into());
    }
    if rust {
        with_rust_helper(&file, created)
    } else {
        with_helper_linux(&file, created)
    }
}

/// The file to write (by default named after `stamp`, the time), and whether
/// to use the Rust helper.
fn parse_args(args: &[String], stamp: &str) -> Result<(PathBuf, bool)> {
    let mut file = None;
    let mut rust = false;
    for arg in args {
        match arg.as_str() {
            "--rust" => rust = true,
            other if !other.starts_with('-') && file.is_none() => file = Some(PathBuf::from(other)),
            _ => return Err(USAGE.into()),
        }
    }
    let file = file.unwrap_or_else(|| PathBuf::from(format!("hp-prime-backup-{stamp}.bin")));
    Ok((file, rust))
}

fn with_helper_linux(file: &Path, created: String) -> Result<()> {
    println!(
        "Backup of the whole NAND flash to {}.\nNothing is written to the calculator.\n\n\
         {RECOVERY_STEPS}{}{IF_STUCK}",
        file.display(),
        uuu::sudo_note()
    );
    let session = Session::start()?;
    let geometry = session.geometry;
    println!(
        "\nThe NAND has {} blocks, {} with the OOB bytes. Copying it ...",
        geometry.blocks,
        mib(geometry.raw_size())
    );

    let parts = session.parts("part");
    let mut script =
        Script::new("Written by `prime backup`: copy the NAND to the computer, then restart.");
    for part in &parts {
        session.add_dump(&mut script, part);
    }
    script.restart();
    // Whether the copy is complete is decided by the parts and their SHA-256,
    // not by uuu: an error from the restart at the end must not cost the copy.
    let copied = uuu::run_script(&session.dir, &script);

    // The parts, checked, into one file. The header goes in last, so a file
    // that is cut short has none and can't be restored by mistake.
    let partial = partial_path(file);
    let mut notes = vec![("helper".to_owned(), DESCRIPTION.to_owned())];
    notes.extend(session.kernel_lines());
    let blocks = parts.iter().map(|part| session.take_part(part));
    let soc_uid = session.info.soc_uid().map(str::to_owned);
    let summary = match write_file(&partial, |out| {
        assemble(out, geometry, blocks, created, soc_uid, notes)
    }) {
        Ok(summary) => summary,
        Err(e) => {
            let _ = fs::remove_file(&partial);
            return Err(match copied {
                Err(uuu) => format!("{uuu}\n({e})").into(),
                Ok(()) => e,
            });
        }
    };
    fs::rename(&partial, file)?;
    if copied.is_err() {
        println!("\nuuu's error came from the restart at the end: the copy is complete.");
    }
    print_summary(file, &geometry, &summary)?;
    report_restart();
    Ok(())
}

fn with_rust_helper(file: &Path, created: String) -> Result<()> {
    println!(
        "Backup of the whole NAND flash to {}, with the Rust helper.\n\
         Nothing is written to the calculator.\n\n{RECOVERY_STEPS}{}{}",
        file.display(),
        uuu::sudo_note(),
        rust_helper::IF_STUCK
    );
    let mut helper = rust_helper::start()?;
    let geometry = helper.geometry;
    println!(
        "\nThe NAND has {} blocks, {} with the OOB bytes. Copying it ...",
        geometry.blocks,
        mib(geometry.raw_size())
    );
    // As above: the header goes in last.
    let partial = partial_path(file);
    let started = Instant::now();
    let summary = match write_file(&partial, |out| {
        copy(&mut helper, out, created, PER_COMMAND, true)
    }) {
        Ok(summary) => summary,
        Err(e) => {
            let _ = fs::remove_file(&partial);
            return Err(e);
        }
    };
    fs::rename(&partial, file)?;
    print_summary(file, &geometry, &summary)?;
    println!(
        "It took {}, {:.1} MB/s.",
        duration(started.elapsed()),
        rate(geometry.raw_size(), started.elapsed())
    );
    // The copy is complete; a failed restart only means pressing RESET.
    if let Err(e) = helper.restart() {
        println!("\nThe restart at the end did not work ({e}); the copy is complete.");
    }
    report_restart();
    Ok(())
}

/// `<file>.part`, where the backup is written until it is complete.
fn partial_path(file: &Path) -> PathBuf {
    PathBuf::from(format!("{}.part", file.display()))
}

fn print_summary(file: &Path, geometry: &Geometry, summary: &Summary) -> Result<()> {
    let Summary { bad, empty, sha256 } = summary;
    println!(
        "\nDone: {} ({}).\n\
         Blocks: {} in all, {bad} marked bad, {empty} empty.\n\
         SHA-256 of the NAND contents: {sha256}\n\
         Keep the file somewhere safe. `prime restore {}` writes it back.",
        file.display(),
        mib(fs::metadata(file)?.len()),
        geometry.blocks,
        file.display(),
    );
    Ok(())
}

/// Copy the whole NAND through the Rust helper into `out`, `per_command`
/// blocks per read command. `progress`: show it on the terminal.
pub fn copy<T: Transport>(
    helper: &mut RustHelper<T>,
    out: &mut (impl Write + Seek),
    created: String,
    per_command: u32,
    progress: bool,
) -> Result<Summary> {
    let geometry = helper.geometry;
    let soc_uid = helper.soc_uid();
    let notes = helper.notes();
    let mut meter = Progress::new(geometry, progress);
    let blocks = (0..geometry.blocks)
        .step_by(per_command as usize)
        .map(|first| {
            let count = per_command.min(geometry.blocks - first);
            let mut data = Vec::with_capacity(count as usize * geometry.raw_block());
            helper.read_blocks(first, count, |_, raw| {
                data.extend_from_slice(&raw);
                meter.block();
                Ok(())
            })?;
            Ok(data)
        });
    let summary = assemble(out, geometry, blocks, created, soc_uid, notes);
    meter.finish();
    summary
}

#[derive(Debug)]
pub struct Summary {
    pub bad: u32,
    pub empty: u32,
    pub sha256: String,
}

/// Write a backup into `out`: room for the header, then `blocks` (whole
/// blocks in Linux's raw view, from block 0 on, in order, several per item
/// if wanted), then the header. So a file that is cut short has no header and
/// can't be restored by mistake. `helper_notes` say what read the NAND.
fn assemble(
    out: &mut (impl Write + Seek),
    geometry: Geometry,
    blocks: impl Iterator<Item = Result<Vec<u8>>>,
    created: String,
    soc_uid: Option<String>,
    helper_notes: Vec<(String, String)>,
) -> Result<Summary> {
    out.write_all(&[0; HEADER_SIZE])?;
    let mut hasher = Sha256::new();
    let (mut bad, mut empty, mut size) = (0, 0, 0u64);
    for data in blocks {
        let data = data?;
        if !data.len().is_multiple_of(geometry.raw_block())
            || size + data.len() as u64 > geometry.raw_size()
        {
            return Err("internal: the copy does not come in whole blocks".into());
        }
        for block in data.chunks(geometry.raw_block()) {
            bad += linux_bad(&geometry, block) as u32;
            empty += block.iter().all(|&b| b == 0xFF) as u32;
        }
        hasher.update(&data);
        out.write_all(&data)?;
        size += data.len() as u64;
    }
    if size != geometry.raw_size() {
        return Err(format!(
            "the copy is incomplete: {size} of {} bytes",
            geometry.raw_size()
        )
        .into());
    }
    let sha256 = hex(&hasher.finalize());

    let mut notes = vec![(
        "made-by".to_owned(),
        format!("prime {}", env!("CARGO_PKG_VERSION")),
    )];
    notes.extend(helper_notes);
    let header = Header {
        geometry,
        created,
        soc_uid,
        sha256: sha256.clone(),
        notes,
    };
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&header.to_bytes())?;
    Ok(Summary { bad, empty, sha256 })
}

/// Create `path`, let `fill` write it, and make sure it is on the disk.
fn write_file(path: &Path, fill: impl FnOnce(&mut File) -> Result<Summary>) -> Result<Summary> {
    let mut out = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let summary = fill(&mut out)?;
    out.sync_all()?;
    Ok(summary)
}

/// "1234 of 4096 blocks, 12.3 MB/s", on one line that is written over on a
/// terminal, now and then on a line of its own in a log.
struct Progress {
    geometry: Geometry,
    show: bool,
    terminal: bool,
    done: u32,
    start: Instant,
    shown: Option<Instant>,
}

impl Progress {
    fn new(geometry: Geometry, show: bool) -> Progress {
        Progress {
            geometry,
            show,
            terminal: io::stdout().is_terminal(),
            done: 0,
            start: Instant::now(),
            shown: None,
        }
    }

    fn block(&mut self) {
        self.done += 1;
        let every = Duration::from_millis(if self.terminal { 250 } else { 10_000 });
        let due = self.shown.is_none_or(|t| t.elapsed() >= every);
        if self.show && (due || self.done == self.geometry.blocks) {
            let bytes = self.done as u64 * self.geometry.raw_block() as u64;
            let line = format!(
                "  {} of {} blocks, {:.1} MB/s",
                self.done,
                self.geometry.blocks,
                rate(bytes, self.start.elapsed())
            );
            if self.terminal {
                print!("\r{line} ");
                let _ = io::stdout().flush();
            } else {
                println!("{line}");
            }
            self.shown = Some(Instant::now());
        }
    }

    fn finish(&self) {
        if self.show && self.terminal && self.shown.is_some() {
            println!();
        }
    }
}

/// Megabytes (10^6 bytes) per second.
fn rate(bytes: u64, time: Duration) -> f64 {
    bytes as f64 / time.as_secs_f64().max(1e-3) / 1e6
}

/// "2 min 13 s"
fn duration(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read, SeekFrom};

    use prime_protocol::device::Finish;
    use prime_protocol::{Geometry as NandGeometry, Info, VERSION};

    use super::*;
    use crate::nand::LINUX;
    use crate::rust_helper::testing::calculator;
    use crate::rust_helper::{HELPER_BUILD, Origin};

    const BLOCK: usize = 64 * 2112;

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

    /// Data with good bad block markers (the first OOB byte of each page).
    fn good_block(seed: u32) -> Vec<u8> {
        let mut block = noise(BLOCK, seed);
        for page in 0..64 {
            block[page * 2112 + 2048] = 0xFF;
        }
        block
    }

    /// Blocks in Linux's raw view, like a backup's body: real ones from the
    /// user's backup next to the tool if there is one (as `nand.rs`'s
    /// `real_backup` test), else made up; and in either case an erased block
    /// and blocks with a 0x00 marker. Only kept in memory.
    fn fixture() -> Vec<u8> {
        let mut raw = Vec::new();
        match real_backup() {
            Some(mut file) => {
                eprintln!("blocks 0, 4, 12, 1215 and 3000 from the backup next to the tool");
                // The boot table (marker 0x00), the DBBT, the start of HP's
                // boot program, a factory-bad block, HP's data.
                for block in [0u64, 4, 12, 1215, 3000] {
                    let mut data = vec![0; BLOCK];
                    file.seek(SeekFrom::Start(4096 + block * BLOCK as u64))
                        .unwrap();
                    file.read_exact(&mut data).unwrap();
                    raw.extend(data);
                }
            }
            None => {
                eprintln!("no backup next to the tool: made-up blocks only");
                let mut fcb = good_block(1);
                fcb[2048] = 0;
                raw.extend(fcb);
                for seed in 2..6 {
                    raw.extend(good_block(seed));
                }
            }
        }
        raw.extend(vec![0xFF; BLOCK]);
        let mut bad = good_block(7);
        bad[2112 + 2048] = 0; // marked bad in its second page
        raw.extend(bad);
        raw.extend(good_block(8));
        raw
    }

    fn real_backup() -> Option<File> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let path = fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("hp-prime-backup-"))
            })
            .max()?;
        File::open(path).ok()
    }

    /// What the helper reports on a Prime G2.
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
            ocotp_cfg0: 0x89AB_CDEF,
            ocotp_cfg1: 0x0123_4567,
            build: HELPER_BUILD,
            ..Info::default()
        }
    }

    /// The whole way, without a calculator: the helper's command loop sends
    /// physical pages, the client checks and converts them, `assemble`
    /// writes the file. Its body must be the raw view the pages came from.
    #[test]
    fn backup_through_the_rust_helper() {
        let raw = fixture();
        let blocks = (raw.len() / BLOCK) as u32;
        let physical: Vec<u8> = raw
            .chunks(2112)
            .flat_map(|page| LINUX.physical_from_raw(page, 2048))
            .collect();
        let (link, thread) = calculator(info(), physical, None);
        let mut helper = RustHelper::connect(link, &Origin::Running).unwrap();
        // The NAND in memory is that short: copy only its blocks.
        helper.pretend_blocks(blocks);
        let mut out = Cursor::new(Vec::new());
        // 3 blocks per command: several commands, the last one shorter.
        let created = "2026-12-18 20:00 UTC".to_owned();
        let summary = copy(&mut helper, &mut out, created, 3, false).unwrap();
        helper.restart().unwrap();
        assert_eq!(thread.join().unwrap(), Finish::Restart);

        let file = out.into_inner();
        assert_eq!(file.len(), HEADER_SIZE + raw.len());
        assert!(file[HEADER_SIZE..] == raw[..], "the body differs");
        let header = Header::parse(&file[..HEADER_SIZE]).unwrap();
        assert_eq!(
            header.geometry,
            Geometry {
                page_size: 2048,
                oob_size: 64,
                block_size: 128 * 1024,
                blocks
            }
        );
        assert_eq!(header.soc_uid.as_deref(), Some("0123456789ABCDEF"));
        assert_eq!(header.created, "2026-12-18 20:00 UTC");
        assert_eq!(header.sha256, hex(&Sha256::digest(&raw)));
        assert_eq!(summary.sha256, header.sha256);
        let keys: Vec<&str> = header.notes.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["made-by", "helper", "nand-id", "nand-status"]);
        assert!(header.notes[1].1.contains("Rust"));
        assert_eq!(header.notes[2].1, "ad dc 90 95 56 00 00 00");

        let geometry = header.geometry;
        let marked: u32 = raw
            .chunks(BLOCK)
            .map(|b| linux_bad(&geometry, b) as u32)
            .sum();
        let empty = summary.empty;
        eprintln!("{blocks} blocks, {marked} marked bad, {empty} empty");
        assert!(marked >= 2, "a block with the 0x00 marker in each case");
        assert_eq!(summary.bad, marked);
        assert!(summary.empty >= 1);
    }

    #[test]
    fn arguments() {
        let parse = |args: &[&str]| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            parse_args(&args, "2026-12-18-2000")
        };
        let default = PathBuf::from("hp-prime-backup-2026-12-18-2000.bin");
        assert_eq!(parse(&[]).unwrap(), (default.clone(), false));
        assert_eq!(parse(&["--rust"]).unwrap(), (default, true));
        let named = PathBuf::from("a.bin");
        assert_eq!(parse(&["a.bin"]).unwrap(), (named.clone(), false));
        assert_eq!(parse(&["a.bin", "--rust"]).unwrap(), (named.clone(), true));
        assert_eq!(parse(&["--rust", "a.bin"]).unwrap(), (named, true));
        for wrong in [
            &["a.bin", "b.bin"][..],
            &["--fast"],
            &["-r"],
            &["a.bin", "--rust=1"],
        ] {
            let e = parse(wrong).unwrap_err().to_string();
            assert_eq!(e, USAGE, "{wrong:?}");
        }
    }

    /// The helper Linux's way: parts of several blocks, and the notes in the
    /// order they always had.
    #[test]
    fn assemble_parts() {
        let geometry = Geometry {
            page_size: 2048,
            oob_size: 64,
            block_size: 128 * 1024,
            blocks: 3,
        };
        let two = [good_block(1), good_block(2)].concat();
        let parts = vec![Ok(two), Ok(vec![0xFF; BLOCK])];
        let notes = vec![
            ("helper".to_owned(), DESCRIPTION.to_owned()),
            ("mtd-name".to_owned(), "gpmi-nand".to_owned()),
            ("kernel".to_owned(), "nand: device found".to_owned()),
        ];
        let mut out = Cursor::new(Vec::new());
        let summary = assemble(
            &mut out,
            geometry,
            parts.into_iter(),
            "2026-12-18 11:16 UTC".into(),
            Some("1523A9D263E0BE15".into()),
            notes,
        )
        .unwrap();
        assert_eq!((summary.bad, summary.empty), (0, 1));
        let file = out.into_inner();
        let text = String::from_utf8_lossy(&file[..HEADER_SIZE]);
        let text = text.trim_end_matches('\0');
        assert!(text.ends_with(&format!(
            "soc-uid: 1523A9D263E0BE15\ndata-offset: 4096\ndata-size: {}\n\
             data-sha256: {}\nmade-by: prime {}\nhelper: {DESCRIPTION}\n\
             mtd-name: gpmi-nand\nkernel: nand: device found\n\n",
            3 * BLOCK,
            summary.sha256,
            env!("CARGO_PKG_VERSION")
        )));

        // Too little, or not whole blocks: no backup.
        let error = |blocks: Vec<Result<Vec<u8>>>| {
            let mut out = Cursor::new(Vec::new());
            let result = assemble(
                &mut out,
                geometry,
                blocks.into_iter(),
                String::new(),
                None,
                vec![],
            );
            result.unwrap_err().to_string()
        };
        assert!(error(vec![Ok(good_block(1))]).contains("incomplete"));
        assert!(error(vec![Ok(vec![0xFF; 100])]).contains("whole blocks"));
        assert!(error(vec![Ok(good_block(1)), Err("lost".into())]).contains("lost"));
    }
}
