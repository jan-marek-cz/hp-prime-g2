//! Shows the names of the keys that are down, and the letter that ALPHA would
//! type with the last key.
//!
//! cargo run --release --example keypad

#![no_std]
#![no_main]

use core::fmt::Write;

use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10, iso_8859_1::FONT_10X20},
    pixelcolor::Rgb888,
    prelude::*,
    primitives::Rectangle,
    text::{Alignment, Text},
};
use heapless::String;
use hp_prime_g2::{Board, Spawner};

#[hp_prime_g2::main]
async fn main(_spawner: Spawner, board: Board) {
    let (mut display, mut keypad) = (board.display, board.keypad);
    let big = MonoTextStyle::new(&FONT_10X20, Rgb888::WHITE);
    let small = MonoTextStyle::new(&FONT_6X10, Rgb888::CSS_LIGHT_GRAY);
    Text::with_alignment(
        "Press keys, also several at once",
        Point::new(160, 30),
        small,
        Alignment::Center,
    )
    .draw(&mut display)
    .unwrap();
    Text::with_alignment(
        "Esc restarts the calculator",
        Point::new(160, 230),
        small,
        Alignment::Center,
    )
    .draw(&mut display)
    .unwrap();

    loop {
        let keys = keypad.changed().await;
        let area = Rectangle::new(Point::new(0, 60), Size::new(320, 140));
        display.fill_solid(&area, Rgb888::BLACK).unwrap();

        // One line per key: its name, and its letter if it has one.
        let mut text = String::<512>::new();
        for key in keys.iter() {
            let _ = write!(text, "{}", key.label());
            if let Some(letter) = key.letter() {
                let _ = write!(text, "  (ALPHA: {letter})");
            }
            let _ = writeln!(text);
        }
        Text::with_alignment(&text, Point::new(160, 90), big, Alignment::Center)
            .draw(&mut display)
            .unwrap();
    }
}
