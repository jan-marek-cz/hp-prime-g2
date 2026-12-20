//! The Esc check in HP's boot program: with it, Esc held while the HP system
//! starts leads to recovery mode, as with every program made with this
//! framework. Then nobody needs the tweezers.
//!
//! The boot ROM loads HP's boot program into RAM, at 0x80000000, and starts it
//! where its header says: at 0x80002000. HP left the 4 KiB before that empty
//! (0xFF). `prime` puts the check there, 452 bytes of machine code
//! (`tool/esc-check/main.rs`), and changes the header, so that the boot ROM
//! starts the check. It looks at the Esc key, and goes on to HP's first
//! instruction if nobody holds it.
//!
//! So two pages of the boot program change, both in its first block: the one
//! with the header, and the one with the check. All the others stay bit for
//! bit as they were.
//!
//! The boot ROM does not check a signature: HP's program has none. It does not
//! check itself either when it starts. `prime` changes only a program that is
//! laid out as HP's on the G2 ([`add_check`]). The worst that can go wrong is
//! a calculator that does not start: then the tweezers are needed once more,
//! and `prime restore` brings HP's program back as it was.
//!
//! Two commands use this, both in `install.rs`:
//!
//! - `prime esc`: HP's boot program that is in the flash gets the check.
//! - `prime install BACKUP`: the one from a backup goes into the flash, with
//!   the check.
//!
//! `prime flash`, from RAM, is not for HP's program: that leaves the electrical
//! settings of the flash's pins to the boot ROM, which makes them only when it
//! starts from the flash. Without them it could misread the flash, and it
//! writes there by itself.
//!
//! An update of HP's firmware brings a new boot program, without the check.

use std::io::{Read, Seek};
use std::ops::Range;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::Result;
use crate::format::{Backup, Geometry, block_list, is_backup, linux_bad};
use crate::nand::{self, Fcb, LINUX, TABLE_BLOCKS, Tables};
use crate::util::{hex, wrapped};

/// The check: machine code, which `tool/esc-check/build.sh` makes.
const CHECK: &[u8] = include_bytes!("../esc-check/esc-check.img");

/// Every version of the check holds this text.
const ID: &[u8] = b"hp-prime-g2: Esc check ";

/// The place for the check in HP's boot program.
const PLACE: Range<usize> = 0x1000..0x2000;

/// Where the boot ROM loads HP's boot program.
const LOADED_AT: u32 = 0x8000_0000;
/// Where that starts by itself, and where with the check.
const HP_START: u32 = LOADED_AT + PLACE.end as u32;
const CHECK_START: u32 = LOADED_AT + PLACE.start as u32;

/// The header of a boot program (IVT), and two of its fields: where the
/// program starts, and how many bytes to load.
const HEADER: usize = 0x400;
const START: usize = HEADER + 0x04;
const LENGTH: usize = HEADER + 0x24;
/// What the boot ROM sets up before it loads the program (DCD).
const SETUP: usize = HEADER + 0x40;

/// HP's boot programs that were looked through for the check, by the SHA-256
/// of their pages.
const KNOWN: [&str; 1] = ["1a1977d80da78c1b8d0883a151871333481ae4e08956f7a4d50c649695418e1e"];

/// For a boot program that is not [`KNOWN`], and starts in this block.
pub fn unknown(block: u32) -> String {
    format!(
        "\
Note: this is not, bit for bit, the version of HP's boot program that the Esc
check was made for. It may be another version, or read with wrong bits, which
the calculator corrects. Its header and the place for the check are as they
should be. But if the HP system does not start with the check, hold Esc while
pressing RESET, or use the tweezers, and run `prime restore BACKUP --only {block}`,
with a backup of this same version."
    )
}

/// HP's boot program, with the Esc check in it.
#[derive(Debug)]
pub struct HpProgram {
    /// Its blocks, in Linux's raw view.
    pub raw: Vec<u8>,
    /// Pages with wrong bits: their error-correction bits don't fit the data.
    damaged: Vec<u32>,
    /// It is one of [`KNOWN`].
    pub known: bool,
}

impl HpProgram {
    /// From `raw`, the blocks that the boot table gives the boot program, in
    /// Linux's raw view. If the check is in it already, nothing changes.
    pub fn new(fcb: &Fcb, geometry: &Geometry, mut raw: Vec<u8>) -> Result<HpProgram> {
        let (raw_page, page_size) = (geometry.raw_page(), geometry.page_size as usize);
        let (first, pages) = fcb.firmware[0];
        if !first.is_multiple_of(geometry.pages_per_block()) {
            return Err("it does not start at a block".into());
        }
        let (mut data, mut damaged) = (Vec::new(), Vec::new());
        for page in 0..pages {
            let physical = nand::physical_page(geometry, &raw, page);
            let decoded = fcb.layout.decode(&physical);
            if fcb.layout.encode(&decoded, raw_page) != physical {
                damaged.push(page);
            }
            data.extend(decoded);
        }
        if data.len() < PLACE.end {
            return Err("it is too short".into());
        }
        match fcb.is_hps(&data[..page_size], geometry) {
            Some(true) => {}
            Some(false) => return Err(NotHps.into()),
            None => return Err("the boot ROM would find no program there".into()),
        }
        // What is in the first block is written again, so every bit of it has
        // to be right.
        if let Some(&page) = damaged.first()
            && page < geometry.pages_per_block()
        {
            return Err(format!("page {page} of it reads with wrong bits").into());
        }

        let before = data[..PLACE.end].to_vec();
        let known = add_check(&mut data)?;
        let pages = before.chunks(page_size).zip(data.chunks(page_size));
        for (page, (old, new)) in pages.enumerate() {
            if old != new {
                let physical = fcb.layout.encode(new, raw_page);
                raw[page * raw_page..][..raw_page]
                    .copy_from_slice(&LINUX.raw_from_physical(&physical, page_size));
            }
        }
        Ok(HpProgram {
            raw,
            damaged,
            known,
        })
    }
}

