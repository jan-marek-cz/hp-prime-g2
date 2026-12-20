//! What `prime` on the computer and its helper on the calculator say to each
//! other over USB.
//!
//! The helper (`hp-prime-g2/helper`) is a program that `prime` starts from RAM
//! through the boot ROM's recovery mode. It reads the NAND without the ECC
//! (raw: data and spare bytes, exactly as they are on the chip) and sends it
//! to the computer. It shows up as a USB device with [`VID`]:[`PID`] and one
//! vendor interface: bulk OUT [`EP_OUT`] for commands, bulk IN [`EP_IN`] for
//! replies.
//!
//! - A command is [`COMMAND_LEN`] bytes, see [`Command`].
//! - Every reply starts with a [`Header`]. [`Command::Info`] adds an [`Info`]
//!   in the same transfer.
//! - [`Command::ReadBlocks`] then sends one transfer per block: the block's
//!   raw pages in order, each [`Geometry::raw_page`] bytes as on the chip,
//!   and a [`Trailer`] with a CRC-32 of them.
//! - Writing (since version 2) takes two commands: [`Command::Unlock`] with
//!   the chip's ID, and right after it one [`Command::EraseBlocks`] or
//!   [`Command::WriteBlocks`]. For each block of a write the computer sends
//!   one transfer, the raw pages and a [`WriteTrailer`], and the helper
//!   answers each block with a [`BlockResult`] before the next one comes.
//!   [`Command::CheckBlocks`] only reads the blocks' bad-block marks.
//!   `PLAN.md` in the repository has the safety rules this follows.
//! - A job that writes with several commands (an install, a restore) first
//!   names all its blocks with [`Command::Announce`] (since version 5): once
//!   it has erased one, the helper does not restart the calculator before
//!   each of them is written, whatever comes in between.
//! - Every transfer from the helper ends with a short packet, a zero-length
//!   one if needed. So the computer reads with a buffer that is larger than
//!   what it expects and a multiple of 512 bytes.
//! - The vendor request [`REQUEST_RESET`] on the control endpoint makes the
//!   helper drop what it is doing (a half-sent read, say, after `prime` was
//!   stopped) and wait for the next command.
//!
//! The helper's side is [`device::serve`], written against small traits so
//! that it is tested here, on the computer, with [`fake::FakeChip`] (feature
//! `fake`) in place of the NAND.

#![cfg_attr(not(any(test, feature = "fake")), no_std)]

pub mod device;
#[cfg(any(test, feature = "fake"))]
pub mod fake;

/// Changes whenever the protocol does. `prime` refuses a helper with another
/// version. 3: [`BlockResult::error`]. 4: [`Info::build`]. 5:
/// [`Command::Announce`] and [`Info::unfinished`].
pub const VERSION: u16 = 5;

/// pid.codes' test ID (1209:0001), for development only: it is shared by
/// everyone who tests something. A released `prime` needs its own product ID.
pub const VID: u16 = 0x1209;
pub const PID: u16 = 0x0001;
/// The helper's USB product string. Since [`VID`]:[`PID`] is pid.codes'
/// shared test ID, which anyone may give a device of theirs, `prime` also
/// checks this name to tell the helper from other test devices.
pub const PRODUCT: &str = "prime helper";
/// The vendor interface (class 0xFF) with the two bulk endpoints.
pub const INTERFACE: u8 = 0;
pub const EP_OUT: u8 = 0x01;
pub const EP_IN: u8 = 0x81;
/// Vendor request to the interface (bmRequestType 0x41, no data): drop the
/// current command and wait for a new one.
pub const REQUEST_RESET: u8 = 0x01;

pub const COMMAND_LEN: usize = 16;
pub const HEADER_LEN: usize = 16;
pub const INFO_LEN: usize = 64;
pub const TRAILER_LEN: usize = 16;
pub const WRITE_TRAILER_LEN: usize = 16;
pub const RESULT_LEN: usize = 28;

const COMMAND_MAGIC: [u8; 4] = *b"PRMC";
const HEADER_MAGIC: [u8; 4] = *b"PRMR";
const INFO_MAGIC: [u8; 4] = *b"PRMI";
const TRAILER_MAGIC: [u8; 4] = *b"PRMB";
const WRITE_TRAILER_MAGIC: [u8; 4] = *b"PRMD";
const RESULT_MAGIC: [u8; 4] = *b"PRMW";

/// How often the helper erases one block in one session, at most (`PLAN.md`
/// rule 6): a bug or a retry loop can't wear a block out.
pub const MAX_ERASES: u8 = 3;
/// Blocks 0 to `FCB_BLOCKS - 1` hold the boot ROM's table (FCB). They are
/// written only one at a time with [`WRITE_FCB`], never erased alone
/// (`PLAN.md` rule 5).
pub const FCB_BLOCKS: u32 = 4;
/// [`Command::WriteBlocks`] flag: the block is an FCB block (0-3).
pub const WRITE_FCB: u16 = 1;

