//! The rules: the stones, the patches on them and the moves. No hardware and
//! no drawing here.
//!
//! The cells are hexagons, flat side up, in 9 columns of 8. Every second
//! column sits half a cell lower. A set of cells is a number with one bit per
//! cell, so "all free neighbors" is a single AND.

/// The size of the largest stone.
pub const COLUMNS: usize = 9;
pub const ROWS: usize = 8;
pub const CELLS: usize = COLUMNS * ROWS;

/// A set of cells: bit `row * COLUMNS + column` for each.
pub type Cells = u128;

/// The cells next to each cell.
pub static NEAR: [Cells; CELLS] = at_distance(1);
/// The cells two steps away from each cell.
pub static FAR: [Cells; CELLS] = at_distance(2);

/// After this many leaps in a row, nobody is getting anywhere: the game ends.
const MAX_LEAPS: u8 = 40;

const fn at_distance(steps: i32) -> [Cells; CELLS] {
    let mut sets = [0; CELLS];
    let mut a = 0;
    while a < CELLS {
        let mut b = 0;
        while b < CELLS {
            if distance(a, b) == steps {
                sets[a] |= 1 << b;
            }
            b += 1;
        }
        a += 1;
    }
    sets
}

/// How many steps it is from one cell to another.
const fn distance(a: usize, b: usize) -> i32 {
    let (column_a, diagonal_a) = axes(a);
    let (column_b, diagonal_b) = axes(b);
    let (x, y) = (column_a - column_b, diagonal_a - diagonal_b);
    (x.abs() + y.abs() + (x + y).abs()) / 2
}

/// The column, and the number of the diagonal that runs down to the right.
const fn axes(cell: usize) -> (i32, i32) {
    let (column, row) = ((cell % COLUMNS) as i32, (cell / COLUMNS) as i32);
    (column, row - column / 2)
}

/// The cells in a set, one by one.
pub fn each(mut cells: Cells) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        if cells == 0 {
            return None;
        }
        let cell = cells.trailing_zeros() as usize;
        cells &= cells - 1;
        Some(cell)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Moss,
    Rust,
}

impl Side {
    pub const ALL: [Side; 2] = [Side::Moss, Side::Rust];

    pub fn other(self) -> Side {
        match self {
            Side::Moss => Side::Rust,
            Side::Rust => Side::Moss,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Side::Moss => "Moss",
            Side::Rust => "Rust",
        }
    }
}

/// A board. In the drawing, a dot is a free cell, `m` and `r` are the first
/// patches, and a space is no cell at all. The odd columns are the lower
/// ones; without their last cell, a stone is the same upside down.
pub struct Stone {
    pub name: &'static str,
    drawing: [&'static [u8; COLUMNS]; ROWS],
}

pub static STONES: [Stone; 5] = [
    Stone {
        name: "Slab",
        drawing: [
            b"  .....  ",
            b" ....... ",
            b"m.......r",
            b".........",
            b".........",
            b"r.......m",
            b"  .....  ",
            b"  . . .  ",
        ],
    },
    Stone {
        name: "Crater",
        drawing: [
            b"..m...r..",
            b".........",
            b"...   ...",
            b"m..   ..r",
            b"...   ...",
            b".... ....",
            b".........",
            b". r . m .",
        ],
    },
    Stone {
        name: "Strait",
        drawing: [
            b"m... ...r",
            b".........",
            b".... ....",
            b".... ....",
            b".... ....",
            b".... ....",
            b".........",
            b"r .   . m",
        ],
    },
    Stone {
        name: "Hourglass",
        drawing: [
            b"m.     .r",
            b"...   ...",
            b".... ....",
            b".........",
            b".........",
            b"...   ...",
            b"...   ...",
            b"r       m",
        ],
    },
    Stone {
        name: "Islets",
        drawing: [
            b" ..m.r.. ",
            b".. ... ..",
            b".........",
            b"... . ...",
            b". ..... .",
            b".........",
            b".. r.m ..",
            b"  . . .  ",
        ],
    },
];

impl Stone {
    /// All cells of the stone.
    pub fn cells(&self) -> Cells {
        self.find(|byte| byte != b' ')
    }

