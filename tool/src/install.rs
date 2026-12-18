//! `prime install`: put a program into the NAND, so that the calculator starts
//! it by itself after RESET.
//!
//! The boot ROM's table (FCB, blocks 0-3) says where HP's boot program is and
//! how its pages are laid out. `install` reads it from the calculator, and the
//! boot ROM's list of bad blocks (DBBT) with it. Both stay as HP wrote them.
//! The program goes where HP's boot program starts (block 12), in the same page
//! format (see `nand.rs`), and takes only as many blocks as it needs. Before
//! anything is written, the page format is checked against HP's spare boot
//! program, which `install` never writes. HP's own data comes much later on the
//! NAND and is not touched.
//!
//! What `install` reads from the calculator is only checked and compared, and
//! never kept: each copy is deleted as soon as it is read. The way back is `prime restore` with a backup the user made
//! before: these are normal blocks, no U-Boot needed.
//!
//! 1. Build the program, or take the file.
//! 2. Start the helper Linux. Read the boot table, then the bad blocks, HP's
//!    spare boot program and the blocks the program goes to.
//! 3. Erase, write, read back and compare. With `--ask`, ask first.

use std::fs;
use std::path::Path;

use crate::Result;
use crate::flash;
use crate::format::{Block, FCB_BLOCKS, Geometry, block_list, compare_block, linux_bad};
use crate::nand::{self, Fcb, LINUX};
use crate::session::{IF_STUCK, RECOVERY_STEPS, Session, report_restart_into};
use crate::util::{ask, size};
use crate::uuu::{self, Script};

const USAGE: &str = "usage: prime install [EXAMPLE | FILE] [--ask]";

struct Options {
    program: Option<String>,
    /// Ask before writing. Without it, `install` just writes.
    ask: bool,
}

fn options(args: &[String]) -> Result<Options> {
    let mut program = None;
    let mut ask = false;
    for arg in args {
        match arg.as_str() {
            "--ask" => ask = true,
            // Not asking is the default now; still accepted from before.
            "--yes" => {}
            other if !other.starts_with('-') && program.is_none() => program = Some(other.into()),
            _ => return Err(USAGE.into()),
        }
    }
    Ok(Options { program, ask })
}

/// What the blocks hold where the program goes.
enum There {
    Hp,
    Other,
    Nothing,
}

/// What `install` found on the calculator, before it writes.
struct Plan {
    first: u32,
    raw: Vec<u8>,
    there: There,
    installed: bool,
}

pub fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    let imx_path = flash::image(options.program.as_deref())?;
    let name = program_name(&imx_path);
    let imx = fs::read(&imx_path).map_err(|e| format!("{}: {e}", imx_path.display()))?;
    let image = nand::firmware_image(&imx)?;

    println!(
        "\nInstall: {name} ({}) goes where HP's boot program starts; the boot\n\
         table on the calculator says where. HP's own data stays as it is.\n\
         The way back to the HP system is `prime restore` with a backup of this\n\
         calculator, made before. It writes without asking (--ask asks first).\n\n\
         {RECOVERY_STEPS}{}{IF_STUCK}",
        size(imx.len() as u64),
        uuu::sudo_note()
    );
    let session = Session::start()?;
    let plan = match plan(&session, &image) {
        Ok(plan) => plan,
        Err(e) => {
            session.finish();
            return Err(e);
        }
    };
    let count = (plan.raw.len() / session.geometry.raw_block()) as u32;
    let blocks: Vec<u32> = (plan.first..plan.first + count).collect();
    let blocks = format!("{} {}", blocks_word(count), block_list(&blocks));
    if plan.installed {
        println!("\n{name} is already installed, in {blocks}. Nothing to do.");
        session.finish();
        return Ok(());
    }
    match plan.there {
        There::Hp => println!(
            "Now in {blocks}: the start of HP's boot program. Only a backup made\n\
             before brings it back."
        ),
        There::Other => println!("Now in {blocks}: another program, not HP's."),
        There::Nothing => println!("Now in {blocks}: nothing the boot ROM could start."),
    }

    if options.ask {
        let answer = ask(&format!(
            "\nErase {blocks} and write {name} there? Type yes: "
        ))?;
        if answer != "yes" {
            println!("Nothing written.");
            session.finish();
            return Ok(());
        }
    }
    write(&session, plan.first, &plan.raw)?;
    println!("\nDone: {name} is in the flash, {blocks}, written and checked.");
    report_restart_into(&name);
    println!(
        "\nAfter RESET, the calculator starts {name} by itself.\n\
         Back to the HP system: get to recovery mode, then run `prime restore`\n\
         with your backup.\n\
         Recovery mode: hold Esc while pressing RESET, and keep holding it for\n\
         2 seconds, or use the tweezers."
    );
    Ok(())
}

