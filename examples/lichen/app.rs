//! The menu and the course of a game: whose turn it is, what is selected,
//! what moves on the screen. No hardware here: `input` gets the keys and
//! taps, `update` the time, and `render.rs` draws the result.
//!
//! All times are milliseconds since the program started.

use alloc::vec::Vec;

use embedded_graphics::prelude::Point;

use crate::computer::{Level, Random, Search};
use crate::game::{COLUMNS, Cells, Move, Position, ROWS, STONES, Side, Stone, each};
use crate::render::{self, MENU_BUTTON, START_BUTTON, UNDO_BUTTON};

/// A patch grows or leaps for this long, then the ones next to it change.
pub const MOVE_TIME: u64 = 260;
pub const CHANGE_TIME: u64 = 300;
/// The computer takes at least and at most this long for a move.
const THINK_AT_LEAST: u64 = 400;
const THINK_AT_MOST: u64 = 1500;
/// So often the screen is drawn while the computer thinks.
const THINK_PER_FRAME: u64 = 15;

#[derive(Clone, Copy, Debug)]
pub enum Input {
    Left,
    Right,
    Up,
    Down,
    Enter,
    Back,
    Undo,
    Menu,
    Tap(Point),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opponent {
    Friend,
    Computer(Level),
}

pub const OPPONENTS: [Opponent; 4] = [
    Opponent::Friend,
    Opponent::Computer(Level::Easy),
    Opponent::Computer(Level::Medium),
    Opponent::Computer(Level::Hard),
];

/// The lines of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Line {
    Opponent,
    Side,
    Stone,
}

impl Line {
    pub const ALL: [Line; 3] = [Line::Opponent, Line::Side, Line::Stone];
}

pub struct Menu {
    pub line: Line,
    /// Index in `OPPONENTS`.
    pub opponent: usize,
    /// The side of the person who plays against the computer.
    pub side: Side,
    /// Index in `STONES`.
    pub stone: usize,
}

impl Menu {
    pub fn opponent(&self) -> Opponent {
        OPPONENTS[self.opponent]
    }

    fn change(&mut self, line: Line, forward: bool) {
        let turn = |index: usize, count: usize| {
            let step = if forward { 1 } else { count - 1 };
            (index + step) % count
        };
        match line {
            Line::Opponent => self.opponent = turn(self.opponent, OPPONENTS.len()),
            Line::Side => {
                if self.opponent() != Opponent::Friend {
                    self.side = self.side.other();
                }
            }
            Line::Stone => self.stone = turn(self.stone, STONES.len()),
        }
    }
}

/// The way from one position to the next, as it is shown.
pub struct Animation {
    pub before: Position,
    pub step: Option<Move>,
    start: u64,
}

impl Animation {
    /// How far the patch has come, and how far the others have changed: 0 to
    /// 256 each.
    pub fn progress(&self, now: u64) -> (i32, i32) {
        let time = now.saturating_sub(self.start);
        let change_start = if self.step.is_some() { MOVE_TIME } else { 0 };
        let part = |time: u64, length: u64| (time * 256 / length).min(256) as i32;
        (
            part(time, MOVE_TIME),
            part(time.saturating_sub(change_start), CHANGE_TIME),
        )
    }

    fn is_done(&self, now: u64) -> bool {
        self.progress(now) == (256, 256)
    }
}

struct Thinking {
    search: Search,
    start: u64,
    /// The move it has decided on.
    choice: Option<Move>,
}

pub struct Game {
    pub stone: &'static Stone,
    /// The stone's cells.
    pub cells: Cells,
    pub position: Position,
    pub opponent: Opponent,
    /// The person's side, against the computer.
    pub side: Side,
    pub selected: Option<usize>,
    pub cursor: usize,
    /// The cursor only shows when the keys are used.
    pub cursor_shown: bool,
    pub last_move: Option<Move>,
    pub animation: Option<Animation>,
    pub over: bool,
    /// The earlier positions, each with the move that led to it.
    history: Vec<(Position, Option<Move>)>,
    thinking: Option<Thinking>,
}