/// The bad-block mark: byte `page_size` (the first spare byte, physical
/// byte 2048 here) of a raw page in chip order. A block is marked if it is
/// not 0xFF in page 0 or page 1.
pub fn mark(raw_page: &[u8], page_size: usize) -> u8 {
    raw_page[page_size]
}

/// Whether a raw page in chip order starts like the boot ROM's FCB as HP
/// wrote it on the G2: "FCB " at physical byte 36 and version 1 (00 00 00 01)
/// at byte 40.
pub fn fcb_signature(raw_page: &[u8]) -> bool {
    raw_page.len() >= 44 && raw_page[36..40] == *b"FCB " && raw_page[40..44] == [0, 0, 0, 1]
}

/// Why bytes could not be read as a command, header, info or trailer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Fewer bytes than the structure needs (or, for a command, not exactly
    /// [`COMMAND_LEN`]).
    Length(usize),
    /// The first four bytes are not the structure's magic.
    Magic,
    /// A command with an unknown number.
    Opcode(u32),
    /// A command with flags it does not have: the whole opcode word.
    Flags(u32),
}

fn word(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn put(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn check(bytes: &[u8], len: usize, magic: [u8; 4]) -> Result<(), Error> {
    if bytes.len() < len {
        Err(Error::Length(bytes.len()))
    } else if bytes[..4] != magic {
        Err(Error::Magic)
    } else {
        Ok(())
    }
}

/// What the computer asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Reply: a [`Header`] and an [`Info`].
    Info,
    /// Read `count` blocks from block `first` on, raw. Reply: a [`Header`]
    /// whose length is `count` × [`Geometry::chunk`], then one transfer per
    /// block.
    ReadBlocks { first: u32, count: u32 },
    /// Reply: a [`Header`]; then the helper restarts the calculator, so
    /// that the program in the flash starts.
    Restart,
    /// Allows exactly the next command, if it is [`Command::EraseBlocks`] or
    /// [`Command::WriteBlocks`]. `soc_uid` must be the calculator's
    /// ([`Info::soc_uid`]). Reply: a [`Header`], [`Status::Locked`] if the
    /// ID is wrong or writing is off.
    Unlock { soc_uid: u64 },
    /// Reads pages 0 and 1 of each block for their bad-block marks; writes
    /// nothing. Reply: a [`Header`] whose length is `count` ×
    /// [`RESULT_LEN`], then one [`BlockResult`] per block, one transfer
    /// each.
    CheckBlocks { first: u32, count: u32 },
    /// Erases `count` blocks from `first` on and checks they read 0xFF.
    /// Needs [`Command::Unlock`] right before. Reply: a [`Header`] whose
    /// length is `count` × [`RESULT_LEN`], then one [`BlockResult`] per
    /// block; the first failure ends the command, so fewer may come.
    EraseBlocks { first: u32, count: u32 },
    /// Writes `count` blocks from `first` on. Needs [`Command::Unlock`] right
    /// before. Reply: a [`Header`] whose length is `count` × [`RESULT_LEN`];
    /// then, for each block, the computer sends one transfer of
    /// [`Geometry::write_chunk`] bytes (the raw pages in chip order, then a
    /// [`WriteTrailer`]) and the helper answers with one [`BlockResult`]; the
    /// first failure ends the command, so fewer may come. `fcb`: the block
    /// is one of the boot ROM's FCB blocks ([`WRITE_FCB`]).
    WriteBlocks { first: u32, count: u32, fcb: bool },
    /// The computer is about to write `count` blocks from `first` on, with
    /// the others it announces, in as many commands as it likes: from the
    /// next erase on, they all count as unfinished ([`Status::Unfinished`]).
    /// Nothing happens to the NAND now, and no [`Command::Unlock`] is needed.
    /// Reply: a [`Header`].
    Announce { first: u32, count: u32 },
}

impl Command {
    pub fn encode(&self) -> [u8; COMMAND_LEN] {
        let (opcode, flags, a, b) = match *self {
            Command::Info => (1, 0, 0, 0),
            Command::ReadBlocks { first, count } => (2, 0, first, count),
            Command::Restart => (3, 0, 0, 0),
            Command::Unlock { soc_uid } => (4, 0, soc_uid as u32, (soc_uid >> 32) as u32),
            Command::CheckBlocks { first, count } => (5, 0, first, count),
            Command::EraseBlocks { first, count } => (6, 0, first, count),
            Command::WriteBlocks { first, count, fcb } => {
                (7, if fcb { WRITE_FCB } else { 0 }, first, count)
            }
            Command::Announce { first, count } => (8, 0, first, count),
        };
        let mut bytes = [0; COMMAND_LEN];
        bytes[..4].copy_from_slice(&COMMAND_MAGIC);
        put(&mut bytes, 4, opcode | (flags as u32) << 16);
        put(&mut bytes, 8, a);
        put(&mut bytes, 12, b);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Command, Error> {
        if bytes.len() != COMMAND_LEN {
            return Err(Error::Length(bytes.len()));
        }
        check(bytes, COMMAND_LEN, COMMAND_MAGIC)?;
        let (a, b) = (word(bytes, 8), word(bytes, 12));
        let whole = word(bytes, 4);
        let (opcode, flags) = (whole & 0xFFFF, (whole >> 16) as u16);
        // Only a write has a flag; anything else is refused, so that a flag
        // a newer `prime` means can't be ignored by mistake.
        let allowed = if opcode == 7 { WRITE_FCB } else { 0 };
        if flags & !allowed != 0 {
            return Err(Error::Flags(whole));
        }
        match opcode {
            1 => Ok(Command::Info),
            2 => Ok(Command::ReadBlocks { first: a, count: b }),
            3 => Ok(Command::Restart),
            4 => Ok(Command::Unlock {
                soc_uid: (b as u64) << 32 | a as u64,
            }),
            5 => Ok(Command::CheckBlocks { first: a, count: b }),
            6 => Ok(Command::EraseBlocks { first: a, count: b }),
            7 => Ok(Command::WriteBlocks {
                first: a,
                count: b,
                fcb: flags & WRITE_FCB != 0,
            }),
            8 => Ok(Command::Announce { first: a, count: b }),
            _ => Err(Error::Opcode(whole)),
        }
    }
}

/// How the helper took a command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// Not a command, or an unknown one.
    BadCommand,
    /// Blocks outside the NAND, or none.
    OutOfRange,
    /// The helper could not set up the NAND, see [`Info::nand_error`].
    NoNand,
    /// The helper's buffer is too small for a block of this NAND, or its
    /// NAND driver can't write.
    Internal,
    /// An erase or write without [`Command::Unlock`] right before it, or an
    /// unlock with the wrong chip ID.
    Locked,
    /// The block carries a bad-block mark (or its pages 0 and 1 could not be
    /// read): it is never erased or written (`PLAN.md` rule 4).
    MarkedBad,
    /// The block's transfer from the computer was cut short, or its
    /// [`WriteTrailer`] does not fit: wrong block, flags or CRC. Nothing was
    /// erased.
    BadTransfer,
    /// The chip reported a failed erase (status bit 0): the block went bad.
    EraseFailed,
    /// The chip reported a failed program (status bit 0): the block went bad.
    ProgramFailed,
    /// A page did not read back as it should (0xFF after an erase, the data
    /// after a program), twice; or the whole block's CRC was wrong.
    VerifyFailed,
    /// The block was erased [`MAX_ERASES`] times in this session already.
    TooManyErases,
    /// An erase or program did not finish: the chip stayed busy, or the
    /// NAND controller or its DMA failed ([`BlockResult::error`] has the NAND
    /// driver's code). The block's state is unknown: it must be erased and
    /// written again.
    Unknown,
    /// The chip's write protection did not follow the WP# pin as it did at
    /// the start (status bit 7). Writing is off until the helper restarts.
    WriteProtect,
    /// Blocks 0-3 (the FCB): written only one at a time with [`WRITE_FCB`],
    /// and only blocks 0-3 take that flag. Never erased alone.
    Reserved,
    /// [`Command::Restart`] refused: some blocks are unfinished, so the flash
    /// may hold a half-written program (`PLAN.md` rule 13). From the first
    /// erase of an erase or write command on, all blocks of that command
    /// count as unfinished, and so do those announced before it
    /// ([`Command::Announce`]), until an erase or write of each ends well, in
    /// this command or a later one.
    Unfinished,
    /// A number this version doesn't know.
    Other(u32),
}

impl Status {
    pub fn to_u32(self) -> u32 {
        match self {
            Status::Ok => 0,
            Status::BadCommand => 1,
            Status::OutOfRange => 2,
            Status::NoNand => 3,
            Status::Internal => 4,
            Status::Locked => 5,
            Status::MarkedBad => 6,
            Status::BadTransfer => 7,
            Status::EraseFailed => 8,
            Status::ProgramFailed => 9,
            Status::VerifyFailed => 10,
            Status::TooManyErases => 11,
            Status::Unknown => 12,
            Status::WriteProtect => 13,
            Status::Reserved => 14,
            Status::Unfinished => 15,
            Status::Other(n) => n,
        }
    }

    pub const fn from_u32(n: u32) -> Status {
        match n {
            0 => Status::Ok,
            1 => Status::BadCommand,
            2 => Status::OutOfRange,
            3 => Status::NoNand,
            4 => Status::Internal,
            5 => Status::Locked,
            6 => Status::MarkedBad,
            7 => Status::BadTransfer,
            8 => Status::EraseFailed,
            9 => Status::ProgramFailed,
            10 => Status::VerifyFailed,
            11 => Status::TooManyErases,
            12 => Status::Unknown,
            13 => Status::WriteProtect,
            14 => Status::Reserved,
            15 => Status::Unfinished,
            n => Status::Other(n),
        }
    }
}

/// The start of every reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub status: Status,
    /// Bytes that follow: [`INFO_LEN`] for [`Command::Info`] (in the same
    /// transfer); `count` × [`Geometry::chunk`] for [`Command::ReadBlocks`];
    /// `count` × [`RESULT_LEN`] for [`Command::CheckBlocks`],
    /// [`Command::EraseBlocks`] and [`Command::WriteBlocks`] (for an erase
    /// or write, at most that: results stop after the first block that
    /// fails); 0 for [`Command::Unlock`], [`Command::Announce`],
    /// [`Command::Restart`] and every refusal.
    pub length: u32,
}

