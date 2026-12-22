//! FiiO's HID protocol: `<report> bb 0b` asks, with a sequence, a command and its data, then a checksum
//! and 0xee; the reply has the same layout. Only reads are here; ka15.rs has the one save.

use nori_plugin_sdk::onboard_eq::{Band, BandKind};

use crate::{curve, shelf, Active};

pub(crate) const BAND: u8 = 0x15;
const SLOT: u8 = 0x16;
pub(crate) const PREAMP: u8 = 0x17;
pub(crate) const COUNT: u8 = 0x18;

/// The models, which differ in their reports' size, checksum and slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quirks {
    KA15,
    JA11,
    K13,
}

impl Quirks {
    fn report(self) -> (u8, usize) {
        match self {
            Quirks::KA15 => (7, 64),
            Quirks::JA11 => (2, 21),
            Quirks::K13 => (7, 33),
        }
    }

    /// Its checksum of report `r` whose data ends at `end`: the KA15's takes in the header, the JA11's starts
    /// at the command, and the K13 leaves it zero.
    fn checksum(self, r: &[u8], end: usize) -> u8 {
        match self {
            Quirks::KA15 => crc8(&r[1..end]),
            Quirks::JA11 => crc8(&r[5..end]),
            Quirks::K13 => 0,
        }
    }

    /// Whether `slot` turns the equalizer off; none for one it doesn't have.
    fn bypass(self, slot: u8) -> Option<bool> {
        match self {
            Quirks::KA15 if slot <= 10 => Some(slot == 10),
            Quirks::JA11 if slot <= 4 => Some(slot == 4),
            Quirks::K13 if matches!(slot, 0..=6 | 8 | 160..=169 | 240) => Some(slot == 240),
            _ => None,
        }
    }
}

/// How the reports that read start, by the model.
pub const fn starts(q: Quirks) -> &'static [&'static str] {
    match q {
        Quirks::KA15 => &["07 bb 0b 00 ?? 15", "07 bb 0b 00 ?? 16", "07 bb 0b 00 ?? 17", "07 bb 0b 00 ?? 18"],
        Quirks::JA11 => &["02 bb 0b 00 00 15", "02 bb 0b 00 00 16", "02 bb 0b 00 00 17", "02 bb 0b 00 00 18"],
        Quirks::K13 => &["07 bb 0b 00 00 15", "07 bb 0b 00 00 16", "07 bb 0b 00 00 17", "07 bb 0b 00 00 18"],
    }
}

/// Slot `slot`'s name in FiiO's app.
pub fn slot(q: Quirks, slot: u8) -> Option<&'static str> {
    const STOCK: [&str; 7] = ["Jazz", "Pop", "Rock", "Dance", "R&B", "Classic", "Hip-hop"];
    const USER: [&str; 10] = ["USER1", "USER2", "USER3", "USER4", "USER5", "USER6", "USER7", "USER8", "USER9", "USER10"];
    let n = slot as usize;
    match q {
        Quirks::JA11 => ["Vocal", "Classic", "Bass", "USER1", "Close EQ"].get(n).copied(),
        Quirks::KA15 => STOCK.iter().chain(&USER[..3]).chain(&["Close EQ"]).nth(n).copied(),
        Quirks::K13 => match slot {
            8 => Some("Retro"),
            160..=169 => Some(USER[n - 160]),
            240 => Some("BYPASS"),
            _ => STOCK.get(n).copied(),
        },
    }
}

pub(crate) fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, byte| (0..8).fold(crc ^ byte, |c, _| if c & 1 == 1 { (c >> 1) ^ 0x8c } else { c >> 1 }))
}

/// The reports that read the active curve. The slot is asked first and last: a button can change it between.
pub fn reads(q: Quirks, bands: u8) -> Vec<Vec<u8>> {
    let (id, size) = q.report();
    let asks = [(SLOT, None), (COUNT, None), (PREAMP, None)].into_iter().chain((0..bands).map(|n| (BAND, Some(n)))).chain([(SLOT, None)]);
    asks.enumerate()
        .map(|(seq, (command, band))| {
            let seq = if q == Quirks::KA15 { seq as u8 } else { 0 };
            let mut r = vec![id, 0xbb, 0x0b, 0, seq, command, band.is_some() as u8];
            r.extend(band);
            // Only the KA15 is sent a checksum.
            let crc = if q == Quirks::KA15 { crc8(&r[1..]) } else { 0 };
            r.extend([crc, 0xee]);
            r.resize(size, 0);
            r
        })
        .collect()
}

