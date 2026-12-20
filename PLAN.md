# Plan: replacing the helper Linux with the helper in Rust

`prime` used to reach the calculator's NAND through a small Linux, which it
started on the calculator. This plan replaced that Linux with a program of this
repository, the helper (`helper/`). All three steps are done, and everything was
tested on the calculator (2026-12-20). Steps 4 (Esc for the HP system) and 5
(the On key) came afterwards, and passed there the same day. What is left are
ideas ("Later") and a few open items.

The file stays, because it is more than a record:
- The safety rules (2.1) hold for every change to the code that writes.
- After a change of the helper's image, test B has to pass again before
  anything else is written (2.7).
- Anything that writes the NAND in a new way needs the project owner's go first.

Commands are quoted as they were run. Until step 3, those that used the helper
needed the option `--rust`. It is still accepted, and does nothing.

## Before anything else: keep the 1116 backup safe

`hp-prime-backup-2026-12-18-1116.bin` is the only copy of the start of HP's
boot program. Keep it, and a second copy of it somewhere else, such as an
external disk. Without it the HP system can't come back.
- HP's boot program (FW1) fills blocks 12-73.
- `prime install` has put framework programs into blocks 12-13 since that
  backup was made. Block 12 holds `flight`, and block 13 the tail of an earlier
  `python` install.
- Blocks 14-73 still hold the rest of HP's program.
- The 0848 backup holds HP's start too, if you still have it.

## Where it stands

`prime` reaches the calculator's NAND through **the helper** (`helper/`), this
repository's own program for the calculator. It is built into `prime` as
`helper/prime-helper.imx` and started from RAM, the same way `prime flash`
starts a program.
- It has its own USB device driver: vendor class, `1209:0001`, product
  `prime helper`.
- It has its own NAND driver: GPMI + APBH DMA, raw reads, erase and program. The
  NAND's write-protect pin (WP#) is held low, but for each erase or program.
- `prime` talks to it with nusb. Both sides share `tool/protocol`.

