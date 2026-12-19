//! The address bytes the NAND driver sends. No hardware here: the tests at
//! the end run on the computer, in `tool/helper-tests`, which includes this
//! file with `#[path]`.

/// The 3 row bytes of `page` (counted from the start of the chip), low byte
/// first: what READ and PROGRAM send after the 2 column bytes, and what
/// ERASE sends alone, for the block's first page ([`block_row`]). One
/// function for all of them, so that the bad-block marks the helper checks
/// are those of the block it erases (`PLAN.md` rules 4 and 9).
pub fn row(page: u32) -> [u8; 3] {
    let [low, middle, high, _] = page.to_le_bytes();
    [low, middle, high]
}

/// The 5 address bytes of READ and PROGRAM: column 0 (2 bytes), then the
/// row.
pub fn page_address(page: u32) -> [u8; 5] {
    let [low, middle, high] = row(page);
    [0, 0, low, middle, high]
}

/// The 3 row bytes of ERASE for `block`: the row of its first page.
pub fn block_row(block: u32, pages_per_block: u32) -> [u8; 3] {
    row(block * pages_per_block)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows() {
        // The G2's chip: 64 pages a block.
        assert_eq!(block_row(1, 64), [0x40, 0x00, 0x00]);
        assert_eq!(block_row(1215, 64), [0xC0, 0x2F, 0x01]);
        assert_eq!(block_row(4095, 64), [0xC0, 0xFF, 0x03]);
        assert_eq!(page_address(0), [0; 5]);
        assert_eq!(page_address(1215 * 64 + 1), [0, 0, 0xC1, 0x2F, 0x01]);
        assert_eq!(page_address(4096 * 64 - 1), [0, 0, 0xFF, 0xFF, 0x03]);
        // Pages 0 and 1 of a block, where the marks are, have the block's
        // row with 0 and 1 added.
        let [low, middle, high] = block_row(1664, 64);
        assert_eq!(row(1664 * 64), [low, middle, high]);
        assert_eq!(row(1664 * 64 + 1), [low + 1, middle, high]);
        // A block number taken for a page number would land in blocks 0-63.
        assert_ne!(block_row(1215, 64), row(1215));
    }
}
