//! `prime`: back up and restore the HP Prime G2's flash, and start programs
//! on it. A front end for NXP's `uuu`, see README.md, "The prime tool".

mod backup;
mod compare;
mod flash;
mod format;
mod helper;
mod install;
mod nand;
mod restore;
mod rust_helper;
mod session;
mod tree;
mod usb;
mod util;
mod uuu;
mod write_test;

use std::env;
use std::process::ExitCode;

type Result<T, E = Box<dyn std::error::Error>> = std::result::Result<T, E>;

const USAGE: &str = "\
prime: back up and restore the HP Prime G2, and start programs on it

  prime flash [EXAMPLE | FILE]
      Build an example and start it from RAM, like `cargo run`. FILE is an
      .imx boot image or an ELF file. Without either: choose from a list.

  prime backup [FILE] [--rust]
      Copy the whole NAND flash (HP firmware and your data) into FILE,
      hp-prime-backup-<date>.bin by default. Nothing is written to the
      calculator. --rust: with prime's own helper program instead of the
      helper Linux. Being tested; check its backup with `prime compare`.

  prime restore FILE [--dry-run] [--yes] [--other-calculator] [--rewrite BLOCKS]
      Write the backup back: only the blocks that differ, after asking. That
      includes the boot ROM's table in blocks 0-3. --dry-run only compares.
      --yes does not ask. --rewrite 0-3 writes those blocks even if they are
      the same.

  prime install [EXAMPLE | FILE] [--ask]
      Put a program into the flash, in place of HP's boot program: after
      RESET the calculator starts it by itself. Make a backup first:
      `prime restore BACKUP` brings the HP system back. Writes without
      asking; --ask asks first.

  prime compare OLD NEW
      Compare two backup files block by block, allowing for the odd flipped
      bit of raw reads, and say whether they hold the same. Reads only the
      two files. Being tested, like --rust.

  prime version
      Say which Rust helper this prime carries, and whether it may write
      with it: only if tool/install.sh installed it, from the sources as
      they are now. Touches no calculator.

The calculator has to be in recovery mode: use the tweezers (README.md), or,
with a program from `prime install` in the flash, hold Esc while pressing RESET.
Needs NXP's uuu; on macOS it runs with sudo. backup, restore and install
download a helper Linux (35 MiB) once, see README.md. The Rust helper of
`backup --rust` is built into prime. It needs no sudo, only uuu does; on
Linux it needs a udev rule for its USB ID 1209:0001 (for now pid.codes'
shared ID for tests), see README.md.
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let command = args.first().map(String::as_str);
    let result = match command {
        Some("flash") => flash::run(&args[1..]),
        Some("backup") => backup::run(&args[1..]),
        Some("restore") => restore::run(&args[1..]),
        Some("install") => install::run(&args[1..]),
        Some("compare") => compare::run(&args[1..]),
        Some("version") if args.len() == 1 => {
            print!("{}", version());
            Ok(())
        }
        Some("version") => Err("usage: prime version".into()),
        // Not in USAGE: for the tests of PLAN.md, 2.7.
        Some("write-test") => write_test::run(&args[1..]),
        None | Some("help" | "-h" | "--help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command `{other}`, see `prime help`").into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprint!("{}", error_text(&args, e.as_ref()));
            ExitCode::FAILURE
        }
    }
}

/// What `prime version` says: which helper this `prime` carries, and
/// whether it may write with it (`rust_helper::check_build`). Touches no
/// calculator.
fn version() -> String {
    let check = match rust_helper::check_build() {
        Ok(()) => "It may write with it: tool/install.sh installed it, from the sources as\n\
                   they are now."
            .to_owned(),
        Err(e) => format!("It may not write with it:\n{e}"),
    };
    format!(
        "prime {}, with the Rust helper of protocol {}, build {}.\n{check}\n",
        env!("CARGO_PKG_VERSION"),
        prime_protocol::VERSION,
        rust_helper::build_hex(&rust_helper::HELPER_BUILD)
    )
}

/// What `prime` prints for an error of the command in `args`: the error,
/// then what to do next, unless the error says that itself.
fn error_text(args: &[String], e: &(dyn std::error::Error + 'static)) -> String {
    let command = args.first().map(String::as_str);
    let has = |flag: &str| args.iter().any(|a| a == flag);
    // An error with advice of its own says what to do instead.
    let advice = e.is::<rust_helper::Advice>() || e.is::<rust_helper::NandRefused>();
    let next = if command == Some("write-test") && !has("--check-only") {
        // Test B: an earlier run may have left the test pattern.
        (!advice).then_some(write_test::AFTER_ERROR)
    } else if command == Some("write-test") || command == Some("backup") && has("--rust") {
        (!advice).then_some(rust_helper::AFTER_ERROR)
    } else if matches!(command, Some("backup" | "restore" | "install")) {
        Some(
            "If the helper Linux still runs on the calculator, the same command\n\
             uses it again. Or press RESET on its back: the calculator then starts\n\
             the program in its flash.",
        )
    } else {
        None
    };
    match next {
        Some(next) => format!("\nError: {e}\n{next}\n"),
        None => format!("\nError: {e}\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests' `prime` is no install: it may not write.
    #[test]
    fn version_text() {
        let text = version();
        let helper = format!(
            "with the Rust helper of protocol {}, build {}.\n",
            prime_protocol::VERSION,
            rust_helper::build_hex(&rust_helper::HELPER_BUILD)
        );
        assert!(text.contains(&helper), "{text}");
        assert!(
            text.contains("It may not write with it:\nthis prime was not installed by"),
            "{text}"
        );
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "{line}");
        }
    }
}
