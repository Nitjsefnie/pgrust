pub const READER_MODE: u8 = 0;
pub const READER_CURSOR: u8 = 1;
pub const READER_TOTAL: u8 = 2;
pub const END_RUN: u8 = 3;
pub const TOP_N: u8 = 4;
pub const TOP_SOFT: u8 = 5;
pub const BOUND_ARMED: u8 = 6;
pub const BOUND_FLAGS: u8 = 7;
pub const BOUND_WORD: u8 = 8;
pub const GROUPS_ARRIVALS: u8 = 9;
pub const INC_START: u8 = 10;
pub const INC_DISORDER: u8 = 11;
pub const TOP_SEEN: u8 = 12;
/// value and flags, count then offset
pub const TOP_BOUND: u8 = 29;
/// keyed `usize::MAX - 1 - slot`
pub const SLOT_BASE: u8 = 33;
pub const INC_ROWS: u8 = 34;
pub const INC_MODE: u8 = 35;
pub const INC_HELD: u8 = 36;
pub const INC_OUT: u8 = 37;
pub const INC_CLOSED: u8 = 38;
pub const INC_DONE: u8 = 39;
pub const INC_WANT: u8 = 40;
pub const INC_BASE: u8 = 41;
pub const INC_SPLIT_LO: u8 = 42;
pub const INC_SPLIT_HI: u8 = 43;
pub const INC_OUT_HI: u8 = 44;
pub const INC_HELD_HI: u8 = 45;
pub const INC_PEND: u8 = 46;
/// `2 n + full`, 0: none
pub const INC_BOUND: u8 = 47;
/// gathered rows `[from, to)`
pub const FETCH_FROM: u8 = 48;
pub const FETCH_TO: u8 = 49;
/// 1 fell back, 2 stopped, 0 re-armed
pub const INC_SPILL: u8 = 50;
pub const INC_HANDED: u8 = 51;
pub const INC_ASKED: u8 = 52;
