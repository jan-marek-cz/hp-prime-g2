//! The computer player. It tries its moves, the answers to them, the answers
//! to those and so on, and picks the move that leaves it the most cells when
//! the other side plays its best too (alpha-beta search).
//!
//! That can take a while, so `Search` works in steps of one position each, and
//! the screen, the keys and the framework's own tasks get their turn in between.

use alloc::{vec, vec::Vec};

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

/// A position on the way from the current one to the one it looks at.
struct Node {
    position: Position,
    moves: Vec<Candidate>,
    /// The next move to try.
    next: usize,
    /// What the best move so far is worth to the side to move.
    best: i32,
    /// Only values between these two matter: one of the sides has a better
    /// choice than anything else.
    low: i32,
    high: i32,
}

pub struct Search {
    stone: Cells,
    max_depth: usize,
    /// How many moves it looks ahead now. Starts with 1, then one more each
    /// time all moves were tried: the best move of the last round is tried
    /// first, which makes the next round much faster.
    depth: usize,
    /// The first node is the current position. Its best move so far is always
    /// the first in its list. The nodes after `at` are not in use; they keep
    /// their lists, so that these need no new memory.
    path: Vec<Node>,
    at: usize,
}

impl Search {
    /// The game must not be over.
    pub fn new(stone: Cells, position: Position, level: Level, random: &mut Random) -> Self {
        let mut moves = Vec::new();
        find_moves(stone, &position, &mut moves);
        // Equally good moves in random order, so that no two games are alike.
        for i in (1..moves.len()).rev() {
            moves.swap(i, random.below(i + 1));
        }
        moves.sort_by_key(|&(_, gain)| -gain);
        if level == Level::Easy && random.below(3) == 0 {
            // One of the better half, without looking any further.
            let choice = random.below(moves.len().div_ceil(2));
            moves = vec![moves[choice]];
        }
        let max_depth = level.depth();
        let mut path: Vec<Node> = (0..max_depth)
            .map(|_| Node {
                position,
                moves: Vec::new(),
                next: 0,
                best: -INFINITE,
                low: -INFINITE,
                high: INFINITE,
            })
            .collect();
        path[0].moves = moves;
        Self {
            stone,
            max_depth,
            depth: 1,
            path,
            at: 0,
        }
    }

    /// The best move so far.
    pub fn best_move(&self) -> Move {
        self.path[0].moves[0].0
    }

    /// Look at one more position. Returns true when there is nothing more to
    /// find out.
    pub fn step(&mut self) -> bool {
        let node = &mut self.path[self.at];
        // With low >= high, the other side won't let it come to this.
        if let Some(&(step, _)) = node.moves.get(node.next)
            && node.low < node.high
        {
            node.next += 1;
            let mut position = node.position;
            position.play(step);
            let (low, high) = (-node.high, -node.low);
            let moves_left = self.depth - self.at - 1;
            match value_at_once(self.stone, &position, moves_left) {
                Some(value) => self.tried(-value),
                None => {
                    self.at += 1;
                    let node = &mut self.path[self.at];
                    find_moves(self.stone, &position, &mut node.moves);
                    // Good moves first: the sooner one is found, the more can
                    // be skipped.
                    node.moves.sort_unstable_by_key(|&(_, gain)| -gain);
                    node.position = position;
                    node.next = 0;
                    node.best = -INFINITE;
                    (node.low, node.high) = (low, high);
                }
            }
            return false;
        }

        // All moves of this node were tried.
        let value = if node.moves.is_empty() {
            final_value(self.stone, &node.position)
        } else {
            node.best
        };
        if self.at > 0 {
            self.at -= 1;
            self.tried(-value);
            return false;
        }
        // Looking further doesn't change a game that is won or lost.
        if node.moves.len() == 1 || self.depth == self.max_depth || value.abs() >= WIN {
            return true;
        }
        self.depth += 1;
        node.next = 0;
        node.best = -INFINITE;
        node.low = -INFINITE;
        false
    }

    /// The last move of the current node turned out to be worth this much.
    fn tried(&mut self, value: i32) {
        let node = &mut self.path[self.at];
        if value > node.best {
            node.best = value;
            if self.at == 0 {
                node.moves[..node.next].rotate_right(1);
            }
        }
        node.low = node.low.max(value);
    }
}

/// What a position is worth to the side to move, if that doesn't take looking
/// at its moves one by one.
fn value_at_once(stone: Cells, position: &Position, moves_left: usize) -> Option<i32> {
    if position.too_many_leaps() {
        return Some(final_value(stone, position));
    }
    match moves_left {
        0 => Some(position.lead()),
        // The last move: what it gains is all that counts.
        1 => Some(match best_gain(stone, position) {
            Some(gain) => position.lead() + gain,
            None => final_value(stone, position),
        }),
        _ => None,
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
