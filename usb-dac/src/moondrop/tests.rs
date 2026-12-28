use super::*;
use crate::{captured::hex, devices::device};

fn capture(lines: &str, size: usize) -> Vec<Vec<u8>> {
    lines
        .lines()
        .map(|line| {
            let mut r = hex(line);
            r.resize(size, 0);
            r
        })
        .collect()
}

struct Cable {
    slot: u8,
    bands: Vec<Vec<u8>>,
    last: Vec<u8>,
    writes: Vec<Vec<u8>>,
    explicit: bool,
}

impl Cable {
    fn new() -> Self {
        // Contour bench/proven/moondrop-dusk/eq-hs-edge-low.log, recovered Custom bank.
        let mut bands = capture(include_str!("../../captures/moondrop/dusk-read.txt"), 62);
        let last = bands.remove(0);
        Self { slot: 0, bands, last, writes: Vec::new(), explicit: false }
    }
}

impl Link for Cable {
    fn send(&mut self, r: &[u8]) -> Result<(), String> {
        assert_eq!(r.len(), 62);
        assert_eq!(&r[6..10], &[0, 0x23, 0x2d, 0xb3]);
        self.last = r.to_vec();
        if r[5] == 0 {
            self.writes.push(r.to_vec());
            if r[4] == 0x5a {
                self.slot = r[14];
            }
        }
        Ok(())
    }

    fn get_report(&mut self, feature: bool, id: u8, size: u16) -> Result<Vec<u8>, String> {
        assert_eq!((feature, id, size), (false, 1, 62));
        let mut reply = self.last.clone();
        if reply[4] == 0xdd {
            return Ok(self.bands[reply[10] as usize - 1].clone());
        }
        if reply[4] == 0x5a {
            reply[14] = self.slot;
        }
        reply[5] |= 0x80;
        Ok(reply)
    }

    fn target(&self) -> Option<u8> {
        Some(0)
    }
    fn explicit(&self) -> bool {
        self.explicit
    }
}

#[test]
fn dusk_reproduces_the_entire_captured_write_and_reads_the_custom_bank() {
    let d = device("moondrop-dusk").unwrap();
    let mut cable = Cable::new();
    let hs = Band { kind: BandKind::HighShelfSlope, freq_hz: 20., gain_db: 12., q: 0.2 };
    let curve = rounded(d, Curve { preamp_db: 0., bands: vec![hs] }).unwrap();
    write(d, &mut cable, &curve).unwrap();
    store(d, &mut cable, &curve).unwrap();
    // Contour bench/proven/moondrop-dusk/eq-hs-edge-low.log, writes up to and including commit.
    let frames = capture(include_str!("../../captures/moondrop/dusk-hs.txt"), 62);
    assert_eq!(cable.writes.len(), frames.len());
    for (frame, expected) in cable.writes.iter().zip(frames) {
        assert_eq!(frame, &expected);
    }

    cable.slot = 1;
    let active = read(d, &mut cable).unwrap();
    assert_eq!((active.slot, active.curve.bands.len()), (Some(1), 3));
    let bank = read_custom(d, &mut cable).unwrap();
    assert_eq!(bank.slot, Some(0));
    for (a, b) in bank.curve.bands.iter().zip(curve.bands) {
        assert_eq!((a.kind, a.freq_hz, a.gain_db, a.q), (b.kind, b.freq_hz, b.gain_db, b.q));
    }
    assert!(write(d, &mut cable, &bank.curve).is_err());
    assert_eq!(cable.writes.len(), 56, "reading must not reselect the bank");
}

#[test]
fn may_presets_never_imply_custom_is_playing() {
    let d = device("moondrop-may").unwrap();
    let mut cable = Cable::new();
    cable.slot = 4;
    let active = read(d, &mut cable).unwrap();
    assert_eq!(active.slot, Some(4));
    assert!(active.curve.bands.is_empty());
    assert!(saving(d, active.slot).is_none());
    let curve = rounded(d, Curve { preamp_db: 0., bands: vec![] }).unwrap();
    assert_eq!(curve.bands[0].kind, BandKind::LowShelfSlope);
    assert!(write(d, &mut cable, &curve).is_err());
    assert!(cable.writes.is_empty());
    cable.explicit = true;
    write(d, &mut cable, &curve).unwrap();
    assert_eq!(cable.slot, 0);
    cable.slot = 1;
    assert!(store(d, &mut cable, &curve).is_err());
    assert_eq!(cable.writes.len(), 55);
}

