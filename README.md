# hp-prime-g2: bare-metal Rust framework for the HP Prime G2 calculator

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
program on the calculator, `prime install` puts it into the flash, and with a
backup it puts the HP firmware back (see "The prime tool").

Only for the **G2** (model 2AP18AA, NXP i.MX6ULL, Cortex-A7). The older G1 has a
completely different processor.

hp-prime-g2 is an independent project, not affiliated with or endorsed by HP
Inc. HP and HP Prime are trademarks of HP Inc.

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

**The next upload** needs recovery mode again: step 2 with the tweezers. There
is a way without them: hold **Esc**, press RESET, and keep holding Esc. The
calculator then goes to recovery mode instead of starting. This works:

- with a program made with this framework in the flash (`prime install`): keep
  holding Esc for two seconds
- with the HP system, once `prime` has added the Esc check to it (`prime esc`):
  keep holding Esc until the green LED lights up

See "The prime tool". "A new calculator" there goes through it step by step.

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
| `lichen` | A board game on hexagonal cells, for two or against the computer (three levels), with a finger or the keys. The computer thinks while the screen goes on |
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
- `lichen`: two lichens, Moss (green) and Rust (orange), spread over a stone. In
  the menu, Up and Down choose a line, Left and Right change it: a friend or the
  computer (easy, medium, hard), your side and one of five stones. Enter starts.
  Choose one of your patches, then a free cell. Next to the patch (a dot) it
  grows: the old patch stays. Two cells away (a ring) it leaps: the old cell is
  free again. All patches of the other side that touch the new one become yours.
  When the side to move can't, the other one gets the cells that are still free,
  and whoever has more wins. After 40 leaps in a row the game ends too. Play with
  a finger or with the arrows and Enter; Esc lets go of a patch or opens the
  menu, Backspace takes a move back. The green LED means Moss's turn, the red one
  Rust's, and blue that the computer is thinking (1.5 seconds at most).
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
| `prime backup [FILE]` | Copies the calculator's whole flash memory (NAND, 512 MiB) into one file: the HP firmware, settings, your programs and data |
| `prime restore FILE` | Writes such a backup back to the calculator: only the blocks that differ, after asking |
| `prime install [EXAMPLE \| FILE \| BACKUP] [--ask]` | Puts a program into the flash, in place of HP's boot program, so that the calculator starts it by itself after RESET. With a backup: puts the HP system back, with the Esc check. Doesn't ask first, unless `--ask` |
| `prime esc [--ask]` | Adds the Esc check to the HP system in the flash: Esc held while it starts then leads to recovery mode, without tweezers |
| `prime compare OLD NEW` | Compares two backup files and says whether they hold the same. Needs no calculator |
| `prime version` | Says which helper `prime` carries (see "The helper"), and whether it may write with it. Needs no calculator |

Install it from this folder, and again after any change to the sources:

```sh
sh tool/install.sh
```

It builds `prime` from nothing, in `target/prime-install`, and installs it as
`cargo install` does. Only a `prime` installed so writes to the calculator's
flash: `install`, `esc` and `restore` check first that it was built from the
sources as they are now, and if not, they say what to do. The other commands
also run without installing: `cd tool && cargo run --release -- backup`.

Every command but `compare` and `version` needs the calculator in recovery mode
(black screen): use the tweezers as in step 2 above, or hold Esc while pressing
RESET once a program of yours, or the HP system with the Esc check, is in the
flash. `prime` uses `uuu` like `cargo run` does, so on macOS it asks for your
password.

At the end of `backup`, `restore`, `install` and `esc`, `prime` restarts the
calculator and says what it sees. What comes next depends on how you got to
recovery mode:

- **With Esc:** the HP system (or the installed program) starts by itself. The
  next command needs recovery mode again.
- **With the tweezers:** the calculator goes back to recovery mode, and the
  screen stays black. You can run the next command right away. RESET starts the
  program in the flash.

### A new calculator

A calculator with HP's software as it came needs the tweezers once. After these
steps, Esc does their job. The Esc check works on a real G2, where `prime
install` had put it in. The `prime esc` of step 4 puts in the same check, but
has run only on the computer so far (see "Status").

