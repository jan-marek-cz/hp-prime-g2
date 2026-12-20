//! The page formats of the NAND, and the boot ROM's tables, for `prime
//! install` and `prime restore`.
//!
//! One 2112-byte page has three views:
//!
//! - **Physical**: the bytes in the order they are on the chip.
//! - **Linux's raw view**, which backups hold (`format.rs`): what its
//!   `nanddump --noecc --oob` gives. Linux's driver (gpmi-nand) assumes its
//!   own ECC layout and reorders the bytes by it: the data chunks first, then
//!   metadata and parity bits in the OOB. It also swaps byte 0 with byte
//!   2048, the bad block marker. For this chip it uses 10 bytes of metadata
//!   and BCH with 2-bit correction.
//! - **The boot ROM's view**, described by its table, the FCB: metadata and
//!   data, in chunks that are each followed by their BCH parity bits.
//!
//! None of this is documented for the Prime. It was worked out from a backup
//! (README.md, "How `prime install` writes the flash"). Every install checks it
//! against HP's spare boot program on the calculator first.

use std::iter;

use crate::Result;
use crate::format::{FCB_BLOCKS, Geometry};

/// Bits are numbered from the lowest bit of the first byte on, as the BCH
/// engine and Linux count them.
fn bit(buf: &[u8], at: usize) -> bool {
    buf[at / 8] >> (at % 8) & 1 != 0
}

fn set_bit(buf: &mut [u8], at: usize, value: bool) {
    let mask = 1 << (at % 8);
    if value {
        buf[at / 8] |= mask
    } else {
        buf[at / 8] &= !mask
    }
}

/// The 8 bits from bit `at` on, which need not start a byte.
fn byte_at(buf: &[u8], at: usize) -> u8 {
    let (i, shift) = (at / 8, at % 8);
    if shift == 0 {
        buf[i]
    } else {
        buf[i] >> shift | buf.get(i + 1).copied().unwrap_or(0) << (8 - shift)
    }
}

fn set_byte_at(buf: &mut [u8], at: usize, value: u8) {
    for i in 0..8 {
        set_bit(buf, at + i, value >> i & 1 != 0);
    }
}

fn copy_bits(dst: &mut [u8], mut dst_at: usize, src: &[u8], mut src_at: usize, mut count: usize) {
    while count > 0 {
        if dst_at.is_multiple_of(8) && count >= 8 {
            dst[dst_at / 8] = byte_at(src, src_at);
            (dst_at, src_at, count) = (dst_at + 8, src_at + 8, count - 8);
        } else {
            set_bit(dst, dst_at, bit(src, src_at));
            (dst_at, src_at, count) = (dst_at + 1, src_at + 1, count - 1);
        }
    }
}

/// A BCH code over GF(2^13), as the i.MX6ULL's BCH engine computes it: the
/// message bits go in from the first bit on, highest power first, and so do
/// the parity bits come out.
#[derive(Debug, PartialEq, Eq)]
pub struct Bch {
    /// Parity bits per chunk: 13 for each bit the code can correct.
    pub bits: usize,
    /// The generator polynomial without its highest term (x^bits).
    generator: u128,
}

impl Bch {
    /// The field's polynomial, x^13 + x^4 + x^3 + x + 1.
    const FIELD: u32 = 0x201B;

    /// The field's elements but for 0: alpha^0 to alpha^8190.
    fn powers() -> Vec<u32> {
        let next = |x: &u32| {
            let x = x << 1;
            Some(if x >> 13 != 0 { x ^ Self::FIELD } else { x })
        };
        iter::successors(Some(1), next)
            .take((1 << 13) - 1)
            .collect()
    }

    /// A code that corrects `t` bits; 1 to 9, so that the parity fits a u128.
    pub fn new(t: usize) -> Result<Bch> {
        if !(1..=9).contains(&t) {
            return Err(format!("BCH with {t}-bit correction is not supported").into());
        }
        const N: usize = (1 << 13) - 1;
        let exp = Self::powers();
        let mut log = vec![0usize; N + 1];
        for (i, &x) in exp.iter().enumerate() {
            log[x as usize] = i;
        }
        let multiply = |a: u32, b: u32| {
            if a == 0 || b == 0 {
                0
            } else {
                exp[(log[a as usize] + log[b as usize]) % N]
            }
        };
        // The product of the minimal polynomials of alpha^1 .. alpha^2t.
        let mut generator: u128 = 1;
        let mut done = vec![false; N];
        for i in 1..=2 * t {
            // The minimal polynomial of alpha^i: the product of (x - alpha^e)
            // over i's conjugates e = i * 2^k. Its coefficients are 0 or 1.
            let mut poly = vec![1u32];
            let mut e = i;
            while !done[e] {
                done[e] = true;
                let mut next = vec![0; poly.len() + 1];
                for (j, &c) in poly.iter().enumerate() {
                    next[j + 1] ^= c;
                    next[j] ^= multiply(c, exp[e]);
                }
                poly = next;
                e = e * 2 % N;
            }
            let binary = poly.iter().enumerate().fold(0u128, |acc, (j, &c)| {
                assert!(c <= 1, "a minimal polynomial is binary");
                acc | (c as u128) << j
            });
            generator = carryless_multiply(generator, binary);
        }
        let bits = 127 - generator.leading_zeros() as usize;
        assert_eq!(bits, 13 * t);
        Ok(Bch {
            bits,
            generator: generator ^ 1 << bits,
        })
    }

    /// The parity of a message, highest power in bit `bits - 1`.
    fn parity(&self, message: impl Iterator<Item = bool>) -> u128 {
        let top = 1u128 << (self.bits - 1);
        let mask = (top << 1) - 1;
        let mut remainder = 0u128;
        for b in message {
            let feedback = (remainder & top != 0) ^ b;
            remainder = remainder << 1 & mask;
            if feedback {
                remainder ^= self.generator;
            }
        }
        remainder
    }
}

fn carryless_multiply(a: u128, b: u128) -> u128 {
    (0..128)
        .filter(|i| b >> i & 1 != 0)
        .fold(0, |acc, i| acc ^ a << i)
}

/// The ECC layout behind Linux's raw view (see the module documentation).
#[derive(Clone, Copy, Debug)]
pub struct LinuxLayout {
    pub metadata: usize,
    pub chunk: usize,
    pub chunks: usize,
    pub parity_bits: usize,
}

/// What Linux uses for the Prime's NAND: the chip's minimum.
pub const LINUX: LinuxLayout = LinuxLayout {
    metadata: 10,
    chunk: 512,
    chunks: 4,
    parity_bits: 2 * 13,
};

impl LinuxLayout {
    /// Linux's raw view of a physical page: `gpmi_ecc_read_page_raw` in
    /// Linux 4.14.
    pub fn raw_from_physical(&self, physical: &[u8], page_size: usize) -> Vec<u8> {
        let mut page = physical.to_vec();
        page.swap(0, page_size);
        let mut raw = vec![0xFF; page.len()];
        let (data, oob) = raw.split_at_mut(page_size);
        oob[..self.metadata].copy_from_slice(&page[..self.metadata]);
        let (mut at, mut oob_at) = (self.metadata * 8, self.metadata * 8);
        for k in 0..self.chunks {
            copy_bits(data, k * self.chunk * 8, &page, at, self.chunk * 8);
            at += self.chunk * 8;
            let bits = self.chunk_parity_bits(k, oob_at);
            copy_bits(oob, oob_at, &page, at, bits);
            (at, oob_at) = (at + bits, oob_at + bits);
        }
        let rest = oob_at / 8;
        oob[rest..].copy_from_slice(&page[page_size + rest..]);
        raw
    }

