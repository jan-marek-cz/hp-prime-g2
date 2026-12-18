//! The 320x240 screen, a drawing target for [`embedded_graphics`].
//!
//! ```ignore
//! let mut display = board.display;
//! display.clear(Rgb888::BLACK).unwrap();
//! ```
//!
//! What is drawn on the [`Display`] shows up right away. For animations, draw
//! each picture on a [`Canvas`] first and then [`show`](Display::show) it.
//!
//! The hardware: the chip's LCDIF display controller continuously sends a
//! framebuffer in RAM to an ILI9322 panel. The panel has an 8-bit bus and
//! receives red, green and blue one after the other, so every pixel takes three
//! clock cycles. The configuration follows `mxsfb.c`, `ili9322.c` and
//! `imx6ull-14x14-prime.dts` from the Linux port.

use alloc::{boxed::Box, vec};
use core::convert::Infallible;

use aarch32_cpu::asm::dsb;
use embassy_time::{Duration, Instant, Timer, block_for};
use embedded_graphics::{
    pixelcolor::{Rgb888, raw::RawU24},
    prelude::*,
    primitives::Rectangle,
};

use crate::gpio::{Output, mux};
use crate::mmio::{ANATOP, CCM, GPIO2, GPIO3, GPIO4, LCDIF, PWM7, modify, read, write};

/// In pixels.
pub const WIDTH: usize = 320;
/// In pixels.
pub const HEIGHT: usize = 240;

// Display timing: pulse width, back porch, front porch.
const HSYNC: [u32; 3] = [1, 71, 100]; // in clock cycles
const VSYNC: [u32; 3] = [1, 17, 6]; // in lines
/// Three clock cycles per pixel.
const LINE_CLOCKS: u32 = WIDTH as u32 * 3;

/// One `0x00RRGGBB` word per pixel.
#[unsafe(link_section = ".framebuffer")]
static mut FRAMEBUFFER: [u32; WIDTH * HEIGHT] = [0; WIDTH * HEIGHT];

pub fn framebuffer_address() -> usize {
    &raw const FRAMEBUFFER as usize
}

/// The screen. Whatever is drawn shows up immediately: the display controller
/// reads the framebuffer 60 times per second on its own.
pub struct Display(());

impl Display {
    /// Power up the screen. The order of steps is the one from the ILI9322
    /// datasheet, chapter 10.1. Takes about 0.8 s.
    pub(crate) async fn init() -> Self {
        let mut display = Self(());
        let Ok(()) = display.clear(Rgb888::BLACK);

        let mut backlight = Backlight::off();
        let mut panel = Panel::hold_in_reset();
        Timer::after_millis(20).await;

        // The panel needs a running pixel clock before it leaves reset.
        start_pixel_clock();
        start_controller();

        panel.configure().await;
        backlight.on();
        display
    }

    /// Access the framebuffer from the panic handler.
    ///
    /// # Safety
    /// Nothing else may be drawing.
    pub(crate) unsafe fn steal() -> Self {
        Self(())
    }

    /// Set the backlight: 0 is off, 100 is the brightest. It starts at 50.
    pub fn set_brightness(&mut self, percent: u8) {
        let percent = percent.min(100) as u32;
        write(PWM7 + 0x0C, BACKLIGHT_PERIOD * percent / 100); // PWMSAR
    }

    /// Wait until the display controller has sent the next complete picture to
    /// the panel. This happens 60 times per second.
    pub async fn next_frame(&mut self) {
        const CTRL1_CLR: usize = LCDIF + 0x18;
        const FRAME_DONE: u32 = 1 << 9;
        write(CTRL1_CLR, FRAME_DONE);
        // Never wait for more than a frame and a bit, whatever happens.
        let deadline = Instant::now() + Duration::from_millis(20);
        while read(LCDIF + 0x10) & FRAME_DONE == 0 && Instant::now() < deadline {
            Timer::after_micros(200).await;
        }
    }

