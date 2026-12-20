//! What the helper shows on the calculator's screen, the only place to see
//! what goes on in here: a title bar, a line or two per topic ([`Row`]), six
//! small lines for register values, and how to turn the calculator off.
//!
//! ```text
//!  prime helper                 protocol 1
//!  USB   <what USB is doing>
//!  NAND  <ID and status>
//!        <layout, or why it can't be used>
//!  Task  <waiting, reading, writing, restarting>
//!  Block <read, checked, erased or written: which, how far>
//!  Error <the last error,
//!        on two lines>
//!  ------------------------------------------
//!  <six small lines: register values>
//!  Shift, then On: turn off (or why it doesn't, or why not to press RESET)
//! ```
//!
//! The drivers call [`show`] from deep inside their code, so the screen lives
//! in a global, behind a critical section. Drawing is slow (pixel by pixel
//! into uncached memory, roughly a millisecond for a line), so a row is only
//! drawn when its text changes, and [`ScreenUi`] draws the progress of a
//! command at most every 100 ms.

use core::fmt::{self, Arguments, Write};

use embassy_sync::blocking_mutex::{Mutex, raw::CriticalSectionRawMutex};
use embassy_time::{Duration, Instant};
use embedded_graphics::{
    mono_font::{
        MonoFont, MonoTextStyle, MonoTextStyleBuilder,
        ascii::{FONT_6X10, FONT_7X13, FONT_7X13_BOLD, FONT_10X20},
    },
    pixelcolor::Rgb888,
    prelude::*,
    primitives::Rectangle,
    text::{Alignment, Baseline, Text, TextStyleBuilder},
};
use hp_prime_g2::display::{Display, WIDTH};
use prime_protocol::device::{Event, Kind, LinkError, NandError, Ui};
use prime_protocol::{BlockResult, RESULT_FCB, RESULT_UNREADABLE, Status, Trailer, VERSION};

use crate::nand;

/// The lines on the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// "prime helper", the protocol version.
    Title,
    /// What USB is doing: waiting for the cable, connected, configured, ...
    Usb,
    /// The NAND: its ID and layout, or why it can't be used. Two lines.
    Nand,
    /// The current command from the computer.
    Command,
    /// The block a command got to: read n of m, written, ...
    Progress,
    /// The last error. Two lines.
    Error,
    /// Register values for finding faults: free text, rows 0..=5. Small, 52
    /// characters to a line. The NAND driver shows its set-up here; once
    /// that worked, `main` puts the USB registers as the boot ROM left them
    /// on rows 0 to 3, and the chip's ID and boot mode on 4 and 5. If USB
    /// fails after the NAND did, those USB registers and the NAND's findings
    /// take turns on rows 0 to 3 ([`DebugRows`]).
    Debug(u8),
    /// The bottom line: how to turn the calculator off, and while the
    /// helper is unlocked for writing, that Shift+On doesn't.
    Hint,
    /// The bottom line too, in the color of errors: while blocks are left to
    /// write, that RESET would stop half way (`PLAN.md` rule 13).
    Warning,
}

const BACKGROUND: Rgb888 = Rgb888::BLACK;
const TITLE_BAR: Rgb888 = Rgb888::new(0, 48, 112);
const TEXT: Rgb888 = Rgb888::WHITE;
const ERROR: Rgb888 = Rgb888::new(255, 128, 112);
const REGISTERS: Rgb888 = Rgb888::new(160, 192, 224);
/// Labels, the rule and the hint at the bottom.
const DIM: Rgb888 = Rgb888::new(136, 136, 136);

const TITLE_HEIGHT: u32 = 26;
/// The text of the topics starts right of their labels ("Error" is the
/// longest, 5 characters of 7 pixels).
const TOPIC_X: i32 = 46;
const RULE_Y: i32 = 146;
const DEBUG_Y: i32 = 152;
const HINT_Y: i32 = 228;
/// Text ends this far from the right edge of the screen.
const MARGIN: i32 = 4;

