//! Fosi DS3. Output reports put a command in the DAC's mailbox. Replies are feature
//! reports, sometimes still holding the previous answer. Adapted from Contour's
//! FosiCodec, FosiSuspendSession and FosiPlay (see NOTICE).

use crate::{devices::Device, Active, Link};
use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve, Saving, Span};
use nori_plugin_sdk::UsbFilter;
use std::f64::consts::PI;

pub mod settings;

type Report = [u8; 64];
const READS: &[&str] = &["01 77 a6", "01 77 91", "01 77 9e", "01 77 8b", "01 77 8e", "01 77 9c", "01 77 81", "01 77 9f"];
// Constrain all writes, including the slot name and preamp, to the three user slots.
const WRITES: &[&str] = &[
    "01 77 8d 07",
    "01 77 8d 08",
    "01 77 8d 09",
    "01 77 8c 07",
    "01 77 8c 08",
    "01 77 8c 09",
    "01 77 92 07",
    "01 77 92 08",
    "01 77 92 09",
    "01 77 9d 01",
];

pub const fn filter(d: &Device) -> UsbFilter {
    UsbFilter::new(d.vendor, d.product, d.interface, READS).saved(WRITES, &[])
}

pub fn slot(_: &Device, slot: u8) -> String {
    ["Jazz", "Pop", "Rock", "Classic", "R&B", "3A Game", "FPS", "Custom1", "Custom2", "Custom3"]
        .get(slot as usize)
        .map_or_else(|| slot.to_string(), |s| s.to_string())
}

pub fn destination(_: &Device, choice: u8) -> Option<u8> {
    (1..=3).contains(&choice).then(|| choice + 6)
}

pub fn saving(d: &Device, slot: Option<u8>) -> Option<Saving> {
    if !matches!(slot, Some(7..=9)) {
        return None;
    }
    let mut limits = d.limits();
    limits.bands = d.bands;
    // The device imposes a fixed shelf Q. Show that substitution in the preview.
    limits.shelf_q = Span { min: 0.699, max: 0.721 };
    limits.preamp_db = Span { min: -30., max: 0. };
    Some(Saving { limits, settle_ms: d.settle_ms, restarts: false })
}

fn report(cmd: u8, slot: u8, index: u8) -> Report {
    let mut r = [0; 64];
    r[..5].copy_from_slice(&[1, 0x77, cmd, slot, index]);
    r
}

fn exchange(link: &mut dyn Link, request: &Report, echo_len: usize) -> Result<Option<Report>, String> {
    link.send(request)?;
    for _ in 0..10 {
        link.wait(20)?;
        let reply = link.get_report(true, 1, 64)?;
        if reply.len() == 64 && reply[..echo_len] == request[..echo_len] {
            return Ok(Some(reply.try_into().unwrap()));
        }
    }
    Ok(None)
}

fn ask(link: &mut dyn Link, cmd: u8, slot: u8, index: u8) -> Result<Report, String> {
    let len = match cmd {
        0x8e => 5,
        0x8b if slot != 0xff => 4,
        0x97 | 0x98 => 4,
        _ => 3,
    };
    for attempt in 0..6 {
        if attempt != 0 {
            link.wait(40)?;
        }
        if let Some(r) = exchange(link, &report(cmd, slot, index), len)? {
            return Ok(r);
        }
    }
    Err(format!("the DAC did not answer command {cmd:#x}"))
}

// Only read requests may be repeated. A write can be silent, so verify it
// independently by reading the affected registers.
fn tell(link: &mut dyn Link, r: &Report, echo_len: usize, delay: u32) -> Result<(), String> {
    let answer = exchange(link, r, echo_len)?;
    if r[2] == 0x92 && answer.is_some_and(|a| a[3] != 0) {
        return Err("the DAC rejected the slot".into());
    }
    link.wait(delay)
}

fn active(link: &mut dyn Link) -> Result<Report, String> {
    // The active-slot query doesn't echo FF and can return a stale slot read.
    ask(link, 0x8b, 0xff, 0)?;
    let info = ask(link, 0x8b, 0xff, 0)?;
    if info[3] > 9 {
        return Err("unknown active slot".into());
    }
    Ok(info)
}

fn word(r: &Report, at: usize) -> i32 {
    i32::from_le_bytes(r[at..at + 4].try_into().unwrap())
}

struct State {
    info: Report,
    count: u8,
    rate: f64,
    enabled: bool,
    writable: bool,
}

fn firmware(link: &mut dyn Link) -> Result<[u8; 3], String> {
    let firmware = ask(link, 0xa6, 0, 0)?;
    let version = [firmware[3], firmware[4], firmware[5]].map(|b| {
        let (hi, lo) = (b >> 4, b & 15);
        if hi <= 9 && lo <= 9 {
            hi * 10 + lo
        } else {
            b
        }
    });
    Ok(version)
}

