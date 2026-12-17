//! Everything together: the keys that are down, drawing with the fingers, and
//! buttons that switch the LEDs between off, on and blinking.
//!
//! cargo run --release --example showcase
//!
//! Three tasks watch the keypad, the touchscreen and the LEDs. The keypad and
//! touchscreen tasks send what they see through a channel to the main task,
//! the only one that draws.

#![no_std]
#![no_main]

use core::fmt::Write;

use embassy_futures::select::{Either, select};
use embassy_sync::{
    blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel, signal::Signal,
};
use embassy_time::{Duration, Instant, Ticker};
use embedded_graphics::{
    mono_font::{
        MonoTextStyle, MonoTextStyleBuilder,
        iso_8859_1::{FONT_6X10, FONT_10X20},
    },
    pixelcolor::Rgb888,
    prelude::*,
    primitives::{Circle, Line, PrimitiveStyle, Rectangle},
    text::{Alignment, Text},
};
use heapless::String;

use hp_prime_g2::{
    Board, Spawner,
    display::Display,
    keypad::{Key, Keypad, Keys},
    leds::{Led, Leds},
    system,
    touch::{self, Contacts, Touch},
};

/// What the other tasks report to the screen.
enum Event {
    /// All keys that are down now.
    Keys(Keys),
    /// All fingers that are on the screen now.
    Touch(Contacts),
    TouchFailed(touch::Error),
}

static EVENTS: Channel<CriticalSectionRawMutex, Event, 16> = Channel::new();

const BACKGROUND: Rgb888 = Rgb888::new(0, 24, 64);
const CANVAS: Rectangle = Rectangle::new(Point::new(8, 68), Size::new(304, 100));
/// One button per LED, in the order of `Modes`.
const BUTTONS: [(Rectangle, &str, Rgb888); 3] = [
    (button(8), "Red", Rgb888::new(255, 96, 96)),
    (button(112), "Green", Rgb888::new(96, 224, 96)),
    (button(216), "Blue", Rgb888::new(112, 168, 255)),
];
/// One color per finger.
const COLORS: [Rgb888; touch::MAX_CONTACTS] = [
    Rgb888::YELLOW,
    Rgb888::CYAN,
    Rgb888::MAGENTA,
    Rgb888::GREEN,
    Rgb888::RED,
];

const TITLE: MonoTextStyle<Rgb888> = MonoTextStyle::new(&FONT_10X20, Rgb888::WHITE);
const SMALL: MonoTextStyle<Rgb888> = MonoTextStyle::new(&FONT_6X10, Rgb888::CSS_LIGHT_GRAY);
/// With a background color, new text replaces the old one without flicker.
const SMALL_REPLACE: MonoTextStyle<Rgb888> = MonoTextStyleBuilder::new()
    .font(&FONT_6X10)
    .text_color(Rgb888::CSS_LIGHT_GRAY)
    .background_color(BACKGROUND)
    .build();

const fn button(x: i32) -> Rectangle {
    Rectangle::new(Point::new(x, 176), Size::new(96, 30))
}

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    spawner.spawn(watch_keypad(board.keypad).unwrap());
    spawner.spawn(watch_touchscreen(board.touch).unwrap());
    spawner.spawn(run_leds(board.leds).unwrap());

    let mut ui = Ui {
        lcd: board.display,
        keys_seen: Keys::default(),
        fingers: Contacts::new(),
        leds: LEDS_AT_START,
    };
    ui.draw_everything();
    if let Err(error) = system::lcd_power() {
        ui.message(format_args!("LCD power: {error:?}"), 152);
    }

    let mut ticker = Ticker::every(Duration::from_millis(100));
    loop {
        match select(EVENTS.receive(), ticker.next()).await {
            Either::First(Event::Keys(keys)) => ui.show_keys(keys),
            Either::First(Event::Touch(fingers)) => ui.show_touch(fingers),
            Either::First(Event::TouchFailed(error)) => {
                ui.fingers.clear();
                ui.message(format_args!("Touchscreen: {error:?}"), 138);
            }
            Either::Second(()) => ui.show_uptime(),
        }
    }
}

struct Ui {
    lcd: Display,
    keys_seen: Keys,
    fingers: Contacts,
    leds: Modes,
}

impl Ui {
    fn draw_everything(&mut self) {
        let Ok(()) = self.lcd.clear(BACKGROUND);
        self.text("Hello, world!", 160, 22, TITLE, Alignment::Center);
        self.text(
            "Rust + Embassy, bare metal on HP Prime G2",
            160,
            36,
            SMALL,
            Alignment::Center,
        );
        self.show_keys(Keys::default());
        self.clear_canvas();
        self.draw_buttons();

        let destination = if system::restarts_into_recovery() {
            "recovery mode"
        } else {
            "HP firmware"
        };
        let mut text = String::<64>::new();
        let _ = write!(text, "Backspace: clear   Esc: restart to {destination}");
        self.text(&text, 160, 234, SMALL, Alignment::Center);
    }

    fn clear_canvas(&mut self) {
        let border = CANVAS.offset(1);
        let Ok(()) = self.lcd.fill_solid(&border, Rgb888::CSS_LIGHT_GRAY);
        let Ok(()) = self.lcd.fill_solid(&CANVAS, Rgb888::BLACK);
        self.message(format_args!("Draw here with your fingers"), 121);
    }

    /// A line of text on the canvas.
    fn message(&mut self, message: core::fmt::Arguments, y: i32) {
        let mut text = String::<50>::new();
        let _ = text.write_fmt(message);
        self.text(&text, 160, y, SMALL, Alignment::Center);
    }

