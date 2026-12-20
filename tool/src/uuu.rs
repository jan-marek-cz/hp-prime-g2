//! Starting programs with NXP's `uuu`. It speaks SDP, the boot ROM's recovery
//! mode: it loads a boot image into the calculator's RAM and starts it.

use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::Result;
use crate::util::which;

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

fn find() -> Result<PathBuf> {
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

/// Whether a calculator in recovery mode is connected, as far as uuu shows
/// it. Listing needs no sudo. No if uuu can't be run.
pub fn recovery_mode() -> bool {
    let Ok(uuu) = find() else {
        return false;
    };
    Command::new(uuu)
        .arg("-lsusb")
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|out| lists_recovery_mode(&String::from_utf8_lossy(&out.stdout)))
}

/// uuu lists one device a line: path, chip, protocol, ids. The protocol of
/// recovery mode is SDP.
fn lists_recovery_mode(text: &str) -> bool {
    text.split_whitespace().any(|word| word == "SDP:")
}

/// Wait until a calculator in recovery mode is connected, at most `timeout`.
pub fn wait_for_recovery_mode(timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if recovery_mode() {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsusb() {
        let list = |device: &str| {
            format!(
                "uuu (Universal Update Utility) for nxp imx chips -- libuuu_1.5.243\n\n\
                 Connected Known USB Devices\n\
                 \tPath\t Chip\t Pro\t Vid\t Pid\t BcdVersion\t Serial_no\n\
                 \t====================================================================\n\
                 {device}\x1b[?25h"
            )
        };
        let recovery = "\t2:1\t MX6ULL\t SDP:\t 0x15A2\t0x0080\t 0x0001\t \n";
        // A program that speaks uuu's other protocol.
        let other = "\t2:1\t \t FBK:\t 0x066F\t0x9BFF\t 0x0001\t 0000000000000000\n";
        assert!(lists_recovery_mode(&list(recovery)));
        assert!(lists_recovery_mode(&list(&[other, recovery].concat())));
        assert!(!lists_recovery_mode(&list(other)));
        // The recovery mode of newer chips has another name.
        let newer = "\t2:1\t MX8QXP\t SDPS:\t 0x1FC9\t0x012F\t 0x0002\t \n";
        assert!(!lists_recovery_mode(&list(newer)));
        assert!(!lists_recovery_mode(&list("")));
    }
}
