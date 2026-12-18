//! Talking to the calculator through NXP's `uuu`.
//!
//! `uuu` speaks two protocols here: SDP, the boot ROM's recovery mode, to load
//! a program into RAM and start it, and FBK, to run commands on the helper
//! Linux and to copy files to and from it.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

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
    let sudo = needs_sudo();
    let mut command = if sudo {
        let mut sudo = Command::new("sudo");
        sudo.arg(&uuu);
        sudo
    } else {
        Command::new(&uuu)
    };
    // sudo forgets the password after 5 minutes, and copying the NAND takes
    // longer: the next uuu run would ask again. Refresh it while uuu runs.
    let (stop, stopped) = mpsc::channel::<()>();
    let keep_alive = sudo.then(|| {
        thread::spawn(move || {
            while let Err(RecvTimeoutError::Timeout) = stopped.recv_timeout(Duration::from_secs(60))
            {
                let _ = Command::new("sudo")
                    .args(["-n", "-v"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
        })
    });
    let status = command.args(args).current_dir(dir).status();
    drop(stop);
    if let Some(thread) = keep_alive {
        let _ = thread.join();
    }
    let status = status.map_err(|e| format!("could not start {}: {e}", uuu.display()))?;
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

/// What a connected calculator is doing, as far as USB shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// The boot ROM's recovery mode, ready for `SDP:` commands.
    Recovery,
    /// The helper Linux, ready for `FBK:` commands.
    Helper,
}

/// The modes of the connected devices that uuu knows. Listing needs no sudo.
/// Empty if uuu can't be run.
pub fn connected() -> Vec<Mode> {
    let Ok(uuu) = find() else {
        return Vec::new();
    };
    match Command::new(uuu)
        .arg("-lsusb")
        .stdin(Stdio::null())
        .output()
    {
        Ok(out) => parse_lsusb(&String::from_utf8_lossy(&out.stdout)),
        Err(_) => Vec::new(),
    }
}

/// One line per device: path, chip, protocol, ids. The chip column is empty
/// for the helper Linux, so look for the protocol in every column.
fn parse_lsusb(text: &str) -> Vec<Mode> {
    text.lines()
        .filter_map(|line| {
            line.split_whitespace().find_map(|word| match word {
                "SDP:" => Some(Mode::Recovery),
                "FBK:" => Some(Mode::Helper),
                _ => None,
            })
        })
        .collect()
}

/// Wait until a calculator in `mode` is connected, at most `timeout`.
pub fn wait_for(mode: Mode, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if connected().contains(&mode) {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        thread::sleep(Duration::from_millis(500));
    }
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

    /// Start the helper Linux from RAM (needs recovery mode), with `uboot`, a
    /// path relative to the folder uuu runs in. The device tree is the one
    /// without `nand-on-flash-bbt`: with it, Linux would write its own bad
    /// block table into the last blocks of the NAND.
    pub fn start_helper(&mut self, helper: &Helper, uboot: &str) -> &mut Script {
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

    /// Restart the calculator. See `RESTART_SH`.
    pub fn restart(&mut self) -> &mut Script {
        self.line("FBK: acmd sh /tmp/restart.sh".into())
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

/// Shell scripts for the helper Linux, sent with every run, and `mem32`.
pub const DEVICE_SCRIPTS: [(&str, &str); 4] = [
    ("check.sh", CHECK_SH),
    ("dump.sh", DUMP_SH),
    ("write.sh", WRITE_SH),
    ("restart.sh", RESTART_SH),
];

/// Facts about the NAND for `/tmp/info.txt`, and two checks: `/dev/mtd0` must
/// be the whole chip, and Linux must not have written a bad block table.
///
/// The helper's kernel has no `soc0/soc_uid`, so the chip ID comes from the
/// fuses OCOTP_CFG0 and CFG1, printed the way newer kernels print `soc_uid`:
/// CFG1 then CFG0, in hex. The helper's NXP kernel shows the fuses as files
/// in `/sys/fsl_otp` ("0x..."); mainline kernels in the `nvmem` file (CFG0
/// and CFG1 are words 1 and 2 there).
const CHECK_SH: &str = r#"# Written by `prime`. Usage: sh check.sh
mtd=/sys/class/mtd/mtd0
chmod 755 /tmp/mem32
uid() {
    uid=$(cat /sys/devices/soc0/soc_uid 2>/dev/null)
    otp=/sys/fsl_otp
    if [ -z "$uid" ] && [ -r $otp/HW_OCOTP_CFG0 ]; then
        uid=$(printf '%08X%08X' "$(cat $otp/HW_OCOTP_CFG1)" "$(cat $otp/HW_OCOTP_CFG0)")
    fi
    if [ -z "$uid" ]; then
        set -- $(od -An -tx4 -j4 -N8 /sys/bus/nvmem/devices/imx-ocotp0/nvmem 2>/dev/null)
        [ $# = 2 ] && uid=$(echo "$2$1" | tr a-f A-F)
    fi
    echo "$uid"
}
{
    echo "mtd-count: $(grep -c '^mtd' /proc/mtd)"
    echo "mtd-name: $(cat $mtd/name)"
    echo "mtd-size: $(cat $mtd/size)"
    echo "page-size: $(cat $mtd/writesize)"
    echo "oob-size: $(cat $mtd/oobsize)"
    echo "block-size: $(cat $mtd/erasesize)"
    echo "soc-uid: $(uid)"
    dmesg | grep -i -e nand -e gpmi -e 'bad block' -e eraseblock | sed 's/^/kernel: /'
    # For finding out how a restart behaves; not copied into backups.
    echo "sysrq: $(cat /proc/sys/kernel/sysrq 2>/dev/null)"
    echo "watchdogs: $(ls /sys/class/watchdog 2>/dev/null)"
    dmesg | grep -i -e wdt -e wdog -e watchdog -e restart -e reset -e src | sed 's/^/diag: /'
    # The reset controller (SRC): how the chip started, and what restart.sh
    # changes.
    for r in scr=0x020D8000 sbmr1=0x020D8004 srsr=0x020D8008 sbmr2=0x020D801C \
        gpr9=0x020D8040 gpr10=0x020D8044; do
        echo "diag: ${r%%=*} $(/tmp/mem32 ${r#*=} 2>&1)"
    done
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

/// Restart through the watchdog.
///
/// Esc at the start of a program from `prime install` reaches recovery mode
/// through SRC_GPR9 and bit 28 of SRC_GPR10: they tell the boot ROM to start
/// from an SD card, which the Prime doesn't have (the framework's
/// `system.rs`). A watchdog restart keeps them, so the boot ROM would try that
/// again; this restart clears them first, for the program in the flash.
///
/// A real G2 doesn't come back in recovery mode after the helper Linux: the
/// screen stays black until RESET, and why is not known. With the registers
/// cleared, the program in the flash starts right away instead (tried on a
/// real G2). That can't help after the tweezers, whose boot mode lasts until
/// RESET.
///
/// The helper Linux has no `reboot` command. Its command server (`ufb`)
/// answers an `acmd` 50 ms after starting it, and fails it if it has already
/// ended; the pause makes sure that the answer gets to uuu before the USB
/// connection goes away. The registers are changed in a subshell, so that
/// nothing there can stop the restart.
const RESTART_SH: &str = r#"# Written by `prime`. Usage: sh restart.sh
sleep 1
(
    m=/tmp/mem32
    v=$($m 0x020D8044) && $m 0x020D8044 $(($v & ~0x10000000)) && $m 0x020D8040 0
) > /dev/null 2>&1
echo b > /proc/sysrq-trigger
"#;

/// `mem32 ADDRESS [VALUE]` for the helper Linux, which has no `devmem`: reads
/// or writes a register. Built from `tool/mem32` by its `build.sh`.
const MEM32: &[u8] = include_bytes!("../mem32/mem32.elf");

/// Write the device scripts into `dir` and add the lines that send them.
pub fn send_device_scripts(dir: &Path, script: &mut Script) -> Result<()> {
    for (name, text) in DEVICE_SCRIPTS {
        fs::write(dir.join(name), text)?;
        script.send(name, &format!("/tmp/{name}"));
    }
    fs::write(dir.join("mem32"), MEM32)?;
    script.send("mem32", "/tmp/mem32");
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
             FBK: acmd sh /tmp/restart.sh\nFBK: done\n"
        );
    }

    /// A static program for 32-bit ARM Linux: ELF, 32 bits, little-endian,
    /// executable, ARM.
    #[test]
    fn mem32() {
        assert_eq!(&MEM32[..6], b"\x7fELF\x01\x01");
        assert_eq!(u16::from_le_bytes([MEM32[16], MEM32[17]]), 2);
        assert_eq!(u16::from_le_bytes([MEM32[18], MEM32[19]]), 40);
        assert!(MEM32.len() < 16 * 1024);
    }

    #[test]
    fn lsusb() {
        let text = "uuu (Universal Update Utility) for nxp imx chips -- libuuu_1.5.243\n\n\
            Connected Known USB Devices\n\
            \tPath\t Chip\t Pro\t Vid\t Pid\t BcdVersion\t Serial_no\n\
            \t====================================================================\n\
            \t2:1\t MX6ULL\t SDP:\t 0x15A2\t0x0080\t 0x0001\t \n\
            \t2:1\t \t FBK:\t 0x066F\t0x9BFF\t 0x0001\t 0000000000000000\n\
            \x1b[?25h";
        assert_eq!(parse_lsusb(text), [Mode::Recovery, Mode::Helper]);
        assert_eq!(parse_lsusb("Connected Known USB Devices\n"), []);
    }
}
