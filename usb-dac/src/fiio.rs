//! FiiO and SnowSky USB EQ. Ported from Contour's FiioCodec and FiioSuspendSession (see NOTICE).
//! The save command commits whichever slot plays. Only a confirmed write may select a user slot,
//! and a change of slot during the exchange stops it.

mod air_link;
mod registers;
pub mod settings;

use nori_plugin_sdk::onboard_eq::{Curve, Saving};
use nori_plugin_sdk::UsbFilter;

use crate::{devices::Device, Active, Link};

const BAND: u8 = 0x15;
const SLOT: u8 = 0x16;
const PREAMP: u8 = 0x17;
const COUNT: u8 = 0x18;
const STORE: u8 = 0x19;
const SWITCH: u8 = 0x1a;
const AIR_LINK_MUTE: i16 = -800;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Model {
    Ka15,
    Ja11,
    K13,
    Melody,
    Tiny,
    Jiezi,
    RetroNano,
    AirLink,
}

const fn model(d: &Device) -> Model {
    match (d.vendor, d.product) {
        (0x2972, 0x0103 | 0x0104) => Model::Ka15,
        (0x2972, 0x0101 | 0x0102) => Model::Ja11,
        (0x2972, 0x0120) => Model::K13,
        (0x2972, 0x0126 | 0x0127) => Model::Melody,
        (0x2972, 0x0146 | 0x0147) => Model::Tiny,
        (0x2972, 0x0150 | 0x0151) => Model::Jiezi,
        (0x0a12, 0x4007) => Model::RetroNano,
        (0x2972, 0x4033) => Model::AirLink,
        _ => panic!("missing FiiO profile"),
    }
}

pub const fn filter(d: &Device) -> UsbFilter {
    const JA_READ: &[&str] = &["02 bb 0b 00 00 15", "02 bb 0b 00 00 16", "02 bb 0b 00 00 17", "02 bb 0b 00 00 18"];
    const READ: &[&str] = &["07 bb 0b 00 ?? 15", "07 bb 0b 00 ?? 16", "07 bb 0b 00 ?? 17", "07 bb 0b 00 ?? 18"];
    const AIR_READ: &[&str] = &[READ[0], READ[1], READ[2], READ[3], "07 bb 0b 00 00 1a"];
    const WRITE: &[&str] = &["07 aa 0a 00 00 15 08", "07 aa 0a 00 00 17 02", "07 aa 0a 00 00 18 01 0a",
        "07 aa 0a 00 00 16 01 a0", "07 aa 0a 00 00 16 01 a1", "07 aa 0a 00 00 16 01 a2"];
    const SAVE: &[&str] = &["07 aa 0a 00 00 19 01 a0", "07 aa 0a 00 00 19 01 a1", "07 aa 0a 00 00 19 01 a2"];
    const K13_WRITE: &[&str] = &[WRITE[0], WRITE[1], WRITE[2], WRITE[3], WRITE[4], WRITE[5], "07 aa 0a 00 00 16 01 a3", "07 aa 0a 00 00 16 01 a4",
              "07 aa 0a 00 00 16 01 a5", "07 aa 0a 00 00 16 01 a6", "07 aa 0a 00 00 16 01 a7", "07 aa 0a 00 00 16 01 a8", "07 aa 0a 00 00 16 01 a9"];
    const K13_SAVE: &[&str] = &[SAVE[0], SAVE[1], SAVE[2], "07 aa 0a 00 00 19 01 a3", "07 aa 0a 00 00 19 01 a4", "07 aa 0a 00 00 19 01 a5",
              "07 aa 0a 00 00 19 01 a6", "07 aa 0a 00 00 19 01 a7", "07 aa 0a 00 00 19 01 a8", "07 aa 0a 00 00 19 01 a9"];
    const AIR_WRITE: &[&str] = &[WRITE[0], WRITE[1], WRITE[2], WRITE[3], WRITE[4], WRITE[5], "07 aa 0a 00 00 1a 01 01"];
    let profile = model(d);
    let reads = match profile {
        Model::Ja11 => JA_READ,
        Model::AirLink => AIR_READ,
        _ => READ,
    };
    let f = UsbFilter::new(d.vendor, d.product, d.interface, reads);
    if d.read_only {
        return f;
    }
    match profile {
        Model::Ja11 => f.saved(
            &["02 aa 0a 00 00 15 08", "02 aa 0a 00 00 17 02", "02 aa 0a 00 00 18 01 05", "02 aa 0a 00 00 16 01 03"],
            &["02 aa 0a 00 00 19 01 03"],
        ),
        Model::Ka15 => f.saved(
            &["07 aa 0a 00 ?? 15 08", "07 aa 0a 00 ?? 17 02", "07 aa 0a 00 ?? 18 01 0a",
              "07 aa 0a 00 ?? 16 01 07", "07 aa 0a 00 ?? 16 01 08", "07 aa 0a 00 ?? 16 01 09"],
            &["07 aa 0a 00 ?? 19 01 07", "07 aa 0a 00 ?? 19 01 08", "07 aa 0a 00 ?? 19 01 09"],
        ),
        Model::K13 => f.saved(K13_WRITE, K13_SAVE),
        Model::AirLink => f.saved(AIR_WRITE, SAVE),
        _ => f.saved(WRITE, SAVE),
    }
}

