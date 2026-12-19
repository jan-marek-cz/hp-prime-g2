//! The backup file and how to compare it with the calculator.
//!
//! A backup file is a 4 KiB text header followed by the NAND contents exactly
//! as `nanddump --noecc --oob` gives them on the helper Linux: for every page
//! its 2048 data bytes, then its 64 OOB bytes. Without ECC, so the parity
//! bytes of HP's firmware are copied too and come back unchanged.
//!
//! Linux reorders the bytes of a raw page (data first, ECC to the OOB). The
//! same Linux writes them back, so a restore is bit for bit. It also means the
//! bad block marker, physically at byte 2048, is the first OOB byte here.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::Result;
use crate::util::hex;

const MAGIC: &str = "HP Prime G2 NAND backup";
const VERSION: &str = "1";
pub const HEADER_SIZE: usize = 4096;

/// Pages whose raw contents differ in this many bits or fewer count as equal.
/// Raw reads have the odd flipped bit, which the ECC of the firmware corrects.
pub const NOISE_BITS: u32 = 2;

/// Size and layout of the NAND, as Linux reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub page_size: u32,
    pub oob_size: u32,
    pub block_size: u32,
    pub blocks: u32,
}

impl Geometry {
    pub fn pages_per_block(&self) -> u32 {
        self.block_size / self.page_size
    }

    /// Bytes of one page in a dump: data and OOB.
    pub fn raw_page(&self) -> usize {
        (self.page_size + self.oob_size) as usize
    }

    /// Bytes of one block in a dump.
    pub fn raw_block(&self) -> usize {
        self.raw_page() * self.pages_per_block() as usize
    }

    /// Bytes of the whole NAND in a dump.
    pub fn raw_size(&self) -> u64 {
        self.raw_block() as u64 * self.blocks as u64
    }

    /// Offset of a block on the NAND, counting data bytes only, as Linux does.
    pub fn offset(&self, block: u32) -> u64 {
        block as u64 * self.block_size as u64
    }

    /// Itself, if it is a layout a NAND can have.
    pub fn check(self) -> Result<Self> {
        let sane = self.page_size >= 512
            && self.page_size.is_power_of_two()
            && self.oob_size > 0
            && self.block_size.is_multiple_of(self.page_size)
            && self.pages_per_block() >= 2
            && self.blocks > 0;
        if sane {
            Ok(self)
        } else {
            Err(format!("unexpected NAND layout: {self:?}").into())
        }
    }
}

/// The facts the helper Linux collects (`check.sh`): `key: value` lines,
/// some keys more than once.
#[derive(Debug, Default)]
pub struct Info {
    values: BTreeMap<String, Vec<String>>,
}

impl Info {
    pub fn parse(text: &str) -> Info {
        let mut info = Info::default();
        for line in text.lines() {
            if let Some((key, value)) = line.split_once(':') {
                info.values
                    .entry(key.trim().to_owned())
                    .or_default()
                    .push(value.trim().to_owned());
            }
        }
        info
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.values.get(key)?.first().map(String::as_str)
    }

    pub fn all(&self, key: &str) -> &[String] {
        self.values.get(key).map(Vec::as_slice).unwrap_or_default()
    }

    fn number(&self, key: &str) -> Result<u64> {
        let value = self.get(key).ok_or(format!("`{key}` is missing"))?;
        Ok(value
            .parse()
            .map_err(|_| format!("`{key}: {value}` is not a number"))?)
    }

    /// The NAND layout. Also makes sure `/dev/mtd0` is the whole chip.
    pub fn geometry(&self) -> Result<Geometry> {
        match self.get("mtd-count") {
            Some("1") => {}
            None | Some("" | "0") => return Err("the helper Linux found no NAND".into()),
            Some(_) => {
                return Err("Linux split the NAND into partitions, so /dev/mtd0 \
                            is not the whole chip"
                    .into());
            }
        }
        let size = self.number("mtd-size")?;
        let block_size = self.number("block-size")?;
        let blocks = size / block_size.max(1);
        let geometry = Geometry {
            page_size: self.number("page-size")? as u32,
            oob_size: self.number("oob-size")? as u32,
            block_size: block_size as u32,
            blocks: blocks as u32,
        }
        .check()?;
        if geometry.offset(geometry.blocks) != size {
            return Err(format!("the NAND size {size} is not a whole number of blocks").into());
        }
        Ok(geometry)
    }