**The helper Linux is gone since step 3.** It was zephray's prinux, which `prime`
downloaded, and `backup`, `restore` and `install` drove `nanddump`,
`flash_erase` and `nandwrite` through uuu scripts. Two extra pieces were needed
around it: a patched U-Boot, which scrubbed blocks 0-3 (the boot ROM's FCB)
before they could be restored, and `tool/mem32`, which cleared the boot-mode
override before Linux restarted. `cace871` is the last commit with all of it.
"The Linux way" below means that version. README.md, "When `prime` can't go on",
says how to use it in an emergency.

**Step 1 is done: `prime backup --rust` works on the G2.** On 2026-12-18:
- It read the whole NAND in 3 min 15 s (2.8 MB/s). The Linux way takes about
  8 min.
- `prime compare` found the result bit for bit the same as a backup made a few
  minutes later the Linux way.
- Both backups had the same chip ID.
- The calculator restarted by itself at the end (as far as the user saw).
- macOS asked whether to allow the new USB accessory.

**Step 2, milestones 2a and 2b: done; tests 0, A and B passed on the
calculator** (2026-12-19). Test B was the first erase and write without
Linux: block 2400 was written, read back exactly and erased again, and the
whole NAND then read the same as before, bit for bit.
- The helper erases and writes (protocol version 4). WP# goes high only for
  each erase or program.
- `prime write-test` (hidden) drives tests A and B.
- Tests on the computer: the helper's command loop against a fake NAND
  (`tool/protocol/src/fake.rs`), and `prime write-test` against the same loop
  on a thread.

**Milestone 2c is done: `prime install --rust` and `prime restore --rust`
work on the G2** (2026-12-19 and 20). With the new helper, test B passed once
more, then tests C (`install --rust hello`), D (`restore --rust` brought
`flight` back) and E (the cable pulled while reading and while writing: the
same command finished the work). After all of them, the whole NAND was the
same as before, bit for bit (2.7).
- Both write through `tool/src/rust_write.rs`, which holds to the rules of
  2.1. Their tests run against the helper's own command loop and a model of
  the NAND, with the boot ROM's tables, HP's boot program, a small program
  and bad blocks in it. In two of them the cable is pulled before each USB
  transfer in turn: the same command then always finishes the work.
- An independent review of 2c (2026-12-19) found no way to write a wrong block
  or wrong data, nor to take a bad write for a good one. What it did find is
  fixed:
  - a cable pulled between two write commands left a job half done that the
    helper did not know of, so that another command could have restarted the
    calculator: now `prime` announces a job's blocks first (rule 13);
  - no text says to press RESET while blocks are left to write, and the
    helper's screen says not to (rule 13);
  - a restore with `--only` says before it asks if a boot program would be
    left in pieces (2.6);
  - `install` reads all copies of the list of bad blocks (2.6).
- The helper's image is a new one: its waits got a time limit (rule 11), and it
  speaks protocol 5 (rule 13). The machine code of its NAND driver is the same
  as in the image that passed test B, apart from the addresses.

**Milestone 2d is done: `prime restore --rust` also writes blocks 0-3,** the
four copies of the boot ROM's table. On the G2 (2026-12-20, 2.7) test G passed:
each copy was erased and written again, and the whole NAND then was the same as
before, bit for bit. Test F passed too: the HP system started from its boot
program that the helper had put back, and then `flight` again. So all tests of
step 2 have passed.
- `prime` writes the copies last and one at a time, each only while the
  calculator has a good one that it can start from instead. It takes only this
  calculator's own copies, which say the same as the table that is there now
  (rule 5).
- The helper's side was done in 2a, so its image stays the same: the one that
  passed tests B to E. Test B need not be run again.
- The tests on the computer pull the cable before each USB transfer in turn
  while all four copies are written: the model NAND then always holds copies
  that the boot ROM can use, and the same command finishes the work. Every
  state that the four copies can be in was tried with every choice of those to
  write (`boot_table_orders`). Test G was rehearsed on a model NAND filled from
  `before.bin`.
- An independent review (2026-12-20) found no way to lose the last copy that
  can be read. What it did find is fixed:
  - the boot ROM most likely looks only at blocks 0 and 1 (rule 5). A good
    copy in block 2 or 3 was enough for `prime` to erase one of these two: now
    blocks 0 and 1 need each other;
  - with a backup whose own copies are damaged, `prime` advised the Linux way,
    which would have written them (now it asks for another backup);
  - after a copy that failed twice, the advice could not be followed
    (`--skip 3` was refused next to `--rewrite 3`), or said too little.

**Step 3 is done (2026-12-20):** the helper is the only way now. Its image is the
same, and so is the procedure by which `prime` writes. The last check on the
calculator passed the same day.

Earlier reviews:
- Four independent reviews (2026-12-19) found nothing that could damage the
  NAND. What they did find is fixed: rules 4, 9, 10, 13 and 15 below say how,
  and so do 2.4, 2.5 and 2.7. The third review's findings changed only tests
  and `prime`'s side: the helper image stayed the same, byte for byte. After
  the fourth, the helper reports its build ID (protocol 4), so that `prime`
  uses only the helper it carries; `tool/install.sh` installs `prime`, built
  from nothing; and any refusal of test B's block stops the tests. The fifth
  review, of the helper's side too, found nothing that could damage the NAND
  either. Its small findings changed only `prime`'s side, its tests and these
  notes (test B's advice, the install's checks): the helper image stayed the
  same.

## Step 1b: loose ends of step 1 (read-only)

- [x] Commit step 1. Done: "removing linux as dependency" and "tested",
  2026-12-18.
- [x] Read the NAND status byte: the chip's READ STATUS after its reset. Bit 7
  is 1 only when the chip is *not* write-protected.
  - The helper shows it on its screen (NAND row, `status xx`).
  - `prime backup` prints it and writes it into the backup header as
    `nand-status`, and test A (2.7) prints it.
  - `60` means WP# is wired, and the helper holds it low, as intended.
    `e0` would have meant that the pin does nothing on the G2.
  - **Result (2026-12-19, tests 0 and A): `60`.** WP# reaches the chip.
- [x] Unplug the cable in the middle of a read, plug it back in, and run the
  command again. Done by test E (2.7), 2026-12-20, with
  `prime restore --rust --dry-run`, which reads the same way as a backup.
- [ ] Try the other error paths on the calculator, each with
  `prime backup x.bin`:
  - Ctrl-C in the middle, then the same command again. It should reuse the
    helper that still runs ("The helper already runs ...") and finish.
  - Enter recovery mode with the tweezers. At the end, the calculator should
    land in recovery mode again, with a black screen. RESET then starts the
    program in flash. This is expected: after the tweezers, the boot mode stays
    latched until RESET or power-off.
- [x] The independent review of the helper's step-1 code was cut off by a usage
  limit. Done within the two reviews of step 2 (2026-12-19), which went
  through the same files: the USB and NAND drivers and the command loop.

## Step 2: writing through the helper

**Goal:** `prime install --rust` and `prime restore --rust`, with no helper
Linux, no U-Boot scrub and no mem32.

**What can and can't be repaired.** Anything in the NAND can be repaired from
a backup, under two conditions:
- Recovery mode is entered with the tweezers. Esc+RESET needs a working
  program of this framework in FW1, which a failed write may break.
- The restore uses a way proven on this G2. The helper's is, for all blocks:
  tests D, F and G (2026-12-19 and 20). A few faults of blocks 0-3 it does not
  repair; step 3 lists them. There the Linux way helps, which was proven for
  these blocks too (2026-12-18, with the U-Boot scrub).

A backup can't repair:
- the factory's bad-block marks of blocks that are not on record. The four
  known ones are recorded in HP's DBBT and in the backups, so they could be
  marked again, but don't rely on that;
- blocks worn out by repeated erases;
- HP data written after the backup;
- anything locked by the chip's undocumented non-volatile protection commands
  (see rule 9).

Before any write test, make a fresh backup and check it with `prime compare`
against a second one. Write only with a charged battery or with USB power.

### 2.1 Safety rules (settled before code is written)

**A. Write protection and locking**

1. **WP# timing.** WP# is high only around one erase or program operation:
   1. Raise it (GPMI CTRL1 DEV_RESET = 1).
   2. Wait at least tWW (100 ns).
   3. Run the operation.
   4. Wait until the chip is ready (R/B# high).
   5. Lower WP#.

   Never lower WP# while the chip is busy. That aborts the operation, like a
   RESET, and leaves the cells half written (datasheet §4.3).
   - **Ready timeout** (margin above tPROG ≤ 700 µs and tBERS ≤ 10 ms): send
     RESET, wait tRST (at most 500 µs), lower WP#, and report the block as
     *unknown*. Such a block must be erased and rewritten. It never counts as
     programmed.
   - **No read retries.** Never run the read path's `recover()` or its second
     try during a program or erase. `recover()` lowers WP# and sends RESET.
   - **The WP# guard** covers early exits only. With `panic = "abort"`, a panic
     leaves WP# as it is. That is harmless only because nothing drives the bus
     afterwards.
   - **Success** means status bit 6 = 1 and bit 0 = 0.
   - **Bit 7:** if step 1b showed `60`, bit 7 must be 1 while WP# is high and 0
     after it is lowered; if it does not follow the pin, the run stops. If 1b
     showed `e0`, bit 7 is only reported.
2. **One unlock per command.**
   - `Unlock { soc_uid }` comes right before one write or erase command and
     covers exactly that command.
   - The helper locks again when that command ends, on REQUEST_RESET, on a bus
     reset or disconnect, and on any error.
   - So a helper left running after an interrupted restore can't be made to
     write by a later `prime backup`.
   - The chip ID is no secret: it is the USB serial number and is in `Info`.
     The unlock only stops stray or garbled commands.
   - This per-command lock is what makes one image (rule 15) safe.
3. **No Shift+On while unlocked.** While the helper is unlocked,
   `system::set_shift_on_turns_off(false)`, so that Shift+On can't power the
   calculator off in the middle of a block.

**B. Bad blocks**

4. **Factory bad blocks are never erased or programmed**, except blocks 0-3
   under rule 5.
   - **The mark:** a byte other than 0xFF in physical byte 2048 (the first
     spare byte) of page 0 or page 1. An erase wipes it, and after that nothing
     on the chip remembers the block (datasheet §8.3).
   - **Known on this G2:** blocks 1215, 1664, 3159 and 3592. Their pages 0 and
     1 are all 0x00, and HP's DBBT lists the same four.
   - **The helper checks the mark** by reading pages 0 and 1 right before each
     erase, at the row address the erase will send. One function computes the
     3 row bytes for both. A read error counts as marked. The page buffer is
     filled with 0x00 before each of these reads, so a read that does nothing
     counts as marked too, and never passes on the 0xFF that the block before
     left in the buffer (found by the review of 2026-12-19, test
     `lazy_reads_of_marks`).
   - **`prime` keeps a deny list** (`Plan::new` in
     `tool/src/restore.rs`):
     - blocks marked in the backup (`format::linux_bad`; raw offset 2048 is
       physical byte 2048);
     - blocks in the DBBT: in any of its four copies (`nand::Tables`), the
       calculator's or the backup's;
     - blocks marked now.

     The restore names each such block that differs, with the reason, and
     leaves it alone, also if `--rewrite` asks for it. `install` refuses to
     write if one is where the program goes.
   - **A block marked in the backup but not now** is reported: its mark was
     lost. Marking it again is a separate step that needs the owner's go.
   - **With `--other-calculator`,** marked blocks and blocks 4-7 are never
     written.
   - **Test the rule before any erase**, with a check-only command: blocks 0-3
     without the flag and the four factory-bad blocks must answer
     "marked bad". Never test the rule by erasing a marked block.
5. **Blocks 0-3 (FCB).**
   - **What makes them look bad:** an FCB block has 0x00 at physical byte 2048
     of page 0 only. Page 1's byte 2048 is 0xFF, pages 1-63 are erased, and
     page 0 has `FCB ` at physical byte 36 and `00 00 00 01` at byte 40. A
     factory-bad block has pages 0 and 1 all 0x00. The datasheet guarantees
     only block 0.
   - **The helper accepts the FCB flag only if all of these hold:**
     1. the block is one of 0-3;
     2. the command is a write of exactly one block, never an erase-only
        command;
     3. the block now is fully erased, or has that FCB signature and no mark
        in page 1;
     4. the new data's page 0 has the signature, and its pages 1-63 are 0xFF.
   - **`prime` adds its own checks** (2d). Only `restore` writes these blocks,
     `install` never does. Before anything is written (`Plan::boot_table` in
     `tool/src/restore.rs`):
     - the backup must be this calculator's, by the chip ID;
     - the backup's copy must parse with `Fcb::parse` and say the same as the
       calculator's table, which is the first of its four copies that reads:
       the pages of the boot programs and of the DBBT, and the page layout.
       Its BCH parity must fit in every bit, so that the boot ROM can read it
       too (`fcb_parity_fits` in `tool/src/nand.rs`; all four real copies do).
       Pages 1-63 of its block must be 0xFF. Not compared: the fields that
       `Fcb::parse` does not read, such as the NAND's timing. The checksum
       covers them, and the backup is this calculator's own;
     - the block on the calculator must be one that the helper takes (3.);
     - the calculator must have a good copy that it can start from while this
       one is erased (below).

     If one of the copies to write fails, nothing at all is written, unless
     `--skip` leaves it out. A block 0-3 that a DBBT names is left alone, like
     any other (rule 4).
   - **Which copy stands in for which** (`stand_ins` in
     `tool/src/rust_write.rs`). The boot ROM starts at block 0, and fuses say at
     how many copies it looks: on the G2 most likely at two, blocks 0 and 1.
     Lefony OS's register dumps of a G2 have SRC_SBMR1 = 0x00000893, so
     BOOT_CFG2 = 0x08, and its "Boot Search Count" (bits 4-3) is 01: 2 copies.
     HP wrote four because NXP's tool does. So:
     - block 0 is erased only while block 1 holds a good copy, and block 1 only
       while block 0 does;
     - for blocks 2 and 3, any other good copy will do;
     - a block that is erased anyway needs none.

     Good means: it passes the same checks as the backup's copy, but for its
     pages 1-63. A single wrong bit is enough to fail, although the boot ROM
     could correct 40 in each of the 8 parts.
   - **The copies come last and one at a time,** after all other blocks: first
     those that are erased now, then the damaged ones, then the good ones, each
     time from block 3 down to block 0. So the good ones are erased only when
     the others are whole again, and 1 and 0 as late as possible. If no order
     can do it, `prime` refuses before it writes anything.
   - **Right before each erase,** also before a second try, `prime` reads the
     blocks that may stand in from the calculator until it finds a good copy
     (`find_stand_in`). Without one, and if the block is not erased, it stops.
     Each copy is read back and compared in every bit before the next one is
     erased.
   - **What it advises** when it refuses: README.md, "When `prime` can't go on",
     whose last resort is the Linux way. But only if all four copies in the
     backup are good and it is not another calculator's, since the Linux way
     writes what the backup holds and checks nothing. Otherwise another backup.
     `--skip` always helps with the other blocks.
6. **Grown bad blocks and wear.**
   - **A failed erase or program** (bit 0 = 1 with bit 6 = 1) means the block
     went bad.
     - Report it and never mark it automatically.
     - The user can skip it explicitly (`--skip BLOCKS`), so that the rest can
       be restored.
   - **Erase cap:** the helper allows 3 erases per block until it starts again
     (`MAX_ERASES`) and refuses more. `prime write-test` checks the count
     before it writes: test B erases its block twice.
   - **Retries:** `prime` retries a failed block at most once, with a fresh
     erase and a full rewrite. A block failed if the helper says so, or if
     the computer's own read back differs in any bit. After that second try,
     or when a fourth block of one run needs one, it stops.
   - **No second try** where it would be wrong: a block that is marked bad
     after all, and write protection that doesn't follow WP# (rule 1).
   - **The DBBT is not updated.** Blocks 4-7 stay as they are if the current
     DBBT lists blocks that the backup's DBBT doesn't.
   - **Blocks marked now but not in the backup** are listed, if they differ.

**C. Programming**

7. **Pages: in order, once each, and empty ones skipped.**
   - **Skip all-0xFF pages.** Pages that are all 0xFF in chip order are not
     programmed; the erase check has already shown they read 0xFF.
     - HP leaves blocks partly written and adds pages to them later: for
       example, block 1057 has only pages 0-13 programmed.
     - Programming 0xFF into the rest would break the chip's rule that pages
       are programmed in order, once HP adds a page.
     - It would also use up one of the 4 allowed partial programs of each such
       page.
     - The Linux way (`nandwrite`) programmed 0xFF pages too.
   - **Order and count:** the other pages are programmed in increasing order,
     each at most once per erase.
   - **After a failure,** a page is never programmed again without erasing the
     block and rewriting it from page 0.
8. **The bytes programmed are the bytes checked.**
   - **Whole transfers only.** A block transfer ends only at its exact length
     or with a short packet. A transfer that is cut short, also by the 100 ms
     gap `receive()` allows today, is refused before any erase.
   - **The trailer names the block.** The helper writes block `first + i` only
     if the trailer says so. The trailer's CRC-32 covers the pages, the block
     number and the flags. A bad transfer has its own status and never leads
     to an erase.
   - **Optional:** the trailer also carries the CRC of the block as `prime`
     read it, and the helper erases only if the block still reads that way.
   - **Priming:** the OUT endpoint is primed for block data only after the
     previous block's program and check are done and its result has been
     sent. `prime` sends block N+1 only after it has read block N's result.
     Double buffering needs a second buffer, never the one being programmed.
   - **Replies never go into the block buffer during a write.** Today `serve`
     writes every reply header into `buffer[0..16]`.
9. **Command bytes.**
   - **New opcodes:** exactly 0x80, 0x10, 0x60 and 0xD0, next to today's 0xFF,
     0x90, 0x70, 0x00 and 0x30.
   - **The data step has its own CTRL0:** WRITE, ADDRESS = DATA, 8-bit, and the
     count (`0x0080_0840` for 2112 bytes), with const asserts like the read
     values.
   - **Only command steps send with CLE,** and a test checks this. The chip has
     non-volatile protection commands that are covered by an NDA, not
     documented, and lock data permanently. A data byte sent with CLE would be
     taken as a command. The opcodes, the steps of a DMA chain, and which
     step sends how are all in one place, `helper/src/nand/transfer.rs`;
     `dma.rs` only fills in the addresses. `tool/helper-tests` tests it
     (`known_commands_only`, `steps`, `only_commands_with_cle`).
     `known_commands_only` checks each opcode's byte against a match
     without a wildcard: an opcode added to `Opcode` does not compile until
     its byte is written into the test on purpose.
   - **Erase sends exactly 3 row bytes.** Unit tests: block 1 → `40 00 00`,
     1215 → `C0 2F 01`, 4095 → `C0 FF 03`. Any block number read as a page
     number would land in blocks 0-63.

**D. Checking**

10. **Every erase and program is read back.**
    - **After an erase:** all 64 × 2112 bytes must read 0xFF, with one re-read
      if they don't.
    - **After a program:** the page is read back into a separate buffer in
      `.dma`. That buffer is filled with the complement of the expected data
      first, so that a read that does nothing can't pass. The comparison is
      exact, with one re-read on a mismatch; after that it is VerifyFailed.
    - **READ STATUS:** the reply's bytes are set to 0x00 before each status
      read, so a read that does nothing reads "busy", never "done".
    - **After page 63:** the whole block is read again, each page into a
      buffer filled with the complement of its data first, and its CRC-32
      must equal the trailer's.
    - **Reads for the computer:** before each block of a `ReadBlocks`, the
      helper changes every byte of its block buffer, and none to 0xFF (0x00
      becomes 0x5A, any other byte its complement). So a read that does
      nothing can't send back the block that a write left there, nor the
      block read before, nor pass for an erased page, not even with the
      zeros the buffer starts with. The computer's read back after a write
      is then a check of its own (tests `reads_come_from_the_chip` and
      `reads_that_do_nothing`; test B's own check of an empty block,
      `lazy_reads_on_a_fresh_helper`). It costs a few milliseconds a block.
    - **A read that fails in these checks** gives VerifyFailed with the NAND
      driver's error code of its last try. In the computer's own read back,
      a page that the helper could not read (`rust_helper::ReadFailed`) is a
      failure of the test as well, like a byte that differs: it is never
      taken for an error of the connection.
    - **Before `Restart`:** `prime` reads every written block back and compares
      it exactly.
    - **No noise tolerance.** Written blocks and the tests below need 0
      differing bits. The 2-bit tolerance of `compare` (`NOISE_BITS`) is only
      for blocks that were not written. This chip has shown no raw-read noise
      so far: the Rust and Linux backups were the same bit for bit.

**E. Interruptions**

11. **A started block is finished.** Once a block's erase has started, the
    helper finishes the program and the check, whatever USB does.
    - No NAND work runs in a `select` against USB events.
    - The result is kept, the helper locks again, and the screen shows it.
    - **No long wait while unlocked.** The helper waits at most 10 s
      (`COMPUTER_WAIT` in `helper/src/usb.rs`) for the command after an
      `Unlock`, for a block's data, and for the computer to take a result.
      Then it locks, and Shift+On works again. So a `prime` that was killed
      can't leave it unlocked. It also locks before it sends the last result
      of a command, as soon as the last block's NAND work is done (tests
      `short_waits_while_unlocked`, `one_block_at_a_time`). While it is
      locked, it waits for the next command without a limit.
12. **A block with no result is unknown.** `prime` treats a block whose result
    it did not get as unknown.
    - The next run starts with a full comparison, then erases and rewrites
      every block that differs.
    - It never continues a partly programmed block.
13. **No restart after an error.** After any error or lost link, `prime` does
    not send `Restart`.
    - A restart could boot a half-written FW1, and then only the tweezers
      reach recovery mode.
    - `prime` leaves the helper running and says to run the same command
      again.
    - `Restart` comes only after every block is checked.
    - **The order of the blocks** keeps a program in FW1 that can start, for
      as long as possible. `install` writes the block where the program
      starts last, and so does a restore of HP's boot program: until then, a
      small program that was there still starts, and with it Esc at the
      start. A restore of a small program writes its blocks first, in order.
    - **The helper holds to it too,** block by block: it refuses `Restart`
      (status Unfinished) while a block is unfinished. At the first erase of
      an erase or write command, that block and all the command's blocks
      after it become unfinished. A block stops being unfinished only when an
      erase or write of it ends well, in that command or a later one. So a
      half-written FW1 block keeps the helper from restarting, whatever else
      ends well in between, and so does a write that stopped between two
      blocks (test `unfinished_blocks`). `prime` then says that the flash may
      hold a half-written program, and to run the interrupted command again
      (`rust_helper::Unfinished`).
    - **A job of several commands** is announced (`Announce`, protocol 5):
      `install` and `restore` name all the blocks they are about to write
      before the first command. From the first erase on, all of them are
      unfinished, so a job that stopped between two commands keeps the helper
      from restarting too. An announcement alone changes nothing. Tests
      `announced_blocks` and, for both commands of `prime`,
      `no_restart_half_way`: the cable is pulled before each transfer in turn,
      and then another command comes first.
    - **No advice to press RESET then:** it would do the same harm as a
      restart.
      - While blocks are unfinished, the helper's screen says in red "N blocks
        left to write: don't press RESET".
      - `Info::unfinished` tells `prime` how many there are. `prime` says so
        when a command starts, and asks again before it would advise RESET
        (`RustHelper::leave`).
      - The steps to recovery mode begin with RESET. `prime` prints them only
        when no calculator shows up on USB.
14. **Power:** write only with a charged battery or with USB power.

**F. The helper image**

15. **One image for reading and writing,** with rule 2 as its guard.
    - The alternative is two images: a read-only one for `backup` and a writing
      one, chosen by a cargo feature. Then a bug in a backup could not write
      at all.
    - One image is simpler. Suggested: one image.
    - **The image matches its sources.** `helper/build.sh` builds the helper
      from nothing, in a folder of its own (cargo tells changes by file times
      only). It writes the SHA-256 of the helper's sources
      (`helper/sources.sh`: everything that goes into the image, `helper/`
      and `tools/run.sh` included) and the image's own SHA-256 next to the
      image (`helper/prime-helper.imx.sources`); if the sources changed
      during the build (Cargo.lock), it stops. `tool/build.rs` computes both
      again (`tool/src/tree.rs`, which `prime` shares), on every build, since
      cargo tells changes by file times only: a release build of `prime`
      (`tool/install.sh`) stops while either differs; other builds warn. A
      test checks that `helper/sources.sh` and `tree.rs` hash alike
      (`sources_hashed_alike`).
    - **`prime` uses only the helper it carries.** `helper/build.sh` hands
      the helper's build the hash of its sources, and the helper reports
      the first 8 bytes as its build ID (`Info::build`, protocol 4).
      `build.rs` hands `prime` the record's hash of the image it embeds
      (`PRIME_HELPER_BUILD`). `connect` refuses a helper with another build
      ID, or none (all zero): one that an older `prime` started, or that was
      built without `helper/build.sh`. Only while `PRIME_HELPER_IMAGE` is set
      does it take any (`Origin::Custom`), and then `prime` does not write.
      A `prime` built while the image did not match its record carries no
      build ID (all zero): it takes no helper then, but one to try out, and
      `prime version` says "build unknown". The version is checked before
      the build ID: a helper of protocol 3 sends none. Tests `other_builds`,
      `unknown_build`, `other_versions`, `helper_build_recorded`, and
      `image_reports_helper_build` (the image holds the build ID's two words,
      as `movw`/`movt`).
    - **`prime` matches its sources when it writes.** `build.rs` hands `prime`
      the hash of everything it is built from (the helper's sources, its own,
      how it is built and installed, the image and its record). Before test B,
      `install` and `restore` (`rust_helper::check_build`), `prime` computes
      it again in the repository it was built from, and checks the record: it
      refuses, before anything happens on the calculator, if the sources
      changed since it was built (then `sh tool/install.sh`), or the image
      does not match them (then `sh helper/build.sh` first). It also refuses
      unless `tool/install.sh` built it: from nothing, in a folder of its own,
      so that no older part of an earlier build slips in (`build.rs` sets
      `PRIME_FRESH` when it builds inside the folder that
      `PRIME_FRESH_INSTALL` names); and while `PRIME_HELPER_IMAGE` is set.
      `build.rs` stops the build when that variable is set but cargo builds
      elsewhere (a `build.build-dir` in a cargo config: `tool/install.sh` sets
      `CARGO_BUILD_BUILD_DIR` to its folder). `prime version` tells the same
      without a calculator, and, like the commands that write, names the
      repository whose sources it checked. Tests `build_hashed_alike`,
      `checked_build` and `version_texts`.
    - **`CDPATH`.** `tool/install.sh`, `helper/build.sh` and
      `helper/sources.sh` unset it, so that their `cd` can't go to another
      folder of the same name.

### 2.2 Milestones

Each milestone ends with its tests on the calculator (2.7).

- **2a and 2b, built together:**
  - Protocol version 2.
  - The NAND driver's erase and program, under rules 1, 7, 9 and 10.
  - Large transfers from the computer (rule 8).
  - Unlock, write, erase and a check-only command (rules 2-4, 6 and 11).
  - A fake NAND that behaves like the chip.
  - On the computer, a hidden `prime write-test BLOCK [--check-only]`.

  Tests A (check only, nothing written) and B (one empty block).

  Status: done. Tests 0, A and B passed on the calculator, 2026-12-19 (2.7).
- **2c:** `prime install --rust` and `prime restore --rust`, with the deny
  list, `--skip`, `--only`, and rules 6, 12 and 13. Tests C, D and E.

  Status: done. Written, tested on the computer, and reviewed (2026-12-19);
  tests C, D and E passed on the calculator (2026-12-19 and 20, see 2.7).
  - Left for a later protocol version: a `BlockResult` has a magic but no
    CRC, so a bit flipped on the way could turn its status into another one.
    USB's own CRC makes that unlikely, and the exact read backs catch a
    wrong Ok.
- **2d:** blocks 0-3 (rule 5), and optionally HP's boot program back. Tests F
  and G.

  Status: done. Written, tested on the computer and reviewed; tests G and F
  passed on the calculator (all 2026-12-20, see 2.7).

### 2.3 NAND driver (`helper/src/nand/`)

- **PROGRAM:** 0x80, 5 address bytes, 2112 data bytes out, 0x10, wait for
  ready, then READ STATUS.
- **ERASE:** 0x60, 3 row bytes, 0xD0, wait for ready, then READ STATUS.
- **More DMA steps** (done). A DMA chain holds up to 3 descriptors
  (`STEPS = 3`), and `Step::Write` sends a page out; PROGRAM is one chain:
  the command and address, the page, then 0x10.
- **Data out goes by DMA** from a buffer in `.dma`: APBH "DMA read", memory to
  GPMI, the opposite direction from reads.

### 2.4 USB: large transfers from the computer (`helper/src/usb.rs`, `usb/queue.rs`)

- **Today:** the helper receives only 16-byte commands. It takes them one
  packet at a time from a small buffer and copies them. A transfer ends with a
  short packet or after a 100 ms gap.
- **Block data:** 135,168 bytes (132 KiB) plus a 16-byte trailer, 135,184
  bytes in all. That fits the helper's 136 KiB buffer.
- **How:** prime the OUT endpoint with a chain of transfer descriptors that
  point straight into that buffer, cut the way IN transfers are cut today
  (`usb/chain.rs`). Do this only when block data is expected (rule 8).
- **Tests:** test the cutting in `tool/helper-tests`.
- **A limit:** while it is unlocked, the helper waits at most 10 s for the
  computer (rule 11). Then the command ends and the helper locks again, so
  that Shift+On works again. The helper's own failures there (this limit, a
  transfer error) end the command as `LinkError::Failed`, shown as "transfer
  failed", not as a reset by the computer.

