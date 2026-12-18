//! The keypad: 50 keys, read every 10 ms.
//!
//! ```ignore
//! let mut keypad = board.keypad;
//! loop {
//!     let key = keypad.next_press().await;
//!     let shift = keypad.keys().contains(Key::Shift);
//! }
//! ```
//!
//! See [`crate::system`] for what Shift and then On, and Esc held at the start,
//! do in every program. The On key is not part of the keypad: it is connected
//! to the chip's power button input and to the power chip. Read it with
//! [`crate::system::on_key_down`].
//!
//! The keys form a matrix of 7 rows and 8 columns on GPIO2. Column `c` (0-7) is
//! pin `2c + 1`, row `r` (1-7) is pin `2r`. The pins are used as plain GPIOs,
//! because Lefony OS reports that the chip's keypad controller (KPP) locks up on
//! a real Prime.

use embassy_time::{Duration, Timer, block_for};

use crate::gpio::mux;
use crate::mmio::{GPIO2, modify, read};

const DATA: usize = GPIO2;
const DIRECTION: usize = GPIO2 + 0x04;
const LEVEL: usize = GPIO2 + 0x08;

const COLUMN_PINS: u32 = 0xAAAA;
const ROW_PINS: u32 = 0x5554;

/// Define the keys in the order of the matrix, starting with row 1, column 0.
macro_rules! keys {
    ($($name:ident $label:literal,)*) => {
        /// A key, named after what is printed on it.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Key {
            $($name,)*
        }

        impl Key {
            /// All keys, in the order of the matrix.
            pub const ALL: &[Key] = &[$(Key::$name,)*];

            /// What is printed on the key, as far as ISO 8859-1 allows.
            pub fn label(self) -> &'static str {
                match self {
                    $(Key::$name => $label,)*
                }
            }
        }
    };
}

#[rustfmt::skip]
keys! {
    Eex "EEX", Num0 "0", Divide "÷", Multiply "×",
    Minus "-", Plus "+", Space "Space", Left "Left",

    Backspace "Backspace", Variable "x,t,n", Template "Template", Alpha "ALPHA",
    Fraction "a b/c", Vars "Vars", Sin "SIN", Toolbox "Toolbox",

    PlusMinus "+/-", Square "x²", Log "LOG", Ln "LN",
    Tan "TAN", Cos "COS", Shift "Shift", Power "x^y",

    Num "Num", Plot "Plot", Symb "Symb", Home "Home",
    Apps "Apps", Down "Down", Esc "Esc", Parentheses "( )",

    Num9 "9", Cas "CAS", Menu "Menu", View "View",
    Up "Up", Num1 "1", Dot ".", Help "Help",

    Comma ",", Num8 "8", Num7 "7", Num6 "6",
    Num5 "5", Num4 "4", Num3 "3", Num2 "2",

    Enter "Enter", Right "Right",
}

/// A set of keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Keys(u64);

impl Keys {
    pub fn contains(self, key: Key) -> bool {
        self.0 & 1 << key as u32 != 0
    }

    /// The keys in the order of [`Key::ALL`].
    pub fn iter(self) -> impl Iterator<Item = Key> {
        Key::ALL
            .iter()
            .copied()
            .filter(move |key| self.contains(*key))
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn len(self) -> u32 {
        self.0.count_ones()
    }

    /// The keys that are in either set.
    pub fn union(self, other: Keys) -> Keys {
        Keys(self.0 | other.0)
    }

    /// The keys that are in this set but not in `other`.
    pub fn difference(self, other: Keys) -> Keys {
        Keys(self.0 & !other.0)
    }
}

impl FromIterator<Key> for Keys {
    fn from_iter<I: IntoIterator<Item = Key>>(keys: I) -> Self {
        Keys(keys.into_iter().fold(0, |set, key| set | 1 << key as u32))
    }
}

impl Key {
    /// The letter printed next to the key, typed together with ALPHA. Only
    /// A to Z; the keys with symbols in that place return `None`.
    pub fn letter(self) -> Option<char> {
        use Key::*;
        Some(match self {
            Vars => 'A',
            Toolbox => 'B',
            Template => 'C',
            Variable => 'D',
            Fraction => 'E',
            Power => 'F',
            Sin => 'G',
            Cos => 'H',
            Tan => 'I',
            Ln => 'J',
            Log => 'K',
            Square => 'L',
            PlusMinus => 'M',
            Parentheses => 'N',
            Comma => 'O',
            Eex => 'P',
            Num7 => 'Q',
            Num8 => 'R',
            Num9 => 'S',
            Divide => 'T',
            Num4 => 'U',
            Num5 => 'V',
            Num6 => 'W',
            Multiply => 'X',
            Num1 => 'Y',
            Num2 => 'Z',
            _ => return None,
        })
    }

