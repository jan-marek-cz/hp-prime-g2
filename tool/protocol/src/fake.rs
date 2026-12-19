//! A NAND that behaves like the G2's chip where it matters for writing, for
//! the tests of [`crate::device::serve`] on the computer (feature `fake`,
//! which `prime`'s tests use too). It keeps only the pages that are not
//! erased.
//!
//! - A program only turns bits from 1 to 0. The pages of a block must be
//!   programmed in increasing order, each at most once per erase.
//! - An erase sets the whole block to 0xFF. Erasing a block that left the
//!   factory marked bad loses the mark for good.
//! - Anything the real chip must never see is recorded in
//!   [`FakeChip::violations`], which the tests check is empty.
//! - Failures can be injected: a status that says "failed", a timeout, a
//!   read error, a flipped bit on a read, a byte that does not program, and
//!   write protection that does not follow WP#.

use std::collections::{HashMap, HashSet};

use crate::device::{Done, NandError, RawNand, STATUS_FAILED, STATUS_READY, STATUS_WRITABLE};
use crate::{FCB_BLOCKS, Geometry};

/// Status bit 5, the cache's ready bit: set along with bit 6 here.
const CACHE_READY: u8 = 0x20;

/// The blocks the factory marked bad on the user's G2.
pub const G2_BAD: [u32; 4] = [1215, 1664, 3159, 3592];

/// The helper's NAND driver codes for an erase and a program whose chip
/// stays busy (`nand::describe`): what a timeout here returns.
pub const ERASE_BUSY: u16 = 83;
pub const PROGRAM_BUSY: u16 = 93;

/// What was asked of the chip, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Read(u32),
    Erase(u32),
    Program(u32),
}

#[derive(Default)]
pub struct FakeChip {
    pub geometry: Geometry,
    /// Pages that are not erased.
    pages: HashMap<u32, Vec<u8>>,
    /// Pages programmed since their block's last erase.
    programmed: HashSet<u32>,
    /// For each block, the last page (in the block) programmed since its
    /// erase.
    last: HashMap<u32, u32>,
    /// Blocks that left the factory marked bad.
    factory_bad: HashSet<u32>,
    /// Reads of each page so far.
    reads: HashMap<u32, u32>,
    pub log: Vec<Op>,
    pub violations: Vec<String>,
    /// Erases of each block so far.
    pub erases: HashMap<u32, u32>,
    /// Blocks whose erase reports "failed" (it erases anyway).
    pub fail_erase: HashSet<u32>,
    /// Pages whose program reports "failed" (it programs anyway).
    pub fail_program: HashSet<u32>,
    /// Blocks whose erase never gets ready: half of the block is erased.
    pub timeout_erase: HashSet<u32>,
    /// Pages whose program never gets ready: half of the page is programmed.
    pub timeout_program: HashSet<u32>,
    /// WP# going high does not reach the chip: it stays write protected
    /// (status bit 7 stays 0), and erases and programs do nothing.
    pub wp_ignored: bool,
    /// WP# does not go low again (status bit 7 stays 1). That is also what a
    /// chip without a working WP# shows.
    pub wp_stuck: bool,
    /// Page -> (skip, times, code): after `skip` more reads of it, the next
    /// `times` fail with this code.
    pub read_errors: HashMap<u32, (u32, u32, u16)>,
    /// Page -> (skip, times): after `skip` more reads of it, the next
    /// `times` come back with bit 0 of byte 0 flipped.
    pub flips: HashMap<u32, (u32, u32)>,
    /// Pages where byte 100 does not program: it stays as it was.
    pub weak: HashSet<u32>,
    /// Pages whose reads report success but leave the buffer as it was.
    pub lazy: HashSet<u32>,
}

impl FakeChip {
    /// An erased chip of the G2's geometry.
    pub fn new() -> FakeChip {
        FakeChip::with(Geometry {
            page_size: 2048,
            oob_size: 64,
            pages_per_block: 64,
            blocks: 4096,
        })
    }

    /// An erased chip of this geometry.
    pub fn with(geometry: Geometry) -> FakeChip {
        FakeChip {
            geometry,
            ..FakeChip::default()
        }
    }