impl Model {
    fn snow(self) -> bool {
        matches!(self, Self::Melody | Self::Tiny | Self::Jiezi)
    }

    fn echoes(self) -> bool {
        self == Self::Ka15 || self.snow()
    }

    fn report(self) -> (u8, usize) {
        match self {
            Self::Ja11 => (2, 21),
            Self::K13 => (7, 33),
            Self::RetroNano => (7, 66),
            Self::AirLink => (7, 65),
            _ => (7, 64),
        }
    }

    fn users(self) -> std::ops::RangeInclusive<u8> {
        match self {
            Self::Ka15 => 7..=9,
            Self::Ja11 => 3..=3,
            Self::K13 => 160..=169,
            _ => 160..=162,
        }
    }

    fn flat(self) -> Active {
        Active { curve: Curve { bands: Vec::new(), preamp_db: 0. }, slot: Some(self.bypass()) }
    }

    fn bypass(self) -> u8 {
        match self {
            Self::Ka15 => 10,
            Self::Ja11 => 4,
            Self::RetroNano | Self::AirLink => 11,
            _ => 240,
        }
    }

    fn stale_slot(self, slot: u8) -> bool {
        self.snow() && (7..=9).contains(&slot)
    }

    fn name(self, slot: u8) -> Option<String> {
        if self.users().contains(&slot) {
            return Some(format!("USER{}", slot - self.users().start() + 1));
        }
        let name = match slot {
            n if n == self.bypass() => if self == Self::K13 { "BYPASS" } else { "Close EQ" },
            n if self == Self::Ja11 => *["Vocal", "Classic", "Bass"].get(n as usize)?,
            0..=6 => ["Jazz", "Pop", "Rock", "Dance", "R&B", "Classic", "Hip-hop"][slot as usize],
            n if self.stale_slot(n) => "USER",
            8 if matches!(self, Self::K13 | Self::RetroNano) => "Retro",
            9 if self == Self::RetroNano => "sDamp-1",
            10 if self == Self::RetroNano => "sDamp-2",
            _ => return None,
        };
        Some(name.into())
    }

    fn frame(self, write: bool, seq: u8, command: u8, data: &[u8]) -> Vec<u8> {
        let (id, size) = self.report();
        let mut r = Vec::with_capacity(size);
        r.push(id);
        r.extend(if write { [0xaa, 0x0a] } else { [0xbb, 0x0b] });
        r.extend([0, if self == Self::Ka15 { seq } else { 0 }, command, data.len() as u8]);
        r.extend(data);
        r.extend([if self == Self::Ka15 { crc8(&r[1..]) } else { 0 }, 0xee]);
        r.resize(size, 0);
        r
    }

