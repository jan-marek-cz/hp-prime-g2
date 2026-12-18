//! A small 3D game: fly a ship over a plain at sunset, past blocks, and
//! collect the crystals. The arrows steer.
//!
//! cargo run --release --example flight
//!
//! Left and Right move the ship sideways, Up and Down change its height. Its
//! shadow on the ground shows how high it flies. It gets faster and faster,
//! and a block ends the flight. Then an arrow starts the next one. The green
//! LED is on during a flight, the blue one flashes for a crystal and the red
//! one shows a crash.
//!
//! The world is drawn by a small 3D renderer of its own (`render.rs`): flat
//! polygons seen through a camera behind the ship, painted from far to near
//! on a `Canvas`, with fog in the distance. The rules are in `game.rs`. A
//! second task reads the arrow keys.

#![no_std]
#![no_main]

extern crate alloc;

mod game;
mod render;

use core::sync::atomic::{AtomicU8, AtomicU32, Ordering::Relaxed};

use embassy_time::{Duration, Instant};
use hp_prime_g2::{
    Board, Spawner,
    display::Canvas,
    keypad::{Key, Keypad},
    leds::Led,
};

use game::{Event, Game, Input};

/// The arrows in the order of their bits in `ARROWS`.
const ARROW_KEYS: [Key; 4] = [Key::Left, Key::Right, Key::Up, Key::Down];
/// The arrows that are down, one bit each.
static ARROWS: AtomicU8 = AtomicU8::new(0);
/// How often an arrow went down. A new count means a new press.
static PRESSES: AtomicU32 = AtomicU32::new(0);

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    spawner.spawn(read_arrows(board.keypad).unwrap());
    let mut display = board.display;
    let mut leds = board.leds;
    let mut canvas = Canvas::new();
    let mut game = Game::new(0x2545_F491);

    let mut last_frame = Instant::now();
    let mut presses = PRESSES.load(Relaxed);
    let mut blue_off_at = None;
    let (mut frames, mut fps, mut second) = (0, 0, Instant::now());
    loop {
        let now = Instant::now();
        // At most 1/20 s per step, so that a slow frame can't jump a block.
        let dt = ((now - last_frame).as_micros() as f32 / 1e6).min(0.05);
        last_frame = now;
        let count = PRESSES.load(Relaxed);
        let pressed = count != presses;
        presses = count;
        if pressed {
            // When the player presses a key is as random as it gets.
            game.stir(now.as_ticks() as u32);
        }
        let arrows = ARROWS.load(Relaxed);
        let input = Input {
            left: arrows & 1 != 0,
            right: arrows & 2 != 0,
            up: arrows & 4 != 0,
            down: arrows & 8 != 0,
            pressed,
        };

        match game.update(dt, input) {
            Some(Event::Started) => {
                leds.set(Led::Red, false);
                leds.set(Led::Green, true);
            }
            Some(Event::Crystal) => {
                leds.set(Led::Blue, true);
                blue_off_at = Some(now + Duration::from_millis(150));
            }
            Some(Event::Crashed) => {
                leds.set(Led::Green, false);
                leds.set(Led::Red, true);
            }
            None => {}
        }
        if blue_off_at.is_some_and(|time| now >= time) {
            leds.set(Led::Blue, false);
            blue_off_at = None;
        }

        render::draw(&mut canvas, &game, fps);
        display.show(&canvas).await;

        frames += 1;
        if second.elapsed() >= Duration::from_secs(1) {
            fps = frames;
            frames = 0;
            second = Instant::now();
        }
    }
}

#[embassy_executor::task]
async fn read_arrows(mut keypad: Keypad) {
    loop {
        let before = keypad.keys();
        let keys = keypad.changed().await;
        let mut arrows = 0;
        for (bit, &key) in ARROW_KEYS.iter().enumerate() {
            if keys.contains(key) {
                arrows |= 1 << bit;
                if !before.contains(key) {
                    PRESSES.fetch_add(1, Relaxed);
                }
            }
        }
        ARROWS.store(arrows, Relaxed);
    }
}
