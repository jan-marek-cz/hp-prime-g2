//! A calculator with computer algebra: exact fractions, simplifying,
//! derivatives, integrals, solving and factoring, with tpt-symbolic.
//!
//! cargo run --release --example calculator
//!
//! Type an expression with the keys and press Enter, or tap one of the buttons
//! at the bottom. Help shows which key types what. The calculation runs in the
//! main task; two more tasks pass on the keys and taps through a channel.

#![no_std]
#![no_main]

extern crate alloc;

mod cas;

use alloc::{string::String, vec::Vec};
use core::mem;

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embedded_graphics::{
    mono_font::{
        MonoTextStyle,
        ascii::{FONT_6X10, FONT_7X13},
    },
    pixelcolor::Rgb888,
    prelude::*,
    primitives::{Line, PrimitiveStyle, Rectangle},
    text::{Alignment, Text},
};
use hp_prime_g2::{
    Board, Spawner,
    display::Canvas,
    keypad::{Key, Keypad, Keys},
    system,
    touch::Touch,
};

use cas::{Answer, Operation, calculate};

enum Input {
    /// A key that went down, and all keys that are down with it.
    Key(Key, Keys),
    /// A finger that touched the screen.
    Tap(Point),
}

static INPUT: Channel<CriticalSectionRawMutex, Input, 8> = Channel::new();

const BACKGROUND: Rgb888 = Rgb888::new(12, 16, 32);
const INPUT_BOX: Rectangle = Rectangle::new(Point::new(0, 186), Size::new(320, 22));
const BUTTON_TOP: i32 = 212;
const BUTTON_WIDTH: i32 = 64;
/// Characters per line in the 7x13 font, with a margin.
const LINE: usize = 44;

