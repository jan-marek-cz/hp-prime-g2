//! The smallest program: text on the screen.
//!
//! cargo run --release --example hello

#![no_std]
#![no_main]

use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20},
    pixelcolor::Rgb888,
    prelude::*,
    text::{Alignment, Text},
};
use hp_prime_g2::{Board, Spawner};

#[hp_prime_g2::main]
async fn main(_spawner: Spawner, board: Board) {
    let mut display = board.display;
    let style = MonoTextStyle::new(&FONT_10X20, Rgb888::WHITE);
    let center = display.bounding_box().center();
    Text::with_alignment("Hello, world!", center, style, Alignment::Center)
        .draw(&mut display)
        .unwrap();
}
