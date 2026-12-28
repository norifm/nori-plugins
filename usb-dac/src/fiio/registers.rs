//! From Contour's FiioRegistersCodec. A curve passed to write must already be the one
//! round-tripped through the registers for preview, including its flat tail.

use std::f32::consts::SQRT_2;

use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve, Limits, Span};

use super::{air_link, Model};
use crate::{devices::Device, shelf};

const TYPES: [BandKind; 7] = [
    BandKind::Peaking, BandKind::LowShelf, BandKind::HighShelf, BandKind::BandPass,
    BandKind::LowPass, BandKind::HighPass, BandKind::AllPass,
];

fn within(span: Span, value: f32) -> bool {
    (span.min..=span.max).contains(&value)
}

pub(super) fn similar_q(written: u16, held: u16) -> bool {
    written.abs_diff(held) <= 1 + written / 250
}

impl Model {
    fn offset(self) -> i16 {
        match self {
            Self::Ka15 | Self::Ja11 | Self::Melody => 120,
            Self::AirLink => 60,
            _ => 0,
        }
    }

    fn whole_preamp(self) -> bool {
        matches!(self, Self::Ka15 | Self::RetroNano) || self.snow()
    }

    fn q_scale(self, kind: BandKind) -> f32 {
        if (shelf(kind) && (self.snow() || self == Self::Ka15)) || (self == Self::K13 && kind == BandKind::Peaking) { SQRT_2 } else { 1. }
    }

    fn q_range(self, kind: BandKind) -> (u16, u16) {
        match self {
            Self::AirLink => (25, 1599),
            Self::RetroNano => (25, 800),
            // Q 8 is the measured acoustic limit. Its register holds floor(8 * sqrt(2) * 100).
            Self::Melody if shelf(kind) => (10, 1131),
            _ => (10, 1000),
        }
    }

    pub(super) fn limits(self, d: &Device) -> Limits {
        let mut limits = d.limits();
        limits.preamp_db = match self {
            Self::Ja11 | Self::Ka15 | Self::Melody => Span { min: -24., max: 0. },
            Self::K13 => Span { min: -24., max: 12. },
            Self::AirLink => Span { min: -30., max: 6. },
            _ => Span { min: -12., max: 12. },
        };
        // nori has one non-shelf span. The K13's pass filters can go to 10, its peaks to 7.07.
        // Air Link peak limits also depend on frequency. encode() checks the exact range for each band.
        if self == Self::K13 {
            limits.q.min = 0.1 / SQRT_2;
        }
        if self == Self::AirLink {
            limits.q.min = air_link::width(air_link::frequency_register(20000.), 25).min(0.25);
        }
        if self.snow() || self == Self::Ka15 {
            limits.shelf_q = Span { min: 0.1 / SQRT_2, max: if self == Self::Melody { 8. } else { 10. / SQRT_2 } };
        }
        limits
    }

    pub(super) fn preamp(self, db: f32) -> i16 {
        (db * 10.).round() as i16 + self.offset()
    }

    pub(super) fn read_preamp(self, raw: i16, limits: &Limits) -> Option<f32> {
        let db = raw.checked_sub(self.offset())? as f32 / 10.;
        within(limits.preamp_db, db).then_some(db)
    }

    fn q_register(self, hz: u16, kind: BandKind, q: f32) -> Option<u16> {
        if self == Self::AirLink && kind == BandKind::Peaking {
            return air_link::peak_register(hz, q);
        }
        let (min, max) = self.q_range(kind);
        let width = q * self.q_scale(kind) * 100.;
        // Accept an exact inverse of a boundary register, but never silently clip an out-of-range band.
        let upper = if self == Self::Melody && shelf(kind) { 800. * SQRT_2 } else { max as f32 };
        (width >= min as f32 - 0.0002 && width <= upper + 0.0002).then_some(width.round() as u16)
    }