impl Game {
    fn new(menu: &Menu) -> Self {
        let stone = &STONES[menu.stone];
        let position = stone.start();
        let opponent = menu.opponent();
        let side = match opponent {
            Opponent::Friend => Side::Moss,
            Opponent::Computer(_) => menu.side,
        };
        Self {
            stone,
            cells: stone.cells(),
            position,
            opponent,
            side,
            selected: None,
            cursor: each(position.of(side)).next().unwrap_or(0),
            cursor_shown: false,
            last_move: None,
            animation: None,
            over: false,
            history: Vec::new(),
            thinking: None,
        }
    }

    pub fn is_computer(&self, side: Side) -> bool {
        self.opponent != Opponent::Friend && side != self.side
    }

    pub fn is_thinking(&self) -> bool {
        self.thinking.is_some()
    }

    /// Whether a person may choose a move now.
    pub fn is_waiting(&self) -> bool {
        !self.over && self.animation.is_none() && !self.is_computer(self.position.turn)
    }

    pub fn can_undo(&self) -> bool {
        self.history
            .iter()
            .any(|(position, _)| !self.is_computer(position.turn))
    }

    /// Back to the last position in which a person had to move.
    fn undo(&mut self) {
        if !self.can_undo() {
            return;
        }
        while let Some((position, last_move)) = self.history.pop() {
            self.position = position;
            self.last_move = last_move;
            if !self.is_computer(position.turn) {
                break;
            }
        }
        self.selected = None;
        self.animation = None;
        self.thinking = None;
        self.over = false;
    }

    fn play(&mut self, step: Move, now: u64) {
        self.history.push((self.position, self.last_move));
        self.animation = Some(Animation {
            before: self.position,
            step: Some(step),
            start: now,
        });
        self.position.play(step);
        self.last_move = Some(step);
        self.selected = None;
    }

    /// Enter or a finger on a cell: first choose a patch, then where it goes.
    fn choose(&mut self, cell: usize, now: u64) {
        if !self.is_waiting() {
            return;
        }
        if let Some(from) = self.selected
            && self.position.targets(self.cells, from) & 1 << cell != 0
        {
            self.play(Move::new(from, cell), now);
        } else if self.position.owner(cell) == Some(self.position.turn)
            && self.selected != Some(cell)
        {
            self.selected = Some(cell);
        } else {
            self.selected = None;
        }
    }

    /// Move the cursor to the next cell in this direction, over holes.
    fn move_cursor(&mut self, right: isize, down: isize) {
        self.cursor_shown = true;
        let mut column = self.cursor % COLUMNS;
        let mut row = self.cursor / COLUMNS;
        while let (Some(next_column), Some(next_row)) = (
            column.checked_add_signed(right),
            row.checked_add_signed(down),
        ) && next_column < COLUMNS
            && next_row < ROWS
        {
            (column, row) = (next_column, next_row);
            let cell = row * COLUMNS + column;
            if self.cells & 1 << cell != 0 {
                self.cursor = cell;
                return;
            }
        }
    }

    fn update(&mut self, clock: &dyn Fn() -> u64, random: &mut Random) {
        let now = clock();
        if self.animation.as_ref().is_some_and(|it| it.is_done(now)) {
            self.animation = None;
        }
        if self.animation.is_some() || self.over {
            return;
        }
        if self.position.is_over(self.cells) {
            self.over = true;
            let before = self.position;
            self.position.finish(self.cells);
            if self.position != before {
                self.animation = Some(Animation {
                    before,
                    step: None,
                    start: now,
                });
            }
            return;
        }
        if let Opponent::Computer(level) = self.opponent
            && self.position.turn != self.side
        {
            self.think(level, clock, random);
        }
    }