impl Header {
    pub fn encode(&self) -> [u8; HEADER_LEN] {
        let mut bytes = [0; HEADER_LEN];
        bytes[..4].copy_from_slice(&HEADER_MAGIC);
        put(&mut bytes, 4, self.status.to_u32());
        put(&mut bytes, 8, self.length);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Header, Error> {
        check(bytes, HEADER_LEN, HEADER_MAGIC)?;
        Ok(Header {
            status: Status::from_u32(word(bytes, 4)),
            length: word(bytes, 8),
        })
    }
}

/// Size and layout of the NAND.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Geometry {
    /// Data bytes per page.
    pub page_size: u32,
    /// Spare (OOB) bytes per page.
    pub oob_size: u32,
    pub pages_per_block: u32,
    pub blocks: u32,
}

impl Geometry {
    /// Bytes of one raw page: data and spare.
    pub const fn raw_page(&self) -> usize {
        (self.page_size + self.oob_size) as usize
    }

    /// Bytes of one raw block.
    pub const fn raw_block(&self) -> usize {
        self.raw_page() * self.pages_per_block as usize
    }

    /// Bytes the helper sends for one block: its raw pages and a trailer.
    pub const fn chunk(&self) -> usize {
        self.raw_block() + TRAILER_LEN
    }

    /// Bytes the computer sends for one block of a write: its raw pages and
    /// a [`WriteTrailer`].
    pub const fn write_chunk(&self) -> usize {
        self.raw_block() + WRITE_TRAILER_LEN
    }