    /// Check only up to the terminator. DACs commonly return old data in the tail.
    fn payload(self, r: &[u8], write: bool, command: u8, length: usize) -> Option<&[u8]> {
        let (id, size) = self.report();
        let end = 7 + length;
        let header = if write { [id, 0xaa, 0x0a] } else { [id, 0xbb, 0x0b] };
        // The RETRO NANO's descriptor says 66 bytes, while the Mac captures have 65.
        if !(r.len() == size || (self == Self::RetroNano && r.len() == 65)) || r[..3] != header ||
            r[5] != command || r[6] as usize != length || r[end + 1] != 0xee {
            return None;
        }
        let valid = match self {
            // The first mic GET after the JA11 reconnects includes one more header byte
            // in the checksum (Contour bench/proven/ja11/setting-mic-{0,1}).
            Self::Ja11 => crc8(&r[3..end]) == r[end] || (command == 0x12 && crc8(&r[2..end]) == r[end]),
            Self::K13 | Self::RetroNano => r[end] == 0,
            // The Air Link's trailer is opaque.
            Self::AirLink => true,
            _ => crc8(&r[1..end]) == r[end],
        };
        valid.then_some(&r[7..end])
    }

    fn request(self, link: &mut dyn Link, request: &[u8], length: usize) -> Result<Vec<u8>, String> {
        let command = request[5];
        let mut r = link.ask(request)?;
        // The Air Link queues Bluetooth status reports at stream start and stop. Drain only
        // unrelated messages, never retry a malformed response or resend the command.
        if self == Self::AirLink {
            for _ in 0..16 {
                if r.get(1..3) == Some(&[0xbb, 0x0b]) && r.get(5) == Some(&command) {
                    break;
                }
                r = link.receive(500)?;
            }
        }
        self.payload(&r, false, command, length).map(Vec::from).ok_or_else(|| format!("invalid FiiO reply to {command:#04x}"))
    }

    fn query(self, link: &mut dyn Link, seq: u8, command: u8, arg: &[u8]) -> Result<Vec<u8>, String> {
        let length = match command {
            BAND => 8,
            PREAMP => 2,
            _ => 1,
        };
        self.request(link, &self.frame(false, seq, command, arg), length)
    }

    fn selected(self, link: &mut dyn Link) -> Result<u8, String> {
        Ok(self.query(link, 0x1e, SLOT, &[])?[0])
    }

    fn enabled(self, link: &mut dyn Link) -> Result<bool, String> {
        if self != Self::AirLink {
            return Ok(true);
        }
        match self.query(link, 0, SWITCH, &[])?[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("invalid FiiO EQ switch".into()),
        }
    }
}

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, byte| (0..8).fold(crc ^ byte, |c, _| if c & 1 == 1 { (c >> 1) ^ 0x8c } else { c >> 1 }))
}

pub fn slot(d: &Device, number: u8) -> String {
    model(d).name(number).unwrap_or_else(|| number.to_string())
}

pub fn destination(d: &Device, choice: u8) -> Option<u8> {
    model(d).users().nth(choice.checked_sub(1)? as usize)
}

pub fn saving(d: &Device, slot: Option<u8>) -> Option<Saving> {
    let m = model(d);
    (!d.read_only && m.users().contains(&slot?)).then(|| Saving { limits: m.limits(d), settle_ms: d.settle_ms, restarts: d.restarts })
}

pub fn rounded(d: &Device, curve: Curve) -> Option<Curve> {
    model(d).round(d, curve)
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    let m = model(d);
    if !m.enabled(link)? {
        return Ok(m.flat());
    }
    let slot = m.query(link, 0, SLOT, &[])?[0];
    read_slot(d, link, slot)
}

