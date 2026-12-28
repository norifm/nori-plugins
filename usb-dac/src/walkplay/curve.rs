//! Translate nori bands to and from the actual WalkPlay registers. Rounding happens in
//! the preview, so a save can verify exactly what the listener confirmed.

use super::{biquad, q30, Dialect, Report};
use crate::devices::Device;
use nori_plugin_sdk::onboard_eq::{Band, BandKind::*, BandKind, Curve, Limits, Span};

fn shelf(kind: BandKind) -> bool {
    matches!(kind, LowShelf | HighShelf | LowShelfSlope | HighShelfSlope)
}

fn code(kind: BandKind) -> Option<u8> {
    Some(match kind {
        LowShelf | LowShelfSlope => 1,
        Peaking => 2,
        HighShelf | HighShelfSlope => 3,
        LowPass => 4,
        HighPass => 5,
        _ => return None,
    })
}

fn turn(b: &mut Band) {
    b.kind = match b.kind {
        HighShelfSlope => LowShelfSlope,
        HighShelf => LowShelf,
        LowShelf => HighShelf,
        _ => LowShelfSlope,
    };
    b.gain_db = -b.gain_db;
}

fn frequency(report: &Report) -> u16 {
    u16::from_le_bytes([report[28], report[29]])
}

fn flat(hz: f32, q: f32) -> Band {
    Band { kind: Peaking, freq_hz: hz, q, gain_db: 0. }
}

impl Dialect {
    fn q_scale(self, kind: BandKind) -> f64 {
        if shelf(kind) && !self.slopes() && !matches!(self, Self::Ember | Self::Tp65) {
            std::f64::consts::SQRT_2
        } else {
            1.
        }
    }

    fn gain_scale(self, kind: BandKind) -> f64 {
        if shelf(kind) && self == Self::Ember { 0.5 } else { 1. }
    }

    pub(super) fn limits(self, d: &Device) -> Limits {
        let mut l = d.limits();
        l.preamp_db = Span { min: if self == Self::Tp65 { 0. } else { -30. }, max: if self == Self::Micro { 6. } else { 0. } };
        if self == Self::Octave {
            // Contour's release channel enables only the tested peaking filters.
            l.kinds = vec![Peaking];
        } else if self.slopes() {
            // Accept Q shelves too. The preview converts them to the slope that plays the same filter.
            l.kinds.extend([LowShelfSlope, HighShelfSlope]);
        } else if matches!(self, Self::Scheme16) {
            l.shelf_q = Span { min: 0.1 / std::f32::consts::SQRT_2, max: 10. / std::f32::consts::SQRT_2 };
        }
        l
    }

    fn spare(self, i: usize) -> Band {
        let mut hz = [31., 62., 125., 250., 500., 1000., 2000., 4000., 8000., 16000.];
        if self == Self::Keyx {
            return flat(100., 1.);
        }
        if self == Self::Ember {
            hz[0] = 32.;
            hz[1] = 64.;
        }
        flat(hz[i], if self.slopes() { 0.75 } else { 182. / 256. })
    }

    fn registers(self, b: &Band) -> Option<[u8; 7]> {
        // JavaScript Math.round, including negative ties.
        let round = |v: f64| (v * 256. + 0.5).floor();
        let [f0, f1] = (b.freq_hz as u16).to_le_bytes();
        let [q0, q1] = (round(b.q as f64 * self.q_scale(b.kind)) as u16).to_le_bytes();
        let [g0, g1] = (round(b.gain_db as f64 * self.gain_scale(b.kind)) as i16).to_le_bytes();
        Some([f0, f1, q0, q1, g0, g1, code(b.kind)?])
    }

    fn band(self, reg: &[u8]) -> Option<Band> {
        let kind = match reg[6] {
            1 if self.slopes() => LowShelfSlope,
            1 => LowShelf,
            2 => Peaking,
            3 if !self.slopes() => HighShelf,
            4 => LowPass,
            5 => HighPass,
            _ => return None,
        };
        let freq_hz = u16::from_le_bytes([reg[0], reg[1]]) as f32;
        let q = u16::from_le_bytes([reg[2], reg[3]]) as f64 / 256. / self.q_scale(kind);
        let gain_db = i16::from_le_bytes([reg[4], reg[5]]) as f64 / 256. / self.gain_scale(kind);
        // Existing presets can exceed the current editor limits. Check wire bounds here.
        (freq_hz > 0. && freq_hz < 48000. && q > 0. && gain_db.abs() <= 60.).then_some(Band {
            kind, freq_hz, q: q as f32, gain_db: gain_db as f32,
        })
    }

