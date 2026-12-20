//! Drawing: the stone, the patches on it, the panel next to it and the menu.
//!
//! It draws on any `embedded-graphics` target. Hexagons and discs are filled
//! row by row with `fill_solid`, which is fast on a `Canvas`.

use alloc::format;

use embedded_graphics::{
    mono_font::{
        MonoFont, MonoTextStyle,
        ascii::{FONT_6X10, FONT_9X15_BOLD, FONT_10X20},
    },
    pixelcolor::Rgb888,
    prelude::*,
    primitives::Rectangle,
    text::{Alignment, Text},
};

use crate::app::{Animation, App, Game, Line, Menu, Opponent, is_far};
use crate::computer::Level;
use crate::game::{COLUMNS, Cells, Move, STONES, Side, Stone, each};

const BACKGROUND: Rgb888 = Rgb888::new(18, 24, 32);
const PANEL: Rgb888 = Rgb888::new(32, 42, 54);
const PANEL_LIGHT: Rgb888 = Rgb888::new(52, 66, 82);
const TEXT: Rgb888 = Rgb888::new(232, 236, 232);
const DIM: Rgb888 = Rgb888::new(140, 152, 164);

/// The stone: its side, the grooves between the cells, and the cells.
const STONE_SIDE: Rgb888 = Rgb888::new(46, 48, 52);
const GROOVE: Rgb888 = Rgb888::new(72, 75, 80);
const CELL: Rgb888 = Rgb888::new(116, 120, 124);
const CELL_RIM: Rgb888 = Rgb888::new(138, 142, 146);
const SELECTED: Rgb888 = Rgb888::new(240, 224, 150);
const GROW_TARGET: Rgb888 = Rgb888::new(186, 184, 150);
const LEAP_TARGET: Rgb888 = Rgb888::new(146, 150, 136);
const LAST_MOVE: Rgb888 = Rgb888::new(214, 200, 140);
const CURSOR: Rgb888 = Rgb888::WHITE;

const MOSS: Rgb888 = Rgb888::new(52, 150, 84);
const MOSS_DARK: Rgb888 = Rgb888::new(18, 74, 48);
const MOSS_LIGHT: Rgb888 = Rgb888::new(150, 220, 120);
const RUST: Rgb888 = Rgb888::new(232, 132, 36);
const RUST_DARK: Rgb888 = Rgb888::new(120, 50, 14);
const RUST_LIGHT: Rgb888 = Rgb888::new(255, 206, 110);

pub const UNDO_BUTTON: Rectangle = area(222, 176, 92, 26);
pub const MENU_BUTTON: Rectangle = area(222, 208, 92, 26);
pub const START_BUTTON: Rectangle = area(8, 196, 198, 34);

const fn area(x: i32, y: i32, width: u32, height: u32) -> Rectangle {
    Rectangle::new(Point::new(x, y), Size::new(width, height))
}

/// Where a line of the menu is. Its left half goes back, its right half on.
pub fn menu_line(line: Line) -> Rectangle {
    area(8, 66 + 42 * line as i32, 198, 36)
}

/// Where the cells are, for the board and for the small picture in the menu.
struct Grid {
    /// The center of the first cell.
    origin: Point,
    /// From one column to the next, and from one row to the next. The odd
    /// columns are half a row lower.
    column: i32,
    row: i32,
    /// From the center of a cell to its left and right corner.
    radius: i32,
}

const BOARD: Grid = Grid {
    origin: Point::new(21, 17),
    column: 22,
    row: 26,
    radius: 14,
};
const PREVIEW: Grid = Grid {
    origin: Point::new(221, 76),
    column: 11,
    row: 13,
    radius: 7,
};

impl Grid {
    fn center(&self, cell: usize) -> Point {
        let (column, row) = ((cell % COLUMNS) as i32, (cell / COLUMNS) as i32);
        let lower = column % 2 * self.row / 2;
        self.origin + Point::new(column * self.column, row * self.row + lower)
    }
}

