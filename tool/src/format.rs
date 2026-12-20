//! The backup file and how to compare it with the calculator.
//!
//! A backup file is a 4 KiB text header followed by the NAND contents in
//! Linux's raw view, as its `nanddump --noecc --oob` gives them (the first
//! backups were made with it): for every page its 2048 data bytes, then its
//! 64 OOB bytes. Without ECC, so the parity bytes of HP's firmware are copied
//! too and come back unchanged.
//!
//! Linux reorders the bytes of a raw page (data first, ECC to the OOB).
//! `nand::LINUX` turns them into that order and back, so a restore is bit for
//! bit. It also means the bad block marker, physically at byte 2048, is the
//! first OOB byte here.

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

/// Size and layout of the NAND.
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

/// The `key: value` lines of a header. Of those with the same key, the first
/// one counts.
struct Fields(BTreeMap<String, String>);

impl Fields {
    fn parse(text: &str) -> Fields {
        let mut fields = BTreeMap::new();
        for (key, value) in text.lines().filter_map(|line| line.split_once(':')) {
            fields
                .entry(key.trim().to_owned())
                .or_insert_with(|| value.trim().to_owned());
        }
        Fields(fields)
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key).map(String::as_str)
    }

    fn number(&self, key: &str) -> Result<u64> {
        let value = self.get(key).ok_or(format!("`{key}` is missing"))?;
        Ok(value
            .parse()
            .map_err(|_| format!("`{key}: {value}` is not a number"))?)
    }

    /// The chip's unique ID, if what made the backup knew it.
    fn soc_uid(&self) -> Option<&str> {
        self.get("soc-uid")
            .filter(|uid| *uid != "unknown" && !uid.chars().all(|c| c == '0'))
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
    /// Free text: what made the backup, and what it found of the NAND.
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
        let fields = Fields::parse(text);
        if fields.get("version") != Some(VERSION) {
            return Err("this backup file has a newer format, update `prime`".into());
        }
        let geometry = Geometry {
            page_size: fields.number("page-size")? as u32,
            oob_size: fields.number("oob-size")? as u32,
            block_size: fields.number("block-size")? as u32,
            blocks: fields.number("blocks")? as u32,
        }
        .check()?;
        if fields.number("data-offset")? != HEADER_SIZE as u64
            || fields.number("data-size")? != geometry.raw_size()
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
            created: fields.get("created").unwrap_or_default().to_owned(),
            soc_uid: fields.soc_uid().map(str::to_owned),
            sha256: fields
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

/// Whether the file at `path` is a backup, as far as its first line says.
pub fn is_backup(path: &Path) -> bool {
    let mut start = [0; MAGIC.len()];
    let read = File::open(path).and_then(|mut file| file.read_exact(&mut start));
    read.is_ok() && start == MAGIC.as_bytes()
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
/// as HP and NXP's `kobs-ng` write them. The raw FCB pages have 0x00 where the
/// bad block marker would be, so these blocks look bad, although they are
/// not. (The next table, the DBBT in blocks 4-7, has normal markers.)
pub const FCB_BLOCKS: std::ops::Range<u32> = 0..4;

/// How a block on the calculator compares with the backup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    /// Equal, apart from at most `noisy_pages` pages with a flipped bit or two.
    Same {
        noisy_pages: u32,
    },
    Changed,
}

pub fn compare_block(geometry: &Geometry, current: &[u8], backup: &[u8]) -> Block {
    let mut noisy_pages = 0;
    for (now, then) in current
        .chunks(geometry.raw_page())
        .zip(backup.chunks(geometry.raw_page()))
    {
        let bits = differing_bits(now, then);
        if bits > NOISE_BITS {
            return Block::Changed;
        }
        noisy_pages += (bits > 0) as u32;
    }
    Block::Same { noisy_pages }
}

pub fn differing_bits(a: &[u8], b: &[u8]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Whether this block, in Linux's raw view, is marked bad, as Linux sees it:
/// the marker (the first OOB byte) of its first or second page is not 0xFF.
pub fn linux_bad(geometry: &Geometry, block: &[u8]) -> bool {
    (0..2).any(|page| block[page * geometry.raw_page() + geometry.page_size as usize] != 0xFF)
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
    }

    #[test]
    fn block_lists() {
        assert_eq!(parse_block_list("0-3").unwrap(), [0, 1, 2, 3]);
        assert_eq!(parse_block_list(" 7, 0-1,1 ").unwrap(), [0, 1, 7]);
        assert!(parse_block_list("").is_err());
        assert!(parse_block_list("3-1").is_err());
        assert!(parse_block_list("x").is_err());
        assert_eq!(block_list(&parse_block_list("0-3,5").unwrap()), "0-3, 5");
        assert_eq!(block_list(&[1, 2, 3, 5, 7, 8]), "1-3, 5, 7-8");
        assert_eq!(block_list(&[]), "");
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

    /// The fields of a header, changed by hand. A note with a field's name
    /// does not change the field.
    #[test]
    fn header_fields() {
        let header = |soc_uid: Option<&str>| Header {
            geometry: G,
            created: "2026-12-18 09:00 UTC".into(),
            soc_uid: soc_uid.map(str::to_owned),
            sha256: "00ff".into(),
            notes: vec![("blocks".into(), "1".into())],
        };
        let parse = |soc_uid, old: &str, new: &str| {
            let text = String::from_utf8(header(soc_uid).to_bytes()).unwrap();
            assert_eq!(text.matches(old).count(), 1, "{old}");
            Header::parse(text.replace(old, new).as_bytes())
        };
        let parsed = parse(Some("12AB"), "12AB", "12AB").unwrap();
        assert_eq!(parsed.soc_uid.as_deref(), Some("12AB"));
        assert_eq!(parsed.geometry, G);
        // No chip ID.
        assert_eq!(parse(None, "unknown", "unknown").unwrap().soc_uid, None);
        assert_eq!(parse(None, "unknown", "0000").unwrap().soc_uid, None);
        for (old, new, why) in [
            ("version: 1", "version: 2", "has a newer format"),
            (
                "page-size: 2048",
                "page-size: x",
                "`page-size: x` is not a number",
            ),
            ("oob-size: 64", "oob-size: 0", "unexpected NAND layout"),
            (
                "blocks: 4096",
                "blocks: 4095",
                "does not match its NAND layout",
            ),
            (
                "data-offset: 4096",
                "data-offset: 0",
                "does not match its NAND layout",
            ),
            ("data-sha256", "sha256", "`data-sha256` is missing"),
            ("data-size", "size", "`data-size` is missing"),
        ] {
            let e = parse(None, old, new).unwrap_err().to_string();
            assert!(e.contains(why), "{new}: {e}");
        }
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

        // A bad block marker in the first or second page, not in the third.
        assert!(!linux_bad(&G, &block(0xFF)));
        for (page, bad) in [(0, true), (1, true), (2, false)] {
            let mut marked = block(0xFF);
            marked[page * G.raw_page() + 2048] = 0xFE;
            assert_eq!(linux_bad(&G, &marked), bad, "{page}");
        }
    }
}
