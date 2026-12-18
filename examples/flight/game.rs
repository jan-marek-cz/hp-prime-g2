//! The world and its rules: the ship, the blocks, the crystals. No hardware
//! here: `update` gets the time that passed and the arrows, and `render.rs`
//! draws the result.
//!
//! The world: x points right, y up and z forward, in the direction of flight.
//! The ground is at y = 0. One unit is about a meter.

use alloc::vec::Vec;
use core::f32::consts::PI;
use core::ops::{Add, Mul, Neg, Sub};

use libm::{cosf, sinf, sqrtf};

/// Half the width of the corridor the ship flies in.
pub const CORRIDOR: f32 = 12.0;

const SHIP_X_LIMIT: f32 = 11.0;
const SHIP_Y_MIN: f32 = 0.7;
const SHIP_Y_MAX: f32 = 7.0;
/// Half the size of the box that counts for hitting a block. A bit smaller
/// than the ship, which is pointed.
const SHIP_HALF_SIZE: Vec3 = Vec3::new(0.9, 0.3, 1.0);

/// Units per second, sideways and up or down, with an arrow held.
const SIDE_SPEED: f32 = 12.0;
const CLIMB_SPEED: f32 = 7.0;
/// How fast the ship reaches that speed: higher is more direct.
const RESPONSE: f32 = 8.0;

/// Forward speed at the start and at most, units per second.
const START_SPEED: f32 = 18.0;
const TOP_SPEED: f32 = 40.0;
/// Speed gained per unit flown.
const SPEED_UP: f32 = 0.01;
const TITLE_SPEED: f32 = 16.0;

/// New rows of blocks appear this far ahead of the ship, hidden in the fog.
const SPAWN_AHEAD: f32 = 92.0;
/// No blocks for this distance after a start.
const RUNWAY: f32 = 45.0;
/// Each row of blocks leaves a free window around this point. It moves from
/// row to row, never further than the ship can follow.
const WINDOW: (f32, f32) = (2.0, 1.4);
const WINDOW_X_LIMIT: f32 = 9.5;
const WINDOW_Y_RANGE: (f32, f32) = (1.6, 5.8);

/// After a crash, arrows are ignored for this long.
pub const RESTART_DELAY: f32 = 1.0;

const POINTS_PER_CRYSTAL: u32 = 50;

/// An f32 gets coarse far from 0: at 100 000 its steps are 1/128. So when
/// the ship has flown this far, everything moves back by it. A multiple of
/// twice the ground's tiles, so that the checkerboard stays the same.
const SHIFT_BACK: f32 = 10_000.0;
/// `time` starts again from 0 after this many seconds (about 21 minutes).
/// Whatever turns or flickers with it repeats in this time, so nothing jumps.
const TIME_WRAP: f32 = 400.0 * PI;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub fn dot(self, other: Vec3) -> f32 {
        self.x * other.x + self.y * other.y + self.z * other.z
    }

    pub fn cross(self, other: Vec3) -> Vec3 {
        Vec3::new(
            self.y * other.z - self.z * other.y,
            self.z * other.x - self.x * other.z,
            self.x * other.y - self.y * other.x,
        )
    }

    pub fn length(self) -> f32 {
        sqrtf(self.dot(self))
    }

    pub fn normalized(self) -> Vec3 {
        let length = self.length();
        if length > 0.0 {
            self * (1.0 / length)
        } else {
            self
        }
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    fn add(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x + other.x, self.y + other.y, self.z + other.z)
    }
}

impl Sub for Vec3 {
    type Output = Vec3;
    fn sub(self, other: Vec3) -> Vec3 {
        Vec3::new(self.x - other.x, self.y - other.y, self.z - other.z)
    }
}

impl Mul<f32> for Vec3 {
    type Output = Vec3;
    fn mul(self, factor: f32) -> Vec3 {
        Vec3::new(self.x * factor, self.y * factor, self.z * factor)
    }
}

impl Neg for Vec3 {
    type Output = Vec3;
    fn neg(self) -> Vec3 {
        Vec3::new(-self.x, -self.y, -self.z)
    }
}

/// Turns a point: first roll around z (positive: the right side goes down),
/// then pitch around x (positive: the front goes up), then yaw around y
/// (positive: the front turns right).
#[derive(Clone, Copy)]
pub struct Rotation {
    /// Sine and cosine of each angle.
    roll: (f32, f32),
    pitch: (f32, f32),
    yaw: (f32, f32),
}