### 2.5 Protocol (`tool/protocol`), version 2, now 5

- **Commands stay 16 bytes:** the magic `PRMC`, an opcode word and two u32
  words. `decode` refuses any other length.
  - Flags go into the upper half of the opcode word, with the opcode in the
    lower half.
  - `Unlock { soc_uid }` uses both u32 words.
- **New commands:**
  - `Unlock { soc_uid }`;
  - `WriteBlocks { first, count }`, with an FCB flag;
  - `EraseBlocks { first, count }`;
  - `CheckBlocks { first, count }`: marks only, nothing written;
  - `Announce { first, count }` (version 5): blocks that a job is about to
    write (rule 13). It needs no `Unlock`, and nothing is written.
- **Per block of a write:**
  1. The computer sends one transfer: the pages in chip order, then a trailer
     with the block number, the flags and a CRC-32 over all three.
  2. The helper answers with a result: the block, a status, the first failing
     page, the NAND status byte, the block's erase count and, since version 3,
     the NAND driver's error code when one of its calls failed: the erase or
     program of Unknown, a read of the marks, or the last read of a check
     (VerifyFailed). The helper's `nand::describe` table says what each code
     means; the screen shows the code too.
- **New statuses:**
  - Locked;
  - MarkedBad;
  - BadTransfer;
  - EraseFailed;
  - ProgramFailed;
  - VerifyFailed;
  - TooManyErases;
  - Unknown (the erase or program did not finish: the chip stayed busy, or
    the controller or its DMA failed; the result carries the error code);
  - WriteProtect (bit 7 of the status did not follow WP#: writing stays off
    until the helper restarts);
  - Reserved (the FCB flag where rule 5 does not allow it, or a block 0-3
    without it);
  - Unfinished (`Restart` refused, rule 13).
