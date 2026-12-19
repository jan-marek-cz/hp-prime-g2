//! How a bulk transfer, IN or OUT, is cut into transfer descriptors (dTDs).
//! Only arithmetic: no hardware, so its tests (at the end) run on the
//! computer, in `tool/helper-tests`, which includes this file with
//! `#[path]`.
//!
//! A dTD has five buffer pointers: the first is where its data starts, the
//! others are the next four 4 KiB page boundaries. So one dTD holds 20 KiB
//! less the start's offset into its page, never less than 16 KiB + 1. The
//! controller ends each dTD with a short packet if its length asks for one,
//! so every dTD but the transfer's last carries a whole number of 512-byte
//! packets (512 is also a multiple of the full-speed 64): then only the
//! transfer's last packet is short, and the computer sees one transfer. The
//! other way, a packet from the computer can't be split between two dTDs,
//! so the same cut works for a transfer it sends.

pub const PAGE: u32 = 4096;
/// Pages a dTD reaches.
const PAGES: u32 = 5;
/// What every dTD but the last holds a multiple of.
const UNIT: u32 = 512;

/// The part of a buffer that one dTD moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Piece {
    pub address: u32,
    pub length: u32,
}

/// Cuts the `length` bytes at `address`, from offset `from` on, into at most
/// `pieces.len()` pieces. Returns how many pieces it filled and the offset
/// after the last of them: `length` if it got to the end.
pub fn cut(address: u32, length: u32, from: u32, pieces: &mut [Piece]) -> (usize, u32) {
    let mut at = from;
    let mut used = 0;
    while at < length && used < pieces.len() {
        let start = address + at;
        let room = PAGES * PAGE - start % PAGE;
        let left = length - at;
        let size = if left <= room {
            left
        } else {
            room / UNIT * UNIT
        };
        pieces[used] = Piece {
            address: start,
            length: size,
        };
        used += 1;
        at += size;
    }
    (used, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The start of `.dma`, where the helper's buffer is: page aligned.
    const BUFFER: u32 = 0x8FF4_B000;

    /// Cuts a whole transfer, `batch` pieces at a time as the driver does,
    /// checks the pieces and returns how many batches it took.
    fn check(address: u32, length: u32, batch: usize) -> usize {
        let mut all = Vec::new();
        let (mut from, mut batches) = (0, 0);
        loop {
            let mut pieces = vec![Piece::default(); batch];
            let (used, end) = cut(address, length, from, &mut pieces);
            assert!(used <= batch && end <= length);
            assert!(used > 0, "no progress at {from} of {length}");
            let mut at = from;
            for piece in &pieces[..used] {
                // In order, without gaps, inside the five pages of a dTD.
                assert_eq!(piece.address, address + at);
                assert!(piece.length > 0);
                assert!(
                    piece.address % PAGE + piece.length <= PAGES * PAGE,
                    "{piece:?}"
                );
                at += piece.length;
            }
            assert_eq!(at, end);
            all.extend_from_slice(&pieces[..used]);
            batches += 1;
            if end == length {
                break;
            }
            from = end;
        }
        // Only the transfer's last piece may end with a short packet.
        for piece in &all[..all.len() - 1] {
            assert_eq!(piece.length % UNIT, 0, "{piece:?}");
        }
        assert_eq!(all.iter().map(|piece| piece.length).sum::<u32>(), length);
        batches
    }

    #[test]
    fn block_reply() {
        // A block of the Prime G2's NAND: 64 raw pages of 2112 bytes and a
        // trailer. Six full dTDs from the page-aligned buffer, and the rest.
        let mut pieces = [Piece::default(); 15];
        assert_eq!(cut(BUFFER, 135_184, 0, &mut pieces), (7, 135_184));
        assert!(pieces[..6].iter().all(|piece| piece.length == PAGES * PAGE));
        assert_eq!(pieces[6].length, 135_184 - 6 * PAGES * PAGE);
        assert_eq!(check(BUFFER, 135_184, 15), 1);
    }

    #[test]
    fn short_and_empty() {
        assert_eq!(check(BUFFER, 16, 15), 1);
        assert_eq!(check(BUFFER + 3, 80, 15), 1);
        let mut pieces = [Piece::default(); 15];
        assert_eq!(cut(BUFFER, 0, 0, &mut pieces), (0, 0));
    }

    #[test]
    fn odd_addresses_lengths_and_batches() {
        let offsets = [0, 1, 0x200, 0x7F3, 0xE00, 0xFFF];
        let lengths = [
            1, 511, 512, 513, 4096, 16_384, 16_385, 20_480, 20_481, 40_960, 135_184, 139_264,
            300_000, 1_000_000,
        ];
        for offset in offsets {
            for length in lengths {
                for batch in [1, 2, 3, 15] {
                    check(BUFFER + offset, length, batch);
                }
            }
        }
        // 15 dTDs hold at least 15 times 16 KiB, wherever the data starts.
        let mut pieces = [Piece::default(); 15];
        let (_, end) = cut(BUFFER + 1, 1_000_000, 0, &mut pieces);
        assert!(end >= 15 * 16_384);
    }
}
