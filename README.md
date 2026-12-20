# hp-prime-g2: bare-metal Rust programs for the HP Prime G2

A small framework for writing your own programs for the HP Prime G2 calculator in
Rust, with [Embassy](https://embassy.dev) for async tasks and timers. Your
program runs directly on the hardware, with no operating system. It gets:

- the **screen** (320×240), as an [`embedded-graphics`](https://docs.rs/embedded-graphics)
  drawing target, with an off-screen `Canvas` for drawing without flicker, and the backlight
- the **keypad**: all 49 keys, several at once, with their labels
- the **touchscreen**: up to 5 fingers
- the three **LEDs** on the top edge
- a **heap** (64 MiB), so `alloc` (`Vec`, `String`, `Box`) works
- **off with Shift and then On** (a program can switch that off), and on
  again with On;
  **Esc held while the calculator starts** leads to recovery mode, for a
  program in the flash; a **watchdog** that restarts a program that hangs,
  and a **panic screen** that shows the error message
- optionally **MicroPython**, to run Python programs (`--features python`)

The program is loaded into RAM over USB. Nothing is written to the calculator's
flash: a press on RESET always brings back the normal HP firmware. To keep a
program on the calculator, `prime install` puts it into the flash, and
`prime restore` brings the HP firmware back (see "The prime tool").

Only for the **G2** (model 2AP18AA, NXP i.MX6ULL, Cortex-A7). The older G1 has a
completely different processor.

## Running an example

1. Install [rustup](https://rustup.rs) and NXP's USB loader `uuu`:

   ```sh
   brew install uuu        # or a release from github.com/nxp-imx/mfgtools
   ```

2. Put the calculator in USB recovery mode. The first time, this means
   opening the back cover.
   [This photo](https://www.zephray.me/uploads/blog/2019/1565879188956-sdp-mode.jpg)
   shows the two pads (red box, right of the USB connector) and the RESET button
   (SW501, below the wide display connector).

   1. Connect USB and turn the calculator on.
   2. Short the two pads with tweezers and keep them shorted.
   3. Press and release RESET, then take the tweezers away.

   **Shorting the wrong pads can damage the calculator.** Read the warnings in
   the [prinux guide](https://www.zephray.me/post/hp_prime_g2_linux/) first.

   A USB device "SE Blank 6ULL" (`15a2:0080`) shows up. Check with `uuu -lsusb`.

3. Build, upload and start an example:

   ```sh
   cargo run --release --example hello
   ```

   On macOS this asks for your password: only root may take the USB device
   over from the system. The screen turns on after about a second.

**The next upload** needs recovery mode again: step 2 with the tweezers. Once
a program made with this framework is in the flash (`prime install`, see "The
prime tool"), there is a way without tweezers: hold **Esc**, press RESET, and
keep holding Esc for two seconds. The program in the flash then goes to
recovery mode instead of starting.

**Shift, then On** turns the calculator off, unless the program switched that
off. **On** turns it on again, and the program in the flash starts (the HP
system, or yours). An uploaded program is gone then: it only lived in RAM.

## Examples

| Example | What it shows |
|---|---|
| `hello` | The smallest program: text in the middle of the screen |
| `leds` | Three tasks blink the three LEDs, each at its own speed |
| `keypad` | The keys that are down, also several at once, with their ALPHA letters |
| `paint` | Draw with up to five fingers; Backspace clears. Two tasks share the display |
| `graphics` | `embedded-graphics` shapes, fonts and an animation on a `Canvas`, without flicker; Up/Down set the brightness |
| `showcase` | Everything at once: keys, drawing, LED buttons, uptime |
| `calculator` | A calculator with exact fractions, derivatives, integrals, solving and factoring ([tpt-symbolic](https://github.com/tpt-solutions/tpt-symbolic)) |
| `gui` | Switches, buttons, a bar and a gauge with [embedded-gui](https://crates.io/crates/embedded-gui): the switches control the LEDs, the bar the brightness |
| `flight` | A small 3D game: fly over a plain at sunset, past blocks, and collect crystals; the arrows steer. Its own little 3D renderer on a `Canvas` |
| `python` | Write a Python program on the calculator and run it ([MicroPython](https://micropython.org)); starts with a demo program, see below |

Run any of them with `cargo run --release --example <name>`. The first lines of
each file say how to use it.

### What to try in each example

- `hello`: nothing to do. The text should be centered and the green LED on.
- `leds`: red blinks fast, green slower, blue slowest.
- `keypad`: press keys, also several together. Their names appear.
- `paint`: draw with one or more fingers, each has its own color. Backspace clears.
- `graphics`: the balls bounce, the number below counts frames per second.
  Down makes the screen darker, Up brighter.
- `showcase`: press keys, draw in the black box, tap Red, Green and Blue: each
  tap switches that LED between off, on and blinking.
- `calculator`: type `1/3+1/6` and press Enter: it shows `1/2` and `0.5`. Type
  `x^2-5x+6` (x is the x,t,n key) and tap **solve**: `x = 2, 3`. Help lists all
  keys.
- `gui`: tap the switches, the LEDs follow. Tick Blink and they blink. Drag along
  the bar for the brightness. Up/Down and Enter work too.
- `flight`: at first the ship flies by itself. Press an arrow to start. Left
  and Right move it sideways, Up and Down change its height; its shadow shows
  how high it is. Fly past the blocks and through the crystals (50 points
  each). It gets faster. After a crash, an arrow starts the next flight. The
  green LED is on during a flight, blue flashes for a crystal, red shows a
  crash. The number at the bottom right counts frames per second (60 at most).
- `python`: runs a start program that greets you and shows large integers, 40
  digits of pi, primes, Fibonacci numbers, fractions and a sine wave. Press a
  key to see and change the program (Shift+Up/Down: a page), Shift+Enter runs
  it. Help lists the keys. A program that never ends, such as `while 1: pass`,
  stops with Esc (`KeyboardInterrupt`).

## Writing your own program

The simplest way: add a file to `examples/`, for example `examples/mine.rs`, and
run `cargo run --release --example mine`. A program looks like this:

```rust
#![no_std]
#![no_main]

use embassy_time::Timer;
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20},
    pixelcolor::Rgb888,
    prelude::*,
    text::{Alignment, Text},
};
use hp_prime_g2::{Board, Spawner, leds::Led};

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    let mut display = board.display;
    let mut leds = board.leds;

    let style = MonoTextStyle::new(&FONT_10X20, Rgb888::WHITE);
    let text = Text::with_alignment("My program", Point::new(160, 120), style, Alignment::Center);
    let Ok(_) = text.draw(&mut display);

    loop {
        leds.toggle(Led::Blue);
        Timer::after_millis(500).await;
    }
}
```

`#[hp_prime_g2::main]` marks the program's main task. Before it starts, the
framework has set up the memory, the timer, the screen and the keypad, and hands
everything over in `board`:

| `board.` | Type | Main functions |
|---|---|---|
| `display` | `display::Display` | an `embedded-graphics` `DrawTarget`; `show(&canvas)`, `set_brightness(percent)`, `next_frame()` |
| `keypad` | `keypad::Keypad` | `next_press()`, `changed()`, `keys()`; `Key::label()`, `Key::letter()`, `Key::digit()` |
| `touch` | `touch::Touch` | `changed()`: the fingers, each with an `id` and a `position` |
| `leds` | `leds::Leds` | `set(Led::Red, true)`, `toggle(led)`, `is_on(led)` |

`hp_prime_g2::system` has `power_off()`, `set_shift_on_turns_off(bool)`,
`shift_on_turns_off()`, `on_key_down()`, `restart()`, `restart_into_recovery()`,
`restarts_into_recovery()`, `set_watchdog_timeout(seconds)` and
`feed_watchdog()`. `display::Canvas` is a
picture in RAM: draw on it, then `display.show(&canvas).await` copies it to the
screen between two frames, so nothing flickers.

`cargo doc --open` shows the documentation of all of it.

For more tasks, write functions with `#[embassy_executor::task]` and start them
with `spawner.spawn(my_task(arguments).unwrap())`. Each part of `board` belongs
to one task. To use one from several tasks, put it in a mutex (see `paint`) or
let one task own it and send it messages through a channel (see `calculator`
and `gui`).

### In a project of your own

Make a new crate next to this folder and add:

```toml
[dependencies]
hp-prime-g2 = { path = "../hp-prime-g2" }
embassy-executor = "0.10"
embassy-time = "0.5.2"
embedded-graphics = "0.8"

[profile.release]
debug = true
lto = true
codegen-units = 1
panic = "abort"

[profile.dev]
opt-level = 1
panic = "abort"
```

Copy three files from here into it: `rust-toolchain.toml`, `.cargo/config.toml`
and `tools/run.sh`. Put the program in `src/main.rs` and run `cargo run --release`.

### Rules for programs

- **Await regularly.** A task that runs for 5 seconds without an `.await` makes
  the watchdog restart the calculator, because it looks like a hang. For long
  calculations call `system::feed_watchdog()` now and then, or raise the limit
  with `system::set_watchdog_timeout(seconds)` (the `calculator` sets 60 s).
- **Shift, then On turns the calculator off**: press Shift and then On within
  two seconds, or hold Shift and press On. The power goes once On is let go.
  That is the default. A program that needs Shift and On for itself calls
  `system::set_shift_on_turns_off(false)` (`showcase` shows where) and reads
  On with `system::on_key_down()`: On is not part of the keypad. It can still
  turn off with `system::power_off()`. **On always turns the calculator on**:
  when it is off, no program runs. See "Turning off" below.
- **Holding Esc while the calculator starts** leads to recovery mode, in every
  program. It matters for a program stored in the flash, which starts by
  itself after RESET or On: hold Esc, press RESET, and keep holding Esc for two
  seconds. The screen stays black and the calculator waits for an upload,
  without tweezers. See "Recovery mode from the flash" below. Once the program
  runs, Esc is a key like any
  other.
- No program can switch Esc at the start off.
- **A panic** shows a red screen with the message, until RESET or Shift and
  then On. There Shift and On always work, since the program has stopped.
- **Floats** are fast: the CPU has a floating-point unit. For `sin`, `sqrt` and
  the like use the [`libm`](https://docs.rs/libm) crate (`no_std` has no `f64::sin`).
- Everything is lost on restart. There is no file system.

## Python

```sh
cargo run --release --example python --features python
```

This builds MicroPython 1.29 into the program. It needs `clang` (on macOS:
`xcode-select --install`). MicroPython's C files are in `src/python/micropython`,
made from the MicroPython release by `src/python/regenerate.sh`. Run that script
again after changing `src/python/mpconfigport.h` (it needs `make`, `python3`
and network access).

From Rust, `hp_prime_g2::python::Python::new().run(source, |text| ...)` runs a
program and passes on what it prints. Esc stops a running Python program with
`KeyboardInterrupt`, instead of restarting. Python has `math` and `gc`, but no
files, `time` or `random`; `import` finds only these built-in modules.

## The prime tool

`tool/` holds `prime`, a small program for the computer:

| Command | What it does |
|---|---|
| `prime flash [EXAMPLE \| FILE]` | Builds an example and starts it, like `cargo run`. Or starts a finished `.imx` boot image or ELF file. Without a name it shows a list to choose from |
| `prime backup [FILE] [--rust]` | Copies the calculator's whole flash memory (NAND, 512 MiB) into one file: the HP firmware, settings, your programs and data. `--rust` uses `prime`'s own helper instead of the helper Linux (works on a real G2, not yet the default) |
| `prime restore FILE [--rust]` | Writes such a backup back to the calculator: only the blocks that differ, after asking. `--rust`: see "Writing with the Rust helper" |
| `prime install [EXAMPLE \| FILE] [--ask] [--rust]` | Puts a program into the flash, in place of HP's boot program, so that the calculator starts it by itself after RESET. Doesn't ask first, unless `--ask`. `--rust`: see "Writing with the Rust helper" |
| `prime compare OLD NEW` | Compares two backup files and says whether they hold the same (made for checking `--rust`). Needs no calculator |
| `prime version` | Says which Rust helper `prime` carries, and whether it may write with it. Needs no calculator |

Install it from this folder, and again after any change to the sources:

```sh
sh tool/install.sh
```

It builds `prime` from nothing, in `target/prime-install`, and installs it as
`cargo install` does. Only a `prime` installed so writes with the Rust helper
(see "Writing with the Rust helper"). Or run it without installing, for
anything else: `cd tool && cargo run --release -- backup`.

Every command but `compare` and `version` needs the calculator in recovery
mode (black screen): use the tweezers as in step 2 above, or hold Esc while pressing RESET
once a program of yours is in the flash. `prime` uses `uuu` like `cargo run`
does, so on macOS it asks for your password. At the end of `backup`, `restore`
and `install`, `prime` restarts the calculator and says what it sees. After Esc
and RESET, the HP system (or the installed program) then starts by itself;
after the tweezers, the screen stays black until you press RESET. The next
command needs recovery mode again.

### Backup

The boot ROM can load programs into RAM but cannot read the flash. So `backup`
and `restore` first start a small helper Linux on the calculator. It comes from
the [prinux](https://github.com/zephray/prinux) project by Wenting Zhang (release
v0.1). `prime` downloads it once (35 MiB) into `~/.cache/hp-prime-g2` and checks
it against fixed SHA-256 sums. The helper reads the flash with `nanddump`, and
`uuu` copies it to the computer in parts of 32 MiB, each checked with SHA-256.

```sh
prime backup
```

This writes `hp-prime-backup-<date>-<time>.bin`, 528 MiB in size. It holds the
4096 blocks of 128 KiB, plus the 64 spare bytes of each 2 KiB page, exactly as
they are on the chip: with no error correction applied, bad blocks included. The
first 4 KiB are a text header: `head -c 4096 FILE` shows the date, the sizes,
the SHA-256 of the data and the chip's ID. Nothing is written to the calculator.
It takes about 10 minutes. The computer needs about 1.1 GB of free disk space
while it runs.

Make a backup once and keep it somewhere safe.

### Backup with the Rust helper

`prime backup --rust` makes the same backup without the helper Linux. It
starts `prime`'s own helper instead: a small program from this repository
(`helper/`, made with this framework), which is built into `prime`. Like
`prime flash`, it is loaded into RAM through recovery mode. It reads the flash
raw, page by page, and sends the pages straight to the computer over USB, each
block with a CRC-32. `prime` checks every block and puts the bytes of each page
into the order the helper Linux's `nanddump` gives. So the file has the same
format, and for the same flash contents the same data. Nothing is written to
the calculator, and at the end the helper restarts it. No download is needed,
and the computer needs only the space of the backup file.

On a real G2, a `--rust` backup was bit for bit the same as one made right
after it with the helper Linux. It is not the default yet. To check it on your
calculator, compare a `--rust` backup with one made the usual way:

```sh
prime backup usual.bin
prime backup --rust rust.bin
prime compare usual.bin rust.bin
```

`compare` reads only the two files and checks each against its SHA-256. It
compares them block by block, counts the pages that differ in one or two bits
only (normal for raw reads, see "Restore"), lists the blocks that differ
beyond that, and ends with a verdict. If blocks differ, it ends with an error
status. It also says whether both files carry the same chip ID, which the Rust
helper reads from the processor's fuses itself. If the HP system ran between
the two backups, it may have changed a few blocks.

- **USB:** the helper shows up as a USB device of its own, `1209:0001`. That is
  [pid.codes](https://pid.codes/1209/0001/)' shared test ID, used for now: fine
  for testing at home, but not unique, so a released `prime` needs its own.
  `prime` therefore also checks the device's name, `prime helper`, and leaves
  any other device with that ID alone (it says so when it sees one).
  Only loading the helper goes through `uuu` (and so through sudo on macOS);
  then `prime` talks to the helper directly, with no sudo. The first time,
  macOS may ask whether to allow the accessory to connect: click Allow. On
  Linux, a normal user needs a udev rule for it, for example in
  `/etc/udev/rules.d/70-hp-prime-g2.rules`:

  ```
  SUBSYSTEM=="usb", ATTR{idVendor}=="1209", ATTR{idProduct}=="0001", TAG+="uaccess"
  ```

  Then run `sudo udevadm control --reload` and plug the calculator in again.
- **Its screen:** the helper shows on the calculator what it is doing, and any
  error. If something goes wrong, the screen says more than `prime` can.
- **If it stops halfway:** the helper usually keeps running, and the same
  command uses it again, with no recovery mode needed. Or press RESET: the
  calculator then starts the program in its flash. But don't if the screen says
  that blocks are left to write (see "Writing with the Rust helper").
- **Only the G2's flash chip:** in which order the helper Linux gives the bytes
  of a raw page depends on the chip: Linux picks its error correction by the
  chip's needs. `prime` knows that order only for the G2's Hynix H27U4G8F2DTR
  (ID `ad dc 90 95`, 4096 blocks of 64 pages of 2048 + 64 bytes). With any
  other chip, `--rust` stops before it reads anything; use `prime backup`
  without `--rust` there.
- **After changing the helper:** `prime` carries the helper's boot image,
  `helper/prime-helper.imx`, and only a rebuilt `prime` carries a new one.
  After a change to `helper/`, `tool/protocol/` or the framework, run
  `sh helper/build.sh`, then `sh tool/install.sh` again; the install stops
  while the image does not match the helper's sources (the record
  `helper/prime-helper.imx.sources` next to it).
- **Which helper:** the helper reports the start of that record's hash as
  its build ID, and `prime` uses only the helper it carries: a helper of
  another build or protocol version that runs already, it refuses, and says
  to start again from recovery mode.
- **To try out a changed helper** without reinstalling, see
  `PRIME_HELPER_IMAGE` under "Settings".

### Restore

Try it with `--dry-run` first:

```sh
prime restore hp-prime-backup-2026-12-18-1430.bin --dry-run
```

This reads the flash again and compares it with the backup, block by block. It
lists the blocks that differ, and writes nothing. Right after a backup, it should
find no differences. Without `--dry-run`, it then asks. If you type `yes`, it
erases and writes only the blocks that differ, then reads them back to check.

- **Another calculator:** a backup from another calculator is refused, because
  the chip ID (from the processor's fuses) differs and the backup holds that
  calculator's data.
  `--other-calculator` allows it.
- **One or two changed bits** in a page are normal for flash memory. The
  firmware's error correction fixes them, so the restore leaves such pages alone.
- **The boot table, blocks 0-3:** at power-on, the processor finds the program
  to start through a table (the FCB), stored four times in blocks 0-3. Linux
  treats these blocks as bad and won't erase them. If they differ from the
  backup, the calculator restarts once more, and U-Boot erases them before the
  helper Linux starts. Then they are written and checked like the others. So a
  backup also brings the HP system back after another program was made to
  start by itself.
- **Stuck blocks:** other blocks marked bad are never erased. The restore lists
  them as "stay as they are". On a healthy calculator, these are only the
  blocks that came bad from the factory, and they are bad in the backup too.
- **`--rewrite 0-3`** writes these blocks even if they are the same as in the
  backup. `prime restore FILE --rewrite 0-3` tests the way through U-Boot
  without changing anything.

### Install

`install` puts a program into the flash. After RESET the calculator starts it by
itself, with no computer:

```sh
prime install hello
```

It builds the example (or takes an `.imx` or ELF file) and starts the helper
Linux. From the calculator it reads where the program goes and in which format,
and checks that format (see below). Then it says which blocks it will write and
what is in them now, and goes on without asking: it erases and writes them,
reads them back to check, and restarts the calculator. A small program needs
one block of 128 KiB; `python` needs two. With `--ask`
(`prime install hello --ask`) it asks first and writes only if you type `yes`.

Make a backup with `prime backup` first, if you don't have one yet: it is the
only way back to the HP system. `install` doesn't use it.

- **What changes:** only the first blocks of HP's boot program, from block 12
  on. The boot table, the list of bad blocks and HP's data, settings and
  programs stay as they are. The HP system can't start until you restore it.
- **The way back:** `prime restore BACKUP`, in recovery mode, with a backup made
  before the install. It writes HP's boot program back. These are normal blocks,
  so no U-Boot step is needed.
- **Recovery mode** with a program in the flash: hold Esc, press RESET and keep
  holding Esc for two seconds (see "Recovery mode from the flash"). The
  tweezers always work, because the boot ROM checks
  them before it reads the flash.
- **Another program:** run `install` again; it replaces the one there. The same
  program again changes nothing.
- **Nothing read is kept:** what `install` reads from the calculator is only
  used for the checks before writing. Each copy is deleted as soon as it has
  been read.

### Writing with the Rust helper

`prime install --rust` and `prime restore --rust` do the same as without
`--rust`, but through the Rust helper (see "Backup with the Rust helper"): with
no download, no U-Boot, and in less time. Both worked on a real G2, also after
the cable was pulled in the middle (see "Status"). Still, make a backup first,
and check it with `prime compare` against a second one.

```sh
prime install --rust hello
prime restore --rust BACKUP --dry-run
prime restore --rust BACKUP
```

- **What it writes:** only blocks that differ. The helper erases a block, writes
  it, and checks every page. Then `prime` reads the block back and compares
  it: every bit has to be the same. If not, the block is written once more,
  and if that fails too, `prime` stops and says what to do.
- **What it never writes:** blocks with a bad-block mark, now or in the backup,
  and blocks in the boot ROM's list of bad blocks. The restore names those that
  differ.
- **The boot table, blocks 0-3:** the calculator needs one of its four copies to
  start, most likely the one in block 0 or 1. `install` never writes them.
  `restore` writes those that differ, without U-Boot: after all other blocks,
  one at a time, and each only while the calculator has a good copy that it can
  start from instead. The backup has to be this calculator's, and its table has
  to say the same as the one on the calculator. If something is not as it should
  be, the restore writes nothing, and says why and what to do. Mostly that is
  `prime restore` without `--rust`, but not with a backup whose own copies are
  damaged. `--skip 0-3` leaves those blocks as they are.
- **`--only 12-13`** (only for `restore`) writes no other blocks, and
  **`--skip 20,30-31`** leaves blocks as they are, also those in `--rewrite`. If
  that would leave a boot program in pieces, the restore warns before it asks.
- **If it stops halfway,** because the cable was pulled for example: don't press
  RESET. The helper keeps running on the calculator's battery, and its screen
  says in red how many blocks are left to write. Plug the cable in again and
  run the same command: it compares first, and writes what still differs. Until
  then, the helper refuses to restart the calculator, whatever other command
  of `prime` you run.
- **If the calculator no longer starts:** recovery mode with the tweezers always
  works, since the boot ROM checks them before it reads the flash. Then
  restore the backup.
- **After `--dry-run`,** the helper keeps running, so the restore itself needs no
  recovery mode.
- **Before it writes,** `prime` checks that `tool/install.sh` installed it from
  the sources as they are now, and if not, says what to do. `prime version`
  tells the same without a calculator, and names the folder of those sources.

### How `prime install` writes the flash

At power-on, the boot ROM reads the boot table (FCB) in block 0. It says where
HP's boot program is (page 768, which is block 12, and a second program at page
4736), how its pages are laid out, and where the list of bad blocks (DBBT) is.
`install` reads all of this from the calculator and leaves the table alone. It
writes the program where HP's boot program starts, in the same page layout:

- Each 2 KiB page is stored as 36 bytes of metadata (0xFF), then four parts of
  512 bytes, each followed by 52 bits of BCH code. The code corrects 4 wrong bits
  per part (BCH over GF(2^13)); the first part's code also covers the metadata.
  The last 2 bytes of the 2112-byte page are 0x00.
- The data byte that falls on byte 2048 of the page, where the factory marks
  bad blocks, is moved to metadata byte 34, and 0xFF is stored in its place. So
  the block doesn't look bad.
- The image starts with 1 KiB of 0xFF, then the `.imx` boot image, whose header
  (IVT) is at 0x400. The rest of the last block is filled with pages of 0xFF.

Linux uses a different layout for the same pages: 10 bytes of metadata and a
code that corrects 2 bits per part. `nanddump --noecc` and `nandwrite --noecc`
translate between the chip and that view bit by bit, the same way in both
directions. So `prime` computes HP's layout, translates it into Linux's view,
and writes it with `nandwrite`. (The Rust helper gets the bytes as they are on
the chip.) Before it writes, every install reads HP's
second, spare boot program from the calculator, which it never writes, and runs
it through the same code: at least 9 in 10 of its 175 pages must come out bit
for bit as they are on the chip. On a real backup, all 4093 pages of both boot programs did. The list
of bad blocks is read too: a bad block where the program goes is refused.

The boot table has a layout of its own (40 wrong bits per 128 bytes). It ends at
byte 1576 of its page, and HP filled the rest with zeros, also byte 2048, where
a bad block has its mark. So Linux treats blocks 0-3 as bad and never writes
them.

A program started from the flash finds the chip as the boot ROM left it after
reading the flash, not as after recovery mode over USB. The framework therefore
starts the USB clock (PLL3) itself, because the screen's clock comes from it.

### How U-Boot erases blocks 0-3

The helper Linux is started by U-Boot, from the same prinux release. When it
runs from USB, it uses its built-in settings and runs the command in
`bootcmd_mfg`, which starts Linux. For a restore of blocks 0-3, `prime` makes a
copy, `u-boot-scrub.imx` in the cache, in which `bootcmd_mfg` starts with
`nand scrub -y 0x0 0x80000;`. That command erases blocks even when they are
marked bad. The two settings for booting over a network are removed to make
room, since the calculator has no network. The rest of the file, its size and
its boot header stay the same. Afterwards `prime` reads Linux's boot messages:
if Linux still lists one of these blocks as bad, it stops, and nothing is
written.

### Why not prinux's own backup script

prinux comes with its own `backup_nand.uu`, but it starts Linux with a device
tree that contains `nand-on-flash-bbt`. With it, Linux writes a bad-block table
into the last blocks of the flash, over HP's data, before the backup even
starts. `prime` instead uses `imx6ull-14x14-prime-nobbt.dtb` from the same
release, which differs only in that one line. As a second check, `prime` stops
before reading anything if the kernel log says a table was written.

The helper Linux has no `reboot` command. To restart, `prime` asks the kernel
directly (`echo b > /proc/sysrq-trigger`). That uses the same watchdog reset as
the framework's restart, which came back in recovery mode on a real G2. After
the helper Linux it doesn't: the screen stays black and nothing shows up on
USB until RESET. Why is not known yet; Lefony OS saw the same after running
its own USB driver. So when `prime` needs recovery mode again in the middle of
a restore, it asks for the tweezers (or Esc and RESET) and waits.

Before it restarts, `prime` clears the two registers that Esc at the start sets
(SRC_GPR9 and bit 28 of SRC_GPR10, see "Recovery mode from the flash"). A
watchdog reset keeps them, so the boot ROM would head for recovery mode again
and hang there; without them it starts the program in the flash. On a real G2
(2026-12-18) the program from `prime install` then started right away, without
RESET. The helper Linux has no
`devmem` to write a register, so `prime` brings its own: `mem32`, a 2 KB
program in `tool/mem32` (`mem32 ADDRESS [VALUE]`), built by its `build.sh`
and sent along with the scripts. The tweezers choose recovery mode until
RESET, and no register changes that. The reset controller's registers, as the
helper Linux finds them, go into `~/.cache/hp-prime-g2/run/info.txt` as `diag:`
lines.

### Settings

| Variable | |
|---|---|
| `PRIME_UUU` | Path to `uuu`, if it is not on the `PATH` |
| `PRIME_SUDO` | `1`: run `uuu` with `sudo`; `0`: without. By default it uses `sudo` on macOS, unless you are root. On Linux, `uuu` without root needs udev rules: `uuu -udev` prints them |
| `PRIME_CACHE` | Folder for the helper Linux and the temporary parts; default `~/.cache/hp-prime-g2` |
| `PRIME_HELPER_IMAGE` | For `backup --rust`, to read only: an ELF file or `.imx` boot image of the Rust helper to start instead of the one built into `prime`, to try out a changed helper without reinstalling `prime`. While it is set, `prime` also takes a helper that runs already, of any build. Not for writing: `prime` does not write while it is set |

If macOS reports a disk that is not readable while the helper Linux runs, click
**Ignore**.

If a command stops halfway, the helper Linux usually keeps running on the
calculator. Run the same command again: `prime` sees the helper and uses it, no
recovery mode needed. Or press RESET for the HP firmware; then the next command
needs recovery mode again. A restore that was interrupted can simply be run
again: it writes the blocks that still differ.

## Troubleshooting

| What you see | Likely cause |
|---|---|
| `uuu` keeps waiting | The calculator is not in recovery mode: do step 2 again |
| `detach kernel driver failure (-3)` | `uuu` was started without `sudo` on macOS. `cargo run` does this for you |
| Green LED off, screen dark | The program did not start: check the upload output |
| The program freezes, and after 5 s the screen goes dark | A task ran too long without `.await`; the watchdog restarted the calculator into recovery mode. See the rules above |
| Red screen | A panic. The message says where. RESET, or Shift and then On |
| "Touchscreen: ..." | The touch chip did not answer; the framework tries again every second |
| "... blocks left to write: don't press RESET" | `prime install --rust` or `prime restore --rust` stopped half way. Check the cable and run the same command again |

The green LED goes on as soon as the program starts, before the screen.

## How it works

| File | |
|---|---|
| `src/lib.rs` | Start: memory, timer, interrupts, screen power, keypad; then your `main` |
| `src/boot.rs` | Header for the chip's boot ROM, including the DDR3 memory setup |
| `src/mmu.rs` | Memory map and caches. Embassy's atomics need this |
| `src/heap.rs` | The 64 MiB heap for `alloc` |
| `src/interrupts.rs` | GICv2 interrupt controller |
| `src/time.rs` | Embassy time driver on the GPT1 timer, 1 MHz |
| `src/system.rs` | Watchdog, restart into recovery mode, Esc at the start, Shift and On |
| `src/panic.rs` | The red panic screen |
| `src/display.rs` | Display controller, panel, backlight; `Display` and `Canvas` |
| `src/keypad.rs` | Key matrix and key names |
| `src/touch.rs` | Goodix touchscreen controller |
| `src/leds.rs` | The three LEDs |
| `src/gpio.rs`, `src/i2c.rs`, `src/pmic.rs` | Pins, I2C bus, power chip (it supplies the screen) |
| `src/python/` | MicroPython: configuration, build script, C library pieces |
| `macros/` | The `#[hp_prime_g2::main]` attribute |
| `memory.x` | Memory layout, used by the linker script from `aarch32-rt` |
| `tools/run.sh` | ELF to `.imx` boot image, then upload with `uuu` |
| `tool/` | The `prime` program for the computer: flash, backup, restore, install, compare |
| `tool/mem32/` | A tiny register tool for the helper Linux, which `prime` carries |
| `tool/protocol/` | What `prime` and the Rust helper say over USB, and the helper's command loop, tested on the computer |
| `helper/` | The Rust helper for `prime`'s `--rust`, which `prime` carries as `prime-helper.imx` |

Embassy has no HAL for the i.MX6ULL, so the framework brings its own small
drivers. `embassy-executor` supports the CPU through `platform-cortex-ar`.

### Recovery mode from the flash

After a start with the tweezers, the chip remembers the boot mode until the
next RESET, so a plain restart leads back to recovery mode. A program started
from the flash has to ask for it: `system::restart_into_recovery()` sets two
registers of the chip's reset controller (SRC_GPR9 and SRC_GPR10, like U-Boot's
`bmode` command) so that the boot ROM, after the restart, looks for an SD card
instead of the flash. The Prime has no card slot, so the boot ROM falls back to
recovery mode. RESET clears both registers, and the program in the flash starts
again.

Esc held at the start uses this. A hang still restarts the program in the
flash.

This works on a real G2 (2026-12-18). Lefony OS tried the same registers with
another value and got a black screen with no USB, every time. Their system ran
its own USB driver, and the helper Linux of `prime`, which also runs one, didn't
come back in recovery mode after its restart either. Programs made with this
framework leave USB alone. Should it ever fail, RESET starts the program again,
and the tweezers still lead to recovery mode.

### Turning off

The On key is not part of the keypad. It goes to the processor's power button
input (SNVS), where `system` reads it, and to the power chip (PF1550). Off
works like Linux's `snvs_poweroff`: the processor stops asking the power chip
for power (SNVS_LPCR: DP_EN and TOP). Before that, the power chip is told to go
fully off then rather than to standby, and to come on again with On, with the
settings Lefony OS uses on a G2 (PWRCTRL1 and PWRCTRL3, see `src/pmic.rs`). On
then starts the calculator like RESET: from the flash.

This works on a real G2 (2026-12-18, with `hello`). If the power doesn't go off
within two seconds, the program restarts instead. If it goes off and On doesn't bring it back, try
RESET, holding On for ten seconds, or plugging in the USB cable.

## Status

The drivers come from the `hello-embassy` project next to this one, where the
screen, keys, touchscreen, LEDs and Esc were tested on a real G2 on 2026-12-17.
The framework and its examples have so far been tested in a simulation of the
hardware on a Mac, which runs this code unchanged: all examples, Shift and
On, and the watchdog. For `python` the simulation uses MicroPython compiled for
the Mac; the parts that only exist on the calculator (MicroPython compiled for
the Cortex-A7, its assembly code for exceptions) were only checked by reading
the machine code. Starting from the flash was simulated too: Esc held at the
start, Esc later, a hang, and a short bounce.
Shift and On: Shift and then On, Shift held, On alone, On too late, On held
since the start, while Python runs, and switched off by the program and on
again. On a real G2, `hello` and `flight` run from the flash (2026-12-18 to 20).
For the other examples, no test on the calculator is recorded.

The `prime` tool was tested with a stand-in for `uuu` that runs its scripts
against a simulated flash chip, and its `uuu` scripts were checked with the
real `uuu -dry`. Its `flash` command creates the same images as `tools/run.sh`.
On a real G2, `backup` started the helper Linux and copied the whole flash, all
16 parts with matching checksums, in about 8 minutes. That first run then
failed at the restart, which led to the SysRq restart above. A later backup
recorded the chip ID from the fuses. `prime restore FILE --rewrite 3` then
worked: U-Boot erased block 3, Linux wrote it from the backup, and it read back
bit for bit. `--rewrite 0-3` then did the same for all four blocks, and
afterwards the HP system worked as before. The SysRq restart did restart the
calculator, but not into recovery mode.

`prime install` was tested against the simulated flash, loaded with the first
80 blocks of that real backup: install, install again, another program over it,
`restore` back to the HP firmware, a damaged boot table, and a spare boot
program in another format. Every page it wrote decodes without errors in a
separate decoder written for the test. On a real G2, `prime install hello`
wrote block 12 and read it back; as after `restore`, the screen then stayed
black until RESET. After RESET, `hello` started from the flash, and Shift and
then On turned the calculator off; On turned it on again. Esc held while
pressing RESET led to recovery mode, and the next program could be uploaded
without tweezers. Since `prime` clears SRC_GPR9 and SRC_GPR10 before its
restart (with `mem32`), a program installed after Esc and RESET starts right
away, without RESET.

`prime backup --rust` works on a real G2 (2026-12-18): the Rust helper came
up on USB, read the whole flash, and `prime compare` found the backup bit for
bit the same as one made a few minutes later with the helper Linux; the chip
ID it reads from the fuses matched too. On the computer, the helper's own
command loop (from `tool/protocol`) runs behind a stand-in for USB and sends
pages of the real backup. Blocks that can't be read, blocks damaged on the
way, wrong answers, a helper of another version and a flash chip other than
the G2's are reported. How `prime` queues, stops and restarts USB transfers
was tested against stand-ins for the endpoints.

The Rust helper can also erase and write the flash (step 2 of `PLAN.md`). On a
real G2 (2026-12-19) it wrote an empty block, read it back exactly and erased it
again, and a backup made afterwards was bit for bit the same as the one before.
`install --rust` and `restore --rust` were tested on the computer first, against
a stand-in for the flash chip, with the cable pulled before each USB transfer
in turn. Then on the same G2 (2026-12-19 and 20): `install --rust hello` put
`hello` into the flash, where it started, and `restore --rust` brought back the
program from before. With the cable pulled, once while reading and once while
writing, the helper ran on from the battery, and the same command finished the
work. After all that, the whole flash was bit for bit the same as before. Then
`restore --rust` erased and wrote the four copies of the boot table, blocks 0-3,
one at a time, and again the whole flash was the same afterwards (2026-12-20).
Pulling the cable during that was tested only on the computer. At last it put
HP's boot program back (`--only 12-13`), from which the HP system started, and
then the program from before. The helper writes only right after `prime`
unlocked it with the calculator's chip ID, one command at a time; `prime backup
--rust` never does.

## Sources and licenses

- Linux for the Prime G2 by Wenting Zhang (zephray): pins, key matrix,
  touchscreen, display timing, panel commands. His
  [U-Boot port](https://github.com/zephray/uboot-imx-pne/tree/imx_v2018.03_4.14.98_2.0.0_ga/board/hp/mx6ull_prime):
  DDR3 settings
- [Lefony OS](https://github.com/maikopruett/Lefony-OS/tree/main/hardware/prime_g2):
  register dumps from a real G2, power chip and recovery-mode hints
- LED pins: [Jean-Baptiste Boric on TI-Planet](https://tiplanet.org/forum/viewtopic.php?t=22127&p=238188)
- [ILI9322 datasheet](https://www.df.lth.se/~triad/krad/dlink-dir-685/ILI9322DS_V1.12.pdf)

Only hardware facts were taken from these; the code is new.

The examples use [tpt-symbolic](https://github.com/tpt-solutions/tpt-symbolic)
and [embedded-gui](https://github.com/leftger/embedded-gui) (both MIT or
Apache-2.0). The `python` feature includes [MicroPython](https://github.com/micropython/micropython)
(MIT, see `src/python/micropython/LICENSE`).
