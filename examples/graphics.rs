//! Shapes, fonts and a smooth animation. Up and Down change the brightness.
//!
//! cargo run --release --example graphics
//!
//! Each picture is drawn on a `Canvas` in RAM and then shown in one go, so the
//! moving balls do not flicker. A second task reads the keypad and passes the
//! brightness on through a `Signal`.

#![no_std]
#![no_main]

use core::fmt::Write;

use embassy_sync::{blocking_mutex::raw::CriticalSectionRawMutex, signal::Signal};
use embassy_time::Instant;
use embedded_graphics::{
    mono_font::{
        MonoTextStyle,
        ascii::{FONT_6X10, FONT_9X15_BOLD, FONT_10X20},
    },
    pixelcolor::Rgb888,
    prelude::*,
    primitives::{
        Arc, Circle, Ellipse, Line, PrimitiveStyle, PrimitiveStyleBuilder, Rectangle,
        RoundedRectangle, Triangle,
    },
    text::{Alignment, Text},
};
use heapless::String;
use hp_prime_g2::{
    Board, Spawner,
    display::Canvas,
    keypad::{Key, Keypad},
};

static BRIGHTNESS: Signal<CriticalSectionRawMutex, u8> = Signal::new();

struct Ball {
    position: Point,
    speed: Point,
    radius: i32,
    color: Rgb888,
}

impl Ball {
    /// Move, and bounce off the edges of `area`.
    fn step(&mut self, area: &Rectangle) {
        self.position += self.speed;
        let bottom_right = area.bottom_right().unwrap();
        if self.position.x - self.radius < area.top_left.x
            || self.position.x + self.radius > bottom_right.x
        {
            self.speed.x = -self.speed.x;
        }
        if self.position.y - self.radius < area.top_left.y
            || self.position.y + self.radius > bottom_right.y
        {
            self.speed.y = -self.speed.y;
        }
    }
}

#[hp_prime_g2::main]
async fn main(spawner: Spawner, board: Board) {
    let mut display = board.display;
    spawner.spawn(read_brightness_keys(board.keypad).unwrap());

    let mut canvas = Canvas::new();
    let arena = Rectangle::new(Point::new(170, 40), Size::new(140, 170));
    let mut balls = [
        (
            Point::new(200, 80),
            Point::new(2, 3),
            10,
            Rgb888::CSS_ORANGE,
        ),
        (
            Point::new(260, 150),
            Point::new(-3, 2),
            14,
            Rgb888::CSS_DEEP_SKY_BLUE,
        ),
        (
            Point::new(230, 120),
            Point::new(1, -4),
            7,
            Rgb888::CSS_LIME_GREEN,
        ),
    ]
    .map(|(position, speed, radius, color)| Ball {
        position,
        speed,
        radius,
        color,
    });

    let mut brightness = 50;
    let mut frames = 0u32;
    let mut second_start = Instant::now();
    let mut fps = 0;
    loop {
        if let Some(new_brightness) = BRIGHTNESS.try_take() {
            brightness = new_brightness;
            display.set_brightness(brightness);
        }
        for ball in &mut balls {
            ball.step(&arena);
        }

        draw_scene(&mut canvas, &arena, &balls, brightness, fps);
        display.show(&canvas).await;

        frames += 1;
        if second_start.elapsed().as_millis() >= 1000 {
            fps = frames;
            frames = 0;
            second_start = Instant::now();
        }
    }
}

fn draw_scene(canvas: &mut Canvas, arena: &Rectangle, balls: &[Ball], brightness: u8, fps: u32) {
    canvas.clear(Rgb888::new(16, 16, 40)).unwrap();

    // Text in three fonts
    let title = MonoTextStyle::new(&FONT_10X20, Rgb888::WHITE);
    let bold = MonoTextStyle::new(&FONT_9X15_BOLD, Rgb888::CSS_GOLD);
    let small = MonoTextStyle::new(&FONT_6X10, Rgb888::CSS_LIGHT_GRAY);
    Text::with_alignment(
        "embedded-graphics",
        Point::new(160, 24),
        title,
        Alignment::Center,
    )
    .draw(canvas)
    .unwrap();

    // Shapes on the left
    let outline = |color| PrimitiveStyle::with_stroke(color, 2);
    let filled = PrimitiveStyle::with_fill;
    Rectangle::new(Point::new(10, 45), Size::new(60, 40))
        .into_styled(filled(Rgb888::CSS_CRIMSON))
        .draw(canvas)
        .unwrap();
    RoundedRectangle::with_equal_corners(
        Rectangle::new(Point::new(80, 45), Size::new(70, 40)),
        Size::new(12, 12),
    )
    .into_styled(
        PrimitiveStyleBuilder::new()
            .fill_color(Rgb888::CSS_TEAL)
            .stroke_color(Rgb888::WHITE)
            .stroke_width(2)
            .build(),
    )
    .draw(canvas)
    .unwrap();
    Triangle::new(Point::new(10, 150), Point::new(40, 95), Point::new(70, 150))
        .into_styled(filled(Rgb888::CSS_GOLD))
        .draw(canvas)
        .unwrap();
    Circle::new(Point::new(85, 95), 55)
        .into_styled(outline(Rgb888::CSS_VIOLET))
        .draw(canvas)
        .unwrap();
    Arc::new(Point::new(95, 105), 35, 0.0.deg(), 270.0.deg())
        .into_styled(outline(Rgb888::CSS_ORANGE))
        .draw(canvas)
        .unwrap();
    Ellipse::new(Point::new(10, 160), Size::new(140, 30))
        .into_styled(filled(Rgb888::CSS_SLATE_BLUE))
        .draw(canvas)
        .unwrap();
    for i in 0..8 {
        let x = 10 + i * 18;
        Line::new(Point::new(x, 200), Point::new(x + 12, 225))
            .into_styled(outline(Rgb888::CSS_LIGHT_GREEN))
            .draw(canvas)
            .unwrap();
    }

    // The bouncing balls
    arena
        .into_styled(outline(Rgb888::CSS_GRAY))
        .draw(canvas)
        .unwrap();
    for ball in balls {
        Circle::with_center(ball.position, 2 * ball.radius as u32)
            .into_styled(filled(ball.color))
            .draw(canvas)
            .unwrap();
    }

    let mut text = String::<64>::new();
    let _ = write!(text, "{fps} frames/s");
    Text::with_alignment(&text, Point::new(240, 228), bold, Alignment::Center)
        .draw(canvas)
        .unwrap();
    text.clear();
    let _ = write!(text, "Up/Down: brightness {brightness} %");
    Text::new(&text, Point::new(10, 238), small)
        .draw(canvas)
        .unwrap();
}

#[embassy_executor::task]
async fn read_brightness_keys(mut keypad: Keypad) {
    let mut brightness: u8 = 50;
    loop {
        brightness = match keypad.next_press().await {
            Key::Up => (brightness + 10).min(100),
            Key::Down => brightness.saturating_sub(10).max(10),
            _ => continue,
        };
        BRIGHTNESS.signal(brightness);
    }
}
