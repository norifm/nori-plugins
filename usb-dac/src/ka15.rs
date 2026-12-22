//! Saving to the FiiO KA15's USER1. The DAC stores whichever slot is active and ignores the one it is told,
//! so nori reads the slot back before the store. Every report equals the one in Contour's captures of saves
//! that worked, the sequence bytes too. Ported from Contour's FiioCodec.kt; see NOTICE.

use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve, Limits, Saving, Span};

use crate::fiio::{crc8, BAND, COUNT, PREAMP};
use crate::{shelf, Link};

/// The slot saves go to.
pub const USER1: u8 = 7;
/// How the reports that change what it plays start, and the one that has it store USER1.
pub const WRITES: &[&str] = &["07 aa 0a 00 ?? 15", "07 aa 0a 00 ?? 17", "07 aa 0a 00 ?? 18"];
pub const STORES: &[&str] = &["07 aa 0a 00 ?? 19 01 07"];

const BANDS: usize = 10;
const STORE: u8 = 0x19;
/// Contour's pause after a store: the DAC answers again then.
const SETTLE_MS: u32 = 2000;
const FREQ_HZ: Span = Span { min: 20., max: 20000. };
const GAIN_DB: Span = Span { min: -12., max: 12. };
const Q: Span = Span { min: 0.1, max: 10. };
/// Whole decibels: a fraction resets the DAC while it is sent (Contour's device record).
const PREAMP_DB: Span = Span { min: -24., max: 0. };
/// The width's register, in hundredths.
const REGISTER: (i16, i16) = (10, 1000);

/// Shelves are stored times the square root of 2, in the same register.
fn scale(kind: BandKind) -> f32 {
    if shelf(kind) { std::f32::consts::SQRT_2 } else { 1. }
}

/// The widths `kind` keeps once rounded to its register.
fn widths(kind: BandKind) -> Span {
    let least = REGISTER.0.max((Q.min * scale(kind) * 100.).ceil() as i16);
    Span { min: least as f32 / 100. / scale(kind), max: Q.max.min(REGISTER.1 as f32 / 100. / scale(kind)) }
}

pub fn saving() -> Saving {
    let limits = Limits {
        bands: BANDS as u8,
        kinds: vec![BandKind::Peaking, BandKind::LowShelf, BandKind::HighShelf],
        freq_hz: FREQ_HZ,
        gain_db: GAIN_DB,
        q: widths(BandKind::Peaking),
        shelf_q: widths(BandKind::LowShelf),
        preamp_db: PREAMP_DB,
    };
    Saving { limits, settle_ms: SETTLE_MS, restarts: false }
}

/// `x` in steps of 1/`scale`, when it is one exactly.
fn register(x: f32, scale: f32) -> Option<i16> {
    let value = (x * scale).round();
    (x.is_finite() && (x - value / scale).abs() < 0.00001).then_some(value as i16)
}

/// The band's report data after its number: exact registers, or none. A save never rounds.
fn registers(b: &Band) -> Option<[u8; 7]> {
    let within = |s: Span, v: f32| (s.min..=s.max).contains(&v);
    let kind = match b.kind {
        BandKind::Peaking => 0,
        BandKind::LowShelf => 1,
        BandKind::HighShelf => 2,
        _ => return None,
    };
    if !within(FREQ_HZ, b.freq_hz) || !within(GAIN_DB, b.gain_db) || !within(widths(b.kind), b.q) || b.freq_hz.fract() != 0. {
        return None;
    }
    let q = register(b.q * scale(b.kind), 100.).filter(|q| (REGISTER.0..=REGISTER.1).contains(q))?;
    let ([g1, g2], [f1, f2], [q1, q2]) = (register(b.gain_db, 10.)?.to_be_bytes(), (b.freq_hz as u16).to_be_bytes(), q.to_be_bytes());
    Some([g1, g2, f1, f2, q1, q2, kind])
}

