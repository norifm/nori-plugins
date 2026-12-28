//! Dawn Pro 2 and FreeDSP Mini. They share band registers but the Mini
//! must never receive the Dawn's slot or global gain commands.

use super::*;
use crate::walkplay::q30;
use std::f32::consts::SQRT_2;

type Report = [u8; 64];
const DAWN_HZ: [f32; 8] = [20., 60., 200., 600., 1400., 5400., 14000., 20000.];
const MINI_HZ: [f32; 8] = [31., 62., 125., 200., 500., 1000., 3000., 10000.];

pub(super) const fn filter(d: &Device) -> UsbFilter {
    if d.product == MINI {
        UsbFilter::new(d.vendor, d.product, d.interface, &["4b 80 09 03 00", "4b 80 23 00"])
            .saved(&["4b 01 09 21 00", "4b 01 0a 04 00 00 ff ff", "4b 01 23 02"], &["4b 01 01 00", "4b 01 04 00"])
    } else {
        UsbFilter::new(d.vendor, d.product, d.interface, &["4b 80 09 18 00", "4b 80 0f 00", "4b 80 03 00", "4b 80 23 00"])
            .saved(&["4b 01 0f 01 07", "4b 01 09 21 00", "4b 01 0a 04 00 00 ff ff", "4b 01 23 02", "4b 01 03 02"], &["4b 01 01 00"])
    }
}

fn report(cmd: &[u8]) -> Report {
    let mut r = [0; 64];
    r[0] = 0x4b;
    r[1..=cmd.len()].copy_from_slice(cmd);
    r
}

fn ask(link: &mut dyn Link, req: Report) -> Result<Report, String> {
    for attempt in 0..2 {
        if attempt != 0 {
            link.wait(50)?;
        }
        link.send(&req)?;
        for _ in 0..8 {
            let Ok(reply) = link.receive(200) else { break };
            if reply.len() == 64 && reply[..3] == req[..3] && (req[2] != 9 || reply[5] == req[5]) {
                return Ok(reply.try_into().unwrap());
            }
        }
    }
    Err(format!("no matching answer to command {:#x}", req[2]))
}

fn q8(r: &Report, offset: usize) -> f32 {
    i16::from_le_bytes([r[offset], r[offset + 1]]) as f32 / 256.
}

pub(super) fn bank(link: &mut dyn Link) -> Result<u8, String> {
    let r = ask(link, report(&[0x80, 0x0f, 0]))?;
    if r[3] != 0 {
        return Err("invalid EQ index".into());
    }
    Ok(r[4])
}

pub(super) fn preamp(link: &mut dyn Link) -> Result<f32, String> {
    let value = q8(&ask(link, report(&[0x80, 0x23, 0]))?, 4);
    if value > 0. {
        return Err("invalid pre-gain".into());
    }
    Ok(value)
}

fn band(link: &mut dyn Link, mini: bool, index: u8) -> Result<Report, String> {
    let r = ask(link, report(&[0x80, 9, if mini { 3 } else { 24 }, 0, index, 0]))?;
    if !mini && r[3..8] != [24, 0, index, 0, 0] {
        return Err("invalid band header".into());
    }
    Ok(r)
}

fn decode(mini: bool, r: &Report) -> Result<Option<Band>, String> {
    use BandKind::*;
    let kind = match r[34] {
        0 => return Ok(None),
        1 if mini => LowShelfSlope,
        1 => LowShelf,
        2 => Peaking,
        3 if mini => HighShelfSlope,
        3 => HighShelf,
        4 if !mini => LowPass,
        5 if !mini => HighPass,
        _ => return Err("unknown Moondrop filter".into()),
    };
    let freq_hz = u16::from_le_bytes([r[28], r[29]]) as f32;
    let q = q8(r, 30) / scale(kind);
    let gain_db = q8(r, 32);
    if !(11.0..=23999.).contains(&freq_hz) || q <= 0. {
        return Err("invalid Moondrop band".into());
    }
    Ok(Some(Band { kind, freq_hz, q, gain_db }))
}

fn matches_frame(mini: bool, reply: &Report, expected: &Report) -> bool {
    // The Dawn accepts writes tagged 7 into bank 9 and reads them as 9.
    // The slot itself is checked across all reads independently.
    let end = if mini { 37 } else { 35 };
    reply[8..end] == expected[8..end]
}

