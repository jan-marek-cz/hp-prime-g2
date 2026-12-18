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