    pub const fn is_known(&self) -> bool {
        self.page_size > 0 && self.pages_per_block > 0 && self.blocks > 0
    }

    /// The layout from the chip's ID bytes (command 0x90), for the classic
    /// large-page chips that describe themselves in the fourth byte, like the
    /// Prime G2's Hynix H27U4G8F2DTR (`ad dc 90 95 ..`). `None` for anything
    /// else: a 16-bit bus, or a size this table doesn't know.
    pub fn from_id(id: &[u8]) -> Option<Geometry> {
        if id.len() < 4 {
            return None;
        }
        let mib: u32 = match id[1] {
            0xF1 | 0xA1 => 128,
            0xDA | 0xAA => 256,
            0xDC | 0xAC => 512,
            0xD3 | 0xA3 => 1024,
            0xD5 | 0xA5 => 2048,
            _ => return None,
        };
        let details = id[3];
        if details & 1 << 6 != 0 {
            return None; // 16-bit bus
        }
        let page_size = 1024u32 << (details & 3);
        let oob_size = (8u32 << (details >> 2 & 1)) * (page_size / 512);
        let block_size = (64 * 1024u32) << (details >> 4 & 3);
        let size = mib as u64 * 1024 * 1024;
        if block_size < 2 * page_size || !size.is_multiple_of(block_size as u64) {
            return None;
        }
        Some(Geometry {
            page_size,
            oob_size,
            pages_per_block: block_size / page_size,
            blocks: (size / block_size as u64) as u32,
        })
    }
}

/// What the helper found on the calculator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    /// The helper's [`VERSION`].
    pub version: u16,
    /// The bytes the NAND answered to command 0x90 (read ID).
    pub nand_id: [u8; 8],
    /// 0 when the NAND is ready; otherwise the helper could not set it up,
    /// and this is its error code (shown on the calculator's screen too).
    pub nand_error: u32,
    /// From [`Geometry::from_id`]; all zero if not known.
    pub geometry: Geometry,
    /// The NAND's status byte (command 0x70) after its reset. Bit 7 is
    /// clear while the chip is write protected, which the helper keeps it.
    pub nand_status: u8,
    /// The chip's unique ID, from the fuses: OCOTP_CFG0 and OCOTP_CFG1.
    pub ocotp_cfg0: u32,
    pub ocotp_cfg1: u32,
    /// The boot mode register SRC_SBMR2 and the reset reason SRC_SRSR, for
    /// finding out how the calculator got to recovery mode.
    pub sbmr2: u32,
    pub srsr: u32,
    /// Which sources the helper was built from: the first 8 bytes of their
    /// SHA-256 (`helper/sources.sh`), as `helper/build.sh` hands it to the
    /// build ([`build_id`]). All zero for a helper built otherwise. `prime`
    /// uses only a helper built from the same sources as the one it carries.
    pub build: [u8; 8],
    /// How many blocks are unfinished now ([`Status::Unfinished`]): if not 0,
    /// an earlier job stopped half way, and the helper won't restart the
    /// calculator.
    pub unfinished: u32,
}