pub(super) fn read(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    let mini = d.product == MINI;
    let mut slot = if mini { None } else { Some(bank(link)?) };
    let mut bands = Vec::new();
    for index in 0..8 {
        let r = band(link, mini, index)?;
        if *slot.get_or_insert(r[36]) != r[36] {
            return Err("the active bank changed during the read".into());
        }
        if let Some(expected) = link.expected() {
            let sent = expected.bands.get(index as usize).and_then(|b| frame(mini, index, b));
            if !sent.is_some_and(|sent| matches_frame(mini, &r, &sent)) {
                return Err(format!("coefficient or register mismatch for band {index}"));
            }
        }
        if let Some(b) = decode(mini, &r)? {
            bands.push(b);
        }
    }
    // A Mini can report its own voicings with empty registers. Only a
    // complete Custom EQ read can authorize overwriting this bank.
    if mini && bands.len() != 8 {
        link.read_only();
    }
    let preamp_db = preamp(link)?;
    if !mini && Some(bank(link)?) != slot {
        return Err("the active bank changed during the read".into());
    }
    Ok(Active { curve: Curve { bands, preamp_db }, slot })
}

fn scale(kind: BandKind) -> f32 {
    if matches!(kind, BandKind::LowShelf | BandKind::HighShelf) {
        SQRT_2
    } else {
        1.
    }
}

fn frame(mini: bool, index: u8, b: &Band) -> Option<Report> {
    use BandKind::*;
    let code = match b.kind {
        LowShelf if !mini => 1,
        LowShelfSlope if mini => 1,
        Peaking => 2,
        HighShelf if !mini => 3,
        HighShelfSlope if mini => 3,
        LowPass if !mini && b.gain_db == 0. => 4,
        HighPass if !mini && b.gain_db == 0. => 5,
        _ => return None,
    };
    if !(20.0..=20000.).contains(&b.freq_hz)
        || b.freq_hz.fract() != 0.
        || !((if mini { -12. } else { -18. })..=12.).contains(&b.gain_db)
        || (b.gain_db * 256.).fract() != 0.
    {
        return None;
    }
    let raw = (b.q * scale(b.kind) * 256.).round();
    if !(26.0..=2560.).contains(&raw) || raw / 256. / scale(b.kind) != b.q {
        return None;
    }
    // Only the Dawn plays its registers directly and permits overflowing
    // auxiliary Q30 words. The Mini plays these coefficients as written.
    let bytes = q30(b.freq_hz as f64, b.gain_db as f64, b.q as f64, code, 96000., !mini, !mini)?;
    let mut r = report(&[1, 9, 0x21, 0, index]);
    r[8..28].copy_from_slice(&bytes);
    r[28..30].copy_from_slice(&(b.freq_hz as u16).to_le_bytes());
    r[30..32].copy_from_slice(&(raw as i16).to_le_bytes());
    r[32..34].copy_from_slice(&((b.gain_db * 256.) as i16).to_le_bytes());
    r[34] = code;
    r[36] = 7;
    Some(r)
}

pub(super) fn rounded(d: &Device, mut curve: Curve) -> Option<Curve> {
    if curve.bands.len() > 8 || !(-30.0..=0.).contains(&curve.preamp_db) {
        return None;
    }
    let mini = d.product == MINI;
    let defaults = if mini { MINI_HZ } else { DAWN_HZ };
    while curve.bands.len() < 8 {
        curve.bands.push(Band { kind: BandKind::Peaking, freq_hz: defaults[curve.bands.len()], q: 0.707, gain_db: 0. });
    }
    curve.preamp_db = (curve.preamp_db * 256.).floor() / 256.;
    for (index, b) in curve.bands.iter_mut().enumerate() {
        b.freq_hz = b.freq_hz.round();
        b.gain_db = (b.gain_db * 256. + 0.5).floor() / 256.;
        if matches!(b.kind, BandKind::LowPass | BandKind::HighPass) {
            b.gain_db = 0.;
        }
        if mini {
            as_slope(b);
        }
        let k = scale(b.kind);
        b.q = (b.q * k * 256.).round() / 256. / k;
        // A boosted high shelf that exceeds signed Q30 can be written as
        // an equivalent low cut plus the same gain added to the preamp.
        if mini && b.kind == BandKind::HighShelfSlope && b.gain_db > 0. && frame(mini, index as u8, b).is_none() {
            curve.preamp_db += b.gain_db;
            if curve.preamp_db > 0. {
                return None;
            }
            b.kind = BandKind::LowShelfSlope;
            b.gain_db = -b.gain_db;
        }
        frame(mini, index as u8, b)?;
    }
    Some(curve)
}

