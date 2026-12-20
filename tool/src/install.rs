//! `prime install`: put a program into the NAND, so that the calculator starts
//! it by itself after RESET. And `prime esc`: add the Esc check to HP's boot
//! program that is there.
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
//! With a backup instead of a program, HP's own boot program from that backup
//! goes there, in all of its blocks, as they are in the backup, but with the
//! Esc check (`esc.rs`). `prime esc` does the same with the boot program that
//! is on the calculator.
//!
//! What `install` reads from the calculator is only checked and compared.
//! `prime esc` writes the block that it read again, with the check in it.
//! Nothing read is saved on the computer: the way back is `prime restore` with
//! a backup the user made before.
//!
//! 1. Build the program, or take the file, or HP's program from the backup.
//! 2. Start the helper. Read the boot table and the list of bad blocks, then
//!    HP's spare boot program and the blocks the program goes to ([`plan`]).
//! 3. Erase, write, read back and compare (`rust_write.rs`). With `--ask`,
//!    ask first.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use crate::Result;
use crate::esc::{self, FromBackup, HpProgram, NotHps};
use crate::flash;
use crate::format::{Geometry, block_list, linux_bad};
use crate::nand::{self, Fcb, TABLE_BLOCKS, Tables};
use crate::rust_helper::{self, Advice, RustHelper, Transport};
use crate::rust_write::{self, Job, nothing_written};
use crate::util::{ask, size, wrapped};

const USAGE: &str = "usage: prime install [EXAMPLE | FILE | BACKUP] [--ask]";
const ESC_USAGE: &str = "usage: prime esc [--ask]";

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

/// What goes into the flash.
enum Program {
    /// A program made for the calculator: its name, and its image from
    /// [`nand::firmware_image`].
    Image(String, Vec<u8>),
    /// HP's boot program from a backup, with the Esc check.
    FromBackup(Box<FromBackup>),
    /// HP's boot program that is in the flash, with the Esc check added.
    InFlash,
}

impl Program {
    /// What is in the flash afterwards.
    fn name(&self) -> &str {
        match self {
            Program::Image(name, _) => name,
            Program::FromBackup(_) | Program::InFlash => "the HP system with the Esc check",
        }
    }

    /// What starts then.
    fn starts(&self) -> &str {
        match self {
            Program::Image(name, _) => name,
            Program::FromBackup(_) | Program::InFlash => "the HP system",
        }
    }

    /// What the user needs to know once it is written.
    fn afterwards(&self) -> String {
        match self {
            Program::Image(name, _) => format!(
                "After RESET, the calculator starts {name} by itself.\n\
                 Back to the HP system: get to recovery mode, then run `prime install`\n\
                 with your backup. The HP system then has the Esc check too. Or run\n\
                 `prime restore` with it, for all as it was.\n\
                 Recovery mode: hold Esc while pressing RESET, and keep holding it for\n\
                 2 seconds, or use the tweezers."
            ),
            Program::FromBackup(_) | Program::InFlash => "\
Recovery mode from now on: hold Esc, press RESET, and keep holding Esc until
the green LED lights up. That takes a few seconds, as HP's program is loaded
first. The tweezers are not needed any more.
An update of HP's firmware removes the Esc check: run `prime esc` after it."
                .to_owned(),
        }
    }
}

/// What the blocks hold where the program goes.
enum There {
    Hp,
    Other,
    Nothing,
}

/// What `install` found on the calculator, before it writes.
struct Plan {
    /// The first block the program goes to.
    first: u32,
    /// The blocks with the program, in Linux's raw view.
    raw: Vec<u8>,
    /// The same blocks as they are now.
    now: Vec<u8>,
    there: There,
    /// HP's program, in a version that `prime` does not know.
    unknown: bool,
}

impl Plan {
    /// "block 12", "blocks 12-13": where the program goes.
    fn blocks(&self, geometry: &Geometry) -> String {
        let count = (self.raw.len() / geometry.raw_block()) as u32;
        let blocks: Vec<u32> = (self.first..self.first + count).collect();
        format!("{} {}", blocks_word(count), block_list(&blocks))
    }

    /// What is there now, in words.
    fn now_there(&self, program: &Program, geometry: &Geometry) -> String {
        let blocks = self.blocks(geometry);
        match self.there {
            There::Hp if !matches!(program, Program::Image(..)) => {
                format!("Now in {blocks}: HP's boot program.")
            }
            There::Hp => format!(
                "Now in {blocks}: the start of HP's boot program. Only a backup made\n\
                 before brings it back."
            ),
            There::Other => format!("Now in {blocks}: another program, not HP's."),
            There::Nothing => format!("Now in {blocks}: nothing the boot ROM could start."),
        }
    }
}