/// The rows with a label, in order from the top.
const TOPICS: [Row; 5] = [Row::Usb, Row::Nand, Row::Command, Row::Progress, Row::Error];
/// The debug rows come after the title and the topics, the hint last.
const DEBUG_SLOT: usize = 6;
const DEBUG_ROWS: usize = 6;
const HINT_SLOT: usize = DEBUG_SLOT + DEBUG_ROWS;
const ROWS: usize = HINT_SLOT + 1;
// The debug rows are the slots up to the hint's ([`DebugRows`]).
const _: () = assert!(DEBUG_SLOT + DEBUG_ROWS == HINT_SLOT);

/// The hint, and what it says while Shift+On is off (`PLAN.md` rule 3).
const TURN_OFF: &str = "Shift, then On: turn off";
const NO_TURN_OFF: &str = "Shift+On is off while the helper writes";

/// How often [`ScreenUi`] draws the progress of a command, at most.
const REDRAW: Duration = Duration::from_millis(100);

/// Where a row is on the screen and how it looks.
struct Place {
    /// Which of the [`ROWS`] it is.
    slot: usize,
    /// Top left corner of the first line.
    x: i32,
    y: i32,
    lines: usize,
    /// From the top of one line to the top of the next.
    pitch: i32,
    /// Where the text has to end.
    right: i32,
    font: &'static MonoFont<'static>,
    color: Rgb888,
    background: Rgb888,
    /// Left of the text, for the topics.
    label: &'static str,
}

impl Place {
    /// Pixels from one character to the next.
    fn advance(&self) -> i32 {
        (self.font.character_size.width + self.font.character_spacing) as i32
    }

    fn columns(&self) -> usize {
        ((self.right - self.x) / self.advance()).max(1) as usize
    }
}

/// `None` for debug rows past 5.
fn place(row: Row) -> Option<Place> {
    let topic = |slot, label, y, lines| Place {
        slot,
        x: TOPIC_X,
        y,
        lines,
        pitch: 16,
        right: WIDTH as i32 - MARGIN,
        font: &FONT_7X13,
        color: TEXT,
        background: BACKGROUND,
        label,
    };
    Some(match row {
        Row::Title => Place {
            slot: 0,
            x: 8,
            y: 3,
            lines: 1,
            pitch: 20,
            // Room for the protocol version on the right.
            right: 200,
            font: &FONT_10X20,
            color: TEXT,
            background: TITLE_BAR,
            label: "",
        },
        Row::Usb => topic(1, "USB", 32, 1),
        Row::Nand => topic(2, "NAND", 48, 2),
        Row::Command => topic(3, "Task", 80, 1),
        Row::Progress => topic(4, "Block", 96, 1),
        Row::Error => Place {
            color: ERROR,
            ..topic(5, "Error", 112, 2)
        },
        Row::Debug(n) if usize::from(n) < DEBUG_ROWS => Place {
            slot: DEBUG_SLOT + n as usize,
            x: MARGIN,
            y: DEBUG_Y + 12 * n as i32,
            lines: 1,
            pitch: 12,
            right: WIDTH as i32 - MARGIN,
            font: &FONT_6X10,
            color: REGISTERS,
            background: BACKGROUND,
            label: "",
        },
        Row::Debug(_) => return None,
        Row::Hint | Row::Warning => Place {
            slot: HINT_SLOT,
            x: MARGIN,
            y: HINT_Y,
            lines: 1,
            pitch: 12,
            right: WIDTH as i32 - MARGIN,
            font: &FONT_6X10,
            color: if row == Row::Warning { ERROR } else { DIM },
            background: BACKGROUND,
            label: "",
        },
    })
}

/// The text of a row: printable ASCII (all the fonts have) and line breaks,
/// at most [`RowText::CAPACITY`] characters. Writing it never fails: what
/// doesn't fit is dropped, so that the start still shows.
#[derive(Clone, Copy)]
struct RowText {
    bytes: [u8; RowText::CAPACITY],
    len: usize,
}

