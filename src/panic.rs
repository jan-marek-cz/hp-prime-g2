//! Shows the panic message on the screen until Esc is pressed. If the screen is
//! not up yet, at least the green LED stays on.

use core::fmt::Write;
use core::panic::PanicInfo;

use embassy_time::{Duration, block_for};
use embedded_graphics::{
    mono_font::{MonoTextStyle, ascii::FONT_6X10},
    pixelcolor::Rgb888,
    prelude::*,
    text::Text,
};
use heapless::String;

use crate::{display::Display, keypad, system};

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    aarch32_cpu::interrupt::disable();

    let mut message = String::<1024>::new();
    let _ = write!(
        Wrap {
            out: &mut message,
            column: 0
        },
        "{info}\n\nEsc: restart into recovery mode"
    );

    // Safety: interrupts are off and we never return, so nobody else draws.
    let mut display = unsafe { Display::steal() };
    let Ok(()) = display.clear(Rgb888::CSS_DARK_RED);
    let Ok(_) = Text::new(
        &message,
        Point::new(4, 12),
        MonoTextStyle::new(&FONT_6X10, Rgb888::WHITE),
    )
    .draw(&mut display);

    while !keypad::esc_down() {
        system::feed_watchdog();
        block_for(Duration::from_millis(20));
    }
    system::restart_into_recovery()
}

/// Breaks lines at the width of the screen.
struct Wrap<'a> {
    out: &'a mut String<1024>,
    column: usize,
}

impl Write for Wrap<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for c in s.chars() {
            if self.column == 52 && c != '\n' {
                self.out.push('\n').map_err(|_| core::fmt::Error)?;
                self.column = 0;
            }
            self.out.push(c).map_err(|_| core::fmt::Error)?;
            self.column = if c == '\n' { 0 } else { self.column + 1 };
        }
        Ok(())
    }
}
