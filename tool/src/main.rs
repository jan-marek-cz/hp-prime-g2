//! `prime`: back up and restore the HP Prime G2's flash, and start programs
//! on it. See README.md, "The prime tool".

mod backup;
mod compare;
mod esc;
mod flash;
mod format;
mod install;
mod nand;
mod restore;
mod rust_helper;
mod rust_write;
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

  prime backup [FILE]
      Copy the whole NAND flash (HP firmware and your data) into FILE,
      hp-prime-backup-<date>.bin by default. Nothing is written to the
      calculator.

  prime restore FILE [--dry-run] [--yes] [--other-calculator]
                [--only BLOCKS] [--skip BLOCKS] [--rewrite BLOCKS]
      Write the backup back: only the blocks that differ, after asking. That
      includes the boot ROM's table in blocks 0-3. --dry-run only compares.
      --yes does not ask. --only 12-13 writes no other blocks, --skip leaves
      some as they are, --rewrite 0-3 writes those even if they are the same.

  prime install [EXAMPLE | FILE | BACKUP] [--ask]
      Put a program into the flash, in place of HP's boot program: after
      RESET the calculator starts it by itself. Make a backup first: with
      it, `prime install BACKUP` puts the HP system back, with the Esc
      check, and `prime restore BACKUP` without. Writes without asking;
      --ask asks first.

  prime esc [--ask]
      Add the Esc check to the HP system on the calculator: Esc held while
      it starts then leads to recovery mode, without tweezers, as with the
      programs made with this framework. Make a backup first.

  prime compare OLD NEW
      Compare two backup files block by block, allowing for the odd flipped
      bit of raw reads, and say whether they hold the same. Reads only the
      two files.

  prime version
      Say which helper this prime carries, and whether it may write with it:
      only if tool/install.sh installed it, from the sources as they are now.
      Touches no calculator.

The calculator has to be in recovery mode: use the tweezers (README.md), or,
with a program from `prime install` or the Esc check in the flash, hold Esc
while pressing RESET. Needs NXP's uuu; on macOS it runs with sudo. backup,
restore, install and esc start prime's own helper program in the calculator's
RAM and talk to it over USB. That needs no sudo; on Linux it needs a udev rule
for the USB ID 1209:0001 (for now pid.codes' shared ID for tests), see
README.md, \"The helper\".
";

/// Without `--rust`: it chose the helper that is the only one now. Still
/// accepted, anywhere.
fn arguments(args: impl Iterator<Item = String>) -> Vec<String> {
    args.filter(|arg| arg != "--rust").collect()
}

fn main() -> ExitCode {
    let args = arguments(env::args().skip(1));
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprint!("{}", error_text(&args, e.as_ref()));
            ExitCode::FAILURE
        }
    }
}

/// Runs the command in `args`.
fn run(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("flash") => flash::run(&args[1..]),
        Some("backup") => backup::run(&args[1..]),
        Some("restore") => restore::run(&args[1..]),
        Some("install") => install::run(&args[1..]),
        Some("esc") => install::run_esc(&args[1..]),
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
    }
}

/// What `prime version` says: which helper this `prime` carries, and
/// whether it may write with it (`rust_helper::check_build`). Touches no
/// calculator.
fn version() -> String {
    version_text(&rust_helper::HELPER_BUILD, &rust_helper::check_build())
}

/// What `prime version` prints for the helper `build` it carries, and what
/// [`rust_helper::check_build`] said.
fn version_text(build: &[u8; 8], check: &Result<()>) -> String {
    let helper = format!(
        "prime {}, with the helper of protocol {}",
        env!("CARGO_PKG_VERSION"),
        prime_protocol::VERSION
    );
    let helper = if *build == [0; 8] {
        format!(
            "{helper}, build unknown: when it was\n\
             built, helper/prime-helper.imx was not the image its record describes."
        )
    } else {
        format!("{helper}, build {}.", rust_helper::build_hex(build))
    };
    let check = match check {
        Ok(()) => format!("It may write with it: {}", rust_helper::installed()),
        Err(e) => format!("It may not write with it:\n{e}"),
    };
    format!("{helper}\n{check}\n")
}