/// Read the boot table, the bad blocks, HP's spare boot program and the blocks
/// where the program goes, and encode the program for them.
fn plan(session: &Session, image: &[u8]) -> Result<Plan> {
    let geometry = session.geometry;
    let per_block = geometry.pages_per_block();

    println!("\nReading the boot table ...");
    let [tables] = read(
        session,
        [("fcb", FCB_BLOCKS.start, FCB_BLOCKS.len() as u32)],
    )?;
    // Like the boot ROM: the first copy that reads.
    let mut fcb = Err("no copy".into());
    for copy in 0..FCB_BLOCKS.len() as u32 {
        fcb = Fcb::parse(&physical(&geometry, &tables, copy * per_block), &geometry);
        if fcb.is_ok() {
            break;
        }
    }
    let fcb = fcb.map_err(|e| format!("the boot table in blocks 0-3 can't be read: {e}"))?;

    let (first, raw) = nand::encode_firmware(&fcb, image, &geometry)?;
    let count = (raw.len() / geometry.raw_block()) as u32;
    let (dbbt_block, dbbt_page) = (fcb.dbbt_page / per_block, fcb.dbbt_page % per_block);
    if dbbt_page + 4 >= per_block {
        return Err("the boot table points to an unexpected place for the DBBT".into());
    }
    let (spare_page, spare_pages) = fcb.firmware[1];
    let (spare_block, spare_from) = (spare_page / per_block, spare_page % per_block);
    let spare_blocks = (spare_from + spare_pages).div_ceil(per_block);
    if spare_pages == 0 || (spare_block < first + count && first < spare_block + spare_blocks) {
        return Err(
            "the boot table names no spare boot program to check the page format\n\
                    against. Nothing was written."
                .into(),
        );
    }

    let blocks: Vec<u32> = (first..first + count).collect();
    println!(
        "Reading the bad-block list, HP's spare boot program and {} {} ...",
        blocks_word(count),
        block_list(&blocks)
    );
    let [dbbt, spare, now] = read(
        session,
        [
            ("dbbt", dbbt_block, 1),
            ("spare", spare_block, spare_blocks),
            ("now", first, count),
        ],
    )?;
    let bad = nand::dbbt_bad_blocks(
        &fcb.layout.decode(&physical(&geometry, &dbbt, dbbt_page)),
        &fcb.layout
            .decode(&physical(&geometry, &dbbt, dbbt_page + 4)),
    )?;
    check_format(
        &fcb,
        &geometry,
        &spare,
        spare_from..spare_from + spare_pages,
    )?;

    let kernel_bad = session.info.bad_blocks();
    let unusable: Vec<u32> = (first..first + count)
        .zip(now.chunks(geometry.raw_block()))
        .filter(|(block, data)| {
            bad.contains(block) || kernel_bad.contains(block) || linux_bad(&geometry, data)
        })
        .map(|(block, _)| block)
        .collect();
    if !unusable.is_empty() {
        return Err(format!(
            "blocks {} are bad, and the boot ROM would skip them. Not supported.\n\
             Nothing was written.",
            block_list(&unusable)
        )
        .into());
    }

    let page_size = geometry.page_size as usize;
    let there = match nand::boot_length(&fcb.layout.decode(&physical(&geometry, &now, 0))) {
        Some(length) if length.div_ceil(page_size) == fcb.firmware[0].1 as usize => There::Hp,
        Some(_) => There::Other,
        None => There::Nothing,
    };
    let installed = changed_blocks(&geometry, first, &now, &raw).is_empty();
    Ok(Plan {
        first,
        raw,
        there,
        installed,
    })
}