/// Something on the calculator, or about the program, that rules the install
/// out. The same command would find it again.
#[derive(Debug)]
struct Finding(String);

impl std::fmt::Display for Finding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Finding {}

/// Any error as a [`Finding`].
fn finding(e: impl std::fmt::Display) -> Finding {
    Finding(e.to_string())
}

pub fn run(args: &[String]) -> Result<()> {
    let options = options(args)?;
    // Before the program is built: that takes a while.
    rust_helper::check_build()?;
    if let Some(mut backup) = esc::backup(options.program.as_deref())? {
        let program = FromBackup::read(&mut backup)?;
        let what = "\
Install: HP's boot program from this backup goes into the flash, with the Esc
check: Esc held while the calculator starts then leads to recovery mode. All
else on the calculator stays as it is, HP's data and yours.";
        return put(&Program::FromBackup(Box::new(program)), what, options.ask);
    }
    let imx_path = flash::image(options.program.as_deref())?;
    let name = program_name(&imx_path);
    let imx = fs::read(&imx_path).map_err(|e| format!("{}: {e}", imx_path.display()))?;
    let image = nand::firmware_image(&imx)?;
    let what = format!(
        "Install: {name} ({}) goes where HP's boot program starts; the boot\n\
         table on the calculator says where. HP's own data stays as it is.\n\
         The way back to the HP system is a backup of this calculator, made before.",
        size(imx.len() as u64)
    );
    put(&Program::Image(name, image), &what, options.ask)
}

/// `prime esc`.
pub fn run_esc(args: &[String]) -> Result<()> {
    let ask = match args {
        [] => false,
        [arg] if arg == "--ask" => true,
        _ => return Err(ESC_USAGE.into()),
    };
    rust_helper::check_build()?;
    let what = "\
Esc check: HP's boot program on the calculator gets a small addition. Then Esc
held while the calculator starts leads to recovery mode, without tweezers. One
block changes, HP's data and yours stay as they are. Should the power fail while
it is written, only a backup made before brings HP's program back.";
    put(&Program::InFlash, what, ask)
}

/// Put `program` into the flash, and restart the calculator. `what`: the same
/// in words, for the user.
fn put(program: &Program, what: &str, ask_first: bool) -> Result<()> {
    println!(
        "\n{what}\n\
         It writes without asking (--ask asks first).\n\
         This prime may write: {}",
        rust_helper::installed()
    );
    let mut helper = rust_write::start()?;
    let confirm = |question: &str| Ok(!ask_first || ask(question)? == "yes");
    let end = install(&mut helper, program, confirm, true, &mut io::stdout())?;
    let name = program.name();
    match end {
        End::Written => {
            let complete = format!("{name} is written and checked");
            helper.finish(program.starts(), &complete);
            println!("\n{}", program.afterwards());
        }
        End::Installed => helper.finish(program.starts(), &format!("{name} is in the flash")),
        End::Declined => helper.finish("the program in the flash", "nothing was written"),
    }
    Ok(())
}

/// How [`install`] ended.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// Written, read back and compared.
    Written,
    /// The same program was there already.
    Installed,
    /// The answer was not "yes".
    Declined,
}