fn read_slot(d: &Device, link: &mut dyn Link, mut slot: u8) -> Result<Active, String> {
    let m = model(d);
    m.name(slot).ok_or("unknown FiiO slot")?;
    let count = m.query(link, 1, COUNT, &[])?[0];
    if count > d.bands {
        return Err("invalid FiiO band count".into());
    }
    if m == Model::RetroNano && slot == m.bypass() {
        // On Close EQ only, the Retro Nano answers PREAMP with a zero COUNT.
        let reply = link.ask(&m.frame(false, 2, PREAMP, &[]))?;
        if m.payload(&reply, false, COUNT, 1) != Some(&[0]) || m.selected(link)? != slot {
            return Err("inconsistent Retro Nano bypass".into());
        }
        return Ok(m.flat());
    }
    let limits = m.limits(d);
    let preamp = m.query(link, 2, PREAMP, &[])?;
    let raw = i16::from_be_bytes([preamp[0], preamp[1]]);
    // An interrupted Air Link send leaves the mute. Allow recovery, but never verify that as -30 dB.
    let preamp_db = if m == Model::AirLink && raw == AIR_LINK_MUTE && link.expected().is_none() {
        limits.preamp_db.min
    } else {
        m.read_preamp(raw, &limits).ok_or("invalid FiiO preamp")?
    };
    let mut bands = Vec::with_capacity(count as usize);
    for n in 0..count {
        let data = m.query(link, n + 3, BAND, &[n])?;
        if data[0] != n {
            return Err("unexpected FiiO band index".into());
        }
        if slot != m.bypass() {
            let expected = link.expected().and_then(|c| c.bands.get(n as usize));
            bands.push(m.decode(&data[1..], &limits, expected).ok_or("invalid FiiO band")?);
        }
    }
    // SnowSky's USER slot register becomes the last band index after band traffic. A verified
    // SELECT anchors the pending write. An ordinary stale read alone never authorizes a save.
    if !(m.snow() && (m.users().contains(&slot) || m.stale_slot(slot))) {
        let closing = m.query(link, count + 3, SLOT, &[])?[0];
        if m.stale_slot(closing) {
            slot = closing;
        } else if closing != slot {
            return Err("FiiO preset changed mid-read".into());
        }
    }
    if m.stale_slot(slot) && link.expected().is_some() {
        // Only the pre-STORE check carries this target. STORE restores the slot register.
        slot = link.target().filter(|s| m.users().contains(s)).ok_or("unconfirmed FiiO slot")?;
    }
    if slot == m.bypass() {
        return Ok(m.flat());
    }
    Ok(Active { curve: Curve { bands, preamp_db }, slot: Some(slot) })
}

impl Model {
    /// A write that echoes must acknowledge the same parameters. SnowSky can echo an adjusted Q.
    fn change(self, link: &mut dyn Link, frame: &[u8]) -> Result<(), String> {
        if !self.echoes() {
            return link.send(frame);
        }
        let reply = link.ask(frame)?;
        let data = &frame[7..7 + frame[6] as usize];
        let echoed = self.payload(&reply, true, frame[5], data.len()).ok_or("missing FiiO write echo")?;
        if echoed == data {
            return Ok(());
        }
        if self.snow() && frame[5] == BAND && echoed[..5] == data[..5] && echoed[7] == data[7] {
            let q = |r: &[u8]| u16::from_be_bytes([r[5], r[6]]);
            if registers::similar_q(q(data), q(echoed)) {
                return Ok(());
            }
        }
        Err("FiiO did not echo the requested values".into())
    }

    fn select(self, d: &Device, link: &mut dyn Link, target: u8) -> Result<(), String> {
        self.change(link, &self.frame(true, 0x1d, SLOT, &[target]))?;
        link.wait(300)?;
        let attempts = if self == Self::AirLink { 6 } else { 1 };
        for attempt in 0..attempts {
            if attempt != 0 {
                link.wait(400)?;
            }
            if self.selected(link)? == target {
                if !self.enabled(link)? {
                    self.change(link, &self.frame(true, 0, SWITCH, &[1]))?;
                    link.wait(300)?;
                    if !self.enabled(link)? {
                        return Err("FiiO EQ is off".into());
                    }
                }
                // A preset switch updates K13 bands before the preamp. Read the full destination
                // only once the preamp has caught up, and check the slot again before writing.
                match self {
                    Self::K13 => link.wait(700)?,
                    Self::Ka15 => link.wait(200)?,
                    _ => {}
                }
                if read_slot(d, link, target)?.slot == Some(target) {
                    return Ok(());
                }
                break;
            }
        }
        Err("FiiO did not switch to the chosen user slot".into())
    }