const HELP: &str = "\
Keys
 0-9 . + - * / ^ x^2  as printed  Enter   simplify
 ( )         ( or ), as needed    x,t,n   x
 SIN COS TAN LN  functions        +/-     -
 Shift SIN COS TAN  asin acos atan
 Shift x^2   sqrt(                EEX     *10^
 Shift LN    exp(                 Shift . =
 ALPHA, then a key: a to z        Shift 3 pi
 Backspace   delete    Shift Backspace  clear
 Left Right  move      Up Down  earlier input

Buttons below: what to do with the input. An
empty input means the last one again. The
unknown is x. Solve takes an equation, or an
expression that is 0.

Help: back                        Esc: restart";

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    // A hard integral may take a while.
    system::set_watchdog_timeout(60);
    spawner.spawn(read_keys(board.keypad).unwrap());
    spawner.spawn(read_taps(board.touch).unwrap());

    let mut display = board.display;
    let mut canvas = Canvas::new();
    let mut calculator = Calculator::default();
    loop {
        calculator.draw(&mut canvas);
        display.show(&canvas).await;

        let operation = match INPUT.receive().await {
            Input::Key(key, keys) => calculator.key(key, keys),
            Input::Tap(position) => tapped_button(position),
        };
        if let Some(operation) = operation {
            calculator.calculating = true;
            calculator.draw(&mut canvas);
            display.show(&canvas).await;
            calculator.run(operation);
        }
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

fn tapped_button(position: Point) -> Option<Operation> {
    if position.y < BUTTON_TOP {
        return None;
    }
    Operation::ALL
        .get((position.x / BUTTON_WIDTH) as usize)
        .copied()
}

struct Entry {
    operation: Operation,
    input: String,
    result: Result<Answer, String>,
}

#[derive(Default)]
struct Calculator {
    input: String,
    /// Byte position in `input`, which only holds ASCII.
    cursor: usize,
    shift: bool,
    alpha: bool,
    help: bool,
    calculating: bool,
    history: Vec<Entry>,
    /// Which earlier input Up and Down have brought back.
    recalled: Option<usize>,
}

impl Calculator {
    /// Handle a key. Returns what to calculate, if anything.
    fn key(&mut self, key: Key, keys: Keys) -> Option<Operation> {
        // Shift and ALPHA work both ways: before the key, or held down with it.
        let shift_before = mem::take(&mut self.shift);
        let alpha_before = mem::take(&mut self.alpha);
        let shift = shift_before || keys.contains(Key::Shift);
        let alpha = alpha_before || keys.contains(Key::Alpha);

        match key {
            Key::Shift => self.shift = !shift_before,
            Key::Alpha => self.alpha = !alpha_before,
            Key::Help => self.help = !self.help,
            Key::Enter => return Some(Operation::Simplify),
            Key::Backspace if shift => self.set_input(String::new()),
            Key::Backspace => {
                if self.cursor > 0 {
                    self.cursor -= 1;
                    self.input.remove(self.cursor);
                }
            }
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(self.input.len()),
            Key::Up | Key::Down => self.recall(key == Key::Up),
            _ if alpha => {
                if let Some(letter) = key.letter() {
                    self.insert(&[letter.to_ascii_lowercase() as u8]);
                }
            }
            _ => {
                if let Some(text) = self.text_for(key, shift) {
                    self.insert(text.as_bytes());
                }
            }
        }
        None
    }

    fn text_for(&self, key: Key, shift: bool) -> Option<&'static str> {
        Some(match (key, shift) {
            (Key::Sin, true) => "asin(",
            (Key::Cos, true) => "acos(",
            (Key::Tan, true) => "atan(",
            (Key::Square, true) => "sqrt(",
            (Key::Ln, true) => "exp(",
            (Key::Dot, true) => "=",
            (Key::Num3, true) => "pi",
            (Key::Num0, _) => "0",
            (Key::Num1, _) => "1",
            (Key::Num2, _) => "2",
            (Key::Num3, _) => "3",
            (Key::Num4, _) => "4",
            (Key::Num5, _) => "5",
            (Key::Num6, _) => "6",
            (Key::Num7, _) => "7",
            (Key::Num8, _) => "8",
            (Key::Num9, _) => "9",
            (Key::Dot, _) => ".",
            (Key::Plus, _) => "+",
            (Key::Minus | Key::PlusMinus, _) => "-",
            (Key::Multiply, _) => "*",
            (Key::Divide, _) => "/",
            (Key::Power, _) => "^",
            (Key::Square, _) => "^2",
            (Key::Eex, _) => "*10^",
            (Key::Variable, _) => "x",
            (Key::Comma, _) => ",",
            (Key::Space, _) => " ",
            (Key::Sin, _) => "sin(",
            (Key::Cos, _) => "cos(",
            (Key::Tan, _) => "tan(",
            (Key::Ln, _) => "ln(",
            (Key::Parentheses, _) => self.parenthesis(),
            _ => return None,
        })
    }

    /// `)` if a parenthesis is open and something to close it with comes
    /// before the cursor, otherwise `(`.
    fn parenthesis(&self) -> &'static str {
        let before = &self.input[..self.cursor];
        let open = before.matches('(').count() > before.matches(')').count();
        let closable = before
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == ')' || c == '.');
        if open && closable { ")" } else { "(" }
    }

    fn insert(&mut self, text: &[u8]) {
        for &byte in text {
            self.input.insert(self.cursor, byte as char);
            self.cursor += 1;
        }
    }

    fn set_input(&mut self, input: String) {
        self.cursor = input.len();
        self.input = input;
    }

    /// Bring back an earlier input: Up goes back in time, Down forward.
    fn recall(&mut self, older: bool) {
        let count = self.history.len();
        self.recalled = match (self.recalled, older) {
            (None, true) if count > 0 => Some(count - 1),
            (Some(i), true) => Some(i.saturating_sub(1)),
            (Some(i), false) if i + 1 < count => Some(i + 1),
            (_, false) => None,
            (None, true) => None,
        };
        let input = self
            .recalled
            .map(|i| self.history[i].input.clone())
            .unwrap_or_default();
        self.set_input(input);
    }

    fn run(&mut self, operation: Operation) {
        let input = match (self.input.trim().is_empty(), self.history.last()) {
            (false, _) => mem::take(&mut self.input),
            (true, Some(last)) => last.input.clone(),
            (true, None) => return self.calculating = false,
        };
        let result = calculate(&input, operation);
        self.history.push(Entry {
            operation,
            input,
            result,
        });
        self.set_input(String::new());
        self.recalled = None;
        self.calculating = false;
    }

    fn draw(&self, canvas: &mut Canvas) {
        canvas.clear(BACKGROUND).unwrap();
        if self.help {
            let style = MonoTextStyle::new(&FONT_6X10, Rgb888::WHITE);
            Text::new(HELP, Point::new(2, 10), style)
                .draw(canvas)
                .unwrap();
            return;
        }
        self.draw_history(canvas);
        self.draw_input(canvas);
        draw_buttons(canvas);
    }

    /// The newest entry at the bottom, older ones above as far as they fit.
    fn draw_history(&self, canvas: &mut Canvas) {
        let small = MonoTextStyle::new(&FONT_6X10, Rgb888::CSS_GRAY);
        let result = MonoTextStyle::new(&FONT_7X13, Rgb888::WHITE);
        let decimal = MonoTextStyle::new(&FONT_7X13, Rgb888::CSS_SKY_BLUE);
        let error = MonoTextStyle::new(&FONT_7X13, Rgb888::CSS_SALMON);

        // Right above the input box is the line for "Help: keys", SHIFT and so on.
        let mut bottom = INPUT_BOX.top_left.y - 14;
        for entry in self.history.iter().rev() {
            // Lines from the bottom up: decimal, exact result, input.
            let mut lines: Vec<(&str, MonoTextStyle<Rgb888>, Alignment)> = Vec::new();
            match &entry.result {
                Ok(answer) => {
                    if let Some(value) = &answer.decimal {
                        lines.push((value, decimal, Alignment::Right));
                    }
                    for line in wrap(&answer.exact).rev() {
                        lines.push((line, result, Alignment::Right));
                    }
                }
                Err(message) => lines.extend(
                    wrap(message)
                        .rev()
                        .map(|line| (line, error, Alignment::Right)),
                ),
            }
            lines.push(("", small, Alignment::Left)); // replaced below
            for (line_bottom, (text, style, alignment)) in
                (0..).map(|i| bottom - 13 * i).zip(&lines)
            {
                if line_bottom < 13 {
                    return;
                }
                let x = if *alignment == Alignment::Right {
                    316
                } else {
                    4
                };
                if text.is_empty() {
                    // The input, with the operation in front.
                    let mut label = String::from(entry.operation.name());
                    label.push_str(": ");
                    label.push_str(&entry.input);
                    if let Some((end, _)) = label.char_indices().nth(52) {
                        label.truncate(end);
                    }
                    Text::new(&label, Point::new(4, line_bottom - 2), small)
                        .draw(canvas)
                        .unwrap();
                } else {
                    Text::with_alignment(text, Point::new(x, line_bottom - 2), *style, *alignment)
                        .draw(canvas)
                        .unwrap();
                }
            }
            bottom -= 13 * lines.len() as i32 + 4;
            Line::new(Point::new(4, bottom + 1), Point::new(315, bottom + 1))
                .into_styled(PrimitiveStyle::with_stroke(Rgb888::new(40, 48, 80), 1))
                .draw(canvas)
                .unwrap();
        }
    }

    fn draw_input(&self, canvas: &mut Canvas) {
        INPUT_BOX
            .into_styled(PrimitiveStyle::with_fill(Rgb888::new(32, 40, 72)))
            .draw(canvas)
            .unwrap();
        // Show the part of the input around the cursor.
        let first = self.cursor.saturating_sub(LINE - 2);
        let visible = &self.input[first..self.input.len().min(first + LINE)];
        let style = MonoTextStyle::new(&FONT_7X13, Rgb888::WHITE);
        let baseline = INPUT_BOX.top_left.y + 15;
        Text::new(visible, Point::new(4, baseline), style)
            .draw(canvas)
            .unwrap();
        let cursor_x = 4 + 7 * (self.cursor - first) as i32;
        Line::new(
            Point::new(cursor_x, baseline - 11),
            Point::new(cursor_x, baseline + 2),
        )
        .into_styled(PrimitiveStyle::with_stroke(Rgb888::CSS_GOLD, 1))
        .draw(canvas)
        .unwrap();

        let state = match (self.calculating, self.shift, self.alpha) {
            (true, ..) => "calculating...",
            (_, true, _) => "SHIFT",
            (_, _, true) => "ALPHA",
            _ => "Help: keys",
        };
        let small = MonoTextStyle::new(&FONT_6X10, Rgb888::CSS_GOLD);
        Text::with_alignment(
            state,
            Point::new(316, INPUT_BOX.top_left.y - 3),
            small,
            Alignment::Right,
        )
        .draw(canvas)
        .unwrap();
    }
}

