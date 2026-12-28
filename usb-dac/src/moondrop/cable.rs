//! DUSK-SP and MAY (first-generation FreeDSP).

use super::*;
use crate::walkplay::normalized;

type Report = [u8; 62];
const RATES: [f64; 5] = [44100., 48000., 96000., 192000., 384000.];

pub(super) const fn filter(d: &Device) -> UsbFilter {
    UsbFilter::new(d.vendor, d.product, d.interface, &["01 00 0d 00 5a 01 00 23 2d b3 5a", "01 00 0d 00 dd 01 00 23 2d b3"]).saved(
        &[
            "01 00 0d 00 5a 00 00 23 2d b3 5a 00 00 00 00 00 00 00",
            "01 00 0d 00 dc 00 00 23 2d b3 00",
            "01 00 0d 00 dc 00 00 23 2d b3 04",
            "01 00 0d 00 dc 00 00 23 2d b3 05",
            "01 00 0d 00 dc 00 00 23 2d b3 06",
            "01 00 0d 00 dc 00 00 23 2d b3 07",
            "01 00 0d 00 dc 00 00 23 2d b3 08",
        ],
        &["01 00 0d 00 dc 00 00 23 2d b3 ff 00 00 00"],
    )
}

fn report(cmd: u8, read: bool, words: &[i32]) -> Report {
    let mut r = [0; 62];
    r[..10].copy_from_slice(&[1, 0, 0x0d, 0, cmd, read as u8, 0, 0x23, 0x2d, 0xb3]);
    for (bytes, word) in r[10..].chunks_exact_mut(4).zip(words) {
        bytes.copy_from_slice(&word.to_le_bytes());
    }
    r
}

fn word(r: &Report, at: usize) -> i32 {
    i32::from_le_bytes(r[at..at + 4].try_into().unwrap())
}

fn ask(link: &mut dyn Link, request: &Report) -> Result<Report, String> {
    link.send(request)?;
    for _ in 0..16 {
        link.wait(12)?;
        let r: Report = link.get_report(false, 1, 62)?.try_into().map_err(|_| "incomplete cable reply")?;
        // Only reads carry a correlated answer. A write acknowledges with a
        // complete input report and is checked by the next independent read.
        let matches = match (request[4], request[5]) {
            (_, 0) => true,
            (0xdd, _) => r[4] == 0xdd && r[5] & 0x80 != 0 && word(&r, 14) == word(request, 10),
            _ => r[4] == 0x5a && r[5] == 0x81,
        };
        if r[0] == 1 && matches {
            return Ok(r);
        }
    }
    Err("no matching cable reply".into())
}

pub(super) fn preset(link: &mut dyn Link) -> Result<u8, String> {
    let r = ask(link, &report(0x5a, true, &[0x5a]))?;
    match word(&r, 14) {
        n @ 0..=5 => Ok(n as u8),
        _ => Err("unknown cable preset".into()),
    }
}

fn custom(link: &mut dyn Link) -> Result<Active, String> {
    let mut bands = Vec::new();
    for index in 1..=9 {
        let r = ask(link, &report(0xdd, true, &[index]))?;
        let kind = match word(&r, 26) {
            0 => BandKind::Peaking,
            1 => BandKind::LowShelfSlope,
            2 => BandKind::HighShelfSlope,
            _ => return Err("unknown cable filter".into()),
        };
        let freq = word(&r, 18);
        let q = word(&r, 22);
        let gain = (word(&r, 30) << 8) >> 8; // signed 24-bit, whole dB
        if !(20..=20000).contains(&freq) || !(51..=2560).contains(&q) || !(-12..=12).contains(&gain) {
            return Err("invalid cable band".into());
        }
        bands.push(Band { kind, freq_hz: freq as f32, gain_db: gain as f32, q: q as f32 / 256. });
    }
    Ok(Active { curve: Curve { bands, preamp_db: 0. }, slot: Some(0) })
}

/// All cable band reads return Custom, regardless of the active preset.
pub fn read_custom(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    if !matches!(d.product, DUSK | MAY) {
        return Err("no Custom bank".into());
    }
    preset(link)?;
    custom(link)
}

