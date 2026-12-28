//! WalkPlay EQ. The report tag comes from the DAC, even for models with only
//! one user bank. Contour's WalkPlayWire and model records describe the variants.

mod biquad;
mod curve;
pub mod settings;
#[cfg(test)]
mod tests;

pub(crate) use biquad::{normalized, q30};
use crate::{devices::Device, Active, Link};
use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve, Saving};
use nori_plugin_sdk::UsbFilter;

type Report = [u8; 64];

#[derive(Copy, Clone, PartialEq, Eq)]
enum Dialect {
    Micro, Echo, Scheme11, Scheme16, Max, Space, Trn, Ember, Keyx, Tp65, Octave,
}

impl Dialect {
    const fn of(d: &Device) -> Option<Self> {
        Some(match d.key.as_bytes() {
            b"crinear-protocol-micro" => Self::Micro,
            b"moondrop-echo-a" => Self::Echo,
            b"hi-max" | b"kinera-celest-ruyi-pro" => Self::Scheme11,
            b"letshuoer-lc01" | b"audiocular-aura-pro" | b"tanchjim-space-pro" => Self::Scheme16,
            b"crinear-protocol-max" => Self::Max,
            b"tanchjim-space-ii" => Self::Space,
            b"trn-black-pearl" => Self::Trn,
            b"aful-ember-01" => Self::Ember,
            b"truthear-keyx" => Self::Keyx,
            b"epz-tp65" => Self::Tp65,
            b"nicehck-octave" => Self::Octave,
            _ => return None,
        })
    }

    fn slopes(self) -> bool {
        matches!(self, Self::Micro | Self::Echo | Self::Scheme11)
    }

    fn own_cut(self) -> bool {
        matches!(self, Self::Max | Self::Space)
    }
}

const BAND: &str = "4b 01 09 18 00 ?? 00 00";
const PREAMP: &str = "4b 01 03 02 00";
const APPLY: &str = "4b 01 0a 04 00 00 ff ff";
const FLASH: &str = "4b 01 01 01 00";

pub const fn filter(d: &Device) -> UsbFilter {
    let dialect = Dialect::of(d);
    let reads: &[&str] = if matches!(dialect, Some(Dialect::Tp65)) {
        &["4b 80 09 00 00", "4b 80 03 01"]
    } else {
        &["4b 80 09 00 00", "4b 80 03 00"]
    };
    let f = UsbFilter::new(d.vendor, d.product, d.interface, reads);
    if d.read_only {
        return f;
    }
    match dialect {
        Some(Dialect::Tp65) => f.saved(&[BAND, APPLY], &[]),
        Some(Dialect::Trn) => f.saved(&["4b 01 09 21 00 ?? 00 00", PREAMP, APPLY], &["4b 01 01 00 00", "4b 01 04 00 00"]),
        Some(Dialect::Micro | Dialect::Echo) => f.saved(&[BAND, PREAMP], &["4b 01 05 00 00", "4b 01 17 00 00", APPLY, FLASH]),
        Some(_) => f.saved(&[BAND, PREAMP, APPLY], &[FLASH]),
        None => f,
    }
}

fn report(payload: &[u8]) -> Report {
    let mut r = [0; 64];
    r[0] = 0x4b;
    r[1..=payload.len()].copy_from_slice(payload);
    r
}

fn band(link: &mut dyn Link, i: u8) -> Result<Report, String> {
    let ask = report(&[0x80, 9, 0, 0, i]);
    let r: Report = link.ask(&ask)?.try_into().map_err(|_| "short WalkPlay band")?;
    if r[..8] != ask[..8] {
        return Err(format!("invalid reply to WalkPlay band {i}"));
    }
    Ok(r)
}