    fn show_keys(&mut self, keys: Keys) {
        if keys.contains(Key::Backspace) {
            self.clear_canvas();
        }
        self.keys_seen = self.keys_seen.union(keys);

        let mut text = String::<64>::new();
        for key in keys.iter() {
            let separator = if text.is_empty() { "" } else { " + " };
            let _ = write!(text, "{separator}{}", key.label());
        }
        // After the keys are released, the last ones stay visible.
        if !keys.is_empty() || self.keys_seen.is_empty() {
            let area = Rectangle::new(Point::new(8, 43), Size::new(210, 20));
            let Ok(()) = self.lcd.fill_solid(&area, BACKGROUND);
            if self.keys_seen.is_empty() {
                let _ = text.push_str("Press a key");
            }
            let mut lcd = self.lcd.clipped(&area);
            let Ok(_) = Text::new(&text, Point::new(8, 58), TITLE).draw(&mut lcd);
        }

        text.clear();
        let all = Key::ALL.len() - 1; // Esc restarts before it gets here
        let _ = write!(text, "{} of {all} keys", self.keys_seen.len());
        self.text(&text, 312, 58, SMALL_REPLACE, Alignment::Right);
    }

    fn draw_buttons(&mut self) {
        for ((area, name, color), mode) in BUTTONS.into_iter().zip(self.leds) {
            let (state, text_color) = match mode {
                Mode::Off => ("off", color),
                Mode::On => ("on", Rgb888::BLACK),
                Mode::Blinking => ("blinking", Rgb888::BLACK),
            };
            let Ok(()) = self.lcd.fill_solid(&area, color);
            if mode == Mode::Off {
                let Ok(()) = self.lcd.fill_solid(&area.offset(-1), Rgb888::BLACK);
            }
            let mut text = String::<16>::new();
            let _ = write!(text, "{name}: {state}");
            let style = MonoTextStyle::new(&FONT_6X10, text_color);
            let Point { x, y } = area.center();
            self.text(&text, x, y + 3, style, Alignment::Center);
        }
    }

    fn show_touch(&mut self, fingers: Contacts) {
        for finger in &fingers {
            // Only a finger that has just come down presses a button.
            if !self.fingers.iter().any(|last| last.id == finger.id) {
                self.press(finger.position);
            }
        }
        self.draw(fingers);
    }

    /// Switch the LED whose button is at this position: off, on, blinking.
    fn press(&mut self, position: Point) {
        for ((area, ..), mode) in BUTTONS.iter().zip(&mut self.leds) {
            if area.contains(position) {
                *mode = match mode {
                    Mode::Off => Mode::On,
                    Mode::On => Mode::Blinking,
                    Mode::Blinking => Mode::Off,
                };
                LED_MODES.signal(self.leds);
                self.draw_buttons();
                return;
            }
        }
    }

    /// Connect the new position of each finger with its last one.
    fn draw(&mut self, fingers: Contacts) {
        let mut canvas = self.lcd.clipped(&CANVAS);
        for finger in &fingers {
            let color = COLORS[finger.id as usize % COLORS.len()];
            let last = self.fingers.iter().find(|last| last.id == finger.id);
            if let Some(last) = last {
                let Ok(()) = Line::new(last.position, finger.position)
                    .into_styled(PrimitiveStyle::with_stroke(color, 3))
                    .draw(&mut canvas);
            }
            let Ok(()) = Circle::with_center(finger.position, 3)
                .into_styled(PrimitiveStyle::with_fill(color))
                .draw(&mut canvas);
        }

        if let Some(finger) = fingers.first() {
            let mut text = String::<64>::new();
            let Point { x, y } = finger.position;
            let _ = write!(text, "x {x:3}  y {y:3}  fingers {}", fingers.len());
            self.text(&text, 8, 221, SMALL_REPLACE, Alignment::Left);
        }
        self.fingers = fingers;
    }

    fn show_uptime(&mut self) {
        let uptime = Instant::now().as_millis();
        let mut text = String::<32>::new();
        let _ = write!(text, "uptime {}.{} s", uptime / 1000, uptime / 100 % 10);
        self.text(&text, 312, 221, SMALL_REPLACE, Alignment::Right);
    }

    fn text(
        &mut self,
        text: &str,
        x: i32,
        y: i32,
        style: MonoTextStyle<Rgb888>,
        alignment: Alignment,
    ) {
        let Ok(_) =
            Text::with_alignment(text, Point::new(x, y), style, alignment).draw(&mut self.lcd);
    }
}

#[embassy_executor::task]
async fn watch_keypad(mut keypad: Keypad) {
    loop {
        let keys = keypad.changed().await;
        EVENTS.send(Event::Keys(keys)).await;
    }
}

#[embassy_executor::task]
async fn watch_touchscreen(mut touch: Touch) {
    loop {
        let event = match touch.changed().await {
            Ok(fingers) => Event::Touch(fingers),
            Err(error) => Event::TouchFailed(error),
        };
        EVENTS.send(event).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    On,
    Blinking,
}

/// What each LED does, in the order red, green, blue.
type Modes = [Mode; 3];

const LEDS_AT_START: Modes = [Mode::Off, Mode::On, Mode::Off];

/// The buttons send new modes here.
static LED_MODES: Signal<CriticalSectionRawMutex, Modes> = Signal::new();

#[embassy_executor::task]
async fn run_leds(mut leds: Leds) {
    let mut ticker = Ticker::every(Duration::from_millis(500));
    let mut modes = LEDS_AT_START;
    let mut blink = true;
    loop {
        match select(ticker.next(), LED_MODES.wait()).await {
            Either::First(()) => blink = !blink,
            Either::Second(new_modes) => modes = new_modes,
        }
        for (led, mode) in Led::ALL.into_iter().zip(modes) {
            let on = match mode {
                Mode::Off => false,
                Mode::On => true,
                Mode::Blinking => blink,
            };
            leds.set(led, on);
        }
    }
}