impl RowText {
    /// More than the largest row holds (2 lines of 38).
    const CAPACITY: usize = 96;
    const EMPTY: RowText = RowText {
        bytes: [0; RowText::CAPACITY],
        len: 0,
    };

    fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(self.as_bytes()).unwrap_or("")
    }

    /// Drops the label at the start ("NAND: ", "NAND "), in any case: it is
    /// on the screen already.
    fn strip_label(&mut self, label: &str) {
        let (label, text) = (label.as_bytes(), self.as_bytes());
        let n = label.len();
        let separator = |c: &u8| *c == b':' || *c == b' ';
        if n == 0
            || text.len() <= n
            || !text[..n].eq_ignore_ascii_case(label)
            || !separator(&text[n])
        {
            return;
        }
        let start = n + text[n..].iter().take_while(|c| separator(c)).count();
        self.bytes.copy_within(start..self.len, 0);
        self.len -= start;
    }
}

impl Write for RowText {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for c in text.chars() {
            if self.len == Self::CAPACITY {
                break;
            }
            self.bytes[self.len] = match c {
                ' '..='~' | '\n' => c as u8,
                '\t' => b' ',
                _ => b'?',
            };
            self.len += 1;
        }
        Ok(())
    }
}

/// The first line of `text`, at most `columns` characters, and the rest. A
/// line break in the text ends the line, and what doesn't fit before it is
/// cut off: the next line still starts where the caller put it, instead of
/// being pushed off the row. Without a line break a long text wraps, at a
/// space in the line's second half if there is one.
fn split_line(text: &[u8], columns: usize) -> (&[u8], &[u8]) {
    if let Some(n) = text.iter().position(|&c| c == b'\n') {
        return (&text[..n.min(columns)], &text[n + 1..]);
    }
    if text.len() <= columns {
        return (text, &[]);
    }
    let cut = match text[..=columns].iter().rposition(|&c| c == b' ') {
        Some(space) if space > columns / 2 => space,
        _ => columns,
    };
    let rest = &text[cut..];
    (&text[..cut], rest.strip_prefix(b" ").unwrap_or(rest))
}

struct Screen {
    display: Display,
    /// What each row shows now, by [`Place::slot`].
    shown: [RowText; ROWS],
}

static SCREEN: Mutex<CriticalSectionRawMutex, Option<Screen>> = Mutex::new(None);

impl Screen {
    /// Everything that never changes: title bar, labels, rule.
    fn draw_frame(&mut self) {
        let display = &mut self.display;
        let Ok(()) = display.clear(BACKGROUND);
        let bar = Rectangle::new(Point::zero(), Size::new(WIDTH as u32, TITLE_HEIGHT));
        let Ok(()) = display.fill_solid(&bar, TITLE_BAR);

        let mut version = RowText::EMPTY;
        let _ = write!(version, "protocol {VERSION}");
        let right = TextStyleBuilder::new()
            .alignment(Alignment::Right)
            .baseline(Baseline::Top)
            .build();
        let corner = Point::new(WIDTH as i32 - 8, 7);
        let style = MonoTextStyle::new(&FONT_7X13, TEXT);
        let Ok(_) = Text::with_text_style(version.as_str(), corner, style, right).draw(display);

        let style = MonoTextStyle::new(&FONT_7X13_BOLD, DIM);
        for topic in TOPICS.into_iter().filter_map(place) {
            let corner = Point::new(MARGIN, topic.y);
            let Ok(_) =
                Text::with_baseline(topic.label, corner, style, Baseline::Top).draw(display);
        }

        let rule = Rectangle::new(
            Point::new(MARGIN, RULE_Y),
            Size::new(WIDTH as u32 - 2 * MARGIN as u32, 1),
        );
        let Ok(()) = display.fill_solid(&rule, DIM);
    }

