//! KT Micro EQ registers. Ported from Contour's KtCodec and KtSuspendSession (see NOTICE).
//! Addresses include the report ID. Never write the digital DAC gain or clear flash.

use crate::{devices::Device, Active, Link};
use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve, Saving};
use nori_plugin_sdk::UsbFilter;

const READ: u8 = 0x52;
const WRITE: u8 = 0x57;
const SAVE: [u8; 11] = [0x4b, 0, 0, 0, 0, 0x53, 0, 0, 0, 0, 0];
const STORE: &[&str] = &["4b 00 00 00 00 53 00 00 00 00 00"];

pub const fn filter(d: &Device) -> UsbFilter {
    const READS: &[&str] = &["4b ?? 00 00 00 52 00"];
    let f = UsbFilter::new(d.vendor, d.product, d.interface, READS);
    // The PJ3 uses 0x3b for a band. On the other chips that register sets output gain.
    if d.product == 0x1132 {
        f.saved(
            &[
                "4b 34 00 00 00 57 00",
                "4b 35 00 00 00 57 00",
                "4b 36 00 00 00 57 00",
                "4b 37 00 00 00 57 00",
                "4b 38 00 00 00 57 00",
                "4b 39 00 00 00 57 00",
                "4b 3a 00 00 00 57 00",
                "4b 3b 00 00 00 57 00",
                "4b 3c 00 00 00 57 00",
                "4b 3d 00 00 00 57 00",
                "4b 3e 00 00 00 57 00",
                "4b 3f 00 00 00 57 00",
                "4b 40 00 00 00 57 00",
            ],
            STORE,
        )
    } else {
        f.saved(
            &[
                "4b 24 00 00 00 57 00",
                "4b 26 00 00 00 57 00",
                "4b 27 00 00 00 57 00",
                "4b 28 00 00 00 57 00",
                "4b 29 00 00 00 57 00",
                "4b 2a 00 00 00 57 00",
                "4b 2b 00 00 00 57 00",
                "4b 2c 00 00 00 57 00",
                "4b 2d 00 00 00 57 00",
                "4b 2e 00 00 00 57 00",
                "4b 2f 00 00 00 57 00",
            ],
            STORE,
        )
    }
}

struct Layout {
    switch: u8,
    first: u8,
    ack: u8,
    hz_per_step: f32,
}

fn layout(d: &Device) -> Layout {
    if d.product == 0x1132 {
        return Layout { switch: 0x34, first: 0x35, ack: 0x4f, hz_per_step: 1. };
    }
    // These chips design their filters at 24 kHz and execute them at the USB stream's assumed 48 kHz.
    let half = matches!(d.key, "jcally-jm12" | "kiwi-ears-ad1" | "kiwi-ears-allegro-mini");
    Layout { switch: 0x24, first: 0x26, ack: 3, hz_per_step: if half { 2. } else { 1. } }
}

fn exchange(link: &mut dyn Link, reg: u8, op: u8, value: [u8; 4]) -> Result<[u8; 4], String> {
    let mut report = [0x4b, reg, 0, 0, 0, op, 0, 0, 0, 0, 0];
    report[7..].copy_from_slice(&value);
    let response = link.ask(&report)?;
    if response.len() < 11 || response[..7] != report[..7] {
        return Err(format!("invalid KT response to {op:02x} at {reg:02x}"));
    }
    Ok(response[7..11].try_into().unwrap())
}

fn register(link: &mut dyn Link, reg: u8) -> Result<[u8; 4], String> {
    exchange(link, reg, READ, if reg == 0x24 { [3, 0, 0, 0] } else { [0; 4] })
}

struct Snapshot {
    control: [u8; 4],
    bands: Vec<Band>,
    writable: bool,
}