/// `curve` as the DAC reads back once it holds it: ten bands, the unused ones flat. The pre-amp goes down to a
/// whole decibel, so nothing gets louder.
pub fn rounded(mut curve: Curve) -> Option<Curve> {
    if curve.bands.len() > BANDS {
        return None;
    }
    for b in &mut curve.bands {
        b.freq_hz = b.freq_hz.round();
        // Adding zero makes a rounded -0 the 0 it reads back as.
        b.gain_db = (b.gain_db * 10.).round() / 10. + 0.;
        b.q = (b.q * scale(b.kind) * 100.).round() / 100. / scale(b.kind);
    }
    curve.bands.resize(BANDS, Band { kind: BandKind::Peaking, freq_hz: 100., gain_db: 0., q: 1. });
    curve.preamp_db = curve.preamp_db.floor() + 0.;
    writes(&curve).map(|_| curve)
}

fn report(seq: u8, command: u8, data: &[u8]) -> Vec<u8> {
    let mut r = vec![7, 0xaa, 0x0a, 0, seq, command, data.len() as u8];
    r.extend(data);
    r.extend([crc8(&r[1..]), 0xee]);
    r.resize(64, 0);
    r
}

/// The reports that have the DAC play `curve`: the pre-amp, the number of bands, then each band. None for a
/// curve it can't hold exactly.
fn writes(curve: &Curve) -> Option<Vec<Vec<u8>>> {
    let whole = curve.preamp_db.fract() == 0. && (PREAMP_DB.min..=PREAMP_DB.max).contains(&curve.preamp_db);
    if !whole || curve.bands.len() != BANDS {
        return None;
    }
    let preamp = ((curve.preamp_db as i16 + 12) * 10).to_be_bytes();
    let mut out = vec![report(0x11, PREAMP, &preamp), report(0x12, COUNT, &[BANDS as u8])];
    for (n, b) in curve.bands.iter().enumerate() {
        out.push(report(0x13 + n as u8, BAND, &[&[n as u8][..], &registers(b)?].concat()));
    }
    Some(out)
}

fn store_report() -> Vec<u8> {
    report(0x22, STORE, &[USER1])
}

/// Whether `reply` repeats write `sent`, with the DAC's own counter and checksum.
fn repeats(sent: &[u8], reply: &[u8]) -> bool {
    let end = 7 + sent[6] as usize;
    reply.len() == 64 && reply[..3] == sent[..3] && reply[5..end] == sent[5..end] && reply[end] == crc8(&reply[1..end]) && reply[end + 1] == 0xee
}

/// Whether `reply` is the short one every captured store got.
fn stored(reply: &[u8]) -> bool {
    reply.len() == 64 && reply[..3] == [7, 0, 0xee]
}

/// Has the DAC play `curve`, stopping at the first report it doesn't repeat.
pub fn write(link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    for r in writes(curve).ok_or("the KA15 can't hold this curve")? {
        let reply = link.ask(&r)?;
        if !repeats(&r, &reply) {
            return Err(format!("report {:#04x} was not repeated", r[4]));
        }
    }
    Ok(())
}

/// Has the DAC store what it plays.
pub fn store(link: &mut dyn Link) -> Result<(), String> {
    let reply = link.ask(&store_report())?;
    stored(&reply).then_some(()).ok_or_else(|| "the store was not acknowledged".into())
}

#[cfg(test)]
#[path = "../examples/ka15/dac.rs"]
mod dac;

#[cfg(test)]
mod tests {
    use super::dac::Ka15;
    use super::*;
    use crate::captured::{hex, Replies};
    use crate::devices::device;

    /// Contour's four saves to USER1: the curve it was given, then its reports, each with the DAC's reply.
    fn saves() -> Vec<(Curve, Vec<Vec<u8>>)> {
        let case = |case: &str| {
            let mut lines = case.lines().skip(1);
            let given: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
            let band = |b: &serde_json::Value| {
                let value = |k: &str| b[k].as_f64().unwrap() as f32;
                let kind = match b["type"].as_str().unwrap() {
                    "PK" | "PEAK" => BandKind::Peaking,
                    "LS" => BandKind::LowShelf,
                    "HS" => BandKind::HighShelf,
                    other => panic!("{other}"),
                };
                Band { kind, freq_hz: value("freq"), gain_db: value("gain"), q: value("q") }
            };
            let curve = Curve { bands: given["bands"].as_array().unwrap().iter().map(band).collect(), preamp_db: given["preamp"].as_f64().unwrap() as f32 };
            (curve, lines.map(hex).collect())
        };
        include_str!("../captures/ka15-saves.txt").split("# ").skip(1).map(case).collect()
    }