    /// Draws `text` at `place`, unless it is there already. The characters
    /// have a background, so new text replaces the old without flicker; the
    /// rest of each line is cleared.
    fn draw(&mut self, place: &Place, text: &RowText) {
        let shown = &mut self.shown[place.slot];
        if shown.as_bytes() == text.as_bytes() {
            return;
        }
        *shown = *text;

        let style = MonoTextStyleBuilder::new()
            .font(place.font)
            .text_color(place.color)
            .background_color(place.background)
            .build();
        let height = place.font.character_size.height;
        let mut rest = text.as_bytes();
        for n in 0..place.lines {
            let (line, next) = split_line(rest, place.columns());
            rest = next;
            let corner = Point::new(place.x, place.y + n as i32 * place.pitch);
            let line = core::str::from_utf8(line).unwrap_or("");
            let Ok(_) =
                Text::with_baseline(line, corner, style, Baseline::Top).draw(&mut self.display);
            // One byte is one character: all ASCII.
            let end = place.x + line.len() as i32 * place.advance();
            let gap = Rectangle::new(
                Point::new(end, corner.y),
                Size::new((place.right - end).max(0) as u32, height),
            );
            let Ok(()) = self.display.fill_solid(&gap, place.background);
        }
    }
}

/// Takes the screen. Before this, [`show`] does nothing.
pub fn init(display: Display) {
    let mut screen = Screen {
        display,
        shown: [RowText::EMPTY; ROWS],
    };
    screen.draw_frame();
    let _ = SCREEN.try_lock(|slot| *slot = Some(screen));
    show(Row::Title, format_args!("prime helper"));
    show(Row::Hint, format_args!("{TURN_OFF}"));
}

/// Replaces the text of `row`. Text that doesn't fit is cut off; "\n" starts
/// the next line of a two-line row (a line before it that is too long is cut
/// at the edge, it doesn't wrap). A topic's own label at the start ("USB:"
/// or "USB " on the USB row) is dropped, it is on the screen already.
pub fn show(row: Row, text: Arguments) {
    let Some(place) = place(row) else { return };
    let mut row_text = RowText::EMPTY;
    let _ = row_text.write_fmt(text);
    row_text.strip_label(place.label);
    draw(&place, &row_text);
}

/// Draws `text` at `place`, once [`init`] has taken the screen.
fn draw(place: &Place, text: &RowText) {
    // Nobody calls this while the screen is being drawn, and if they did, a
    // line on the screen is not worth the panic of a second lock.
    let _ = SCREEN.try_lock(|screen| {
        if let Some(screen) = screen {
            screen.draw(place, text);
        }
    });
}

/// The debug rows as they are, to be drawn again later: when two sets of
/// registers need the rows, they take turns.
#[derive(Clone, Copy)]
pub struct DebugRows([RowText; DEBUG_ROWS]);

impl DebugRows {
    /// What the debug rows show now; empty before [`init`].
    pub fn now() -> DebugRows {
        let mut rows = [RowText::EMPTY; DEBUG_ROWS];
        let _ = SCREEN.try_lock(|screen| {
            if let Some(screen) = screen {
                rows.copy_from_slice(&screen.shown[DEBUG_SLOT..HINT_SLOT]);
            }
        });
        DebugRows(rows)
    }

    /// Puts them back on the screen. Only the rows that changed since are
    /// drawn.
    pub fn redraw(&self) {
        for (n, text) in (0..).zip(&self.0) {
            if let Some(place) = place(Row::Debug(n)) {
                draw(&place, text);
            }
        }
    }
}

/// The number of blocks of the NAND, so that [`ScreenUi`] shows where a read
/// is on the whole chip ("block 1234 of 4096"): `prime backup` reads it in
/// many commands.
pub fn set_nand_blocks(blocks: u32) {
    let _ = SESSION.try_lock(|session| session.blocks = blocks);
}