    pub(super) fn decode(self, rows: &[Report], preamp: i8) -> Option<Curve> {
        let mut bands = Vec::new();
        let mut preamp_db = if self == Self::Keyx { preamp.min(0) as f32 * 2. } else { preamp as f32 };
        for (i, row) in rows.iter().enumerate() {
            let reg = &row[28..35];
            if (reg[..6] == [0; 6] && matches!(reg[6], 0 | 2)) || reg[..6] == [255; 6] {
                continue;
            }
            let b = self.band(reg)?;
            // A guard at 23.5 kHz is a level cut across the audible range. It occupies
            // the first register only, outside the user's frequency range.
            if self.own_cut() && i == 0 && b.kind == LowShelf && frequency(row) == 23500
                && reg[2..4] == 257u16.to_le_bytes() && b.gain_db <= 0. && b.gain_db.fract() == 0. {
                preamp_db += b.gain_db;
            } else {
                bands.push(b);
            }
        }
        if self.own_cut() {
            preamp_db -= own_cut(&bands);
        }
        Some(Curve { bands, preamp_db })
    }

    fn coefficients(self, band: &Band) -> Option<[u8; 20]> {
        // Contour's unused slots always carry 96 kHz unity filters, even on Scheme 11.
        let unity = band.kind == Peaking && band.gain_db == 0.;
        let rate = if self.slopes() && !unity { 93750. } else { 96000. };
        let fallback = matches!(self, Self::Max | Self::Space | Self::Trn | Self::Keyx);
        let wrap = fallback || self == Self::Ember;
        q30(band.freq_hz as f64, band.gain_db as f64, band.q as f64, code(band.kind)?, rate, wrap, fallback)
    }

    pub(super) fn report(self, b: &Band, i: u8, tag: u8) -> Option<Report> {
        let len = if self == Self::Trn { 0x21 } else { 0x18 };
        let mut r = super::report(&[1, 9, len, 0, i]);
        r[8..28].copy_from_slice(&self.coefficients(b)?);
        r[28..35].copy_from_slice(&self.registers(b)?);
        r[36] = tag;
        Some(r)
    }

    /// The Q of a shelf on a slope-only device, expressed as the RBJ slope S.
    fn as_slope(b: &mut Band) {
        b.kind = if b.kind == LowShelf { LowShelfSlope } else { HighShelfSlope };
        let a = 10_f32.powf(b.gain_db / 40.);
        b.q = 1. / (1. + (1. / b.q.powi(2) - 2.) / (a + 1. / a));
    }

    pub(super) fn plan(self, d: &Device, mut curve: Curve) -> Option<Plan> {
        let l = self.limits(d);
        let count = d.bands as usize;
        let within = |s: &Span, x: f32| (s.min..=s.max).contains(&x);
        if curve.bands.len() > count || count > 10 || !within(&l.preamp_db, curve.preamp_db) {
            return None;
        }
        let mut preamp = curve.preamp_db;
        for b in &mut curve.bands {
            if !l.kinds.contains(&b.kind) || !within(&l.freq_hz, b.freq_hz) || !within(&l.gain_db, b.gain_db) {
                return None;
            }
            if !b.q.is_finite() || b.q <= 0. {
                return None;
            }
            if self.slopes() && matches!(b.kind, LowShelf | HighShelf) {
                Self::as_slope(b);
            }
            if matches!(b.kind, LowPass | HighPass) {
                b.gain_db = 0.;
            }
            let q = if shelf(b.kind) { &l.shelf_q } else { &l.q };
            if !within(q, b.q) {
                return None;
            }
            // Scheme 11 has no high shelf. Other coefficient-driven devices
            // can exceed signed Q30 on boosted highs. Mirror the shelf and move
            // its gain to the preamp to preserve the same response.
            if b.kind == HighShelfSlope {
                preamp += b.gain_db;
                turn(b);
            }
            let mut raw = self.registers(b)?;
            // A rounded-up Q at the ceiling can otherwise be rejected at write time.
            let scale = self.q_scale(b.kind) * 256.;
            let bounded = u16::from_le_bytes([raw[2], raw[3]]).clamp((q.min as f64 * scale).ceil() as u16, (q.max as f64 * scale).floor() as u16);
            raw[2..4].copy_from_slice(&bounded.to_le_bytes());
            *b = self.band(&raw)?;
            if b.kind == HighShelf && b.gain_db > 0. && self.coefficients(b).is_none() {
                preamp += b.gain_db;
                turn(b);
            }
            self.coefficients(b)?;
        }
        let step = if self == Self::Keyx { 2. } else { 1. };
        preamp = (preamp / step).floor() * step;
        if !within(&l.preamp_db, preamp) {
            return None;
        }

        let mut wire = curve.bands;
        let mut register = preamp;
        if self.own_cut() || self == Self::Ember {
            register = self.headroom(&mut wire, count, preamp)?;
        } else if self == Self::Keyx {
            register /= 2.;
        }
        while wire.len() < count {
            wire.push(self.spare(wire.len()));
        }
        let rows = wire.iter().enumerate().map(|(i,b)| self.report(b, i as u8, 0)).collect::<Option<Vec<_>>>()?;
        let preamp = register as i8;
        let played = self.decode(&rows, preamp)?;
        Some(Plan { rows, preamp, played })
    }