    /// The digit on the key.
    pub fn digit(self) -> Option<char> {
        use Key::*;
        Some(match self {
            Num0 => '0',
            Num1 => '1',
            Num2 => '2',
            Num3 => '3',
            Num4 => '4',
            Num5 => '5',
            Num6 => '6',
            Num7 => '7',
            Num8 => '8',
            Num9 => '9',
            _ => return None,
        })
    }
}

/// The keypad. It is read every 10 ms while a task waits for it.
pub struct Keypad {
    /// The keys that are down, as far as the program has been told.
    keys: Keys,
    last_scan: Keys,
}

impl Keypad {
    pub(crate) fn new() -> Self {
        // Keys that are down at the start only count after they were released.
        let keys = scan();
        Self {
            keys,
            last_scan: keys,
        }
    }

    /// The keys that are down, as of the last change.
    pub fn keys(&self) -> Keys {
        self.keys
    }

    /// Wait until a key goes down or up. Returns all keys that are down then.
    pub async fn changed(&mut self) -> Keys {
        loop {
            Timer::after_millis(10).await;
            let scan = scan();
            // Contacts bounce: wait for two scans that agree.
            let settled = scan == self.last_scan;
            self.last_scan = scan;
            if settled && scan != self.keys {
                self.keys = scan;
                return scan;
            }
        }
    }

    /// Wait until a key goes down, and return it. If two keys go down within
    /// 10 ms, only one of them is returned.
    pub async fn next_press(&mut self) -> Key {
        loop {
            let before = self.keys;
            if let Some(key) = self.changed().await.difference(before).iter().next() {
                return key;
            }
        }
    }
}

/// Set up the pins. Called once at startup.
pub(crate) fn init() {
    modify(DIRECTION, COLUMN_PINS | ROW_PINS, 0); // all inputs
    for pin in 1..=15 {
        let is_row = pin % 2 == 0;
        // Rows are pulled up. Columns just keep their last level.
        let pad_config = if is_row { 0x1B010 } else { 0x110B0 };
        mux(0x0C4 + 4 * pin, 0x350 + 4 * pin, 5, pad_config);
    }
    // Start with all columns high, see `scan_column`.
    modify(DATA, 0, COLUMN_PINS);
    modify(DIRECTION, 0, COLUMN_PINS);
    block_for(Duration::from_micros(5));
    modify(DIRECTION, COLUMN_PINS, 0);
}

/// Find out which keys are down right now.
///
/// There are no diodes in the matrix: with three keys down that form a right
/// angle, the fourth corner of the rectangle seems to be down as well.
fn scan() -> Keys {
    let mut keys = 0;
    for column in 0..8 {
        let levels = scan_column(column);
        for row in 1..8 {
            let position = (8 * (row - 1) + column) as usize;
            if levels & 1 << (2 * row) == 0 && position < Key::ALL.len() {
                keys |= 1 << position;
            }
        }
    }
    Keys(keys)
}

/// Whether `key` is down right now, without debouncing.
pub(crate) fn key_down(key: Key) -> bool {
    let (row, column) = (key as u32 / 8 + 1, key as u32 % 8);
    scan_column(column) & 1 << (2 * row) == 0
}

/// Pull one column low and read the rows: a pressed key passes the low level on
/// to its row.
fn scan_column(column: u32) -> u32 {
    let pin = 1 << (2 * column + 1);
    modify(DATA, pin, 0);
    modify(DIRECTION, 0, pin);
    block_for(Duration::from_micros(10));
    let levels = read(LEVEL);

    // Back to high before letting go, or the low level would linger and disturb
    // the next column.
    modify(DATA, 0, pin);
    block_for(Duration::from_micros(5));
    modify(DIRECTION, pin, 0);
    levels
}
