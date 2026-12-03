//! Elevation per shared info: the record of [`crate::format::Section::SegmentElevation`]
//! (the `elevation` attribute group).
//!
//! Each shared info stores three u16 words, along its stored shape (the digitisation
//! direction):
//!
//! | Word | Field |
//! |---|---|
//! | 0 | climb in decimetres, saturating at [`MAX_DM`] |
//! | 1 | descent in decimetres, saturating at [`MAX_DM`] |
//! | 2 | four 4-bit [grade codes](GRADE_CODE_PERMILLE), low to high: rise, fall, max up, max down |
//!
//! - The **rise grade** is the climb-weighted grade of the rising parts, Σ Δh·g / Σ Δh, so
//!   `climb / rise` is about the length that climbs. The **fall grade** is the same for the
//!   falling parts.
//! - **Max up** and **max down** are the steepest grades over any 100 m of the shared info
//!   (its net grade when it is shorter).
//! - An edge that runs against the shape swaps climb with descent, rise with fall and max up
//!   with max down ([`SegmentElevation::reversed`]).
//! - A shared info whose shape leaves the terrain stores [`UNKNOWN_DM`] in both height words
//!   and zero grade codes ([`SegmentElevation::is_known`]).
//!
//! How the compiler samples the heights (per-way smoothing, bridges and tunnels, node
//! heights) is `wayfarer_compiler`'s elevation module; the layout is all a reader needs.

/// Grade codes in per mille: code `c` stands for `GRADE_CODE_PERMILLE[c]`. Fine steps where
/// roads are, coarser ones on steep tracks; code 15 means 26 % or steeper.
pub const GRADE_CODE_PERMILLE: [u16; 16] = [
    0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 120, 140, 170, 210, 260,
];

/// The largest climb or descent stored, in decimetres; more saturates.
pub const MAX_DM: u16 = 0xFFFE;
/// The height words of a shared info without elevation.
pub const UNKNOWN_DM: u16 = 0xFFFF;

/// The grade code nearest to `permille` (ties to the lower code); negative grades read as 0.
pub fn grade_code(permille: i64) -> u8 {
    let mut best = 0usize;
    for (code, &level) in GRADE_CODE_PERMILLE.iter().enumerate() {
        let gap = (i64::from(level) - permille).abs();
        let best_gap = (i64::from(GRADE_CODE_PERMILLE[best]) - permille).abs();
        if gap < best_gap {
            best = code;
        }
    }
    best as u8
}

/// The grade a code stands for, in per mille (codes above 15 read as 15).
pub fn grade_permille(code: u8) -> u16 {
    GRADE_CODE_PERMILLE[usize::from(code.min(15))]
}

/// One shared info's (or one directed edge's) elevation record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SegmentElevation {
    /// Climb in decimetres ([`UNKNOWN_DM`] when unknown).
    pub climb_dm: u16,
    /// Descent in decimetres ([`UNKNOWN_DM`] when unknown).
    pub descent_dm: u16,
    /// Grade code of the rising parts, climb-weighted.
    pub rise: u8,
    /// Grade code of the falling parts, descent-weighted.
    pub fall: u8,
    /// Grade code of the steepest 100 m uphill.
    pub max_up: u8,
    /// Grade code of the steepest 100 m downhill.
    pub max_down: u8,
}

impl SegmentElevation {
    /// The record of a shared info outside the terrain.
    pub const UNKNOWN: Self = Self {
        climb_dm: UNKNOWN_DM,
        descent_dm: UNKNOWN_DM,
        rise: 0,
        fall: 0,
        max_up: 0,
        max_down: 0,
    };

    /// Whether the record holds heights (it is not [`Self::UNKNOWN`]).
    pub fn is_known(&self) -> bool {
        !(self.climb_dm == UNKNOWN_DM && self.descent_dm == UNKNOWN_DM)
    }

    /// The record for travel against the shape.
    pub fn reversed(self) -> Self {
        Self {
            climb_dm: self.descent_dm,
            descent_dm: self.climb_dm,
            rise: self.fall,
            fall: self.rise,
            max_up: self.max_down,
            max_down: self.max_up,
        }
    }

    /// The three stored words.
    pub fn to_words(self) -> [u16; 3] {
        [
            self.climb_dm,
            self.descent_dm,
            u16::from(self.rise & 15)
                | u16::from(self.fall & 15) << 4
                | u16::from(self.max_up & 15) << 8
                | u16::from(self.max_down & 15) << 12,
        ]
    }

    /// A record from its three stored words.
    pub fn from_words(words: [u16; 3]) -> Self {
        let code = |shift: u16| ((words[2] >> shift) & 15) as u8;
        Self {
            climb_dm: words[0],
            descent_dm: words[1],
            rise: code(0),
            fall: code(4),
            max_up: code(8),
            max_down: code(12),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grade_codes_round_to_the_nearest_level() {
        assert_eq!(grade_code(-30), 0);
        assert_eq!(grade_code(4), 0);
        assert_eq!(grade_code(5), 0);
        assert_eq!(grade_code(6), 1);
        assert_eq!(grade_code(110), 10);
        assert_eq!(grade_code(111), 11);
        assert_eq!(grade_code(240), 15);
        assert_eq!(grade_code(900), 15);
        for code in 0..16u8 {
            assert_eq!(grade_code(i64::from(grade_permille(code))), code);
        }
    }

    #[test]
    fn records_round_trip_and_reverse() {
        let record = SegmentElevation {
            climb_dm: 123,
            descent_dm: 45,
            rise: 6,
            fall: 2,
            max_up: 11,
            max_down: 3,
        };
        assert_eq!(SegmentElevation::from_words(record.to_words()), record);
        let back = record.reversed();
        assert_eq!((back.climb_dm, back.descent_dm), (45, 123));
        assert_eq!(
            (back.rise, back.fall, back.max_up, back.max_down),
            (2, 6, 3, 11)
        );
        assert_eq!(back.reversed(), record);
        assert!(!SegmentElevation::UNKNOWN.is_known());
        assert!(SegmentElevation::default().is_known());
    }
}
