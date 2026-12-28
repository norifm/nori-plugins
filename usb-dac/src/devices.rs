//! Model information shared by the USB filters, output matching and EQ protocols.

use crate::{fiio, fosi, ktmicro, moondrop, walkplay, Active, Link};
use nori_plugin_sdk::onboard_eq::{BandKind, Curve, Limits, Saving, Span};
use nori_plugin_sdk::UsbFilter;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    WalkPlay,
    Fiio,
    KtMicro,
    Moondrop,
    MoondropGen1,
    Fosi,
}

#[derive(Debug, Clone, Copy)]
pub struct Device {
    pub id: &'static str,
    pub key: &'static str,
    pub name: &'static str,
    pub family: Family,
    pub outputs: &'static [&'static str],
    pub usb_names: &'static [&'static str],
    pub read_only: bool,
    pub vendor: u16,
    pub product: u16,
    pub interface: u8,
    pub bands: u8,
    pub gap_ms: u32,
    pub settle_ms: u32,
    pub restarts: bool,
    pub auto_commit: bool,
    freq: (f32, f32),
    gain: (f32, f32),
    q: (f32, f32),
    shelf_q: (f32, f32),
    kinds: &'static [BandKind],
}

include!("catalog.rs");

pub fn device(id: &str) -> Option<&'static Device> {
    DEVICES.iter().find(|d| d.id == id || d.key == id)
}

// Keep the choice of protocol in one place. A USB ID alone is not enough to pick one.
macro_rules! dispatch {
    ($d:expr, $($method:ident)::+ $(, $arg:expr)*) => {
        match $d.family {
            Family::WalkPlay => walkplay::$($method)::+($d $(, $arg)*),
            Family::Fiio => fiio::$($method)::+($d $(, $arg)*),
            Family::KtMicro => ktmicro::$($method)::+($d $(, $arg)*),
            Family::Moondrop | Family::MoondropGen1 => moondrop::$($method)::+($d $(, $arg)*),
            Family::Fosi => fosi::$($method)::+($d $(, $arg)*),
        }
    };
}

impl Device {
    pub fn limits(&self) -> Limits {
        let span = |(min, max)| Span { min, max };
        Limits {
            bands: self.bands,
            kinds: self.kinds.to_vec(),
            freq_hz: span(self.freq),
            gain_db: span(self.gain),
            q: span(self.q),
            shelf_q: span(self.shelf_q),
            preamp_db: span((0., 0.)),
        }
    }

    pub fn matches(&self, vendor: u16, product: u16, name: &str) -> bool {
        (self.vendor, self.product) == (vendor, product) && (self.usb_names.is_empty() || self.usb_names.contains(&name))
    }

    pub fn read(&self, link: &mut dyn Link) -> Result<Active, String> {
        dispatch!(self, read, link)
    }

    pub const fn filter(&self) -> UsbFilter {
        let f = dispatch!(self, filter);
        let (queries, controls) = dispatch!(self, settings::reports);
        let sequence = f.stores.len() > 1 && matches!(self.family, Family::WalkPlay | Family::Moondrop);
        UsbFilter { queries, controls, sequence, ..f }
    }

    pub fn saving(&self, slot: Option<u8>) -> Option<Saving> {
        dispatch!(self, saving, slot)
    }

    pub fn rounded(&self, curve: Curve) -> Option<Curve> {
        dispatch!(self, rounded, curve)
    }

    pub fn write(&self, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
        dispatch!(self, write, link, curve)
    }

    pub fn store(&self, link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
        dispatch!(self, store, link, curve)
    }

    pub fn settings(&self, link: &mut dyn Link) -> Result<Vec<(&'static str, i32)>, String> {
        dispatch!(self, settings::read, link)
    }

    pub fn apply(&self, link: &mut dyn Link, id: &str, value: i32) -> Result<(), String> {
        dispatch!(self, settings::apply, link, id, value)
    }

    pub fn destination(&self, choice: u8) -> Option<u8> {
        match self.family {
            Family::Fiio => fiio::destination(self, choice),
            Family::Fosi => fosi::destination(self, choice),
            Family::MoondropGen1 if choice == 1 => Some(0),
            _ => None,
        }
    }

