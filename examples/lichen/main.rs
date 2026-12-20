//! Lichen: a board game for two, or for one against the computer.
//!
//! cargo run --release --example lichen
//!
//! Two lichens, Moss and Rust, spread over a stone of hexagonal cells. Choose
//! one of your patches, then a free cell: next to the patch it grows there
//! and the old patch stays, two cells away it leaps there and leaves its old
//! cell. All patches of the other side that touch the new one turn to your
//! side. The game ends when the side to move can't: the other one gets the
//! cells that are still free, and whoever has more cells wins.
//!
//! Play with a finger, or with the arrows and Enter. Esc lets go of a patch
//! or opens the menu, Backspace takes a move back. The green LED is on when
//! it is Moss's turn and the red one when it is Rust's; the blue one shows
//! that the computer is thinking.
//!
//! The rules and the stones are in `game.rs`, the computer player in
//! `computer.rs`, the menu and the course of a game in `app.rs`, and the
//! drawing in `render.rs`. Two tasks read the keys and the touchscreen and
//! send what happens through a channel to the main task.

#![no_std]
#![no_main]

extern crate alloc;

mod app;
mod computer;
mod game;
mod render;

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::Instant;
use hp_prime_g2::{
    Board, Spawner,
    display::Canvas,
    keypad::{Key, Keypad},
    leds::{Led, Leds},
    touch::Touch,
};

use app::{App, Input};
use game::Side;

static INPUTS: Channel<CriticalSectionRawMutex, Input, 8> = Channel::new();

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    spawner.spawn(read_keys(board.keypad).unwrap());
    spawner.spawn(read_touch(board.touch).unwrap());
    let mut display = board.display;
    let mut leds = board.leds;
    let mut canvas = Canvas::new();
    let mut app = App::new(0x2545_F491);

    let clock = || Instant::now().as_millis();
    loop {
        app.update(&clock);
        show_turn(&mut leds, &app);
        render::draw(&mut canvas, &app, clock());
        display.show(&canvas).await;

        // Nothing moves until somebody does something: sleep until then.
        if !app.is_busy() {
            let input = INPUTS.receive().await;
            app.input(input, clock());
        }
        while let Ok(input) = INPUTS.try_receive() {
            app.input(input, clock());
        }
    }
}

/// The LEDs show whose turn it is, or who won.
fn show_turn(leds: &mut Leds, app: &App) {
    let game = app.open_game();
    let side = match game {
        Some(game) if game.over => game.position.winner(),
        Some(game) => Some(game.position.turn),
        None => None,
    };
    leds.set(Led::Green, side == Some(Side::Moss));
    leds.set(Led::Red, side == Some(Side::Rust));
    leds.set(Led::Blue, game.is_some_and(|game| game.is_thinking()));
}

#[embassy_executor::task]
async fn read_keys(mut keypad: Keypad) {
    loop {
        let input = match keypad.next_press().await {
            Key::Left => Input::Left,
            Key::Right => Input::Right,
            Key::Up => Input::Up,
            Key::Down => Input::Down,
            Key::Enter => Input::Enter,
            Key::Esc => Input::Back,
            Key::Backspace => Input::Undo,
            Key::Menu => Input::Menu,
            _ => continue,
        };
        INPUTS.send(input).await;
    }
}

#[embassy_executor::task]
async fn read_touch(mut touch: Touch) {
    let mut touched = false;
    loop {
        // After an error, the next call tries again. The keys work anyway.
        let Ok(fingers) = touch.changed().await else {
            touched = false;
            continue;
        };
        // Only the moment when the first finger comes down counts.
        if let Some(finger) = fingers.first().filter(|_| !touched) {
            INPUTS.send(Input::Tap(finger.position)).await;
        }
        touched = !fingers.is_empty();
    }
}