/// The boot program is not HP's. `install.rs` says what to do then.
#[derive(Debug)]
pub struct NotHps;

impl std::fmt::Display for NotHps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("it is not HP's, but another program")
    }
}

impl std::error::Error for NotHps {}

/// Puts the check into `program`, the data of HP's boot program, at least up
/// to the end of [`PLACE`]. Returns whether the program is one of [`KNOWN`].
/// An error if it is not laid out as HP's on the G2.
fn add_check(program: &mut [u8]) -> Result<bool> {
    // First without a check, if there is one: it may be of another version.
    if has_check(program) && program[PLACE].windows(ID.len()).any(|text| text == ID) {
        program[PLACE].fill(0xFF);
        set_word(program, START, HP_START);
    }
    if !laid_out_as_hps(program) {
        return Err("its header is not the one that prime knows from the G2".into());
    }
    if program[PLACE].iter().any(|&byte| byte != 0xFF) {
        return Err("it uses the place where the Esc check would go".into());
    }
    let known = KNOWN.contains(&hex(&Sha256::digest(&*program)).as_str());
    program[PLACE][..CHECK.len()].copy_from_slice(CHECK);
    set_word(program, START, CHECK_START);
    Ok(known)
}

/// Whether HP's boot program, whose first page (data, decoded) this is,
/// starts with the check.
pub fn has_check(first_page: &[u8]) -> bool {
    word(first_page, START) == CHECK_START
}

/// Whether the header of `program` is that of HP's boot program on the G2, as
/// far as the check relies on it: the program is loaded and started at the
/// known addresses, it has no signature, and the clocks that the check needs
/// are on.
fn laid_out_as_hps(program: &[u8]) -> bool {
    let header = [
        // The IVT: its tag, the start, the setup (DCD), what to load, the
        // IVT's own address, no signature (CSF).
        0x4120_00D1,
        HP_START,
        0,
        LOADED_AT + SETUP as u32,
        LOADED_AT + 0x420,
        LOADED_AT + HEADER as u32,
        0,
        0,
        // What to load: where to, how much (this differs), no plugin.
        LOADED_AT,
        word(program, LENGTH),
        0,
    ];
    let words = (HEADER..).step_by(4).zip(header);
    // HP's setup turns on all clocks: CCM_CCGR0 to CCM_CCGR6, all bits.
    let length = u16::from_be_bytes([program[SETUP + 1], program[SETUP + 2]]);
    let setup = &program[SETUP..PLACE.start.min(SETUP + length as usize)];
    let on = |n: u8| {
        let mut writes = setup.windows(8).rev();
        writes
            .find(|write| write[..4] == [0x02, 0x0C, 0x40, 0x68 + 4 * n])
            .is_some_and(|last| last[4..] == [0xFF; 4])
    };
    words
        .into_iter()
        .all(|(at, value)| word(program, at) == value)
        && setup.first() == Some(&0xD2)
        && (0..7).all(on)
}

fn word(data: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(data[at..at + 4].try_into().expect("4 bytes"))
}