fn snapshot(d: &Device, link: &mut dyn Link) -> Result<Snapshot, String> {
    let map = layout(d);
    let control = register(link, map.switch)?;
    if control[0] > 3 {
        return Err("unknown KT EQ switch".into());
    }
    let mut bands = Vec::new();
    for index in 0..d.bands {
        let reg = map.first + 2 * index;
        let [g1, g2, f1, f2] = register(link, reg)?;
        let [q1, q2, kind, _] = register(link, reg + 1)?;
        let kind = match kind {
            0 => BandKind::Peaking,
            3 => BandKind::LowShelf,
            4 => BandKind::HighShelf,
            _ => return Err("unknown KT filter".into()),
        };
        let freq = u16::from_le_bytes([f1, f2]);
        let gain = i16::from_le_bytes([g1, g2]);
        let q = u16::from_le_bytes([q1, q2]);
        // A different five-band layout shares the PJ3's PID. Its sixth frequency holds a Q.
        if !(10..=24000).contains(&freq) || !(1..=20000).contains(&q) || !(-300..=300).contains(&gain) {
            return Err("unexpected KT register layout".into());
        }
        bands.push(Band { kind, freq_hz: freq as f32 * map.hz_per_step, gain_db: gain as f32 / 10., q: q as f32 / 1000. });
    }
    let gain = register(link, 0x66)?;
    if register(link, map.switch)?[0] != control[0] {
        return Err("KT switch changed during read".into());
    }
    // Some devices do not answer the channel query. Require both possible channels to be neutral then.
    let flags = register(link, 1).ok();
    let single = flags.is_some_and(|v| v[1] & 2 != 0);
    let writable = (gain[0] == 0 && (single || gain[1] == 0)) || (map.switch == 0x34 && flags.is_some());
    Ok(Snapshot { control, bands, writable })
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    let s = snapshot(d, link)?;
    if !s.writable {
        link.read_only();
    }
    let on = s.control[0] & 1 != 0;
    // The Allegro keeps its EQ switch on a profile send. Read its stored bands
    // for verification even when playback bypasses them.
    let verify_bypassed = d.key == "kiwi-ears-allegro-mini" && link.expected().is_some();
    let bands = if on || verify_bypassed { s.bands } else { Vec::new() };
    Ok(Active { curve: Curve { bands, preamp_db: 0. }, slot: None })
}

pub fn saving(d: &Device, _: Option<u8>) -> Option<Saving> {
    (!d.read_only).then(|| Saving { limits: d.limits(), settle_ms: d.settle_ms, restarts: d.restarts })
}

pub fn rounded(d: &Device, mut curve: Curve) -> Option<Curve> {
    if curve.preamp_db != 0. || curve.bands.len() > d.bands as usize {
        return None;
    }
    let step = layout(d).hz_per_step;
    let l = d.limits();
    for b in &mut curve.bands {
        let shelf = b.kind != BandKind::Peaking;
        let q = if shelf { l.shelf_q } else { l.q };
        if !l.kinds.contains(&b.kind)
            || !(l.freq_hz.min..=l.freq_hz.max).contains(&b.freq_hz)
            || !(q.min..=q.max).contains(&b.q)
            || !(l.gain_db.min..=l.gain_db.max).contains(&b.gain_db)
            || (shelf && b.gain_db.abs() > 6.)
        {
            return None;
        }
        b.freq_hz = (b.freq_hz / step).round() * step;
        b.gain_db = (b.gain_db * 10.).floor() / 10.;
        b.q = (b.q * 1000.).round() / 1000.;
    }
    curve.bands.resize(d.bands as usize, Band { kind: BandKind::Peaking, freq_hz: 100. * step, gain_db: 0., q: 1. });
    Some(curve)
}

fn put(link: &mut dyn Link, map: &Layout, reg: u8, value: [u8; 4]) -> Result<(), String> {
    if exchange(link, reg, WRITE, value)? != [map.ack, 0, 0, 0] {
        return Err(format!("KT write refused at {reg:02x}"));
    }
    Ok(())
}