    /// The G2 as the factory and HP left it, as far as writing is
    /// concerned: an FCB in blocks 0-3 and the blocks the factory marked bad
    /// ([`G2_BAD`]).
    pub fn g2() -> FakeChip {
        let mut chip = FakeChip::new();
        for block in 0..FCB_BLOCKS {
            let page = chip.fcb_page(block as u8);
            chip.set_page(block * chip.ppb(), &page);
        }
        for block in G2_BAD {
            chip.mark_factory_bad(block);
        }
        chip
    }

    fn raw_page(&self) -> usize {
        self.geometry.raw_page()
    }

    fn ppb(&self) -> u32 {
        self.geometry.pages_per_block
    }

    /// Sets a page as if it had been programmed since its block's erase.
    pub fn set_page(&mut self, page: u32, data: &[u8]) {
        assert_eq!(data.len(), self.raw_page());
        let (block, n) = (page / self.ppb(), page % self.ppb());
        if data.iter().all(|&b| b == 0xFF) {
            self.pages.remove(&page);
            self.programmed.remove(&page);
            return;
        }
        self.pages.insert(page, data.to_vec());
        self.programmed.insert(page);
        let last = self.last.entry(block).or_insert(n);
        *last = (*last).max(n);
    }

    /// Sets a whole block, page by page (`data` in chip order).
    pub fn set_block(&mut self, block: u32, data: &[u8]) {
        assert_eq!(data.len(), self.geometry.raw_block());
        for (n, page) in data.chunks(self.raw_page()).enumerate() {
            self.set_page(block * self.ppb() + n as u32, page);
        }
    }

    /// Marks `block` bad as the factory does: pages 0 and 1 all 0x00.
    pub fn mark_factory_bad(&mut self, block: u32) {
        let zeros = vec![0u8; self.raw_page()];
        let first = block * self.ppb();
        self.set_page(first, &zeros);
        self.set_page(first + 1, &zeros);
        self.factory_bad.insert(block);
    }

    /// A page 0 of an FCB block as HP wrote them: "FCB " at byte 36, version
    /// 1 at byte 40, and 0x00 at byte 2048, where a bad-block mark would be.
    pub fn fcb_page(&self, seed: u8) -> Vec<u8> {
        let mut page: Vec<u8> = (0..self.raw_page())
            .map(|i| (i as u8).wrapping_mul(13).wrapping_add(seed))
            .collect();
        page[36..40].copy_from_slice(b"FCB ");
        page[40..44].copy_from_slice(&[0, 0, 0, 1]);
        page[self.geometry.page_size as usize] = 0;
        page
    }

    /// Erases `block` as if it had happened before the test: no log, no
    /// count.
    pub fn wipe(&mut self, block: u32) {
        let first = block * self.ppb();
        for page in first..first + self.ppb() {
            self.pages.remove(&page);
            self.programmed.remove(&page);
        }
        self.last.remove(&block);
    }

    pub fn page(&self, page: u32) -> Vec<u8> {
        self.pages
            .get(&page)
            .cloned()
            .unwrap_or_else(|| vec![0xFF; self.raw_page()])
    }

    /// The raw pages of `block`, in chip order.
    pub fn block(&self, block: u32) -> Vec<u8> {
        let first = block * self.ppb();
        (first..first + self.ppb())
            .flat_map(|p| self.page(p))
            .collect()
    }

    pub fn erased(&self, block: u32) -> bool {
        let first = block * self.ppb();
        (first..first + self.ppb()).all(|p| !self.pages.contains_key(&p))
    }

    /// The erases and programs in the log.
    pub fn changes(&self) -> Vec<Op> {
        self.log
            .iter()
            .copied()
            .filter(|op| !matches!(op, Op::Read(_)))
            .collect()
    }

    /// The status bytes of an operation that got done: while WP# is high,
    /// then after it went low.
    fn done(&self, failed: bool) -> Done {
        let fail = if failed { STATUS_FAILED } else { 0 };
        let ready = STATUS_WRITABLE | STATUS_READY | CACHE_READY | fail;
        Done {
            ready,
            protected: if self.wp_stuck {
                ready
            } else {
                ready & !STATUS_WRITABLE
            },
        }
    }