fn preamp(dialect: Dialect, link: &mut dyn Link) -> Result<i8, String> {
    let ask = report(&[0x80, 3, (dialect == Dialect::Tp65) as u8]);
    let r = link.ask(&ask)?;
    // The Black Pearl can leave stale status bytes before the signed gain.
    if r.len() != 64 || r[..3] != ask[..3] || (dialect.slopes() && r[3..5] != [2, 0]) {
        return Err("invalid WalkPlay preamp".into());
    }
    let db = r[5] as i8;
    let muted = (dialect.own_cut() && db == -80) || (dialect == Dialect::Keyx && db == -40);
    if !muted && !(-30..=6).contains(&db) {
        return Err("invalid WalkPlay preamp register".into());
    }
    Ok(db)
}

struct Snapshot {
    rows: Vec<Report>,
    tag: u8,
    preamp: i8,
}

fn snapshot(d: &Device, dialect: Dialect, link: &mut dyn Link) -> Result<Snapshot, String> {
    let rows = (0..d.bands).map(|i| band(link, i)).collect::<Result<Vec<_>, _>>()?;
    let tag = rows.first().ok_or("missing WalkPlay band")?[36];
    if rows.iter().any(|r| r[36] != tag) || (dialect == Dialect::Micro && tag != 0) || link.target().is_some_and(|t| t != tag) {
        return Err("WalkPlay bank changed".into());
    }
    Ok(Snapshot { rows, tag, preamp: preamp(dialect, link)? })
}

impl Snapshot {
    fn holds(&self, plan: &curve::Plan) -> bool {
        self.preamp == plan.preamp && self.rows.iter().zip(&plan.rows).all(|(a, b)| a[28..35] == b[28..35])
    }
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    let dialect = Dialect::of(d).ok_or("unknown WalkPlay device")?;
    let now = snapshot(d, dialect, link)?;
    let curve = dialect.decode(&now.rows, now.preamp).ok_or("invalid WalkPlay registers")?;
    if dialect == Dialect::Tp65 && now.preamp != 0 {
        link.read_only();
    }
    if let Some(expected) = link.expected() {
        let plan = dialect.plan(d, expected.clone()).ok_or("invalid WalkPlay preview")?;
        if !now.holds(&plan) {
            return Err("WalkPlay registers differ from the preview".into());
        }
    }
    Ok(Active { curve, slot: Some(now.tag) })
}

pub fn saving(d: &Device, _slot: Option<u8>) -> Option<Saving> {
    let limits = Dialect::of(d)?.limits(d);
    // For the auto-persisting TP65 the latch itself needs to settle before the first readback.
    let settle_ms = if Dialect::of(d)? == Dialect::Tp65 { 0 } else { d.settle_ms };
    (!d.read_only).then_some(Saving { limits, settle_ms, restarts: false })
}

fn same(a: &Curve, b: &Curve) -> bool {
    a.preamp_db == b.preamp_db && a.bands.len() == b.bands.len() && a.bands.iter().zip(&b.bands)
        .all(|(a, b)| (a.kind, a.freq_hz, a.q, a.gain_db) == (b.kind, b.freq_hz, b.q, b.gain_db))
}

pub fn rounded(d: &Device, curve: Curve) -> Option<Curve> {
    let dialect = Dialect::of(d)?;
    let played = dialect.plan(d, curve)?.played;
    let checked = dialect.plan(d, played.clone())?;
    same(&played, &checked.played).then_some(played)
}

fn checked(d: &Device, curve: &Curve) -> Result<(Dialect, curve::Plan), String> {
    let dialect = Dialect::of(d).ok_or("unknown WalkPlay device")?;
    let plan = dialect.plan(d, curve.clone()).filter(|p| !d.read_only && same(&p.played, curve)).ok_or("the WalkPlay curve was not previewed")?;
    Ok((dialect, plan))
}

fn send(link: &mut dyn Link, r: &Report, ms: u32) -> Result<(), String> {
    link.send(r)?;
    link.wait(ms)
}

/// Mutes and KEYX writes have to take effect before the next report. Retry a
/// measured mismatch only, never silence, a changed bank or a malformed reply.
fn verified(link: &mut dyn Link, dialect: Dialect, r: &Report) -> Result<(), String> {
    for _ in 0..4 {
        if r[2] == 3 {
            send(link, r, 50)?;
            if preamp(dialect, link)? == r[5] as i8 {
                return Ok(());
            }
        } else {
            send(link, r, 20)?;
            let held = band(link, r[5])?;
            if held[36] != r[36] {
                return Err("WalkPlay bank changed".into());
            }
            if held[28..35] == r[28..35] {
                return Ok(());
            }
        }
    }
    Err("WalkPlay write did not take effect".into())
}

