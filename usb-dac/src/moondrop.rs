//! Native Moondrop protocols. The older cables store a Custom bank of Q22
//! biquads for five rates. The newer DACs use Q30 and Q8.8 registers.
//! Adapted from Contour's Moondrop and MoondropGen1 families (see NOTICE).

use crate::{devices::Device, Active, Link};
use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve, Saving, Span};
use nori_plugin_sdk::UsbFilter;

mod cable;
mod native;
pub mod settings;
#[cfg(test)]
mod tests;

pub use cable::{read_custom, select_custom};

const DUSK: u16 = 0x1499;
const MAY: u16 = 0x1497;
const MINI: u16 = 0x98d4;
const DAWN: u16 = 0x011d;

pub const fn filter(d: &Device) -> UsbFilter {
    if matches!(d.product, DUSK | MAY) {
        cable::filter(d)
    } else {
        native::filter(d)
    }
}

pub fn slot(d: &Device, slot: u8) -> String {
    let labels: &[&str] = match d.product {
        MAY => &["Custom EQ", "Standard", "Bass Head", "Reference", "No Bass", "Harman Style"],
        DUSK => &["Custom EQ", "DUSK-Default", "DUSK-V", "DUSK-Harman", "DUSK-Bass+", "DUSK-Diffuse-Tilted"],
        MINI if slot == 7 => return "Custom EQ".into(),
        MINI => &["Default", "Bass Enhance", "Bass Enhance+", "Space", "Treble Enhance"],
        DAWN if matches!(slot, 7 | 9) => return format!("PEQ {slot}"),
        _ => &[],
    };
    labels.get(slot as usize).map_or_else(|| slot.to_string(), |s| s.to_string())
}

pub fn saving(d: &Device, slot: Option<u8>) -> Option<Saving> {
    let mut limits = d.limits();
    let preamp_min = match (d.product, slot?) {
        (DUSK | MAY, 0) => {
            // The wire representation of the minimum 0.2 is exactly 51/256.
            limits.q.min = 51. / 256.;
            limits.shelf_q.min = limits.q.min;
            0.
        }
        (MINI, 7) | (DAWN, 7 | 9) => -30.,
        _ => return None,
    };
    if d.product != DAWN {
        limits.kinds.extend([BandKind::LowShelfSlope, BandKind::HighShelfSlope]);
    }
    limits.preamp_db = Span { min: preamp_min, max: 0. };
    // A cable can stay on the old USB enumeration for 650 ms after commit.
    let settle_ms = if d.restarts { 1500 } else { d.settle_ms };
    Some(Saving { limits, settle_ms, restarts: d.restarts })
}

/// A shelf entered as Q needs the equivalent RBJ slope on a coefficient-driven device.
fn as_slope(b: &mut Band) {
    b.kind = match b.kind {
        BandKind::LowShelf => BandKind::LowShelfSlope,
        BandKind::HighShelf => BandKind::HighShelfSlope,
        _ => return,
    };
    let a = 10_f32.powf(b.gain_db / 40.);
    b.q = 1. / (1. + (1. / (b.q * b.q) - 2.) / (a + 1. / a));
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Active, String> {
    if matches!(d.product, DUSK | MAY) {
        cable::read(d, link)
    } else {
        native::read(d, link)
    }
}

pub fn rounded(d: &Device, curve: Curve) -> Option<Curve> {
    if matches!(d.product, DUSK | MAY) {
        cable::rounded(d, curve)
    } else {
        native::rounded(d, curve)
    }
}

pub fn write(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    if matches!(d.product, DUSK | MAY) {
        cable::write(d, link, curve)
    } else {
        native::write(d, link, curve)
    }
}

pub fn store(d: &Device, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    if matches!(d.product, DUSK | MAY) {
        cable::store(link)
    } else {
        native::store(d, link, curve)
    }
}