/// Shows what [`prime_protocol::device::serve`] does.
pub struct ScreenUi;

impl Ui for ScreenUi {
    fn event(&mut self, event: Event) {
        let now = Instant::now();
        let _ = SESSION.try_lock(|session| session.event(event, now));
    }
}

/// What [`ScreenUi`] remembers from one event to the next. It is a unit
/// struct, so this is a global.
struct Session {
    /// Blocks of the NAND, 0 if not known.
    blocks: u32,
    /// The computer has sent a command since the start (or since it went
    /// away).
    connected: bool,
    /// Why the last command broke off, until the next one is answered.
    lost: Option<LinkError>,
    /// The last block sent, whether the screen shows it yet, and when the
    /// progress may be drawn again.
    read: Option<Read>,
    read_pending: bool,
    read_due: Instant,
    /// Blocks that had a page fail, the last one (block, trailer status),
    /// whether the screen shows it yet, and when it may be drawn again.
    failed: u32,
    failure: (u32, u32),
    failure_pending: bool,
    failure_due: Instant,
    /// The next command may erase or write.
    unlocked: bool,
    /// Blocks that the computer announced, or began, and has not finished.
    unfinished: u32,
    /// When the progress of a check, erase or write may be drawn again.
    block_due: Instant,
}

#[derive(Clone, Copy)]
struct Read {
    block: u32,
    first: u32,
    count: u32,
}

static SESSION: Mutex<CriticalSectionRawMutex, Session> = Mutex::new(Session {
    blocks: 0,
    connected: false,
    lost: None,
    read: None,
    read_pending: false,
    read_due: Instant::MIN,
    failed: 0,
    failure: (0, 0),
    failure_pending: false,
    failure_due: Instant::MIN,
    unlocked: false,
    unfinished: 0,
    block_due: Instant::MIN,
});

impl Session {
    fn event(&mut self, event: Event, now: Instant) {
        match event {
            Event::Waiting => {
                self.flush(now);
                show(Row::Command, format_args!("{}", self.waiting()));
            }
            Event::Info => {
                self.answered();
                show(Row::Command, format_args!("computer connected"));
            }
            Event::Read {
                block,
                first,
                count,
            } => {
                let last = first.saturating_add(count.saturating_sub(1));
                if block == first {
                    self.answered();
                    show(
                        Row::Command,
                        format_args!("reading blocks {first} to {last}"),
                    );
                }
                self.read = Some(Read {
                    block,
                    first,
                    count,
                });
                self.read_pending = true;
                // The end of a range always shows: the computer may stop there.
                if block >= last || now >= self.read_due {
                    self.draw_read(now);
                }
            }
            Event::ReadError { block, status } => {
                self.failed = self.failed.saturating_add(1);
                self.failure = (block, status);
                self.failure_pending = true;
                if self.failed == 1 || now >= self.failure_due {
                    self.draw_failure(now);
                }
            }
            Event::LinkLost(error) => {
                self.flush(now);
                self.lost = Some(error);
                if error == LinkError::Disconnected {
                    self.connected = false;
                }
                // `serve` waits for the next command right after this, with
                // the same text.
                show(Row::Command, format_args!("{}", self.waiting()));
            }
            Event::Refused(status) => {
                self.answered();
                show(Row::Error, format_args!("refused: {}", refusal(status)));
            }
            Event::Restart => {
                self.flush(now);
                show(Row::Command, format_args!("restarting"));
            }
            Event::Unlocked => {
                self.answered();
                self.unlocked = true;
                self.bottom_line();
            }
            Event::Locked => {
                self.unlocked = false;
                self.bottom_line();
            }
            Event::Unfinished(blocks) => {
                self.unfinished = blocks;
                self.bottom_line();
            }
            Event::Block {
                kind,
                first,
                count,
                result,
            } => self.block(kind, first, count, result, now),
        }
    }

