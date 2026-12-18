//! The page formats of the NAND, for `prime install`.
//!
//! One 2112-byte page has three views:
//!
//! - **Physical**: the bytes in the order they are on the chip.
//! - **Linux's raw view**, which backups hold and `nandwrite -n -o` takes.
//!   Linux's driver (gpmi-nand) assumes its own ECC layout and reorders the
//!   bytes by it: the data chunks first, then metadata and parity bits in the
//!   OOB. It also swaps byte 0 with byte 2048, the bad block marker. For this
//!   chip the helper Linux uses 10 bytes of metadata and BCH with 2-bit
//!   correction.
//! - **The boot ROM's view**, described by its table, the FCB: metadata and
//!   data, in chunks that are each followed by their BCH parity bits.
//!
//! None of this is documented for the Prime. It was worked out from a backup
//! (README.md, "How `prime install` writes the flash"). Every install checks it
//! against HP's spare boot program on the calculator first.

use crate::Result;
use crate::format::Geometry;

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
#[derive(Debug)]
pub struct Bch {
    /// Parity bits per chunk: 13 for each bit the code can correct.
    pub bits: usize,
    /// The generator polynomial without its highest term (x^bits).
    generator: u128,
}

impl Bch {
    /// The field's polynomial, x^13 + x^4 + x^3 + x + 1.
    const FIELD: u32 = 0x201B;

    /// A code that corrects `t` bits; 1 to 9, so that the parity fits a u128.
    pub fn new(t: usize) -> Result<Bch> {
        if !(1..=9).contains(&t) {
            return Err(format!("BCH with {t}-bit correction is not supported").into());
        }
        const N: usize = (1 << 13) - 1;
        let mut exp = vec![0u32; N];
        let mut log = vec![0usize; N + 1];
        let mut x = 1;
        for (i, e) in exp.iter_mut().enumerate() {
            *e = x;
            log[x as usize] = i;
            x <<= 1;
            if x >> 13 != 0 {
                x ^= Self::FIELD;
            }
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

/// What the helper Linux uses for the Prime's NAND: the chip's minimum.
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
#[derive(Debug)]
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

/// The boot ROM's table (Firmware Configuration Block), as far as `install`
/// needs it.
#[derive(Debug)]
pub struct Fcb {
    /// The boot program and its spare copy: first page and number of pages.
    pub firmware: [(u32, u32); 2],
    /// First page of the search area for the DBBT, the boot ROM's list of
    /// bad blocks.
    pub dbbt_page: u32,
    pub layout: FirmwareLayout,
}

/// The FCB page: 32 bytes of metadata, then chunks of 128 bytes, each followed
/// by 65 bytes of BCH parity (40-bit correction). The table fits the first two.
const FCB_METADATA: usize = 32;
const FCB_CHUNK: usize = 128;
const FCB_PARITY: usize = 65;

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
            return Err("block 0 holds no boot table (FCB) of the known kind".into());
        }
        let sum = fcb[4..]
            .iter()
            .fold(0u32, |sum, &b| sum.wrapping_add(b as u32));
        if !sum != field(0) {
            return Err("the boot table (FCB) in block 0 is damaged: wrong checksum".into());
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

#[cfg(test)]
mod tests {
    use super::*;

    const G: Geometry = Geometry {
        page_size: 2048,
        oob_size: 64,
        block_size: 128 * 1024,
        blocks: 4096,
    };

    fn layout() -> FirmwareLayout {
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