    /// The physical page behind Linux's raw view: what `nandwrite -n -o`
    /// writes (`gpmi_ecc_write_page_raw`).
    pub fn physical_from_raw(&self, raw: &[u8], page_size: usize) -> Vec<u8> {
        let (data, oob) = raw.split_at(page_size);
        let mut page = vec![0xFF; raw.len()];
        page[..self.metadata].copy_from_slice(&oob[..self.metadata]);
        let (mut at, mut oob_at) = (self.metadata * 8, self.metadata * 8);
        for k in 0..self.chunks {
            copy_bits(&mut page, at, data, k * self.chunk * 8, self.chunk * 8);
            at += self.chunk * 8;
            let bits = self.chunk_parity_bits(k, oob_at);
            copy_bits(&mut page, at, oob, oob_at, bits);
            (at, oob_at) = (at + bits, oob_at + bits);
        }
        let rest = oob_at / 8;
        page[page_size + rest..].copy_from_slice(&oob[rest..]);
        page.swap(0, page_size);
        page
    }

    /// Linux pads the last chunk's parity to a whole byte.
    fn chunk_parity_bits(&self, k: usize, oob_at: usize) -> usize {
        let end = oob_at + self.parity_bits;
        if k == self.chunks - 1 && !end.is_multiple_of(8) {
            self.parity_bits + 8 - end % 8
        } else {
            self.parity_bits
        }
    }
}

/// The page layout the boot ROM reads a program with, from the FCB.
#[derive(Debug, PartialEq, Eq)]
pub struct FirmwareLayout {
    /// Bytes of metadata at the start of the page, protected together with
    /// the first chunk. All 0xFF, apart from `marker_metadata`.
    pub metadata: usize,
    pub chunk: usize,
    pub chunks: usize,
    pub bch: Bch,
    /// The data bits that would lie on the bad block marker (physical byte
    /// 2048, which must stay 0xFF) are kept in metadata byte
    /// `marker_metadata` instead: 8 bits from bit `marker_bit` of data byte
    /// `marker_byte`.
    pub marker_byte: usize,
    pub marker_bit: usize,
    pub marker_metadata: usize,
}

impl FirmwareLayout {
    fn bits(&self) -> usize {
        self.metadata * 8 + self.chunks * (self.chunk * 8 + self.bch.bits)
    }

    /// The physical page for `data` (one page of the program).
    pub fn encode(&self, data: &[u8], raw_page: usize) -> Vec<u8> {
        let mut data = data.to_vec();
        let marker = self.marker_byte * 8 + self.marker_bit;
        let mut metadata = vec![0xFF; self.metadata];
        metadata[self.marker_metadata] = byte_at(&data, marker);
        set_byte_at(&mut data, marker, 0xFF);

        // HP's pages have 0x00 after the last parity bits.
        let mut page = vec![0; raw_page];
        page[..self.metadata].copy_from_slice(&metadata);
        let mut at = self.metadata * 8;
        for k in 0..self.chunks {
            let from = if k == 0 { 0 } else { at };
            copy_bits(&mut page, at, &data, k * self.chunk * 8, self.chunk * 8);
            at += self.chunk * 8;
            let parity = self.bch.parity((from..at).map(|i| bit(&page, i)));
            for i in 0..self.bch.bits {
                set_bit(
                    &mut page,
                    at + i,
                    parity >> (self.bch.bits - 1 - i) & 1 != 0,
                );
            }
            at += self.bch.bits;
        }
        page
    }

    /// The data of a physical page, with the bits from the metadata put back.
    /// Nothing is corrected.
    pub fn decode(&self, page: &[u8]) -> Vec<u8> {
        let mut data = vec![0; self.chunk * self.chunks];
        let mut at = self.metadata * 8;
        for k in 0..self.chunks {
            copy_bits(&mut data, k * self.chunk * 8, page, at, self.chunk * 8);
            at += self.chunk * 8 + self.bch.bits;
        }
        set_byte_at(
            &mut data,
            self.marker_byte * 8 + self.marker_bit,
            page[self.marker_metadata],
        );
        data
    }
}

/// The boot ROM's table (Firmware Configuration Block), as far as `prime`
/// needs it.
#[derive(Debug, PartialEq, Eq)]
pub struct Fcb {
    /// The boot program and its spare copy: first page and number of pages.
    pub firmware: [(u32, u32); 2],
    /// First page of the search area for the DBBT, the boot ROM's list of
    /// bad blocks.
    pub dbbt_page: u32,
    pub layout: FirmwareLayout,
}

/// The FCB page: 32 bytes of metadata, then 8 chunks of 128 bytes, each
/// followed by 65 bytes of BCH parity (40-bit correction). The table fits the
/// first two. HP filled the other chunks and the rest of the page with zeros.
const FCB_METADATA: usize = 32;
const FCB_CHUNK: usize = 128;
const FCB_PARITY: usize = 65;
const FCB_CHUNKS: usize = 8;
const FCB_CORRECTS: usize = 40;

impl Fcb {
    /// Read the FCB from its physical page. Refuses anything that differs from
    /// what HP writes on the Prime, since only that was checked.
    pub fn parse(page: &[u8], geometry: &Geometry) -> Result<Fcb> {
        let mut fcb = Vec::new();
        for k in 0..2 {
            let at = FCB_METADATA + k * (FCB_CHUNK + FCB_PARITY);
            fcb.extend_from_slice(&page[at..at + FCB_CHUNK]);
        }
        let field = |at: usize| u32::from_le_bytes(fcb[at..at + 4].try_into().expect("4 bytes"));
        if &fcb[4..8] != b"FCB " || field(8) != 0x0100_0000 {
            return Err("no boot table (FCB) of the known kind".into());
        }
        let sum = fcb[4..]
            .iter()
            .fold(0u32, |sum, &b| sum.wrapping_add(b as u32));
        if !sum != field(0) {
            return Err("the boot table (FCB) is damaged: wrong checksum".into());
        }
        let unexpected = |what: &str| format!("the boot table (FCB) has an unexpected {what}");
        let page_size = geometry.page_size as usize;
        if field(20) != geometry.page_size
            || field(24) as usize != geometry.raw_page()
            || field(28) != geometry.pages_per_block()
        {
            return Err(unexpected("page size").into());
        }
        let (ecc_n, chunk0, chunk, ecc0) = (field(44), field(48), field(52), field(56));
        let (metadata, chunks) = (field(60) as usize, field(64) as usize + 1);
        if ecc_n != ecc0 || chunk0 != chunk || chunk as usize * chunks != page_size {
            return Err(unexpected("ECC layout").into());
        }
        // BCH type 0: GF(2^13). Bad block marker swapping on, at byte 2048.
        if field(136) != 0 || field(172) != 0 || field(132) != geometry.page_size {
            return Err(unexpected("ECC or bad block marker setting").into());
        }
        let layout = FirmwareLayout {
            metadata,
            chunk: chunk as usize,
            chunks,
            bch: Bch::new(2 * ecc_n as usize)?,
            marker_byte: field(124) as usize,
            marker_bit: field(128) as usize,
            marker_metadata: field(176) as usize,
        };
        if layout.bits() > geometry.raw_page() * 8
            || layout.marker_bit > 7
            || layout.marker_metadata >= metadata
            || marker_position(&layout, page_size) != Some((layout.marker_byte, layout.marker_bit))
        {
            return Err(unexpected("page layout").into());
        }
        Ok(Fcb {
            firmware: [(field(104), field(112)), (field(108), field(116))],
            dbbt_page: field(120),
            layout,
        })
    }

