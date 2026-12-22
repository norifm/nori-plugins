//! The DACs the plugin knows: how each is found, and what its reports look like. From Contour's device
//! records (devices/*.json).

use crate::{fiio, walkplay, Active, Link};

/// A DAC's protocol, and what differs between its models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    WalkPlay(walkplay::Quirks),
    Fiio(fiio::Quirks),
}

pub struct Device {
    /// The plugin's key for it.
    pub id: &'static str,
    pub name: &'static str,
    /// Its audio output's name in the system.
    pub output: &'static str,
    pub vendor: u16,
    pub product: u16,
    /// The HID interface its reports go to.
    pub interface: u8,
    pub bands: u8,
    pub protocol: Protocol,
}

const fn walkplay(id: &'static str, name: &'static str, output: &'static str, product: u16, interface: u8, bands: u8, quirks: walkplay::Quirks) -> Device {
    Device { id, name, output, vendor: 0x3302, product, interface, bands, protocol: Protocol::WalkPlay(quirks) }
}

const fn fiio(id: &'static str, name: &'static str, output: &'static str, product: u16, interface: u8, bands: u8, quirks: fiio::Quirks) -> Device {
    Device { id, name, output, vendor: 0x2972, product, interface, bands, protocol: Protocol::Fiio(quirks) }
}

pub const DEVICES: [Device; 9] = [
    walkplay("protocol-micro", "CrinEar Protocol Micro", "Protocol Micro", 0xc20f, 3, 8, walkplay::Quirks::MICRO),
    walkplay("protocol-max", "CrinEar Protocol Max", "Protocol Max", 0x43cc, 0, 10, walkplay::Quirks::MAX),
    walkplay("black-pearl", "TRN Black Pearl", "TE-C", 0x43e8, 0, 10, walkplay::Quirks::BLACK_PEARL),
    walkplay("space-2", "TANCHJIM SPACE II", "TANCHJIM-SPACE II", 0x4381, 0, 10, walkplay::Quirks::BLACK_PEARL),
    walkplay("echo-a", "Moondrop Echo-A", "ECHO-A", 0x12c5, 3, 8, walkplay::Quirks::ECHO_A),
    walkplay("ember-01", "AFUL EMBER-01", "AFUL EMBER-01", 0x44d9, 0, 10, walkplay::Quirks::EMBER_01),
    fiio("ka15", "FiiO KA15", "FIIO KA15", 0x0104, 0, 10, fiio::Quirks::KA15),
    fiio("ja11", "FiiO JadeAudio JA11", "JadeAudio JA11", 0x0102, 2, 5, fiio::Quirks::JA11),
    fiio("k13-r2r", "FiiO K13 R2R", "FIIO K13 R2R", 0x0120, 3, 10, fiio::Quirks::K13),
];

pub fn device(id: &str) -> Option<&'static Device> {
    DEVICES.iter().find(|d| d.id == id)
}

impl Device {
    /// The curve it plays now, a report per band. An error, never a guess, for anything that doesn't add up.
    pub fn read(&self, link: &mut dyn Link) -> Result<Active, String> {
        let asks = match self.protocol {
            Protocol::WalkPlay(_) => walkplay::reads(self.bands),
            Protocol::Fiio(q) => fiio::reads(q, self.bands),
        };
        let replies = asks.iter().map(|r| link.ask(r)).collect::<Result<Vec<_>, _>>()?;
        let active = match self.protocol {
            Protocol::WalkPlay(q) => walkplay::active(q, self.bands, &replies),
            Protocol::Fiio(q) => fiio::active(q, self.bands, &replies),
        };
        active.ok_or_else(|| "a reply doesn't add up".into())
    }

    /// Slot `slot` as its maker calls it.
    pub fn slot(&self, slot: u8) -> String {
        match self.protocol {
            Protocol::Fiio(q) => fiio::slot(q, slot).map_or_else(|| slot.to_string(), Into::into),
            Protocol::WalkPlay(_) => slot.to_string(),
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
        assert_eq!((named("ka15", 7), named("ka15", 4), named("k13-r2r", 161), named("ja11", 3)), ("USER1".into(), "R&B".into(), "USER2".into(), "USER1".into()));
        assert_eq!(named("ka15", 77), "77");
    }
}