/// The cell of the board at this point of the screen.
pub fn cell_at(point: Point, cells: Cells) -> Option<usize> {
    let distance = |cell: &usize| (BOARD.center(*cell) - point).length_squared();
    each(cells)
        .min_by_key(distance)
        .filter(|cell| distance(cell) <= 16 * 16)
}

trait Squared {
    fn length_squared(self) -> i32;
}

impl Squared for Point {
    fn length_squared(self) -> i32 {
        self.x * self.x + self.y * self.y
    }
}

pub fn draw<D: DrawTarget<Color = Rgb888>>(target: &mut D, app: &App, now: u64) {
    let _ = target.clear(BACKGROUND);
    match app.open_game() {
        Some(game) => {
            draw_board(target, game, now);
            draw_panel(target, game, now);
            draw_status(target, game);
        }
        None => draw_menu(target, &app.menu, app.game.is_some()),
    }
}

fn draw_board<D: DrawTarget<Color = Rgb888>>(target: &mut D, game: &Game, now: u64) {
    draw_stone(target, &BOARD, game.cells);
    let targets = match game.selected {
        Some(from) => game.position.targets(game.cells, from),
        None => 0,
    };
    for cell in each(game.cells) {
        let bit: Cells = 1 << cell;
        let is_last = |step: Move| step.from as usize == cell || step.to as usize == cell;
        // Worn stone: not all cells are equally bright.
        let shade = (cell * 7 % 5) as i32 * 4 - 8;
        let mut face = brighter(CELL, shade);
        let mut rim = brighter(CELL_RIM, shade);
        if game.last_move.is_some_and(is_last) {
            rim = LAST_MOVE;
        }
        if game.selected == Some(cell) {
            (face, rim) = (SELECTED, SELECTED);
        } else if let Some(from) = game.selected
            && targets & bit != 0
        {
            let color = if is_far(from, cell) {
                LEAP_TARGET
            } else {
                GROW_TARGET
            };
            (face, rim) = (color, color);
        }
        if game.cursor_shown && game.cursor == cell {
            rim = CURSOR;
        }
        let center = BOARD.center(cell);
        hexagon(target, center, BOARD.radius, rim);
        hexagon(target, center, BOARD.radius - 2, face);
        if let Some(from) = game.selected
            && targets & bit != 0
        {
            // Where it can grow: a dot. Where it can leap: a ring.
            let color = side_colors(game.position.turn).1;
            disc(target, center, 4, color);
            if is_far(from, cell) {
                disc(target, center, 2, face);
            }
        }
    }
    match &game.animation {
        Some(animation) => draw_animation(target, game, animation, now),
        None => {
            for side in Side::ALL {
                for cell in each(game.position.of(side)) {
                    patch(target, side, BOARD.center(cell), 256);
                }
            }
        }
    }
}

fn draw_animation<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    game: &Game,
    animation: &Animation,
    now: u64,
) {
    let (moved, changed) = animation.progress(now);
    let step = animation.step;
    for cell in each(game.cells) {
        if step.is_some_and(|step| step.to as usize == cell) {
            continue; // drawn below
        }
        let center = BOARD.center(cell);
        let before = animation.before.owner(cell);
        let after = game.position.owner(cell);
        if before == after {
            if let Some(side) = after {
                patch(target, side, center, 256);
            }
        } else if step.is_some_and(|step| step.from as usize == cell) {
            // It leaped away.
        } else if let Some(side) = before
            && changed < 128
        {
            // Shrinks, and comes back as a patch of the other side.
            patch(target, side, center, 256 - 2 * changed);
        } else if let Some(side) = after {
            let size = if before.is_some() {
                2 * changed - 256
            } else {
                changed
            };
            patch(target, side, center, size);
        }
    }
    if let Some(step) = step {
        let from = BOARD.center(step.from as usize);
        let way = BOARD.center(step.to as usize) - from;
        // Quick at first, then slower.
        let eased = 256 - (256 - moved) * (256 - moved) / 256;
        let mut center = from + way * eased / 256;
        let size = if step.is_leap() {
            // Up and down again: 0 at both ends, 256 in the middle.
            let height = eased * (256 - eased) / 64;
            center.y -= height * 10 / 256;
            256 + height / 4
        } else {
            (96 + moved * 160 / 256).min(256)
        };
        patch(target, animation.before.turn, center, size);
    }
}