/// Copy blocks from the calculator, `(name, first, count)` for each range, in
/// one go.
fn read<const N: usize>(session: &Session, ranges: [(&str, u32, u32); N]) -> Result<[Vec<u8>; N]> {
    let parts = ranges.map(|(name, first, count)| session.range(name, first, count));
    let mut script = Script::new("Written by `prime install`: copy blocks to check them.");
    for part in parts.iter().flatten() {
        session.add_dump(&mut script, part);
    }
    uuu::run_script(&session.dir, &script)?;
    let mut data = [const { Vec::new() }; N];
    for (data, parts) in data.iter_mut().zip(&parts) {
        for part in parts {
            data.extend(session.take_part(part)?);
        }
    }
    Ok(data)
}

/// Page `page` of `data` (Linux's raw view), as it is on the chip.
fn physical(geometry: &Geometry, data: &[u8], page: u32) -> Vec<u8> {
    let raw_page = geometry.raw_page();
    LINUX.physical_from_raw(
        &data[page as usize * raw_page..][..raw_page],
        geometry.page_size as usize,
    )
}

/// HP's spare boot program, its `pages` in `data`, must come out of the page
/// format bit for bit, or nothing is written.
fn check_format(
    fcb: &Fcb,
    geometry: &Geometry,
    data: &[u8],
    pages: std::ops::Range<u32>,
) -> Result<()> {
    let (mut used, mut same) = (0, 0);
    for page in pages {
        let physical = physical(geometry, data, page);
        if physical.iter().all(|&b| b == 0xFF) {
            continue;
        }
        used += 1;
        let again = fcb
            .layout
            .encode(&fcb.layout.decode(&physical), geometry.raw_page());
        same += (again == physical) as u32;
    }
    if used == 0 || same * 10 < used * 9 {
        return Err(format!(
            "HP's spare boot program does not have the page format the boot table\n\
             describes ({same} of {used} pages match). Nothing was written."
        )
        .into());
    }
    println!(
        "Page format checked: {same} of {used} pages of HP's spare boot program come out bit for bit."
    );
    Ok(())
}

fn blocks_word(count: u32) -> &'static str {
    if count == 1 { "block" } else { "blocks" }
}

/// "hello" for `.../examples/hello.imx`.
fn program_name(imx: &Path) -> String {
    let name = imx.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".imx").unwrap_or(&name).to_owned()
}

/// The blocks, numbered from `first`, in which `a` and `b` differ.
fn changed_blocks(geometry: &Geometry, first: u32, a: &[u8], b: &[u8]) -> Vec<u32> {
    a.chunks(geometry.raw_block())
        .zip(b.chunks(geometry.raw_block()))
        .enumerate()
        .filter(|(_, (a, b))| !matches!(compare_block(geometry, a, b), Block::Same { .. }))
        .map(|(i, _)| first + i as u32)
        .collect()
}

/// Erase the blocks from `first` on, write `raw` there, read them back and
/// compare, then restart the calculator.
fn write(session: &Session, first: u32, raw: &[u8]) -> Result<()> {
    let geometry = session.geometry;
    let count = (raw.len() / geometry.raw_block()) as u32;
    let name = format!("install-{first:04}.bin");
    fs::write(session.dir.join(&name), raw)?;
    let mut script = Script::new(
        "Written by `prime install`: erase the blocks and write the program,\n\
         then copy them back to check them.",
    );
    script.send(&name, "/tmp/w.bin").command(&format!(
        "sh /tmp/write.sh {} {count} /tmp/w.bin",
        geometry.offset(first)
    ));
    let checks = session.range("check", first, count);
    for part in &checks {
        session.add_dump(&mut script, part);
    }
    script.restart();

    println!("\nWriting {count} {} ...", blocks_word(count));
    // Whether it worked is decided by reading back, not by uuu: an error from
    // the restart at the end must not count.
    let written = uuu::run_script(&session.dir, &script);
    let mut now = Vec::new();
    for part in &checks {
        match session.take_part(part) {
            Ok(data) => now.extend(data),
            Err(e) => {
                let e = match written {
                    Err(uuu) => format!("{uuu}\n({e})"),
                    Ok(()) => e.to_string(),
                };
                return Err(format!(
                    "{e}\nThe program may be written only in part. Run the same install again,\n\
                     or `prime restore` with your backup."
                )
                .into());
            }
        }
    }
    let wrong = changed_blocks(&geometry, first, &now, raw);
    if !wrong.is_empty() {
        return Err(format!(
            "these blocks did not read back as written: {}\n\
             Run the same install again, or `prime restore` with your backup.",
            block_list(&wrong)
        )
        .into());
    }
    Ok(())
}
