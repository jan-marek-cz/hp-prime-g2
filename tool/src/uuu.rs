//! Talking to the calculator through NXP's `uuu`.
//!
//! `uuu` speaks two protocols here: SDP, the boot ROM's recovery mode, to load
//! a program into RAM and start it, and FBK, to run commands on the helper
//! Linux and to copy files to and from it.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::helper::Helper;
use crate::util::which;

/// Run a uuu script. uuu reads the files named in it, and writes the files it
/// copies from the calculator, relative to `dir`.
pub fn run_script(dir: &Path, script: &Script) -> Result<()> {
    fs::write(dir.join("prime.uu"), script.text())?;
    run(dir, &["prime.uu"])
}

/// Run uuu with `args` in `dir`.
pub fn run(dir: &Path, args: &[&str]) -> Result<()> {
    let uuu = find()?;
    let mut command = if needs_sudo() {
        let mut sudo = Command::new("sudo");
        sudo.arg(&uuu);
        sudo
    } else {
        Command::new(&uuu)
    };
    let status = command
        .args(args)
        .current_dir(dir)
        .status()
        .map_err(|e| format!("could not start {}: {e}", uuu.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("uuu stopped with an error ({status})").into())
    }
}

pub fn find() -> Result<PathBuf> {
    if let Some(path) = env::var_os("PRIME_UUU") {
        return Ok(path.into());
    }
    which("uuu")
        .ok_or_else(|| "uuu is not installed. On macOS: `brew install uuu`, see README.md".into())
}

/// macOS gives the calculator's USB device to its own HID driver, and only root
/// may take it over (uuu: "detach kernel driver failure (-3)").
fn needs_sudo() -> bool {
    match env::var("PRIME_SUDO").as_deref() {
        Ok("0") => false,
        Ok("1") => true,
        _ => cfg!(target_os = "macos") && !is_root(),
    }
}

fn is_root() -> bool {
    Command::new("id")
        .arg("-u")
        .output()
        .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).trim() == "0")
}

pub fn sudo_note() -> &'static str {
    if needs_sudo() {
        "uuu runs with sudo, so macOS asks for your password.\n"
    } else {
        ""
    }
}

/// A uuu script, built line by line.
#[derive(Default)]
pub struct Script {
    lines: Vec<String>,
}

/// Long enough for the slowest command: erasing and writing 32 MiB.
const LONG: u32 = 10 * 60 * 1000;

impl Script {
    pub fn new(comment: &str) -> Script {
        let mut script = Script::default();
        for line in comment.lines() {
            script.lines.push(format!("# {line}"));
        }
        script
    }

    fn line(&mut self, line: String) -> &mut Script {
        self.lines.push(line);
        self
    }

    /// Start the helper Linux from RAM (needs recovery mode). The device tree
    /// is the one without `nand-on-flash-bbt`: with it, Linux would write its
    /// own bad block table into the last blocks of the NAND.
    pub fn start_helper(&mut self, helper: &Helper) -> &mut Script {
        let uboot = helper.relative("u-boot-dtb-nomtdpart.imx");
        self.line(format!("SDP: boot -f {uboot} -nojump"));
        self.line(format!(
            "SDP: write -f {} -addr 0x80800000",
            helper.relative("zImage")
        ));
        self.line(format!(
            "SDP: write -f {} -addr 0x83000000",
            helper.relative("imx6ull-14x14-prime-nobbt.dtb")
        ));
        self.line(format!(
            "SDP: write -f {} -addr 0x86800000",
            helper.relative("fsl-image-mfgtool-initramfs-imx_mfgtools.cpio.gz.u-boot")
        ));
        self.line(format!("SDP: jump -f {uboot} -ivt 0"))
    }

    /// Copy a file from the computer to the helper Linux.
    pub fn send(&mut self, local: &str, target: &str) -> &mut Script {
        self.line(format!("FBK: ucp {local} t:{target}"))
    }