fn gain(db: i8) -> Report {
    report(&[1, 3, 2, 0, db as u8])
}

fn latch() -> Report {
    report(&[1, 10, 4, 0, 0, 255, 255])
}

pub fn write(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let (dialect, mut plan) = checked(d, curve)?;
    let before = snapshot(d, dialect, link)?;
    dialect.decode(&before.rows, before.preamp).ok_or("invalid WalkPlay registers")?;
    for r in &mut plan.rows {
        r[36] = before.tag;
    }
    let rows = &plan.rows;
    let stand_in = |i: usize| {
        let freq = |r: &Report| u16::from_le_bytes([r[28], r[29]]);
        let hz = [1000, 2000, 3000].into_iter().find(|&hz| hz != freq(&rows[i]) && (dialect != Dialect::Keyx || hz != freq(&before.rows[i]))).ok_or("no stand-in frequency")?;
        let b = Band { kind: BandKind::Peaking, freq_hz: hz as f32, gain_db: 0., q: 1. };
        dialect.report(&b, i as u8, before.tag).ok_or("bad WalkPlay stand-in")
    };
    if dialect == Dialect::Keyx {
        // Band zero takes in the preamp register. Keep the mute there until all
        // other filters and the final preamp have read back.
        let first = stand_in(0)?;
        verified(link, dialect, &gain(-40))?;
        verified(link, dialect, &first)?;
        for r in &rows[1..] {
            verified(link, dialect, r)?;
        }
        verified(link, dialect, &gain(plan.preamp))?;
        verified(link, dialect, &rows[0])?;
        return send(link, &latch(), 50);
    }
    if dialect.own_cut() {
        // These DACs recompute their own attenuation only on the first and last
        // band. A temporary frequency makes a dropped write observable.
        let ends = [stand_in(0)?, stand_in(rows.len() - 1)?];
        verified(link, dialect, &gain(-80))?;
        for r in &ends {
            send(link, r, d.gap_ms)?;
        }
    }
    if dialect == Dialect::Tp65 && before.preamp != plan.preamp {
        return Err("EPZ TP65 preamp is read-only".into());
    }
    let mut changed = rows.iter().zip(&before.rows).filter(|(r, was)| dialect != Dialect::Tp65 || r[28..35] != was[28..35]).peekable();
    while let Some((r, _)) = changed.next() {
        let last = changed.peek().is_none();
        send(link, r, if last && dialect != Dialect::Trn { 120 } else { d.gap_ms })?;
    }
    match dialect {
        Dialect::Tp65 => send(link, &latch(), d.settle_ms),
        Dialect::Trn => {
            send(link, &latch(), 50)?;
            send(link, &gain(plan.preamp), 50)
        }
        Dialect::Micro | Dialect::Echo => send(link, &gain(plan.preamp), 50),
        _ => {
            send(link, &gain(plan.preamp), 50)?;
            send(link, &latch(), 50)
        }
    }
}

pub fn store(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let (dialect, plan) = checked(d, curve)?;
    if !snapshot(d, dialect, link)?.holds(&plan) {
        return Err("WalkPlay changed before storing".into());
    }
    match dialect {
        Dialect::Tp65 => return Ok(()), // Auto-persisting. No flash command is proven.
        Dialect::Trn => {
            send(link, &report(&[1, 1, 0]), 200)?;
            return link.send(&report(&[1, 4, 0]));
        }
        Dialect::Micro | Dialect::Echo => {
            // These two legacy commands can reset other models. Only the two
            // devices with captures of this sequence may receive them.
            send(link, &report(&[1, 5, 0]), 20)?;
            send(link, &report(&[1, 0x17, 0]), 20)?;
            send(link, &latch(), 50)?;
        }
        _ => {}
    }
    link.send(&report(&[1, 1, 1]))
}