fn send(link: &mut dyn Link, r: &Report, delay: u32) -> Result<(), String> {
    link.send(r)?;
    link.wait(delay)
}

fn write_preamp(link: &mut dyn Link, db: f32) -> Result<(), String> {
    let [lo, hi] = ((db * 256.) as i16).to_le_bytes();
    send(link, &report(&[1, 0x23, 2, lo, hi]), 65)?;
    if preamp(link)? != db {
        return Err("pre-gain differs".into());
    }
    Ok(())
}

pub(super) fn global_gain(link: &mut dyn Link) -> Result<f32, String> {
    Ok(q8(&ask(link, report(&[0x80, 3, 0]))?, 4))
}

pub(super) fn mini_bank(link: &mut dyn Link) -> Result<u8, String> {
    Ok(band(link, true, 0)?[36])
}

/// A standalone pre-gain setting is volatile. Never issue an offset save to the Dawn.
pub(super) fn set_dawn_preamp(link: &mut dyn Link, tenths: i32) -> Result<(), String> {
    let index = bank(link)?;
    if !matches!(index, 7 | 9) || !(-300..=0).contains(&tenths) {
        return Err("select a writable bank first".into());
    }
    let bands = (0..8).map(|i| band(link, false, i)).collect::<Result<Vec<_>, _>>()?;
    preamp(link)?;
    if bands.iter().any(|b| b[36] != index) || bank(link)? != index {
        return Err("the active bank changed".into());
    }
    write_preamp(link, (tenths as f32 * 25.6 + 0.5).floor() / 256.)?;
    for (i, b) in bands.iter().enumerate() {
        if band(link, false, i as u8)?[8..37] != b[8..37] {
            return Err("the active bank or bands changed".into());
        }
    }
    if bank(link)? != index {
        return Err("the active bank changed".into());
    }
    Ok(())
}

pub(super) fn write(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let mini = d.product == MINI;
    if curve.bands.len() != 8 || !(-30.0..=0.).contains(&curve.preamp_db) || (curve.preamp_db * 256.).fract() != 0. {
        return Err("invalid Moondrop curve".into());
    }
    let frames =
        curve.bands.iter().enumerate().map(|(i, b)| frame(mini, i as u8, b)).collect::<Option<Vec<_>>>().ok_or("unrepresentable Moondrop band")?;
    let before = read(d, link)?;
    if before.slot != link.target() || saving(d, before.slot).is_none() || (mini && before.curve.bands.len() != 8) {
        return Err("the active bank cannot be written".into());
    }
    let held = before.curve.preamp_db;
    let global = if mini {
        if curve.preamp_db < held {
            write_preamp(link, curve.preamp_db)?;
        }
        None
    } else {
        let gain = ask(link, report(&[0x80, 3, 0]))?;
        if !(-18.0..=0.).contains(&q8(&gain, 4)) {
            return Err("invalid global gain".into());
        }
        send(link, &report(&[1, 0x0f, 1, 7]), 160)?;
        Some(gain)
    };
    for r in &frames {
        send(link, r, d.gap_ms)?;
    }
    send(link, &report(&[1, 0x0a, 4, 0, 0, 0xff, 0xff]), if mini { 50 } else { 60 })?;
    if let Some(gain) = global {
        write_preamp(link, curve.preamp_db)?;
        send(link, &report(&[1, 3, 2, gain[4], gain[5]]), 65)?;
        if global_gain(link)? != q8(&gain, 4) {
            return Err("global gain changed".into());
        }
    } else if curve.preamp_db > held {
        // Only release attenuation after every filter is in place.
        for r in &frames {
            let back = band(link, true, r[5])?;
            if back[36] != 7 || !matches_frame(true, &back, r) {
                return Err("the Mini did not take the bands".into());
            }
        }
        write_preamp(link, curve.preamp_db)?;
    }
    Ok(())
}

pub(super) fn store(d: &Device, link: &mut dyn Link, _: &Curve) -> Result<(), String> {
    let mini = d.product == MINI;
    let current = if mini { band(link, true, 0)?[36] } else { bank(link)? };
    if Some(current) != link.target() || saving(d, Some(current)).is_none() {
        return Err("the active bank changed before the save".into());
    }
    link.send(&report(&[1, 1, 0]))?;
    if mini {
        link.wait(200)?;
        link.send(&report(&[1, 4, 0]))?;
    }
    Ok(())
}