    /// The status bytes while the chip ignores WP#: protected throughout.
    fn protected(&self) -> Done {
        let status = STATUS_READY | CACHE_READY;
        Done {
            ready: status,
            protected: status,
        }
    }
}

impl RawNand for FakeChip {
    async fn read_page(&mut self, page: u32, buf: &mut [u8]) -> Result<(), NandError> {
        self.log.push(Op::Read(page));
        assert_eq!(buf.len(), self.raw_page(), "read of page {page}");
        if page >= self.geometry.blocks * self.ppb() {
            self.violations
                .push(format!("read of page {page}, beyond the chip"));
            return Err(NandError(1));
        }
        let read = self.reads.entry(page).or_default();
        let nth = *read;
        *read += 1;
        if let Some(&(skip, times, code)) = self.read_errors.get(&page)
            && nth >= skip
            && nth - skip < times
        {
            buf.fill(0x5A);
            return Err(NandError(code));
        }
        if self.lazy.contains(&page) {
            return Ok(());
        }
        buf.copy_from_slice(&self.page(page));
        if let Some(&(skip, times)) = self.flips.get(&page)
            && nth >= skip
            && nth < skip + times
        {
            buf[0] ^= 1;
        }
        Ok(())
    }

    async fn erase_block(&mut self, block: u32) -> Result<Done, NandError> {
        self.log.push(Op::Erase(block));
        if block >= self.geometry.blocks {
            self.violations
                .push(format!("erase of block {block}, beyond the chip"));
            return Err(NandError(1));
        }
        if self.wp_ignored {
            return Ok(self.protected());
        }
        if self.factory_bad.contains(&block) {
            self.violations.push(format!(
                "erased block {block}, which the factory marked bad: the mark is lost"
            ));
        }
        *self.erases.entry(block).or_default() += 1;
        if self.timeout_erase.contains(&block) {
            let first = block * self.ppb();
            for page in first..first + self.ppb() / 2 {
                self.pages.remove(&page);
            }
            return Err(NandError(ERASE_BUSY));
        }
        self.wipe(block);
        Ok(self.done(self.fail_erase.contains(&block)))
    }

    async fn program_page(&mut self, page: u32, data: &[u8]) -> Result<Done, NandError> {
        self.log.push(Op::Program(page));
        assert_eq!(data.len(), self.raw_page(), "program of page {page}");
        let (block, n) = (page / self.ppb(), page % self.ppb());
        if block >= self.geometry.blocks {
            self.violations
                .push(format!("program of page {page}, beyond the chip"));
            return Err(NandError(1));
        }
        if self.wp_ignored {
            return Ok(self.protected());
        }
        if self.factory_bad.contains(&block) {
            self.violations.push(format!(
                "programmed page {page} of block {block}, which the factory marked bad"
            ));
        }
        if self.programmed.contains(&page) {
            self.violations
                .push(format!("page {page} programmed twice without an erase"));
        }
        if let Some(&last) = self.last.get(&block)
            && n <= last
        {
            self.violations.push(format!(
                "page {n} of block {block} programmed after page {last}: out of order"
            ));
        }
        if data.iter().all(|&b| b == 0xFF) {
            self.violations.push(format!(
                "page {page} programmed with 0xFF only: it uses up a partial program"
            ));
        }
        let mut cells = self.page(page);
        let timeout = self.timeout_program.contains(&page);
        let end = if timeout { data.len() / 2 } else { data.len() };
        for (i, (cell, &bit)) in cells.iter_mut().zip(data).enumerate().take(end) {
            if !(i == 100 && self.weak.contains(&page)) {
                *cell &= bit;
            }
        }
        self.pages.insert(page, cells);
        self.programmed.insert(page);
        self.last.insert(block, n);
        if timeout {
            return Err(NandError(PROGRAM_BUSY));
        }
        Ok(self.done(self.fail_program.contains(&page)))
    }
}
