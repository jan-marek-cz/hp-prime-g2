# Plan: replacing the helper Linux with the Rust helper

This file says where `prime` stands and how to go on. It was written on
2026-12-18, after step 1 worked on the calculator. Do the steps in order. Each
one ends with a test on the real G2 before the next one starts. Anything that
writes the NAND in a new way needs the project owner's go first.

## Where it stands

`prime` can reach the calculator's NAND in two ways.

**The helper Linux.** This is zephray's prinux, which `prime` downloads and
caches. `backup`, `restore` and `install` drive `nanddump`, `flash_erase` and
`nandwrite` through uuu scripts. It is proven on the G2, but two extra pieces
are needed around it:
- Restoring blocks 0-3 (the boot ROM's FCB) needs a patched U-Boot that scrubs
  those blocks first.
- `tool/mem32` clears the boot-mode override before Linux restarts.

**The Rust helper** (`helper/`). This repository's own program for the
calculator. It is built into `prime` as `helper/prime-helper.imx` and started
from RAM, the same way `prime flash` starts a program.
- It has its own USB device driver: vendor class, `1209:0001`, product
  `prime helper`.
- It has its own NAND driver: GPMI + APBH DMA, raw reads only, with the NAND's
  write-protect pin (WP#) held low.
- `prime` talks to it with nusb. Both sides share `tool/protocol`.

**Step 1 is done: `prime backup --rust` works on the G2.** On 2026-12-18:
- It read the whole NAND in 3 min 15 s (2.8 MB/s). The Linux way takes about
  8 min.
- `prime compare` found the result bit for bit the same as a backup made a few
  minutes later the Linux way.
- Both backups had the same chip ID.
- The calculator restarted by itself at the end (as far as the user saw).
- macOS asked whether to allow the new USB accessory.

## Step 1b: loose ends of step 1 (small, read-only)

- [x] Commit step 1. Done: "removing linux as dependency" and "tested",
  2026-12-18.
- [ ] Try the error paths on the calculator, each with
  `prime backup --rust x.bin`:
  - Ctrl-C in the middle, then the same command again. It should reuse the
    helper that still runs ("The Rust helper already runs ...") and finish.
  - Unplug the cable in the middle, plug it back in, and run the command
    again.
  - Enter recovery mode with the tweezers. At the end, the calculator should
    land in recovery mode again, with a black screen. RESET then starts the
    program in flash. This is expected: after the tweezers, the boot mode stays
    latched until RESET or power-off.
- [ ] Read the NAND status byte. The helper shows it on its screen (NAND row,
  `status xx`) and sends it in `Info`. It is the chip's READ STATUS after its
  reset; bit 7 is 1 only when the chip is *not* write-protected.
  - `60` means WP# is wired and held low by the helper, as intended.
  - `e0` means the pin does nothing on the G2. Then rule 1 of step 2 protects
    nothing, and rule 2 matters all the more.
  - Worth printing in `prime`'s output and the backup header too, which today
    show only the NAND ID.
- [ ] Re-run the independent review of the helper. It was cut off by a usage
  limit before it returned anything.
  - Lenses: USB, NAND, runtime, host, and the whole run end to end.
  - A skeptic checks each finding.
  - Fix what is confirmed.
- [ ] Speed: optional at this point. See "Later" below.

## Step 2: writing through the Rust helper

**Goal:** `prime install --rust` and `prime restore --rust`, with no helper
Linux, no U-Boot scrub and no mem32.

This is the risky part.
- A bug can damage what is in the NAND. That can be repaired from a backup,
  because recovery mode is in the boot ROM and always works.
- A bug can also erase factory bad-block marks. That can never be repaired.

So the safety rules come first. Before any write test, make a fresh backup and
check it with `prime compare` against a second one.

### 2.1 Safety rules (settle these before writing code)

1. **WP# is low except during one erase or program operation.**
   - The driver raises it (GPMI CTRL1 DEV_RESET = 1) right before the
     operation and lowers it right after, on every error path too.
   - READ STATUS bit 7 shows the pin: check that it is 1 while writing and 0
     afterwards. This also tests how WP# is wired, at no cost.
2. **The helper refuses every write until the computer unlocks it** with the
   chip's unique ID (a new command, such as `Unlock { soc_uid }`).
   - A stray or garbled command then can't write.
   - A session can't write a calculator other than the one `prime` checked.
   - A backup never unlocks.
3. **Factory bad blocks are never erased or programmed.**
   - Their mark is a byte other than 0xFF in physical byte 2048 (the first
     spare byte) of page 0 or page 1 (`docs/research/nand.md`, from the Hynix
     datasheet).
   - Erasing such a block loses the mark for good.
   - Linux reported blocks 1215, 1664, 3159 and 3592 on this G2. Check them
     again from a backup.
   - The helper checks the mark itself before it erases, whatever the computer
     asks.
4. **Blocks 0-3 (the FCB) need an explicit flag.**
   - The boot ROM's FCB has a 0x00 where the factory mark would be, so rule 3
     would refuse these blocks.
   - The flag allows them. `prime` sets it only when it restores FCB blocks
     (what `--rewrite 0-3` and the U-Boot scrub do today).
   - Decide: should the helper also require that the data for those blocks
     parses as an FCB?
5. **Every write is checked before the next one.**
   - After every erase, the block must read back as all 0xFF.
   - After every program, the page must read back exactly as sent.
   - Any difference stops the run, and the page is reported. `prime` never
     goes on to the next block.
6. **Pages of a block are programmed in order, 0 to 63.** The NAND requires
   this.
7. **Decide: one helper image or two.** Two images would be a read-only one
   for `backup` and a writing one for `install`/`restore`, chosen by a cargo
   feature. Two images mean a bug in a backup cannot write anything. One image
   is simpler.
   - Suggested: one image, with rule 2 as the guard.

### 2.2 NAND driver (`helper/src/nand/`)

- **PROGRAM:** 0x80, 5 address bytes, 2112 data bytes, 0x10, wait for ready,
  then READ STATUS (bit 0 = failed).
- **ERASE:** 0x60, 3 row address bytes, 0xD0, wait for ready, then READ
  STATUS.
- Timeouts come from the Hynix datasheet, with a margin (see
  `docs/research/nand.md`): tPROG is at most 700 µs, tBERS at most 10 ms.
  After WP# goes high, wait at least tWW (100 ns) before the command.
- The data goes out by DMA from the buffer in `.dma`, memory to GPMI. That is
  the opposite direction from reads.
- Make WP# a guard type that lowers the pin when it is dropped. Keep the list
  of opcodes short and documented: today it has only read opcodes, on purpose.

### 2.3 USB: large transfers from the computer (`helper/src/usb.rs`, `usb/queue.rs`)

- Today the helper receives only 16-byte commands. It takes them one packet at
  a time from a small buffer and copies them.
- Writing needs whole blocks from the computer: 135 KiB plus a trailer.
- So: prime the OUT endpoint with a chain of transfer descriptors that point
  straight into the buffer `serve` uses. Cut it the way IN transfers are cut
  today (`usb/chain.rs`).
- End the transfer at its length or at a short packet.
- Test the cutting in `tool/helper-tests`.

### 2.4 Protocol (`tool/protocol`), version 2

- **`Unlock { soc_uid }`** answers with a Header.
- **`WriteBlocks { first, count, flags }`** answers with a Header. Then, for
  each block:
  1. The computer sends one transfer: the raw pages in chip order, then a
     trailer with the block number and a CRC-32.
  2. The helper checks the CRC, then the block's mark (rules 3 and 4).
  3. It erases, programs, reads back and compares.
  4. It answers with a short result: the block, a status, the first failing
     page, and the NAND status byte.
- **Maybe `EraseBlocks`:** for blocks that are empty in the backup, an erase
  is enough.
- **New statuses:** Locked, MarkedBad, EraseFailed, ProgramFailed,
  VerifyFailed.
- **`VERSION` goes to 2.** `prime` already refuses a helper of another version
  and says what to do.
- **Tests:** extend the in-process harness of `device.rs` with a fake NAND
  that can erase and program, and that can be made to fail:
  - status "failed";
  - a flipped bit on read-back;
  - a marked block;
  - a wrong CRC;
  - writing while locked.

### 2.5 The computer's side (`tool/src`)

- `install.rs` and `restore.rs` read the NAND through the helper Linux today.
  Their checks don't depend on how the bytes arrive:
  - install: the FCB, the DBBT, HP's spare boot program, the target blocks;
  - restore: the comparison, `--dry-run`, `--rewrite`, `--other-calculator`,
    the question before writing.
- Put a small trait in front of "read these blocks" and "write these blocks",
  so that both ways use the same checks. Then add `--rust` to `install` and
  `restore`.
- Before sending, turn the Linux raw view into chip order with
  `nand::LINUX.physical_from_raw`.
- A restore through the Rust helper needs no U-Boot: FCB blocks are written
  with the explicit flag.
- At the end, send `Restart` as now. The helper clears the boot override
  itself (`system::restart_into_flash`).

### 2.6 Tests on the calculator, in this order

Do each test only after the one before it has passed.

1. Make `prime backup --rust before.bin`, and a backup the Linux way as the
   reference.
2. **Write self-test on one block.** Pick a block that is empty (all 0xFF) in
   `before.bin` and far from the boot area.
   - Erase it, program a pattern, read it back, erase it again, and check it
     reads back all 0xFF.
   - Then run `prime backup --rust after.bin` and
     `prime compare before.bin after.bin`: they must be the same.
   - The self-test can be a small `prime` subcommand or a test-only option,
     removed or hidden later.
3. **Install.** Run `prime install --rust hello`; hello should start after the
   restart. Compare a backup of it with one made after
   `prime install hello` the Linux way: they must be the same.
4. **Restore.** Run `prime restore --rust before.bin --dry-run` first, then
   for real. The program that was there before (the HP system) should start. A
   new backup must compare the same as `before.bin`.
5. **FCB blocks, last:** `prime restore --rust before.bin --rewrite 0-3`. If
   the calculator then does not start from NAND, use recovery mode (the
   tweezers) and `prime restore` the Linux way to put it back.

## Step 3: the Rust helper by default, the Linux way removed

- [ ] `backup`, `install` and `restore` use the Rust helper by default. Keep
  `--linux` for a while as a fallback.
- [ ] When nothing needs them any more, remove:
  - the prinux download and cache (`tool/src/helper.rs`);
  - the U-Boot scrub patching;
  - uuu's device scripts in `tool/src/uuu.rs` (dump, write, check, restart);
  - `tool/mem32/`;
  - `tool/src/session.rs`;
  - their sections in the README;
  - the fake-uuu tests that only cover the Linux way.
- [ ] uuu stays only to start programs over SDP, and it needs sudo on macOS.
  That changes only with "No uuu and no sudo" below.
- [ ] README: one way to do each thing, and an updated status section.

## Later, in any order

- **Speed.** Today it is 2.8 MB/s, about 47 ms per block. USB high speed
  allows more than ten times that. Measure first: show the times per block
  (NAND, CRC, USB) on the helper's screen. The likely causes, biggest first:
  1. **The NAND bus.** According to the comments in `nand/registers.rs`, it
     runs at 22 MHz with 3 + 2 cycles per byte (`GPMI_TIMING0`). That is
     225 ns a byte, about 30 ms of each block's 47 ms.
     - The Hynix datasheet allows much shorter cycles.
     - Faster timings, and EDO mode, need care, and a compare against a
       known-good backup.
  2. **No overlap.** The next block could be read while the last one goes out
     over USB (double buffering). `.dma` has room for a second buffer.
  3. **Uncached memory.** The CRC and the copies run over uncached memory.
- **No uuu and no sudo.**
  - `prime` would speak the boot ROM's serial download protocol (SDP: HID
    reports such as WRITE_FILE and JUMP_ADDRESS) itself, through macOS's HID
    manager, which needs no sudo.
  - Then `prime flash` needs no uuu either.
  - uuu's source has the details of the protocol.
- **Own USB product ID.**
  - `1209:0001` is pid.codes' shared test ID: fine at home, but not for a
    release.
  - pid.codes gives open-source projects their own ID through a pull request
    to its repository. That needs a public repository with an open-source
    license.
  - The project's owner has to do this.
- **Power off instead of restart after a tweezers entry.**
  - After the tweezers, the boot mode stays latched until RESET, so the
    helper's restart lands in recovery mode again.
  - Powering off through the PF1550, as `system::power_off` does, would let
    the On key start the program instead of RESET.
- **The macOS "allow accessory" dialog.**
  - It comes up for each new USB device.
  - If the dialog stays open long enough, the first run can time out. The
    advice then says to run the command again, which reuses the running
    helper.
  - Consider a longer wait the first time.

## Other open items (not about the Rust helper)

- **Examples.** `hello` is confirmed on the calculator: install, Shift+On to
  turn off, On to turn on. The other examples, `flight` included, ran only in
  the simulation, or their test on the calculator was not recorded.
- **Framework changes from step 1** (`src/exceptions.rs`, the `.dma` section,
  the MMU mapping of the NAND's registers). The helper runs on them, so they
  work. Still, run one example once (`prime flash hello`) to be sure.

## Where things are

| What | Where |
|---|---|
| The helper | `helper/src/main.rs`, `usb.rs` and `usb/`, `nand/`, `screen.rs` |
| Shared protocol | `tool/protocol/src/lib.rs` (the messages), `device.rs` (the helper's command loop) |
| Computer side | `tool/src/rust_helper.rs`, `usb.rs`, `backup.rs`, `compare.rs` |
| The Linux way (to replace) | `tool/src/session.rs`, `helper.rs`, `uuu.rs`, `install.rs`, `restore.rs`, `tool/mem32/` |
| Formats | `tool/src/nand.rs` (page layouts, the Linux raw view), `format.rs` (the backup file) |
| Building the helper | `helper/build.sh`, then `cargo install --path tool` (`prime` embeds the image) |
| Tests | `cd tool && cargo test --workspace` (prime, protocol, helper-tests) |
| Research notes from step 1 | `docs/research/`: local working notes, kept out of git (USB bring-up, NAND/GPMI, USB on the computer, integration) |