impl Rotation {
    pub fn new(roll: f32, pitch: f32, yaw: f32) -> Self {
        let sin_cos = |angle| (sinf(angle), cosf(angle));
        Self {
            roll: sin_cos(roll),
            pitch: sin_cos(pitch),
            yaw: sin_cos(yaw),
        }
    }

    pub fn apply(&self, point: Vec3) -> Vec3 {
        let (s, c) = self.roll;
        let (x, y) = (point.x * c + point.y * s, -point.x * s + point.y * c);
        let (s, c) = self.pitch;
        let (y, z) = (y * c + point.z * s, -y * s + point.z * c);
        let (s, c) = self.yaw;
        let (x, z) = (x * c + z * s, -x * s + z * c);
        Vec3::new(x, y, z)
    }
}

/// The ship: an arrowhead, nose forward. Convex, so that drawing only the
/// faces that point to the camera is enough.
pub const SHIP: [Vec3; 5] = [
    Vec3::new(0.0, 0.05, 1.7),  // nose
    Vec3::new(-1.3, 0.0, -0.8), // left wing tip
    Vec3::new(1.3, 0.0, -0.8),  // right wing tip
    Vec3::new(0.0, 0.25, -0.1), // top
    Vec3::new(0.0, -0.25, 0.0), // bottom
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Hull,
    Deck,
    Belly,
}

/// The ship's faces: three corners from `SHIP` each.
pub const SHIP_FACES: [([usize; 3], Part); 6] = [
    ([0, 1, 3], Part::Hull),
    ([0, 3, 2], Part::Hull),
    ([1, 2, 3], Part::Deck),
    ([0, 4, 1], Part::Belly),
    ([0, 2, 4], Part::Belly),
    ([1, 4, 2], Part::Belly),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Stands on the ground: fly around it, or over a low one.
    Pillar,
    /// Floats: fly around, over or under it.
    Floater,
    /// Long and low: fly over it.
    Wall,
}

/// A box, from `min` to `max`.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    pub min: Vec3,
    pub max: Vec3,
    pub kind: Kind,
}

impl Block {
    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    fn overlaps(&self, other: &Block) -> bool {
        self.min.x < other.max.x
            && other.min.x < self.max.x
            && self.min.y < other.max.y
            && other.min.y < self.max.y
            && self.min.z < other.max.z
            && other.min.z < self.max.z
    }
}

/// A piece of the ship after a crash: one of its faces.
#[derive(Clone, Copy, Debug)]
pub struct Piece {
    pub center: Vec3,
    /// The corners, relative to `center`, before `angles` turn them.
    pub corners: [Vec3; 3],
    pub angles: Vec3,
    pub part: Part,
    velocity: Vec3,
    spin: Vec3,
}

impl Piece {
    pub fn points(&self) -> [Vec3; 3] {
        let rotation = Rotation::new(self.angles.x, self.angles.y, self.angles.z);
        self.corners
            .map(|corner| self.center + rotation.apply(corner))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Before the first flight: the ship flies by itself.
    Title,
    Playing,
    Crashed,
}

/// The arrows.
#[derive(Clone, Copy, Debug, Default)]
pub struct Input {
    pub left: bool,
    pub right: bool,
    pub up: bool,
    pub down: bool,
    /// An arrow went down since the last update.
    pub pressed: bool,
}

/// What happened in an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Started,
    Crystal,
    Crashed,
}

/// Where a row of blocks leaves room for the ship.
struct Row {
    z: f32,
    x: f32,
    y: f32,
}

pub struct Game {
    pub mode: Mode,
    /// Seconds since the program started, for things that turn and blink.
    pub time: f32,
    /// Seconds since `mode` last changed.
    pub mode_time: f32,
    pub ship: Vec3,
    /// x and y: steering, z: forward speed.
    pub velocity: Vec3,
    pub blocks: Vec<Block>,
    pub crystals: Vec<Vec3>,
    pub pieces: Vec<Piece>,
    pub distance: f32,
    pub crystals_taken: u32,
    pub best: u32,
    /// The last crash set a new best score.
    pub new_best: bool,
    rows: Vec<Row>,
    next_row: f32,
    window: (f32, f32),
    random: Random,
}