/// The bare stone: a slab with a visible lower edge.
fn draw_stone<D: DrawTarget<Color = Rgb888>>(target: &mut D, grid: &Grid, cells: Cells) {
    let edge = grid.radius / 7 + 1;
    for (down, color) in [(2 * edge, STONE_SIDE), (0, GROOVE)] {
        for cell in each(cells) {
            let center = grid.center(cell) + Point::new(0, down);
            hexagon(target, center, grid.radius + edge, color);
        }
    }
}

fn draw_panel<D: DrawTarget<Color = Rgb888>>(target: &mut D, game: &Game, now: u64) {
    // Count what is on the screen, not what it is going to be.
    let shown = match &game.animation {
        Some(animation) if animation.progress(now).1 < 128 => &animation.before,
        _ => &game.position,
    };
    for side in Side::ALL {
        let top = 8 + 62 * side as i32;
        let (color, _) = side_colors(side);
        let highlighted = if game.over {
            game.position.winner() == Some(side)
        } else {
            game.position.turn == side
        };
        let border = if highlighted { color } else { PANEL };
        fill(target, area(222, top, 92, 54), border);
        fill(target, area(224, top + 2, 88, 50), PANEL);
        patch(target, side, Point::new(242, top + 21), 290);
        let count = format!("{}", shown.count(side));
        text(
            target,
            &count,
            (304, top + 27),
            &FONT_10X20,
            TEXT,
            Alignment::Right,
        );
        let who = match game.opponent {
            Opponent::Friend => side.name(),
            Opponent::Computer(_) if side == game.side => "You",
            Opponent::Computer(_) => "Computer",
        };
        text(
            target,
            who,
            (268, top + 46),
            &FONT_6X10,
            DIM,
            Alignment::Center,
        );
    }

    // How the cells are divided; what is free stays dark.
    let all = game.cells.count_ones();
    let length = |side| shown.count(side) * 92 / all;
    fill(target, area(222, 134, 92, 8), PANEL_LIGHT);
    fill(target, area(222, 134, length(Side::Moss), 8), MOSS);
    let rust = length(Side::Rust);
    fill(target, area(314 - rust as i32, 134, rust, 8), RUST);

    text(
        target,
        game.stone.name,
        (268, 160),
        &FONT_6X10,
        DIM,
        Alignment::Center,
    );
    button(target, UNDO_BUTTON, "Undo", game.can_undo());
    button(target, MENU_BUTTON, "Menu", true);
}

fn draw_status<D: DrawTarget<Color = Rgb888>>(target: &mut D, game: &Game) {
    let turn = game.position.turn;
    if game.over {
        let (message, color) = match game.position.winner() {
            None => ("A draw!", TEXT),
            Some(side) => {
                let message = match (game.opponent, side) {
                    (Opponent::Friend, Side::Moss) => "Moss wins!",
                    (Opponent::Friend, Side::Rust) => "Rust wins!",
                    (_, side) if side == game.side => "You win!",
                    _ => "You lose!",
                };
                (message, side_colors(side).0)
            }
        };
        text(
            target,
            message,
            (6, 234),
            &FONT_9X15_BOLD,
            color,
            Alignment::Left,
        );
        let again = "Enter, tap: again";
        text(target, again, (212, 233), &FONT_6X10, DIM, Alignment::Right);
        return;
    }
    let message = if game.is_computer(turn) {
        if game.is_thinking() {
            "The computer is thinking..."
        } else {
            ""
        }
    } else if game.selected.is_some() {
        "Grow next door, or leap two cells."
    } else if game.animation.is_some() {
        ""
    } else {
        match turn {
            Side::Moss => "Moss: choose a patch.",
            Side::Rust => "Rust: choose a patch.",
        }
    };
    text(target, message, (6, 234), &FONT_6X10, TEXT, Alignment::Left);
}