/// Put `program` into the flash through `helper`. Its errors are [`Advice`].
/// `confirm` asks, if it has to; `show`: the progress, on the terminal;
/// everything else goes to `out`.
fn install<T: Transport>(
    helper: &mut RustHelper<T>,
    program: &Program,
    confirm: impl FnOnce(&str) -> Result<bool>,
    show: bool,
    out: &mut impl Write,
) -> Result<End> {
    let geometry = helper.geometry;
    let size = geometry.raw_block();
    let name = program.name();
    let plan = plan(helper, program, out).map_err(|e| match e.downcast::<Finding>() {
        Ok(finding) => Advice(wrapped(&format!(
            "{finding}\nNothing was written in this run, and the same command would find the same \
             again.\n{}",
            helper.leave()
        )))
        .into(),
        Err(e) => nothing_written(e),
    })?;
    let blocks = plan.blocks(&geometry);
    if plan.unknown {
        writeln!(out, "{}", esc::unknown(plan.first))?;
    }
    // Any bit that differs counts. The block where the program starts comes
    // last: until then, a program that fits into that block still starts, and
    // with it Esc at the start still leads to recovery mode.
    let mut changed: Vec<u32> = (plan.first..)
        .zip(plan.now.chunks(size).zip(plan.raw.chunks(size)))
        .filter(|(_, (now, then))| now != then)
        .map(|(block, _)| block)
        .collect();
    if changed.is_empty() {
        writeln!(out, "\nAlready there: {name}, in {blocks}. Nothing to do.")?;
        return Ok(End::Installed);
    }
    writeln!(out, "{}", plan.now_there(program, &geometry))?;
    let question = format!(
        "\nErase {} {} and write {name} there? Type yes: ",
        blocks_word(changed.len() as u32),
        block_list(&changed)
    );
    rust_write::put_last(&mut changed, plan.first);
    if !confirm(&question).map_err(nothing_written)? {
        writeln!(out, "Nothing written.")?;
        return Ok(End::Declined);
    }

    let count = changed.len() as u32;
    writeln!(
        out,
        "\nWriting {count} {}, then reading back ...",
        blocks_word(count)
    )?;
    let contents = |block: u32| {
        let at = (block - plan.first) as usize * size;
        Ok(plan.raw[at..at + size].to_vec())
    };
    rust_write::write(helper, Job::Install, &changed, None, contents, show, out)?;
    let done = format!(
        "\nDone: {name} is in the flash, {blocks}. {count} {} written, read back and compared: the \
         same, bit for bit.",
        blocks_word(count)
    );
    writeln!(out, "{}", wrapped(&done))?;
    Ok(End::Written)
}

/// Read the boot table, the list of bad blocks, HP's spare boot program and
/// the blocks where the program goes, and work out what these will hold. An
/// error is a [`Finding`], or else comes from reading.
fn plan<T: Transport>(
    helper: &mut RustHelper<T>,
    program: &Program,
    out: &mut impl Write,
) -> Result<Plan> {
    let geometry = helper.geometry;
    let per_block = geometry.pages_per_block();

    writeln!(
        out,
        "\nReading the boot table and the list of bad blocks ..."
    )?;
    let tables = read(helper, 0, TABLE_BLOCKS)?;
    let Tables { fcb, bad } = Tables::read(&geometry, &tables).map_err(finding)?;

    let place = fcb.firmware_blocks(0, &geometry);
    let (first, count, new) = match program {
        Program::Image(_, image) => {
            let (first, raw) = nand::encode_firmware(&fcb, image, &geometry).map_err(finding)?;
            (first, (raw.len() / geometry.raw_block()) as u32, Some(raw))
        }
        Program::FromBackup(hp) => {
            hp.check_calculator(&geometry, helper.soc_uid().as_deref(), &fcb)
                .map_err(finding)?;
            (
                place.start,
                place.len() as u32,
                Some(hp.program.raw.clone()),
            )
        }
        // It has to be read first.
        Program::InFlash => (place.start, place.len() as u32, None),
    };
    let (spare_page, spare_pages) = fcb.firmware[1];
    let spare_from = spare_page % per_block;
    let spare_blocks = fcb.firmware_blocks(1, &geometry);
    if spare_pages == 0 || (spare_blocks.start < first + count && first < spare_blocks.end) {
        return Err(finding(
            "the boot table names no spare boot program to check the page format\nagainst.",
        )
        .into());
    }

    let blocks: Vec<u32> = (first..first + count).collect();
    writeln!(
        out,
        "Reading HP's spare boot program and {} {} ...",
        blocks_word(count),
        block_list(&blocks)
    )?;
    let spare = read(helper, spare_blocks.start, spare_blocks.len() as u32)?;
    let now = read(helper, first, count)?;
    let format = check_format(
        &fcb,
        &geometry,
        &spare,
        spare_from..spare_from + spare_pages,
    )?;
    writeln!(out, "{format}")?;

    let unusable: Vec<u32> = (first..first + count)
        .zip(now.chunks(geometry.raw_block()))
        .filter(|(block, data)| bad.contains(block) || linux_bad(&geometry, data))
        .map(|(block, _)| block)
        .collect();
    if !unusable.is_empty() {
        return Err(finding(format!(
            "blocks {} are bad, and the boot ROM would skip them. Not supported.",
            block_list(&unusable)
        ))
        .into());
    }

    let first_page = fcb.layout.decode(&nand::physical_page(&geometry, &now, 0));
    let there = match fcb.is_hps(&first_page, &geometry) {
        Some(true) => There::Hp,
        Some(false) => There::Other,
        None => There::Nothing,
    };
    let (raw, unknown) = match (program, new) {
        (Program::FromBackup(hp), Some(raw)) => (raw, !hp.program.known),
        (_, Some(raw)) => (raw, false),
        (_, None) => {
            let hp = HpProgram::new(&fcb, &geometry, now.clone()).map_err(cannot_add)?;
            (hp.raw, !hp.known)
        }
    };
    Ok(Plan {
        first,
        raw,
        now,
        there,
        unknown,
    })
}

