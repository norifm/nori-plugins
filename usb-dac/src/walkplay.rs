//! WalkPlay's HID protocol, which several makers' DACs speak: report 0x4b, a read asks with 0x80 and is
//! answered in the same layout. Only reads are here.

use nori_plugin_sdk::onboard_eq::{Band, BandKind};

use crate::{curve, shelf, Active};

const REPORT: usize = 64;

/// What differs between the models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quirks {
    /// A shelf's width is a slope, and it has low shelves only.
    slopes: bool,
    /// The pre-amp's reply says nothing of itself in its fourth and fifth bytes.
    bare_preamp: bool,
    /// A shelf's gain is stored halved.
    half_shelves: bool,
    /// Its one bank is 0: any other is a misread.
    bank_0: bool,
}

impl Quirks {
    pub const MAX: Quirks = Quirks { slopes: false, bare_preamp: false, half_shelves: false, bank_0: false };
    pub const ECHO_A: Quirks = Quirks { slopes: true, ..Quirks::MAX };
    pub const MICRO: Quirks = Quirks { bank_0: true, ..Quirks::ECHO_A };
    pub const BLACK_PEARL: Quirks = Quirks { bare_preamp: true, ..Quirks::MAX };
    pub const EMBER_01: Quirks = Quirks { half_shelves: true, ..Quirks::BLACK_PEARL };
}

/// How the reports that read start.
pub const READS: &[&str] = &["4b 80 09", "4b 80 03"];

/// The reports that read the active curve: each band's, then the pre-amp's.
pub fn reads(bands: u8) -> Vec<Vec<u8>> {
    let ask = |what: u8, band: u8| {
        let mut r = vec![0; REPORT];
        (r[0], r[1], r[2], r[5]) = (0x4b, 0x80, what, band);
        r
    };
    (0..bands).map(|n| ask(9, n)).chain([ask(3, 0)]).collect()
}

/// The curve in `replies` to [`reads`].
pub fn active(q: Quirks, bands: u8, replies: &[Vec<u8>]) -> Option<Active> {
    let (preamp, held) = replies.split_last()?;
    if held.len() != bands as usize || replies.iter().any(|r| r.len() != REPORT) {
        return None;
    }
    let preamp_db = preamp[5] as i8 as f32;
    if preamp[..3] != [0x4b, 0x80, 3] || (!q.bare_preamp && preamp[3..5] != [2, 0]) || !(-30.0..=6.).contains(&preamp_db) {
        return None;
    }
    let mut out = Vec::new();
    for (n, r) in held.iter().enumerate() {
        // Every band is of one bank.
        if r[..8] != [0x4b, 0x80, 9, 0, 0, n as u8, 0, 0] || r[36] != held[0][36] || (q.bank_0 && r[36] != 0) {
            return None;
        }
        // One never set.
        if r[8..34].iter().all(|b| *b == 0) && matches!(r[34], 0 | 2) {
            continue;
        }
        let kind = match r[34] {
            1 if q.slopes => BandKind::LowShelfSlope,
            1 => BandKind::LowShelf,
            2 => BandKind::Peaking,
            3 if !q.slopes => BandKind::HighShelf,
            4 => BandKind::LowPass,
            5 => BandKind::HighPass,
            _ => return None,
        };
        let mut band = Band {
            kind,
            freq_hz: u16::from_le_bytes([r[28], r[29]]) as f32,
            q: u16::from_le_bytes([r[30], r[31]]) as f32 / 256.,
            gain_db: i16::from_le_bytes([r[32], r[33]]) as f32 / 256.,
        };
        if shelf(kind) {
            if q.half_shelves {
                band.gain_db *= 2.;
            } else {
                band.q /= std::f32::consts::SQRT_2;
            }
        }
        out.push(band);
    }
    Some(Active { curve: curve(out, preamp_db)?, slot: None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::captured::hex;

    /// Contour's read of a Protocol Micro: each report, then its reply.
    fn micro() -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let all: Vec<_> = include_str!("../captures/protocol-micro.txt").lines().map(hex).collect();
        (all.iter().step_by(2).cloned().collect(), all.iter().skip(1).step_by(2).cloned().collect())
    }

    fn read(replies: &[Vec<u8>]) -> Option<Active> {
        active(Quirks::MICRO, 8, replies)
    }

    #[test]
    fn a_micro_is_asked_as_contour_does_and_reads_flat() {
        let (asked, replies) = micro();
        assert_eq!(reads(8), asked);
        let flat = read(&replies).unwrap().curve;
        assert_eq!((flat.bands.len(), flat.preamp_db), (8, 0.));
        assert_eq!((flat.bands[0].freq_hz, flat.bands[7].freq_hz, flat.bands[0].q), (31., 4000., 0.75));
        assert!(flat.bands.iter().all(|b| b.gain_db == 0.));
    }

    #[test]
    fn values_are_signed_and_filters_keep_their_kind() {
        let (_, mut replies) = micro();
        replies[2][32..34].copy_from_slice(&(-384i16).to_le_bytes());
        replies[0][34] = 4;
        replies[8][5] = (-25i8) as u8;
        let c = read(&replies).unwrap().curve;
        assert_eq!((c.bands[2].gain_db, c.preamp_db, c.bands[0].kind), (-1.5, -25., BandKind::LowPass));
    }

    #[test]
    fn a_reply_that_is_partly_anothers_is_no_curve() {
        let (_, replies) = micro();
        for (reply, byte) in [(0, 0), (1, 1), (2, 5), (3, 34), (4, 36), (8, 2)] {
            let mut bad = replies.clone();
            bad[reply][byte] = 255;
            assert!(read(&bad).is_none(), "{reply} {byte}");
        }
        assert!(read(&replies[..8]).is_none() && read(&[]).is_none());
        let mut short = replies;
        short[0].pop();
        assert!(read(&short).is_none());
    }
}