fn draw_buttons(canvas: &mut Canvas) {
    let style = MonoTextStyle::new(&FONT_6X10, Rgb888::WHITE);
    for (i, operation) in Operation::ALL.iter().enumerate() {
        let left = i as i32 * BUTTON_WIDTH;
        Rectangle::new(
            Point::new(left + 1, BUTTON_TOP),
            Size::new(BUTTON_WIDTH as u32 - 2, 27),
        )
        .into_styled(PrimitiveStyle::with_fill(Rgb888::new(48, 64, 120)))
        .draw(canvas)
        .unwrap();
        let center = Point::new(left + BUTTON_WIDTH / 2, BUTTON_TOP + 17);
        Text::with_alignment(operation.name(), center, style, Alignment::Center)
            .draw(canvas)
            .unwrap();
    }
}

/// Split text into lines of at most `LINE` characters.
fn wrap(text: &str) -> impl DoubleEndedIterator<Item = &str> {
    let mut starts: Vec<usize> = text.char_indices().map(|(i, _)| i).step_by(LINE).collect();
    if starts.is_empty() {
        starts.push(0);
    }
    let ends: Vec<usize> = starts.iter().skip(1).copied().chain([text.len()]).collect();
    starts
        .into_iter()
        .zip(ends)
        .map(move |(start, end)| &text[start..end])
}