    /// The position at the start of a game.
    pub fn start(&self) -> Position {
        Position {
            patches: [
                self.find(|byte| byte == b'm'),
                self.find(|byte| byte == b'r'),
            ],
            turn: Side::Moss,
            leaps: 0,
        }
    }

    fn find(&self, matches: impl Fn(u8) -> bool) -> Cells {
        let bytes = self.drawing.iter().flat_map(|row| row.iter());
        bytes.enumerate().fold(0, |cells, (cell, &byte)| {
            cells | (matches(byte) as Cells) << cell
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Move {
    pub from: u8,
    pub to: u8,
}

impl Move {
    pub fn new(from: usize, to: usize) -> Self {
        Self {
            from: from as u8,
            to: to as u8,
        }
    }

    /// A patch that leaps leaves its old cell. Otherwise it grows: it stays,
    /// and there is a new one next to it.
    pub fn is_leap(self) -> bool {
        NEAR[self.from as usize] & 1 << self.to == 0
    }
}

/// Who has which cells, and whose turn it is. `stone` is always the set of
/// all cells of the stone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Position {
    /// Moss, Rust.
    pub patches: [Cells; 2],
    pub turn: Side,
    /// Leaps since a patch last grew.
    leaps: u8,
}

impl Position {
    pub fn of(&self, side: Side) -> Cells {
        self.patches[side as usize]
    }

    pub fn count(&self, side: Side) -> u32 {
        self.of(side).count_ones()
    }

    pub fn owner(&self, cell: usize) -> Option<Side> {
        Side::ALL
            .into_iter()
            .find(|&side| self.of(side) & 1 << cell != 0)
    }

    pub fn free(&self, stone: Cells) -> Cells {
        stone & !self.patches[0] & !self.patches[1]
    }

    /// Where the patch on this cell can grow or leap to.
    pub fn targets(&self, stone: Cells, from: usize) -> Cells {
        (NEAR[from] | FAR[from]) & self.free(stone)
    }

    /// How many more cells the side to move has than the other one.
    pub fn lead(&self) -> i32 {
        self.count(self.turn) as i32 - self.count(self.turn.other()) as i32
    }

    /// Make a move. Patches of the other side next to the new one change
    /// sides.
    pub fn play(&mut self, step: Move) {
        let mut own = self.of(self.turn) | 1 << step.to;
        if step.is_leap() {
            own &= !(1 << step.from);
            self.leaps += 1;
        } else {
            self.leaps = 0;
        }
        let other = self.turn.other();
        let changed = NEAR[step.to as usize] & self.of(other);
        self.patches[self.turn as usize] = own | changed;
        self.patches[other as usize] &= !changed;
        self.turn = other;
    }

    fn can_move(&self, stone: Cells) -> bool {
        let own = self.of(self.turn);
        each(self.free(stone)).any(|cell| (NEAR[cell] | FAR[cell]) & own != 0)
    }

    pub fn is_over(&self, stone: Cells) -> bool {
        self.too_many_leaps() || !self.can_move(stone)
    }

    pub fn too_many_leaps(&self) -> bool {
        self.leaps >= MAX_LEAPS
    }

    /// The end of the game: if the side to move is stuck, the other one gets
    /// all cells that are still free.
    pub fn finish(&mut self, stone: Cells) {
        if !self.can_move(stone) {
            self.patches[self.turn.other() as usize] |= self.free(stone);
        }
    }

    /// The side with more cells, or `None` for a draw.
    pub fn winner(&self) -> Option<Side> {
        match self.lead() {
            0 => None,
            lead if lead > 0 => Some(self.turn),
            _ => Some(self.turn.other()),
        }
    }
}