    fn same(a: &Curve, b: &Curve) -> bool {
        format!("{a:?}") == format!("{b:?}")
    }

    #[test]
    fn each_save_sends_the_very_reports_that_worked() {
        let saves = saves();
        assert_eq!(saves.len(), 4);
        for (given, log) in saves {
            let curve = rounded(given).unwrap();
            let (sent, replies): (Vec<_>, Vec<_>) = log.chunks(2).map(|c| (c[0].clone(), c[1].clone())).unzip();
            let mut link = Replies::new(replies.clone());
            write(&mut link, &curve).unwrap();
            store(&mut link).unwrap();
            assert_eq!(link.asked, sent);
            // A damaged reply to any of them ends it there.
            for n in 0..sent.len() {
                let mut damaged = replies.clone();
                damaged[n][if n + 1 == sent.len() { 2 } else { 7 }] ^= 1;
                let mut link = Replies::new(damaged);
                let done = write(&mut link, &curve).and_then(|()| store(&mut link));
                assert!(done.is_err() && link.asked.len() == n + 1, "{n}");
            }
        }
    }

    #[test]
    fn a_curve_saved_reads_back_as_it_was_rounded() {
        let ka15 = device("ka15").unwrap();
        for (given, _) in saves() {
            let mut dac = Ka15::captured();
            let curve = rounded(given).unwrap();
            write(&mut dac, &curve).unwrap();
            assert!(same(&ka15.read(&mut dac).unwrap().curve, &curve));
            assert_ne!(dac.stored(dac.slot()), Some(dac.plays()), "only played so far");
            store(&mut dac).unwrap();
            assert_eq!(dac.stored(USER1), Some(dac.plays()));
            dac.press(8);
            assert_eq!(ka15.read(&mut dac).unwrap().slot, Some(8), "its button is seen");
        }
    }

    #[test]
    fn every_corner_of_the_limits_can_be_held() {
        let l = saving().limits;
        let corners = [
            (BandKind::Peaking, l.freq_hz.min, l.gain_db.min, l.q.min),
            (BandKind::Peaking, l.freq_hz.max, l.gain_db.max, l.q.max),
            (BandKind::LowShelf, l.freq_hz.min, l.gain_db.max, l.shelf_q.max),
            (BandKind::HighShelf, l.freq_hz.max, l.gain_db.min, l.shelf_q.min),
        ];
        for preamp_db in [l.preamp_db.min, l.preamp_db.max] {
            let bands = corners.map(|(kind, freq_hz, gain_db, q)| Band { kind, freq_hz, gain_db, q }).to_vec();
            let curve = rounded(Curve { bands, preamp_db }).expect("within the limits");
            assert_eq!(curve.bands.len(), 10);
            assert!(same(&rounded(curve.clone()).unwrap(), &curve), "rounding again changes nothing");
        }
    }

    #[test]
    fn nothing_out_of_reach_or_inexact_is_ever_sent() {
        let good = rounded(saves().remove(0).0).unwrap();
        let bad = |change: &dyn Fn(&mut Curve)| {
            let mut c = good.clone();
            change(&mut c);
            let mut dac = Ka15::captured();
            assert!(write(&mut dac, &c).is_err());
            assert_eq!(dac.asked(), 0);
        };
        for gain in [f32::NAN, -12.1, 12.1, 0.01] {
            bad(&|c| c.bands[0].gain_db = gain);
        }
        // A fraction of a decibel of pre-amp resets the DAC.
        bad(&|c| c.preamp_db = -3.5);
        bad(&|c| c.preamp_db = 1.);
        bad(&|c| c.bands[0].kind = BandKind::LowPass);
        bad(&|c| c.bands[0].q = 11.);
        bad(&|c| c.bands[0].freq_hz = 100.5);
        bad(&|c| c.bands.truncate(9));
        assert_eq!(rounded(Curve { preamp_db: -4.5, ..good.clone() }).unwrap().preamp_db, -5.);
        assert!(rounded(Curve { bands: vec![good.bands[0]; 11], ..good }).is_none());
    }
}