impl Info {
    /// The chip ID as Linux prints it (`soc_uid`) and as backups store it:
    /// CFG1, then CFG0, in hex.
    pub fn soc_uid(&self) -> u64 {
        (self.ocotp_cfg1 as u64) << 32 | self.ocotp_cfg0 as u64
    }

    pub fn encode(&self) -> [u8; INFO_LEN] {
        let mut bytes = [0; INFO_LEN];
        bytes[..4].copy_from_slice(&INFO_MAGIC);
        bytes[4..6].copy_from_slice(&self.version.to_le_bytes());
        bytes[6] = self.nand_status;
        bytes[8..16].copy_from_slice(&self.nand_id);
        put(&mut bytes, 16, self.nand_error);
        put(&mut bytes, 20, self.geometry.page_size);
        put(&mut bytes, 24, self.geometry.oob_size);
        put(&mut bytes, 28, self.geometry.pages_per_block);
        put(&mut bytes, 32, self.geometry.blocks);
        put(&mut bytes, 36, self.ocotp_cfg0);
        put(&mut bytes, 40, self.ocotp_cfg1);
        put(&mut bytes, 44, self.sbmr2);
        put(&mut bytes, 48, self.srsr);
        bytes[52..60].copy_from_slice(&self.build);
        put(&mut bytes, 60, self.unfinished);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Info, Error> {
        check(bytes, INFO_LEN, INFO_MAGIC)?;
        let mut nand_id = [0; 8];
        nand_id.copy_from_slice(&bytes[8..16]);
        let mut build = [0; 8];
        build.copy_from_slice(&bytes[52..60]);
        Ok(Info {
            version: u16::from_le_bytes([bytes[4], bytes[5]]),
            nand_status: bytes[6],
            nand_id,
            nand_error: word(bytes, 16),
            geometry: Geometry {
                page_size: word(bytes, 20),
                oob_size: word(bytes, 24),
                pages_per_block: word(bytes, 28),
                blocks: word(bytes, 32),
            },
            ocotp_cfg0: word(bytes, 36),
            ocotp_cfg1: word(bytes, 40),
            sbmr2: word(bytes, 44),
            srsr: word(bytes, 48),
            build,
            unfinished: word(bytes, 60),
        })
    }
}

/// [`Info::build`] from the SHA-256 of the helper's sources in hex, as
/// `helper/sources.sh` prints it (64 digits): its first 8 bytes. All zero
/// without one, or for anything else.
pub const fn build_id(hex: Option<&str>) -> [u8; 8] {
    let mut id = [0; 8];
    let Some(hex) = hex else {
        return id;
    };
    let hex = hex.as_bytes();
    if hex.len() != 64 {
        return id;
    }
    let mut i = 0;
    while i < hex.len() {
        let Some(digit) = hex_digit(hex[i]) else {
            return [0; 8];
        };
        if i < 16 {
            id[i / 2] |= digit << (4 * (1 - i % 2));
        }
        i += 1;
    }
    id
}

const fn hex_digit(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    }
}

/// The end of a block transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trailer {
    pub block: u32,
    /// 0, or [`Trailer::read_error`] for the first page that could not be
    /// read. The bytes of such a page are 0xFF.
    pub status: u32,
    /// CRC-32 (as in zip and Ethernet) of the block's raw pages.
    pub crc: u32,
}

impl Trailer {
    /// The status for page `page` of the block (0-based) failing with the
    /// NAND driver's error `code` (not 0).
    pub fn read_error(page: u32, code: u16) -> u32 {
        (page + 1) << 16 | code as u32
    }

    /// The page and error code of a failed read: the inverse of
    /// [`Trailer::read_error`].
    pub fn failed_page(&self) -> Option<(u32, u16)> {
        (self.status != 0).then(|| ((self.status >> 16).saturating_sub(1), self.status as u16))
    }

    pub fn encode(&self) -> [u8; TRAILER_LEN] {
        let mut bytes = [0; TRAILER_LEN];
        bytes[..4].copy_from_slice(&TRAILER_MAGIC);
        put(&mut bytes, 4, self.block);
        put(&mut bytes, 8, self.status);
        put(&mut bytes, 12, self.crc);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Trailer, Error> {
        check(bytes, TRAILER_LEN, TRAILER_MAGIC)?;
        Ok(Trailer {
            block: word(bytes, 4),
            status: word(bytes, 8),
            crc: word(bytes, 12),
        })
    }
}

/// The end of a block the computer sends for [`Command::WriteBlocks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteTrailer {
    /// The block these pages are for. The helper writes them only there.
    pub block: u32,
    /// The command's flags ([`WRITE_FCB`]).
    pub flags: u32,
    /// See [`WriteTrailer::crc_of`].
    pub crc: u32,
}

impl WriteTrailer {
    /// The trailer for `pages` (a whole raw block in chip order).
    pub fn new(pages: &[u8], block: u32, flags: u32) -> WriteTrailer {
        let mut crc = Crc32::new();
        crc.update(pages);
        WriteTrailer {
            block,
            flags,
            crc: WriteTrailer::crc_of(crc, block, flags),
        }
    }