    /// The chip's unique ID, if Linux shows it.
    pub fn soc_uid(&self) -> Option<&str> {
        self.get("soc-uid")
            .filter(|uid| *uid != "unknown" && !uid.chars().all(|c| c == '0'))
    }

    /// The blocks Linux treats as bad, from its "Bad eraseblock N at ..." lines.
    pub fn bad_blocks(&self) -> Vec<u32> {
        let mut blocks: Vec<u32> = self
            .all("kernel")
            .iter()
            .filter_map(|line| {
                let rest = &line[line.find("Bad eraseblock ")? + "Bad eraseblock ".len()..];
                rest.split_whitespace().next()?.parse().ok()
            })
            .collect();
        blocks.sort_unstable();
        blocks.dedup();
        blocks
    }
}

/// The text header at the start of a backup file.
#[derive(Debug, PartialEq, Eq)]
pub struct Header {
    pub geometry: Geometry,
    pub created: String,
    pub soc_uid: Option<String>,
    /// SHA-256 of everything after the header.
    pub sha256: String,
    /// Free text: what made the backup, what Linux said about the NAND.
    pub notes: Vec<(String, String)>,
}

impl Header {
    pub fn to_bytes(&self) -> Vec<u8> {
        let g = &self.geometry;
        let mut text = format!(
            "{MAGIC}\n\
             version: {VERSION}\n\
             created: {}\n\
             page-size: {}\n\
             oob-size: {}\n\
             block-size: {}\n\
             blocks: {}\n\
             soc-uid: {}\n\
             data-offset: {HEADER_SIZE}\n\
             data-size: {}\n\
             data-sha256: {}\n",
            self.created,
            g.page_size,
            g.oob_size,
            g.block_size,
            g.blocks,
            self.soc_uid.as_deref().unwrap_or("unknown"),
            g.raw_size(),
            self.sha256,
        );
        for (key, value) in &self.notes {
            let line = format!("{key}: {value}\n");
            // Leave room for the closing empty line.
            if text.len() + line.len() < HEADER_SIZE - 1 {
                text += &line;
            }
        }
        text.push('\n');
        let mut bytes = text.into_bytes();
        bytes.resize(HEADER_SIZE, 0);
        bytes
    }

    pub fn parse(bytes: &[u8]) -> Result<Header> {
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let text = std::str::from_utf8(&bytes[..end]).map_err(|_| "not a backup file")?;
        let mut lines = text.lines();
        if lines.next() != Some(MAGIC) {
            return Err("not a backup file made by `prime backup`".into());
        }
        let info = Info::parse(text);
        if info.get("version") != Some(VERSION) {
            return Err("this backup file has a newer format, update `prime`".into());
        }
        let geometry = Geometry {
            page_size: info.number("page-size")? as u32,
            oob_size: info.number("oob-size")? as u32,
            block_size: info.number("block-size")? as u32,
            blocks: info.number("blocks")? as u32,
        }
        .check()?;
        if info.number("data-offset")? != HEADER_SIZE as u64
            || info.number("data-size")? != geometry.raw_size()
        {
            return Err("the backup header does not match its NAND layout".into());
        }
        let known = [
            "version",
            "created",
            "page-size",
            "oob-size",
            "block-size",
            "blocks",
            "soc-uid",
            "data-offset",
            "data-size",
            "data-sha256",
        ];
        let notes = text
            .lines()
            .skip(1)
            .filter_map(|line| line.split_once(':'))
            .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
            .filter(|(key, _)| !known.contains(&key.as_str()))
            .collect();
        Ok(Header {
            geometry,
            created: info.get("created").unwrap_or_default().to_owned(),
            soc_uid: info.soc_uid().map(str::to_owned),
            sha256: info
                .get("data-sha256")
                .ok_or("`data-sha256` is missing")?
                .to_owned(),
            notes,
        })
    }
}

