//! `prime`: back up and restore the HP Prime G2's flash, and start programs
//! on it. A front end for NXP's `uuu`, see README.md, "The prime tool".

mod backup;
mod flash;
mod format;
mod helper;
mod install;
mod nand;
mod restore;
mod session;
mod util;
mod uuu;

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

The calculator has to be in recovery mode: use the tweezers (README.md), or,
with a program from `prime install` in the flash, hold Esc while pressing RESET.
Needs NXP's uuu; on macOS it runs with sudo. backup, restore and install
download a helper Linux (35 MiB) once, see README.md.
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let command = args.first().map(String::as_str);
    let result = match command {
        Some("flash") => flash::run(&args[1..]),
        Some("backup") => backup::run(&args[1..]),
        Some("restore") => restore::run(&args[1..]),
        Some("install") => install::run(&args[1..]),
        None | Some("help" | "-h" | "--help") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command `{other}`, see `prime help`").into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("\nError: {e}");
            if matches!(command, Some("backup" | "restore" | "install")) {
                eprintln!(
                    "If the helper Linux still runs on the calculator, the same command\n\
                     uses it again. Or press RESET on its back for the HP firmware."
                );
            }
            ExitCode::FAILURE
        }
    }
}