fn set_word(data: &mut [u8], at: usize, value: u32) {
    data[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

/// HP's boot program from a backup, with the Esc check in it.
#[derive(Debug)]
pub struct FromBackup {
    pub program: HpProgram,
    /// Of the calculator that the backup is from.
    geometry: Geometry,
    soc_uid: Option<String>,
    fcb: Fcb,
}

impl FromBackup {
    pub fn read<F: Read + Seek>(backup: &mut Backup<F>) -> Result<FromBackup> {
        let geometry = backup.header.geometry;
        let g2 = (2048, 64, 64);
        if (
            geometry.page_size,
            geometry.oob_size,
            geometry.pages_per_block(),
        ) != g2
        {
            return Err("the backup is not that of a G2's NAND".into());
        }
        let tables = backup.blocks(0, TABLE_BLOCKS)?;
        let Tables { fcb, bad } = Tables::read(&geometry, &tables)
            .map_err(|e| format!("the backup's tables for the boot ROM: {e}."))?;
        let place = fcb.firmware_blocks(0, &geometry);
        if place.end > geometry.blocks {
            return Err("the backup's boot table points beyond the NAND".into());
        }
        let raw = backup.blocks(place.start, place.len() as u32)?;
        let unusable: Vec<u32> = place
            .clone()
            .zip(raw.chunks(geometry.raw_block()))
            .filter(|(block, data)| bad.contains(block) || linux_bad(&geometry, data))
            .map(|(block, _)| block)
            .collect();
        if !unusable.is_empty() {
            return Err(format!(
                "blocks {} are bad in the backup, and the boot program goes around them.\n\
                 Not supported.",
                block_list(&unusable)
            )
            .into());
        }
        let program = HpProgram::new(&fcb, &geometry, raw).map_err(|e| {
            let another = if e.is::<NotHps>() {
                "\nUse a backup from a time when the HP system was in the flash."
            } else {
                ""
            };
            format!("the boot program in the backup can't get the Esc check:\n{e}.{another}")
        })?;
        // `prime` can't correct wrong bits, and would write them.
        if !program.damaged.is_empty() {
            return Err(wrapped(&format!(
                "HP's boot program in the backup reads with wrong bits, in {} of its pages, and \
                 prime can't correct them.\n\
                 Use another backup, if you have one. Or run `prime restore BACKUP --only {}-{}`: \
                 that puts HP's boot program back as it was. The calculator corrects a few wrong \
                 bits in each page. Then `prime esc` adds the Esc check.",
                program.damaged.len(),
                place.start,
                place.end - 1
            ))
            .into());
        }
        Ok(FromBackup {
            program,
            geometry,
            soc_uid: backup.header.soc_uid.clone(),
            fcb,
        })
    }

    /// An error if the backup is not from the calculator with this NAND, this
    /// chip ID and this boot table.
    pub fn check_calculator(
        &self,
        geometry: &Geometry,
        soc_uid: Option<&str>,
        fcb: &Fcb,
    ) -> Result<()> {
        if let (Some(now), Some(then)) = (soc_uid, self.soc_uid.as_deref())
            && now != then
        {
            return Err(format!(
                "the backup was made on another calculator (chip ID {then}, this one is {now})."
            )
            .into());
        }
        if *geometry != self.geometry || *fcb != self.fcb {
            return Err("\
the calculator's NAND or boot table is not the one in the backup.
After an update of HP's firmware, use a backup made after it. If the HP system is in the flash, \
`prime esc` adds the Esc check to it."
                .into());
        }
        Ok(())
    }
}

/// The backup that `program` names on the command line, checked against its
/// SHA-256. `None`: it names something else.
pub fn backup(program: Option<&str>) -> Result<Option<Backup>> {
    let Some(path) = program.map(Path::new).filter(|path| is_backup(path)) else {
        return Ok(None);
    };
    let mut backup = Backup::open(path)?;
    println!(
        "Checking {} (made {}) ...",
        path.display(),
        backup.header.created
    );
    backup.check()?;
    Ok(Some(backup))
}

/// The check's machine code, run on a model of the parts of the chip that it
/// uses.
#[cfg(test)]
mod machine {
    use std::collections::BTreeMap;

    use super::*;

    const IOMUXC: u32 = 0x020E_0000;
    const GPIO1: u32 = 0x0209_C000;
    const GPIO2: u32 = 0x020A_0000;
    const WDOG1: u32 = 0x020B_C000;
    const WDOG2: u32 = 0x020C_0000;
    const WDOG3: u32 = 0x021E_4000;
    const SRC: u32 = 0x020D_8000;

    /// GPIO registers: the levels of the outputs, which pins are outputs, and
    /// the levels of the pins.
    const DR: u32 = 0x00;
    const GDIR: u32 = 0x04;
    const PSR: u32 = 0x08;
    /// The Esc key's two pins in GPIO2, as in `src/keypad.rs`.
    const ROW: u32 = 1 << 8;
    const COLUMN: u32 = 1 << 13;

    /// What the Esc key's row shows.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Row {
        /// The key is up: the pull-up.
        Up,
        /// The key is down: the level of the column.
        Down,
        Low,
        High,
    }

    /// How a run of the check ended.
    #[derive(Debug, PartialEq)]
    pub enum End {
        /// It jumped to HP's program.
        Hp,
        /// It waits for the restart.
        Restart,
    }

    pub struct Machine<F: Fn(usize) -> Row> {
        pub r: [u32; 16],
        pub cpsr: u32,
        zero: bool,
        /// All registers of the chip that were read or written so far.
        pub chip: BTreeMap<u32, u32>,
        /// What was written: address, value.
        pub writes: Vec<(u32, u32)>,
        /// How often the pins of GPIO2 were read.
        pub looks: usize,
        row: F,
    }

    /// What the registers hold that the check changes: different values, or the
    /// same one in all of them, so that each of its bits is 0 once, and 1 once.
    const STARTS: [Option<u32>; 3] = [None, Some(0), Some(u32::MAX)];

    impl<F: Fn(usize) -> Row> Machine<F> {
        /// The chip, with this in every register that the check changes (one
        /// of [`STARTS`]).
        pub fn new(start: Option<u32>, row: F) -> Machine<F> {
            let pads = [0x0E4, 0x370, 0x0F8, 0x384, 0x064, 0x2F0].map(|at| IOMUXC + at);
            let others = [GPIO1 + DR, GPIO1 + GDIR, GPIO2 + DR, GPIO2 + GDIR];
            let restart = [SRC, SRC + 0x40, SRC + 0x44];
            let chip = pads.iter().chain(&others).chain(&restart);
            let mut x = 0x1234_5678u32;
            let mut some = || {
                x = x.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
                x
            };
            Machine {
                r: std::array::from_fn(|_| some()),
                // Interrupts on: the check has to leave that so.
                cpsr: 0x6000_0153,
                zero: false,
                chip: chip
                    .map(|&at| (at, start.unwrap_or_else(&mut some)))
                    .collect(),
                writes: Vec::new(),
                looks: 0,
                row,
            }
        }

        fn load(&mut self, at: u32) -> u32 {
            if at >= CHECK_START {
                return word(CHECK, (at - CHECK_START) as usize);
            }
            if at == GPIO1 + PSR {
                return 0;
            }
            if at != GPIO2 + PSR {
                return *self.chip.get(&at).unwrap_or_else(|| panic!("read {at:#x}"));
            }
            let row = (self.row)(self.looks);
            self.looks += 1;
            // The column drives the row only as an output of the GPIO, and
            // the row has its pull-up only with the pad set up for it.
            let pad = |at| self.chip[&(IOMUXC + at)];
            assert_eq!([pad(0x0E4), pad(0x0F8)], [5, 5]);
            assert_eq!([pad(0x370), pad(0x384)], [0x1B010, 0x110B0]);
            let outputs = self.chip[&(GPIO2 + GDIR)];
            assert_eq!(outputs & (ROW | COLUMN), COLUMN);
            let level = match row {
                Row::Up | Row::High => true,
                Row::Low => false,
                Row::Down => self.chip[&(GPIO2 + DR)] & COLUMN != 0,
            };
            // The other pins don't matter.
            let row = if level { ROW } else { 0 };
            0xFFFF_FFF0 & !ROW | row | self.looks as u32 & 0xF
        }

        fn store(&mut self, at: u32, value: u32) {
            assert!(at < CHECK_START, "the check uses no memory: {at:#x}");
            // The column is high when it becomes an output.
            if at == GPIO2 + GDIR && self.looks == 0 {
                assert_ne!(self.chip[&(GPIO2 + DR)] & COLUMN, 0);
            }
            self.chip.insert(at, value);
            self.writes.push((at, value));
        }

        /// Runs until the check jumps away, or waits for the restart.
        pub fn run(&mut self) -> End {
            let mut at = CHECK_START;
            loop {
                let i = self.load(at);
                let next = self.step(at, i);
                match next {
                    HP_START => return End::Hp,
                    // Nothing but the restart ends an endless loop.
                    _ if next == at => return End::Restart,
                    _ => at = next,
                }
            }
        }

        /// The instruction `i` at `at`: only those that the check uses. The
        /// address of the next one.
        fn step(&mut self, at: u32, i: u32) -> u32 {
            let next = at + 4;
            let field = |from: u32, bits: u32| i >> from & ((1 << bits) - 1);
            let (n, d) = (field(16, 4) as usize, field(12, 4) as usize);
            match i {
                0xE10F_C000 => self.r[12] = self.cpsr, // mrs r12, cpsr
                0xF10C_0080 => self.cpsr |= 0x80,      // cpsid i
                0xF57F_F04F => {}                      // dsb
                // msr cpsr_c, r12
                0xE121_F00C => self.cpsr = self.cpsr & !0xFF | self.r[12] & 0xFF,
                // b, beq, bne
                _ if field(25, 3) == 0b101 && field(24, 1) == 0 => {
                    let taken = match field(28, 4) {
                        0b0000 => self.zero,
                        0b0001 => !self.zero,
                        0b1110 => true,
                        _ => panic!("{i:#x} at {at:#x}"),
                    };
                    let distance = (i << 8) as i32 >> 6;
                    if taken {
                        return at.wrapping_add(8).wrapping_add_signed(distance);
                    }
                }
                _ if field(28, 4) != 0b1110 => panic!("{i:#x} at {at:#x}"),
                // ldr, str: at a register plus a number
                _ if field(25, 3) == 0b010 && field(21, 4) == 0b1100 => {
                    let base = if n == 15 { at + 8 } else { self.r[n] };
                    let address = base + field(0, 12);
                    assert_eq!(address % 4, 0);
                    if field(20, 1) == 0 {
                        self.store(address, self.r[d]);
                    } else {
                        let value = self.load(address);
                        if d == 15 {
                            return value;
                        }
                        self.r[d] = value;
                    }
                }
                // strh: the same for 16 bits
                _ if field(20, 8) == 0b0001_1100 && field(4, 4) == 0b1011 => {
                    let address = self.r[n] + (field(8, 4) << 4 | field(0, 4));
                    self.store(address, self.r[d] & 0xFFFF);
                }
                // movw
                _ if field(20, 8) == 0b0011_0000 => self.r[d] = field(16, 4) << 12 | field(0, 12),
                // Calculations with a number
                _ if field(25, 3) == 0b001 => {
                    let number = field(0, 8).rotate_right(2 * field(8, 4));
                    let result = match field(20, 5) {
                        0b11010 => number,                         // mov
                        0b11000 => self.r[n] | number,             // orr
                        0b11100 => self.r[n] & !number,            // bic
                        0b10001 => self.r[n] & number,             // tst
                        0b00101 => self.r[n].wrapping_sub(number), // subs
                        _ => panic!("{i:#x} at {at:#x}"),
                    };
                    if field(20, 1) == 1 {
                        self.zero = result == 0;
                    }
                    if field(20, 5) != 0b10001 {
                        self.r[d] = result;
                    }
                }
                _ => panic!("{i:#x} at {at:#x}"),
            }
            next
        }
    }

    /// How often the check looks at the pins while it waits for the row to
    /// settle, and one time more, for its level.
    const WAIT: usize = 8192 + 1;

    /// Nobody holds Esc, or the row does not follow the column through all of
    /// the check: HP's program starts, and the chip is as it was.
    fn starts_hp(what: &str, row: impl Fn(usize) -> Row, looks: usize) {
        for start in STARTS {
            starts_hp_from(start, what, &row, looks);
        }
    }

    fn starts_hp_from(start: Option<u32>, what: &str, row: impl Fn(usize) -> Row, looks: usize) {
        let mut machine = Machine::new(start, row);
        let before = (machine.chip.clone(), machine.cpsr, machine.r);
        assert_eq!(machine.run(), End::Hp, "{what}");
        assert!(machine.chip == before.0, "{what}");
        assert_eq!(machine.cpsr, before.1, "{what}");
        // The stack pointer and the link register, which a check for the
        // framework's own programs could have changed.
        assert_eq!(machine.r[13..15], before.2[13..15], "{what}");
        assert_eq!(machine.looks, looks, "{what}");
        // Nothing but the two pins was touched on the way.
        let touched = machine.writes.iter().map(|&(at, _)| at);
        let pins = [IOMUXC + 0x0E4, IOMUXC + 0x0F8, IOMUXC + 0x370]
            .into_iter()
            .chain([IOMUXC + 0x384, GPIO2 + DR, GPIO2 + GDIR]);
        let pins: Vec<u32> = pins.collect();
        assert!(touched.into_iter().all(|at| pins.contains(&at)), "{what}");
        let changed = |&(at, value): &(u32, u32)| {
            at == GPIO2 + DR && (value ^ before.0[&at]) & !COLUMN != 0
                || at == GPIO2 + GDIR && (value ^ before.0[&at]) & !(ROW | COLUMN) != 0
        };
        assert!(!machine.writes.iter().any(changed), "{what}");
    }

    #[test]
    fn without_esc() {
        // The row is high, whatever the column does: found in the second half
        // of the first round.
        starts_hp("the key is up", |_| Row::Up, 2 * WAIT);
        starts_hp("the row is stuck high", |_| Row::High, 2 * WAIT);
        starts_hp("the row is stuck low", |_| Row::Low, WAIT);
        // The check looks 8 times: with the column high, then low, in each of
        // 4 rounds. Let go in between, the key is found open the next time
        // the column is low.
        for half in 0..8 {
            let released = |look| {
                if look < half * WAIT {
                    Row::Down
                } else {
                    Row::Up
                }
            };
            let found = if half % 2 == 0 { half + 2 } else { half + 1 };
            starts_hp(&format!("let go at {half}"), released, found * WAIT);
        }
        // Pressed only once the check has found it open.
        let pressed = |look| {
            if look < 2 * WAIT - 1 {
                Row::Down
            } else {
                Row::Up
            }
        };
        starts_hp("let go at the last moment of a round", pressed, 2 * WAIT);
    }

    /// Esc is held: the LED, then the same writes as `init` and
    /// `restart_into_recovery` in `src/system.rs`.
    #[test]
    fn with_esc() {
        STARTS.into_iter().for_each(restarts_from);
    }

    fn restarts_from(start: Option<u32>) {
        let mut machine = Machine::new(start, |_| Row::Down);
        let before = machine.chip.clone();
        assert_eq!(machine.run(), End::Restart);
        assert_eq!(machine.looks, 8 * WAIT);
        // No interrupt comes in between.
        assert_eq!(machine.cpsr, 0x6000_01D3);
        let (scr, gpr10) = (before[&SRC], before[&(SRC + 0x44)]);
        let restart = [
            (WDOG1 + 0x08, 0),
            (WDOG2 + 0x08, 0),
            (WDOG3 + 0x08, 0),
            (SRC, scr & !1),
            (WDOG1, 0x0934),
            (WDOG1 + 0x02, 0x5555),
            (WDOG1 + 0x02, 0xAAAA),
            (SRC + 0x40, 0x2040),
            (SRC + 0x44, gpr10 | 1 << 28),
            (WDOG1, 0x0924),
            (WDOG1, 0x0924),
            (WDOG1, 0x0924),
        ];
        let led = [
            (GPIO1 + DR, before[&(GPIO1 + DR)] & !(1 << 2)),
            (GPIO1 + GDIR, before[&(GPIO1 + GDIR)] | 1 << 2),
            (IOMUXC + 0x2F0, 0x17059),
            (IOMUXC + 0x064, 5),
        ];
        let expected = [&led[..], &restart[..]].concat();
        let writes = &machine.writes;
        assert_eq!(writes[writes.len() - expected.len()..], expected);
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;
    use crate::nand::testing::{
        FIRMWARE, G, backup, bad_block_list, boot_table_block, hps_program, installed, nand,
        program, set_block,
    };
    use crate::util::testing::{flat, narrow};

    /// The model's boot table.
    fn fcb() -> Fcb {
        nand::boot_table(&G, &nand()).unwrap()
    }

    /// The blocks of the model's boot program, `program` in them.
    fn blocks(program: &[u8]) -> Vec<u8> {
        installed(program)
    }

    fn with_check(raw: Vec<u8>) -> Result<HpProgram> {
        HpProgram::new(&fcb(), &G, raw)
    }

    /// The pages that differ between two lists of blocks.
    fn changed_pages(a: &[u8], b: &[u8]) -> Vec<usize> {
        assert_eq!(a.len(), b.len());
        let pages = a.chunks(2112).zip(b.chunks(2112)).enumerate();
        pages.filter(|(_, (a, b))| a != b).map(|(n, _)| n).collect()
    }

    /// The image is what its source gives. (With the stable toolchain that
    /// rust-toolchain.toml asks for.)
    #[test]
    fn image_is_from_the_source() {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("esc-check/build.sh");
        let out = std::env::temp_dir().join(format!("prime-esc-check-{}", std::process::id()));
        let status = Command::new("sh").arg(&script).arg(&out).status().unwrap();
        assert!(status.success());
        let built = fs::read(&out).unwrap();
        fs::remove_file(&out).unwrap();
        assert!(built == CHECK, "run tool/esc-check/build.sh");
        assert!(CHECK.len() <= PLACE.len() && CHECK.len().is_multiple_of(4));
        assert_eq!(
            CHECK.windows(ID.len()).filter(|text| *text == ID).count(),
            1
        );
    }

    /// Two pages change, and in them only the start, and the place for the
    /// check. Once more changes nothing.
    #[test]
    fn two_pages() {
        let raw = blocks(&hps_program());
        let patched = with_check(raw.clone()).unwrap();
        assert!(!patched.known);
        assert_eq!(changed_pages(&raw, &patched.raw), [0, 2]);
        let mut expected = hps_program();
        expected[0x404..0x408].copy_from_slice(&0x8000_1000u32.to_le_bytes());
        expected[0x1000..][..CHECK.len()].copy_from_slice(CHECK);
        assert!(patched.raw == blocks(&expected));
        assert!(has_check(&expected) && !has_check(&hps_program()));

        let again = with_check(patched.raw.clone()).unwrap();
        assert!(again.raw == patched.raw);

        // Another version of the check is replaced.
        let mut older = expected.clone();
        older[0x1000..0x1100].fill(0x55);
        older[0x1F00..][..ID.len()].copy_from_slice(ID);
        assert!(with_check(blocks(&older)).unwrap().raw == patched.raw);
    }

    /// Only a program like HP's gets the check.
    #[test]
    fn refusals() {
        let refused = |program: &[u8]| with_check(blocks(program)).unwrap_err().to_string();
        let with = |at: usize, value: u32| {
            let mut program = hps_program();
            program[at..at + 4].copy_from_slice(&value.to_le_bytes());
            refused(&program)
        };
        const HEADER: &str = "its header is not the one that prime knows from the G2";
        const PLACE: &str = "it uses the place where the Esc check would go";
        const NO_PROGRAM: &str = "the boot ROM would find no program there";
        for (at, value, why) in [
            // The IVT's tag, with another version, then none.
            (0x400, 0x4020_00D1, HEADER),
            (0x400, 0x4420_00D1, NO_PROGRAM),
            // It starts elsewhere: in the check's place, with no check there.
            (0x404, 0x8000_1000, HEADER),
            (0x404, 0x8000_2004, HEADER),
            (0x408, 1, HEADER),
            (0x40C, 0, HEADER),
            // Signed.
            (0x418, 0x807A_0000, HEADER),
            (0x41C, 1, HEADER),
            // It is loaded elsewhere, or a plugin.
            (0x420, 0x8000_0400, HEADER),
            (0x428, 1, HEADER),
            // Not all the clocks are on: the first, the last, a bit of one.
            (0x440, 0, HEADER),
            (0x448, 0, HEADER),
            (0x440 + 4 + 6 * 12 + 4, 0, HEADER),
            (0x440 + 4 + 3 * 12 + 8, 0xFFFF_FFFE, HEADER),
            (0x440 + 4 + 5 * 12 + 8, 0x7FFF_FFFF, HEADER),
            // The setup has no tag, or ends before the last clock.
            (0x440, 0x4158_00D1, HEADER),
            (0x440, 0x4157_00D2, HEADER),
            (0x1000, 0, PLACE),
            (0x1FFC, 0x7FFF_FFFF, PLACE),
        ] {
            assert_eq!(with(at, value), why, "{at:#x}");
        }
        // Where the boot ROM looks for what to load: one of the two pointers
        // leads to another place. That the usual one is right doesn't help.
        for (at, value) in [(0x410, 0x8000_0430u32), (0x414, 0x8000_03F0)] {
            let mut program = hps_program();
            program.copy_within(0x420..0x42C, 0x430);
            program[at..at + 4].copy_from_slice(&value.to_le_bytes());
            assert_eq!(fcb().is_hps(&program, &G), Some(true));
            assert_eq!(refused(&program), HEADER, "{at:#x}");
        }
        // Where its header ends, and its first instruction: not looked at.
        for at in [0xFFC, 0x2000] {
            let mut program = hps_program();
            program[at] ^= 1;
            let raw = blocks(&program);
            let patched = with_check(raw.clone()).unwrap();
            assert_eq!(changed_pages(&raw, &patched.raw), [0, 2]);
        }
        // One more write at the end of the setup: it turns clocks off, or it
        // turns them on again after the first one had turned them off.
        for (first, last, fits) in [(0xFF, 0, false), (0, 0xFF, true)] {
            let mut program = hps_program();
            let end = 0x440 + 4 + 7 * 12;
            program.copy_within(0x444..0x450, end);
            program[0x44C..0x450].fill(first);
            program[end + 8..][..4].fill(last);
            program[0x442] += 12;
            assert_eq!(with_check(blocks(&program)).is_ok(), fits);
        }

        // Shorter than the boot table says: a program of someone else.
        let mut raw = blocks(&hps_program());
        raw[..G.raw_block()].copy_from_slice(&blocks(&program(20, 7)));
        let e = with_check(raw).unwrap_err();
        assert!(e.is::<NotHps>());
        assert_eq!(e.to_string(), "it is not HP's, but another program");
        let e = with_check(vec![0xFF; 4 * G.raw_block()]).unwrap_err();
        assert_eq!(e.to_string(), NO_PROGRAM);

        // The boot table gives it less than the check needs, or no whole
        // blocks.
        for (place, why) in [
            ((768, 3), "it is too short"),
            ((769, 199), "it does not start at a block"),
        ] {
            let mut fcb = fcb();
            fcb.firmware[0] = place;
            let e = HpProgram::new(&fcb, &G, blocks(&hps_program())).unwrap_err();
            assert_eq!(e.to_string(), why);
        }
    }

    /// A wrong bit in the first block, which is written again, is refused.
    /// In the others it stays: the boot ROM corrects it.
    #[test]
    fn wrong_bits() {
        for page in [0, 2, 5, 63] {
            let mut raw = blocks(&hps_program());
            raw[page * 2112 + 700] ^= 8;
            assert_eq!(
                with_check(raw).unwrap_err().to_string(),
                format!("page {page} of it reads with wrong bits")
            );
        }
        let mut raw = blocks(&hps_program());
        for page in [64, 199] {
            raw[page * 2112 + 700] ^= 8;
        }
        let patched = with_check(raw.clone()).unwrap();
        assert_eq!(changed_pages(&raw, &patched.raw), [0, 2]);
        assert_eq!(patched.damaged, [64, 199]);
        // Pages after the program don't count.
        let mut raw = blocks(&hps_program());
        raw[201 * 2112 + 700] ^= 8;
        assert_eq!(with_check(raw).unwrap().damaged, []);
    }

    #[test]
    fn from_backups() {
        let read = |raw: &[u8]| FromBackup::read(&mut backup(raw));
        let error = |raw: &[u8]| read(raw).unwrap_err().to_string();
        let hp = read(&nand()).unwrap();
        let place = 12 * G.raw_block()..16 * G.raw_block();
        assert_eq!(changed_pages(&nand()[place], &hp.program.raw), [0, 2]);

        // This calculator, and others.
        let check = |uid, fcb: &Fcb| {
            let checked = hp.check_calculator(&G, uid, fcb);
            checked.map_err(|e| e.to_string())
        };
        assert_eq!(check(Some("0123456789ABCDEF"), &fcb()), Ok(()));
        assert_eq!(check(None, &fcb()), Ok(()));
        assert_eq!(
            check(Some("1111"), &fcb()).unwrap_err(),
            "the backup was made on another calculator (chip ID 0123456789ABCDEF, this one is \
             1111)."
        );
        let mut other = fcb();
        other.firmware[0].1 += 1;
        for uid in [None, Some("0123456789ABCDEF")] {
            let e = check(uid, &other).unwrap_err();
            assert!(e.contains("boot table is not the one"), "{e}");
            assert!(e.contains("`prime esc` adds the Esc check to it."), "{e}");
        }
        let mut larger = G;
        larger.blocks *= 2;
        assert!(hp.check_calculator(&larger, None, &fcb()).is_err());

        // Backups with no use here.
        for change in [
            |nand: &mut Geometry| nand.page_size = 4096,
            |nand: &mut Geometry| nand.oob_size = 128,
            |nand: &mut Geometry| nand.block_size *= 2,
        ] {
            let mut other = backup(&nand());
            change(&mut other.header.geometry);
            let e = FromBackup::read(&mut other).unwrap_err().to_string();
            assert_eq!(e, "the backup is not that of a G2's NAND");
        }
        for place in [(29 * 64, 200), (12 * 64, u32::MAX)] {
            let mut raw = nand();
            set_block(&mut raw, 0, &boot_table_block([place, FIRMWARE[1]]));
            assert_eq!(
                error(&raw),
                "the backup's boot table points beyond the NAND"
            );
        }
        let mut raw = nand();
        set_block(&mut raw, 12, &installed(&program(20, 7)));
        assert_eq!(
            error(&raw),
            "the boot program in the backup can't get the Esc check:\n\
             it is not HP's, but another program.\n\
             Use a backup from a time when the HP system was in the flash."
        );
        // HP's, but the place is taken: another backup is no help.
        let mut taken = hps_program();
        taken[PLACE.start] = 0;
        let mut raw = nand();
        set_block(&mut raw, 12, &installed(&taken));
        assert_eq!(
            error(&raw),
            "the boot program in the backup can't get the Esc check:\n\
             it uses the place where the Esc check would go."
        );
        let mut raw = nand();
        set_block(&mut raw, 7, &bad_block_list(&[14]));
        assert!(error(&raw).starts_with("blocks 14 are bad in the backup"));
        let mut raw = nand();
        raw[15 * G.raw_block() + 2048] = 0;
        assert!(error(&raw).starts_with("blocks 15 are bad in the backup"));
        let mut raw = nand();
        raw[..8 * G.raw_block()].fill(0xFF);
        assert!(error(&raw).starts_with("the backup's tables for the boot ROM: "));
        // Wrong bits anywhere would go into the flash: in its second block, and
        // in two pages of its last one.
        let mut raw = nand();
        raw[13 * G.raw_block() + 700] ^= 8;
        assert!(flat(&error(&raw)).contains("wrong bits, in 1 of its pages,"));
        raw[13 * G.raw_block() + 700] ^= 8;
        for page in [2, 7] {
            raw[(15 * 64 + page) * 2112 + 700] ^= 8;
        }
        let e = error(&raw);
        narrow(&e);
        assert_eq!(
            flat(&e),
            "HP's boot program in the backup reads with wrong bits, in 2 of its pages, and prime \
             can't correct them. Use another backup, if you have one. Or run `prime restore BACKUP \
             --only 12-15`: that puts HP's boot program back as it was. The calculator corrects a \
             few wrong bits in each page. Then `prime esc` adds the Esc check."
        );
        // After the program.
        let after = FIRMWARE[0].0 / 64 + 4;
        let mut raw = nand();
        raw[after as usize * G.raw_block() + 2048] = 0;
        assert!(read(&raw).is_ok());
    }

    /// What the command line can name: a backup, whole and undamaged, or
    /// something else.
    #[test]
    fn named_backup() {
        let dir = std::env::temp_dir().join(format!("prime-esc-backup-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("a backup.bin");
        let name = path.to_str();
        let raw = nand();
        let mut header = backup(&raw).header;
        header.sha256 = hex(&Sha256::digest(&raw));
        let write = |raw: &[u8]| fs::write(&path, [&header.to_bytes(), raw].concat()).unwrap();

        write(&raw);
        let mut found = super::backup(name).unwrap().unwrap();
        assert_eq!(found.header, header);
        assert!(FromBackup::read(&mut found).is_ok());

        let error = || super::backup(name).err().unwrap().to_string();
        let mut damaged = raw.clone();
        *damaged.last_mut().unwrap() ^= 1;
        write(&damaged);
        assert!(error().contains("its SHA-256 does not match"));
        write(&raw[1..]);
        assert!(error().ends_with("a backup.bin is incomplete or too long"));

        // Another file, no file, no name.
        fs::write(
            &path,
            [crate::flash::IVT_HEADER.as_slice(), &[0; 4096]].concat(),
        )
        .unwrap();
        for other in [name, dir.to_str(), Some("hello"), Some(""), None] {
            assert!(super::backup(other).unwrap().is_none(), "{other:?}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The real backup next to the tool, if there is one: HP's own boot
    /// program gets the check, and only two pages change.
    #[test]
    fn real_backup() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let backups = fs::read_dir(&dir).unwrap().filter_map(|entry| {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name.starts_with("hp-prime-backup-") && is_backup(&path)).then_some(path)
        });
        // The first one: it is from before any program of our own.
        let Some(path) = backups.min() else {
            eprintln!("no backup next to the tool, skipped");
            return;
        };
        let mut backup = Backup::open(&path).unwrap();
        let hp = FromBackup::read(&mut backup).unwrap().program;
        assert!(hp.known && hp.damaged.is_empty());
        let raw = backup.blocks(12, 62).unwrap();
        let pages = changed_pages(&raw, &hp.raw);
        assert!(pages == [0, 2] || pages.is_empty(), "{pages:?}");
    }

    #[test]
    fn texts() {
        narrow(&unknown(12));
        assert!(unknown(12).contains("`prime restore BACKUP --only 12`,"));
    }
}