/// A backup file: its header, and access to its blocks. `F` is the file, or
/// in the tests a copy in memory.
pub struct Backup<F = File> {
    file: F,
    pub header: Header,
}

impl Backup {
    pub fn open(path: &Path) -> Result<Backup> {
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
}

impl<F: Read + Seek> Backup<F> {
    /// The backup in `file`, which has this header.
    #[cfg(test)]
    pub fn new(file: F, header: Header) -> Backup<F> {
        Backup { file, header }
    }

    /// Compare the data with the SHA-256 in the header.
    pub fn check(&mut self) -> Result<()> {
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
    pub fn blocks(&mut self, first: u32, count: u32) -> Result<Vec<u8>> {
        let geometry = self.header.geometry;
        let mut data = vec![0; geometry.raw_block() * count as usize];
        self.file.seek(SeekFrom::Start(
            HEADER_SIZE as u64 + geometry.raw_block() as u64 * first as u64,
        ))?;
        self.file.read_exact(&mut data)?;
        Ok(data)
    }
}

/// The blocks where the boot ROM looks for its table, the FCB: four copies,
/// as HP and NXP's `kobs-ng` write them. The raw FCB pages have 0x00 where
/// Linux expects the bad block marker, so Linux treats these blocks as bad and
/// will not erase them; U-Boot's `nand scrub` does. (The next table, the DBBT
/// in blocks 4-7, has normal markers.)
pub const FCB_BLOCKS: std::ops::Range<u32> = 0..4;

/// How a block on the calculator compares with the backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// Equal, apart from at most `noisy_pages` pages with a flipped bit or two.
    Same { noisy_pages: u32 },
    /// Changed, and Linux can write it back.
    Changed,
    /// Changed, but Linux treats the block as bad and will not erase it.
    Stuck,
}

pub fn compare_block(geometry: &Geometry, current: &[u8], backup: &[u8]) -> Block {
    let mut noisy_pages = 0;
    for (now, then) in current
        .chunks(geometry.raw_page())
        .zip(backup.chunks(geometry.raw_page()))
    {
        let bits = differing_bits(now, then);
        if bits > NOISE_BITS {
            return if linux_bad(geometry, current) {
                Block::Stuck
            } else {
                Block::Changed
            };
        }
        noisy_pages += (bits > 0) as u32;
    }
    Block::Same { noisy_pages }
}

pub fn differing_bits(a: &[u8], b: &[u8]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Whether Linux will skip this block as bad: the marker (the first OOB byte)
/// of its first or second page is not 0xFF.
pub fn linux_bad(geometry: &Geometry, block: &[u8]) -> bool {
    (0..2).any(|page| block[page * geometry.raw_page() + geometry.page_size as usize] != 0xFF)
}

/// A piece of work for the restore: consecutive blocks, at most `MAX_RUN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub first: u32,
    pub count: u32,
    /// The backup has nothing but 0xFF there: erasing is enough.
    pub erase_only: bool,
}

/// 32 MiB of data per run, so that a run fits into the helper Linux's RAM.
pub const MAX_RUN: u32 = 256;

/// Group the blocks to restore. `blocks` must be sorted; `erased(block)` says
/// whether the backup has only 0xFF in that block.
pub fn plan_runs(blocks: &[u32], erased: impl Fn(u32) -> bool) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    for &block in blocks {
        let erase_only = erased(block);
        match runs.last_mut() {
            Some(run)
                if run.first + run.count == block
                    && run.erase_only == erase_only
                    && run.count < MAX_RUN =>
            {
                run.count += 1
            }
            _ => runs.push(Run {
                first: block,
                count: 1,
                erase_only,
            }),
        }
    }
    runs
}