- **`VERSION` goes to 2,** to 3 with the error code, to 4 with the build ID
  (`Info::build`, rule 15), and to 5 with `Announce` and `Info::unfinished`
  (rule 13), all 2026-12-19. `prime` refuses a helper of another version or
  build and says what to do.
- **A fake NAND that behaves like the chip,** for the tests in `device.rs`:
  - a program only turns bits from 1 to 0;
  - an erase sets 0xFF and records lost marks: a test fails if a block that
    started with a mark is ever erased;
  - pages are programmed in increasing order, at most once per erase;
  - operations are refused while WP# is low (bit 7 = 0, no fail bit).
- **Test cases:**
  - the FCB flag on a block 0-3 with the factory pattern is refused;
  - the flag is refused for blocks 4 and up (Reserved), and so is a block
    0-3 without the flag;
  - a link reset after the erase has started still ends with a checked block;
  - the erase cap;
  - a reply written into the buffer before programming is caught;
  - a wrong CRC, or a wrong block in the trailer;
  - writing while locked.

### 2.6 The computer's side (`tool/src`)

- **`install`** reads and checks (`plan` in `install.rs`): the boot table, the
  DBBT (a block that any of its four copies names is bad: `nand::Tables`),
  HP's spare boot program, and what is there now. A block is bad by its marks
  (`format::linux_bad`) or by the DBBT. On this G2 the marks name the same 8
  blocks as the Linux way did.
