use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use crate::Result;

/// `~/.cache/hp-prime-g2`, or `$PRIME_CACHE`.
pub fn cache_dir() -> Result<PathBuf> {
    let dir = match env::var_os("PRIME_CACHE") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = env::var_os("HOME").ok_or("HOME is not set")?;
            Path::new(&home).join(".cache").join("hp-prime-g2")
        }
    };
    fs::create_dir_all(&dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    Ok(dir)
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of a file, or an empty string if it does not exist.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(format!("{}: {e}", path.display()).into()),
    };
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 1 << 20];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok(hex(&hasher.finalize()));
        }
        hasher.update(&buffer[..n]);
    }
}

/// Find a program in `PATH`.
pub fn which(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .map(|dir| dir.join(name))
        .find(|path| path.is_file())
}

/// The time now, as (`2026-12-18 09:30 UTC`, `2026-12-18-0930`).
pub fn now() -> (String, String) {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let (year, month, day) = civil_from_days((seconds / 86_400) as i64);
    let minutes = seconds % 86_400 / 60;
    let (hour, minute) = (minutes / 60, minutes % 60);
    (
        format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02} UTC"),
        format!("{year}-{month:02}-{day:02}-{hour:02}{minute:02}"),
    )
}

/// Days since 1970-01-01 to a date, after Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + (month <= 2) as i64;
    (year, month, day)
}

pub fn mib(bytes: u64) -> String {
    format!("{} MiB", (bytes + (1 << 19)) >> 20)
}

/// KiB below 1 MiB, else MiB.
pub fn size(bytes: u64) -> String {
    if bytes < 1 << 20 {
        format!("{} KiB", bytes.div_ceil(1024))
    } else {
        mib(bytes)
    }
}

/// `text` as `main` prints an error (after "Error: "), in a terminal of 80
/// columns: a line too wide for it is broken at spaces, and goes on
/// indented as it was, 2 more if it was indented.
pub fn wrapped(text: &str) -> String {
    const WIDTH: usize = 80;
    let mut wrapped = String::new();
    let mut width = WIDTH - "Error: ".len();
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            wrapped.push('\n');
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        let more = if indent > 0 { indent + 2 } else { 0 };
        let mut column = 0;
        for (i, word) in line[indent..].split(' ').enumerate() {
            let len = word.chars().count();
            if i == 0 {
                wrapped.push_str(&line[..indent]);
                column = indent;
            } else if column + 1 + len > width {
                wrapped.push('\n');
                wrapped.push_str(&" ".repeat(more));
                column = more;
                width = WIDTH;
            } else {
                wrapped.push(' ');
                column += 1;
            }
            wrapped.push_str(word);
            column += len;
        }
        width = WIDTH;
    }
    wrapped
}

/// "1 byte", "2 bytes".
pub fn plural(n: usize, what: &str) -> String {
    if n == 1 {
        format!("1 {what}")
    } else {
        format!("{n} {what}s")
    }
}

/// "once", "2 times".
pub fn times(n: u8) -> String {
    match n {
        1 => "once".to_owned(),
        n => format!("{n} times"),
    }
}

/// "1234 of 4096 blocks, 12.3 MB/s", on one line that is written over on a
/// terminal, now and then on a line of its own in a log.
pub struct Meter {
    /// How many blocks there are, and the bytes of each.
    total: u32,
    block: usize,
    show: bool,
    terminal: bool,
    done: u32,
    start: Instant,
    shown: Option<Instant>,
}

impl Meter {
    /// For `total` blocks of `block` bytes each. `show`: whether it says
    /// anything.
    pub fn new(total: u32, block: usize, show: bool) -> Meter {
        Meter {
            total,
            block,
            show,
            terminal: io::stdout().is_terminal(),
            done: 0,
            start: Instant::now(),
            shown: None,
        }
    }

    /// One more block is done.
    pub fn block(&mut self) {
        self.done += 1;
        let every = Duration::from_millis(if self.terminal { 250 } else { 10_000 });
        let due = self.shown.is_none_or(|t| t.elapsed() >= every);
        if self.show && (due || self.done == self.total) {
            let bytes = self.done as u64 * self.block as u64;
            let line = format!(
                "  {} of {} blocks, {:.1} MB/s",
                self.done,
                self.total,
                rate(bytes, self.start.elapsed())
            );
            if self.terminal {
                print!("\r{line} ");
                let _ = io::stdout().flush();
            } else {
                println!("{line}");
            }
            self.shown = Some(Instant::now());
        }
    }