impl Game {
    pub fn new(seed: u32) -> Self {
        Self {
            mode: Mode::Title,
            time: 0.0,
            mode_time: 0.0,
            ship: Vec3::new(0.0, 2.5, 0.0),
            velocity: Vec3::new(0.0, 0.0, TITLE_SPEED),
            blocks: Vec::new(),
            crystals: Vec::new(),
            pieces: Vec::new(),
            distance: 0.0,
            crystals_taken: 0,
            best: 0,
            new_best: false,
            rows: Vec::new(),
            next_row: 30.0,
            window: (0.0, 2.5),
            random: Random(seed | 1),
        }
    }

    /// Mix some chance into the random numbers, such as the time of a key press.
    pub fn stir(&mut self, entropy: u32) {
        self.random.0 ^= entropy.wrapping_mul(0x9E37_79B9);
        if self.random.0 == 0 {
            self.random.0 = 1;
        }
    }

    pub fn score(&self) -> u32 {
        (self.distance / 2.0) as u32 + self.crystals_taken * POINTS_PER_CRYSTAL
    }

    /// How far the ship leans into a turn, in radians. Positive: to the right.
    pub fn bank(&self) -> f32 {
        self.velocity.x / SIDE_SPEED * 0.5
    }

    /// Where the ship's corners (`SHIP`) are now.
    pub fn ship_points(&self) -> [Vec3; 5] {
        let rotation = self.ship_rotation();
        SHIP.map(|point| self.ship + rotation.apply(point))
    }

    /// The engine's flame behind the ship, flickering.
    pub fn flame_points(&self) -> [Vec3; 3] {
        let length = 0.7 + 0.25 * sinf(self.time * 40.0) + 0.01 * self.velocity.z;
        let rotation = self.ship_rotation();
        [
            Vec3::new(-0.45, -0.02, -0.8),
            Vec3::new(0.45, -0.02, -0.8),
            Vec3::new(0.0, -0.02, -0.8 - length),
        ]
        .map(|point| self.ship + rotation.apply(point))
    }

    fn ship_rotation(&self) -> Rotation {
        let pitch = self.velocity.y / CLIMB_SPEED * 0.12;
        let yaw = 0.5 * self.velocity.x / self.velocity.z.max(1.0);
        Rotation::new(self.bank(), pitch, yaw)
    }

    /// How strongly the camera shakes, just after a crash.
    pub fn shake(&self) -> f32 {
        match self.mode {
            Mode::Crashed => (0.5 - self.mode_time).max(0.0) * 0.8,
            _ => 0.0,
        }
    }

    /// Move everything on by `dt` seconds.
    pub fn update(&mut self, dt: f32, input: Input) -> Option<Event> {
        self.time += dt;
        if self.time > TIME_WRAP {
            self.time -= TIME_WRAP;
        }
        self.mode_time += dt;
        if self.ship.z > SHIFT_BACK {
            self.shift_back();
        }
        match self.mode {
            Mode::Title => {
                if input.pressed {
                    self.start();
                    return Some(Event::Started);
                }
                let (x, y) = self.autopilot();
                self.steer(dt, x, y);
            }
            Mode::Playing => {
                let x = input.right as i8 - input.left as i8;
                let y = input.up as i8 - input.down as i8;
                self.steer(dt, x as f32, y as f32);
                self.velocity.z = (START_SPEED + self.distance * SPEED_UP).min(TOP_SPEED);
            }
            Mode::Crashed => {
                if input.pressed && self.mode_time > RESTART_DELAY {
                    self.start();
                    return Some(Event::Started);
                }
                // Slow down, and the camera levels out.
                self.velocity = self.velocity * (1.0 - 2.5 * dt).max(0.0);
                for piece in &mut self.pieces {
                    piece.fly(dt);
                }
            }
        }

        let step = self.velocity.z * dt;
        self.ship.z += step;
        if self.mode == Mode::Playing {
            self.distance += step;
        }
        while self.next_row < self.ship.z + SPAWN_AHEAD {
            self.add_row();
        }
        // Forget what the camera, 8.5 units behind the ship, has passed.
        let gone = self.ship.z - 10.0;
        self.blocks.retain(|block| block.max.z > gone);
        self.crystals.retain(|crystal| crystal.z > gone);
        let ship_z = self.ship.z;
        self.rows.retain(|row| row.z + 3.0 > ship_z);

        if self.mode != Mode::Playing {
            return None;
        }
        let ship = Block {
            min: self.ship - SHIP_HALF_SIZE,
            max: self.ship + SHIP_HALF_SIZE,
            kind: Kind::Floater,
        };
        if self.blocks.iter().any(|block| block.overlaps(&ship)) {
            self.crash();
            return Some(Event::Crashed);
        }
        let ship = self.ship;
        let count = self.crystals.len();
        self.crystals
            .retain(|crystal| (*crystal - ship).length() > 1.4);
        let taken = (count - self.crystals.len()) as u32;
        self.crystals_taken += taken;
        (taken > 0).then_some(Event::Crystal)
    }