struct Native {
    bands: Vec<Vec<u8>>,
    bank: u8,
    preamp: i16,
    reply: Option<Vec<u8>>,
    writes: Vec<Vec<u8>>,
    expected: Option<Curve>,
    read_only: bool,
}

impl Native {
    fn new(mini: bool) -> Self {
        // Contour MiniRecording.kt (28 Nov tester) and bench/proven/dawn-pro-2/eq-pk.log.
        let rows = if mini { include_str!("../../captures/moondrop/mini-read.txt") } else { include_str!("../../captures/moondrop/dawn-read.txt") };
        Self { bands: capture(rows, 64), bank: if mini { 7 } else { 9 }, preamp: 0, reply: None, writes: vec![], expected: None, read_only: false }
    }
}

impl Link for Native {
    fn send(&mut self, r: &[u8]) -> Result<(), String> {
        assert_eq!(r.len(), 64);
        assert_eq!(r[0], 0x4b);
        match r[1] {
            0x80 => {
                let mut reply = r.to_vec();
                match r[2] {
                    9 => {
                        reply = self.bands[r[5] as usize].clone();
                        assert_eq!(reply[3], r[3]);
                    }
                    0x0f => reply[4] = self.bank,
                    0x23 => reply[4..6].copy_from_slice(&self.preamp.to_le_bytes()),
                    3 => reply[5] = 0xfe,
                    _ => panic!("unexpected query {r:?}"),
                }
                self.reply = Some(reply);
            }
            1 => {
                self.writes.push(r.to_vec());
                match r[2] {
                    9 => self.bands[r[5] as usize][8..36].copy_from_slice(&r[8..36]),
                    0x23 => self.preamp = i16::from_le_bytes([r[4], r[5]]),
                    1 | 4 | 0x0a | 0x0f | 3 => (),
                    _ => panic!("unexpected write {r:?}"),
                }
            }
            _ => panic!("unexpected command"),
        }
        Ok(())
    }

    fn receive(&mut self, _: u32) -> Result<Vec<u8>, String> {
        self.reply.take().ok_or("silent".into())
    }

    fn target(&self) -> Option<u8> {
        Some(self.bank)
    }
    fn read_only(&mut self) {
        self.read_only = true;
    }
    fn expected(&self) -> Option<&Curve> {
        self.expected.as_ref()
    }
}

#[test]
fn mini_reproduces_all_eight_recorded_biquads_and_checks_the_raw_coefficients() {
    let d = device("moondrop-freedsp-mini").unwrap();
    let mut mini = Native::new(true);
    let initial = mini.bands.clone();
    let mut c = read(d, &mut mini).unwrap().curve;
    assert_eq!(c.bands[4].gain_db, -691. / 256.);
    c.preamp_db = -3.;
    let c = rounded(d, c).unwrap();
    write(d, &mut mini, &c).unwrap();
    assert_eq!(mini.bands, initial);
    mini.expected = Some(c.clone());
    assert_eq!(read(d, &mut mini).unwrap().curve.preamp_db, -3.);
    store(d, &mut mini, &c).unwrap();
    assert_eq!(mini.writes.iter().map(|w| w[2]).collect::<Vec<_>>(), [0x23, 9, 9, 9, 9, 9, 9, 9, 9, 0x0a, 1, 4]);
    mini.bands[6][8] ^= 1;
    assert!(read(d, &mut mini).is_err());
}

