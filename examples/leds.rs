//! Three tasks, each blinking one LED at its own pace. They share the LEDs
//! through a mutex.
//!
//! cargo run --release --example leds

#![no_std]
#![no_main]

use core::cell::RefCell;

use embassy_sync::blocking_mutex::{Mutex, raw::CriticalSectionRawMutex};
use embassy_time::{Duration, Ticker};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_10X20},
    pixelcolor::Rgb888,
    prelude::*,
    text::{Alignment, Text},
};
use hp_prime_g2::{
    Board, Spawner,
    leds::{Led, Leds},
};
use static_cell::StaticCell;

type SharedLeds = Mutex<CriticalSectionRawMutex, RefCell<Leds>>;

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    let mut display = board.display;
    let style = MonoTextStyle::new(&FONT_10X20, Rgb888::WHITE);
    let text = "Look at the top edge\n\nred: 4 times per second\ngreen: once per second\nblue: every 3 seconds";
    Text::with_alignment(text, Point::new(160, 70), style, Alignment::Center)
        .draw(&mut display)
        .unwrap();

    static LEDS: StaticCell<SharedLeds> = StaticCell::new();
    let leds = LEDS.init(Mutex::new(RefCell::new(board.leds)));
    for (led, half_period) in [(Led::Red, 125), (Led::Green, 500), (Led::Blue, 1500)] {
        spawner.spawn(blink(leds, led, Duration::from_millis(half_period)).unwrap());
    }
}

#[embassy_executor::task(pool_size = 3)]
async fn blink(leds: &'static SharedLeds, led: Led, half_period: Duration) {
    let mut ticker = Ticker::every(half_period);
    loop {
        ticker.next().await;
        leds.lock(|leds| leds.borrow_mut().toggle(led));
    }
}
