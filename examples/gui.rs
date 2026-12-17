//! Switches, buttons, a bar and a gauge with the embedded-gui crate. The
//! switches turn the LEDs on and off, the bar sets the screen brightness, the
//! gauge counts the seconds since the start.
//!
//! cargo run --release --example gui
//!
//! Touch a switch or button, or choose one with Up and Down and press Enter.
//! Drag along the bar, or press Left and Right, for the brightness.
//!
//! embedded-gui keeps the widgets and their state and draws them on a canvas.
//! The program passes it the keys and touches, reads back what changed, and
//! sets the LEDs and the backlight to match. Two tasks pass on the keys and
//! the touches through a channel; the main task does everything else.

#![no_std]
#![no_main]

use core::fmt::Write;

use embassy_futures::select::{Either, select};
use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, channel::Channel};
use embassy_time::{Duration, Instant, Ticker};
use embedded_graphics::{
    mono_font::{
        MonoFont, MonoTextStyle,
        ascii::{FONT_6X10, FONT_7X13, FONT_9X15_BOLD},
    },
    pixelcolor::{BinaryColor, Rgb565, Rgb888},
    prelude::*,
    text::{Alignment, Baseline, Text},
};
use embedded_gui::{
    GuiContext,
    font::{Font, FontId},
    geometry::{EdgeInsets, Rect},
    input::{InputEvent, PointerButton, PointerState, UiEvent},
    style::Style,
    widget::WidgetId,
};
use hp_prime_g2::{
    Board, Spawner,
    display::Canvas,
    keypad::{Key, Keypad},
    leds::Led,
    touch::Touch,
};

enum Input {
    Key(Key),
    /// Where the first finger is now, or `None` when no finger touches.
    Finger(Option<Point>),
}

static INPUT: Channel<CriticalSectionRawMutex, Input, 16> = Channel::new();

/// The bar for the brightness. A touch a little above or below it counts too.
const BAR: Rect = Rect::new(8, 164, 304, 20);
const BAR_MARGIN: i32 = 10;
const GAUGE: Rect = Rect::new(170, 26, 142, 114);
/// LEDs that blink are on for this long, then off for as long.
const BLINK: Duration = Duration::from_millis(250);

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    spawner.spawn(read_keys(board.keypad).unwrap());
    spawner.spawn(read_touch(board.touch).unwrap());

    let mut display = board.display;
    let mut leds = board.leds;
    let mut canvas = Canvas::new();
    let mut screen = Screen::new();
    let mut brightness = 50;
    // Whether the finger that is down started on the bar.
    let mut on_bar = false;
    let mut finger_down = false;

    let start = Instant::now();
    let mut last = start;
    let mut ticker = Ticker::every(BLINK);
    loop {
        // Show the state of the widgets: on the screen, the LEDs and the backlight.
        let time = Instant::now() - start;
        let dark_half = (time.as_ticks() / BLINK.as_ticks()) % 2 == 1;
        for (led, on) in screen.leds() {
            leds.set(led, on && !(screen.blinking() && dark_half));
        }
        display.set_brightness(brightness);
        screen.draw(&mut canvas, brightness, time.as_secs());
        display.show(&canvas).await;

        // Wait for a key, a touch or the next tick, then take all that came.
        let first = match select(INPUT.receive(), ticker.next()).await {
            Either::First(input) => Some(input),
            Either::Second(()) => None,
        };
        for input in first
            .into_iter()
            .chain(core::iter::from_fn(|| INPUT.try_receive().ok()))
        {
            match input {
                Input::Key(Key::Up) => screen.input(InputEvent::Up),
                Input::Key(Key::Down) => screen.input(InputEvent::Down),
                Input::Key(Key::Enter) => screen.input(InputEvent::Select),
                Input::Key(Key::Left) => brightness = brightness.saturating_sub(10).max(10),
                Input::Key(Key::Right) => brightness = (brightness + 10).min(100),
                Input::Key(_) => {}
                Input::Finger(Some(point)) => {
                    if !finger_down {
                        finger_down = true;
                        on_bar = point.y >= BAR.y - BAR_MARGIN
                            && point.y < BAR.y + BAR.h as i32 + BAR_MARGIN;
                        if !on_bar {
                            screen.pointer(point, PointerState::Pressed);
                        }
                    } else if !on_bar {
                        screen.pointer(point, PointerState::Moved);
                    }
                    if on_bar {
                        let percent = (point.x - BAR.x) * 100 / BAR.w as i32;
                        brightness = percent.clamp(10, 100) as u8;
                    }
                }
                Input::Finger(None) => {
                    if finger_down && !on_bar {
                        screen.pointer(screen.last_point, PointerState::Released);
                    }
                    finger_down = false;
                }
            }
        }

        let now = Instant::now();
        screen.tick((now - last).as_millis() as u32);
        last = now;
    }
}

