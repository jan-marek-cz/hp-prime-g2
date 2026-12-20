//! `prime flash`: start a program on the calculator from RAM, like `cargo run`.
//! Nothing is written to the NAND; a restart brings back what was there.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Result;
use crate::format::is_backup;
use crate::util::ask;
use crate::uuu;

/// The first bytes of an i.MX boot image: the IVT header (see `src/boot.rs`).
pub const IVT_HEADER: [u8; 4] = [0xD1, 0x00, 0x20, 0x40];

pub fn run(args: &[String]) -> Result<()> {
    let program = match args {
        [] => None,
        [program] if !program.starts_with('-') => Some(program.as_str()),
        _ => return Err("usage: prime flash [EXAMPLE | FILE]".into()),
    };
    upload(&image(program)?)
}

/// The boot image for an example (built first) or a file. Without either,
/// the user chooses an example.
pub fn image(program: Option<&str>) -> Result<PathBuf> {
    let Some(program) = program else {
        return build(&choose()?);
    };
    let path = Path::new(program);
    if path.is_file() {
        image_from_file(path)
    } else {
        let example = examples()?
            .into_iter()
            .find(|e| e.name == program)
            .ok_or_else(|| format!("no file and no example called `{program}`"))?;
        build(&example)
    }
}

pub struct Example {
    pub name: String,
    about: String,
    features: Vec<String>,
}

/// The framework folder, one up from this tool.
fn framework_dir() -> Result<PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .ok_or("no framework folder")?
        .to_path_buf();
    if dir.join("examples").is_dir() {
        Ok(dir)
    } else {
        Err(format!(
            "the examples are not in {} any more; give a file instead",
            dir.display()
        )
        .into())
    }
}

/// The framework's examples, sorted by name.
pub fn examples() -> Result<Vec<Example>> {
    let dir = framework_dir()?;
    let features = required_features(&fs::read_to_string(dir.join("Cargo.toml"))?);
    let mut examples = Vec::new();
    for entry in fs::read_dir(dir.join("examples"))? {
        let path = entry?.path();
        let (name, source) = if path.extension().is_some_and(|e| e == "rs") {
            (path.file_stem(), path.clone())
        } else if path.join("main.rs").is_file() {
            (path.file_name(), path.join("main.rs"))
        } else {
            continue;
        };
        let name = name.unwrap_or_default().to_string_lossy().into_owned();
        let about = about(&fs::read_to_string(&source)?);
        examples.push(Example {
            features: features.get(&name).cloned().unwrap_or_default(),
            name,
            about,
        });
    }
    examples.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(examples)
}

/// The first sentence of a program's doc comment, cut to fit the menu.
fn about(source: &str) -> String {
    let paragraph: Vec<&str> = source
        .lines()
        .skip_while(|line| !line.starts_with("//!"))
        .map_while(|line| line.strip_prefix("//!"))
        .map(str::trim)
        .take_while(|line| !line.is_empty())
        .collect();
    let text = paragraph.join(" ");
    let sentence = text.split_inclusive(". ").next().unwrap_or_default().trim();
    const WIDTH: usize = 58;
    if sentence.chars().count() <= WIDTH {
        return sentence.to_owned();
    }
    let mut cut = String::new();
    for word in sentence.split(' ') {
        if cut.chars().count() + word.chars().count() + 1 > WIDTH - 3 {
            break;
        }
        if !cut.is_empty() {
            cut.push(' ');
        }
        cut += word;
    }
    cut.trim_end_matches([',', ':', ';']).to_owned() + "..."
}

/// `required-features` of the `[[example]]` entries in Cargo.toml.
fn required_features(cargo_toml: &str) -> HashMap<String, Vec<String>> {
    let mut result = HashMap::new();
    let mut in_example = false;
    let mut name = None;
    let mut features = Vec::new();
    let quoted = |text: &str| -> Vec<String> {
        text.split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_owned)
            .collect()
    };
    for line in cargo_toml.lines().chain(["["]) {
        let line = line.trim();
        if line.starts_with('[') {
            if let Some(name) = name.take() {
                result.insert(name, std::mem::take(&mut features));
            }
            in_example = line == "[[example]]";
        } else if in_example && let Some((key, value)) = line.split_once('=') {
            match key.trim() {
                "name" => name = quoted(value).pop(),
                "required-features" => features = quoted(value),
                _ => {}
            }
        }
    }
    result
}