    /// The CRC-32 of the pages (already in `pages`), then the block number
    /// and the flags as little-endian words: so that a block's data can't
    /// pass for another block's.
    pub fn crc_of(mut pages: Crc32, block: u32, flags: u32) -> u32 {
        pages.update(&block.to_le_bytes());
        pages.update(&flags.to_le_bytes());
        pages.finish()
    }

    pub fn encode(&self) -> [u8; WRITE_TRAILER_LEN] {
        let mut bytes = [0; WRITE_TRAILER_LEN];
        bytes[..4].copy_from_slice(&WRITE_TRAILER_MAGIC);
        put(&mut bytes, 4, self.block);
        put(&mut bytes, 8, self.flags);
        put(&mut bytes, 12, self.crc);
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<WriteTrailer, Error> {
        check(bytes, WRITE_TRAILER_LEN, WRITE_TRAILER_MAGIC)?;
        Ok(WriteTrailer {
            block: word(bytes, 4),
            flags: word(bytes, 8),
            crc: word(bytes, 12),
        })
    }
}

/// [`BlockResult::bits`]: page 0 starts like an FCB ([`fcb_signature`]).
pub const RESULT_FCB: u8 = 1;
/// [`BlockResult::bits`]: page 0 or 1 could not be read (counts as marked).
pub const RESULT_UNREADABLE: u8 = 2;

/// The helper's answer for one block of [`Command::CheckBlocks`],
/// [`Command::EraseBlocks`] or [`Command::WriteBlocks`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BlockResult {
    pub block: u32,
    /// [`Status::Ok`]; for a check also [`Status::MarkedBad`].
    pub status: Status,
    /// The page (0-based, in the block) the failure is about, if any.
    pub page: Option<u16>,
    /// The NAND's status byte after the last erase or program (0 if none).
    pub nand_status: u8,
    /// Erases of this block in this session, this one included.
    pub erases: u8,
    /// The bad-block mark bytes of pages 0 and 1 ([`mark`]), as read before
    /// anything was done to the block.
    pub marks: [u8; 2],
    /// [`RESULT_FCB`], [`RESULT_UNREADABLE`].
    pub bits: u8,
    /// For a write: the [`WriteTrailer::crc_of`] of the block as read back
    /// at the end; it equals the trailer's when all went well. Else 0.
    pub crc: u32,
    /// The NAND driver's error code (not 0) when one of its calls failed:
    /// the erase or program of [`Status::Unknown`], the read of page 0 or 1
    /// of [`RESULT_UNREADABLE`], or the last read of the page of
    /// [`Status::VerifyFailed`]. The helper's `nand::describe` says what each
    /// code means. Else 0.
    pub error: u16,
}

impl BlockResult {
    /// A block that carries a bad-block mark, or whose pages 0 and 1 could
    /// not be read.
    pub fn marked(&self) -> bool {
        self.marks != [0xFF, 0xFF] || self.bits & RESULT_UNREADABLE != 0
    }

    pub fn encode(&self) -> [u8; RESULT_LEN] {
        let mut bytes = [0; RESULT_LEN];
        bytes[..4].copy_from_slice(&RESULT_MAGIC);
        put(&mut bytes, 4, self.block);
        put(&mut bytes, 8, self.status.to_u32());
        bytes[12..14].copy_from_slice(&self.page.unwrap_or(u16::MAX).to_le_bytes());
        bytes[14] = self.nand_status;
        bytes[15] = self.erases;
        bytes[16] = self.marks[0];
        bytes[17] = self.marks[1];
        bytes[18] = self.bits;
        put(&mut bytes, 20, self.crc);
        bytes[24..26].copy_from_slice(&self.error.to_le_bytes());
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<BlockResult, Error> {
        check(bytes, RESULT_LEN, RESULT_MAGIC)?;
        let page = u16::from_le_bytes([bytes[12], bytes[13]]);
        Ok(BlockResult {
            block: word(bytes, 4),
            status: Status::from_u32(word(bytes, 8)),
            page: (page != u16::MAX).then_some(page),
            nand_status: bytes[14],
            erases: bytes[15],
            marks: [bytes[16], bytes[17]],
            bits: bytes[18],
            crc: word(bytes, 20),
            error: u16::from_le_bytes([bytes[24], bytes[25]]),
        })
    }
}

/// CRC-32 (IEEE 802.3, reflected, as in zip), in pieces.
#[derive(Clone, Copy, Debug)]
pub struct Crc32(u32);

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ c >> 1
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

impl Crc32 {
    pub const fn new() -> Crc32 {
        Crc32(0xFFFF_FFFF)
    }

    pub fn update(&mut self, data: &[u8]) {
        let mut c = self.0;
        for &byte in data {
            c = CRC_TABLE[((c ^ byte as u32) & 0xFF) as usize] ^ c >> 8;
        }
        self.0 = c;
    }