- **`restore`** compares the geometry and the chip ID with the backup first
  (`compare_calculators`).
- **Options of `restore`:** `--skip BLOCKS` (rule 6), and `--only BLOCKS`, to
  write back only some blocks (for example HP's start, blocks 12-13). `--skip`
  wins over the other two, so that a command with `--rewrite 3` can be run
  again with `--skip 3` after block 3 failed. With `--only`, blocks 0-7 are
  still read and compared, for the boot ROM's tables, but written only if they
  are in the list. The same goes for all blocks of the boot program's place, if
  one of them is chosen.
- **Which program starts after the restore** (`Starts` in `restore.rs`):
  the backup's, if it holds one, and the tables and all blocks that this one
  needs by its header (`Fcb::program_blocks`) are as in the backup then; or
  the one that is there now, if nothing that it needs changes. Otherwise maybe
  none: the restore warns before it asks. So `--only 12` warns if another
  program's tail stays in block 13.
- **After `--dry-run`** the helper keeps running, so that the restore after it
  needs no recovery mode.
- **A helper that comes back:** before `prime` starts uuu, which waits for
  recovery mode only, it looks for a calculator on USB for up to a minute
  (`rust_helper::look`). So the same command may be run right after the
  cable is plugged in again. If nothing is there at once, it says what to
  do: check the cable if the helper still runs, else the steps to recovery
  mode.
- **Writing** (`rust_write.rs`): up to 16 blocks a command, but only one for
  blocks 0-3. The computer reads each block back and compares it in every bit.
  Before sending, each page is turned from Linux's raw view into chip order
  (`nand::LINUX.physical_from_raw`).
- **Blocks 0-3** are written with the FCB flag (rule 5).
- **`Restart` only after every block is checked** (rule 13). The helper clears
  the boot override itself (`system::restart_into_flash`).

### 2.7 Tests on the calculator, in this order

Do each test only after the one before it has passed. Between the backups of a
test, the HP system must not run, because it writes its own data. That holds
while FW1 holds a framework program.

0. **Backups first:** `prime backup --rust before.bin`, and a backup the Linux
   way as the reference.
   **Passed 2026-12-19:** `prime compare linux.bin before.bin` found them the
   same bit for bit, with the same chip ID; `before.bin` (protocol 2) has
   `nand-status: 0x60`.
1. **A: check only, nothing written** (2a).
   `prime write-test 0-15,1215,1664,3159,3592,2398-2402 --check-only`:
   - blocks 0-3 (without the flag) and 1215, 1664, 3159 and 3592 must answer
     "marked bad";
   - other blocks must answer "good";
   - the NAND status must be `60`.

   **Passed 2026-12-19,** exactly so: 0-3 marked bad (marks 00 ff) with an
   FCB; 1215, 1664, 3159 and 3592 marked bad (00 00); 4-15 and 2398-2402
   good; status 0x60.
2. **B: one block written and erased** (2b). `prime write-test 2400`.
   **Passed 2026-12-19:** the write (pages 0-47) and both erases succeeded
   (NAND status 0xe0 while unlocked, no failure); the pattern read back bit
   for bit, then every byte read 0xFF. `prime compare before.bin after.bin`
   found the whole NAND the same as before the test, bit for bit.
   - **After each change of the helper's image, do this test again,** before
     any of the tests below: the same command, then `prime restore before.bin
     --dry-run`, which must end with "Nothing to write." (the helper still
     runs, and keeps running). That compares the whole NAND with
     `before.bin`, like a backup and `prime compare`. The test's block is
     empty, so nothing is lost if the new image is wrong.
     - The image of milestone 2c (protocol 5, build `89e0b8abfe5aec4b`),
       with new time limits (rule 11) and announcements (rule 13):
       `prime write-test 2400` **passed 2026-12-19,** as the first time: 0x60
       at the start, 0xe0 while unlocked, no failure, the pattern bit for
       bit, then every byte 0xFF. Then the `--dry-run`, with the helper that
       still ran: all 4096 blocks as in `before.bin`, "Nothing to write."
       (2.4 MB/s).
     - The image of step 5 (protocol 5, build `0d70c4d749661442`): `prime
       write-test 2400` **passed 2026-12-20,** as the times before. The
       `--dry-run` found only blocks 12-13 and 1066-1068 different, and they
       should be: see step 5.
   - **First, `sh tool/install.sh`,** then `prime version`, which must say
     "It may write with it" and name this repository's folder. Test B runs
     only with a `prime` that `tool/install.sh` built from the sources as
     they are now, with an image built from them (rule 15): otherwise it
     says what to do, and does nothing on the calculator. A `prime` from
     before protocol 4 checks none of this: don't run test B with it. Start
     from recovery mode, so that `prime` starts its own helper; a helper that
     already runs must be of the same build.
   - **Choose the block** so that it is:
     - empty in `before.bin` and in every older backup;
     - between 1665 and 3158, not in the last 8 blocks;
     - away from HP's free space at 1058-1214.

     Block 2400 is erased in the 1116 backup, `linux.bin` and `nova.bin`
     (all of 1665-3158 is), and so in `before.bin`, which test 0 found the
     same as `linux.bin` bit for bit.
   - **What `prime write-test` checks itself:**
     - the block is from 8 to 4087;
     - the NAND's status at the helper's start is `60`, as in test A;
     - the helper finds the block good, and it reads erased, or holds only
       parts of the test pattern from a test that stopped half way: then the
       same command finishes it. Anything else stops the tests: the block
       was chosen empty and good, so anything else is a finding;
     - the helper may still erase the block twice (rule 6). A helper that
       already ran test B can't: then it says to press RESET and start again
       from recovery mode. With one erase left it only erases the rest of a
       pattern.
   - **`prime write-test` leaves the helper running,** so the backup after it
     needs no recovery mode.
   - **The pattern** keeps 0xFF at physical byte 2048 of every page, or the
     block would look factory-bad.
   - **The sequence:** erase, program, read back, erase again, then check that
     it reads all 0xFF. While the block is erased or programmed, its NAND
     status reads 0xe0 (WP# high, no failure), unlike test A's 0x60.
   - **Then:** `prime backup after.bin` and `prime compare before.bin
     after.bin`, which must find them the same bit for bit.
   - **If the test stops before the last erase,** do what the error says.
     Where it says to run the same command (after RESET and recovery mode, if
     it says so), that command erases the block, or finishes the test. After
     "Stop the tests here", run nothing more on the calculator: keep the
     output and a photo of the screen, and decide from them. If the block
     may still hold the pattern then, the Linux way can erase it later
     (README.md, "When `prime` can't go on").
   - **Every error says where the block stands and what to do next,** and
     only that (no general advice after it): nothing was written; the block
     may hold the pattern, so run the same command, unless it says to stop;
     or it was erased at the end and only the computer's last read back
     failed, so back up and compare. Once the test has found a problem, any
     later error ends with "Stop the tests here".
     - A page that the helper could not read, in any read of the test, is
       a fault of the NAND or its driver, not of the connection: "Stop the
       tests here". After the write the test still erases the block.
     - Any refusal of the block (marked bad, marks that can't be read, bytes
       the pattern can't leave) says to stop, never to choose another block.
       If this helper erased the block before (`erases` in the check), it
       says too that an earlier run may have left the pattern there. If it
       did not, it says that what an earlier run of test B left there may
       still be there: a helper that started since can't tell.
     - A NAND that the helper could not set up, or another chip or layout
       than test A found (`NandRefused`), stops the tests too, without
       RESET: the calculator's screen shows what the helper found, so take a
       photo of it. (For `backup` and test A, `prime` then says to press
       RESET.)
     - Each line of an error fits a terminal of 80 columns.
     - Before the write, errors of the connection say "Nothing was written
       in this run" and to run the same command again (recovery mode first
       if the helper no longer runs), without RESET as a way out.
3. **C: install** (2c). `prime install --rust hello`.
   - It must report 1 block written, block 12, and that it read back the
     same, bit for bit.
   - hello must start.

   Comparing with a Linux-way `prime install hello` afterwards proves nothing.
   That install would find hello already there and write nothing.

   **Passed 2026-12-19:** 1 block written, block 12, read back the same, bit
   for bit. Then the helper restarted the calculator, and hello came up.
4. **D: restore** (2c). `prime restore --rust before.bin`.
   - Before it asks, it must name block 12 as the only one to write.
   - The program that was in block 12 in `before.bin` (`flight`) must start.
   - That the whole NAND is as in `before.bin` again shows in the first step
     of test E.

   **Passed 2026-12-19:** the user reported it ok, and `flight` came up.
5. **E: interrupted on purpose** (2c). Blocks 14-43 hold a part of HP's boot
   program that `flight` doesn't need, so it starts whatever happens to them.
   Charge the battery first (rule 14): the helper runs on it while the cable
   is out.
   - **Reading first:** start `prime restore --rust before.bin --dry-run`,
     pull the cable in the middle of the comparison, plug it in again, and
     run the same command. It must find the helper that still runs, and end
     with "Nothing to write." If the helper doesn't come back on USB, stop:
     that has to be repaired before the next step.
   - **Then writing:** `prime restore --rust before.bin --only 14-43
     --rewrite 14-43` writes these 30 blocks again, although they are the
     same. Pull the cable two or three seconds after the answer "yes". The
     calculator's screen must say in red how many blocks are left to write,
     and not to press RESET: don't. Plug the cable in again, and run the same
     command. It must finish, and the calculator must restart.
   - **At the end,** a new backup (`prime backup --rust`) must be the same as
     `before.bin`, bit for bit (`prime compare`).

   **Reading passed 2026-12-20:** with the cable pulled at block 298, `prime`
   ended at once and said that nothing was written. The helper ran on from the
   battery, came back on USB once the cable was in again, and the same command
   used it and ended with "Nothing to write."

   **Writing passed 2026-12-20:** the cable was pulled while `prime` waited for
   the result of block 23. The helper finished that block: 10 of the 30 blocks
   were done, and it counted 20 left. The same command then wrote all 30 again
   and read them back, the same bit for bit. The calculator restarted, and
   `flight` came up.

   **The whole NAND, 2026-12-20:** `prime backup --rust final.bin` (3 min 55 s,
   2.4 MB/s), then `prime compare before.bin final.bin`: the same, bit for bit.
   So tests B to E left nothing behind.
6. **F: HP's boot program back** (2d). G does not need it, so it can come after
   G, but step 3 needs it. It writes nothing in a new way: two normal blocks.
   - `prime restore --rust hp-prime-backup-2026-12-18-1116.bin --only 12-13`.
     Before it asks, it must name blocks 12-13 as the only ones to write, and
     must not warn that the program may not start.
   - The HP system must start.
   - Then come back: recovery mode with the tweezers (the HP system has no
     Esc+RESET), and `prime restore --rust before.bin`, which also undoes
     HP's own writes. `flight` must start.
   - A full restore of 1116 would also erase what HP has written since (blocks
     1060-1065).

   **Passed 2026-12-20:** blocks 12-13 were the only ones to write, with no
   warning, and read back the same, bit for bit. The HP system came up. Then,
   through the tweezers, the restore of `before.bin` found blocks 12-13 and
   1066-1070 different (HP had written there in between) and wrote these 7, the
   same bit for bit. The calculator restarted into recovery mode, as it does
   after the tweezers, and after RESET `flight` came up.
7. **G: the copies of the boot table** (2d). Charge the battery first (rule 14).
   - **First, nothing written:**
     `prime restore --rust before.bin --only 0-3 --rewrite 0-3 --dry-run`.
     It must end with "To write: 0-3 (4 blocks, ...)" and "--dry-run: nothing
     written.", with no warning. So all four copies in `before.bin` passed the
     checks of rule 5, and those on the calculator too. The helper keeps
     running.
     **Passed 2026-12-20,** exactly so, with the NAND's status 0x60.
   - **Then block 3,** a copy that the boot ROM most likely never looks at:
     `prime restore --rust before.bin --only 3 --rewrite 3`.
     - Before it asks, it must name block 3 as the only one to write.
     - It must report 1 block written, read back the same, bit for bit. That
       is the test.
     - The calculator must restart, and `flight` must start. That says nothing
       about the copy in block 3, which the boot ROM does not need.
   - **Then the same with block 2, then 1, and at last 0,** the copy that the
     boot ROM looks at first: each time only if the one before went as it
     should. After block 0, `flight` starting does say something: all copies are
     the helper's work then, and the boot ROM could read one.
     **All four written 2026-12-20,** in this order, one command each: every one
     at the first try, read back the same, bit for bit.
   - **At the end,** a new backup (`prime backup --rust`) must be the same as
     `before.bin`, bit for bit (`prime compare`).
     **Passed 2026-12-20:** `prime backup --rust after-g.bin` (3 min 55 s, 2.4
     MB/s), then `prime compare before.bin after-g.bin`: the same, bit for bit.
     `flight` runs, so the boot ROM reads a copy that the helper wrote.
   - **If `prime` says that a block failed twice,** do not go on to the next
     one. Keep the output, and take a photo of the calculator's screen. The
     calculator can start from another copy, so press RESET, although its
     screen says not to: `flight` must start. The block can be put back later
     with the older `prime` (README.md, "When `prime` can't go on"): `restore
     before.bin --rewrite 3` (or the block's number). That way is proven for
     blocks 0-3 on this G2 (2026-12-18).
   - **If `flight` does not start** after one of them, do not go on either.
     Press RESET once, since after the tweezers the calculator starts only
     then. If that does not help, get to recovery mode with the tweezers, and
     put the block back the Linux way.

## Step 3: the Linux way removed

Done on 2026-12-20, with the owner's go, and checked on the calculator the same
day.

- [x] **The conditions for it were met:**
  - tests A-G passed bit for bit, including the interrupted write (E) and HP's
    boot program (F);
  - a known-good helper image is on record (`helper/prime-helper.imx.sources`):
    protocol 5, build `89e0b8abfe5aec4b`, SHA-256
    `4cd6a078e09574889ddbae87771a87031cd91489f8ae4ca7d332f40331ec0182`. It is the
    image that passed tests B to G, and it was the one in `prime` until step 5.
- [x] **The procedure of writing did not change:** the rules of 2.1, the order of
  the blocks, and what is checked before and after. Only texts did, and how the
  options get there. To check that, the version of `cace871` and the new one ran
  the same 134 commands (tests C to G, with the cable pulled and with damaged
  blocks) on a model NAND filled from `before.bin`: every erase, every page
  written, every USB transfer and every result was the same.
- [x] **Removed:** the prinux download, the U-Boot scrub, uuu's device scripts,
  `tool/mem32/`, `tool/src/helper.rs` and `session.rs`, with their tests.
  `restore/rust.rs` became `restore.rs`. uuu stays only to start programs.
- [x] **The rare repairs were given up** (rule 5). In these cases only the Linux
  way helps, and `prime` refuses:
  - **The calculator's own table is no guide.** If none of its four copies can
    be read, `prime restore` writes nothing at all. If the table says something
    else than the backup's, because another tool changed it, it does not write
    blocks 0-3.
  - **A copy half written when the power failed,** or left spoiled by a write
    that failed, can be neither a table nor erased. The helper does not write
    over it then. The calculator still starts from another copy.
  - **Blocks 0 and 1 are both damaged,** but not erased: each needs the other
    one, so neither is written, also if blocks 2 and 3 are good. A few flipped
    bits are enough for that, with which the calculator still starts.

  The tweezers still lead to recovery mode in all of them. README.md, "When
  `prime` can't go on", leads to the Linux way: the older `prime` of `cace871`,
  built in a second folder with `git worktree`. On 2026-12-20 it was built like
  that, and its own tests against a stand-in for uuu and the NAND passed. "Later"
  says how the helper could learn these repairs.
- [x] **The last check on the calculator passed** (2026-12-20, by the owner). It
  wrote block 12 only, as tests C and D did. Each command started the helper from
  recovery mode, and the NAND's status was 0x60 each time.
  1. `prime backup posledni.bin` (3 min 55 s, 2.4 MB/s), then
     `prime compare before.bin posledni.bin`: the same NAND contents, bit for
     bit.
  2. `prime install hello`: 1 block written, block 12, read back the same, bit
     for bit. hello came up.
  3. `prime restore before.bin`: block 12 was the only one to write. 1 block
     written, as in the backup, bit for bit. `flight` came up.

## Step 4: Esc for the HP system

The owner asked for it on 2026-12-20: Esc held at the start should lead to
recovery mode from the HP system too, so that nobody needs the tweezers any
more. README.md, "The Esc check in the HP system", says how to use it, and
`tool/src/esc.rs` how it works: `prime` puts 452 bytes of machine code
(`tool/esc-check/`) into an empty place of HP's boot program. The helper did not
change, so test B need not be run again.

What reading HP's boot program (FW1 of the 1116 backup) showed. None of its code
is in this repository.
- **Nothing signs or checks it:** its header names no signature. Its start code
  has a checksum over what lies from 0x80002000 on, but jumps over it. The last
  8 bytes before that address are meant for the result; the check stays clear of
  them, and `prime` refuses a program where they are used.
- **The place is empty:** the 4 KiB before its first instruction (0x80001000 to
  0x80001FFF) hold 0xFF, and nothing else in it points there. Once it runs, it
  may overwrite the check, which is done by then.
- **It needs nothing that the boot ROM left in the processor:** it sets every
  register before it reads it.
- **Esc is free:** when it starts, it looks at Symb, and at C, F and O together.
- **An update of the firmware** writes it anew, without the check. That happens
  only in its update mode (Symb held at the start), or when a file `update.img`
  lies on the calculator. As far as its code shows, a normal start never looks
  at its boot program in the flash.
- **It must not start from RAM.** It sets the function of the flash's pins, but
  leaves their electrical settings (table at 0x802A5AE0) to the boot ROM, which
  makes them only when it starts from the flash. After recovery mode they are
  missing, above all the pull-up on the flash's ready pin, unless the board has
  one. So HP's program could misread its flash, and it writes there by itself:
  its file system, the list of its files in blocks 8-11 when it can't read that,
  the list of bad blocks in 4-7. An early version of `prime flash` took a
  backup; a review found this before anything had run on the calculator, and the
  command is gone.

Checked on the computer, all passed:
- The check alone in an emulator of the processor: 610 random cases (Esc held,
  not held, bouncing, let go in between, any values in the registers).
- HP's whole boot program in the emulator, with and without the check: the same
  171 accesses to the chip's registers, until it waits for the I2C bus, which
  the emulator does not have.
- The check in front of `hello`, at the same addresses as with HP's program
  (`esc-trial.imx`, see below), in the emulator: 270 random cases.
- A rehearsal on the model NAND with the real contents (`posledni.bin`), with
  the cable pulled at many points: `prime install` with the 1116 backup erases
  blocks 13 and 12. Then the boot program differs from HP's in pages 768 and 770
  only, and `prime restore --only 12` brings HP's back, bit for bit.

On the calculator, by the owner, on 2026-12-20 at about 15:40. The owner no
longer remembers what the calculator showed, so the results are from what
`prime` wrote in the terminal:
- [x] **1 and 2. The check from RAM,** nothing is written: `prime flash
  target/esc-trial.imx`, meant to run once with Esc held and once without. Four
  runs, no error. In which of them Esc was held, and what the LED did, is not
  recorded, but 4 covers it. (The file is `hello` with the check in front. It
  was made by hand for this test and is not in the repository.)
- [x] **3. Into the flash:** `prime install hp-prime-backup-2026-12-18-1116.bin`
  wrote 2 blocks, read them back the same, and the calculator started from the
  flash by itself. The HP system came up: blocks 1066-1068, where only it
  writes, were as in `before.bin` at noon (`posledni.bin`), and no longer when
  step 5's test compared them.
- [x] **4. The check from the flash: passed.** Two minutes later `prime install
  lichen` ran. It found HP's boot program in block 12, and at its end the
  calculator started from the flash by itself. After the tweezers it goes back
  to recovery mode instead, as in test F the same morning. So it was Esc that
  led out of the HP system.

`prime esc` itself has not run on the calculator yet. It puts in the same check,
but takes HP's boot program from the calculator's flash instead of a backup.

## Step 5: A short press on On turns it on again

The owner found it on 2026-12-20, with `lichen`: after Shift and On, the On key
did nothing, and RESET only while the USB cable was in. What the owner wants:
nobody should have to hold On for longer than with the HP system.

**Two causes,** found by reading:
- **The power chip went too far, on battery.** `system::power_off` told it
  (PF1550) to go to its state CORE_OFF, a setting taken over from Lefony OS.
  From there it doesn't come back when the processor asks for power. It takes On
  held for over a second, or the cable (NXP's data sheet of the PF1510, the same
  chip without a battery charger: section 10, transitions I and K). With the
  cable in, the chip never goes there.
- **The processor waits for half a second.** On has to be down for ON_TIME
  before it asks for power, and that is 500 ms unless set (SNVS_LPCR, bits 21
  and 20). The i.MX6ULL's data sheet names the four choices: 0, 50, 100 and
  500 ms. Their codes are from the manual of the i.MX RT1060, which has the same
  block. The manual of the i.MX6SLL speaks of 750 ms in all.

**What HP's firmware does** (read in FW1 of the 1116 backup):
- Shift and On doesn't turn it off at first. It sleeps: the processor and its
  clocks stop (CCM_CLPCR), the RAM keeps what it holds. A press on On is an
  interrupt then, and wakes it up where it was. An alarm after 72 hours turns it
  off.
- Turning off is only DP_EN, then TOP in SNVS_LPCR. It never sets GOTO_CORE_OFF,
  and at its start it switches off ONKEY_RST_EN, the other way to CORE_OFF (On
  held for long). It leaves ON_TIME alone.

**The change** (`system::let_on_key_turn_on`, when a program starts): both
settings off, and ON_TIME set to 50 ms. 0 ms would do too, but then the key
bouncing when it is let go might turn the calculator on again. Turning off
touches nothing but SNVS_LPCR. While off, the power chip then draws about 14 µA
instead of 1.5 (the data sheet's typical values), which a battery hardly
notices.

The helper is built with the framework, so it has a new image: protocol 5, build
`0d70c4d749661442`, SHA-256
`d2a433c8a2ceafe096089040680fb010952be5797748f12e82b2ddbd1d3eaa1d`. Against the
image that passed tests B to G, its machine code differs only in these functions
and in the build ID: the NAND driver, USB and the command loop are the same,
apart from addresses.

Checked on the computer:
- [x] The simulation now goes on after the power is off, as NXP's documents say:
  the chip's states, the cable, and how long On is down. With the first code it
  shows what the owner saw, in `lichen`, `hello` and `gui` alike. Now a press of
  0.15 s works in every case, and a bounce of 40 ms doesn't turn it on. Each
  part of the change was broken on purpose, and the simulation noticed.

On the calculator so far, by the owner (2026-12-20):
- [x] The old program on battery: On held for two to three seconds turned it on.
- [x] `prime install lichen` at 17:11, with the first half of the change only
  (no CORE_OFF; image build `7fa764d4d3dc855e`): NAND status 0x60, 175 of 175
  pages of HP's spare boot program right, 1 block written and read back the
  same. On still needed about two seconds. 0.5 s of that is ON_TIME, and 0.74 s
  the start of the screen.
- [x] **Test B with the new image** (2.7), 17:45: `prime write-test 2400`
  passed, as with the images before. Then `prime restore before.bin --dry-run`
  read all 4096 blocks and found five different, as they should be: 12 and 13
  (`before.bin` has `flight` and the end of an old install there, the calculator
  `lichen` and HP's block 13), and 1066-1068, where the HP system wrote when it
  ran in step 4.
- [x] **The whole change, passed:** `prime install lichen` at 17:52 wrote 1
  block and read it back the same. Then on battery, after Shift and On, a short
  press on On turned the calculator on.

## Later, in any order

- **The rare repairs of blocks 0-3** (step 3). Both need the owner's go, since
  they write in a new way:
  - The helper could write over a copy that is half written, if its pages 1-63
    are erased and page 1 has no mark: no block that the factory marked bad
    looks like that. That needs a new helper image, and test B once more.
  - `prime` could correct a copy with a few flipped bits like the boot ROM does,
    and take it for good. That needs no new image.
- **Speed.** Today it is 2.8 MB/s, about 48 ms per block. USB high speed
  allows more than ten times that. Measure first: show the times per block
  (NAND, CRC, USB) on the helper's screen. The likely causes, biggest first:
  1. **The NAND bus.** It runs at 22 MHz with 3 + 2 cycles per byte
     (`GPMI_TIMING0`), so 227 ns a byte, about 31 ms of each block's 48 ms.
     The Hynix datasheet allows much shorter cycles. Faster timings, and EDO
     mode, need care and a comparison against a known-good backup.
  2. **No overlap.** The next block could be read while the last one goes out
     over USB (double buffering). `.dma` has room for a second buffer.
  3. **Uncached memory.** The CRC and the copies run over uncached memory.
  4. **The turn-around before each read** (rule 10) costs about 5-8 ms a
     block, by a review's estimate, mostly its byte loop. A turn by words,
     `(w ^ 0x8080_8080) & 0xFEFE_FEFE`, also never leaves a byte as it was
     and never makes 0xFF, and would save most of the loop.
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

## Other open items (not about the helper)

- **Examples.** `hello` is confirmed on the calculator: install, Shift+On to
  turn off, On to turn on (a short press: step 5).
  - `python` and then `flight` were installed on the calculator with
    `prime install`.
  - `flight` is in FW1 now and runs (seen last after step 3's check).
  - The other examples ran only in the simulation, or their test on the
    calculator was not recorded.
- **Framework changes from step 1** (`src/exceptions.rs`, the `.dma` section,
  the MMU mapping of the NAND's registers). They work: the helper runs on
  them, and so did `hello`, built from these sources and installed in test C.
  The `flight` in the flash was built before them.

## Where things are

| What | Where |
|---|---|
| The helper | `helper/src/main.rs`, `usb.rs` and `usb/`, `nand/`, `screen.rs` |
| Shared protocol | `tool/protocol/src/lib.rs` (the messages), `device.rs` (the helper's command loop), `fake.rs` (the fake NAND for the tests) |
| Computer side | `tool/src/rust_helper.rs`, `usb.rs`, `uuu.rs` (starts the helper), `backup.rs`, `compare.rs`, `rust_write.rs` (writing, for `install` and `restore`), `restore.rs`, `install.rs`, `write_test.rs` (tests A and B) |
| The Linux way | Only in the history, up to `cace871` |
| The Esc check for the HP system | `tool/esc-check/main.rs` (the check, and `build.sh`, which makes `esc-check.img` from it), `tool/src/esc.rs` (puts it into HP's program), `install.rs` (`prime install BACKUP`, `prime esc`) |
| Formats | `tool/src/nand.rs` (page layouts, the Linux raw view, FCB, DBBT; a small model NAND for the tests), `format.rs` (the backup file, `compare_block`, `linux_bad`) |
| Building the helper | `sh helper/build.sh`, then `sh tool/install.sh` (`prime` embeds the image; `tool/build.rs` checks it against `helper/prime-helper.imx.sources`, which holds the hash of `helper/sources.sh` and the image's own; the helper reports the hash's start as its build ID; `tool/src/tree.rs` computes the hashes for `build.rs` and for `prime`, which checks before it writes that `tool/install.sh` built it from the sources as they are; `prime version` tells the same) |
| Tests | `cd tool && cargo test --workspace` (prime, protocol, helper-tests) |
| Research notes from step 1 | `docs/research/`: local working notes, kept out of git (USB bring-up, NAND/GPMI, USB on the computer, integration) |
| Hynix datasheet | H27U4G8F2DTR, Rev 1.4: §3.2 page order, §3.15 RESET, §4.3 WP#, §8.2-8.3 bad blocks, Table 27 NOP = 4, Table 28 tRST |
