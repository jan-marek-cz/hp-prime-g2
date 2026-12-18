//! `prime compare OLD NEW`: compare two backups block by block. Reads the two
//! files and nothing else. Made to check a backup from the Rust helper
//! against one from the helper Linux (being tested).
//!
//! Raw reads have the odd flipped bit, which the firmware's ECC corrects, so
//! pages that differ in at most `NOISE_BITS` bits count as the same, as in
//! `prime restore`.

use std::path::Path;

use sha2::{Digest, Sha256};

use crate::Result;
use crate::format::{Backup, Header, NOISE_BITS, block_list, differing_bits, linux_bad};
use crate::util::{hex, mib};

const USAGE: &str = "usage: prime compare OLD NEW";

/// Blocks read from each file at a time: 8.25 MiB.
const AT_ONCE: u32 = 64;

pub fn run(args: &[String]) -> Result<()> {
    let [old, new] = args else {
        return Err(USAGE.into());
    };
    if old.starts_with('-') || new.starts_with('-') {
        return Err(USAGE.into());
    }
    let (old, new) = (Path::new(old), Path::new(new));
    let mut a = Backup::open(old)?;
    let mut b = Backup::open(new)?;
    println!("Comparing two backups, block by block:");
    for (name, path, header) in [("OLD", old, &a.header), ("NEW", new, &b.header)] {
        println!("  {name}: {}, {}", path.display(), describe(header));
    }
    let report = compare(&mut a, &mut b)?;
    print!("{}", report.text());
    if report.changed.is_empty() {
        Ok(())
    } else {
        Err(format!("the backups differ in {} blocks", report.changed.len()).into())
    }
}

/// "made 2026-12-18 11:16 UTC by prinux v0.1 helper Linux ..."
fn describe(header: &Header) -> String {
    let helper = header
        .notes
        .iter()
        .find(|(key, _)| key == "helper")
        .map_or("an unknown helper", |(_, value)| value.as_str());
    format!("made {} with {helper}", header.created)
}

/// What differs between two backups.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub blocks: u32,
    pub size: u64,
    /// Chip IDs, if both backups know theirs.
    pub chips: Option<(String, String)>,
    /// Blocks with a page that differs in more than `NOISE_BITS` bits.
    pub changed: Vec<u32>,
    /// Pages of those blocks that differ.
    pub changed_pages: u32,
    /// Of `changed`, the blocks with a bad block marker in either backup.
    pub marked_bad: Vec<u32>,
    /// Pages that differ in one or two bits only, outside `changed`.
    pub noisy_pages: u32,
}

/// Compare `old` and `new` block by block. Both files are checked against
/// their SHA-256 on the way: a damaged file gives an error, not a result.
pub fn compare(old: &mut Backup, new: &mut Backup) -> Result<Report> {
    let geometry = old.header.geometry;
    if new.header.geometry != geometry {
        return Err(format!(
            "the backups are of different NANDs: {:?} and {:?}",
            geometry, new.header.geometry
        )
        .into());
    }
    let mut report = Report {
        blocks: geometry.blocks,
        size: geometry.raw_size(),
        chips: old.header.soc_uid.clone().zip(new.header.soc_uid.clone()),
        ..Report::default()
    };
    let (mut hash_old, mut hash_new) = (Sha256::new(), Sha256::new());
    for first in (0..geometry.blocks).step_by(AT_ONCE as usize) {
        let count = AT_ONCE.min(geometry.blocks - first);
        let (then, now) = (old.blocks(first, count)?, new.blocks(first, count)?);
        hash_old.update(&then);
        hash_new.update(&now);
        let size = geometry.raw_block();
        for (i, (then, now)) in then.chunks(size).zip(now.chunks(size)).enumerate() {
            let block = first + i as u32;
            let bits: Vec<u32> = then
                .chunks(geometry.raw_page())
                .zip(now.chunks(geometry.raw_page()))
                .map(|(a, b)| differing_bits(a, b))
                .collect();
            if bits.iter().any(|&n| n > NOISE_BITS) {
                report.changed.push(block);
                report.changed_pages += bits.iter().filter(|&&n| n > 0).count() as u32;
                if linux_bad(&geometry, then) || linux_bad(&geometry, now) {
                    report.marked_bad.push(block);
                }
            } else {
                report.noisy_pages += bits.iter().filter(|&&n| n > 0).count() as u32;
            }
        }
    }
    for (hasher, header, which) in [
        (hash_old, &old.header, "OLD"),
        (hash_new, &new.header, "NEW"),
    ] {
        if hex(&hasher.finalize()) != header.sha256 {
            return Err(format!("{which} is damaged: its SHA-256 does not match").into());
        }
    }
    Ok(report)
}