    pub(super) fn encode(self, b: &Band, limits: &Limits) -> Option<[u8; 7]> {
        if !limits.kinds.contains(&b.kind) || !within(limits.freq_hz, b.freq_hz) || !within(limits.gain_db, b.gain_db) {
            return None;
        }
        let code = TYPES.iter().position(|k| *k == b.kind)? as u8;
        let gain = if code >= 3 { 0 } else { (b.gain_db * 10.).floor() as i16 };
        let hz = if self == Self::AirLink { air_link::frequency_register(b.freq_hz) } else { b.freq_hz as u16 };
        let q = self.q_register(hz, b.kind, b.q)?;
        let ([g1, g2], [f1, f2], [q1, q2]) = (gain.to_be_bytes(), hz.to_be_bytes(), q.to_be_bytes());
        Some([g1, g2, f1, f2, q1, q2, code])
    }

    pub(super) fn decode(self, raw: &[u8], limits: &Limits, expected: Option<&Band>) -> Option<Band> {
        let &[g1, g2, f1, f2, q1, q2, code] = raw else { return None };
        let hz = u16::from_be_bytes([f1, f2]);
        let mut q = u16::from_be_bytes([q1, q2]);
        let mut gain_db = i16::from_be_bytes([g1, g2]) as f32 / 10.;
        let kind = if self == Self::AirLink && code == 255 {
            // Unsupported filters (e.g. BAND PASS) are stored with code 255 and play flat.
            gain_db = 0.;
            BandKind::Peaking
        } else {
            *TYPES.get(code as usize)?
        };
        if !limits.kinds.contains(&kind) || !within(limits.freq_hz, hz as f32) || !within(limits.gain_db, gain_db) {
            return None;
        }
        let (min, max) = self.q_range(kind);
        if self == Self::AirLink && q > 0 {
            q = q.max(min);
        }
        if !similar_q(q.clamp(min, max), q) {
            return None;
        }
        // FiiO Q readback may differ by 1 + q/250 hundredths. During verification use the requested Q
        // only for that known drift, and only if every other register matches the one we sent.
        if let Some(band) = expected {
            let bytes = self.encode(band, limits)?;
            let target = u16::from_be_bytes([bytes[4], bytes[5]]);
            if raw[..4] == bytes[..4] && code == bytes[6] && similar_q(target, q) {
                q = target;
            }
        }
        let mut band = Band { kind, freq_hz: hz as f32, gain_db, q: q as f32 / 100. / self.q_scale(kind) };
        if self == Self::AirLink {
            band.freq_hz = air_link::frequency(hz);
            if kind == BandKind::Peaking {
                band.q = air_link::width(hz, q);
            }
        }
        Some(band)
    }

    pub(super) fn round(self, d: &Device, mut curve: Curve) -> Option<Curve> {
        let limits = self.limits(d);
        if !within(limits.preamp_db, curve.preamp_db) || curve.bands.len() > d.bands as usize {
            return None;
        }
        // A fractional preamp resets the KA15. Round toward quieter levels, including on 0.1 dB devices.
        let scale = if self.whole_preamp() { 1. } else { 10. };
        curve.preamp_db = (curve.preamp_db * scale).floor() / scale + 0.;
        curve.bands.resize(d.bands as usize, Band { kind: BandKind::Peaking, freq_hz: 100., gain_db: 0., q: 1. });
        for band in &mut curve.bands {
            *band = self.decode(&self.encode(band, &limits)?, &limits, None)?;
        }
        // The Air Link clips between bands. Cuts make room for the boosts that follow.
        if self == Self::AirLink {
            curve.bands.sort_by_key(|b| if b.gain_db < 0. { 0 } else if b.gain_db == 0. { 1 } else { 2 });
        }
        Some(curve)
    }
}

pub(super) fn same(a: &Curve, b: &Curve) -> bool {
    a.preamp_db == b.preamp_db && a.bands.len() == b.bands.len() && a.bands.iter().zip(&b.bands).all(|(a, b)| {
        a.kind == b.kind && a.freq_hz == b.freq_hz && a.gain_db == b.gain_db && a.q == b.q
    })
}