    /// A block of a check, erase or write is done.
    fn block(&mut self, kind: Kind, first: u32, count: u32, result: BlockResult, now: Instant) {
        let (verb, doing) = match kind {
            Kind::Check => ("checked", "checking"),
            Kind::Erase => ("erased", "erasing"),
            Kind::Write => ("written", "writing"),
        };
        let block = result.block;
        let last = first.saturating_add(count.saturating_sub(1));
        if block == first {
            self.answered();
            show(
                Row::Command,
                format_args!("{doing} blocks {first} to {last}"),
            );
        }
        let done = block.wrapping_sub(first).saturating_add(1);
        // A check that finds a mark has done its job.
        let found = kind == Kind::Check && result.status == Status::MarkedBad;
        if result.status != Status::Ok && !found {
            let status = result.nand_status;
            let page = result.page.map_or(-1, i32::from);
            show(
                Row::Progress,
                format_args!("{block} not {verb}, {done} of {count}"),
            );
            // For an erase or a program, the NAND row says what the error
            // code means; for a read, it shows the code of each page that
            // failed (`nand::describe` has them all).
            let mut error = RowText::EMPTY;
            if result.error != 0 {
                let _ = write!(error, ", error {}", result.error);
            }
            show(
                Row::Error,
                format_args!(
                    "block {block}: {}\npage {page}, status {status:02x}, erases {}{}",
                    refusal(result.status),
                    result.erases,
                    error.as_str()
                ),
            );
            return;
        }
        if block < last && now < self.block_due {
            return;
        }
        self.block_due = now + REDRAW;
        if kind == Kind::Check {
            let what = if result.bits & RESULT_UNREADABLE != 0 {
                "unreadable"
            } else if result.bits & RESULT_FCB != 0 {
                "an FCB"
            } else if found {
                "marked bad"
            } else {
                "good"
            };
            show(
                Row::Progress,
                format_args!("{block} is {what}, {done} of {count}"),
            );
        } else {
            show(
                Row::Progress,
                format_args!("{block} {verb}, {done} of {count}"),
            );
        }
    }

    /// What Shift+On does now. While blocks are left to write, that RESET
    /// would leave the flash half written matters more.
    fn bottom_line(&self) {
        let left = self.unfinished;
        let blocks = if left == 1 { "block" } else { "blocks" };
        if self.unlocked {
            show(Row::Hint, format_args!("{NO_TURN_OFF}"));
        } else if left > 0 {
            show(
                Row::Warning,
                format_args!("{left} {blocks} left to write: don't press RESET"),
            );
        } else {
            show(Row::Hint, format_args!("{TURN_OFF}"));
        }
    }

    /// The computer has sent a command, and it was answered.
    fn answered(&mut self) {
        self.connected = true;
        self.lost = None;
    }