    /// The preamp follows the filters on these devices. Preserve headroom inside the DSP
    /// with a spare band or a mirrored boost (Contour's OwnCutHeadroom and EmberHeadroom).
    fn headroom(self, bands: &mut Vec<Band>, count: usize, preamp: f32) -> Option<f32> {
        let ember = self == Self::Ember;
        let ceiling = if self == Self::Max { 5. } else { 0. };
        let own = |bs: &[Band]| if ember {
            if bs.iter().any(|b| b.gain_db as f64 * self.gain_scale(b.kind) > 1.1) { 5. } else { 0. }
        } else { own_cut(bs) };
        let attenuation = own(bands);
        let level = if ember { preamp } else { (preamp + attenuation).min(ceiling) };
        if level >= 0. {
            return Some(level);
        }
        let over = (peak(bands)? - attenuation as f64).min(-level as f64);
        if over <= 1e-6 {
            return Some(level);
        }
        let cut = (over - 1e-6).ceil() as f32;
        let idle = bands.iter().rposition(|b| b.gain_db == 0. && !matches!(b.kind, LowPass | HighPass));
        if (bands.len() < count || idle.is_some()) && (!ember || cut <= 12.) {
            if bands.len() == count {
                bands.remove(idle?);
            }
            let guard = Band { kind: LowShelf, freq_hz: if ember { 20000. } else { 23500. }, q: 0.71, gain_db: -cut };
            bands.insert(0, self.band(&self.registers(&guard)?)?);
            return Some(level + cut);
        }
        // All slots occupied: turning a boosted shelf around lowers the whole
        // signal by its gain. Never offset it by more than the cut.
        for i in 0..bands.len() {
            let b = &bands[i];
            if !shelf(b.kind) || b.gain_db <= 0. {
                continue;
            }
            let mut candidate = bands.clone();
            turn(&mut candidate[i]);
            let register = level + b.gain_db + own(&candidate) - attenuation;
            if register <= ceiling && peak(&candidate)? - own(&candidate) as f64 <= 1e-6 {
                *bands = candidate;
                return Some(register.floor());
            }
        }
        // As with a manual preamp in Contour, the requested output level still applies.
        Some(level)
    }
}

fn own_cut(bands: &[Band]) -> f32 {
    if bands.iter().any(|b| b.gain_db > 1.) { 5. } else { 0. }
}

pub(super) struct Plan {
    pub rows: Vec<Report>,
    pub preamp: i8,
    pub played: Curve,
}

/// Peak of the combined response, including the centers of narrow filters.
fn peak(bands: &[Band]) -> Option<f64> {
    let sections = bands.iter().map(|b| {
        biquad::coefficients(b.freq_hz as f64, b.gain_db as f64, b.q as f64, code(b.kind)?, 48000., biquad::Shelf::Q)
    }).collect::<Option<Vec<_>>>()?;
    let grid = (0..512).map(|i| 20. * 1000_f64.powf(i as f64 / 511.));
    let mut highest = 0_f64;
    for hz in grid.chain(bands.iter().map(|b| b.freq_hz as f64)) {
        let (s, c) = (hz * std::f64::consts::TAU / 48000.).sin_cos();
        let power = |a: f64, b: f64, d: f64| ((a + d) * c + b).powi(2) + ((a - d) * s).powi(2);
        let mut gain = 1.;
        for &[b0, b1, b2, a1, a2] in &sections {
            gain *= power(b0, b1, b2) / power(1., -a1, -a2);
        }
        if !gain.is_finite() {
            return None;
        }
        highest = highest.max(gain);
    }
    Some(10. * highest.max(1.).log10())
}