pub(super) fn read(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    let index = preset(link)?;
    if index == 0 {
        return custom(link);
    }
    // Only the DUSK publishes the filters its stock presets play.
    let peaks: &[(f32, f32, f32)] = match (d.product, index) {
        (DUSK, 1) => &[(1400., -3., 0.8), (5400., -3., 2.), (14000., -5., 2.)],
        (DUSK, 2) => &[(250., -3., 0.4), (1500., -6., 0.6), (5400., -3., 2.), (14000., -5., 2.)],
        (DUSK, 3) => &[(80., -2., 0.2), (400., -3., 0.4), (1600., -4., 1.2), (14000., -10., 2.)],
        (DUSK, 4) => {
            &[(140., 1., 0.4), (200., -1., 3.), (300., -6., 0.4), (1500., -7., 0.6), (5400., -3., 2.5), (8000., -5., 0.4), (14000., -7., 2.)]
        }
        (DUSK, 5) => &[(65., -7., 0.7), (1500., -5., 0.4), (2900., 3., 2.5), (6000., -2., 3.), (14000., -10., 2.)],
        _ => &[],
    };
    let bands = peaks.iter().map(|&(freq_hz, gain_db, q)| Band { kind: BandKind::Peaking, freq_hz, gain_db, q }).collect();
    Ok(Active { curve: Curve { bands, preamp_db: 0. }, slot: Some(index) })
}

fn frames(curve: &Curve) -> Option<Vec<Report>> {
    if curve.bands.len() != 9 || curve.preamp_db != 0. {
        return None;
    }
    let mut labels = Vec::new();
    let mut sets = Vec::new();
    for (i, b) in curve.bands.iter().enumerate() {
        let index = i as i32 + 1;
        let (kind, code) = match b.kind {
            BandKind::Peaking => (0, 2),
            BandKind::LowShelfSlope => (1, 1),
            BandKind::HighShelfSlope => (2, 3),
            _ => return None,
        };
        let raw_q = b.q * 256.;
        if !(20.0..=20000.).contains(&b.freq_hz)
            || !(-12.0..=12.).contains(&b.gain_db)
            || !(51.0..=2560.).contains(&raw_q)
            || [b.freq_hz, b.gain_db, raw_q].iter().any(|x| x.fract() != 0.)
        {
            return None;
        }
        labels.push(report(0xdc, false, &[0, index, b.freq_hz as i32, raw_q as i32, kind, b.gain_db as i32 & 0xffffff]));
        for (rate_code, rate) in RATES.iter().enumerate() {
            let mut words = [rate_code as i32 + 4, index, 3, 0, 0, 0, 0, 0];
            let coeffs = normalized(b.freq_hz as f64, b.gain_db as f64, (b.q as f64).max(0.2), code, *rate, false)?;
            for (dst, coef) in words[3..].iter_mut().zip(coeffs) {
                let raw = (coef * 4194304.).round();
                if raw.abs() >= i32::MAX as f64 {
                    return None;
                }
                *dst = raw as i32;
            }
            sets.push(report(0xdc, false, &words));
        }
    }
    labels.extend(sets);
    Some(labels)
}

pub(super) fn rounded(d: &Device, mut curve: Curve) -> Option<Curve> {
    if curve.bands.len() > 9 {
        return None;
    }
    for b in &mut curve.bands {
        b.freq_hz = b.freq_hz.round();
        b.gain_db = b.gain_db.round();
        as_slope(b);
        b.q = (b.q * 256.).round() / 256.;
    }
    while curve.bands.len() < 9 {
        let n = curve.bands.len();
        let kind = if d.product == DUSK { BandKind::Peaking } else { BandKind::LowShelfSlope };
        let freq_hz = if n == 0 && d.product == DUSK { 300. } else { ((n + 1) * 500) as f32 };
        curve.bands.push(Band { kind, freq_hz, gain_db: 0., q: 1. });
    }
    frames(&curve)?;
    Some(curve)
}

/// A RAM selection lasts until the next reset. Never repeat a flash write to reselect Custom.
pub fn select_custom(d: &Device, link: &mut dyn Link) -> Result<(), String> {
    select(d, link, 0)
}

pub(super) fn select(d: &Device, link: &mut dyn Link, index: u8) -> Result<(), String> {
    if !matches!((d.product, index), (DUSK, 0..=5) | (MAY, 0)) {
        return Err("unknown cable preset".into());
    }
    ask(link, &report(0x5a, false, &[0x5a, index as i32]))?;
    link.wait(12)?;
    if preset(link)? != index {
        return Err("the cable did not switch presets".into());
    }
    Ok(())
}

pub(super) fn write(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let plan = frames(curve).ok_or("unrepresentable Custom EQ")?;
    if link.target() != Some(0) || (!link.explicit() && preset(link)? != 0) {
        return Err("the cable is on another preset".into());
    }
    select_custom(d, link)?;
    for r in plan {
        ask(link, &r)?;
        link.wait(d.gap_ms)?;
    }
    Ok(())
}

pub(super) fn store(link: &mut dyn Link) -> Result<(), String> {
    if preset(link)? != 0 {
        return Err("the cable left Custom".into());
    }
    ask(link, &report(0xdc, false, &[0xff]))?;
    Ok(())
}
