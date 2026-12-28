use super::*;
use crate::{captured::hex, devices::device};

const JM12: &str = include_str!("../../captures/ktmicro/jm12-eq-hs.txt");
const AD1: &str = include_str!("../../captures/ktmicro/ad1-eq-type-pk.txt");
const CHU: &str = include_str!("../../captures/ktmicro/chu2-dsp-eq-five-bands.txt");
const GAIN: &str = include_str!("../../captures/ktmicro/jm12-setting-global-gain-8.txt");

/// Each capture ends with an unacknowledged SAVE. Compare every request, including the
/// preflight reads, so a change to an unrelated register cannot hide behind a good readback.
struct Replay<'a> {
    lines: std::str::Lines<'a>,
    restarting: bool,
    readonly: bool,
}

impl<'a> Replay<'a> {
    fn new(log: &'a str) -> Self {
        Self { lines: log.lines(), restarting: false, readonly: false }
    }

    fn next(&mut self, prefix: &str) -> Vec<u8> {
        hex(self.lines.next().unwrap().strip_prefix(prefix).unwrap())
    }
}

impl Link for Replay<'_> {
    fn send(&mut self, report: &[u8]) -> Result<(), String> {
        assert_eq!(report, self.next("TX "));
        Ok(())
    }

    fn ask(&mut self, report: &[u8]) -> Result<Vec<u8>, String> {
        self.send(report)?;
        Ok(self.next("RX "))
    }

    fn restarting(&mut self) {
        self.restarting = true;
    }

    fn read_only(&mut self) {
        self.readonly = true;
    }
}

fn band(kind: BandKind, freq_hz: f32, gain_db: f32, q: f32) -> Band {
    Band { kind, freq_hz, gain_db, q }
}

fn profile(bands: Vec<Band>) -> Curve {
    Curve { preamp_db: 0., bands }
}

#[test]
fn three_bench_profiles_reproduce_every_report_up_to_and_including_save() {
    // The corresponding profiles from Contour bench/proven/{jm12,ad1,chu2-dsp}.
    use BandKind::*;
    let five = vec![
        band(LowShelf, 80., 4., 0.71),
        band(Peaking, 300., -4., 1.4),
        band(Peaking, 1200., 4., 3.),
        band(Peaking, 4000., -5., 6.),
        band(HighShelf, 10000., 3., 1.),
    ];
    for (id, log, bands) in [
        ("jcally-jm12", JM12, vec![band(HighShelf, 1000., 3., 1.)]),
        ("kiwi-ears-ad1", AD1, vec![band(Peaking, 1000., 3., 1.)]),
        ("moondrop-chu-ii-dsp", CHU, five),
    ] {
        let d = device(id).unwrap();
        let mut dac = Replay::new(log);
        let curve = d.rounded(profile(bands)).unwrap();
        d.write(&mut dac, &curve).unwrap();
        assert_eq!(dac.lines.clone().count(), 1, "{id} must defer SAVE to the store phase");
        d.store(&mut dac, &curve).unwrap();
        assert!(dac.lines.next().is_none());
    }
}

#[test]
fn read_converts_register_hz_to_the_playing_frequency_only_where_needed() {
    use BandKind::*;
    for (id, log, first) in [
        ("jcally-jm12", JM12, band(Peaking, 20000., -12., 10.)),
        ("kiwi-ears-ad1", AD1, band(LowShelf, 1000., 3., 1.)),
        ("moondrop-chu-ii-dsp", CHU, band(LowShelf, 60., 6., 0.7)),
    ] {
        let mut dac = Replay::new(log);
        let active = device(id).unwrap().read(&mut dac).unwrap();
        assert!(!dac.readonly);
        assert_eq!(active.curve.bands.len(), 5);
        let b = &active.curve.bands[0];
        assert_eq!((b.kind, b.freq_hz, b.gain_db, b.q), (first.kind, first.freq_hz, first.gain_db, first.q));
        assert_eq!(dac.next("TX ")[5], WRITE);
    }
}

#[test]
fn jm12_gain_steps_are_one_based_on_the_wire_and_only_change_analog_gain() {
    let d = device("jcally-jm12").unwrap();
    let mut dac = Replay::new(GAIN);
    assert_eq!(d.settings(&mut dac).unwrap(), [("kt_eq", 1), ("kt_gain", 8)]);
    let mut dac = Replay::new(GAIN);
    d.apply(&mut dac, "kt_gain", 7).unwrap();
    assert!(dac.restarting);
    assert!(dac.lines.next().is_none());
    for invalid in [-1, 8, 15] {
        let mut dac = Replay::new(GAIN);
        assert!(d.apply(&mut dac, "kt_gain", invalid).is_err());
        assert!(!dac.restarting);
        assert!(dac.lines.clone().count() >= 3);
    }
}

#[test]
fn a_rejected_register_stops_the_write_without_a_save_or_a_retry() {
    let d = device("jcally-jm12").unwrap();
    let curve = d.rounded(profile(vec![band(BandKind::HighShelf, 1000., 3., 1.)])).unwrap();
    let denied = JM12.replacen("RX 4b 26 00 00 00 57 00 03", "RX 4b 26 00 00 00 57 00 00", 1);
    let mut dac = Replay::new(&denied);
    assert!(d.write(&mut dac, &curve).is_err());
    assert_eq!(dac.next("TX ")[1], 0x27);

    let denied = GAIN.replacen("RX 4b 3b 00 00 00 57 00 03", "RX 4b 3b 00 00 00 57 00 00", 1);
    let mut dac = Replay::new(&denied);
    assert!(d.apply(&mut dac, "kt_gain", 7).is_err());
    assert!(!dac.restarting);
    assert_eq!(dac.next("TX "), SAVE);
}

#[test]
fn unconfirmed_channel_layout_with_nonzero_secondary_gain_disables_writes() {
    let d = device("jcally-jm12").unwrap();
    // The JM12 reports 0x02 in the unused channel. Only a valid single-DAC flag makes this safe.
    let malformed = JM12.replacen("RX 4b 01", "RX 4b 02", 1);
    let mut dac = Replay::new(&malformed);
    d.read(&mut dac).unwrap();
    assert!(dac.readonly);
    let mut dac = Replay::new(&malformed);
    let curve = d.rounded(profile(vec![])).unwrap();
    assert!(d.write(&mut dac, &curve).is_err());
    assert_eq!(dac.next("TX ")[1], 0x26);
}

#[test]
fn unsupported_curves_are_rejected_before_usb_access() {
    let d = device("jcally-jm12").unwrap();
    let peak = band(BandKind::Peaking, 1000., 3., 1.);
    for curve in [
        Curve { preamp_db: -1., bands: vec![peak.clone()] },
        profile(vec![peak.clone(); 6]),
        profile(vec![band(BandKind::HighShelf, 80., 6.1, 0.71)]),
        profile(vec![band(BandKind::LowShelf, 80., 3., 1.1)]),
        profile(vec![band(BandKind::Peaking, f32::NAN, 1., 1.)]),
        profile(vec![band(BandKind::LowPass, 80., 0., 1.)]),
    ] {
        assert!(d.rounded(curve.clone()).is_none());
        assert!(d.write(&mut Replay::new(""), &curve).is_err());
    }
}
