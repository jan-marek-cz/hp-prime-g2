//! The helper Linux that reads and writes the NAND: U-Boot, a Linux kernel,
//! the Prime's device tree and NXP's "mfgtools" RAM disk with `nanddump` and
//! friends. All of it from zephray's prinux release v0.1, the same files his
//! own backup scripts use. It runs from RAM and is gone after a restart.
//!
//! Downloaded once into the cache folder. Every file is checked against the
//! SHA-256 below before each use.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::format::Geometry;
use crate::util::{cache_dir, sha256_file};

const URL: &str = "https://github.com/zephray/prinux/releases/download/v0.1/flash_utility.tar.gz";
const ARCHIVE_SHA256: &str = "cfa5559470874adedabd9fa20e5b05b52309d65bf2dd61c54be70631364f3bab";
const NAME: &str = "prinux-v0.1";

/// The files used from the archive's `flash_utility/boot` folder.
const FILES: [(&str, &str); 4] = [
    (
        "u-boot-dtb-nomtdpart.imx",
        "607b485a4eef1cab664bfa45ee65882251f911eac8aa4ea190a38e2fe0930ce5",
    ),
    (
        "zImage",
        "0e042fcc4c1f447b60756c95675f62b61592323b739894a17075a20a9b465dfe",
    ),
    (
        "imx6ull-14x14-prime-nobbt.dtb",
        "0f2b1fee425756299b08816e443a0a9a7e49544a8541f514846a20a9cf06afa0",
    ),
    (
        "fsl-image-mfgtool-initramfs-imx_mfgtools.cpio.gz.u-boot",
        "aa946d96e13c812cb9ca0e6a7c7c4405adbd154525023b2eaf9dc24aec0509d9",
    ),
];

pub const DESCRIPTION: &str = "prinux v0.1 helper Linux (zephray), nanddump --noecc --oob";

pub struct Helper {
    /// The folder with the boot files.
    boot: PathBuf,
}

impl Helper {
    /// Download the helper if needed, and check its files.
    pub fn get() -> Result<Helper> {
        let cache = cache_dir()?;
        let helper = Helper {
            boot: cache.join(NAME).join("flash_utility").join("boot"),
        };
        if helper.check().is_err() {
            download(&cache)?;
        }
        helper.check()?;
        Ok(helper)
    }

    fn check(&self) -> Result<()> {
        for (name, expected) in FILES {
            let path = self.boot.join(name);
            if sha256_file(&path)? != expected {
                return Err(
                    format!("{} is damaged, delete it to download again", path.display()).into(),
                );
            }
        }
        Ok(())
    }

    /// A boot file's path relative to the folder uuu runs in (`work_dir`).
    pub fn relative(&self, name: &str) -> String {
        format!("../{NAME}/flash_utility/boot/{name}")
    }

    /// Write into `dir` a U-Boot that first erases `blocks`, with `nand scrub`,
    /// which ignores bad block markers, and then starts the helper Linux as
    /// usual. Returns its file name, relative to `dir`.
    pub fn scrub_uboot(&self, dir: &Path, geometry: &Geometry, blocks: &[u32]) -> Result<String> {
        let image = fs::read(self.boot.join(UBOOT))?;
        let patched = patch_env(&image, &scrub_commands(geometry, blocks))?;
        let name = "u-boot-scrub.imx";
        fs::write(dir.join(name), patched)?;
        Ok(name.to_owned())
    }
}

pub const UBOOT: &str = "u-boot-dtb-nomtdpart.imx";

/// `nand scrub` commands for U-Boot, one per run of consecutive blocks.
/// U-Boot reads the numbers as hex.
fn scrub_commands(geometry: &Geometry, blocks: &[u32]) -> String {
    let mut commands = String::new();
    let mut i = 0;
    while i < blocks.len() {
        let mut j = i;
        while j + 1 < blocks.len() && blocks[j + 1] == blocks[j] + 1 {
            j += 1;
        }
        commands += &format!(
            "nand scrub -y {:#x} {:#x};",
            geometry.offset(blocks[i]),
            geometry.offset(blocks[j] - blocks[i] + 1)
        );
        i = j + 1;
    }
    commands
}