    /// Where the DBBT's search area starts: a block, one of 4-7, and the page
    /// in it with the header. The table has to be in the same block.
    pub fn dbbt_place(&self, geometry: &Geometry) -> Result<(u32, u32)> {
        let per_block = geometry.pages_per_block();
        let (block, page) = (self.dbbt_page / per_block, self.dbbt_page % per_block);
        if !(FCB_BLOCKS.end..TABLE_BLOCKS).contains(&block) || page + DBBT_TABLE >= per_block {
            return Err("the boot table points to an unexpected place for the DBBT".into());
        }
        Ok((block, page))
    }

    /// The blocks of the boot program (0) or its spare copy (1), as the
    /// boot table gives them.
    pub fn firmware_blocks(&self, which: usize, geometry: &Geometry) -> std::ops::Range<u32> {
        let per_block = geometry.pages_per_block();
        let (first, pages) = self.firmware[which];
        first / per_block..first.saturating_add(pages).div_ceil(per_block)
    }

    /// The blocks that the boot program with this first page (data, decoded)
    /// needs: from where the boot table says on, as many as its header says,
    /// at most what the boot table gives it. None: it is none that the boot
    /// ROM could start.
    pub fn program_blocks(
        &self,
        first_page: &[u8],
        geometry: &Geometry,
    ) -> Option<std::ops::Range<u32>> {
        let per_block = geometry.pages_per_block();
        let (first, most) = self.firmware[0];
        let pages = boot_length(first_page)?.div_ceil(geometry.page_size as usize);
        let pages = u32::try_from(pages).unwrap_or(most).clamp(1, most.max(1));
        Some(first / per_block..first.saturating_add(pages).div_ceil(per_block))
    }

    /// Whether a boot program with this first page (data, decoded) is HP's:
    /// it fills exactly the pages the boot table gives it. None: it is none
    /// that the boot ROM could start.
    pub fn is_hps(&self, first_page: &[u8], geometry: &Geometry) -> Option<bool> {
        let length = boot_length(first_page)?;
        Some(length.div_ceil(geometry.page_size as usize) == self.firmware[0].1 as usize)
    }
}

/// Whether the parity in this physical FCB page fits its data, so that the
/// boot ROM has no bit to correct. A chunk, as a polynomial whose highest
/// power comes first, is then zero at alpha^1 to alpha^80. (The even powers
/// follow from the odd ones.) The metadata belongs to the first chunk.
fn fcb_parity_fits(page: &[u8]) -> bool {
    let powers = Bch::powers();
    let mut rest = page;
    (0..FCB_CHUNKS).all(|k| {
        let metadata = if k == 0 { FCB_METADATA } else { 0 };
        let (chunk, after) = rest.split_at(metadata + FCB_CHUNK + FCB_PARITY);
        rest = after;
        let bits = chunk.len() * 8;
        let terms: Vec<usize> = (0..bits)
            .filter(|&at| bit(chunk, at))
            .map(|at| bits - 1 - at)
            .collect();
        (1..2 * FCB_CORRECTS).step_by(2).all(|root| {
            let value = |sum, term| sum ^ powers[root * term % powers.len()];
            terms.iter().fold(0, value) == 0
        })
    })
}

/// Page `page` of `data` (whole pages in Linux's raw view), as it is on the
/// chip.
pub fn physical_page(geometry: &Geometry, data: &[u8], page: u32) -> Vec<u8> {
    let raw_page = geometry.raw_page();
    LINUX.physical_from_raw(
        &data[page as usize * raw_page..][..raw_page],
        geometry.page_size as usize,
    )
}

/// The boot table (FCB) in `data`, blocks 0-3 in Linux's raw view. Like the
/// boot ROM: the first copy that reads.
pub fn boot_table(geometry: &Geometry, data: &[u8]) -> Result<Fcb> {
    let mut fcb = Err("no copy".into());
    for copy in FCB_BLOCKS {
        let page = copy * geometry.pages_per_block();
        fcb = Fcb::parse(&physical_page(geometry, data, page), geometry);
        if fcb.is_ok() {
            break;
        }
    }
    fcb.map_err(|e| format!("the boot table in blocks 0-3 can't be read: {e}").into())
}

/// Whether `block`, one of blocks 0-3 in Linux's raw view, holds a copy of
/// the boot table that the boot ROM can read, and that says what `table`
/// says. The error says why not. The boot ROM corrects up to 40 wrong bits in
/// a chunk, but here none may be wrong.
pub fn check_boot_table(geometry: &Geometry, block: &[u8], table: &Fcb) -> Result<()> {
    let page = physical_page(geometry, block, 0);
    if Fcb::parse(&page, geometry)? != *table {
        return Err("it says something else than the calculator's boot table".into());
    }
    if !fcb_parity_fits(&page) {
        return Err("the boot table (FCB) is damaged: wrong error-correction bits".into());
    }
    Ok(())
}

/// Whether `block`, in Linux's raw view, may be written to one of blocks 0-3
/// of a calculator whose boot table is `table` (`PLAN.md`, rule 5): it has to
/// pass [`check_boot_table`], and hold nothing in the pages after the first.
pub fn check_new_boot_table(geometry: &Geometry, block: &[u8], table: &Fcb) -> Result<()> {
    check_boot_table(geometry, block, table)?;
    if block[geometry.raw_page()..].iter().any(|&b| b != 0xFF) {
        return Err("there is more than the boot table in its block".into());
    }
    Ok(())
}

/// The bad blocks in one copy of the DBBT, whose header is page `page` of
/// `block` (a block in Linux's raw view).
pub fn bad_blocks(fcb: &Fcb, geometry: &Geometry, block: &[u8], page: u32) -> Result<Vec<u32>> {
    let data = |page| fcb.layout.decode(&physical_page(geometry, block, page));
    dbbt_bad_blocks(&data(page), &data(page + DBBT_TABLE))
}

/// The table of a DBBT comes this many pages after its header.
const DBBT_TABLE: u32 = 4;

/// The boot ROM's tables are in the blocks before this one: the FCB in 0-3,
/// the list of bad blocks (DBBT) in 4-7, four copies of each.
pub const TABLE_BLOCKS: u32 = 8;

/// What the boot ROM's tables say.
#[derive(Debug)]
pub struct Tables {
    pub fcb: Fcb,
    /// The bad blocks, sorted: what any copy of the DBBT lists. They are read
    /// without their ECC here, so that a flipped bit could hide a block from
    /// one copy, but hardly from all.
    pub bad: Vec<u32>,
}