    pub fn slot(&self, slot: u8) -> String {
        match self.family {
            Family::Fiio => fiio::slot(self, slot),
            Family::Moondrop | Family::MoondropGen1 => crate::moondrop::slot(self, slot),
            Family::Fosi => crate::fosi::slot(self, slot),
            _ => slot.to_string(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::captured::{active_eq, Replies};
    use nori_plugin_sdk::onboard_eq::Curve;

    fn active(c: &Curve) -> bool {
        c.preamp_db != 0. || c.bands.iter().any(|b| b.gain_db != 0.)
    }

    /// The last read of each of Contour's bench logs, but the JA11's, whose is from before its write.
    #[test]
    fn every_dac_reads_as_captured() {
        for (id, log, slot, preamp) in [
            ("protocol-max", "max/", None, None),
            ("black-pearl", "trn/", None, None),
            ("space-2", "space-2/", None, None),
            ("echo-a", "echo-a/", None, None),
            ("ember-01", "ember-01/", None, None),
            ("ka15", "ka15/", Some(7), Some(-5.)),
            ("ja11", "ja11/", Some(3), Some(0.)),
            ("k13-r2r", "k13-r2r/", Some(160), None),
        ] {
            let d = device(id).unwrap();
            let mut dac = Replies::new(active_eq(log));
            let a = d.read(&mut dac).unwrap_or_else(|e| panic!("{id}: {e}"));
            assert_eq!(dac.replies.len(), 0, "{id}: every reply was asked for");
            assert_eq!(a.curve.bands.len(), d.bands as usize, "{id}");
            assert_eq!(active(&a.curve), id != "ja11", "{id}");
            if let Some(slot) = slot {
                assert_eq!(a.slot, Some(slot), "{id}");
            }
            if let Some(preamp) = preamp {
                assert_eq!(a.curve.preamp_db, preamp, "{id}");
            }
            let q = |n: usize| a.curve.bands[n].q;
            match id {
                "protocol-max" | "black-pearl" => assert!((q(0) - 0.71).abs() < 0.01, "{id}"),
                "k13-r2r" => assert!((q(2) - 1.).abs() < 0.01),
                "ember-01" => assert_eq!(a.curve.bands[0].gain_db, -8.),
                "ka15" => assert_eq!(a.curve.bands[5].gain_db, -6.4),
                _ => {}
            }
        }
    }

    #[test]
    fn a_silent_dac_or_a_short_reply_is_an_error() {
        let d = device("ka15").unwrap();
        let replies = active_eq("ka15/");
        assert!(d.read(&mut Replies::new(replies[..5].to_vec())).is_err());
        let mut short = replies;
        short[4].pop();
        assert!(d.read(&mut Replies::new(short)).is_err());
    }

    #[test]
    fn slots_go_by_their_makers_names() {
        let named = |id: &str, slot| device(id).unwrap().slot(slot);
        assert_eq!(
            (named("ka15", 7), named("ka15", 4), named("k13-r2r", 161), named("ja11", 3)),
            ("USER1".into(), "R&B".into(), "USER2".into(), "USER1".into())
        );
        assert_eq!(named("ka15", 77), "77");
    }
}

#[cfg(test)]
mod catalog_tests {
    use super::*;
    use nori_plugin_sdk::onboard_eq::Band;

    #[test]
    fn every_primary_model_can_preview_a_writable_peak() {
        assert_eq!((MODELS, FILTER_INDEX.len()), (33, 37));
        let peak = Band { kind: BandKind::Peaking, freq_hz: 1000., q: 1., gain_db: -3. };
        for d in &DEVICES[..MODELS] {
            let slot = match d.family {
                Family::Fiio | Family::Fosi | Family::MoondropGen1 => d.destination(1),
                Family::Moondrop => Some(7),
                _ => None,
            };
            assert!(d.saving(slot).is_some() && !d.filter().writes.is_empty(), "{}", d.key);
            let draft = Curve { preamp_db: 0., bands: vec![peak.clone()] };
            assert!(d.rounded(draft).is_some(), "{}", d.key);
        }
    }

    #[test]
    fn each_usb_identity_matches_one_driver_and_one_equivalent_filter() {
        for d in &DEVICES {
            let matching = DEVICES.iter().filter(|v| v.matches(d.vendor, d.product, d.outputs[0]));
            assert_eq!(matching.map(|v| v.key).collect::<Vec<_>>(), [d.key]);
            if !d.usb_names.is_empty() {
                assert!(!d.matches(d.vendor, d.product, "unknown"));
            }
            let mut filters = FILTER_INDEX.iter().map(|&i| &DEVICES[i]).filter(|v| (v.vendor, v.product) == (d.vendor, d.product));
            let registered = filters.next().unwrap();
            assert!(filters.next().is_none());
            let (a, b) = (d.filter(), registered.filter());
            assert_eq!(
                (d.interface, a.reads, a.writes, a.stores, a.queries, a.controls),
                (registered.interface, b.reads, b.writes, b.stores, b.queries, b.controls)
            );
            if d.read_only {
                assert!(a.writes.is_empty() && a.controls.is_empty());
            }
        }
        let allegro = device("kiwi-ears-allegro-mini").unwrap();
        assert!(allegro.matches(allegro.vendor, allegro.product, "Kiwi Ears Allegro Mini"));
    }
}