#[test]
fn mini_refuses_stock_presets_and_keeps_high_shelf_boosts_within_q30() {
    let d = device("moondrop-freedsp-mini").unwrap();
    let mut mini = Native::new(true);
    for r in &mut mini.bands {
        r[36] = 1;
    }
    mini.bank = 1;
    let hs = Band { kind: BandKind::HighShelfSlope, freq_hz: 5000., gain_db: 6., q: 0.7 };
    let mut c = Curve { preamp_db: 0., bands: vec![hs] };
    assert!(rounded(d, c.clone()).is_none());
    c.preamp_db = -8.;
    let c = rounded(d, c).unwrap();
    assert_eq!(c.preamp_db, -2.);
    assert_eq!(c.bands[0].kind, BandKind::LowShelfSlope);
    assert!(write(d, &mut mini, &c).is_err());
    assert!(mini.writes.is_empty());
}

#[test]
fn dawn_reads_bank_nine_reuses_global_gain_and_never_sends_offset_save() {
    let d = device("moondrop-dawn-pro-2").unwrap();
    let mut dawn = Native::new(false);
    let active = read(d, &mut dawn).unwrap();
    assert_eq!(active.slot, Some(9));
    assert_eq!(active.curve.bands[1].gain_db, -6.);
    let c = rounded(d, active.curve).unwrap();
    write(d, &mut dawn, &c).unwrap();
    dawn.expected = Some(c.clone());
    read(d, &mut dawn).unwrap();
    store(d, &mut dawn, &c).unwrap();
    assert_eq!(dawn.writes.iter().map(|w| w[2]).collect::<Vec<_>>(), [0x0f, 9, 9, 9, 9, 9, 9, 9, 9, 0x0a, 0x23, 3, 1]);
    assert!(dawn.writes[1..9].iter().all(|w| w[36] == 7));
    assert_eq!(&dawn.writes[11][4..6], &[0, 0xfe]);
}

#[test]
fn cable_selection_only_changes_ram_and_may_can_only_return_to_custom() {
    let dusk = device("moondrop-dusk").unwrap();
    let may = device("moondrop-may").unwrap();
    let mut cable = Cable::new();
    settings::apply(dusk, &mut cable, "md_dusk", 2).unwrap();
    assert_eq!(settings::read(dusk, &mut cable).unwrap(), [("md_dusk", 2)]);
    assert!(settings::apply(may, &mut cable, "md_dusk", 1).is_err());
    assert!(settings::apply(may, &mut cable, "md_may", 1).is_err());
    settings::apply(may, &mut cable, "md_activate", 1).unwrap();
    assert_eq!(settings::read(may, &mut cable).unwrap(), [("md_may", 0), ("md_activate", 1)]);
    assert_eq!(cable.writes.len(), 2);
    assert!(cable.writes.iter().all(|w| w[4] == 0x5a));
}

#[test]
fn pre_gain_setting_writes_one_register_only_on_an_editable_dawn_bank() {
    let d = device("moondrop-dawn-pro-2").unwrap();
    let mut dawn = Native::new(false);
    assert!(settings::apply(d, &mut dawn, "md_pre", -301).is_err());
    assert!(settings::apply(d, &mut dawn, "md_global", -20).is_err());
    assert!(settings::apply(device("moondrop-freedsp-mini").unwrap(), &mut dawn, "md_pre", -50).is_err());
    assert!(dawn.writes.is_empty());
    settings::apply(d, &mut dawn, "md_pre", -1).unwrap();
    assert_eq!(dawn.writes.len(), 1);
    assert_eq!(&dawn.writes[0][..6], &[0x4b, 1, 0x23, 2, 0xe6, 0xff]);
    assert!(settings::read(d, &mut dawn).unwrap().contains(&("md_pre", -1)));
    dawn.bank = 1;
    assert!(settings::apply(d, &mut dawn, "md_pre", -5).is_err());
    assert_eq!(dawn.writes.len(), 1);
}

#[test]
fn an_incomplete_custom_bank_does_not_authorize_overwriting_the_mini() {
    let d = device("moondrop-freedsp-mini").unwrap();
    let mut mini = Native::new(true);
    mini.bands[3][34] = 0;
    let active = read(d, &mut mini).unwrap();
    assert!(mini.read_only);
    assert_eq!(active.curve.bands.len(), 7);
    let curve = rounded(d, active.curve).unwrap();
    assert!(write(d, &mut mini, &curve).is_err());
    assert!(mini.writes.is_empty());
}