    /// Copy a canvas to the screen, right after the next picture was sent to
    /// the panel. This takes about 2 ms.
    pub async fn show(&mut self, canvas: &Canvas) {
        self.next_frame().await;
        let framebuffer = (&raw mut FRAMEBUFFER).cast::<u32>();
        // Safety: both have WIDTH * HEIGHT pixels.
        unsafe { framebuffer.copy_from_nonoverlapping(canvas.pixels.as_ptr(), WIDTH * HEIGHT) };
    }
}

/// A picture of the whole screen in RAM, a drawing target like the [`Display`].
/// Nothing of it is visible until it is passed to [`Display::show`].
pub struct Canvas {
    pixels: Box<[u32]>,
}

impl Canvas {
    /// A black canvas. Uses 300 KiB of the heap.
    pub fn new() -> Self {
        Self {
            pixels: vec![0; WIDTH * HEIGHT].into_boxed_slice(),
        }
    }
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginDimensions for Canvas {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Canvas {
    type Color = Rgb888;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb888>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Infallible> {
        for Pixel(Point { x, y }, color) in pixels {
            if (0..WIDTH as i32).contains(&x) && (0..HEIGHT as i32).contains(&y) {
                self.pixels[y as usize * WIDTH + x as usize] = RawU24::from(color).into_inner();
            }
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Rgb888) -> Result<(), Infallible> {
        let area = area.intersection(&self.bounding_box());
        let Some(bottom_right) = area.bottom_right() else {
            return Ok(());
        };
        let value = RawU24::from(color).into_inner();
        let (left, right) = (area.top_left.x as usize, bottom_right.x as usize);
        for y in area.top_left.y as usize..=bottom_right.y as usize {
            self.pixels[y * WIDTH + left..=y * WIDTH + right].fill(value);
        }
        Ok(())
    }
}

/// PLL3 runs at 480 MHz after a start in recovery mode: the boot ROM needs it
/// for USB. Started from the flash, the boot ROM may leave it off. Then
/// switch it on.
fn start_pll3() {
    const PLL_USB1: usize = ANATOP + 0x10;
    const SET: usize = 4;
    const CLR: usize = 8;
    const LOCK: u32 = 1 << 31;
    const BYPASS: u32 = 1 << 16;
    const ENABLE: u32 = 1 << 13;
    const POWER: u32 = 1 << 12;
    const DIV_SELECT: u32 = 0b11; // 0: 480 MHz

    let running = LOCK | ENABLE | POWER;
    if read(PLL_USB1) & (running | BYPASS | DIV_SELECT) == running {
        return;
    }
    write(PLL_USB1 + CLR, DIV_SELECT);
    write(PLL_USB1 + SET, POWER | ENABLE);
    for _ in 0..100 {
        if read(PLL_USB1) & LOCK != 0 {
            break;
        }
        block_for(Duration::from_micros(10));
    }
    write(PLL_USB1 + CLR, BYPASS);
}

/// The pixel clock is PLL3 PFD1 (540 MHz) / 6 / 5 = 18 MHz.
fn start_pixel_clock() {
    const CCGR5_LCDIF_PIXEL: u32 = 0b11 << 10;
    start_pll3();
    modify(CCM + 0x74, CCGR5_LCDIF_PIXEL, 0);

    let pfd_480 = ANATOP + 0xF0;
    write(pfd_480 + 4, 1 << 15); // gate PFD1 ...
    modify(pfd_480, 0x3F << 8, 16 << 8); // ... 480 MHz * 18 / 16 ...
    write(pfd_480 + 8, 1 << 15); // ... and ungate

    // CSCDR2: source = PLL3 PFD1, divide by 6. CBCMR: divide by 5.
    modify(CCM + 0x38, 0x1FF << 9, 5 << 15 | (6 - 1) << 12);
    modify(CCM + 0x18, 7 << 23, (5 - 1) << 23);

    modify(CCM + 0x70, 0, 0b11 << 28); // LCDIF bus clock
    modify(CCM + 0x74, 0, CCGR5_LCDIF_PIXEL);
}

/// Let the LCDIF continuously send the framebuffer to the panel.
fn start_controller() {
    const SET: usize = 4;
    const CLR: usize = 8;

    for (mux_offset, pad_offset) in (0x104..=0x110) // clock, enable, hsync, vsync
        .step_by(4)
        .zip((0x390..).step_by(4))
        .chain((0x118..=0x134).step_by(4).zip((0x3A4..).step_by(4)))
    // data 0-7
    {
        mux(mux_offset, pad_offset, 0, 0x79);
    }

    // Reset the block, as described in the reference manual.
    const RESET: u32 = 1 << 31;
    const CLOCK_GATE: u32 = 1 << 30;
    write(LCDIF + CLR, RESET);
    wait_until(|| read(LCDIF) & RESET == 0);
    write(LCDIF + CLR, CLOCK_GATE);
    write(LCDIF + SET, RESET);
    wait_until(|| read(LCDIF) & CLOCK_GATE != 0);
    write(LCDIF + CLR, RESET);
    wait_until(|| read(LCDIF) & RESET == 0);
    write(LCDIF + CLR, CLOCK_GATE);
    wait_until(|| read(LCDIF) & CLOCK_GATE == 0);

    const CTRL: u32 = 1 << 19 // don't stop after one frame
        | 1 << 14 // swap bytes: send red first
        | 1 << 10 // 8-bit bus
        | 1 << 8 // 8 bits per transfer
        | 1 << 5; // DMA master
    write(LCDIF, CTRL);
    write(LCDIF + 0x10, 0x7 << 16); // CTRL1: use 3 of the 4 bytes of each word
    write(LCDIF + 0x20, 4 << 21); // CTRL2: up to 16 outstanding DMA requests
    write(LCDIF + 0x30, (HEIGHT as u32) << 16 | LINE_CLOCKS); // TRANSFER_COUNT
    write(LCDIF + 0x40, framebuffer_address() as u32); // CUR_BUF
    write(LCDIF + 0x50, framebuffer_address() as u32); // NEXT_BUF

    let [h_pulse, h_back, h_front] = HSYNC;
    let [v_pulse, v_back, v_front] = VSYNC;
    // VDCTRL0: sync signals active low, enable active high
    write(
        LCDIF + 0x70,
        1 << 28 | 1 << 24 | 1 << 21 | 1 << 20 | v_pulse,
    );
    write(LCDIF + 0x80, v_pulse + v_back + HEIGHT as u32 + v_front); // VDCTRL1
    write(
        LCDIF + 0x90,
        h_pulse << 18 | (h_pulse + h_back + LINE_CLOCKS + h_front),
    ); // VDCTRL2
    write(LCDIF + 0xA0, (h_pulse + h_back) << 16 | (v_pulse + v_back)); // VDCTRL3
    write(LCDIF + 0xB0, 1 << 18 | LINE_CLOCKS); // VDCTRL4: enable sync signals

    dsb(); // the cleared framebuffer must be in memory before the DMA starts
    write(LCDIF + SET, 1 << 17 | 1); // dot clock mode, run
    write(LCDIF + 0x10 + SET, 1 << 24); // recover from FIFO underflows
}

/// A timeout is not fatal, there is nothing better to do than to carry on.
fn wait_until(condition: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_millis(1);
    while !condition() && Instant::now() < deadline {}
}

/// The ILI9322 panel controller, configured over write-only, bit-banged SPI.
struct Panel {
    reset: Output,
    select: Output,
    clock: Output,
    data: Output,
}

impl Panel {
    fn hold_in_reset() -> Self {
        // Reset comes first, so that the panel ignores the other pins changing.
        mux(0x114, 0x3A0, 5, 0x17059); // LCD_RESET = GPIO3_IO04
        let reset = Output::new(GPIO3, 4, false);

        mux(0x1E4, 0x470, 5, 0x70A1); // CSI_DATA00 = GPIO4_IO21
        mux(0x1E8, 0x474, 5, 0x70A1); // CSI_DATA01 = GPIO4_IO22
        mux(0x1EC, 0x478, 5, 0x70A1); // CSI_DATA02 = GPIO4_IO23
        Self {
            reset,
            select: Output::new(GPIO4, 22, true),
            clock: Output::new(GPIO4, 21, true),
            data: Output::new(GPIO4, 23, false),
        }
    }

    async fn configure(&mut self) {
        self.reset.set(true);
        Timer::after_millis(120).await;

        self.write(0x07, 0xEF); // leave standby, turn on the charge pumps
        self.write(0x01, 0x14); // VCOM amplitude
        self.write(0x02, 0x3A); // VCOM high voltage
        self.write(0x05, 0x67); // step-up factors
        for (i, gamma) in [0xA7, 0x55, 0x71, 0x71, 0x73, 0x55, 0x18, 0x62]
            .iter()
            .enumerate()
        {
            self.write(0x10 + i as u8, *gamma);
        }
        // Wait at least 10 frames, then turn the display on. The panel shows
        // white for another 20 frames, hidden by not having the backlight on.
        Timer::after_millis(200).await;
        self.write(0x30, 0x0D);
        Timer::after_millis(400).await;
    }

    fn write(&mut self, register: u8, value: u8) {
        let word = u16::from_be_bytes([register, value]);
        self.select.set(false);
        for bit in (0..16).rev() {
            self.clock.set(false);
            self.data.set(word >> bit & 1 != 0);
            block_for(Duration::from_micros(5));
            self.clock.set(true); // the panel samples on the rising edge
            block_for(Duration::from_micros(5));
        }
        self.select.set(true);
        block_for(Duration::from_micros(5));
    }
}

struct Backlight {
    enable: Output,
}

impl Backlight {
    fn off() -> Self {
        mux(0x1D0, 0x45C, 5, 0x17059); // SD1_DATA3 = GPIO2_IO21
        Self {
            enable: Output::new(GPIO2, 21, false),
        }
    }

    /// 200 Hz PWM at 50 % brightness, the default of the Linux port.
    fn on(&mut self) {
        mux(0x1DC, 0x468, 6, 0x110B0); // CSI_VSYNC = PWM7
        write(PWM7, 0);
        write(PWM7 + 0x10, BACKLIGHT_PERIOD - 2); // PWMPR
        write(PWM7 + 0x0C, BACKLIGHT_PERIOD / 2); // PWMSAR
        write(PWM7, 0b111 << 22 | 2 << 16 | (2 - 1) << 4 | 1); // PERCLK / 2, enable
        self.enable.set(true);
    }
}

/// 24 MHz / 2 / 200 Hz
const BACKLIGHT_PERIOD: u32 = 60_000;

impl OriginDimensions for Display {
    fn size(&self) -> Size {
        Size::new(WIDTH as u32, HEIGHT as u32)
    }
}

impl DrawTarget for Display {
    type Color = Rgb888;
    type Error = Infallible;

    fn draw_iter<I: IntoIterator<Item = Pixel<Rgb888>>>(
        &mut self,
        pixels: I,
    ) -> Result<(), Infallible> {
        let framebuffer = (&raw mut FRAMEBUFFER).cast::<u32>();
        for Pixel(Point { x, y }, color) in pixels {
            if (0..WIDTH as i32).contains(&x) && (0..HEIGHT as i32).contains(&y) {
                let index = y as usize * WIDTH + x as usize;
                // Safety: the index is in bounds.
                unsafe {
                    framebuffer
                        .add(index)
                        .write_volatile(RawU24::from(color).into_inner())
                };
            }
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Rgb888) -> Result<(), Infallible> {
        let area = area.intersection(&self.bounding_box());
        self.draw_iter(area.points().map(|point| Pixel(point, color)))
    }
}

/// Switch the backlight off, whoever owns the display. Before turning off.
pub(crate) fn backlight_off() {
    write(PWM7 + 0x0C, 0); // PWMSAR
}