fn draw_menu<D: DrawTarget<Color = Rgb888>>(target: &mut D, menu: &Menu, can_return: bool) {
    patch(target, Side::Moss, Point::new(22, 20), 300);
    patch(target, Side::Rust, Point::new(124, 20), 300);
    text(
        target,
        "LICHEN",
        (73, 26),
        &FONT_10X20,
        TEXT,
        Alignment::Center,
    );
    let rules =
        "Grow into the next cell or leap over one.\nPatches you touch there turn to your side.";
    text(target, rules, (8, 46), &FONT_6X10, DIM, Alignment::Left);

    for line in Line::ALL {
        let selected = menu.line == line;
        let enabled = line != Line::Side || menu.opponent() != Opponent::Friend;
        let (label, value) = match line {
            Line::Opponent => (
                "Opponent",
                match menu.opponent() {
                    Opponent::Friend => "A friend",
                    Opponent::Computer(Level::Easy) => "Computer, easy",
                    Opponent::Computer(Level::Medium) => "Computer, medium",
                    Opponent::Computer(Level::Hard) => "Computer, hard",
                },
            ),
            Line::Side if !enabled => ("You play", "Both sides"),
            Line::Side => (
                "You play",
                match menu.side {
                    Side::Moss => "Moss, first",
                    Side::Rust => "Rust, second",
                },
            ),
            Line::Stone => ("Stone", STONES[menu.stone].name),
        };
        let area = menu_line(line);
        let middle = area.center().x;
        let top = area.top_left.y;
        fill(target, area, if selected { PANEL_LIGHT } else { PANEL });
        text(
            target,
            label,
            (middle, top + 12),
            &FONT_6X10,
            DIM,
            Alignment::Center,
        );
        let color = if enabled { TEXT } else { DIM };
        text(
            target,
            value,
            (middle, top + 28),
            &FONT_9X15_BOLD,
            color,
            Alignment::Center,
        );
        if enabled {
            let (left, right) = (area.top_left.x + 8, area.top_left.x + 189);
            text(
                target,
                "<",
                (left, top + 23),
                &FONT_9X15_BOLD,
                color,
                Alignment::Center,
            );
            text(
                target,
                ">",
                (right, top + 23),
                &FONT_9X15_BOLD,
                color,
                Alignment::Center,
            );
        }
    }
    button(target, START_BUTTON, "Start (Enter)", true);

    draw_preview(target, &STONES[menu.stone]);
    if can_return {
        text(
            target,
            "Esc: back to",
            (264, 212),
            &FONT_6X10,
            DIM,
            Alignment::Center,
        );
        text(
            target,
            "the game",
            (264, 224),
            &FONT_6X10,
            DIM,
            Alignment::Center,
        );
    }
}

/// The small picture of a stone in the menu.
fn draw_preview<D: DrawTarget<Color = Rgb888>>(target: &mut D, stone: &Stone) {
    let position = stone.start();
    draw_stone(target, &PREVIEW, stone.cells());
    for cell in each(stone.cells()) {
        let center = PREVIEW.center(cell);
        hexagon(target, center, PREVIEW.radius - 1, CELL);
        if let Some(side) = position.owner(cell) {
            let (color, dark) = side_colors(side);
            disc(target, center, 4, dark);
            disc(target, center, 3, color);
        }
    }
}

/// The color of a side, and the dark one for its outlines.
fn side_colors(side: Side) -> (Rgb888, Rgb888) {
    match side {
        Side::Moss => (MOSS, MOSS_DARK),
        Side::Rust => (RUST, RUST_DARK),
    }
}

