//! Write a Python program on the calculator and run it, with MicroPython.
//!
//! cargo run --release --example python --features python
//!
//! At the start it runs a program that shows some of what Python can do:
//! large integers, digits of pi, primes, a generator, a class, an exception
//! and a sine wave. Any key then opens the editor, with that program. Letters
//! come with ALPHA (twice: stays on), symbols from the bar at the bottom,
//! Shift+Enter or the Run button runs the program, and Esc stops it. Help
//! shows all keys. The program is lost on restart: it only lives in RAM.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::{string::String, vec::Vec};
use core::mem;

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Duration, Instant, Timer};
use embedded_graphics::{
    mono_font::{
        MonoTextStyle, MonoTextStyleBuilder,
        ascii::{FONT_6X10, FONT_7X13},
    },
    pixelcolor::Rgb888,
    prelude::*,
    primitives::{Line, PrimitiveStyle, Rectangle},
    text::{Alignment, Text},
};
use hp_prime_g2::{
    Board, Spawner,
    display::{Canvas, Display},
    keypad::{Key, Keypad, Keys},
    python::Python,
    touch::Touch,
};

/// The program that runs at the start, and is in the editor after it.
const FIRST_PROGRAM: &str = r#"# Python on the HP Prime G2: MicroPython.
# Change the program, then Shift+Enter runs
# it. Esc stops it, Help shows all keys.

import math

print("Hello from Python on the Prime G2!")
print()

# Integers can be as large as memory allows.
print("2**100 =", 2**100)

def factorial(n):
    result = 1
    for i in range(2, n + 1):
        result *= i
    return result

print("30! =", factorial(30))