pub fn write(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let Some(exact) = rounded(d, curve.clone()) else { return Err("invalid KT curve".into()) };
    if curve.bands.len() != exact.bands.len()
        || curve.bands.iter().zip(&exact.bands).any(|(a, b)| a.freq_hz != b.freq_hz || a.gain_db != b.gain_db || a.q != b.q)
    {
        return Err("KT curve was not rounded".into());
    }
    let map = layout(d);
    let before = snapshot(d, link)?;
    if !before.writable {
        return Err("KT digital gain is not neutral".into());
    }
    if before.control[0] & 1 == 0 && d.key != "kiwi-ears-allegro-mini" {
        put(link, &map, map.switch, [before.control[0] | 1, 0, 0, 0])?;
    }
    for (n, b) in curve.bands.iter().enumerate() {
        let reg = map.first + 2 * n as u8;
        let [a, b1] = ((b.gain_db * 10.).round() as i16).to_le_bytes();
        let [f, g] = ((b.freq_hz / map.hz_per_step) as u16).to_le_bytes();
        let [q, r] = ((b.q * 1000.).round() as u16).to_le_bytes();
        let code = match b.kind {
            BandKind::LowShelf => 3,
            BandKind::HighShelf => 4,
            _ => 0,
        };
        put(link, &map, reg, [a, b1, f, g])?;
        put(link, &map, reg + 1, [q, r, code, 0])?;
    }
    Ok(())
}

pub fn store(_: &Device, link: &mut dyn Link, _: &Curve) -> Result<(), String> {
    // SAVE retires this USB enumeration. Only a fresh read on the new one can confirm it.
    link.send(&SAVE)
}

pub mod settings {
    use super::*;
    use crate::controls::Control;

    pub const ALL: &[Control] = &[
        Control::toggle("kt_eq"),
        Control::choice(
            "kt_gain",
            &["kt_1", "kt_2", "kt_3", "kt_4", "kt_5", "kt_6", "kt_7", "kt_8", "kt_9", "kt_10", "kt_11", "kt_12", "kt_13", "kt_14", "kt_15"],
        ),
    ];

    pub const fn reports(d: &Device) -> (&'static [&'static str], &'static [&'static str]) {
        let changes: &[&str] = if d.product == 0x1132 {
            &["4b 34 00 00 00 57 00", "4b 00 00 00 00 53 00 00 00 00 00"]
        } else {
            &["4b 24 00 00 00 57 00", "4b 3b 00 00 00 57 00", "4b 00 00 00 00 53 00 00 00 00 00"]
        };
        (&[], changes)
    }

    fn gain(link: &mut dyn Link) -> Result<u8, String> {
        match register(link, 0x3b)? {
            [step @ 1..=15, 0, 0, 0] => Ok(step),
            _ => Err("unknown KT gain scale".into()),
        }
    }

    pub fn read(d: &Device, link: &mut dyn Link) -> Result<Vec<(&'static str, i32)>, String> {
        let before = snapshot(d, link)?;
        let mut rows = vec![("kt_eq", i32::from(before.control[0] & 1))];
        if d.product != 0x1132 {
            if let Ok(step) = gain(link) {
                rows.push(("kt_gain", i32::from(step) - 1));
            }
        }
        if !before.writable {
            link.read_only();
        }
        Ok(rows)
    }

    pub fn apply(d: &Device, link: &mut dyn Link, id: &str, value: i32) -> Result<(), String> {
        let before = snapshot(d, link)?;
        if !before.writable {
            return Err("unconfirmed KT layout".into());
        }
        let map = layout(d);
        match (id, value) {
            ("kt_eq", 0..=1) if before.control[0] & 1 != value as u8 => {
                let mut control = if d.key == "kiwi-ears-allegro-mini" { before.control } else { [0; 4] };
                control[0] = (before.control[0] & !1) | value as u8;
                put(link, &map, map.switch, control)?;
            }
            ("kt_gain", 0..=14) if d.product != 0x1132 && gain(link)? != value as u8 + 1 => {
                put(link, &map, 0x3b, [value as u8 + 1, 0, 0, 0])?;
            }
            _ => return Err("invalid or unchanged KT setting".into()),
        }
        link.restarting();
        link.send(&SAVE)
    }
}

#[cfg(test)]
mod tests;