    /// Ends the meter's line, if there is one: before anything else is
    /// printed. The next block starts a new one.
    pub fn finish(&mut self) {
        if self.show && self.terminal && self.shown.take().is_some() {
            println!();
        }
    }
}

/// Megabytes (10^6 bytes) per second.
pub fn rate(bytes: u64, time: Duration) -> f64 {
    bytes as f64 / time.as_secs_f64().max(1e-3) / 1e6
}

/// "2 min 13 s"
pub fn duration(time: Duration) -> String {
    let seconds = time.as_secs();
    if seconds < 60 {
        format!("{seconds} s")
    } else {
        format!("{} min {} s", seconds / 60, seconds % 60)
    }
}

/// Ask a question on the terminal; the answer, trimmed.
pub fn ask(question: &str) -> Result<String> {
    print!("{question}");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(answer.trim().to_owned())
}

/// For the tests of what `prime` prints.
#[cfg(test)]
pub mod testing {
    /// No line wider than a terminal of 80 columns.
    pub fn narrow(text: &str) {
        for line in text.lines() {
            assert!(line.chars().count() <= 80, "{line}\n{text}");
        }
    }

    /// The same for an error, which `prime` prints after "Error: ".
    pub fn narrow_error(text: &str) {
        narrow(&format!("Error: {text}"));
    }

    /// `text` on one line, its spaces and line breaks one space each: for
    /// what [`super::wrapped`] may break.
    pub fn flat(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The words of a command line.
    pub fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::flat;
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(20_805), (2026, 12, 18));
    }

    #[test]
    fn sizes() {
        assert_eq!(mib(553_648_128), "528 MiB");
        assert_eq!(hex(&[0, 0xab]), "00ab");
    }

    #[test]
    fn wrapping() {
        let narrow_enough = "first line\n  an item\nlast line";
        assert_eq!(wrapped(narrow_enough), narrow_enough);
        // The first line comes after "Error: ": 73 columns.
        let fits = format!("{} {}", "a".repeat(70), "bb");
        assert_eq!(wrapped(&fits), fits);
        let first = format!("{} {}", "a".repeat(71), "bb");
        assert_eq!(wrapped(&first), format!("{}\nbb", "a".repeat(71)));
        // The others have 80.
        let second = format!("x\n{} {}", "a".repeat(77), "bb");
        assert_eq!(wrapped(&second), second);
        let second = format!("x\n{} {}", "a".repeat(78), "bb");
        assert_eq!(wrapped(&second), format!("x\n{}\nbb", "a".repeat(78)));
        // 2 + 60 + 1 + 18 columns: too many.
        let item = format!("start\n  {} {} end", "c".repeat(60), "d".repeat(18));
        assert_eq!(
            wrapped(&item),
            format!("start\n  {}\n    {} end", "c".repeat(60), "d".repeat(18))
        );
        // A word too long for a line stays whole, on a line of its own.
        let long = format!("x\nshort {} short", "e".repeat(90));
        assert_eq!(
            wrapped(&long),
            format!("x\nshort\n{}\nshort", "e".repeat(90))
        );
        // Spaces as they were, where no line breaks.
        assert_eq!(wrapped("a  b \n"), "a  b \n");
        for text in [first, item, long] {
            assert_eq!(flat(&wrapped(&text)), flat(&text));
        }
    }

    #[test]
    fn counting() {
        assert_eq!(plural(1, "byte"), "1 byte");
        assert_eq!(plural(2, "block"), "2 blocks");
        assert_eq!(times(1), "once");
        assert_eq!(times(3), "3 times");
        assert_eq!(duration(Duration::from_secs(59)), "59 s");
        assert_eq!(duration(Duration::from_millis(133_900)), "2 min 13 s");
        assert_eq!(rate(3_000_000, Duration::from_secs(2)), 1.5);
    }
}