impl Report {
    /// The report for the terminal, with a verdict at the end.
    pub fn text(&self) -> String {
        let mut lines = vec![
            String::new(),
            format!(
                "Both files are intact: {} blocks, {} each.",
                self.blocks,
                mib(self.size)
            ),
        ];
        lines.push(match &self.chips {
            Some((a, b)) if a == b => format!("Both are from the same calculator (chip ID {a})."),
            Some((a, b)) => format!("Note: they are from different calculators ({a} and {b})."),
            None => "Note: at least one of them does not know its calculator's chip ID.".into(),
        });
        if self.noisy_pages > 0 {
            lines.push(format!(
                "{} pages differ in one or two bits only: normal for raw reads, the\n\
                 firmware's ECC corrects that.",
                self.noisy_pages
            ));
        }
        if !self.changed.is_empty() {
            lines.push(format!(
                "{} blocks differ ({} pages): {}",
                self.changed.len(),
                self.changed_pages,
                block_list(&self.changed)
            ));
        }
        if !self.marked_bad.is_empty() {
            lines.push(format!(
                "Of these, marked bad: {}. Blocks 0-3 hold the boot table; blocks bad\n\
                 from the factory may read differently every time.",
                block_list(&self.marked_bad)
            ));
        }
        lines.push(String::new());
        lines.push(if !self.changed.is_empty() {
            format!(
                "Verdict: the backups differ in {} blocks. If the calculator ran in\n\
                 between, the HP system may have written them.",
                self.changed.len()
            )
        } else if self.noisy_pages > 0 {
            format!(
                "Verdict: the same NAND contents, apart from the odd flipped bit in {} pages.",
                self.noisy_pages
            )
        } else {
            "Verdict: the same NAND contents, bit for bit.".into()
        });
        lines.join("\n") + "\n"
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::format::{Geometry, HEADER_SIZE};

    const G: Geometry = Geometry {
        page_size: 2048,
        oob_size: 64,
        block_size: 128 * 1024,
        blocks: 70,
    };

    /// Made-up NAND contents (more blocks than are read at once), with good
    /// markers.
    fn body() -> Vec<u8> {
        let mut x = 99u32;
        let mut data: Vec<u8> = (0..G.raw_size())
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect();
        for page in data.chunks_mut(G.raw_page()) {
            page[2048] = 0xFF;
        }
        data
    }

    /// A backup file in the temporary folder, deleted when dropped.
    struct TempBackup(PathBuf);

    impl TempBackup {
        fn new(name: &str, body: &[u8], soc_uid: Option<&str>) -> TempBackup {
            let path = std::env::temp_dir().join(format!(
                "prime-test-compare-{}-{name}.bin",
                std::process::id()
            ));
            let header = Header {
                geometry: G,
                created: "2026-12-18 20:00 UTC".into(),
                soc_uid: soc_uid.map(str::to_owned),
                sha256: hex(&Sha256::digest(body)),
                notes: vec![("helper".into(), name.into())],
            };
            let mut file = header.to_bytes();
            file.extend_from_slice(body);
            fs::write(&path, file).unwrap();
            TempBackup(path)
        }

        fn open(&self) -> Backup {
            Backup::open(&self.0).unwrap()
        }
    }

    impl Drop for TempBackup {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    #[test]
    fn same_noisy_and_changed() {
        let old_body = body();
        let old = TempBackup::new("old", &old_body, Some("0123456789ABCDEF"));
        let header = old.open().header;
        assert_eq!(describe(&header), "made 2026-12-18 20:00 UTC with old");

        let same = TempBackup::new("same", &old_body, Some("0123456789ABCDEF"));
        let report = compare(&mut old.open(), &mut same.open()).unwrap();
        assert_eq!(report.changed, []);
        assert_eq!(report.noisy_pages, 0);
        let text = report.text();
        assert!(text.contains("Verdict: the same NAND contents, bit for bit."));
        assert!(text.contains("same calculator (chip ID 0123456789ABCDEF)"));

        let mut noisy = old_body.clone();
        noisy[5] ^= 0x01; // block 0, page 0
        noisy[G.raw_page() + 7] ^= 0x03; // block 0, page 1: two bits
        noisy[66 * G.raw_block() + 100] ^= 0x80; // block 66, past the first read
        let noisy = TempBackup::new("noisy", &noisy, None);
        let report = compare(&mut old.open(), &mut noisy.open()).unwrap();
        assert_eq!(report.changed, []);
        assert_eq!(report.noisy_pages, 3);
        assert_eq!(report.chips, None);
        let text = report.text();
        assert!(text.contains("apart from the odd flipped bit in 3 pages"));

        let mut changed = old_body.clone();
        changed[3 * G.raw_block() + 10] ^= 0x07; // three bits: block 3
        changed[3 * G.raw_block() + 2 * G.raw_page()] ^= 0xFF; // block 3, page 2
        changed[69 * G.raw_block() + G.raw_page() + 2048] = 0; // block 69 now marked bad
        changed[20] ^= 0x01; // noise in block 0
        let changed = TempBackup::new("changed", &changed, Some("FEDCBA9876543210"));
        let report = compare(&mut old.open(), &mut changed.open()).unwrap();
        assert_eq!(report.changed, [3, 69]);
        assert_eq!(report.changed_pages, 3);
        assert_eq!(report.marked_bad, [69]);
        assert_eq!(report.noisy_pages, 1);
        let text = report.text();
        assert!(text.contains("2 blocks differ (3 pages): 3, 69"), "{text}");
        assert!(text.contains("Of these, marked bad: 69."), "{text}");
        assert!(text.contains("Verdict: the backups differ in 2"), "{text}");
        assert!(text.contains("different calculators"), "{text}");
    }

    #[test]
    fn refused() {
        let body = body();
        let good = TempBackup::new("good", &body, None);
        // A changed byte the header doesn't know about.
        let mut damaged = body.clone();
        damaged[1000] ^= 1;
        let mut bytes = fs::read(&good.0).unwrap();
        bytes[HEADER_SIZE..].copy_from_slice(&damaged);
        let bad = TempBackup(good.0.with_extension("damaged"));
        fs::write(&bad.0, bytes).unwrap();
        let e = compare(&mut good.open(), &mut bad.open()).unwrap_err();
        assert!(e.to_string().contains("NEW is damaged"), "{e}");

        // Another layout.
        let other = PathBuf::from(format!("{}.other", good.0.display()));
        let header = Header {
            geometry: Geometry { blocks: 69, ..G },
            created: String::new(),
            soc_uid: None,
            sha256: hex(&Sha256::digest(&body[..69 * G.raw_block()])),
            notes: vec![],
        };
        let mut bytes = header.to_bytes();
        bytes.extend_from_slice(&body[..69 * G.raw_block()]);
        let other = TempBackup({
            fs::write(&other, bytes).unwrap();
            other
        });
        let e = compare(&mut good.open(), &mut other.open()).unwrap_err();
        assert!(e.to_string().contains("different NANDs"), "{e}");

        assert!(run(&["one".into()]).is_err());
    }
}