1. Install `uuu` ("Running an example", step 1) and `prime` (above).
2. Get to recovery mode with the tweezers ("Running an example", step 2).
3. Run `prime backup`, and keep the file: it brings HP's program back if
   something goes wrong. At the end the calculator goes back to recovery mode by
   itself, so don't press RESET yet.
4. Run `prime esc`. It adds the Esc check to the HP system in the flash (see
   "The Esc check in the HP system"). If it doesn't find the calculator, repeat
   step 2 first.
5. Press RESET: the HP system starts.

From then on, hold Esc, press RESET, and keep holding Esc until the green LED
lights up. The calculator is then in recovery mode, ready for any command of
`prime`. Two things take the check out again:

- **An update of HP's firmware:** repeat the steps, from step 2 on.
- **`prime restore` with the backup from step 3**, which was made before the
  check was there. To put the HP system back later, use `prime install` with
  that backup: it adds the check.

### Backup

```sh
prime backup
```

This writes `hp-prime-backup-<date>-<time>.bin`, 528 MiB in size, in about 4
minutes. It holds the 4096 blocks of 128 KiB, plus the 64 spare bytes of each
2 KiB page, exactly as they are on the chip: with no error correction applied,
bad blocks included. The first 4 KiB are a text header: `head -c 4096 FILE`
shows the date, the sizes, the SHA-256 of the data and the chip's ID. Nothing
is written to the calculator.

Make a backup once and keep it somewhere safe. To check it, make a second one
and compare the two:

```sh
prime compare first.bin second.bin
```

`compare` reads only the two files and checks each against its SHA-256. It
compares them block by block, counts the pages that differ in one or two bits
only (normal for raw reads, see "Restore"), lists the blocks that differ
beyond that, and ends with a verdict. If blocks differ, it ends with an error
status. If the HP system ran between the two backups, it may have changed a few
blocks.

### The helper

The boot ROM can load programs into RAM but cannot read the flash. So `backup`,
`restore`, `install` and `esc` first start a small program on the calculator,
the helper. It is made with this framework (`helper/`) and built into `prime`.
Like `prime flash`, `prime` loads it into RAM through recovery mode. It then
talks to `prime` over USB: it reads the flash raw, block by block, and erases
and writes the blocks that `prime` tells it to.

- **Its screen** shows what it is doing, and any error. If something goes
  wrong, the screen may say more than `prime`.
- **If a command stops halfway,** the helper usually keeps running, and the same
  command uses it again, with no recovery mode needed. Or press RESET: the
  calculator then starts the program in its flash. But don't if the screen says
  that blocks are left to write (see "What `prime` writes").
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
- **Only the G2's flash chip:** the backup file holds the bytes of a page in an
  order that depends on the chip (see "How `prime install` writes the flash").
  `prime` knows that order only for the G2's Hynix H27U4G8F2DTR (ID
  `ad dc 90 95`, 4096 blocks of 64 pages of 2048 + 64 bytes). With any other
  chip it stops before it reads anything.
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

This reads the flash and compares it with the backup, block by block. It lists
the blocks that differ, and writes nothing. Right after a backup, it should
find no differences. The helper keeps running, so the restore itself then needs
no recovery mode:

```sh
prime restore hp-prime-backup-2026-12-18-1430.bin
```

Before it writes, it asks. If you type `yes`, it erases and writes only the
blocks that differ, and reads them back to check.