    pub fn finish(self) -> u32 {
        !self.0
    }
}

impl Default for Crc32 {
    fn default() -> Crc32 {
        Crc32::new()
    }
}

pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(data);
    crc.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `helper/sources.sh` prints 64 lowercase hex digits; anything else
    /// gives no build ID.
    #[test]
    fn build_ids() {
        let hash = "0bc1feed744db75aa0189141e94b1f53035db7246dc4d7a96f97bf137c4a0216";
        let id = [0x0b, 0xc1, 0xfe, 0xed, 0x74, 0x4d, 0xb7, 0x5a];
        assert_eq!(build_id(Some(hash)), id);
        // In a const, as the helper takes it.
        const LAST: [u8; 8] = build_id(Some(
            "ff000000000000000000000000000000000000000000000000000000000000a9",
        ));
        assert_eq!(LAST, [0xff, 0, 0, 0, 0, 0, 0, 0]);
        let upper = hash.to_uppercase();
        let longer = format!("{hash}0");
        let not_hex = format!("{}g", &hash[..63]);
        let early = format!("x{}", &hash[1..]);
        for wrong in [
            None,
            Some(""),
            Some(&hash[..63]),
            Some(upper.as_str()),
            Some(longer.as_str()),
            Some(not_hex.as_str()),
            Some(early.as_str()),
        ] {
            assert_eq!(build_id(wrong), [0; 8], "{wrong:?}");
        }
    }

    #[test]
    fn commands() {
        for command in [
            Command::Info,
            Command::ReadBlocks {
                first: 7,
                count: 4089,
            },
            Command::Restart,
            Command::Unlock {
                soc_uid: 0x0123_4567_89AB_CDEF,
            },
            Command::CheckBlocks {
                first: 1215,
                count: 1,
            },
            Command::EraseBlocks {
                first: 2000,
                count: 3,
            },
            Command::WriteBlocks {
                first: 12,
                count: 2,
                fcb: false,
            },
            Command::WriteBlocks {
                first: 0,
                count: 1,
                fcb: true,
            },
            Command::Announce {
                first: 13,
                count: 61,
            },
        ] {
            assert_eq!(Command::decode(&command.encode()), Ok(command));
        }
        // The chip ID goes in as Info builds it: CFG0 first, then CFG1.
        let unlock = Command::Unlock {
            soc_uid: 0x0123_4567_89AB_CDEF,
        }
        .encode();
        assert_eq!(
            &unlock[4..16],
            b"\x04\0\0\0\xEF\xCD\xAB\x89\x67\x45\x23\x01"
        );
        // A flag only where it belongs.
        let fcb = Command::WriteBlocks {
            first: 0,
            count: 1,
            fcb: true,
        }
        .encode();
        assert_eq!(&fcb[4..8], b"\x07\0\x01\0");
        let mut flagged = Command::EraseBlocks { first: 0, count: 1 }.encode();
        flagged[6] = 1;
        assert_eq!(Command::decode(&flagged), Err(Error::Flags(0x0001_0006)));
        let mut flagged = Command::Announce { first: 0, count: 1 }.encode();
        assert_eq!(&flagged[4..8], b"\x08\0\0\0");
        flagged[6] = 1;
        assert_eq!(Command::decode(&flagged), Err(Error::Flags(0x0001_0008)));
        let mut unknown_flag = fcb;
        unknown_flag[6] = 2;
        assert_eq!(
            Command::decode(&unknown_flag),
            Err(Error::Flags(0x0002_0007))
        );
        let bytes = Command::ReadBlocks { first: 1, count: 2 }.encode();
        assert_eq!(&bytes[..8], b"PRMC\x02\0\0\0");
        assert_eq!(Command::decode(&bytes[..15]), Err(Error::Length(15)));
        assert_eq!(Command::decode(&[0; 17]), Err(Error::Length(17)));
        assert_eq!(Command::decode(&[0; 16]), Err(Error::Magic));
        let mut unknown = bytes;
        unknown[4] = 9;
        assert_eq!(Command::decode(&unknown), Err(Error::Opcode(9)));
    }

    #[test]
    fn header_info_trailer() {
        for status in [Status::Ok, Status::NoNand, Status::Other(77)] {
            let header = Header {
                status,
                length: 123,
            };
            assert_eq!(Header::decode(&header.encode()), Ok(header));
        }
        let info = Info {
            version: VERSION,
            nand_id: [0xad, 0xdc, 0x90, 0x95, 0x56, 0, 0, 0],
            nand_error: 0,
            geometry: Geometry::from_id(&[0xad, 0xdc, 0x90, 0x95]).unwrap(),
            nand_status: 0x60,
            ocotp_cfg0: 0x89AB_CDEF,
            ocotp_cfg1: 0x0123_4567,
            sbmr2: 0x0200_0001,
            srsr: 0x11,
            build: [0x0b, 0xc1, 0xfe, 0xed, 0x74, 0x4d, 0xb7, 0x5a],
            unfinished: 0x0102,
        };
        let bytes = info.encode();
        assert_eq!(bytes[52..60], info.build);
        assert_eq!(bytes[60..], [2, 1, 0, 0]);
        assert_eq!(Info::decode(&bytes), Ok(info));
        assert_eq!(Info::decode(&bytes[..63]), Err(Error::Length(63)));
        assert_eq!(format!("{:016X}", info.soc_uid()), "0123456789ABCDEF");
        let trailer = Trailer {
            block: 4095,
            status: Trailer::read_error(63, 2),
            crc: 0xDEAD_BEEF,
        };
        assert_eq!(Trailer::decode(&trailer.encode()), Ok(trailer));
        assert_eq!(trailer.failed_page(), Some((63, 2)));
        assert_eq!(
            Trailer {
                status: 0,
                ..trailer
            }
            .failed_page(),
            None
        );
        assert_eq!(
            Trailer::decode(
                &Header {
                    status: Status::Ok,
                    length: 0
                }
                .encode()
            ),
            Err(Error::Magic)
        );
    }