    /// Let the computer think for the time of one frame.
    fn think(&mut self, level: Level, clock: &dyn Fn() -> u64, random: &mut Random) {
        let now = clock();
        let thinking = self.thinking.get_or_insert_with(|| Thinking {
            search: Search::new(self.cells, self.position, level, random),
            start: now,
            choice: None,
        });
        let deadline = thinking.start + THINK_AT_MOST;
        while thinking.choice.is_none() && clock() < now + THINK_PER_FRAME {
            // Several steps each time, they are short.
            let done = (0..16).any(|_| thinking.search.step());
            if done || clock() >= deadline {
                thinking.choice = Some(thinking.search.best_move());
            }
        }
        if let Some(step) = thinking.choice
            && now >= thinking.start + THINK_AT_LEAST
        {
            self.thinking = None;
            self.play(step, clock());
        }
    }
}

pub struct App {
    pub menu: Menu,
    /// The game, also while the menu is open.
    pub game: Option<Game>,
    pub in_menu: bool,
    random: Random,
}

impl App {
    pub fn new(seed: u32) -> Self {
        Self {
            menu: Menu {
                line: Line::Opponent,
                opponent: 2,
                side: Side::Moss,
                stone: 0,
            },
            game: None,
            in_menu: true,
            random: Random::new(seed),
        }
    }

    /// The game, unless the menu is open.
    pub fn open_game(&self) -> Option<&Game> {
        self.game.as_ref().filter(|_| !self.in_menu)
    }

    /// Whether `update` has something to do without any input.
    pub fn is_busy(&self) -> bool {
        self.open_game()
            .is_some_and(|game| game.animation.is_some() || !(game.over || game.is_waiting()))
    }

    pub fn input(&mut self, input: Input, now: u64) {
        // When somebody presses a key is as random as it gets.
        self.random.stir(now as u32);
        if self.in_menu {
            self.menu_input(input);
        } else {
            self.game_input(input, now);
        }
    }

    /// Move everything on to the current time.
    pub fn update(&mut self, clock: &dyn Fn() -> u64) {
        if let Some(game) = self.game.as_mut().filter(|_| !self.in_menu) {
            game.update(clock, &mut self.random);
        }
    }

    fn start(&mut self) {
        self.game = Some(Game::new(&self.menu));
        self.in_menu = false;
    }

    fn menu_input(&mut self, input: Input) {
        let line = self.menu.line;
        let index = line as usize;
        let count = Line::ALL.len();
        match input {
            Input::Up => self.menu.line = Line::ALL[(index + count - 1) % count],
            Input::Down => self.menu.line = Line::ALL[(index + 1) % count],
            Input::Left => self.menu.change(line, false),
            Input::Right => self.menu.change(line, true),
            Input::Enter => self.start(),
            // Back to the game
            Input::Back | Input::Menu => self.in_menu = self.game.is_none(),
            Input::Undo => {}
            Input::Tap(point) => {
                if START_BUTTON.contains(point) {
                    self.start();
                }
                for line in Line::ALL {
                    let area = render::menu_line(line);
                    if area.contains(point) {
                        self.menu.line = line;
                        self.menu.change(line, point.x >= area.center().x);
                    }
                }
            }
        }
    }

    fn game_input(&mut self, input: Input, now: u64) {
        let Some(game) = &mut self.game else { return };
        let finished = game.over && game.animation.is_none();
        match input {
            Input::Left => game.move_cursor(-1, 0),
            Input::Right => game.move_cursor(1, 0),
            Input::Up => game.move_cursor(0, -1),
            Input::Down => game.move_cursor(0, 1),
            Input::Enter if finished => self.start(),
            Input::Enter => {
                game.cursor_shown = true;
                game.choose(game.cursor, now);
            }
            Input::Back if game.selected.is_some() => game.selected = None,
            Input::Back | Input::Menu => self.in_menu = true,
            Input::Undo => game.undo(),
            Input::Tap(point) => {
                game.cursor_shown = false;
                if UNDO_BUTTON.contains(point) {
                    game.undo();
                } else if MENU_BUTTON.contains(point) {
                    self.in_menu = true;
                } else if let Some(cell) = render::cell_at(point, game.cells) {
                    if finished {
                        self.start();
                    } else {
                        game.cursor = cell;
                        game.choose(cell, now);
                    }
                }
            }
        }
    }
}