/// A patch of lichen. `size` 256 fits a cell. The two sides differ in their
/// shape too, not just in color: moss has lobes, rust is round with cups.
fn patch<D: DrawTarget<Color = Rgb888>>(target: &mut D, side: Side, center: Point, size: i32) {
    if size <= 0 {
        return;
    }
    // In 1/4 pixels at size 256, rounded.
    let scale = |length: i32| (length * size + 512 * length.signum()) / 1024;
    let mut spot = |x: i32, y: i32, radius: i32, color: Rgb888| {
        let center = center + Point::new(scale(x), scale(y));
        disc(target, center, scale(radius), color);
    };
    match side {
        Side::Moss => {
            const LOBES: [(i32, i32); 6] = [
                (24, 0),
                (12, 21),
                (-12, 21),
                (-24, 0),
                (-12, -21),
                (12, -21),
            ];
            for (x, y) in LOBES {
                spot(x, y, 16, MOSS_DARK);
            }
            for (x, y) in LOBES {
                spot(x, y, 12, MOSS);
            }
            spot(0, 0, 20, MOSS);
            for (x, y) in [(-12, -14), (10, -10), (-2, 4), (-18, 6), (14, 12)] {
                spot(x, y, 4, MOSS_LIGHT);
            }
        }
        Side::Rust => {
            spot(0, 0, 38, RUST_DARK);
            spot(0, 0, 33, RUST);
            for (x, y, radius) in [(-12, -10, 12), (12, -4, 10), (-2, 14, 11)] {
                spot(x, y, radius, RUST_DARK);
                spot(x, y, radius - 5, RUST_LIGHT);
            }
        }
    }
}

/// A filled hexagon, flat side up. `radius` is the distance to its left and
/// right corner.
fn hexagon<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    center: Point,
    radius: i32,
    color: Rgb888,
) {
    let height = radius * 13 / 15; // sin 60°
    for y in -height..=height {
        row(
            target,
            center,
            y,
            radius - y.abs() * radius / (2 * height),
            color,
        );
    }
}

fn disc<D: DrawTarget<Color = Rgb888>>(target: &mut D, center: Point, radius: i32, color: Rgb888) {
    for y in -radius..=radius {
        // + radius: without it, the disc would have single pixels sticking out.
        let half = (radius * radius + radius - y * y).isqrt();
        row(target, center, y, half, color);
    }
}

/// One row of pixels, `half` to each side of the middle.
fn row<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    center: Point,
    y: i32,
    half: i32,
    color: Rgb888,
) {
    let width = 2 * half as u32 + 1;
    fill(target, area(center.x - half, center.y + y, width, 1), color);
}

fn fill<D: DrawTarget<Color = Rgb888>>(target: &mut D, area: Rectangle, color: Rgb888) {
    let _ = target.fill_solid(&area, color);
}

fn button<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    area: Rectangle,
    label: &str,
    enabled: bool,
) {
    fill(target, area, if enabled { PANEL_LIGHT } else { PANEL });
    let color = if enabled { TEXT } else { DIM };
    let middle = area.center();
    let position = (middle.x, middle.y + 5);
    text(
        target,
        label,
        position,
        &FONT_9X15_BOLD,
        color,
        Alignment::Center,
    );
}

/// `position` is where the baseline starts, or its middle or end.
fn text<D: DrawTarget<Color = Rgb888>>(
    target: &mut D,
    text: &str,
    (x, y): (i32, i32),
    font: &MonoFont,
    color: Rgb888,
    alignment: Alignment,
) {
    let style = MonoTextStyle::new(font, color);
    let _ = Text::with_alignment(text, Point::new(x, y), style, alignment).draw(target);
}

fn brighter(color: Rgb888, by: i32) -> Rgb888 {
    let channel = |value: u8| (value as i32 + by).clamp(0, 255) as u8;
    Rgb888::new(channel(color.r()), channel(color.g()), channel(color.b()))
}
