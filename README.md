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
- **restart with Esc**, a **watchdog** that restarts a program that hangs, and a
  **panic screen** that shows the error message
- optionally **MicroPython**, to run Python programs (`--features python`)

The program is loaded into RAM over USB. Nothing is written to the calculator's
flash: a press on RESET always brings back the normal HP firmware.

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

**The next upload does not need the tweezers.** Press **Esc** on the
calculator first, then run `cargo run --release --example <name>`. Esc restarts
the calculator into recovery mode, where it waits for the next upload. Press Esc
*before* starting `cargo run`: while a program is running, the computer still
sees the recovery-mode device, so `uuu` would not wait for the restart.

This keeps working until the calculator loses power or you press RESET. After
that, step 2 is needed again.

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

`hp_prime_g2::system` has `restart()`, `set_esc_restarts(bool)`,
`set_watchdog_timeout(seconds)` and `feed_watchdog()`. `display::Canvas` is a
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
- **Esc is taken.** Pressing Esc restarts into recovery mode, for the next
  upload. A program that needs Esc can switch this off with
  `system::set_esc_restarts(false)`; then only a hang or panic leads back.
- **A panic** shows a red screen with the message. Esc restarts from there.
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

## Troubleshooting

| What you see | Likely cause |
|---|---|
| `uuu` keeps waiting | The calculator is not in recovery mode: press Esc, or do step 2 again |
| `detach kernel driver failure (-3)` | `uuu` was started without `sudo` on macOS. `cargo run` does this for you |
| `LIBUSB_ERROR_TIMEOUT` | Esc was pressed after `cargo run` started: press Esc, then run it again |
| Green LED off, screen dark | The program did not start: check the upload output |
| The program freezes, and after 5 s the screen goes dark | A task ran too long without `.await`; the watchdog restarted the calculator into recovery mode. See the rules above |
| Red screen | A panic. The message says where. Esc restarts |
| "Touchscreen: ..." | The touch chip did not answer; the framework tries again every second |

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
| `src/system.rs` | Watchdog, restart into recovery mode, Esc |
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

Embassy has no HAL for the i.MX6ULL, so the framework brings its own small
drivers. `embassy-executor` supports the CPU through `platform-cortex-ar`.

## Status

The drivers come from the `hello-embassy` project next to this one, where the
screen, keys, touchscreen, LEDs and Esc were tested on a real G2 on 2026-12-17.
The framework and its examples have so far been tested in a simulation of the
hardware on a Mac, which runs this code unchanged: all examples, Esc, and the
watchdog. For `python` the simulation uses MicroPython compiled for the Mac; the
parts that only exist on the calculator (MicroPython compiled for the Cortex-A7,
its assembly code for exceptions) were only checked by reading the machine
code. Nothing has run on a real calculator yet.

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