    fn waiting(&self) -> &'static str {
        match self.lost {
            Some(LinkError::Reset) => "reset by the computer, waiting",
            Some(LinkError::Disconnected) => "computer gone, waiting for it",
            Some(LinkError::Failed) => "transfer failed, waiting",
            None if self.unlocked => "unlocked: the next command writes",
            None if self.connected => "connected, waiting for a command",
            None => "waiting for the computer",
        }
    }

    /// Draws what has not been drawn yet.
    fn flush(&mut self, now: Instant) {
        if self.read_pending {
            self.draw_read(now);
        }
        if self.failure_pending {
            self.draw_failure(now);
        }
    }

    fn draw_read(&mut self, now: Instant) {
        self.read_pending = false;
        self.read_due = now + REDRAW;
        let Some(Read {
            block,
            first,
            count,
        }) = self.read
        else {
            return;
        };
        let percent = |done: u32, total: u32| u64::from(done) * 100 / u64::from(total.max(1));
        // Where the read is on the whole chip; without its size, in the
        // range the computer asked for.
        if self.blocks == 0 {
            let done = block.wrapping_sub(first).saturating_add(1);
            let percent = percent(done, count);
            show(
                Row::Progress,
                format_args!("read {block}, {done} of {count} ({percent} %)"),
            );
        } else {
            let (blocks, percent) = (self.blocks, percent(block.saturating_add(1), self.blocks));
            show(
                Row::Progress,
                format_args!("read {block} of {blocks} ({percent} %)"),
            );
        }
    }

    /// The last failure, and how many blocks failed so far, on the Error
    /// row's two lines:
    ///
    /// ```text
    /// block 4095 page 63, 4096 blocks failed
    /// 41: page command: DMA ended early
    /// ```
    ///
    /// Each line fits the row's 38 characters for the G2's NAND (4096 blocks
    /// of 64 pages, and the NAND driver's descriptions), so the count stays.
    fn draw_failure(&mut self, now: Instant) {
        self.failure_pending = false;
        self.failure_due = now + REDRAW;
        let (block, status) = self.failure;
        let trailer = Trailer {
            block,
            status,
            crc: 0,
        };
        let (page, code) = trailer.failed_page().unwrap_or((0, 0));
        let what = nand::describe(NandError(code));
        match self.failed {
            1 => show(
                Row::Error,
                format_args!("block {block} page {page} failed\n{code}: {what}"),
            ),
            failed => show(
                Row::Error,
                format_args!("block {block} page {page}, {failed} blocks failed\n{code}: {what}"),
            ),
        }
    }
}

// Line 1 of the Error row for a block that failed, "block 4095: " and its
// `refusal`, has to fit the row: a line that ends with "\n" is cut
// (`split_line`). Checked for every status there is.
const _: () = {
    let advance = FONT_7X13.character_size.width + FONT_7X13.character_spacing;
    let columns = (WIDTH as i32 - MARGIN - TOPIC_X) / advance as i32;
    let mut n = 0;
    loop {
        let status = Status::from_u32(n);
        if matches!(status, Status::Other(_)) {
            break;
        }
        if fails_a_block(status) {
            assert!("block 4095: ".len() + refusal(status).len() <= columns as usize);
        }
        n += 1;
    }
    // Not stopped by a gap in the numbers.
    assert!(n == 16);
};

/// Whether a block of a command can fail with this status
/// ([`BlockResult::status`]). Without a wildcard: a new status does not
/// compile until it has its place here.
const fn fails_a_block(status: Status) -> bool {
    match status {
        Status::MarkedBad
        | Status::BadTransfer
        | Status::EraseFailed
        | Status::ProgramFailed
        | Status::VerifyFailed
        | Status::TooManyErases
        | Status::Unknown
        | Status::WriteProtect
        | Status::Reserved => true,
        Status::Ok
        | Status::BadCommand
        | Status::OutOfRange
        | Status::NoNand
        | Status::Internal
        | Status::Locked
        | Status::Unfinished
        | Status::Other(_) => false,
    }
}

/// Why `serve` refused a command, or a block failed: short, for the Error
/// row.
const fn refusal(status: Status) -> &'static str {
    match status {
        Status::Ok => "no reason",
        Status::BadCommand => "not a command this helper knows",
        Status::OutOfRange => "blocks outside the NAND",
        Status::NoNand => "the NAND can't be read",
        Status::Internal => "a block is too big for the buffer",
        Status::Locked => "locked",
        Status::MarkedBad => "marked bad",
        Status::BadTransfer => "data did not arrive whole",
        Status::EraseFailed => "erase failed",
        Status::ProgramFailed => "program failed",
        Status::VerifyFailed => "did not read back right",
        Status::TooManyErases => "erased too often",
        Status::Unknown => "failed, state unknown",
        Status::WriteProtect => "WP# not working: no writes",
        Status::Reserved => "FCB block: not like this",
        Status::Unfinished => "a write did not finish: no restart",
        Status::Other(_) => "unknown reason",
    }
}