/// Why the boot program in the flash can't get the Esc check, and what helps.
fn cannot_add(e: Box<dyn std::error::Error>) -> Finding {
    let what = format!("the boot program in the flash can't get the Esc check:\n{e}.");
    let next = if e.is::<NotHps>() {
        "If it was made with hp-prime-g2, Esc at the start leads to recovery mode anyway. To put \
         the HP system back, with the Esc check, run `prime install` with your backup."
    } else {
        "If you have a backup, run `prime install` with it instead: that writes all of HP's boot \
         program, with the Esc check."
    };
    finding(format!("{what}\n{next}"))
}

/// `count` blocks from block `first` on, in Linux's raw view.
fn read<T: Transport>(helper: &mut RustHelper<T>, first: u32, count: u32) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    helper.read_blocks(first, count, |_, raw| {
        data.extend(raw);
        Ok(())
    })?;
    Ok(data)
}

/// HP's spare boot program, its `pages` in `data`, must come out of the page
/// format bit for bit, or nothing is written. Returns what was found.
fn check_format(
    fcb: &Fcb,
    geometry: &Geometry,
    data: &[u8],
    pages: std::ops::Range<u32>,
) -> Result<String, Finding> {
    let (mut used, mut same) = (0, 0);
    for page in pages {
        let physical = nand::physical_page(geometry, data, page);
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
        return Err(finding(format!(
            "HP's spare boot program does not have the page format the boot table\n\
             describes ({same} of {used} pages match)."
        )));
    }
    Ok(format!(
        "Page format checked: {same} of {used} pages of HP's spare boot program come out\nbit for bit."
    ))
}

fn blocks_word(count: u32) -> &'static str {
    if count == 1 { "block" } else { "blocks" }
}