fn choose() -> Result<Example> {
    let examples = examples()?;
    println!("Programs:");
    for (i, example) in examples.iter().enumerate() {
        println!("  {:>2}  {:<12} {}", i + 1, example.name, example.about);
    }
    let answer = ask("Number or name (Enter to cancel): ")?;
    if answer.is_empty() {
        return Err("cancelled".into());
    }
    let index = match answer.parse::<usize>() {
        Ok(n) if (1..=examples.len()).contains(&n) => n - 1,
        _ => examples
            .iter()
            .position(|e| e.name == answer)
            .ok_or_else(|| format!("no program `{answer}`"))?,
    };
    Ok(examples.into_iter().nth(index).expect("index is in range"))
}

/// Build an example (release) and make its boot image. The image's path.
fn build(example: &Example) -> Result<PathBuf> {
    let dir = framework_dir()?;
    let mut cargo = Command::new(env::var_os("CARGO").unwrap_or_else(|| "cargo".into()));
    cargo
        .args(["build", "--release", "--example", &example.name])
        .current_dir(&dir);
    if !example.features.is_empty() {
        cargo.args(["--features", &example.features.join(",")]);
    }
    println!("Building {} ...", example.name);
    let status = cargo
        .status()
        .map_err(|e| format!("could not start cargo: {e}"))?;
    if !status.success() {
        return Err("the build failed".into());
    }
    let target = env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir.join("target"));
    let elf = target
        .join("armv7a-none-eabihf/release/examples")
        .join(&example.name);
    image_from_file(&elf)
}

/// An `.imx` file as it is; an ELF file is converted into `<file>.imx` first,
/// like `tools/run.sh` does with llvm-objcopy.
fn image_from_file(path: &Path) -> Result<PathBuf> {
    // Why not: see `esc.rs`.
    if is_backup(path) {
        return Err(format!(
            "{} is a backup, and the HP system can't start from RAM.\n\
             `prime install` with this backup puts it into the flash.",
            path.display()
        )
        .into());
    }
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.starts_with(b"\x7fELF") {
        let image = elf_to_image(&bytes)?;
        let out = PathBuf::from(format!("{}.imx", path.display()));
        fs::write(&out, image)?;
        Ok(out)
    } else if bytes.starts_with(&IVT_HEADER) {
        Ok(path.to_path_buf())
    } else {
        Err(format!("{} is neither a boot image nor an ELF file", path.display()).into())
    }
}

/// What `objcopy -O binary` makes: the contents of the sections that are
/// loaded into memory, placed by load address, from the lowest one on. The
/// program must begin with the boot header.
///
/// Sections, not segments: the linker also puts the ELF header into a
/// segment, below the boot header.
pub fn elf_to_image(elf: &[u8]) -> Result<Vec<u8>> {
    let bad = || "not a 32-bit little-endian ELF file";
    let u16_at = |at: usize| -> Option<usize> {
        Some(u16::from_le_bytes(elf.get(at..at + 2)?.try_into().ok()?) as usize)
    };
    let u32_at = |at: usize| -> Option<usize> {
        Some(u32::from_le_bytes(elf.get(at..at + 4)?.try_into().ok()?) as usize)
    };
    if elf.get(4..6) != Some(&[1, 1]) {
        return Err(bad().into());
    }
    let table = |offset: usize, entry_size: usize, count: usize| {
        (0..count).map(move |i| offset + i * entry_size)
    };

    // (file offset, file size, load address) of the loadable segments
    const PT_LOAD: usize = 1;
    let mut segments = Vec::new();
    let (phoff, phentsize, phnum) = (u32_at(0x1C), u16_at(0x2A), u16_at(0x2C));
    for at in table(
        phoff.ok_or_else(bad)?,
        phentsize.ok_or_else(bad)?,
        phnum.ok_or_else(bad)?,
    ) {
        let field = |n: usize| u32_at(at + 4 * n).ok_or_else(bad);
        if field(0)? == PT_LOAD {
            segments.push((field(1)?, field(4)?, field(3)?));
        }
    }

    // (load address, file offset, size) of the sections with contents
    const SHF_ALLOC: usize = 2;
    const SHT_NOBITS: usize = 8;
    let mut sections = Vec::new();
    let (shoff, shentsize, shnum) = (u32_at(0x20), u16_at(0x2E), u16_at(0x30));
    for at in table(
        shoff.ok_or_else(bad)?,
        shentsize.ok_or_else(bad)?,
        shnum.ok_or_else(bad)?,
    ) {
        let field = |n: usize| u32_at(at + 4 * n).ok_or_else(bad);
        let (kind, flags, address, offset, size) =
            (field(1)?, field(2)?, field(3)?, field(4)?, field(5)?);
        if flags & SHF_ALLOC == 0 || kind == SHT_NOBITS || size == 0 {
            continue;
        }
        // The load address can differ from the run address (`address`).
        let load = segments
            .iter()
            .find(|&&(start, len, _)| start <= offset && offset + size <= start + len)
            .map_or(address, |&(start, _, load)| load + offset - start);
        sections.push((load, offset, size));
    }

    let start = sections
        .iter()
        .map(|s| s.0)
        .min()
        .ok_or("the ELF file has nothing to load")?;
    let end = sections.iter().map(|s| s.0 + s.2).max().unwrap_or(start);
    if end - start > 255 << 20 {
        return Err("the program does not fit into the calculator's RAM".into());
    }
    let mut image = vec![0; end - start];
    for (load, offset, size) in sections {
        let data = elf.get(offset..offset + size).ok_or_else(bad)?;
        image[load - start..load - start + size].copy_from_slice(data);
    }
    if !image.starts_with(&IVT_HEADER) {
        return Err(
            "this program has no boot header for the calculator, was it built with hp-prime-g2?"
                .into(),
        );
    }
    Ok(image)
}

