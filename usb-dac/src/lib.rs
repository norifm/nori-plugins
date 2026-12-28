//! Hardware equalizers for USB audio outputs. Each protocol owns its reports and rounding.
//! See NOTICE for the upstream drivers, device records and captures.

pub mod controls;
pub mod devices;
pub mod fiio;
pub mod fosi;
pub mod ktmicro;
pub mod moondrop;
pub mod walkplay;

use nori_plugin_sdk::onboard_eq::{BandKind, Curve};

#[cfg(target_arch = "wasm32")]
mod plugin;

// The simulated DAC of examples/ names the crate as a program does.
#[cfg(test)]
extern crate self as usb_dac;

/// A DAC's HID interface: a report and the one it answers with.
pub trait Link {
    fn ask(&mut self, report: &[u8]) -> Result<Vec<u8>, String> {
        self.send(report)?;
        self.receive(1_000)
    }

    fn send(&mut self, _report: &[u8]) -> Result<(), String> {
        Err("output reports unavailable".into())
    }

    fn receive(&mut self, _timeout_ms: u32) -> Result<Vec<u8>, String> {
        Err("input reports unavailable".into())
    }

    fn get_report(&mut self, _feature: bool, _id: u8, _size: u16) -> Result<Vec<u8>, String> {
        Err("control reports unavailable".into())
    }

    fn wait(&mut self, _ms: u32) -> Result<(), String> {
        Ok(())
    }

    /// The listener's chosen user bank, or the bank verified at the start of this save.
    fn target(&self) -> Option<u8> {
        None
    }
    fn explicit(&self) -> bool {
        false
    }

    /// The curve to compare against while checking a write.
    fn expected(&self) -> Option<&Curve> {
        None
    }

    /// This read found a firmware, mode or setting that blocks a save.
    fn read_only(&mut self) {}
    fn restarting(&mut self) {}
}

/// The curve a DAC plays, and the preset or bank it is in.
#[derive(Debug, Clone)]
pub struct Active {
    pub curve: Curve,
    pub slot: Option<u8>,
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