    fn shift_back(&mut self) {
        let back = |z: &mut f32| *z -= SHIFT_BACK;
        back(&mut self.ship.z);
        back(&mut self.next_row);
        for block in &mut self.blocks {
            back(&mut block.min.z);
            back(&mut block.max.z);
        }
        self.crystals
            .iter_mut()
            .for_each(|crystal| back(&mut crystal.z));
        self.rows.iter_mut().for_each(|row| back(&mut row.z));
        self.pieces
            .iter_mut()
            .for_each(|piece| back(&mut piece.center.z));
    }

    fn start(&mut self) {
        self.mode = Mode::Playing;
        self.mode_time = 0.0;
        self.ship = Vec3::new(0.0, 2.5, self.ship.z);
        self.velocity = Vec3::new(0.0, 0.0, START_SPEED);
        self.distance = 0.0;
        self.crystals_taken = 0;
        self.new_best = false;
        self.blocks.clear();
        self.crystals.clear();
        self.pieces.clear();
        self.rows.clear();
        self.next_row = self.ship.z + RUNWAY;
        self.window = (0.0, 2.5);
    }

    fn crash(&mut self) {
        self.mode = Mode::Crashed;
        self.mode_time = 0.0;
        let score = self.score();
        if score > self.best {
            self.best = score;
            self.new_best = true;
        }
        // Each face of the ship flies off on its own.
        let points = self.ship_points();
        self.pieces.clear();
        for (corners, part) in SHIP_FACES {
            let corners = corners.map(|index| points[index]);
            let center = (corners[0] + corners[1] + corners[2]) * (1.0 / 3.0);
            let outward = (center - self.ship) * 5.0;
            let velocity = Vec3::new(
                outward.x + self.random.range(-3.0, 3.0),
                outward.y + self.random.range(2.0, 7.0),
                self.velocity.z * 0.6 + self.random.range(-2.0, 4.0),
            );
            let spin = Vec3::new(
                self.random.range(-9.0, 9.0),
                self.random.range(-9.0, 9.0),
                self.random.range(-9.0, 9.0),
            );
            self.pieces.push(Piece {
                center,
                corners: corners.map(|corner| corner - center),
                angles: Vec3::default(),
                part,
                velocity,
                spin,
            });
        }
    }

    /// Steer towards the given direction, -1 to 1 for both x and y.
    fn steer(&mut self, dt: f32, mut x: f32, mut y: f32) {
        // At the edge, slow down instead of pushing on.
        if (x > 0.0 && self.ship.x >= SHIP_X_LIMIT) || (x < 0.0 && self.ship.x <= -SHIP_X_LIMIT) {
            x = 0.0;
        }
        if (y > 0.0 && self.ship.y >= SHIP_Y_MAX) || (y < 0.0 && self.ship.y <= SHIP_Y_MIN) {
            y = 0.0;
        }
        let response = (dt * RESPONSE).min(1.0);
        self.velocity.x += (x * SIDE_SPEED - self.velocity.x) * response;
        self.velocity.y += (y * CLIMB_SPEED - self.velocity.y) * response;
        self.ship.x = (self.ship.x + self.velocity.x * dt).clamp(-SHIP_X_LIMIT, SHIP_X_LIMIT);
        self.ship.y = (self.ship.y + self.velocity.y * dt).clamp(SHIP_Y_MIN, SHIP_Y_MAX);
    }

    /// Before the first flight: head for the free window of the next row.
    fn autopilot(&self) -> (f32, f32) {
        match self.rows.first() {
            Some(row) => (
                ((row.x - self.ship.x) * 0.6).clamp(-1.0, 1.0),
                ((row.y - self.ship.y) * 0.6).clamp(-1.0, 1.0),
            ),
            None => (0.0, 0.0),
        }
    }