    #[test]
    fn write_trailer_and_result() {
        let pages: Vec<u8> = (0..135_168u32).map(|i| (i * 7) as u8).collect();
        let trailer = WriteTrailer::new(&pages, 2000, 0);
        assert_eq!(WriteTrailer::decode(&trailer.encode()), Ok(trailer));
        // The CRC covers the block number and the flags too.
        assert_ne!(trailer.crc, WriteTrailer::new(&pages, 2001, 0).crc);
        assert_ne!(trailer.crc, WriteTrailer::new(&pages, 2000, 1).crc);
        let mut whole = pages.clone();
        whole.extend(2000u32.to_le_bytes());
        whole.extend(0u32.to_le_bytes());
        assert_eq!(trailer.crc, crc32(&whole));
        assert_eq!(
            WriteTrailer::decode(
                &Trailer {
                    block: 1,
                    status: 0,
                    crc: 2
                }
                .encode()
            ),
            Err(Error::Magic)
        );

        let result = BlockResult {
            block: 1215,
            status: Status::MarkedBad,
            page: Some(63),
            nand_status: 0xE0,
            erases: 2,
            marks: [0x00, 0xFF],
            bits: RESULT_FCB,
            crc: 0xDEAD_BEEF,
            error: 0x1234,
        };
        assert_eq!(BlockResult::decode(&result.encode()), Ok(result));
        assert_eq!(&result.encode()[24..], [0x34, 0x12, 0, 0]);
        assert!(result.marked());
        let clean = BlockResult {
            page: None,
            marks: [0xFF, 0xFF],
            bits: 0,
            ..result
        };
        assert_eq!(BlockResult::decode(&clean.encode()), Ok(clean));
        assert!(!clean.marked());
        assert!(
            BlockResult {
                bits: RESULT_UNREADABLE,
                ..clean
            }
            .marked()
        );
        for n in 0..16 {
            assert_eq!(
                Status::from_u32(Status::from_u32(n).to_u32()),
                Status::from_u32(n)
            );
        }
        assert_eq!(Status::from_u32(14), Status::Reserved);
        assert_eq!(Status::from_u32(15), Status::Unfinished);
        assert_eq!(Status::from_u32(16), Status::Other(16));
    }

    #[test]
    fn marks_and_fcb() {
        let mut page = vec![0xFFu8; 2112];
        assert_eq!(mark(&page, 2048), 0xFF);
        page[2048] = 0;
        assert_eq!(mark(&page, 2048), 0);
        assert!(!fcb_signature(&page));
        page[36..40].copy_from_slice(b"FCB ");
        page[40..44].copy_from_slice(&[0, 0, 0, 1]);
        assert!(fcb_signature(&page));
        page[43] = 2;
        assert!(!fcb_signature(&page));
        assert!(!fcb_signature(&page[..40]));
    }

    #[test]
    fn geometry() {
        // The Prime G2's Hynix H27U4G8F2DTR-BC, as Linux reported it:
        // 512 MiB, 2048-byte pages, 64 spare bytes, 128 KiB blocks.
        let g = Geometry::from_id(&[0xad, 0xdc, 0x90, 0x95, 0x56]).unwrap();
        assert_eq!(
            g,
            Geometry {
                page_size: 2048,
                oob_size: 64,
                pages_per_block: 64,
                blocks: 4096
            }
        );
        assert_eq!(g.raw_page(), 2112);
        assert_eq!(g.raw_block(), 135_168);
        assert_eq!(g.chunk(), 135_184);
        assert_eq!(g.write_chunk(), 135_184);
        assert_eq!(g.raw_block() as u64 * g.blocks as u64, 553_648_128);
        assert!(Geometry::from_id(&[0xad, 0xdc, 0x90, 0xd5]).is_none()); // 16 bit
        assert!(Geometry::from_id(&[0xff, 0xff, 0xff, 0xff]).is_none());
        assert!(Geometry::from_id(&[0, 0, 0, 0]).is_none());
        assert!(Geometry::from_id(&[0xad, 0xdc]).is_none());
        assert!(!Geometry::default().is_known());
    }

    #[test]
    fn crc() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
        let mut pieces = Crc32::new();
        pieces.update(b"1234");
        pieces.update(b"56789");
        assert_eq!(pieces.finish(), 0xCBF4_3926);
    }
}
