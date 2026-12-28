//! Regression checks against the original KA15 captures, including the exact sequence bytes.
//! Exercise the write and store reports separately from the slot checks in fiio::write and fiio::store.

use nori_plugin_sdk::onboard_eq::{Band, BandKind, Curve, Saving};

use crate::{devices::device, fiio, Link};

const USER1: u8 = 7;

fn saving() -> Saving {
    fiio::saving(device("ka15").unwrap(), Some(USER1)).unwrap()
}

fn rounded(curve: Curve) -> Option<Curve> {
    fiio::rounded(device("ka15").unwrap(), curve)
}

fn write(link: &mut dyn Link, curve: &Curve) -> Result<(), String> {
    let d = device("ka15").unwrap();
    let m = fiio::model(d);
    m.apply(d, link, &m.plan(d, curve).ok_or("invalid KA15 curve")?)
}

fn store(link: &mut dyn Link) -> Result<(), String> {
    fiio::Model::Ka15.commit(link, USER1)
}

#[cfg(test)]
#[path = "../examples/ka15/dac.rs"]
mod dac;

#[cfg(test)]
mod tests {
    use super::dac::Ka15;
    use super::*;
    use crate::captured::{hex, Replies};

    /// Contour's four saves to USER1: the curve it was given, then its reports, each with the DAC's reply.
    fn saves() -> Vec<(Curve, Vec<Vec<u8>>)> {
        let case = |case: &str| {
            let mut lines = case.lines().skip(1);
            let given: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
            let band = |b: &serde_json::Value| {
                let value = |k: &str| b[k].as_f64().unwrap() as f32;
                let kind = match b["type"].as_str().unwrap() {
                    "PK" | "PEAK" => BandKind::Peaking,
                    "LS" => BandKind::LowShelf,
                    "HS" => BandKind::HighShelf,
                    other => panic!("{other}"),
                };
                Band { kind, freq_hz: value("freq"), gain_db: value("gain"), q: value("q") }
            };
            let curve = Curve { bands: given["bands"].as_array().unwrap().iter().map(band).collect(), preamp_db: given["preamp"].as_f64().unwrap() as f32 };
            (curve, lines.map(hex).collect())
        };
        include_str!("../captures/ka15-saves.txt").split("# ").skip(1).map(case).collect()
    }

    fn same(a: &Curve, b: &Curve) -> bool {
        format!("{a:?}") == format!("{b:?}")
    }

    #[test]
    fn each_save_sends_the_very_reports_that_worked() {
        let saves = saves();
        assert_eq!(saves.len(), 4);
        for (given, log) in saves {
            let curve = rounded(given).unwrap();
            let (sent, replies): (Vec<_>, Vec<_>) = log.chunks(2).map(|c| (c[0].clone(), c[1].clone())).unzip();
            let mut link = Replies::new(replies.clone());
            write(&mut link, &curve).unwrap();
            store(&mut link).unwrap();
            assert_eq!(link.asked, sent);
            // A damaged reply to any of them ends it there.
            for n in 0..sent.len() {
                let mut damaged = replies.clone();
                damaged[n][if n + 1 == sent.len() { 2 } else { 7 }] ^= 1;
                let mut link = Replies::new(damaged);
                let done = write(&mut link, &curve).and_then(|()| store(&mut link));
                assert!(done.is_err() && link.asked.len() == n + 1, "{n}");
            }
        }
    }

    #[test]
    fn a_curve_saved_reads_back_as_it_was_rounded() {
        let ka15 = device("ka15").unwrap();
        for (given, _) in saves() {
            let mut dac = Ka15::captured();
            let curve = rounded(given).unwrap();
            write(&mut dac, &curve).unwrap();
            assert!(same(&ka15.read(&mut dac).unwrap().curve, &curve));
            assert_ne!(dac.stored(dac.slot()), Some(dac.plays()), "only played so far");
            store(&mut dac).unwrap();
            assert_eq!(dac.stored(USER1), Some(dac.plays()));
            dac.press(8);
            assert_eq!(ka15.read(&mut dac).unwrap().slot, Some(8), "its button is seen");
        }
    }

    #[test]
    fn pressing_the_button_cancels_the_pending_write_or_store() {
        struct Session(Ka15);

        impl Link for Session {
            fn target(&self) -> Option<u8> { Some(USER1) }

            fn ask(&mut self, report: &[u8]) -> Result<Vec<u8>, String> {
                self.0.ask(report)
            }
        }

        let d = device("ka15").unwrap();
        let curve = rounded(saves().remove(0).0).unwrap();
        let mut session = Session(Ka15::captured());
        session.0.press(8);
        let before = session.0.plays();
        assert!(fiio::write(d, &mut session, &curve).is_err());
        assert_eq!(session.0.plays(), before);
        session.0.press(USER1);
        fiio::write(d, &mut session, &curve).unwrap();
        session.0.press(8);
        assert!(fiio::store(d, &mut session, &curve).is_err());
        assert_eq!(session.0.stored(8), None);
    }

    #[test]
    fn every_corner_of_the_limits_can_be_held() {
        let l = saving().limits;
        let corners = [
            (BandKind::Peaking, l.freq_hz.min, l.gain_db.min, l.q.min),
            (BandKind::Peaking, l.freq_hz.max, l.gain_db.max, l.q.max),
            (BandKind::LowShelf, l.freq_hz.min, l.gain_db.max, l.shelf_q.max),
            (BandKind::HighShelf, l.freq_hz.max, l.gain_db.min, l.shelf_q.min),
        ];
        for preamp_db in [l.preamp_db.min, l.preamp_db.max] {
            let bands = corners.map(|(kind, freq_hz, gain_db, q)| Band { kind, freq_hz, gain_db, q }).to_vec();
            let curve = rounded(Curve { bands, preamp_db }).expect("within the limits");
            assert_eq!(curve.bands.len(), 10);
            assert!(same(&rounded(curve.clone()).unwrap(), &curve), "rounding again changes nothing");
        }
    }

    #[test]
    fn nothing_out_of_reach_or_inexact_is_ever_sent() {
        let good = rounded(saves().remove(0).0).unwrap();
        let bad = |change: &dyn Fn(&mut Curve)| {
            let mut c = good.clone();
            change(&mut c);
            let mut dac = Ka15::captured();
            assert!(write(&mut dac, &c).is_err());
            assert_eq!(dac.asked(), 0);
        };
        for gain in [f32::NAN, -12.1, 12.1, 0.01] {
            bad(&|c| c.bands[0].gain_db = gain);
        }
        // A fraction of a decibel of pre-amp resets the DAC.
        bad(&|c| c.preamp_db = -3.5);
        bad(&|c| c.preamp_db = 1.);
        bad(&|c| c.bands[0].kind = BandKind::Notch);
        bad(&|c| c.bands[0].q = 11.);
        bad(&|c| c.bands[0].freq_hz = 100.5);
        bad(&|c| c.bands.truncate(9));
        assert_eq!(rounded(Curve { preamp_db: -4.5, ..good.clone() }).unwrap().preamp_db, -5.);
        assert!(rounded(Curve { bands: vec![good.bands[0]; 11], ..good }).is_none());
    }
}