    fn plan(self, d: &Device, curve: &Curve) -> Option<Vec<Vec<u8>>> {
        if d.read_only || !registers::same(curve, &self.round(d, curve.clone())?) {
            return None;
        }
        let limits = self.limits(d);
        let preamp = self.frame(true, 0x11, PREAMP, &self.preamp(curve.preamp_db).to_be_bytes());
        let count = self.frame(true, 0x12, COUNT, &[d.bands]);
        let mut frames = Vec::new();
        if self == Self::AirLink {
            // Mute until the last register so an old boost never plays without its old cut.
            frames.push(count);
            frames.push(self.frame(true, 0, PREAMP, &AIR_LINK_MUTE.to_be_bytes()));
        } else {
            frames.push(preamp.clone());
            frames.push(count);
        }
        for (index, band) in curve.bands.iter().enumerate() {
            let mut data = [index as u8; 8];
            data[1..].copy_from_slice(&self.encode(band, &limits)?);
            frames.push(self.frame(true, 0x13 + index as u8, BAND, &data));
        }
        if self == Self::AirLink {
            frames.push(preamp);
        }
        Some(frames)
    }

    fn apply(self, d: &Device, link: &mut dyn Link, frames: &[Vec<u8>]) -> Result<(), String> {
        for frame in frames {
            self.change(link, frame)?;
            // K13 reads back the new values even if sent faster, but loses them at power-off.
            let delay = d.gap_ms + if frame[5] == COUNT { 100 } else { 0 };
            if delay > 0 {
                link.wait(delay)?;
            }
        }
        link.wait(100)
    }

    fn commit(self, link: &mut dyn Link, slot: u8) -> Result<(), String> {
        let frame = self.frame(true, 0x22, STORE, &[slot]);
        if !self.echoes() {
            // The JA11 drops off USB here. The host checks it again after reconnect.
            return link.send(&frame);
        }
        // KA15 can take ~830 ms before this short reply. Don't leave it ahead of the next read.
        let reply = link.ask(&frame)?;
        if reply.len() != self.report().1 || reply[..3] != [7, 0, 0xee] {
            return Err("FiiO did not acknowledge the save".into());
        }
        Ok(())
    }
}

fn target(d: &Device, link: &dyn Link) -> Result<u8, String> {
    link.target().filter(|s| !d.read_only && model(d).users().contains(s)).ok_or_else(|| "no writable FiiO slot selected".into())
}

pub fn write(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let m = model(d);
    let wanted = target(d, link)?;
    let frames = m.plan(d, curve).ok_or("invalid FiiO curve")?;
    let now = if m.snow() && link.explicit() { wanted } else { m.selected(link)? };
    let enabled = m.enabled(link)?;
    if m.snow() || now != wanted || !enabled {
        // SnowSky always gets a SELECT to anchor its stale slot register. For a change to any
        // other slot the listener must have specified the destination before confirming the save.
        if !link.explicit() && (!enabled || (now != wanted && !m.stale_slot(now))) {
            return Err("FiiO preset changed before write".into());
        }
        m.select(d, link, wanted)?;
    }
    m.apply(d, link, &frames)
}

pub fn store(d: &Device, link: &mut dyn Link, _curve: &Curve) -> Result<(), String> {
    let m = model(d);
    let wanted = target(d, link)?;
    // SnowSky has no reliable slot query between the SELECT and SAVE. Its complete intervening
    // curve readback must have succeeded with the slot anchored by the SELECT above.
    if !m.snow() && (!m.enabled(link)? || m.selected(link)? != wanted) {
        return Err("FiiO preset changed before store".into());
    }
    m.commit(link, wanted)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "ka15.rs"]
mod ka15;