impl Tables {
    /// From `data`, blocks 0 to [`TABLE_BLOCKS`] - 1 in Linux's raw view.
    pub fn read(geometry: &Geometry, data: &[u8]) -> Result<Tables> {
        let fcb = boot_table(geometry, data)?;
        let (first, page) = fcb.dbbt_place(geometry)?;
        let mut bad = Vec::new();
        let mut read = Err("no copy".into());
        for copy in data
            .chunks(geometry.raw_block())
            .take(TABLE_BLOCKS as usize)
            .skip(first as usize)
        {
            match bad_blocks(&fcb, geometry, copy, page) {
                Ok(blocks) => {
                    bad.extend(blocks);
                    read = Ok(());
                }
                Err(e) if read.is_err() => read = Err(e),
                Err(_) => {}
            }
        }
        read?;
        bad.sort_unstable();
        bad.dedup();
        Ok(Tables { fcb, bad })
    }
}

/// Which data bit lies on physical byte `page_size`, the bad block marker:
/// (byte, bit). None if it is a parity bit.
fn marker_position(layout: &FirmwareLayout, page_size: usize) -> Option<(usize, usize)> {
    let at = page_size * 8 - layout.metadata * 8;
    let step = layout.chunk * 8 + layout.bch.bits;
    let (k, inside) = (at / step, at % step);
    (inside < layout.chunk * 8).then(|| {
        let data_bit = k * layout.chunk * 8 + inside;
        (data_bit / 8, data_bit % 8)
    })
}

/// The bad blocks in the DBBT. `header` and `table` are the data of the
/// pages at the DBBT search area's start and 4 pages later.
pub fn dbbt_bad_blocks(header: &[u8], table: &[u8]) -> Result<Vec<u32>> {
    let word = |page: &[u8], at: usize| u32::from_le_bytes(page[at..at + 4].try_into().expect("4"));
    if &header[4..8] != b"DBBT" {
        return Err("no list of bad blocks (DBBT) where the boot table says".into());
    }
    if word(header, 16) == 0 {
        return Ok(Vec::new());
    }
    let count = word(table, 4) as usize;
    if 8 + 4 * count > table.len() {
        return Err("the list of bad blocks (DBBT) is damaged".into());
    }
    Ok((0..count).map(|i| word(table, 8 + 4 * i)).collect())
}

/// The boot ROM reads the first 4 KiB of a program first, and finds its
/// header (IVT) 1 KiB in.
const IVT_OFFSET: usize = 0x400;
const FIRST_READ: usize = 0x1000;

/// A boot image (`.imx`, starting with its IVT) as the NAND needs it: 1 KiB of
/// 0xFF in front, as in HP's boot program, and as long as its header says.
pub fn firmware_image(imx: &[u8]) -> Result<Vec<u8>> {
    let word = |at: usize| -> Result<usize> {
        Ok(u32::from_le_bytes(
            imx.get(at..at + 4)
                .ok_or("the boot image is too short")?
                .try_into()?,
        ) as usize)
    };
    if imx.len() < 32 || imx[0] != 0xD1 || !(0x40..=0x41).contains(&imx[3]) {
        return Err("not a boot image: it does not start with an IVT".into());
    }
    let (dcd, boot_data, self_) = (word(0x0C)?, word(0x10)?, word(0x14)?);
    let offset = |address: usize| -> Result<usize> {
        address
            .checked_sub(self_)
            .ok_or_else(|| "the boot image's header points before itself".into())
    };
    let boot_data = offset(boot_data)?;
    let (start, length) = (word(boot_data)?, word(boot_data + 4)?);
    if self_.checked_sub(start) != Some(IVT_OFFSET) {
        return Err(
            "the boot image does not load 1 KiB before its header, as the NAND needs".into(),
        );
    }
    if length < IVT_OFFSET + imx.len() {
        return Err(format!(
            "the boot image's header loads {length} bytes, but the program has {}",
            IVT_OFFSET + imx.len()
        )
        .into());
    }
    let mut header_end = IVT_OFFSET + boot_data + 12;
    if dcd != 0 {
        let dcd = offset(dcd)?;
        let size = u16::from_be_bytes(
            imx.get(dcd + 1..dcd + 3)
                .ok_or("the boot image is too short")?
                .try_into()?,
        ) as usize;
        header_end = header_end.max(IVT_OFFSET + dcd + size);
    }
    if header_end > FIRST_READ {
        return Err("the boot image's header does not fit into the first 4 KiB".into());
    }
    let mut image = vec![0xFF; IVT_OFFSET];
    image.extend_from_slice(imx);
    image.resize(length.max(image.len()), 0xFF);
    Ok(image)
}

/// How many bytes the boot ROM loads for the boot program whose first page
/// (data, decoded) this is, from its IVT 1 KiB in. None if there is no IVT.
/// HP's boot programs fill exactly the pages the boot table gives them.
pub fn boot_length(first_page: &[u8]) -> Option<usize> {
    let ivt = first_page.get(IVT_OFFSET..)?;
    let word = |at: usize| Some(u32::from_le_bytes(ivt.get(at..at + 4)?.try_into().ok()?) as usize);
    if ivt.len() < 32 || ivt[0] != 0xD1 || !(0x40..=0x43).contains(&ivt[3]) {
        return None;
    }
    let boot_data = word(0x10)?.checked_sub(word(0x14)?)?;
    word(boot_data + 4)
}

/// Linux's raw view of the blocks from the program's first page on, `image`
/// (from [`firmware_image`]) encoded like HP's boot program. The rest of the
/// last block gets 0xFF as data, encoded like the rest, as in HP's own image:
/// every page there reads without ECC errors.
pub fn encode_firmware(fcb: &Fcb, image: &[u8], geometry: &Geometry) -> Result<(u32, Vec<u8>)> {
    let page_size = geometry.page_size as usize;
    let per_block = geometry.pages_per_block();
    let (first_page, max_pages) = fcb.firmware[0];
    let pages = image.len().div_ceil(page_size) as u32;
    if !first_page.is_multiple_of(per_block) {
        return Err("the boot program does not start at a block".into());
    }
    if pages > max_pages {
        return Err(
            format!("the program needs {pages} pages, the boot table allows {max_pages}").into(),
        );
    }
    let blocks = pages.div_ceil(per_block);
    let mut raw = Vec::with_capacity(blocks as usize * geometry.raw_block());
    for page in 0..blocks * per_block {
        let at = page as usize * page_size;
        let mut data = image
            .get(at..image.len().min(at + page_size))
            .unwrap_or_default()
            .to_vec();
        data.resize(page_size, 0xFF);
        let physical = fcb.layout.encode(&data, geometry.raw_page());
        raw.extend(LINUX.raw_from_physical(&physical, page_size));
    }
    Ok((first_page / per_block, raw))
}

/// A small NAND as HP's firmware leaves it, for the tests of `install` and
/// `restore`: [`BLOCKS`] blocks with the boot ROM's tables, a boot program of
/// a few blocks in HP's page format and its spare copy, some data, and a
/// block that came bad from the factory.
#[cfg(test)]
pub mod testing {
    use std::io::Cursor;
    use std::sync::OnceLock;

    use prime_protocol::fake::FakeChip;

    use super::*;
    use crate::format::{Backup, Header};

    pub const BLOCKS: u32 = 32;