/// Blocks as runs of consecutive ones, in the order given: first and count,
/// at most `max` blocks each.
pub fn consecutive(blocks: &[u32], max: u32) -> Vec<(u32, u32)> {
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for &block in blocks {
        match runs.last_mut() {
            Some((first, count)) if *first + *count == block && *count < max => *count += 1,
            _ => runs.push((block, 1)),
        }
    }
    runs
}

/// Read a list of blocks like "0-3, 7": sorted, without repeats.
pub fn parse_block_list(text: &str) -> Result<Vec<u32>> {
    let mut blocks = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let number = |s: &str| -> Result<u32> {
            Ok(s.trim()
                .parse()
                .map_err(|_| format!("`{part}` is not a block number or range like 0-3"))?)
        };
        let (first, last) = match part.split_once('-') {
            Some((a, b)) => (number(a)?, number(b)?),
            None => (number(part)?, number(part)?),
        };
        if first > last {
            return Err(format!("`{part}`: the range goes backwards").into());
        }
        blocks.extend(first..=last);
    }
    if blocks.is_empty() {
        return Err("no blocks given".into());
    }
    blocks.sort_unstable();
    blocks.dedup();
    Ok(blocks)
}

/// "3, 7-9, 12" for a sorted list of block numbers.
pub fn block_list(blocks: &[u32]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < blocks.len() {
        let mut j = i;
        while j + 1 < blocks.len() && blocks[j + 1] == blocks[j] + 1 {
            j += 1;
        }
        parts.push(if i == j {
            blocks[i].to_string()
        } else {
            format!("{}-{}", blocks[i], blocks[j])
        });
        i = j + 1;
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: Geometry = Geometry {
        page_size: 2048,
        oob_size: 64,
        block_size: 128 * 1024,
        blocks: 4096,
    };

    fn block(fill: u8) -> Vec<u8> {
        vec![fill; G.raw_block()]
    }

    #[test]
    fn geometry_of_the_prime() {
        assert_eq!(G.pages_per_block(), 64);
        assert_eq!(G.raw_block(), 135_168);
        assert_eq!(G.raw_size(), 553_648_128);
        assert_eq!(G.offset(1), 0x20000);
    }

    #[test]
    fn info_from_helper() {
        let info = Info::parse(
            "mtd-count: 1\nmtd-name: gpmi-nand\nmtd-size: 536870912\npage-size: 2048\n\
             oob-size: 64\nblock-size: 131072\nsoc-uid: 0123456789ABCDEF\n\
             kernel: nand: device found\nkernel: nand: 512 MiB, SLC\n",
        );
        assert_eq!(info.geometry().unwrap(), G);
        assert_eq!(info.soc_uid(), Some("0123456789ABCDEF"));
        assert_eq!(info.all("kernel").len(), 2);
        assert_eq!(info.bad_blocks(), []);
    }

    #[test]
    fn bad_blocks_from_the_kernel_log() {
        let info = Info::parse(
            "kernel: [    4.598594] Scanning device for bad blocks\n\
             kernel: [    4.604437] Bad eraseblock 0 at 0x000000000000\n\
             kernel: [    4.610739] Bad eraseblock 1 at 0x000000020000\n\
             kernel: [    5.186190] Bad eraseblock 3592 at 0x00001c100000\n\
             kernel: [    5.273415] gpmi-nand 1806000.gpmi-nand: driver registered.\n",
        );
        assert_eq!(info.bad_blocks(), [0, 1, 3592]);
    }

    #[test]
    fn block_lists() {
        assert_eq!(parse_block_list("0-3").unwrap(), [0, 1, 2, 3]);
        assert_eq!(parse_block_list(" 7, 0-1,1 ").unwrap(), [0, 1, 7]);
        assert!(parse_block_list("").is_err());
        assert!(parse_block_list("3-1").is_err());
        assert!(parse_block_list("x").is_err());
        assert_eq!(block_list(&parse_block_list("0-3,5").unwrap()), "0-3, 5");
    }

    #[test]
    fn runs_of_blocks() {
        assert_eq!(
            consecutive(&[0, 1, 2, 3, 1215, 1664, 1665, 4095], u32::MAX),
            [(0, 4), (1215, 1), (1664, 2), (4095, 1)]
        );
        // At most 3 in a run, and in the order given.
        assert_eq!(
            consecutive(&[13, 14, 15, 16, 20, 12], 3),
            [(13, 3), (16, 1), (20, 1), (12, 1)]
        );
        assert_eq!(consecutive(&[], 3), []);
    }

    #[test]
    fn partitions_are_refused() {
        let info = Info::parse(
            "mtd-count: 5\nmtd-size: 4194304\npage-size: 2048\noob-size: 64\nblock-size: 131072\n",
        );
        assert!(info.geometry().is_err());
    }

    #[test]
    fn header_round_trip() {
        let header = Header {
            geometry: G,
            created: "2026-12-18 09:00 UTC".into(),
            soc_uid: Some("ABC".into()),
            sha256: "00ff".into(),
            notes: vec![
                ("kernel".into(), "nand: x".into()),
                ("kernel".into(), "nand: y".into()),
            ],
        };
        let bytes = header.to_bytes();
        assert_eq!(bytes.len(), HEADER_SIZE);
        assert_eq!(Header::parse(&bytes).unwrap(), header);
        assert!(Header::parse(&[0; HEADER_SIZE]).is_err());
    }

    #[test]
    fn long_notes_are_cut() {
        let header = Header {
            geometry: G,
            created: String::new(),
            soc_uid: None,
            sha256: String::new(),
            notes: vec![("kernel".into(), "x".repeat(100)); 100],
        };
        let parsed = Header::parse(&header.to_bytes()).unwrap();
        assert!(parsed.notes.len() < 100);
    }

    #[test]
    fn comparing() {
        // Some data, with good block markers.
        let mut backup = block(0x5A);
        for page in 0..2 {
            backup[page * G.raw_page() + 2048] = 0xFF;
        }
        assert_eq!(
            compare_block(&G, &backup, &backup),
            Block::Same { noisy_pages: 0 }
        );

        let mut noisy = backup.clone();
        noisy[10] ^= 1;
        noisy[G.raw_page() + 7] ^= 0b11;
        assert_eq!(
            compare_block(&G, &noisy, &backup),
            Block::Same { noisy_pages: 2 }
        );

        let mut changed = backup.clone();
        changed[3] ^= 0b111;
        assert_eq!(compare_block(&G, &changed, &backup), Block::Changed);

        // Changed, and its second page carries a bad block marker.
        let mut bad = block(0xFF);
        bad[G.raw_page() + 2048] = 0;
        assert_eq!(compare_block(&G, &bad, &backup), Block::Stuck);
        assert!(!linux_bad(&G, &block(0xFF)));
        assert!(linux_bad(&G, &bad));
    }

    #[test]
    fn runs() {
        let erased = |block: u32| block >= 100;
        assert_eq!(
            plan_runs(&[1, 2, 3, 5, 99, 100, 101], erased),
            vec![
                Run {
                    first: 1,
                    count: 3,
                    erase_only: false
                },
                Run {
                    first: 5,
                    count: 1,
                    erase_only: false
                },
                Run {
                    first: 99,
                    count: 1,
                    erase_only: false
                },
                Run {
                    first: 100,
                    count: 2,
                    erase_only: true
                },
            ]
        );
        let many: Vec<u32> = (0..600).collect();
        let runs = plan_runs(&many, |_| false);
        assert_eq!(
            runs.iter().map(|r| r.count).collect::<Vec<_>>(),
            [256, 256, 88]
        );
        assert_eq!(block_list(&[1, 2, 3, 5, 7, 8]), "1-3, 5, 7-8");
        assert_eq!(block_list(&[]), "");
    }
}