    /// 0 at the start, 1 when it doesn't get any harder.
    fn difficulty(&self) -> f32 {
        match self.mode {
            Mode::Playing => (self.distance / 2000.0).min(1.0),
            _ => 0.3,
        }
    }

    /// Add a row of blocks at `next_row`.
    fn add_row(&mut self) {
        let z = self.next_row;
        let difficulty = self.difficulty();
        let speed = self.velocity.z.max(START_SPEED);
        let spacing = speed * (0.75 - 0.3 * difficulty);
        self.next_row += spacing;

        // Move the free window, as far as the ship can follow between two
        // rows. Blocks are up to 3 units deep, the ship 2 units long.
        let time = ((spacing - 5.0) / speed).max(0.15);
        let reach_x = SIDE_SPEED * time * 0.6;
        let reach_y = CLIMB_SPEED * time * 0.6;
        let x = (self.window.0 + self.random.range(-reach_x, reach_x))
            .clamp(-WINDOW_X_LIMIT, WINDOW_X_LIMIT);
        let y = (self.window.1 + self.random.range(-reach_y, reach_y))
            .clamp(WINDOW_Y_RANGE.0, WINDOW_Y_RANGE.1);
        self.window = (x, y);
        self.rows.push(Row { z, x, y });
        let window = Block {
            min: Vec3::new(x - WINDOW.0, y - WINDOW.1, f32::MIN),
            max: Vec3::new(x + WINDOW.0, y + WINDOW.1, f32::MAX),
            kind: Kind::Floater,
        };

        let first = self.blocks.len();
        let count = 1 + self.random.below(2 + (3.0 * difficulty) as u32);
        for _ in 0..count {
            for _ in 0..10 {
                let block = self.random_block(z);
                if !block.overlaps(&window)
                    && !self.blocks[first..]
                        .iter()
                        .any(|other| other.overlaps(&block))
                {
                    self.blocks.push(block);
                    break;
                }
            }
        }
        if self.random.chance(0.4) {
            let crystal = Vec3::new(x + self.random.range(-0.8, 0.8), y, z + 1.5);
            self.crystals.push(crystal);
        }
    }

    fn random_block(&mut self, z: f32) -> Block {
        let random = &mut self.random;
        let (kind, width, bottom, height) = match random.below(10) {
            0..=4 => (
                Kind::Pillar,
                random.range(1.5, 3.5),
                0.0,
                random.range(3.0, 10.0),
            ),
            5..=7 => (
                Kind::Floater,
                random.range(2.0, 5.0),
                random.range(2.2, 5.5),
                random.range(1.2, 2.5),
            ),
            _ => (
                Kind::Wall,
                random.range(4.0, 9.0),
                0.0,
                random.range(0.8, 2.0),
            ),
        };
        let depth = random.range(1.5, 3.0);
        let x = random.range(-CORRIDOR + width / 2.0, CORRIDOR - width / 2.0);
        Block {
            min: Vec3::new(x - width / 2.0, bottom, z),
            max: Vec3::new(x + width / 2.0, bottom + height, z + depth),
            kind,
        }
    }
}

impl Piece {
    fn fly(&mut self, dt: f32) {
        self.velocity.y -= 14.0 * dt;
        self.center = self.center + self.velocity * dt;
        self.angles = self.angles + self.spin * dt;
        if self.center.y < 0.3 {
            // Bounce off the ground, losing speed.
            self.center.y = 0.3;
            self.velocity = Vec3::new(
                self.velocity.x * 0.7,
                -self.velocity.y * 0.4,
                self.velocity.z * 0.7,
            );
            self.spin = self.spin * 0.6;
        }
    }
}

/// Xorshift: fast, and random enough for a game.
struct Random(u32);

impl Random {
    fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }

    /// From 0 up to, but not including, `n`.
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }

    /// From `low` up to `high`.
    fn range(&mut self, low: f32, high: f32) -> f32 {
        let unit = (self.next() >> 8) as f32 / (1 << 24) as f32;
        low + (high - low) * unit
    }

    fn chance(&mut self, probability: f32) -> bool {
        self.range(0.0, 1.0) < probability
    }
}