/// The curve in `replies` to [`reads`].
pub fn active(q: Quirks, bands: u8, replies: &[Vec<u8>]) -> Option<Active> {
    let count = bands as usize;
    if replies.len() != count + 4 {
        return None;
    }
    for (r, asked) in replies.iter().zip(reads(q, bands)) {
        let data = match asked[5] {
            BAND => 8,
            PREAMP => 2,
            _ => 1,
        };
        let end = 7 + data;
        // What follows the 0xee can be left over from the reply before.
        if r.len() != asked.len() || r[..3] != asked[..3] || r[5] != asked[5] || r[6] as usize != data || r[end + 1] != 0xee || r[end] != q.checksum(r, end) {
            return None;
        }
    }
    let slot = replies[0][7];
    if replies.last()?[7] != slot || replies[1][7] != bands {
        return None;
    }
    if q.bypass(slot)? {
        return Some(Active { curve: curve(Vec::new(), 0.)?, slot: Some(slot) });
    }
    let word = |r: &[u8], at: usize| u16::from_be_bytes([r[at], r[at + 1]]);
    let offset = if q == Quirks::K13 { 0. } else { 12. };
    let preamp_db = word(&replies[2], 7) as i16 as f32 / 10. - offset;
    if !(-24.0..=12.).contains(&preamp_db) {
        return None;
    }
    let mut out = Vec::new();
    for (n, r) in replies[3..3 + count].iter().enumerate() {
        if r[7] as usize != n {
            return None;
        }
        let kind = match r[14] {
            0 => BandKind::Peaking,
            1 => BandKind::LowShelf,
            2 => BandKind::HighShelf,
            3 => BandKind::BandPass,
            4 => BandKind::LowPass,
            5 => BandKind::HighPass,
            6 => BandKind::AllPass,
            _ => return None,
        };
        // Stored times the square root of 2: the KA15's shelves, and the K13's peaks.
        let scaled = (q == Quirks::KA15 && shelf(kind)) || (q == Quirks::K13 && kind == BandKind::Peaking);
        let width = word(r, 12) as f32 / 100.;
        out.push(Band { kind, freq_hz: word(r, 10) as f32, gain_db: word(r, 8) as i16 as f32 / 10., q: if scaled { width / std::f32::consts::SQRT_2 } else { width } });
    }
    Some(Active { curve: curve(out, preamp_db)?, slot: Some(slot) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::captured::active_eq;

    #[test]
    fn a_slot_changed_midway_or_a_damaged_reply_is_no_curve() {
        for (q, log, bands) in [(Quirks::KA15, "ka15/", 10), (Quirks::JA11, "ja11/", 5), (Quirks::K13, "k13-r2r/", 10)] {
            let replies = active_eq(log);
            assert!(active(q, bands, &replies).is_some(), "{log}");
            let mut moved = replies.clone();
            let last = moved.last_mut().unwrap();
            last[7] ^= 1;
            last[8] = q.checksum(last, 8);
            assert!(active(q, bands, &moved).is_none(), "{log}: a button was pressed");
            if q != Quirks::K13 {
                let mut damaged = replies;
                damaged[5][9] ^= 1;
                assert!(active(q, bands, &damaged).is_none(), "{log}: its checksum tells");
            }
        }
    }

    #[test]
    fn a_ka15_with_its_equalizer_off_is_flat() {
        let mut replies = active_eq("ka15/");
        for at in [0, 13] {
            replies[at][7] = 10;
            replies[at][8] = crc8(&replies[at][1..8]);
        }
        let a = active(Quirks::KA15, 10, &replies).unwrap();
        assert!(a.curve.bands.is_empty() && a.curve.preamp_db == 0. && a.slot == Some(10));
    }
}