- **Another calculator:** a backup from another calculator is refused, because
  the chip ID (from the processor's fuses) differs and the backup holds that
  calculator's data. `--other-calculator` allows it. Blocks 0-7, this
  calculator's own tables for the boot ROM, stay as they are in any case.
- **One or two changed bits** in a page are normal for flash memory. The
  firmware's error correction fixes them, so the restore leaves such pages alone.
- **`--only 12-13`** writes no other blocks, and **`--skip 20,30-31`** leaves
  blocks as they are. If that would leave a boot program in pieces, the restore
  warns before it asks.
- **`--rewrite 14`** writes blocks even if they are the same as in the backup.

### Install

`install` puts a program into the flash. After RESET the calculator starts it by
itself, with no computer:

```sh
prime install hello
```

It builds the example (or takes an `.imx` or ELF file) and starts the helper.
From the calculator it reads where the program goes and in which format, and
checks that format (see below). Then it says which blocks it will write and
what is in them now, and goes on without asking: it erases and writes them,
reads them back to check, and restarts the calculator. A small program needs
one block of 128 KiB; `python` needs two. With `--ask`
(`prime install hello --ask`) it asks first and writes only if you type `yes`.

Make a backup with `prime backup` first, if you don't have one yet: it is the
only way back to the HP system.

- **What changes:** only the first blocks of HP's boot program, from block 12
  on. The boot table, the list of bad blocks and HP's data, settings and
  programs stay as they are. The HP system can't start until you restore it.
- **The way back** to the HP system, in recovery mode, with a backup made before
  the install: `prime install BACKUP` puts HP's boot program back, with the Esc
  check (see below), and leaves HP's data as it is now. `prime restore BACKUP`
  makes everything as it was in the backup, so without the check.
- **Recovery mode** with a program in the flash: hold Esc, press RESET and keep
  holding Esc for two seconds (see "Recovery mode from the flash"). The
  tweezers always work, because the boot ROM checks them before it reads the
  flash.
- **Another program:** run `install` again; it replaces the one there. The same
  program again changes nothing.
- **Nothing read is kept:** what `install` reads from the calculator is only
  used for the checks before writing.

### The Esc check in the HP system

HP's own program doesn't look at Esc when it starts, so from the HP system only
the tweezers lead to recovery mode. `prime` can add a small check to it, with
one of these commands:

```sh
prime esc                  # to the HP system that is in the flash
prime install BACKUP       # if a program of yours is in the flash instead
```

The second one takes HP's boot program from the backup. HP's data and yours
stay as they are now. Both commands need recovery mode, so from the HP system
it takes the tweezers one last time. If you don't have a backup yet, make one
first, with `prime backup`: the tweezers once are enough for both (see "A new
calculator"). From then on:

**Hold Esc, press RESET, and keep holding Esc until the green LED lights up.**

This takes a few seconds, because HP's program is loaded first. The screen stays
black, and the calculator is in recovery mode. RESET without Esc ends that. If
Esc isn't held, the HP system starts as always.

- **What changes:** two pages of 2 KiB, both in block 12. The check is 452 bytes
  of machine code (`tool/esc-check/main.rs`). It goes into 4 KiB that HP left
  empty, and the header of HP's program now names it as the place to start. It
  puts back every register it changed, then goes on to HP's first instruction.
- **Only HP's program:** `prime` adds the check only to a program that is laid
  out as HP's on the G2. If it is another version than the one the check was
  made for, `prime` says so.
- **Why a backup first:** `prime esc` changes HP's program right in the flash,
  and saves nothing on the computer. Should the calculator lose power while the
  block is written, only a backup brings HP's program back.
- **After an update of HP's firmware** the check is gone, because the update
  writes a new boot program. Make a new backup then, as an older one holds the
  older HP system, and run `prime esc` again, as with a new calculator. Until
  that is done, recovery mode takes the tweezers.
- **If the HP system doesn't start with the check:** hold Esc as above, or use
  the tweezers, and run `prime restore BACKUP --only 12`, with a backup of the
  same HP version. It puts HP's program back as it was, and leaves all else
  alone. The same command takes the check out again, if you don't want it any
  more. A backup made while the check is there has it too.

### What `prime` writes

`restore`, `install` and `esc` write in the same careful way:

- **Only when told to.** The helper erases and writes only right after `prime`
  unlocked it with the calculator's chip ID, one command at a time. `backup`
  never does that.
- **Only blocks that differ.** The helper erases a block, writes it, and checks
  every page. Then `prime` reads the block back and compares it: every bit has
  to be the same. If not, the block is written once more, and if that fails
  too, `prime` stops and says what to do.
- **Never a bad block:** neither blocks with a bad-block mark, now or in the
  backup, nor blocks in the boot ROM's list of bad blocks. The restore names
  those that differ.
- **The boot table, blocks 0-3:** at power-on, the processor finds the program
  to start through a table (the FCB), stored four times in blocks 0-3. The
  calculator needs one of these copies to start, most likely the one in block 0
  or 1. `install` and `esc` never write them. `restore` writes those that
  differ: after all other blocks, one at a time, and each only while the
  calculator has a good copy that it can start from instead. The backup has to
  be this calculator's, and its table has to say the same as the one on the
  calculator. If something is not as it should be, the restore writes nothing,
  and says why. `--skip 0-3` leaves those blocks as they are.
- **If it stops halfway,** because the cable was pulled for example: don't press
  RESET. The helper keeps running on the calculator's battery, and its screen
  says in red how many blocks are left to write. Plug the cable in again and
  run the same command: it compares first, and writes what still differs. Until
  then, the helper refuses to restart the calculator, whatever other command
  of `prime` you run.
- **If the calculator no longer starts:** recovery mode with the tweezers always
  works, since the boot ROM checks them before it reads the flash. Then
  restore the backup.

### When `prime` can't go on

`prime` stops rather than guess. These faults of the flash it does not repair:

- The calculator's own boot table can't be read, or says something else than the
  one in the backup.
- One of blocks 0-3 holds something that is neither a copy of the table nor
  erased, or the copies in blocks 0 and 1 are both damaged.
- The helper can't read a block, or can't write one that a program needs.

The calculator is not lost then. The boot ROM can't be overwritten, so recovery
mode with the tweezers always works, and `prime flash` runs programs from RAM
whatever the flash holds.

First do what the error says, and run the same command once more from a fresh
start: RESET, recovery mode. If it ends the same way, keep the output and take a
photo of the calculator's screen. If only blocks 0-3 are in the way, `--skip`
with the blocks that the error names restores all the others.

The last resort is the older `prime`, which did all this with a small Linux on
the calculator (up to commit `cace871`). It checks less: if one of blocks 0-3
differs from the backup, it erases that block, whatever is in it, and writes it
as it is in the backup. So use it only with a backup of this same calculator,
and not with one that `prime` called damaged. In the folder of this repository:

```sh
git worktree add ../prime-with-linux cace871
cd ../prime-with-linux/tool
cargo run --release -- restore BACKUP --dry-run
cargo run --release -- restore BACKUP
```

Give `BACKUP` with its full path. Each of the two restores needs recovery mode
first. The first one only compares. It also downloads the Linux (35 MiB), if it
is not in `~/.cache/hp-prime-g2` yet. The second one asks before it writes. For
blocks 0-3 it restarts the calculator once more, and then asks for recovery
mode again. The README.md in that folder describes it in full. If git does not
know the commit, take the one before `tool/mem32` was removed
(`git log --oneline -- tool/mem32`). Afterwards,
`git worktree remove ../prime-with-linux` deletes the folder again.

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

Before it writes, every install reads HP's second, spare boot program from the
calculator, which it never writes, and runs it through the same code: at least 9
in 10 of its 175 pages must come out bit for bit as they are on the chip. On a
real backup, all 4093 pages of both boot programs did. The list of bad blocks is
read too: a bad block where the program goes is refused.

Backup files hold the pages in another order, the one Linux gives them
(`nanddump --noecc --oob`), because the first backups were made with Linux. It
uses a different layout for the same pages: 10 bytes of metadata and a code that
corrects 2 bits per part. `prime` translates between the chip and that view bit
by bit, the same way in both directions (`tool/src/nand.rs`).

The boot table has a layout of its own (40 wrong bits per 128 bytes). It ends at
byte 1576 of its page, and HP filled the rest with zeros, also byte 2048, where
a bad block has its mark. So blocks 0-3 look bad, although they are not.

A program started from the flash finds the chip as the boot ROM left it after
reading the flash, not as after recovery mode over USB. The framework therefore
starts the USB clock (PLL3) itself, because the screen's clock comes from it.

### How the helper restarts the calculator

At the end, the helper restarts the calculator with the chip's watchdog. Before
that it clears the two registers that Esc at the start sets (SRC_GPR9 and bit 28
of SRC_GPR10, see "Recovery mode from the flash"). A watchdog reset keeps them,
so the boot ROM would head for recovery mode again, and after a program that
used USB it hangs there with a black screen. Without them it starts the program
in the flash right away. The tweezers choose recovery mode until RESET, and no
register changes that: after them, the calculator goes back to recovery mode
(seen on a real G2 on 2026-12-20), and only RESET starts the program in the
flash.

### Settings

| Variable | |
|---|---|
| `PRIME_UUU` | Path to `uuu`, if it is not on the `PATH` |
| `PRIME_SUDO` | `1`: run `uuu` with `sudo`; `0`: without. By default it uses `sudo` on macOS, unless you are root. On Linux, `uuu` without root needs udev rules: `uuu -udev` prints them |
| `PRIME_CACHE` | Folder for working files; default `~/.cache/hp-prime-g2`. `prime` makes a folder `run` in it for the helper's image, and empties that folder each time |
| `PRIME_HELPER_IMAGE` | For `backup`, to read only: an ELF file or `.imx` boot image of the helper to start instead of the one built into `prime`, to try out a changed helper without reinstalling `prime`. While it is set, `prime` also takes a helper that runs already, of any build. Not for writing: `prime` does not write while it is set |

## Troubleshooting

| What you see | Likely cause |
|---|---|
| `uuu` keeps waiting | The calculator is not in recovery mode: do step 2 again |
| `detach kernel driver failure (-3)` | `uuu` was started without `sudo` on macOS. `cargo run` does this for you |
| Green LED off, screen dark | The program did not start: check the upload output |
| The program freezes, and after 5 s the screen goes dark | A task ran too long without `.await`; the watchdog restarted the calculator into recovery mode. See the rules above |
| Red screen | A panic. The message says where. RESET, or Shift and then On |
| "Touchscreen: ..." | The touch chip did not answer; the framework tries again every second |
| "... blocks left to write: don't press RESET" | `prime install`, `prime esc` or `prime restore` stopped half way. Check the cable and run the same command again |
| On doesn't turn the calculator on again | Hold On for two or three seconds. If that doesn't help, plug in the USB cable and press RESET. Programs built until 2026-12-20 need that. Build and install yours again, then a short press is enough. See "Turning off" |
| The HP system starts although Esc is held | It has no Esc check (any more): `prime esc`, with the tweezers once. Or Esc was let go too early: hold it until the green LED lights up |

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
| `tool/` | The `prime` program for the computer: flash, backup, restore, install, esc, compare |
| `tool/esc-check/` | The Esc check that `prime` adds to HP's boot program: its source, and the machine code made from it |
| `tool/protocol/` | What `prime` and the helper say over USB, and the helper's command loop, tested on the computer |
| `helper/` | The helper, which `prime` starts on the calculator and carries as `prime-helper.imx` |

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

Esc held at the start uses this, and so does the Esc check that `prime` adds to
the HP system. A hang still restarts the program in the flash.

This works on a real G2 (2026-12-18). Lefony OS tried the same registers with
another value and got a black screen with no USB, every time. Their system ran
its own USB driver. So did the small Linux that `prime` used at first, and it
didn't come back in recovery mode after its restart either. Programs made with
this framework leave USB alone. Should it ever fail, RESET starts the program
again, and the tweezers still lead to recovery mode.

### Turning off

The On key is not part of the keypad. It goes to the processor's power button
input (SNVS), where `system` reads it, and to the power chip (PF1550). Off
works as in HP's firmware, and like Linux's `snvs_poweroff`: the processor stops
asking the power chip for power (SNVS_LPCR: DP_EN and TOP), and the chip then
switches off everything but that input. On makes the processor ask again, and
the calculator starts like after RESET: from the flash. If the power doesn't go
off within two seconds, the program restarts instead.

A short press on On is enough, as with the HP system. The processor would want
it down for half a second, so every program sets that to 50 ms when it starts
(ON_TIME in SNVS_LPCR). It then takes about a second until the screen shows
something. The HP system is back faster, and where it was: it doesn't turn off
at first, but sleeps for up to three days.

**Programs built until 2026-12-20 want On held for two or three seconds.** They
leave that time as it is. On battery they also tell the power chip to go one
step further, to its state CORE_OFF, as Lefony OS does. There it no longer
notices that the processor asks for power, and RESET does nothing either, as the
processor has none. Two things bring the chip back, says the data sheet (NXP's
for the PF1510, the same chip without a battery charger): On held for more than
a second, or the USB cable. Every program now clears the two settings that lead
to CORE_OFF when it starts (`src/pmic.rs`). HP's firmware doesn't use them
either.

Turning off and on again worked on a real G2: with `hello` on 2026-12-18, and
with `lichen` on 2026-12-20, on battery and with a short press.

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
again. So was what On does once the power is off: a bounce, a short press and a
long one, on battery and with the USB cable in, as NXP's documents say. On a
real G2, `hello`, `flight` and `lichen` run from the flash (2026-12-18 to 20).
For the other examples, no test on the calculator is recorded.

The `prime` tool was tested on the computer first. The helper's own command loop
(from `tool/protocol`) runs there against a stand-in for the flash chip, and
`backup`, `restore` and `install` run against that, also with the cable pulled
before each USB transfer in turn. Blocks that can't be read or written, blocks
damaged on the way, wrong answers, a helper of another version and a flash chip
other than the G2's are reported. How `prime` queues, stops and restarts USB
transfers was tested against stand-ins for the endpoints. The `flash` command
creates the same images as `tools/run.sh`.

Then it ran on a real G2 (2026-12-18 to 20):

- `backup` copied the whole flash in about 4 minutes. The file was bit for bit
  the same as one made with the small Linux that `prime` used at first. The chip
  ID matched too.
- `write-test`, a command made for this, wrote an empty block, read it back
  exactly and erased it again. A backup made afterwards was the same as before.
- `install hello` put `hello` into the flash, where it started, and `restore`
  brought back the program from before. With the cable pulled, once while
  reading and once while writing, the helper ran on from the battery, and the
  same command finished the work. After all that, the whole flash was bit for
  bit the same as before.
- `restore` erased and wrote the four copies of the boot table, blocks 0-3, one
  at a time, and again the whole flash was the same afterwards. Pulling the
  cable during that was tested only on the computer.
- `restore --only 12-13` put HP's boot program back, from which the HP system
  started.

For these runs, the commands still needed the option `--rust`: without it, they
used the small Linux. That is gone now, and `--rust` is accepted but does
nothing. The helper stayed the same, and `prime` writes in the same way: on a
model of the flash, both versions erased and wrote the same pages in the same
order. Without Linux, the three commands then ran on the G2 once more
(2026-12-20): `backup` read the same flash contents as before, bit for bit,
`install hello` put `hello` into the flash, where it started, and `restore`
brought back the program from before. Since then the helper has changed only in
how it sets up the On key, and `write-test` passed again with it.

The Esc check for the HP system works on a real G2 (2026-12-20). `prime install`
with a backup put the HP system with the check into the flash, where it started,
and Esc then led from there to recovery mode, without the tweezers. `prime esc`
has run only on the computer so far.

Before that, the check's machine code ran in an emulator of the processor, in
hundreds of cases: Esc held, not held, and let go in between. HP's whole boot
program ran there too, and did exactly the same with the check as without it, up
to the point where it waits for a chip that the emulator doesn't have. On a
model of the flash, filled from a real backup, `prime install BACKUP` and `prime
esc` changed only the two pages in HP's program, also when the cable was pulled
half way, and `prime restore` brought the original back.

## Sources and licenses

- Linux for the Prime G2 by Wenting Zhang (zephray): pins, key matrix,
  touchscreen, display timing, panel commands. His
  [U-Boot port](https://github.com/zephray/uboot-imx-pne/tree/imx_v2018.03_4.14.98_2.0.0_ga/board/hp/mx6ull_prime):
  DDR3 settings
- [Lefony OS](https://github.com/maikopruett/Lefony-OS/tree/main/hardware/prime_g2):
  register dumps from a real G2, power chip and recovery-mode hints
- LED pins: [Jean-Baptiste Boric on TI-Planet](https://tiplanet.org/forum/viewtopic.php?t=22127&p=238188)
- [ILI9322 datasheet](https://www.df.lth.se/~triad/krad/dlink-dir-685/ILI9322DS_V1.12.pdf)
- The On key and turning off, from NXP: data sheets of the
  [PF1510](https://www.farnell.com/datasheets/2645826.pdf) (the PF1550 without a
  battery charger) and the
  [i.MX6ULL](https://www.farnell.com/datasheets/2211843.pdf), and the
  [i.MX RT1060's manual](https://www.pjrc.com/teensy/IMXRT1060RM_rev3.pdf), which
  describes the same power button input

Only hardware facts were taken from these; the code is new.

The examples use [tpt-symbolic](https://github.com/tpt-solutions/tpt-symbolic)
and [embedded-gui](https://github.com/leftger/embedded-gui) (both MIT or
Apache-2.0). The `python` feature includes [MicroPython](https://github.com/micropython/micropython)
(MIT, see `src/python/micropython/LICENSE`).

hp-prime-g2 itself is under the MIT license, see [LICENSE](LICENSE).