    pub const G: Geometry = Geometry {
        page_size: 2048,
        oob_size: 64,
        block_size: 128 * 1024,
        blocks: BLOCKS,
    };

    /// The boot program: blocks 12-15, and its spare copy: block 20.
    pub const FIRMWARE: [(u32, u32); 2] = [(768, 200), (1280, 10)];

    /// The block that the factory marked bad. The DBBT lists it.
    pub const BAD: u32 = 25;

    /// The chip ID in [`backup`], and of the calculator in `rust_helper`'s
    /// tests.
    pub const CHIP_ID: &str = "0123456789ABCDEF";

    pub fn layout() -> FirmwareLayout {
        FirmwareLayout {
            metadata: 36,
            chunk: 512,
            chunks: 4,
            bch: Bch::new(4).unwrap(),
            marker_byte: 1992,
            marker_bit: 4,
            marker_metadata: 34,
        }
    }

    pub fn noise(len: usize, seed: u32) -> Vec<u8> {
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

    /// A block, in Linux's raw view, with these physical pages from page
    /// `first` on; the others are erased.
    fn block(pages: &[(usize, Vec<u8>)]) -> Vec<u8> {
        let mut raw = vec![0xFF; G.raw_block()];
        for (n, physical) in pages {
            raw[n * 2112..][..2112].copy_from_slice(&LINUX.raw_from_physical(physical, 2048));
        }
        raw
    }

    /// The generator of the BCH code that corrects so many bits, its highest
    /// power first: the product of (x + alpha^root) for the roots 1 to twice
    /// as many, and all that follow from them by doubling.
    pub fn bch_generator(corrects: usize) -> Vec<bool> {
        let powers = Bch::powers();
        let order = powers.len();
        let mut log = vec![0; order + 1];
        for (i, &x) in powers.iter().enumerate() {
            log[x as usize] = i;
        }
        // The lowest power first.
        let mut product = vec![1u32];
        let mut done = vec![false; order];
        for mut root in 1..=2 * corrects {
            while !done[root] {
                done[root] = true;
                let times_root = product.iter().map(|&c| match c {
                    0 => 0,
                    c => powers[(log[c as usize] + root) % order],
                });
                let mut next: Vec<u32> = times_root.chain([0]).collect();
                for (j, &c) in product.iter().enumerate() {
                    next[j + 1] ^= c;
                }
                product = next;
                root = root * 2 % order;
            }
        }
        assert!(product.iter().all(|&c| c <= 1));
        product.iter().rev().map(|&c| c == 1).collect()
    }

    /// The parity of a chunk of the boot table, worked out in another way than
    /// `fcb_parity_fits` checks it: the remainder of a long division by the
    /// code's generator.
    fn boot_table_parity(chunk: &[u8]) -> Vec<u8> {
        static GENERATOR: OnceLock<Vec<bool>> = OnceLock::new();
        let generator = &GENERATOR.get_or_init(|| bch_generator(FCB_CORRECTS))[1..];
        assert_eq!(generator.len(), FCB_PARITY * 8);
        // The remainder, highest power first.
        let mut remainder = vec![false; generator.len()];
        for at in 0..chunk.len() * 8 {
            let carry = remainder.remove(0) ^ bit(chunk, at);
            remainder.push(false);
            if carry {
                (remainder.iter_mut().zip(generator)).for_each(|(r, &g)| *r ^= g);
            }
        }
        let mut parity = vec![0; FCB_PARITY];
        for (at, &value) in remainder.iter().enumerate() {
            set_bit(&mut parity, at, value);
        }
        parity
    }

    /// A block of the boot table (FCB), as HP wrote it, with these boot
    /// programs.
    pub fn boot_table_block(firmware: [(u32, u32); 2]) -> Vec<u8> {
        boot_table_with_list_at(256, firmware)
    }

    /// The same, with the list of bad blocks from page `dbbt_page` on.
    pub fn boot_table_with_list_at(dbbt_page: u32, firmware: [(u32, u32); 2]) -> Vec<u8> {
        let mut fcb = [0u8; 2 * FCB_CHUNK];
        let mut put = |at: usize, value: u32| fcb[at..at + 4].copy_from_slice(&value.to_le_bytes());
        put(4, u32::from_le_bytes(*b"FCB "));
        for (at, value) in [
            (8, 0x0100_0000),
            (20, 2048),
            (24, 2112),
            (28, 64),
            (44, 2),
            (48, 512),
            (52, 512),
            (56, 2),
            (60, 36),
            (64, 3),
            (104, firmware[0].0),
            (108, firmware[1].0),
            (112, firmware[0].1),
            (116, firmware[1].1),
            (120, dbbt_page),
            (124, 1992),
            (128, 4),
            (132, 2048),
            (136, 0),
            (172, 0),
            (176, 34),
        ] {
            put(at, value);
        }
        let sum: u32 = fcb[4..].iter().map(|&b| b as u32).sum();
        fcb[..4].copy_from_slice(&(!sum).to_le_bytes());
        let mut page = vec![0; 2112];
        page[..FCB_METADATA].copy_from_slice(&noise(FCB_METADATA, 5));
        for (k, data) in fcb.chunks(FCB_CHUNK).enumerate() {
            let at = FCB_METADATA + k * (FCB_CHUNK + FCB_PARITY);
            let parity = at + FCB_CHUNK;
            page[at..parity].copy_from_slice(data);
            let start = if k == 0 { 0 } else { at };
            let bits = boot_table_parity(&page[start..parity]);
            page[parity..parity + FCB_PARITY].copy_from_slice(&bits);
        }
        block(&[(0, page)])
    }

    /// A block with one copy of the list of bad blocks (DBBT).
    pub fn bad_block_list(bad: &[u32]) -> Vec<u8> {
        let mut header = vec![0; 2048];
        header[4..8].copy_from_slice(b"DBBT");
        header[8..12].copy_from_slice(&[0, 0, 0, 1]);
        header[16] = 1;
        let mut table = vec![0; 2048];
        table[4] = bad.len() as u8;
        for (entry, block) in table[8..].chunks_mut(4).zip(bad) {
            entry.copy_from_slice(&block.to_le_bytes());
        }
        let encode = |data: &[u8]| layout().encode(data, 2112);
        block(&[(0, encode(&header)), (4, encode(&table))])
    }

    /// A boot program of `pages` pages, as [`firmware_image`] makes one.
    pub fn program(pages: usize, seed: u32) -> Vec<u8> {
        let mut image = noise(pages * 2048, seed);
        image[..0x400].fill(0xFF);
        let mut put = |at: usize, value: u32| {
            image[IVT_OFFSET + at..][..4].copy_from_slice(&value.to_le_bytes())
        };
        put(0, 0x4020_00D1);
        put(0x10, 0x8000_0420);
        put(0x14, 0x8000_0400);
        put(0x20, 0x8000_0000);
        put(0x24, (pages * 2048) as u32);
        image
    }

    /// HP's boot program, as long as the boot table says. It has the header of
    /// the real one, which turns on all clocks, and nothing between that and
    /// its first instruction, at 0x2000.
    pub fn hps_program() -> Vec<u8> {
        let mut image = program(FIRMWARE[0].1 as usize, 1);
        image[..0x2000].fill(0xFF);
        let length = image.len() as u32;
        let header = [
            0x4120_00D1,
            0x8000_2000,
            0,
            0x8000_0440,
            0x8000_0420,
            0x8000_0400,
            0,
            0,
            0x8000_0000,
            length,
            0,
        ];
        for (at, value) in (IVT_OFFSET..).step_by(4).zip(header) {
            image[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        let mut setup = vec![0xD2, 0, 4 + 7 * 12, 0x41];
        for n in 0..7 {
            setup.extend([0xCC, 0, 12, 0x14, 0x02, 0x0C, 0x40, 0x68 + 4 * n]);
            setup.extend([0xFF; 4]);
        }
        image[0x440..][..setup.len()].copy_from_slice(&setup);
        image
    }

    /// The blocks of `program`, in Linux's raw view, as `install` writes
    /// them to the boot program's place.
    pub fn installed(program: &[u8]) -> Vec<u8> {
        encoded(FIRMWARE, program)
    }

    fn encoded(firmware: [(u32, u32); 2], program: &[u8]) -> Vec<u8> {
        let fcb = Fcb {
            firmware,
            dbbt_page: 256,
            layout: layout(),
        };
        encode_firmware(&fcb, program, &G).unwrap().1
    }

    /// Made-up data in a block's first `pages` pages, as HP's file system
    /// leaves it: the other pages are erased.
    pub fn data_block(pages: usize, seed: u32) -> Vec<u8> {
        let mut raw = noise(pages * 2112, seed);
        for page in raw.chunks_mut(2112) {
            page[2048] = 0xFF;
        }
        raw.resize(G.raw_block(), 0xFF);
        raw
    }

    /// The whole NAND, in Linux's raw view, as a backup holds it.
    pub fn nand() -> Vec<u8> {
        static NAND: OnceLock<Vec<u8>> = OnceLock::new();
        NAND.get_or_init(|| {
            let mut raw = vec![0xFF; G.raw_size() as usize];
            let mut set = |first: u32, data: &[u8]| set_block(&mut raw, first, data);
            for n in 0..4 {
                set(n, &boot_table_block(FIRMWARE));
                set(4 + n, &bad_block_list(&[BAD]));
            }
            set(12, &installed(&hps_program()));
            let [boot, spare] = FIRMWARE;
            set(20, &encoded([spare, boot], &program(10, 2)));
            for (n, pages) in [(16, 64), (17, 64), (18, 14), (26, 64), (30, 1)] {
                set(n, &data_block(pages, n));
            }
            let mut bad = vec![0xFF; G.raw_block()];
            bad[..2 * 2112].fill(0);
            set(BAD, &bad);
            raw
        })
        .clone()
    }

    /// Puts whole blocks into a NAND in Linux's raw view, from `first` on.
    pub fn set_block(raw: &mut [u8], first: u32, data: &[u8]) {
        raw[first as usize * G.raw_block()..][..data.len()].copy_from_slice(data);
    }

    /// Block `n` of a NAND in Linux's raw view.
    pub fn get_block(raw: &[u8], n: u32) -> &[u8] {
        &raw[n as usize * G.raw_block()..][..G.raw_block()]
    }

    /// The calculator's chip with `raw` in its first blocks. It is as large
    /// as the G2's: the helper knows the chip by its ID.
    pub fn chip(raw: &[u8]) -> FakeChip {
        let mut chip = FakeChip::new();
        for (n, page) in raw.chunks(2112).enumerate() {
            if page.iter().any(|&b| b != 0xFF) {
                chip.set_page(n as u32, &LINUX.physical_from_raw(page, 2048));
            }
        }
        chip.mark_factory_bad(BAD);
        chip
    }

    /// What is in the chip's first blocks now, in Linux's raw view.
    pub fn on_chip(chip: &FakeChip) -> Vec<u8> {
        (0..BLOCKS * 64)
            .flat_map(|n| LINUX.raw_from_physical(&chip.page(n), 2048))
            .collect()
    }

    /// A backup of `raw`.
    pub fn backup(raw: &[u8]) -> Backup<Cursor<Vec<u8>>> {
        let header = Header {
            geometry: G,
            created: "2026-12-19 12:00 UTC".into(),
            soc_uid: Some(CHIP_ID.into()),
            sha256: String::new(),
            notes: vec![],
        };
        let file = [header.to_bytes(), raw.to_vec()].concat();
        Backup::new(Cursor::new(file), header)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{layout, noise};
    use super::*;

    const G: Geometry = Geometry {
        page_size: 2048,
        oob_size: 64,
        block_size: 128 * 1024,
        blocks: 4096,
    };

    /// The model's tables, and one thing wrong at a time.
    #[test]
    fn tables() {
        use super::testing::{
            BAD, FIRMWARE, G, bad_block_list, boot_table_block, boot_table_with_list_at, nand,
            set_block,
        };
        let read = |raw: &[u8]| Tables::read(&G, &raw[..8 * G.raw_block()]);
        let raw = nand();
        let tables = read(&raw).unwrap();
        assert_eq!(tables.fcb.firmware, FIRMWARE);
        assert_eq!(tables.fcb.firmware_blocks(0, &G), 12..16);
        assert_eq!(tables.fcb.firmware_blocks(1, &G), 20..21);
        assert_eq!(tables.fcb.dbbt_place(&G).unwrap(), (4, 0));
        assert_eq!(tables.bad, [BAD]);

        // Copies that don't read are passed over.
        let erased = vec![0xFF; G.raw_block()];
        let mut some = raw.clone();
        for n in [0, 1, 2, 4, 5, 7] {
            set_block(&mut some, n, &erased);
        }
        assert_eq!(read(&some).unwrap().bad, [BAD]);
        // What any copy of the list names counts, once, and in order.
        let mut lists = raw.clone();
        set_block(&mut lists, 5, &bad_block_list(&[30, BAD]));
        set_block(&mut lists, 7, &bad_block_list(&[7]));
        assert_eq!(read(&lists).unwrap().bad, [7, BAD, 30]);

        let error = |raw: &[u8]| read(raw).unwrap_err().to_string();
        let mut none = raw.clone();
        for n in 0..4 {
            set_block(&mut none, n, &erased);
        }
        assert_eq!(
            error(&none),
            "the boot table in blocks 0-3 can't be read: no boot table (FCB) of the known kind"
        );
        let mut none = raw.clone();
        for n in 4..8 {
            set_block(&mut none, n, &erased);
        }
        assert!(error(&none).contains("(DBBT)"), "{}", error(&none));

        // The list starts in one of blocks 4-7, the table in the same block.
        let list_at = |page| {
            let mut raw = raw.clone();
            set_block(&mut raw, 0, &boot_table_with_list_at(page, FIRMWARE));
            set_block(&mut raw, 5, &bad_block_list(&[9]));
            raw
        };
        assert_eq!(read(&list_at(5 * 64)).unwrap().bad, [9, BAD]);
        assert_eq!(read(&list_at(6 * 64)).unwrap().bad, [BAD]);
        for page in [0, 3 * 64, 4 * 64 + 60, 4 * 64 + 63, 8 * 64, u32::MAX] {
            assert_eq!(
                error(&list_at(page)),
                "the boot table points to an unexpected place for the DBBT",
                "{page}"
            );
        }
        let last = error(&list_at(4 * 64 + 59));
        assert!(last.starts_with("no list of bad blocks"), "{last}");

        // HP's program fills what the boot table gives it, others don't.
        let page = |raw: &[u8], n| tables.fcb.layout.decode(&physical_page(&G, raw, n));
        assert_eq!(tables.fcb.is_hps(&page(&raw, 768), &G), Some(true));
        assert_eq!(tables.fcb.is_hps(&page(&raw, 1280), &G), Some(false));
        assert_eq!(tables.fcb.is_hps(&page(&raw, 1024), &G), None);
        let shorter = boot_table_block([(768, 199), FIRMWARE[1]]);
        let mut other = raw.clone();
        set_block(&mut other, 0, &shorter);
        let fcb = read(&other).unwrap().fcb;
        assert_eq!(fcb.is_hps(&page(&raw, 768), &G), Some(false));
    }

    /// What may go into blocks 0-3: a whole copy of the same table that the
    /// boot ROM can read, and nothing else.
    #[test]
    fn copies_of_the_boot_table() {
        use super::testing::{
            FIRMWARE, bch_generator, boot_table_block, boot_table_with_list_at, nand,
        };
        let table = boot_table(&G, &nand()).unwrap();
        let check = |block: &[u8]| {
            let checked = check_new_boot_table(&G, block, &table);
            checked.map_err(|e| e.to_string())
        };
        let copy = boot_table_block(FIRMWARE);
        assert_eq!(check(&copy), Ok(()));
        // All that `prime` knows of the table counts.
        let [boot, spare] = FIRMWARE;
        for other in [
            boot_table_block([(boot.0 + 1, boot.1), spare]),
            boot_table_block([(boot.0, boot.1 + 1), spare]),
            boot_table_block([boot, (spare.0 + 1, spare.1)]),
            boot_table_block([boot, (spare.0, spare.1 + 1)]),
            boot_table_with_list_at(257, FIRMWARE),
        ] {
            assert!(Fcb::parse(&physical_page(&G, &other, 0), &G).is_ok());
            let e = check(&other).unwrap_err();
            assert_eq!(e, "it says something else than the calculator's boot table");
        }
        // Damaged, erased, with more in the pages after the first.
        let with = |at: usize, bits: u8| {
            let mut block = copy.clone();
            block[at] ^= bits;
            check(&block).unwrap_err()
        };
        assert_eq!(
            with(100, 1),
            "the boot table (FCB) is damaged: wrong checksum"
        );
        let e = check(&vec![0xFF; G.raw_block()]).unwrap_err();
        assert_eq!(e, "no boot table (FCB) of the known kind");
        for at in [2112, 2112 + 2048, 64 * 2112 - 1] {
            assert_eq!(
                with(at, 1),
                "there is more than the boot table in its block"
            );
        }
        // A wrong bit anywhere that the boot ROM's code covers: in the
        // metadata, a chunk's data or its parity. It ends at byte 1576.
        let page = physical_page(&G, &copy, 0);
        let with_bits = |wrong: &mut dyn Iterator<Item = usize>| {
            let mut page = page.clone();
            wrong.for_each(|at| page[at / 8] ^= 1 << (at % 8));
            let mut block = copy.clone();
            block[..2112].copy_from_slice(&LINUX.raw_from_physical(&page, 2048));
            check(&block)
        };
        let with_bit = |at: usize| with_bits(&mut iter::once(at));
        const END: usize = 1576 * 8;
        for at in (0..END).step_by(131).chain([1, 31 * 8 + 7, END - 1]) {
            let e = with_bit(at).unwrap_err();
            let chunk = (at / 8).saturating_sub(32) / 193;
            let in_data = at / 8 >= 32 && (at / 8 - 32) % 193 < 128;
            if chunk < 2 && in_data {
                assert!(!e.contains("bits"), "{at}: {e}");
            } else {
                assert_eq!(
                    e, "the boot table (FCB) is damaged: wrong error-correction bits",
                    "{at}"
                );
            }
        }
        for at in [END, 2048 * 8, 2112 * 8 - 1] {
            assert_eq!(with_bit(at), Ok(()), "{at}");
        }
        // Wrong bits that a code for fewer of them would not see.
        for corrects in [1, 9, 39, 40] {
            let generator = bch_generator(corrects);
            let chunk = (32 + 5 * 193) * 8 + 77;
            let wrong = (0..generator.len()).filter(|&i| generator[i]);
            let found = with_bits(&mut wrong.map(|i| chunk + i));
            assert_eq!(found.is_ok(), corrects == 40, "{corrects}: {found:?}");
        }
    }

    /// The blocks that a boot program needs, by the length in its header.
    #[test]
    fn program_blocks() {
        use super::testing::{FIRMWARE, program};
        let fcb = Fcb {
            firmware: FIRMWARE,
            dbbt_page: 256,
            layout: layout(),
        };
        let mut page = program(20, 1);
        page.truncate(2048);
        let mut needs = |bytes: u32| {
            page[IVT_OFFSET + 0x24..][..4].copy_from_slice(&bytes.to_le_bytes());
            fcb.program_blocks(&page, &G)
        };
        for (bytes, end) in [
            (0, 13),
            (1, 13),
            (20 * 2048, 13),
            (64 * 2048, 13),
            (64 * 2048 + 1, 14),
            (128 * 2048, 14),
            (199 * 2048, 16),
            (200 * 2048, 16),
            // Not more than the boot table gives it.
            (257 * 2048, 16),
            (u32::MAX, 16),
        ] {
            assert_eq!(needs(bytes), Some(12..end), "{bytes}");
        }
        assert_eq!(fcb.program_blocks(&[0xFF; 2048], &G), None);
        // HP's own, on the calculator.
        let hp = Fcb {
            firmware: [(768, 3918), (4736, 175)],
            ..fcb
        };
        let first_page = &program(3918, 1)[..2048];
        assert_eq!(hp.program_blocks(first_page, &G), Some(12..74));
        assert_eq!(hp.is_hps(first_page, &G), Some(true));
        // An absurd boot table: beyond the NAND, not back at its start.
        let absurd = Fcb {
            firmware: [(u32::MAX - 63, 3918), (4736, u32::MAX)],
            ..hp
        };
        let last = u32::MAX / 64;
        assert_eq!(absurd.program_blocks(first_page, &G), Some(last..last + 1));
        assert_eq!(absurd.firmware_blocks(1, &G), 74..last + 1);
    }

    #[test]
    fn generator_polynomial() {
        // Computed independently; this code's parity matched all of HP's pages.
        let bch = Bch::new(4).unwrap();
        assert_eq!(bch.bits, 52);
        assert_eq!(bch.generator | 1 << 52, 0x14523043ab86ab);
        assert!(Bch::new(40).is_err());
    }

    #[test]
    fn parity_is_a_remainder() {
        // A codeword (message, then parity) leaves no remainder.
        let bch = Bch::new(4).unwrap();
        let message: Vec<bool> = noise(64, 7)
            .iter()
            .flat_map(|b| (0..8).map(move |i| b >> i & 1 != 0))
            .collect();
        let parity = bch.parity(message.iter().copied());
        let codeword = message
            .iter()
            .copied()
            .chain((0..bch.bits).map(|i| parity >> (bch.bits - 1 - i) & 1 != 0));
        let top = 1u128 << (bch.bits - 1);
        let mut rest = 0u128;
        for b in codeword {
            // Plain division, without the x^bits shift of `parity`.
            rest = rest << 1 | b as u128;
            if rest & top << 1 != 0 {
                rest ^= bch.generator | top << 1;
            }
        }
        assert_eq!(rest, 0);
    }

    #[test]
    fn linux_raw_view_round_trip() {
        let raw = noise(2112, 1);
        let physical = LINUX.physical_from_raw(&raw, 2048);
        assert_eq!(LINUX.raw_from_physical(&physical, 2048), raw);
        // Metadata and the first chunk are byte aligned. Physical byte 0 is
        // the data bit 3 * 4096 + (2048 * 8 - 80 - 3 * (4096 + 26)) of the raw
        // view, swapped with the marker, which Linux shows as the first OOB byte.
        assert_eq!(physical[10..522], raw[..512]);
        assert_eq!(physical[1..10], raw[2049..2058]);
        assert_eq!(physical[0], byte_at(&raw, 16226));
        assert_eq!(physical[2048], raw[2048]);
    }

    #[test]
    fn firmware_pages() {
        let layout = layout();
        let data = noise(2048, 3);
        let page = layout.encode(&data, 2112);
        assert_eq!(page[2048], 0xFF, "the bad block marker stays good");
        assert_eq!(page[..34], [0xFF; 34]);
        assert_eq!(page[2110..], [0, 0]);
        assert_eq!(layout.decode(&page), data);
        assert_eq!(marker_position(&layout, 2048), Some((1992, 4)));
    }

    #[test]
    fn images() {
        // IVT at 0x80000400, boot data right after it, no DCD, 0x1400 bytes.
        let mut imx = vec![0u8; 0x1000];
        imx[..4].copy_from_slice(&[0xD1, 0x00, 0x20, 0x40]);
        imx[0x10..0x14].copy_from_slice(&0x8000_0420u32.to_le_bytes());
        imx[0x14..0x18].copy_from_slice(&0x8000_0400u32.to_le_bytes());
        imx[0x20..0x24].copy_from_slice(&0x8000_0000u32.to_le_bytes());
        imx[0x24..0x28].copy_from_slice(&0x1400u32.to_le_bytes());
        let image = firmware_image(&imx).unwrap();
        assert_eq!(image.len(), 0x1400);
        assert_eq!(image[..0x400], [0xFF; 0x400]);
        assert_eq!(image[0x400..0x1400], imx[..]);
        assert_eq!(boot_length(&image[..2048]), Some(0x1400));
        assert_eq!(boot_length(&[0xFF; 2048]), None);
        assert_eq!(boot_length(&image[..0x410]), None);
        // Loaded at the IVT itself: refused.
        imx[0x20..0x24].copy_from_slice(&0x8000_0400u32.to_le_bytes());
        assert!(firmware_image(&imx).is_err());
        assert!(firmware_image(b"not an image at all, really not").is_err());
    }

    #[test]
    fn whole_blocks() {
        let fcb = Fcb {
            firmware: [(768, 3918), (4736, 175)],
            dbbt_page: 256,
            layout: layout(),
        };
        // Exactly 2 pages, 64 + 1 pages, and half a page.
        for (len, blocks) in [(2 * 2048, 1), (65 * 2048, 2), (1024, 1)] {
            let image = noise(len, 9);
            let (first, raw) = encode_firmware(&fcb, &image, &G).unwrap();
            assert_eq!((first, raw.len()), (12, blocks * G.raw_block()));
            for (n, raw) in raw.chunks(G.raw_page()).enumerate() {
                let data = fcb.layout.decode(&LINUX.physical_from_raw(raw, 2048));
                let mut want = image
                    .get(n * 2048..len.min((n + 1) * 2048))
                    .unwrap_or_default()
                    .to_vec();
                want.resize(2048, 0xFF);
                assert_eq!(data, want, "page {n}");
            }
        }
        let too_big = vec![0xFF; 2048 * 3919];
        assert!(encode_firmware(&fcb, &too_big, &G).is_err());
    }

    /// Against a real backup, if there is one next to the tool: HP's boot
    /// programs must come out of this code bit for bit.
    #[test]
    fn real_backup() {
        use std::io::{Read, Seek, SeekFrom};
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let Some(path) = std::fs::read_dir(&dir).ok().and_then(|entries| {
            entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy().starts_with("hp-prime-backup-"))
                })
                .max()
        }) else {
            eprintln!("no backup next to the tool, skipped");
            return;
        };
        let mut file = std::fs::File::open(&path).unwrap();
        let page = |file: &mut std::fs::File, n: u32| {
            let mut raw = vec![0; 2112];
            file.seek(SeekFrom::Start(4096 + n as u64 * 2112)).unwrap();
            file.read_exact(&mut raw).unwrap();
            raw
        };
        let fcb = Fcb::parse(&LINUX.physical_from_raw(&page(&mut file, 0), 2048), &G).unwrap();
        assert_eq!(fcb.firmware, [(768, 3918), (4736, 175)]);
        assert_eq!(fcb.dbbt_page, 256);
        assert_eq!((fcb.layout.metadata, fcb.layout.bch.bits), (36, 52));
        let data = |file: &mut std::fs::File, n| {
            fcb.layout
                .decode(&LINUX.physical_from_raw(&page(file, n), 2048))
        };
        let bad = dbbt_bad_blocks(&data(&mut file, 256), &data(&mut file, 260)).unwrap();
        assert_eq!(bad, [1215, 1664, 3159, 3592]);
        // The same from all copies of both tables.
        let mut first = vec![0; TABLE_BLOCKS as usize * G.raw_block()];
        file.seek(SeekFrom::Start(4096)).unwrap();
        file.read_exact(&mut first).unwrap();
        let tables = Tables::read(&G, &first).unwrap();
        assert_eq!((tables.fcb.firmware, tables.bad), (fcb.firmware, bad));
        for block in first.chunks(G.raw_block()).take(4) {
            check_new_boot_table(&G, block, &fcb).unwrap();
        }
        for copy in 4..8 {
            let block = &first[copy * G.raw_block()..][..G.raw_block()];
            let bad = bad_blocks(&fcb, &G, block, 0).unwrap();
            assert_eq!(bad, [1215, 1664, 3159, 3592], "copy {copy}");
        }
        for (first, count) in fcb.firmware {
            for n in first..first + count {
                let raw = page(&mut file, n);
                let physical = LINUX.physical_from_raw(&raw, 2048);
                let again = fcb.layout.encode(&fcb.layout.decode(&physical), 2112);
                assert!(again == physical, "page {n} is not reproduced");
                assert!(LINUX.raw_from_physical(&again, 2048) == raw);
            }
        }
        // HP's boot programs have their header 1 KiB in, like ours, and fill
        // exactly the pages the boot table gives them.
        assert_eq!(data(&mut file, 768)[0x400..0x404], [0xD1, 0x00, 0x20, 0x41]);
        for (first, count) in fcb.firmware {
            let length = boot_length(&data(&mut file, first)).unwrap();
            assert_eq!(length.div_ceil(2048), count as usize);
        }
    }
}