#[embassy_executor::task]
async fn read_keys(mut keypad: Keypad) {
    loop {
        INPUT.send(Input::Key(keypad.next_press().await)).await;
    }
}

#[embassy_executor::task]
async fn read_touch(mut touch: Touch) {
    loop {
        // After an error, try again: the touch task retries the controller.
        if let Ok(fingers) = touch.changed().await {
            let point = fingers.first().map(|finger| finger.position);
            INPUT.send(Input::Finger(point)).await;
        }
    }
}

/// The widgets, and which is which.
struct Screen {
    gui: GuiContext<'static, 16, 32, 16>,
    switches: [(WidgetId, Led); 3],
    blink: WidgetId,
    gauge: WidgetId,
    bar: WidgetId,
    all_on: WidgetId,
    all_off: WidgetId,
    last_point: Point,
}

impl Screen {
    fn new() -> Self {
        let mut gui = GuiContext::new(Rect::new(0, 0, 320, 240));
        let mut button = Style::button().with_font(FontId::Dynamic(&NORMAL));
        // Center the 13 pixel high text in a 24 pixel high widget.
        button.padding = EdgeInsets::symmetric(6, 4);
        let title = Style::label().with_font(FontId::Dynamic(&TITLE));
        let small = Style::label().with_font(FontId::Dynamic(&SMALL));

        // Widgets added later are drawn on top of earlier ones.
        gui.add_panel(Rect::new(0, 0, 320, 240), Style::panel())
            .unwrap();
        gui.add_label(
            Rect::new(8, 5, 304, 15),
            "embedded-gui on the HP Prime G2",
            title,
        )
        .unwrap();
        let mut switch = |y: i32, text: &'static str, on: bool| {
            gui.add_toggle(Rect::new(8, y, 150, 24), text, on, button)
        };
        let switches = [
            (switch(26, "Red LED", false).unwrap(), Led::Red),
            (switch(56, "Green LED", true).unwrap(), Led::Green),
            (switch(86, "Blue LED", false).unwrap(), Led::Blue),
        ];
        let blink = gui
            .add_checkbox(Rect::new(8, 116, 150, 24), "Blink", false, button)
            .unwrap();
        // An arc from bottom left, over the top, to bottom right: 0 to 60 seconds.
        let gauge = gui
            .add_arc_gauge(GAUGE, 0.0, 0.0, 60.0, 135, 405, 10, false, button)
            .unwrap();
        // "uptime" is 6 letters of 6 pixels, under the time in the middle.
        let uptime = Rect::new(GAUGE.x + GAUGE.w as i32 / 2 - 18, GAUGE.y + 74, 36, 10);
        gui.add_label(uptime, "uptime", small).unwrap();
        let bar = gui.add_progress_bar(BAR, 0.5, Style::progress()).unwrap();
        let all_on = gui
            .add_button(Rect::new(8, 192, 148, 26), "All on", button)
            .unwrap();
        let all_off = gui
            .add_button(Rect::new(164, 192, 148, 26), "All off", button)
            .unwrap();
        let help = "Up/Down: choose  Enter: press  Left/Right: light";
        gui.add_label(Rect::new(8, 226, 304, 10), help, small)
            .unwrap();

