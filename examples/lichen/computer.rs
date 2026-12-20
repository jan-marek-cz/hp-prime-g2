//! The computer player. It tries its moves, the answers to them, the answers
//! to those and so on, and picks the move that leaves it the most cells when
//! the other side plays its best too (alpha-beta search).
//!
//! That can take a while, so `Search` works in small steps, and the screen
//! and the keys get their turn in between.

use alloc::{vec, vec::Vec};
use core::mem;

use crate::game::{Cells, FAR, Move, NEAR, Position, each};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Only sees its own move, and sometimes takes one at random.
    Easy,
    /// Also sees the answer.
    Medium,
    /// Looks as far ahead as it gets within its time.
    Hard,
}

impl Level {
    /// How many moves it looks ahead, at most.
    fn depth(self) -> usize {
        match self {
            Level::Easy => 1,
            Level::Medium => 2,
            Level::Hard => 12,
        }
    }
}

/// A won game counts this much, plus the lead. More than any lead.
const WIN: i32 = 1000;
const INFINITE: i32 = 10_000;

/// A move, and how much it adds to the lead right away.
type Candidate = (Move, i32);

pub struct Search {
    stone: Cells,
    position: Position,
    level: Level,
    /// The possible moves. The best one so far is always the first.
    moves: Vec<Move>,
    /// How many moves it looks ahead now. Starts with 1, then one more each
    /// time all moves were tried: the best move of the last round is tried
    /// first, which makes the next round much faster.
    depth: usize,
    /// The next move to try in this round.
    next: usize,
    /// The value of the best move of this round.
    best: i32,
    /// Lists of moves for each depth, kept so that they need no new memory.
    lists: Vec<Vec<Candidate>>,
    /// How many positions it has looked at.
    pub positions: u32,
}

impl Search {
    /// The game must not be over.
    pub fn new(stone: Cells, position: Position, level: Level, random: &mut Random) -> Self {
        let mut candidates = Vec::new();
        find_moves(stone, &position, &mut candidates);
        // Equally good moves in random order, so that no two games are alike.
        for i in (1..candidates.len()).rev() {
            candidates.swap(i, random.below(i + 1));
        }
        candidates.sort_by_key(|&(_, gain)| -gain);
        let mut moves: Vec<Move> = candidates.iter().map(|&(step, _)| step).collect();
        let mut max_depth = level.depth();
        if level == Level::Easy && random.below(3) == 0 {
            // One of the better half, without looking any further.
            let choice = random.below(moves.len().div_ceil(2));
            moves = vec![moves[choice]];
            max_depth = 1;
        }
        Self {
            stone,
            position,
            level,
            moves,
            depth: 1,
            next: 0,
            best: -INFINITE,
            lists: vec![Vec::new(); max_depth + 1],
            positions: 0,
        }
    }

    /// Try one more move. Returns the best one when it is found, or when
    /// `out_of_time` returns true.
    pub fn step(&mut self, out_of_time: &mut dyn FnMut() -> bool) -> Option<Move> {
        if self.moves.len() == 1 {
            return Some(self.moves[0]);
        }
        let mut position = self.position;
        position.play(self.moves[self.next]);
        let limits = (-INFINITE, -self.best);
        let Some(value) = self.value(&position, self.depth - 1, limits, out_of_time) else {
            return Some(self.moves[0]);
        };
        if -value > self.best {
            self.best = -value;
            self.moves[..=self.next].rotate_right(1);
        }
        self.next += 1;
        if self.next == self.moves.len() {
            // Looking further doesn't change a game that is won or lost.
            if self.depth == self.level.depth() || self.best.abs() >= WIN {
                return Some(self.moves[0]);
            }
            self.depth += 1;
            self.next = 0;
            self.best = -INFINITE;
        }
        None
    }

    /// What the position is worth to the side to move: its lead after the
    /// best moves of both sides. Only exact between the two limits. `None`
    /// when the time is up.
    fn value(
        &mut self,
        position: &Position,
        depth: usize,
        (mut low, high): (i32, i32),
        out_of_time: &mut dyn FnMut() -> bool,
    ) -> Option<i32> {
        self.positions += 1;
        if self.positions.is_multiple_of(256) && out_of_time() {
            return None;
        }
        if position.too_many_leaps() {
            return Some(final_value(self.stone, position));
        }
        match depth {
            0 => return Some(position.lead()),
            // The last move: what it gains is all that counts.
            1 => {
                return Some(match best_gain(self.stone, position) {
                    Some(gain) => position.lead() + gain,
                    None => final_value(self.stone, position),
                });
            }
            _ => {}
        }

        let mut moves = mem::take(&mut self.lists[depth]);
        find_moves(self.stone, position, &mut moves);
        // Good moves first: the sooner one is found, the more can be skipped.
        moves.sort_unstable_by_key(|&(_, gain)| -gain);
        let mut best = Some(-INFINITE);
        for &(step, _) in &moves {
            let mut next = *position;
            next.play(step);
            let Some(value) = self.value(&next, depth - 1, (-high, -low), out_of_time) else {
                best = None;
                break;
            };
            best = best.max(Some(-value));
            low = low.max(-value);
            if low >= high {
                break; // the other side won't let it come to this
            }
        }
        if moves.is_empty() {
            best = Some(final_value(self.stone, position));
        }
        self.lists[depth] = moves;
        best
    }
}

/// What a game that is over is worth to the side to move.
fn final_value(stone: Cells, position: &Position) -> i32 {
    let mut end = *position;
    end.finish(stone);
    let lead = end.lead();
    lead + WIN * lead.signum()
}

/// All moves. It doesn't matter which patch grows into a cell, so there is
/// only one such move per cell.
fn find_moves(stone: Cells, position: &Position, moves: &mut Vec<Candidate>) {
    moves.clear();
    let own = position.of(position.turn);
    let other = position.of(position.turn.other());
    for to in each(position.free(stone)) {
        // Each patch that changes sides counts twice: one more, one less.
        let gain = 2 * (NEAR[to] & other).count_ones() as i32;
        if let Some(from) = each(NEAR[to] & own).next() {
            moves.push((Move::new(from, to), gain + 1));
        }
        for from in each(FAR[to] & own) {
            moves.push((Move::new(from, to), gain));
        }
    }
}

/// The most that one move can add to the lead, or `None` without any move.
fn best_gain(stone: Cells, position: &Position) -> Option<i32> {
    let own = position.of(position.turn);
    let other = position.of(position.turn.other());
    let mut best = None;
    for to in each(position.free(stone)) {
        let gain = 2 * (NEAR[to] & other).count_ones() as i32;
        if NEAR[to] & own != 0 {
            best = best.max(Some(gain + 1));
        } else if FAR[to] & own != 0 {
            best = best.max(Some(gain));
        }
    }
    best
}

/// Xorshift: fast, and random enough for a game.
pub struct Random(u32);

impl Random {
    pub fn new(seed: u32) -> Self {
        Self(seed | 1)
    }

    /// Mix in some chance, such as the time of a key press.
    pub fn stir(&mut self, entropy: u32) {
        self.0 = (self.0 ^ entropy.wrapping_mul(0x9E37_79B9)).max(1);
    }

    /// From 0 up to, but not including, `n`.
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 as usize % n
    }
}
