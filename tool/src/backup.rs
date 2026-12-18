//! `prime backup`: copy the whole NAND into one file. Reads only.

use std::fs::{self, File};
use std::io::{Seek, SeekFrom, Write};
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::Result;
use crate::format::{HEADER_SIZE, Header, linux_bad};
use crate::helper::DESCRIPTION;
use crate::session::{AFTER, IF_STUCK, RECOVERY_STEPS, Session};
use crate::util::{hex, mib, now};
use crate::uuu::{self, Script};

pub fn run(args: &[String]) -> Result<()> {
    let (created, stamp) = now();
    let file = match args {
        [] => PathBuf::from(format!("hp-prime-backup-{stamp}.bin")),
        [file] if !file.starts_with('-') => PathBuf::from(file),
        _ => return Err("usage: prime backup [FILE]".into()),
    };
    if file.exists() {
        return Err(format!("{} already exists", file.display()).into());
    }

    println!(
        "Backup of the whole NAND flash to {}.\nNothing is written to the calculator.\n\n\
         {RECOVERY_STEPS}{}{IF_STUCK}",
        file.display(),
        uuu::sudo_note()
    );
    let session = Session::start()?;
    let geometry = session.geometry;
    println!(
        "\nThe NAND has {} blocks, {} with the OOB bytes. Copying it ...",
        geometry.blocks,
        mib(geometry.raw_size())
    );

    let parts = session.parts("part");
    let mut script = Script::new("Written by `prime backup`: copy the NAND to the computer.");
    for part in &parts {
        session.add_dump(&mut script, part);
    }
    script.restart();
    uuu::run_script(&session.dir, &script)?;

    // The parts, checked, into one file. The header goes in last, so a file
    // that is cut short has none and can't be restored by mistake.
    let partial = PathBuf::from(format!("{}.part", file.display()));
    let mut out = File::create(&partial).map_err(|e| format!("{}: {e}", partial.display()))?;
    out.write_all(&[0; HEADER_SIZE])?;
    let mut hasher = Sha256::new();
    let (mut bad, mut empty) = (0, 0);
    for part in &parts {
        let data = session.take_part(part)?;
        for block in data.chunks(geometry.raw_block()) {
            bad += linux_bad(&geometry, block) as u32;
            empty += block.iter().all(|&b| b == 0xFF) as u32;
        }
        hasher.update(&data);
        out.write_all(&data)?;
    }
    let sha256 = hex(&hasher.finalize());

    let mut notes = vec![
        (
            "made-by".to_owned(),
            format!("prime {}", env!("CARGO_PKG_VERSION")),
        ),
        ("helper".to_owned(), DESCRIPTION.to_owned()),
    ];
    notes.extend(session.kernel_lines());
    let header = Header {
        geometry,
        created,
        soc_uid: session.info.soc_uid().map(str::to_owned),
        sha256: sha256.clone(),
        notes,
    };
    out.seek(SeekFrom::Start(0))?;
    out.write_all(&header.to_bytes())?;
    out.sync_all()?;
    drop(out);
    fs::rename(&partial, &file)?;

    println!(
        "\nDone: {} ({}).\n\
         Blocks: {} in all, {bad} marked bad, {empty} empty.\n\
         SHA-256 of the NAND contents: {sha256}\n\
         Keep the file somewhere safe. `prime restore {}` writes it back.\n\n{AFTER}",
        file.display(),
        mib(fs::metadata(&file)?.len()),
        geometry.blocks,
        file.display(),
    );
    Ok(())
}