        Screen {
            gui,
            switches,
            blink,
            gauge,
            bar,
            all_on,
            all_off,
            last_point: Point::zero(),
        }
    }

    /// The LEDs as the switches say.
    fn leds(&self) -> impl Iterator<Item = (Led, bool)> + '_ {
        self.switches
            .iter()
            .map(|&(id, led)| (led, self.gui.toggle_value(id) == Some(true)))
    }

    fn blinking(&self) -> bool {
        self.gui.checked_value(self.blink) == Some(true)
    }

    fn pointer(&mut self, point: Point, state: PointerState) {
        self.last_point = point;
        let (x, y) = (point.x, point.y);
        self.input(InputEvent::Pointer {
            x,
            y,
            state,
            button: PointerButton::Primary,
        });
    }

    /// Pass on a key or touch, then act on the buttons that were pressed.
    /// Switches and the checkbox change by themselves.
    fn input(&mut self, event: InputEvent) {
        let _ = self.gui.handle_input(event);
        while let Some(event) = self.gui.pop_event() {
            let on = match event {
                UiEvent::Clicked(id) if id == self.all_on => true,
                UiEvent::Clicked(id) if id == self.all_off => false,
                _ => continue,
            };
            for (id, _) in self.switches {
                let _ = self.gui.set_toggle(id, on);
            }
        }
    }

    /// Let embedded-gui know how much time passed, for presses held long.
    fn tick(&mut self, milliseconds: u32) {
        let _ = self.gui.tick_input(milliseconds);
        while self.gui.pop_event().is_some() {}
    }

    fn draw(&mut self, canvas: &mut Canvas, brightness: u8, seconds: u64) {
        let _ = self
            .gui
            .set_progress(self.bar, f32::from(brightness) / 100.0);
        let _ = self.gui.set_gauge_value(self.gauge, (seconds % 60) as f32);
        // embedded-gui draws in 16-bit colors; the canvas takes 24-bit ones.
        let Ok(()) = self.gui.render(&mut canvas.color_converted::<Rgb565>());

        // Text that changes is drawn with embedded-graphics, over the widgets.
        let mut text = heapless::String::<24>::new();
        let _ = write!(text, "{}:{:02}", seconds / 60, seconds % 60);
        let center = Point::new(GAUGE.x + GAUGE.w as i32 / 2, GAUGE.y + 62);
        let style = MonoTextStyle::new(&FONT_9X15_BOLD, Rgb888::WHITE);
        let Ok(_) = Text::with_alignment(&text, center, style, Alignment::Center).draw(canvas);

        text.clear();
        let _ = write!(text, "Brightness {brightness} %");
        let style = MonoTextStyle::new(&FONT_7X13, Rgb888::WHITE);
        let corner = Point::new(BAR.x, BAR.y - 4);
        let Ok(_) = Text::new(&text, corner, style).draw(canvas);
    }
}

static SMALL: TopAligned = TopAligned(&FONT_6X10);
static NORMAL: TopAligned = TopAligned(&FONT_7X13);
static TITLE: TopAligned = TopAligned(&FONT_9X15_BOLD);

/// An embedded-graphics font for embedded-gui. embedded-gui takes these fonts
/// as they are too (`FontId::MonoFont`), but then draws the letters too high,
/// half above their widget.
struct TopAligned(&'static MonoFont<'static>);

impl Font for TopAligned {
    fn advance(&self) -> u32 {
        self.0.character_size.width + self.0.character_spacing
    }

    fn line_height(&self) -> u32 {
        self.0.character_size.height
    }

    fn draw_glyph(&self, letter: char, draw_pixel: &mut dyn FnMut(i32, i32)) {
        let mut buffer = [0; 4];
        let letter = letter.encode_utf8(&mut buffer);
        let style = MonoTextStyle::new(self.0, BinaryColor::On);
        let text = Text::with_baseline(letter, Point::zero(), style, Baseline::Top);
        let Ok(_) = text.draw(&mut Pixels(draw_pixel));
    }
}

/// Passes the pixels of a letter on to embedded-gui.
struct Pixels<'a>(&'a mut dyn FnMut(i32, i32));

impl OriginDimensions for Pixels<'_> {
    fn size(&self) -> Size {
        Size::new(u32::MAX, u32::MAX)
    }
}

impl DrawTarget for Pixels<'_> {
    type Color = BinaryColor;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<BinaryColor>>,
    {
        for Pixel(point, color) in pixels {
            if color.is_on() {
                (self.0)(point.x, point.y);
            }
        }
        Ok(())
    }
}