fn state(d: &Device, link: &mut dyn Link, target: Option<u8>) -> Result<State, String> {
    let version = firmware(link)?;
    let layout = ask(link, 0x91, 0, 0)?;
    if layout[3..5] != [10, 7] {
        return Err("unexpected slot layout".into());
    }
    let enabled = match ask(link, 0x9e, 0, 0)?[3] {
        0 => false,
        1 => true,
        _ => return Err("invalid EQ switch".into()),
    };
    let current = active(link)?;
    let info = match target {
        Some(s @ 7..=9) if s != current[3] => ask(link, 0x8b, s, 0)?,
        Some(s) if s != current[3] => return Err("invalid destination".into()),
        _ => current,
    };
    let usb = ask(link, 0x9c, 0, 0)?[3];
    let upsampling = ask(link, 0x81, 0, 0)?[3];
    let rate = word(&ask(link, 0x9f, 0, 0)?, 3);
    let count = if info[3] >= 7 && version >= [1, 4, 15] { d.bands } else { 8 };
    let writable = info[3] >= 7 && version >= [1, 4, 15] && usb == u8::from(d.bands == 8) && upsampling == 0;
    Ok(State { info, count, enabled, writable, rate: if (8000..=768000).contains(&rate) { rate as f64 } else { 48000. } })
}

fn corner(hz: f64, factor: f64, rate: f64) -> f64 {
    ((PI * hz / rate).tan() * factor).atan() * rate / PI
}

fn octave_scale(hz: f64, rate: f64) -> f64 {
    let w = 2. * PI * hz / rate;
    2. * w.sin() / (std::f64::consts::LN_2 * w)
}

fn three_decimals(x: f64) -> f32 {
    ((x * 1000.).round() / 1000.) as f32
}

fn decode(r: &Report, rate: f64) -> Result<Option<Band>, String> {
    use BandKind::*;
    let kind = match r[5] {
        0 => return Ok(None),
        1 => AllPass,
        2 | 8 => Peaking,
        3 => LowPass,
        4 => HighPass,
        5 => BandPass,
        6 | 7 => Notch,
        9 => LowShelf,
        10 => HighShelf,
        _ => return Err("unknown filter".into()),
    };
    let [mut freq, mut q, width, mut gain] = [6, 10, 14, 18].map(|i| f32::from_bits(word(r, i) as u32) as f64);
    if ![freq, q, width, gain].iter().all(|v| v.is_finite()) || freq <= 0. || q <= 0. || freq >= rate / 2. {
        return Err("invalid band".into());
    }
    let level = 10_f64.powf(gain.abs() / 40.);
    match kind {
        Peaking => q /= level,
        LowShelf | HighShelf => {
            freq = corner(freq, if kind == LowShelf { level.sqrt() } else { 1. / level.sqrt() }, rate);
            q = 0.71;
        }
        _ => {
            gain = 0.;
            if matches!(r[5], 5 | 6) {
                q = 0.5 / (width / octave_scale(freq, rate)).sinh();
            }
        }
    }
    let band = Band { kind, freq_hz: three_decimals(freq), q: three_decimals(q), gain_db: three_decimals(gain) };
    if ![band.freq_hz, band.q, band.gain_db].iter().all(|v| v.is_finite()) || band.q <= 0. || band.freq_hz <= 0. {
        return Err("invalid filter response".into());
    }
    Ok(Some(band))
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    read_slot(d, link, None)
}

pub fn read_target(d: &Device, link: &mut dyn Link, slot: u8) -> Result<Active, String> {
    if !(7..=9).contains(&slot) {
        return Err("invalid user slot".into());
    }
    read_slot(d, link, Some(slot))
}

fn read_slot(d: &Device, link: &mut dyn Link, target: Option<u8>) -> Result<Active, String> {
    let before = state(d, link, target)?;
    let slot = before.info[3];
    let mut bands = Vec::new();
    for index in 0..before.count {
        if let Some(band) = decode(&ask(link, 0x8e, slot, index)?, before.rate)? {
            bands.push(band);
        }
    }
    let mut preamp_db = word(&before.info, 4) as f32;
    let after = if target.is_some() { ask(link, 0x8b, slot, 0)? } else { active(link)? };
    if after[3..24] != before.info[3..24] || !(-50.0..=0.).contains(&preamp_db) {
        return Err("the active slot changed or gave invalid data".into());
    }
    if !before.writable {
        link.read_only();
    }
    if !before.enabled && target.is_none() {
        bands.clear();
        preamp_db = 0.;
    }
    Ok(Active { curve: Curve { bands, preamp_db }, slot: Some(slot) })
}

const FLAT: [f32; 32] = [
    20., 25., 31.5, 40., 50., 63., 80., 100., 125., 160., 200., 250., 315., 400., 500., 630., 800., 1000., 1250., 1600., 2000., 2500., 3150., 4000.,
    5000., 6300., 8000., 10000., 12500., 16000., 20000., 20000.,
];

