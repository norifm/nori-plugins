//! The equalizers some USB DACs store themselves, in nori. Each family has its protocol (walkplay.rs,
//! fiio.rs); only the FiiO KA15's USER1 is saved to (ka15.rs), whose reports match a capture of a save
//! that worked. The protocols and captures come from Contour; see NOTICE.

pub mod devices;
pub mod fiio;
pub mod ka15;
pub mod walkplay;

use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve};

#[cfg(target_arch = "wasm32")]
mod plugin;

// The simulated DAC of examples/ names the crate as a program does.
#[cfg(test)]
extern crate self as usb_dac;

/// A DAC's HID interface: a report and the one it answers with.
pub trait Link {
    fn ask(&mut self, report: &[u8]) -> Result<Vec<u8>, String>;
}

/// The curve a DAC plays, and the preset or bank it is in.
#[derive(Debug, Clone)]
pub struct Active {
    pub curve: Curve,
    pub slot: Option<u8>,
}

/// `bands` as a curve, when every value is one a DAC could play: anything else is a misread.
fn curve(bands: Vec<Band>, preamp_db: f32) -> Option<Curve> {
    let plays = |b: &Band| (20.0..=20000.).contains(&b.freq_hz) && (0.09..=10.05).contains(&b.q) && b.gain_db.abs() <= 12.;
    bands.iter().all(plays).then_some(Curve { bands, preamp_db })
}

fn shelf(kind: BandKind) -> bool {
    matches!(kind, BandKind::LowShelf | BandKind::HighShelf)
}

#[cfg(test)]
pub(crate) mod captured {
    pub fn hex(line: &str) -> Vec<u8> {
        let digits: Vec<u8> = line.bytes().filter(|b| *b != b' ').collect();
        digits.chunks(2).map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap()).collect()
    }

    /// A log's replies, from its name on.
    pub fn active_eq(log: &str) -> Vec<Vec<u8>> {
        let all = include_str!("../captures/active-eq.txt");
        let of = all.split("# ").find(|l| l.starts_with(log)).unwrap_or_else(|| panic!("no capture {log}"));
        of.lines().skip(1).map(hex).collect()
    }

    /// A DAC that answers each report with the next reply captured, and notes what it was asked.
    pub struct Replies {
        pub replies: std::vec::IntoIter<Vec<u8>>,
        pub asked: Vec<Vec<u8>>,
    }

    impl Replies {
        pub fn new(replies: Vec<Vec<u8>>) -> Replies {
            Replies { replies: replies.into_iter(), asked: Vec::new() }
        }
    }

    impl crate::Link for Replies {
        fn ask(&mut self, report: &[u8]) -> Result<Vec<u8>, String> {
            self.asked.push(report.to_vec());
            self.replies.next().ok_or("silent".into())
        }
    }
}