# 40 digits of pi, with integers only:
# pi = 16 atan(1/5) - 4 atan(1/239)
def atan_inv(x, one):
    total = term = one // x
    n, sign = 3, -1
    while term:
        term //= x * x
        total += sign * (term // n)
        n, sign = n + 2, -sign
    return total

one = 10 ** 50
a = atan_inv(5, one)
b = atan_inv(239, one)
digits = str((16 * a - 4 * b) // 10 ** 10)
print("pi =", digits[0] + "." + digits[1:])

# The sieve of Eratosthenes.
def primes(limit):
    sieve = [True] * limit
    for i in range(2, int(limit ** 0.5) + 1):
        if sieve[i]:
            for j in range(i * i, limit, i):
                sieve[j] = False
    return [n for n in range(2, limit)
            if sieve[n]]

print("primes:", *primes(50))

# A generator: the Fibonacci numbers.
def fibonacci():
    a, b = 0, 1
    while True:
        yield a
        a, b = b, a + b

numbers = fibonacci()
first = [next(numbers) for _ in range(14)]
print("fibonacci:", *first)

# A class for exact fractions.
def gcd(a, b):
    while b:
        a, b = b, a % b
    return a

class Fraction:
    def __init__(self, n, d):
        g = gcd(n, d)
        self.n, self.d = n // g, d // g

    def __add__(self, o):
        n = self.n * o.d + o.n * self.d
        return Fraction(n, self.d * o.d)

    def __str__(self):
        return f"{self.n}/{self.d}"

x = Fraction(1, 3) + Fraction(1, 6)
print("1/3 + 1/6 =", x)
h = Fraction(0, 1)
for n in range(1, 11):
    h += Fraction(1, n)
print("1 + 1/2 + ... + 1/10 =", h)

# Errors are exceptions.
try:
    print(1 / 0)
except ZeroDivisionError as error:
    print("1/0:", error)

# Floats: a sine wave, x in degrees.
print()
for deg in range(0, 361, 45):
    y = math.sin(deg * math.pi / 180)
    bar = " " * round(12 + 12 * y)
    print(f"{deg:3} |{bar}*")
"#;

enum Input {
    /// A key that went down, and all keys that are down with it.
    Key(Key, Keys),
    /// A finger that touched the screen.
    Tap(Point),
}

static INPUT: Channel<CriticalSectionRawMutex, Input, 8> = Channel::new();

const BACKGROUND: Rgb888 = Rgb888::new(16, 20, 28);
/// The code area, in the 7x13 font.
const CODE_TOP: i32 = 14;
const CODE_ROWS: usize = 13;
const CODE_COLUMNS: usize = 45;
/// How far Shift+Up and Shift+Down move: a screen, minus one line.
const PAGE: isize = CODE_ROWS as isize - 1;
/// The bar of symbols: two rows of ten buttons.
const BAR_TOP: i32 = 196;
const CELL: Size = Size::new(32, 22);
const BAR: [[&str; 10]; 2] = [
    ["(", ")", "[", "]", "{", "}", ":", "=", "\"", "'"],
    ["_", "#", "<", ">", "%", "!", ",", "Tab", "Run", "Run"],
];
/// The output, in the 6x10 font.
const OUTPUT_ROWS: usize = 21;
const OUTPUT_COLUMNS: usize = 53;

const HELP: &str = "\
Keys in the editor
 ALPHA, then a key   a to z
 ALPHA twice         a to z until ALPHA again
 Shift + letter      A to Z
 0-9 + - * / . ,     as printed      x,t,n   x
 ( )                 (               Shift ( )   )
 x^y                 **              Space   space
 Enter               new line        Shift . =
 Backspace           delete
 Arrows              move the cursor
 Shift Up/Down       a page up or down
 Shift Enter or Run  run the program
 Bar at the bottom   symbols, Tab: 4 spaces

While the program runs, Esc stops it. Esc at any
other time restarts the calculator, and the
program is lost: it only lives in RAM.

Help: back";

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    spawner.spawn(read_keys(board.keypad).unwrap());
    spawner.spawn(read_taps(board.touch).unwrap());

    let mut display = board.display;
    let mut canvas = Canvas::new();
    let mut python = Python::new();
    let mut editor = Editor::new(FIRST_PROGRAM);
    let mut run_now = true;
    loop {
        if run_now {
            run(&mut python, &editor.text(), &mut display);
            // The other tasks did not run meanwhile. A key that is still down,
            // such as the Esc that stopped the program, would now show up as a
            // new press within 20 ms and leave the output at once. Drop those.
            Timer::after_millis(100).await;
            while INPUT.try_receive().is_ok() {}
            INPUT.receive().await;
        }
        editor.draw(&mut canvas);
        display.show(&canvas).await;
        run_now = match INPUT.receive().await {
            Input::Key(key, keys) => editor.key(key, keys),
            Input::Tap(position) => editor.tap(position),
        };
    }
}

#[embassy_executor::task]
async fn read_keys(mut keypad: Keypad) {
    loop {
        let key = keypad.next_press().await;
        INPUT.send(Input::Key(key, keypad.keys())).await;
    }
}

#[embassy_executor::task]
async fn read_taps(mut touch: Touch) {
    let mut touching = false;
    loop {
        let Ok(fingers) = touch.changed().await else {
            continue;
        };
        match fingers.first() {
            Some(finger) if !touching => INPUT.send(Input::Tap(finger.position)).await,
            _ => {}
        }
        touching = !fingers.is_empty();
    }
}

/// Run the program and show what it prints, as it prints it.
fn run(python: &mut Python, program: &str, display: &mut Display) {
    let mut console = Console::default();
    display.clear(BACKGROUND).unwrap();
    console.draw(display, "Running.  Esc: stop");
    let mut last_drawn = Instant::now();
    python.run(program, |text| {
        console.write(text);
        // Drawing takes time too: at most 20 times per second.
        if last_drawn.elapsed() > Duration::from_millis(50) {
            console.draw(display, "Running.  Esc: stop");
            last_drawn = Instant::now();
        }
    });
    console.draw(display, "Done.  Any key: back to the program");
}

/// The text a program printed, as lines that fit the screen.
#[derive(Default)]
struct Console {
    lines: Vec<String>,
}

impl Console {
    fn write(&mut self, text: &str) {
        if self.lines.is_empty() {
            self.lines.push(String::new());
        }
        for c in text.chars() {
            let line = self.lines.last_mut().unwrap();
            match c {
                '\n' => self.lines.push(String::new()),
                '\r' => {}
                _ if line.chars().count() == OUTPUT_COLUMNS => self.lines.push(String::from(c)),
                _ => line.push(c),
            }
        }
        // Keep the last screens full, not everything.
        if self.lines.len() > 10 * OUTPUT_ROWS {
            self.lines.drain(..self.lines.len() - OUTPUT_ROWS);
        }
    }

    /// Draw directly on the screen. Each line is drawn over the whole width with
    /// a background, so nothing has to be cleared first and nothing flickers.
    fn draw(&self, display: &mut Display, status: &str) {
        let style = MonoTextStyleBuilder::new()
            .font(&FONT_6X10)
            .text_color(Rgb888::WHITE)
            .background_color(BACKGROUND)
            .build();
        // A line that is still being printed counts too, unless it is empty.
        let mut lines = self.lines.as_slice();
        if lines.last().is_some_and(String::is_empty) {
            lines = &lines[..lines.len() - 1];
        }
        let first = lines.len().saturating_sub(OUTPUT_ROWS);
        for row in 0..OUTPUT_ROWS {
            let text = lines.get(first + row).map_or("", String::as_str);
            let mut padded = String::from(text);
            padded.extend(core::iter::repeat_n(
                ' ',
                OUTPUT_COLUMNS - text.chars().count(),
            ));
            Text::new(&padded, Point::new(1, 9 + 10 * row as i32), style)
                .draw(display)
                .unwrap();
        }
        let status_style = MonoTextStyleBuilder::new()
            .font(&FONT_6X10)
            .text_color(Rgb888::BLACK)
            .background_color(Rgb888::CSS_GOLD)
            .build();
        let mut padded = String::from(status);
        padded.extend(core::iter::repeat_n(' ', OUTPUT_COLUMNS - status.len()));
        Text::new(&padded, Point::new(1, 236), status_style)
            .draw(display)
            .unwrap();
    }
}

/// A text editor for the program.
struct Editor {
    lines: Vec<String>,
    /// Line and column of the cursor. Programs are ASCII only, so a column
    /// is also a byte position.
    row: usize,
    column: usize,
    shift: bool,
    alpha: bool,
    alpha_lock: bool,
    help: bool,
}

impl Editor {
    fn new(text: &str) -> Self {
        let mut lines: Vec<String> = text.lines().map(String::from).collect();
        if lines.is_empty() {
            lines.push(String::new());
        }
        Self {
            // At the top, where the program starts.
            row: 0,
            column: 0,
            lines,
            shift: false,
            alpha: false,
            alpha_lock: false,
            help: false,
        }
    }

    fn text(&self) -> String {
        let mut text = self.lines.join("\n");
        text.push('\n');
        text
    }

    /// Handle a key. Returns whether to run the program.
    fn key(&mut self, key: Key, keys: Keys) -> bool {
        // Shift works both ways: before the key, or held down with it.
        let shift_before = mem::take(&mut self.shift);
        let shift = shift_before || keys.contains(Key::Shift);
        let alpha_before = mem::take(&mut self.alpha);
        let alpha = alpha_before || self.alpha_lock || keys.contains(Key::Alpha);

        match key {
            Key::Shift => self.shift = !shift_before,
            Key::Alpha => {
                // Once: one letter. Twice: letters until ALPHA again. (`keys`
                // always contains ALPHA here, so only `alpha_before` counts.)
                if self.alpha_lock {
                    self.alpha_lock = false;
                } else if alpha_before {
                    self.alpha_lock = true;
                } else {
                    self.alpha = true;
                }
            }
            Key::Help => self.help = !self.help,
            Key::Enter if shift => return true,
            Key::Enter => self.new_line(),
            Key::Backspace => self.delete(),
            Key::Left => self.move_left(),
            Key::Right => self.move_right(),
            Key::Up if shift => self.move_vertically(-PAGE),
            Key::Down if shift => self.move_vertically(PAGE),
            Key::Up => self.move_vertically(-1),
            Key::Down => self.move_vertically(1),
            _ => {
                let letter = key.letter().filter(|_| alpha);
                if let Some(letter) = letter {
                    let letter = if shift {
                        letter
                    } else {
                        letter.to_ascii_lowercase()
                    };
                    self.insert(letter.encode_utf8(&mut [0; 4]));
                } else if let Some(text) = typed(key, shift) {
                    self.insert(text);
                }
            }
        }
        false
    }

    /// Handle a tap on the bar. Returns whether to run the program.
    fn tap(&mut self, position: Point) -> bool {
        if self.help || position.y < BAR_TOP {
            return false;
        }
        let row = ((position.y - BAR_TOP) / CELL.height as i32).min(1) as usize;
        let column = (position.x / CELL.width as i32).clamp(0, 9) as usize;
        match BAR[row][column] {
            "Run" => return true,
            "Tab" => self.insert("    "),
            symbol => self.insert(symbol),
        }
        false
    }

    fn insert(&mut self, text: &str) {
        self.lines[self.row].insert_str(self.column, text);
        self.column += text.len();
    }

    /// Split the line, and indent the new one like the current one; one step
    /// more after a `:`.
    fn new_line(&mut self) {
        let line = &self.lines[self.row];
        let mut indent = line.len() - line.trim_start().len();
        if line[..self.column].trim_end().ends_with(':') {
            indent += 4;
        }
        let rest = self.lines[self.row].split_off(self.column);
        let mut new_line: String = core::iter::repeat_n(' ', indent).collect();
        new_line.push_str(rest.trim_start());
        self.row += 1;
        self.column = indent;
        self.lines.insert(self.row, new_line);
    }

    /// Delete before the cursor: one character, a whole step of indentation,
    /// or the line break.
    fn delete(&mut self) {
        let line = &mut self.lines[self.row];
        if self.column == 0 {
            if self.row > 0 {
                let line = self.lines.remove(self.row);
                self.row -= 1;
                self.column = self.lines[self.row].len();
                self.lines[self.row].push_str(&line);
            }
        } else if line[..self.column].bytes().all(|byte| byte == b' ') {
            let to = (self.column - 1) / 4 * 4;
            line.replace_range(to..self.column, "");
            self.column = to;
        } else {
            self.column -= 1;
            line.remove(self.column);
        }
    }

    fn move_left(&mut self) {
        if self.column > 0 {
            self.column -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.column = self.lines[self.row].len();
        }
    }

    fn move_right(&mut self) {
        if self.column < self.lines[self.row].len() {
            self.column += 1;
        } else if self.row + 1 < self.lines.len() {
            self.row += 1;
            self.column = 0;
        }
    }

    /// Up (negative) or down, at most to the first or last line.
    fn move_vertically(&mut self, rows: isize) {
        let last = self.lines.len() as isize - 1;
        self.row = (self.row as isize + rows).clamp(0, last) as usize;
        self.column = self.column.min(self.lines[self.row].len());
    }

    fn draw(&self, canvas: &mut Canvas) {
        canvas.clear(BACKGROUND).unwrap();
        let small = MonoTextStyle::new(&FONT_6X10, Rgb888::CSS_GOLD);
        if self.help {
            let style = MonoTextStyle::new(&FONT_6X10, Rgb888::WHITE);
            Text::new(HELP, Point::new(2, 10), style)
                .draw(canvas)
                .unwrap();
            return;
        }

        // Status line
        let mode = match (self.alpha_lock, self.alpha, self.shift) {
            (true, ..) => "alpha lock",
            (_, true, _) => "ALPHA",
            (.., true) => "SHIFT",
            _ => "",
        };
        Text::new("Python   Help: keys", Point::new(2, 9), small)
            .draw(canvas)
            .unwrap();
        Text::with_alignment(mode, Point::new(318, 9), small, Alignment::Right)
            .draw(canvas)
            .unwrap();

        // The lines around the cursor, scrolled sideways if it is far right.
        let first_row = self.row.saturating_sub(CODE_ROWS - 1);
        let first_column = self.column.saturating_sub(CODE_COLUMNS - 1);
        let code = MonoTextStyle::new(&FONT_7X13, Rgb888::WHITE);
        let comment = MonoTextStyle::new(&FONT_7X13, Rgb888::CSS_GRAY);
        for (i, line) in self.lines[first_row..].iter().take(CODE_ROWS).enumerate() {
            let visible = line.get(first_column..).unwrap_or("");
            let visible = &visible[..visible.len().min(CODE_COLUMNS)];
            let style = if line.trim_start().starts_with('#') {
                comment
            } else {
                code
            };
            let baseline = CODE_TOP + 10 + 13 * i as i32;
            Text::new(visible, Point::new(2, baseline), style)
                .draw(canvas)
                .unwrap();
        }
        let cursor = Point::new(
            2 + 7 * (self.column - first_column) as i32,
            CODE_TOP + 13 * (self.row - first_row) as i32,
        );
        Line::new(cursor, cursor + Point::new(0, 12))
            .into_styled(PrimitiveStyle::with_stroke(Rgb888::CSS_GOLD, 1))
            .draw(canvas)
            .unwrap();

        // The bar of symbols
        let label = MonoTextStyle::new(&FONT_7X13, Rgb888::WHITE);
        for (row, symbols) in BAR.iter().enumerate() {
            for (column, symbol) in symbols.iter().enumerate() {
                if column == 9 && *symbol == "Run" {
                    continue; // drawn as one wide button with the one before
                }
                let wide = *symbol == "Run";
                let width = if wide { 2 * CELL.width } else { CELL.width };
                let top_left = Point::new(32 * column as i32, BAR_TOP + 22 * row as i32);
                let color = if wide {
                    Rgb888::new(40, 120, 60)
                } else {
                    Rgb888::new(48, 56, 80)
                };
                Rectangle::new(
                    top_left + Point::new(1, 1),
                    Size::new(width - 2, CELL.height - 2),
                )
                .into_styled(PrimitiveStyle::with_fill(color))
                .draw(canvas)
                .unwrap();
                let center = top_left + Point::new(width as i32 / 2, 15);
                Text::with_alignment(symbol, center, label, Alignment::Center)
                    .draw(canvas)
                    .unwrap();
            }
        }
    }
}

/// What a key types, without ALPHA.
fn typed(key: Key, shift: bool) -> Option<&'static str> {
    Some(match (key, shift) {
        (Key::Parentheses, true) => ")",
        (Key::Parentheses, false) => "(",
        (Key::Dot, true) => "=",
        (Key::Dot, false) => ".",
        (Key::Plus, _) => "+",
        (Key::Minus | Key::PlusMinus, _) => "-",
        (Key::Multiply, _) => "*",
        (Key::Divide, _) => "/",
        (Key::Power, _) => "**",
        (Key::Comma, _) => ",",
        (Key::Space, _) => " ",
        (Key::Variable, _) => "x",
        _ => return key.digit().and_then(digit_text),
    })
}

fn digit_text(digit: char) -> Option<&'static str> {
    const DIGITS: [&str; 10] = ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    DIGITS.get(digit.to_digit(10)? as usize).copied()
}