fn upload(image: &Path) -> Result<()> {
    let dir = image
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = image.file_name().ok_or("no file name")?.to_string_lossy();
    println!(
        "\nStarting {} on the calculator. It has to be in recovery mode: use the\n\
         tweezers, or hold Esc while pressing RESET if a program from\n\
         `prime install` or the HP system with the Esc check is in the flash\n\
         (README.md).\n{}",
        image.display(),
        uuu::sudo_note()
    );
    uuu::run(dir, &["SDP:", "boot", "-f", &name])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn features_from_cargo_toml() {
        let toml = "[package]\nname = \"x\"\n\n[[example]]\nname = \"python\"\n\
                    required-features = [\"python\", \"b\"]\n\n[[example]]\nname = \"plain\"\n\n[workspace]\n";
        let map = required_features(toml);
        assert_eq!(map["python"], ["python", "b"]);
        assert!(map["plain"].is_empty());
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn framework_examples() {
        let examples = examples().unwrap();
        assert!(
            examples
                .iter()
                .any(|e| e.name == "hello" && !e.about.is_empty())
        );
        let python = examples.iter().find(|e| e.name == "python").unwrap();
        assert_eq!(python.features, ["python"]);
        assert!(examples.iter().any(|e| e.name == "calculator"));
    }

    #[test]
    fn descriptions() {
        assert_eq!(about("//! Hello world.\n//!\n//! more\n"), "Hello world.");
        assert_eq!(about("//! One. Two\n"), "One.");
        let long = about(
            "//! A calculator with computer algebra: exact fractions, simplifying,\n//! derivatives.\n",
        );
        assert_eq!(
            long,
            "A calculator with computer algebra: exact fractions..."
        );
        assert!(long.len() <= 58);
    }

    /// A backup is no program, and the message says where it can go.
    #[test]
    fn backup() {
        let path = std::env::temp_dir().join(format!("prime-flash-{}.bin", std::process::id()));
        fs::write(&path, crate::nand::testing::backup(&[]).header.to_bytes()).unwrap();
        let e = image(path.to_str()).unwrap_err().to_string();
        fs::remove_file(&path).unwrap();
        assert!(e.contains("is a backup, and the HP system can't start from RAM."));
        assert!(e.contains("`prime install` with this backup"));
    }

    #[test]
    fn not_elf() {
        assert!(elf_to_image(b"hello").is_err());
    }
}

/// The conversion gives the same bytes as llvm-objcopy, for every example
/// that was built (`cargo build --release --examples` in the folder above).
#[cfg(test)]
#[test]
fn same_as_objcopy() {
    let built = framework_dir()
        .unwrap()
        .join("target/armv7a-none-eabihf/release/examples");
    let host = env!("TARGET");
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .unwrap();
    let sysroot = String::from_utf8(sysroot.stdout).unwrap();
    let objcopy = Path::new(sysroot.trim())
        .join("lib/rustlib")
        .join(host)
        .join("bin/llvm-objcopy");
    let mut checked = 0;
    for example in examples().unwrap() {
        let elf = built.join(&example.name);
        let Ok(bytes) = fs::read(&elf) else { continue };
        let reference = std::env::temp_dir().join(format!("prime-test-{}.bin", example.name));
        let status = Command::new(&objcopy)
            .args(["-O", "binary"])
            .arg(&elf)
            .arg(&reference)
            .status()
            .unwrap();
        assert!(status.success());
        assert!(
            elf_to_image(&bytes).unwrap() == fs::read(&reference).unwrap(),
            "{}",
            example.name
        );
        fs::remove_file(reference).unwrap();
        checked += 1;
    }
    println!("{checked} examples compared");
}