/// What `prime` prints for an error of the command in `args`: the error,
/// then what to do next, unless the error says that itself.
fn error_text(args: &[String], e: &(dyn std::error::Error + 'static)) -> String {
    let command = args.first().map(String::as_str);
    let check_only = args.iter().any(|arg| arg == "--check-only");
    let refused = e.is::<rust_helper::NandRefused>();
    let next = match command {
        // It says itself what to do.
        _ if e.is::<rust_helper::Advice>() => None,
        // Test B: an earlier run may have left the test pattern. It makes
        // a refusal of the NAND advice (stop) itself.
        Some("write-test") if !check_only => (!refused).then_some(write_test::AFTER_ERROR),
        Some("write-test" | "backup") if refused => Some(rust_helper::AFTER_NAND_REFUSED),
        Some("write-test" | "backup") => Some(rust_helper::AFTER_ERROR),
        // Restore and install: from the helper's start on, their errors are
        // advice. Before that, nothing was done on the calculator.
        _ => None,
    };
    match next {
        Some(next) => format!("\nError: {e}\n{next}\n"),
        None => format!("\nError: {e}\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::testing::{args, narrow};

    #[test]
    fn usage() {
        narrow(USAGE);
    }

    /// Each command, called wrongly, says how to use it before it does
    /// anything.
    #[test]
    fn commands() {
        for (wrong, says) in [
            ("flash a b", "usage: prime flash "),
            ("backup --fast", "usage: prime backup "),
            ("restore --fast", "usage: prime restore "),
            ("install --fast", "usage: prime install "),
            ("esc --fast", "usage: prime esc "),
            ("compare a", "usage: prime compare "),
            ("version a", "usage: prime version"),
            ("write-test", "usage: prime write-test "),
            ("escape", "unknown command `escape`, see `prime help`"),
        ] {
            let e = run(&args(wrong)).unwrap_err().to_string();
            assert!(e.starts_with(says), "{wrong}: {e}");
            // What `prime help` names.
            let command = wrong.split(' ').next().unwrap();
            let named = USAGE.contains(&format!("\n  prime {command}"));
            assert_eq!(named, !["write-test", "escape"].contains(&command));
        }
    }

    #[test]
    fn rust_option() {
        let given = args("restore --rust a.bin --dry-run --rust");
        let kept = arguments(given.into_iter());
        assert_eq!(kept, ["restore", "a.bin", "--dry-run"]);
    }

    /// What to do next, after an error that does not say it itself.
    #[test]
    fn next_steps() {
        let error: Box<dyn std::error::Error> = "lost".into();
        let advice = rust_helper::Advice("do this".to_owned());
        let after_error = Some(rust_helper::AFTER_ERROR);
        for (command, next) in [
            ("backup", after_error),
            ("backup x.bin", after_error),
            ("write-test 0-3 --check-only", after_error),
            ("write-test 2400", Some(write_test::AFTER_ERROR)),
            ("restore x.bin", None),
            ("install hello", None),
            ("esc", None),
            ("flash hello", None),
            ("compare a b", None),
            ("", None),
        ] {
            let next = next.map_or(String::new(), |next| format!("{next}\n"));
            let args = args(command);
            let text = error_text(&args, error.as_ref());
            assert_eq!(text, format!("\nError: lost\n{next}"), "{command}");
            assert_eq!(error_text(&args, &advice), "\nError: do this\n");
        }
    }

    /// The tests' `prime` is no install (`build.rs`): it may not write.
    #[test]
    fn version_texts() {
        // The repository's path stands on a line of its own.
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap();
        let narrow = |text: &str| narrow(&text.replace(&repo.display().to_string(), "REPO"));
        assert_eq!(env!("PRIME_FRESH"), "no");
        let text = version();
        let helper = format!(
            "with the helper of protocol {}, build {}.\n",
            prime_protocol::VERSION,
            rust_helper::build_hex(&rust_helper::HELPER_BUILD)
        );
        assert!(text.contains(&helper), "{text}");
        assert!(text.contains("\nIt may not write with it:\n"), "{text}");
        narrow(&text);

        // As tool/install.sh installed it: where its sources are.
        let text = version_text(&rust_helper::HELPER_BUILD, &Ok(()));
        assert!(
            text.ends_with(&format!(
                ".\nIt may write with it: tool/install.sh installed it from the sources in\n  \
                 {}\nas they are now.\n",
                repo.display()
            )),
            "{text}"
        );
        narrow(&text);

        // Refused: why.
        let why = rust_helper::Advice("why\nNothing was done on the calculator.".to_owned());
        let text = version_text(&rust_helper::HELPER_BUILD, &Err(why.into()));
        assert!(
            text.ends_with("It may not write with it:\nwhy\nNothing was done on the calculator.\n"),
            "{text}"
        );

        // No build ID: no zeros that look like one.
        let text = version_text(&[0; 8], &Ok(()));
        assert!(
            text.contains(", build unknown: when it was\nbuilt,"),
            "{text}"
        );
        assert!(!text.contains("0000"), "{text}");
        narrow(&text);
    }
}