/// Convert the audible parameters to the register values the DAC needs for the current PCM rate.
fn band_frame(slot: u8, index: u8, band: Option<&Band>, rate: f64) -> Option<Report> {
    use BandKind::*;
    let mut r = report(0x8d, slot, index);
    let values = if let Some(b) = band {
        let (mut hz, mut q, gain) = (b.freq_hz as f64, b.q as f64, b.gain_db as f64);
        let mut width = 1.;
        if !(20.0..=20000.).contains(&hz) || !(0.1..=20.).contains(&q) || !(-30.0..=30.).contains(&gain) || hz >= rate / 2. {
            return None;
        }
        let level = 10_f64.powf(gain.abs() / 40.);
        r[5] = match b.kind {
            Peaking => {
                q *= level;
                2
            }
            LowShelf | HighShelf => {
                let low = b.kind == LowShelf;
                hz = corner(hz, if low { 1. / level.sqrt() } else { level.sqrt() }, rate);
                q = 0.7071;
                if low {
                    9
                } else {
                    10
                }
            }
            BandPass => {
                width = octave_scale(hz, rate) * (0.5 / q).asinh();
                if !(0.001..=7.).contains(&width) {
                    return None;
                }
                5
            }
            AllPass => 1,
            LowPass => 3,
            HighPass => 4,
            Notch => 7,
            _ => return None,
        };
        if !(19.98..=20020.).contains(&hz) || q > 20.02 {
            return None;
        }
        [hz.clamp(20., 20000.) as f32, q.min(20.) as f32, width as f32, gain as f32]
    } else {
        [*FLAT.get(index as usize)?, 0.707, 1., 0.]
    };
    for (bytes, value) in r[6..22].chunks_exact_mut(4).zip(values) {
        bytes.copy_from_slice(&value.to_le_bytes());
    }
    Some(r)
}

pub fn rounded(d: &Device, mut curve: Curve) -> Option<Curve> {
    if curve.bands.len() > d.bands as usize || !(-30.0..=0.).contains(&curve.preamp_db) {
        return None;
    }
    curve.preamp_db = curve.preamp_db.floor();
    for b in &mut curve.bands {
        if ![b.q, b.freq_hz, b.gain_db].iter().all(|v| v.is_finite()) {
            return None;
        }
        if !matches!(b.kind, BandKind::Peaking | BandKind::LowShelf | BandKind::HighShelf) {
            b.gain_db = 0.;
        }
        b.q = three_decimals(b.q as f64);
        b.freq_hz = three_decimals(b.freq_hz as f64);
        b.gain_db = three_decimals(b.gain_db as f64);
        if crate::shelf(b.kind) {
            if !(0.699..=0.721).contains(&b.q) {
                return None;
            }
            b.q = 0.71;
        }
        band_frame(7, 0, Some(b), 48000.)?;
    }
    curve.bands.sort_by(|a, b| a.freq_hz.total_cmp(&b.freq_hz));
    Some(curve)
}

pub fn write(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let target = link.target();
    let selected = target.filter(|_| link.explicit());
    let before = state(d, link, selected)?;
    let slot = before.info[3];
    if !before.writable || link.target() != Some(slot) {
        return Err("the active slot cannot be written".into());
    }
    if !(-30.0..=0.).contains(&curve.preamp_db) || curve.preamp_db.fract() != 0. || curve.bands.len() > before.count as usize {
        return Err("invalid preamp or band count".into());
    }
    // Validate the entire plan before the first auto-committing report.
    let frames = (0..before.count)
        .map(|i| {
            let b = curve.bands.get(i as usize);
            let frame = band_frame(slot, i, b, before.rate)?;
            if let Some(b) = b {
                let plays = decode(&frame, before.rate).ok()??;
                if (plays.q, plays.gain_db, plays.freq_hz) != (b.q, b.gain_db, b.freq_hz) {
                    return None;
                }
            }
            Some(frame)
        })
        .collect::<Option<Vec<_>>>()
        .ok_or("the DAC cannot hold these bands at this sample rate")?;
    for frame in frames {
        tell(link, &frame, 5, d.gap_ms)?;
        let back = ask(link, 0x8e, slot, frame[4])?;
        if back[3..22] != frame[3..22] {
            return Err(format!("band {} differs", frame[4]));
        }
        link.wait(d.gap_ms)?;
    }
    let mut gain = report(0x8c, slot, 0);
    gain[4..8].copy_from_slice(&(curve.preamp_db as i32).to_le_bytes());
    gain[8..24].copy_from_slice(&before.info[8..24]); // Preserve the slot's original name bytes.
    tell(link, &gain, 4, 20)?;
    if ask(link, 0x8b, slot, 0)?[3..24] != gain[3..24] {
        return Err("slot name or gain differs".into());
    }
    tell(link, &report(0x92, slot, 0), 3, 50)?;
    if active(link)?[3] != slot {
        return Err("active slot differs".into());
    }
    if ask(link, 0x9e, 0, 0)?[3] == 0 {
        tell(link, &report(0x9d, 1, 0), 3, 50)?;
        if ask(link, 0x9e, 0, 0)?[3] != 1 {
            return Err("EQ stayed off".into());
        }
    }
    Ok(())
}

pub fn store(_: &Device, _: &mut dyn Link, _: &Curve) -> Result<(), String> {
    // Each DS3 write persists immediately.
    Ok(())
}

#[cfg(test)]
mod tests;