    /// Copy a file from the helper Linux to the computer.
    pub fn fetch(&mut self, target: &str, local: &str) -> &mut Script {
        self.line(format!("FBK: ucp t:{target} {local}"))
    }

    /// Run a command on the helper Linux and wait for it.
    pub fn command(&mut self, command: &str) -> &mut Script {
        self.line(format!("FBK[-t {LONG}]: ucmd {command}"))
    }

    /// Restart the calculator. Without the tweezers it comes back in recovery
    /// mode, like after Esc in a program.
    pub fn restart(&mut self) -> &mut Script {
        self.line("FBK: acmd reboot".into())
    }

    pub fn text(&self) -> String {
        let mut text = String::from("uuu_version 1.2.135\n\n");
        for line in &self.lines {
            text += line;
            text.push('\n');
        }
        text + "FBK: done\n"
    }
}

/// Shell scripts for the helper Linux, sent with every run.
pub const DEVICE_SCRIPTS: [(&str, &str); 3] = [
    ("check.sh", CHECK_SH),
    ("dump.sh", DUMP_SH),
    ("write.sh", WRITE_SH),
];

/// Facts about the NAND for `/tmp/info.txt`, and two checks: `/dev/mtd0` must
/// be the whole chip, and Linux must not have written a bad block table.
const CHECK_SH: &str = r#"# Written by `prime`. Usage: sh check.sh
mtd=/sys/class/mtd/mtd0
{
    echo "mtd-count: $(grep -c '^mtd' /proc/mtd)"
    echo "mtd-name: $(cat $mtd/name)"
    echo "mtd-size: $(cat $mtd/size)"
    echo "page-size: $(cat $mtd/writesize)"
    echo "oob-size: $(cat $mtd/oobsize)"
    echo "block-size: $(cat $mtd/erasesize)"
    echo "soc-uid: $(cat /sys/devices/soc0/soc_uid 2>/dev/null)"
    dmesg | grep -i -e nand -e gpmi -e 'bad block' -e eraseblock | sed 's/^/kernel: /'
} > /tmp/info.txt
if grep -q 'Bad block table written' /tmp/info.txt; then
    echo "Linux wrote a bad block table to the NAND" >&2
    exit 1
fi
"#;

/// Copy part of the NAND, data and OOB, without ECC, to `/tmp/part.bin`.
const DUMP_SH: &str = r#"# Written by `prime`. Usage: sh dump.sh START LENGTH
set -e
rm -f /tmp/part.bin /tmp/part.sha256
nanddump --bb=dumpbad -n -o -q -s "$1" -l "$2" -f /tmp/part.bin /dev/mtd0
sha256sum /tmp/part.bin > /tmp/part.sha256
"#;

/// Erase BLOCKS blocks from START, then write FILE (data and OOB) there.
const WRITE_SH: &str = r#"# Written by `prime`. Usage: sh write.sh START BLOCKS [FILE]
set -e
flash_erase -q /dev/mtd0 "$1" "$2"
if [ -n "$3" ]; then
    nandwrite -n -o -N -q -s "$1" /dev/mtd0 "$3"
    rm -f "$3"
fi
"#;

/// Write the device scripts into `dir` and add the lines that send them.
pub fn send_device_scripts(dir: &Path, script: &mut Script) -> Result<()> {
    for (name, text) in DEVICE_SCRIPTS {
        fs::write(dir.join(name), text)?;
        script.send(name, &format!("/tmp/{name}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_text() {
        let mut script = Script::new("test");
        script
            .send("a.sh", "/tmp/a.sh")
            .command("sh /tmp/a.sh 1")
            .fetch("/tmp/x", "x")
            .restart();
        assert_eq!(
            script.text(),
            "uuu_version 1.2.135\n\n# test\nFBK: ucp a.sh t:/tmp/a.sh\n\
             FBK[-t 600000]: ucmd sh /tmp/a.sh 1\nFBK: ucp t:/tmp/x x\n\
             FBK: acmd reboot\nFBK: done\n"
        );
    }
}
