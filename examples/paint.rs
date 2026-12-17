//! Draw with your fingers, up to five at once. Backspace clears the screen.
//!
//! cargo run --release --example paint
//!
//! Two tasks: one reads the keypad, the other the touchscreen and draws. They
//! share the display through a mutex.

#![no_std]
#![no_main]

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, mutex::Mutex};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10},
    pixelcolor::Rgb888,
    prelude::*,
    primitives::{Circle, Line, PrimitiveStyle},
    text::{Alignment, Text},
};
use hp_prime_g2::{
    Board, Spawner,
    display::Display,
    keypad::{Key, Keypad},
    touch::{Contacts, Touch},
};
use static_cell::StaticCell;

type SharedDisplay = Mutex<CriticalSectionRawMutex, Display>;

/// One color per finger.
const COLORS: [Rgb888; 5] = [
    Rgb888::YELLOW,
    Rgb888::CYAN,
    Rgb888::MAGENTA,
    Rgb888::GREEN,
    Rgb888::RED,
];

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    static DISPLAY: StaticCell<SharedDisplay> = StaticCell::new();
    let display = DISPLAY.init(Mutex::new(board.display));
    clear(&mut *display.lock().await);
    spawner.spawn(clear_on_backspace(display, board.keypad).unwrap());
    spawner.spawn(draw(display, board.touch).unwrap());
}

fn clear(display: &mut Display) {
    display.clear(Rgb888::BLACK).unwrap();
    let style = MonoTextStyle::new(&FONT_6X10, Rgb888::CSS_GRAY);
    let text = "Draw with your fingers. Backspace: clear";
    Text::with_alignment(text, Point::new(160, 234), style, Alignment::Center)
        .draw(display)
        .unwrap();
}

#[embassy_executor::task]
async fn clear_on_backspace(display: &'static SharedDisplay, mut keypad: Keypad) {
    loop {
        if keypad.next_press().await == Key::Backspace {
            clear(&mut *display.lock().await);
        }
    }
}

#[embassy_executor::task]
async fn draw(display: &'static SharedDisplay, mut touch: Touch) {
    let mut last = Contacts::new();
    loop {
        let fingers = match touch.changed().await {
            Ok(fingers) => fingers,
            Err(error) => {
                let style = MonoTextStyle::new(&FONT_6X10, Rgb888::RED);
                let mut display = display.lock().await;
                let mut text = heapless::String::<64>::new();
                let _ = core::fmt::write(&mut text, format_args!("Touchscreen: {error:?}"));
                Text::new(&text, Point::new(4, 12), style)
                    .draw(&mut *display)
                    .unwrap();
                last.clear();
                continue;
            }
        };
        let mut display = display.lock().await;
        // Connect each finger's new position with its last one.
        for finger in &fingers {
            let color = COLORS[finger.id as usize % COLORS.len()];
            if let Some(before) = last.iter().find(|before| before.id == finger.id) {
                Line::new(before.position, finger.position)
                    .into_styled(PrimitiveStyle::with_stroke(color, 3))
                    .draw(&mut *display)
                    .unwrap();
            }
            Circle::with_center(finger.position, 3)
                .into_styled(PrimitiveStyle::with_fill(color))
                .draw(&mut *display)
                .unwrap();
        }
        last = fingers;
    }
}