/// What U-Boot runs when it was started over USB: set up Linux's command line
/// and start the kernel, RAM disk and device tree that uuu loaded.
const BOOTCMD_MFG: &str = "run mfgtool_args;bootz ${loadaddr} ${initrd_addr} ${fdt_addr};";

/// U-Boot with `commands` in front of its `bootcmd_mfg`.
///
/// Started over USB, prinux's U-Boot (NXP's 2018.03) loads its built-in
/// default environment, not one from the flash, and runs `bootcmd_mfg`. That
/// environment is a block of `name=value` strings, each ending in a zero byte,
/// with one more zero byte at the end. It is rewritten in place, as long as
/// before: the network boot settings make room, the calculator has no network.
/// Nothing else in the image changes, and nothing checks a checksum over it.
pub fn patch_env(image: &[u8], commands: &str) -> Result<Vec<u8>> {
    let unexpected = || "unexpected U-Boot image: its built-in environment is not as expected";
    let key = format!("bootcmd_mfg={BOOTCMD_MFG}\0");
    let at = find(image, key.as_bytes()).ok_or_else(unexpected)?;
    if find(&image[at + 1..], key.as_bytes()).is_some() {
        return Err(unexpected().into());
    }
    // Entries before and after: "name=value" made of printable characters.
    let entry = |bytes: &[u8]| {
        let name_end = bytes.iter().position(|&b| b == b'=');
        name_end.is_some_and(|n| {
            n > 0
                && bytes[..n]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
                && bytes.iter().all(|b| (0x20..0x7f).contains(b))
        })
    };
    let mut start = at;
    while start > 0 {
        let before = &image[..start - 1];
        let previous = before.iter().rposition(|&b| b == 0).map_or(0, |p| p + 1);
        if !entry(&image[previous..start - 1]) {
            break;
        }
        start = previous;
    }
    let end = at + find(&image[at..], b"\0\0").ok_or_else(unexpected)? + 2;
    let old = &image[start..end];
    let entries: Vec<&[u8]> = old[..old.len() - 2].split(|&b| b == 0).collect();
    if !entries.iter().all(|e| entry(e)) {
        return Err(unexpected().into());
    }

    let mut new = Vec::with_capacity(old.len());
    let mut dropped = 0;
    for entry in entries {
        if entry.starts_with(b"netboot=") || entry.starts_with(b"netargs=") {
            dropped += 1;
            continue;
        }
        if entry.starts_with(b"bootcmd_mfg=") {
            new.extend_from_slice(format!("bootcmd_mfg={commands}{BOOTCMD_MFG}").as_bytes());
        } else {
            new.extend_from_slice(entry);
        }
        new.push(0);
    }
    new.push(0);
    if dropped != 2 || new.len() > old.len() {
        return Err(unexpected().into());
    }
    new.resize(old.len(), 0);

    let mut patched = image.to_vec();
    patched[start..end].copy_from_slice(&new);
    Ok(patched)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// The folder for a uuu run, next to the helper in the cache, so that
/// [`Helper::relative`] paths work. Emptied first.
pub fn work_dir() -> Result<PathBuf> {
    let dir = cache_dir()?.join("run");
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("could not empty {}: {e}", dir.display()))?;
    }
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn download(cache: &Path) -> Result<()> {
    println!("Downloading the helper Linux (prinux v0.1, 35 MiB, once) ...");
    let archive = cache.join(format!("{NAME}.tar.gz"));
    let partial = cache.join(format!("{NAME}.tar.gz.part"));
    let status = Command::new("curl")
        .args(["-fL", "--retry", "2", "-o"])
        .arg(&partial)
        .arg(URL)
        .status()
        .map_err(|e| format!("could not start curl: {e}"))?;
    if !status.success() {
        return Err(format!("download failed: {URL}").into());
    }
    if sha256_file(&partial)? != ARCHIVE_SHA256 {
        fs::remove_file(&partial)?;
        return Err(format!("the download from {URL} is not the expected file").into());
    }
    fs::rename(&partial, &archive)?;

    let target = cache.join(NAME);
    if target.exists() {
        fs::remove_dir_all(&target)?;
    }
    fs::create_dir_all(&target)?;
    let status = Command::new("tar")
        .arg("-xzf")
        .arg(&archive)
        .arg("-C")
        .arg(&target)
        .status()
        .map_err(|e| format!("could not start tar: {e}"))?;
    if !status.success() {
        return Err(format!("could not unpack {}", archive.display()).into());
    }
    Ok(())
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

    #[test]
    fn scrub_command_lines() {
        assert_eq!(
            scrub_commands(&G, &[0, 1, 2, 3, 6]),
            "nand scrub -y 0x0 0x80000;nand scrub -y 0xc0000 0x20000;"
        );
    }

    fn env(entries: &[&str]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for entry in entries {
            bytes.extend_from_slice(entry.as_bytes());
            bytes.push(0);
        }
        bytes.push(0);
        bytes
    }

    #[test]
    fn environment_patch() {
        let netboot = format!("netboot=echo Booting from net ...; {}", "x".repeat(200));
        let mfg = format!("bootcmd_mfg={BOOTCMD_MFG}");
        let before = env(&[
            "bootcmd=mmc dev 0",
            "bootdelay=0",
            &mfg,
            "netargs=a",
            &netboot,
        ]);
        let mut image = b"code\0%.*s\0 [noreset]\0".to_vec();
        image.extend_from_slice(&before);
        image.extend_from_slice(b"%s: null device\n\0more code");

        let patched = patch_env(&image, "nand scrub -y 0x0 0x80000;").unwrap();
        assert_eq!(patched.len(), image.len());
        let start = image.len() - before.len() - b"%s: null device\n\0more code".len();
        assert_eq!(patched[..start], image[..start]);
        assert_eq!(
            patched[start + before.len()..],
            image[start + before.len()..]
        );
        let mut expected = env(&[
            "bootcmd=mmc dev 0",
            "bootdelay=0",
            &format!("bootcmd_mfg=nand scrub -y 0x0 0x80000;{BOOTCMD_MFG}"),
        ]);
        expected.resize(before.len(), 0);
        assert_eq!(patched[start..start + before.len()], expected[..]);

        // Too long, or not the U-Boot we know: refused.
        assert!(patch_env(&image, &"x".repeat(400)).is_err());
        assert!(patch_env(b"no environment here", "").is_err());
    }

    /// The real U-Boot from the prinux release, if it is in the cache.
    #[test]
    fn real_uboot() {
        let Ok(cache) = cache_dir() else { return };
        let Ok(image) = fs::read(cache.join(NAME).join("flash_utility/boot").join(UBOOT)) else {
            return;
        };
        let patched = patch_env(&image, &scrub_commands(&G, &[0, 1, 2, 3])).unwrap();
        assert_eq!(patched.len(), image.len());
        let changed: Vec<usize> = (0..image.len())
            .filter(|&i| image[i] != patched[i])
            .collect();
        // Only inside the environment, which is about 2 KiB.
        assert!(changed.last().unwrap() - changed[0] < 2048);
        let text = String::from_utf8_lossy(&patched);
        assert!(text.contains(&format!(
            "bootcmd_mfg=nand scrub -y 0x0 0x80000;{BOOTCMD_MFG}\0"
        )));
        assert!(!text.contains("netboot="));
        assert!(text.contains("mfgtool_args=setenv bootargs rdinit=/linuxrc"));
    }
}