/// "hello" for `.../examples/hello.imx`.
fn program_name(imx: &Path) -> String {
    let name = imx.file_name().unwrap_or_default().to_string_lossy();
    name.strip_suffix(".imx").unwrap_or(&name).to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nand::testing::{
        BAD, BLOCKS, FIRMWARE, G, backup, bad_block_list, boot_table_block, chip, data_block,
        get_block, installed, nand, program, set_block,
    };
    use crate::rust_helper::Unfinished;
    use crate::rust_write::testing::{Bench, printed};
    use crate::util::testing::{args, flat, narrow};

    /// A program of one block, and one of two.
    fn small() -> Vec<u8> {
        program(20, 7)
    }

    fn large() -> Vec<u8> {
        program(100, 8)
    }

    fn hello(image: &[u8]) -> Program {
        Program::Image("hello".to_owned(), image.to_vec())
    }

    /// `prime install hello`, without a question.
    fn install_hello(bench: &mut Bench, image: &[u8]) -> (Result<End>, String) {
        put_there(bench, &hello(image))
    }

    fn put_there(bench: &mut Bench, program: &Program) -> (Result<End>, String) {
        bench.run(|helper, out| install(helper, program, |_| Ok(true), false, out))
    }

    /// The model NAND with `image` installed.
    fn with(image: &[u8]) -> Vec<u8> {
        let mut raw = nand();
        set_block(&mut raw, 12, &installed(image));
        raw
    }

    /// `prime install BACKUP`, for a backup of `raw`.
    fn from_backup(raw: &[u8]) -> Program {
        Program::FromBackup(Box::new(FromBackup::read(&mut backup(raw)).unwrap()))
    }

    /// The model NAND, with the Esc check in HP's boot program.
    fn with_check() -> Vec<u8> {
        let hp = FromBackup::read(&mut backup(&nand())).unwrap();
        let mut raw = nand();
        set_block(&mut raw, 12, &hp.program.raw);
        raw
    }

    /// The note about a version of HP's program that `prime` does not know, as
    /// the model's, on one line.
    fn unknown_version(out: &str) -> bool {
        flat(out).contains(&flat(&esc::unknown(12)))
    }

    /// `prime esc`: one block changes, two pages of it (`esc.rs` tests which).
    /// Then the same again.
    #[test]
    fn esc_check() {
        let mut bench = Bench::new(chip(&nand()));
        let (result, out) = put_there(&mut bench, &Program::InFlash);
        assert_eq!(result.unwrap(), End::Written);
        assert!(unknown_version(&out), "{out}");
        let (start, end) = (out.find("Note: ").unwrap(), out.find("Now in").unwrap());
        assert_eq!(
            [&out[..start], &out[end..]].concat(),
            "\nReading the boot table and the list of bad blocks ...\n\
             Reading HP's spare boot program and blocks 12-15 ...\n\
             Page format checked: 10 of 10 pages of HP's spare boot program come out\n\
             bit for bit.\n\
             Now in blocks 12-15: HP's boot program.\n\n\
             Writing 1 block, then reading back ...\n\n\
             Done: the HP system with the Esc check is in the flash, blocks 12-15. 1 block\n\
             written, read back and compared: the same, bit for bit.\n"
        );
        assert!(bench.nand() == with_check());
        assert_eq!(bench.erased(), [12]);

        for program in [Program::InFlash, from_backup(&nand())] {
            let (result, out) = put_there(&mut bench, &program);
            assert_eq!(result.unwrap(), End::Installed);
            let end = "\nAlready there: the HP system with the Esc check, in blocks 12-15. Nothing \
                       to do.\n";
            assert!(out.ends_with(end), "{out}");
        }
        assert_eq!(bench.erased(), [12]);
        bench.restart().unwrap();
    }

    /// `prime install BACKUP`: HP's boot program comes back with the Esc check,
    /// and nothing else changes.
    #[test]
    fn hps_program_from_a_backup() {
        // Over a program of two blocks, with other data of HP's since.
        let mut now = with(&large());
        set_block(&mut now, 26, &data_block(20, 126));
        let mut bench = Bench::new(chip(&now));
        let mut asked = String::new();
        let (result, out) = bench.run(|helper, out| {
            let confirm = |question: &str| {
                asked = question.to_owned();
                Ok(true)
            };
            install(helper, &from_backup(&nand()), confirm, false, out)
        });
        assert_eq!(result.unwrap(), End::Written);
        assert_eq!(
            asked,
            "\nErase blocks 12-13 and write the HP system with the Esc check there? Type yes: "
        );
        assert!(
            out.contains("Now in blocks 12-15: another program, not HP's.\n"),
            "{out}"
        );
        assert!(unknown_version(&out), "{out}");
        // The block where the program starts comes last.
        assert_eq!(bench.erased(), [13, 12]);
        let mut then = with_check();
        set_block(&mut then, 26, &data_block(20, 126));
        assert!(bench.nand() == then);

        // A backup that has the check already gives the same.
        let (result, _) = put_there(&mut bench, &from_backup(&with_check()));
        assert_eq!(result.unwrap(), End::Installed);
        // And one of our programs goes over it as before.
        let (result, out) = install_hello(&mut bench, &small());
        assert_eq!(result.unwrap(), End::Written);
        assert!(
            out.contains("Now in block 12: the start of HP's boot program. Only a backup"),
            "{out}"
        );
        assert!(!unknown_version(&out));
        bench.restart().unwrap();
    }

    /// What the user reads before and after. No line is too wide.
    #[test]
    fn texts() {
        for program in [
            hello(&small()),
            from_backup(&nand()),
            Program::InFlash,
            Program::Image("a-program-name".to_owned(), small()),
        ] {
            narrow(&program.afterwards());
            assert!(program.name().starts_with(program.starts()));
        }
    }

    #[test]
    fn arguments() {
        let parse = |text| options(&args(text));
        let options = parse("hello --ask").unwrap();
        assert_eq!(options.program.as_deref(), Some("hello"));
        assert!(options.ask);
        let options = parse("--yes").unwrap();
        assert_eq!(options.program, None);
        assert!(!options.ask);
        for wrong in ["a b", "--only 12", "--fast"] {
            assert_eq!(parse(wrong).err().unwrap().to_string(), USAGE);
        }
    }

    /// Over HP's boot program: one block changes, nothing else. Then the
    /// same again, then another program over it.
    #[test]
    fn over_hps_program() {
        let mut bench = Bench::new(chip(&nand()));
        let (result, out) = install_hello(&mut bench, &small());
        assert_eq!(result.unwrap(), End::Written);
        assert_eq!(
            out,
            "\nReading the boot table and the list of bad blocks ...\n\
             Reading HP's spare boot program and block 12 ...\n\
             Page format checked: 10 of 10 pages of HP's spare boot program come out\n\
             bit for bit.\n\
             Now in block 12: the start of HP's boot program. Only a backup made\n\
             before brings it back.\n\n\
             Writing 1 block, then reading back ...\n\n\
             Done: hello is in the flash, block 12. 1 block written, read back and compared:\n\
             the same, bit for bit.\n"
        );
        assert!(bench.nand() == with(&small()));
        assert_eq!(bench.erased(), [12]);

        let (result, out) = install_hello(&mut bench, &small());
        assert_eq!(result.unwrap(), End::Installed);
        assert!(
            out.ends_with("\nAlready there: hello, in block 12. Nothing to do.\n"),
            "{out}"
        );
        assert_eq!(bench.erased(), [12]);

        // Two blocks: the one where the program starts comes last.
        let (result, out) = install_hello(&mut bench, &large());
        assert_eq!(result.unwrap(), End::Written);
        assert!(
            out.contains("Now in blocks 12-13: another program, not HP's.\n"),
            "{out}"
        );
        assert!(
            out.contains("in the flash, blocks 12-13. 2 blocks written,"),
            "{out}"
        );
        assert!(bench.nand() == with(&large()));
        assert_eq!(bench.erased(), [12, 13, 12]);
        bench.restart().unwrap();
    }

    /// A single bit that differs is written again; a block that does not
    /// differ is not.
    #[test]
    fn one_bit() {
        let mut raw = with(&large());
        raw[13 * G.raw_block() + 70 * 1000] ^= 4;
        let mut bench = Bench::new(chip(&raw));
        let (result, out) = install_hello(&mut bench, &large());
        assert_eq!(result.unwrap(), End::Written);
        assert!(out.contains("blocks 12-13. 1 block written,"), "{out}");
        assert_eq!(bench.erased(), [13]);
        assert!(bench.nand() == with(&large()));
        bench.restart().unwrap();
    }

    #[test]
    fn asking() {
        let mut bench = Bench::new(chip(&nand()));
        let mut asked = String::new();
        let (result, out) = bench.run(|helper, out| {
            let confirm = |question: &str| {
                asked = question.to_owned();
                Ok(false)
            };
            install(helper, &hello(&small()), confirm, false, out)
        });
        assert_eq!(result.unwrap(), End::Declined);
        assert_eq!(asked, "\nErase block 12 and write hello there? Type yes: ");
        assert!(out.ends_with("Nothing written.\n"), "{out}");

        let (result, _) = bench.run(|helper, out| {
            let confirm = |_: &str| Err("no input".into());
            install(helper, &hello(&small()), confirm, false, out)
        });
        let text = printed("install hello", result.unwrap_err().as_ref());
        assert!(text.contains("no input\nNothing was written"), "{text}");
        assert_eq!(bench.erased(), []);
        assert!(bench.nand() == nand());
        bench.restart().unwrap();
    }

    /// A page that the helper can't read, where the program goes.
    #[test]
    fn unreadable_page() {
        let mut nand_chip = chip(&nand());
        nand_chip.read_errors.insert(12 * 64 + 5, (0, 1, 7));
        let mut bench = Bench::new(nand_chip);
        let (result, _) = install_hello(&mut bench, &small());
        let text = flat(&printed("install hello", result.unwrap_err().as_ref()));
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
        assert_eq!(install_hello(&mut bench, &small()).0.unwrap(), End::Written);
        bench.restart().unwrap();
    }

    /// What rules the install out: nothing is written, and the same command
    /// is no help.
    #[test]
    fn findings() {
        let erased = || vec![0xFF; G.raw_block()];
        type Change = Box<dyn Fn(&mut Vec<u8>)>;
        let cases: Vec<(Change, &str)> = vec![
            (
                Box::new(move |raw| (0..4).for_each(|n| set_block(raw, n, &erased()))),
                "the boot table in blocks 0-3 can't be read: no boot table (FCB)",
            ),
            (
                Box::new(move |raw| (4..8).for_each(|n| set_block(raw, n, &erased()))),
                "no list of bad blocks (DBBT) where the boot table says",
            ),
            // Any copy of the list counts.
            (
                Box::new(|raw| set_block(raw, 4, &bad_block_list(&[12, BAD]))),
                "blocks 12 are bad, and the boot ROM would skip them.",
            ),
            (
                Box::new(|raw| set_block(raw, 6, &bad_block_list(&[12, BAD]))),
                "blocks 12 are bad, and the boot ROM would skip them.",
            ),
            (
                Box::new(|raw| raw[12 * G.raw_block() + 2112 + 2048] = 0),
                "blocks 12 are bad, and the boot ROM would skip them.",
            ),
            (
                Box::new(|raw| set_block(raw, 20, &data_block(10, 3))),
                "HP's spare boot program does not have the page format the boot table describes \
                 (0 of 10 pages match).",
            ),
            (
                Box::new(move |raw| set_block(raw, 20, &erased())),
                "(0 of 0 pages match).",
            ),
            (
                Box::new(|raw| {
                    set_block(raw, 0, &boot_table_block([FIRMWARE[0], (768, 10)]));
                }),
                "the boot table names no spare boot program to check the page format against.",
            ),
            (
                Box::new(|raw| set_block(raw, 0, &boot_table_block([(768, 19), FIRMWARE[1]]))),
                "the program needs 20 pages, the boot table allows 19",
            ),
        ];
        for (change, why) in cases {
            let mut raw = nand();
            change(&mut raw);
            let mut bench = Bench::new(chip(&raw));
            let (result, _) = install_hello(&mut bench, &small());
            let e = result.unwrap_err();
            let text = flat(&printed("install hello", e.as_ref()));
            assert!(text.contains(why), "{why}: {text}");
            assert!(
                text.ends_with(
                    "Nothing was written in this run, and the same command would find the same \
                     again. To leave it at that, press RESET on the calculator's back: it then \
                     starts the program in its flash."
                ),
                "{text}"
            );
            assert_eq!(bench.erased(), []);
            bench.restart().unwrap();
        }
    }

    /// What rules the Esc check out: nothing is written, and the error says
    /// what to run instead.
    #[test]
    fn no_esc_check() {
        let erased = vec![0xFF; G.raw_block()];
        let with_block = |n, data: &[u8]| {
            let mut raw = nand();
            set_block(&mut raw, n, data);
            raw
        };
        let mut wrong_bit = nand();
        wrong_bit[12 * G.raw_block() + 700] ^= 1;
        let mut other_table = nand();
        for n in 0..4 {
            let table = boot_table_block([FIRMWARE[0], (1280, 9)]);
            set_block(&mut other_table, n, &table);
        }
        const WITH_BACKUP: &str = "run `prime install` with";
        for (now, program, why, next) in [
            (
                with(&small()),
                Program::InFlash,
                "the boot program in the flash can't get the Esc check: it is not HP's, but \
                 another program. If it was made with hp-prime-g2, Esc at the start leads to \
                 recovery mode anyway.",
                WITH_BACKUP,
            ),
            (
                with_block(12, &erased),
                Program::InFlash,
                "the boot program in the flash can't get the Esc check: the boot ROM would find no \
                 program there. If you have a backup,",
                WITH_BACKUP,
            ),
            (
                wrong_bit,
                Program::InFlash,
                "the boot program in the flash can't get the Esc check: page 0 of it reads with \
                 wrong bits. If you have a backup,",
                WITH_BACKUP,
            ),
            (
                with_block(6, &bad_block_list(&[14, BAD])),
                Program::InFlash,
                "blocks 14 are bad, and the boot ROM would skip them.",
                "",
            ),
            (
                with_block(6, &bad_block_list(&[14, BAD])),
                from_backup(&nand()),
                "blocks 14 are bad, and the boot ROM would skip them.",
                "",
            ),
            (
                other_table,
                from_backup(&nand()),
                "the calculator's NAND or boot table is not the one in the backup.",
                "If the HP system is in the flash, `prime esc` adds the Esc check to it.",
            ),
        ] {
            let mut bench = Bench::new(chip(&now));
            let (result, out) = put_there(&mut bench, &program);
            assert!(!out.contains("Writing"), "{out}");
            let text = flat(&printed("esc", result.unwrap_err().as_ref()));
            assert!(text.contains(why), "{why}: {text}");
            assert!(text.contains(next), "{next}: {text}");
            assert!(
                text.contains(
                    "Nothing was written in this run, and the same command would find the same"
                ),
                "{text}"
            );
            assert_eq!(bench.erased(), []);
            bench.restart().unwrap();
        }

        // Another calculator's backup.
        let mut other = backup(&nand());
        other.header.soc_uid = Some("1111".into());
        let other = Program::FromBackup(Box::new(FromBackup::read(&mut other).unwrap()));
        let mut bench = Bench::new(chip(&nand()));
        let (result, _) = put_there(&mut bench, &other);
        let text = flat(&printed("install x.bin", result.unwrap_err().as_ref()));
        assert!(
            text.contains(
                "the backup was made on another calculator (chip ID 1111, this one is \
                 0123456789ABCDEF)."
            ),
            "{text}"
        );
        assert_eq!(bench.erased(), []);
    }

    /// The cable is pulled before each transfer in turn. The same command,
    /// with the cable back in, always finishes the install.
    #[test]
    fn unplugged_anywhere() {
        unplugged(&nand(), &hello(&large()), &with(&large()));
    }

    /// The same for HP's boot program from a backup, and for `prime esc`: it
    /// gets the check from what is in the flash, which is there at any moment.
    #[test]
    fn unplugged_with_hps_program() {
        unplugged(&with(&large()), &from_backup(&nand()), &with_check());
        unplugged(&nand(), &Program::InFlash, &with_check());
    }

    /// Puts `program` over `now`, which gives `then`, and pulls the cable.
    fn unplugged(now: &[u8], program: &Program, then: &[u8]) {
        let mut bench = Bench::new(chip(now));
        put_there(&mut bench, program).0.unwrap();
        let transfers = bench.link.transfers();
        let (mut before, mut after) = (0, 0);
        for at in 0..transfers {
            let mut bench = Bench::new(chip(now));
            bench.link.unplug = Some(at);
            let (result, _) = put_there(&mut bench, program);
            assert!(bench.link.unplugged(), "{at}");
            let e = result.unwrap_err();
            let text = flat(&printed("install hello", e.as_ref()));
            let written = text.contains("may be written only in part now, so don't press RESET.");
            assert_ne!(
                written,
                text.contains("Nothing was written in this run. Check the USB cable, then run"),
                "{at}: {text}"
            );
            if written {
                after += 1
            } else {
                before += 1
            }

            bench.link.plug_in();
            let (result, _) = put_there(&mut bench, program);
            let end = result.unwrap();
            assert!(bench.nand() == then, "{at}");
            // Written in part is never called written before.
            assert!(written || end == End::Written, "{at}");
            match bench.restart() {
                Ok(()) => {}
                // The last block was whole, but its result was lost: never.
                Err(e) => panic!("{at}: {e} ({})", e.is::<Unfinished>()),
            }
        }
        assert!(before > 10 && after > 3, "{before} {after}");
        assert_eq!(transfers, before + after);
    }

    /// The cable is pulled before each transfer in turn, and another command
    /// of `prime` comes first: it restarts the calculator only if the flash is
    /// as it was, or the install is complete. Nothing in between: that would
    /// leave only the tweezers as a way to recovery mode.
    #[test]
    fn no_restart_half_way() {
        let mut bench = Bench::new(chip(&nand()));
        install_hello(&mut bench, &large()).0.unwrap();
        let mut seen = [0; 3];
        for at in 0..bench.link.transfers() {
            let mut bench = Bench::new(chip(&nand()));
            bench.link.unplug = Some(at);
            install_hello(&mut bench, &large()).0.unwrap_err();
            bench.link.plug_in();
            bench.settle();
            let now = bench.nand();
            let state = match now {
                now if now == nand() => 0,
                now if now == with(&large()) => 2,
                _ => 1,
            };
            seen[state] += 1;
            match bench.restart() {
                Ok(()) => assert_ne!(state, 1, "{at}"),
                Err(e) => assert!(state == 1 && e.is::<Unfinished>(), "{at}: {e}"),
            }
        }
        assert!(seen[0] > 10 && seen[1] > 3 && seen[2] > 1, "{seen:?}");
    }

    /// An install that stopped half way: the next one that has nothing to
    /// write, or may not, does not say to press RESET.
    #[test]
    fn advice_after_half() {
        let mut bench = Bench::new(chip(&nand()));
        install_hello(&mut bench, &large()).0.unwrap();
        // Block 13 is written, read back, and the unlock for block 12 lost.
        let transfers = bench.link.transfers();
        let mut bench = Bench::new(chip(&nand()));
        bench.link.unplug = Some(transfers - 8);
        install_hello(&mut bench, &large()).0.unwrap_err();
        assert_eq!(bench.erased(), [13]);
        bench.link.plug_in();

        let too_long = program(201, 3);
        let (result, _) = install_hello(&mut bench, &too_long);
        let text = flat(&printed("install hello", result.unwrap_err().as_ref()));
        assert!(
            text.ends_with(
                "Nothing was written in this run, and the same command would find the same again. \
                 Don't press RESET yet: an earlier command stopped half way through its writing, \
                 so the program in the flash may not start. Run that command again first."
            ),
            "{text}"
        );
        assert_eq!(install_hello(&mut bench, &large()).0.unwrap(), End::Written);
        assert_eq!(bench.erased(), [13, 12]);
        bench.restart().unwrap();
    }

    /// The blocks of the model that `install` may change are few.
    #[test]
    fn model() {
        assert_eq!(installed(&small()).len(), G.raw_block());
        assert_eq!(installed(&large()).len(), 2 * G.raw_block());
        assert!(get_block(&nand(), 12) != get_block(&with(&small()), 12));
        const { assert!(BLOCKS > 20) };
    }
}
