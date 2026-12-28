use super::*;
use crate::captured::{hex, Replies};
use crate::devices::device;

/// Contour's read of a Protocol Micro: each report, then its reply.
fn micro() -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let all: Vec<_> = include_str!("../../captures/protocol-micro.txt").lines().map(hex).collect();
    (all.iter().step_by(2).cloned().collect(), all.iter().skip(1).step_by(2).cloned().collect())
}

fn read(replies: &[Vec<u8>]) -> Option<Active> {
    super::read(device("protocol-micro")?, &mut Replies::new(replies.to_vec())).ok()
}

#[test]
fn a_micro_is_asked_as_contour_does_and_reads_flat() {
    let (asked, replies) = micro();
    let mut link = Replies::new(replies.clone());
    super::read(device("protocol-micro").unwrap(), &mut link).unwrap();
    assert_eq!(link.asked, asked);
    let flat = read(&replies).unwrap().curve;
    assert_eq!((flat.bands.len(), flat.preamp_db), (8, 0.));
    assert_eq!((flat.bands[0].freq_hz, flat.bands[7].freq_hz, flat.bands[0].q), (31., 4000., 0.75));
    assert!(flat.bands.iter().all(|b| b.gain_db == 0.));
}

#[test]
fn values_are_signed_and_filters_keep_their_kind() {
    let (_, mut replies) = micro();
    replies[2][32..34].copy_from_slice(&(-384i16).to_le_bytes());
    replies[0][34] = 4;
    replies[8][5] = (-25i8) as u8;
    let c = read(&replies).unwrap().curve;
    assert_eq!((c.bands[2].gain_db, c.preamp_db, c.bands[0].kind), (-1.5, -25., BandKind::LowPass));
}

#[test]
fn a_reply_that_is_partly_anothers_is_no_curve() {
    let (_, replies) = micro();
    for (reply, byte) in [(0, 0), (1, 1), (2, 5), (3, 34), (4, 36), (8, 2)] {
        let mut bad = replies.clone();
        bad[reply][byte] = 255;
        assert!(read(&bad).is_none(), "{reply} {byte}");
    }
    assert!(read(&replies[..8]).is_none() && read(&[]).is_none());
    let mut short = replies;
    short[0].pop();
    assert!(read(&short).is_none());
}

/// Only the DAC's registers and the opaque bank tag are simulated. The expected
/// bytes and timing come independently from Contour's fixtures/*/plans.lock.
struct Dac {
    rows: Vec<Report>,
    preamp: u8,
    sent: Vec<(Report, u32)>,
    tag: u8,
    drop_gain: bool,
    expected: Option<Curve>,
}

impl Dac {
    fn new(d: &Device, tag: u8) -> Self {
        let rows = (0..d.bands).map(|i| {
            let mut r = report(&[0x80, 9, 0, 0, i]);
            r[36] = tag;
            r
        }).collect();
        Self { rows, preamp: 0, sent: vec![], tag, drop_gain: false, expected: None }
    }
}

impl Link for Dac {
    fn target(&self) -> Option<u8> { Some(self.tag) }
    fn expected(&self) -> Option<&Curve> { self.expected.as_ref() }
    fn ask(&mut self, r: &[u8]) -> Result<Vec<u8>, String> {
        assert_eq!(&r[..2], &[0x4b, 0x80]);
        Ok(match r[2] {
            9 => self.rows[r[5] as usize],
            3 => report(&[0x80, 3, 2, 0, self.preamp]),
            _ => panic!("unexpected read"),
        }.to_vec())
    }

    fn send(&mut self, r: &[u8]) -> Result<(), String> {
        assert_eq!(&r[..2], &[0x4b, 1]);
        self.sent.push((r.try_into().unwrap(), 0));
        match r[2] {
            9 => {
                assert_eq!(r[36], self.tag);
                self.rows[r[5] as usize][8..].copy_from_slice(&r[8..]);
            }
            3 if !self.drop_gain => self.preamp = r[5],
            _ => {}
        }
        Ok(())
    }

    fn wait(&mut self, ms: u32) -> Result<(), String> {
        self.sent.last_mut().unwrap().1 += ms;
        Ok(())
    }
}

fn one(preamp_db: f32, gain_db: f32) -> Curve {
    Curve { preamp_db, bands: vec![Band { kind: BandKind::Peaking, freq_hz: 1000., q: 1., gain_db }] }
}

#[test]
fn every_model_sends_contours_peak_single_and_reads_it_back() {
    let mut tested = vec![];
    for group in include_str!("../../captures/walkplay/peak-single.txt").split("# ").skip(1) {
        let (names, data) = group.split_once('\n').unwrap();
        let wanted = data.lines().map(|line| {
            let (bytes, ms) = line.split_once(" +").unwrap();
            let mut row = hex(bytes);
            row.resize(64, 0);
            (row.try_into().unwrap(), ms.parse().unwrap())
        }).collect::<Vec<(Report, u32)>>();
        for key in names.split_whitespace() {
            let d = device(key).unwrap();
            tested.push(key);
            let mut dac = Dac::new(d, 0);
            let pre = match key {
                "truthear-keyx" => -6.,
                "epz-tp65" | "aful-ember-01" => 0.,
                _ => -3.,
            };
            let draft = rounded(d, one(pre, 3.)).unwrap();
            write(d, &mut dac, &draft).unwrap();
            dac.expected = Some(draft.clone());
            assert!(same(&draft, &super::read(d, &mut dac).unwrap().curve));
            store(d, &mut dac, &draft).unwrap();
            dac.wait(saving(d, Some(0)).unwrap().settle_ms).unwrap();
            assert!(same(&draft, &super::read(d, &mut dac).unwrap().curve));
            assert_eq!(dac.sent.len(), wanted.len(), "{key}");
            for (i,(sent, expected)) in dac.sent.iter().zip(&wanted).enumerate() {
                assert_eq!(sent, expected, "{key} frame {i}");
            }
        }
    }
    for d in crate::devices::DEVICES.iter().filter(|d| d.family == crate::devices::Family::WalkPlay) {
        assert!(tested.contains(&d.key), "missing {}", d.key);
    }
}

#[test]
fn a_changed_tag_or_a_lost_mute_stops_the_write() {
    let d = device("truthear-keyx").unwrap();
    let mut dac = Dac::new(d, 23);
    let draft = rounded(d, one(-5., 3.)).unwrap();
    assert_eq!(draft.preamp_db, -6.);
    dac.tag = 0;
    assert!(write(d, &mut dac, &draft).is_err());
    assert!(dac.sent.is_empty());
    dac.tag = 23;
    dac.drop_gain = true;
    assert!(write(d, &mut dac, &draft).is_err());
    assert_eq!(dac.sent, vec![(gain(-40), 50); 4]);
    dac.drop_gain = false;
    write(d, &mut dac, &draft).unwrap();
    dac.sent.clear();
    dac.tag = 0;
    assert!(store(d, &mut dac, &draft).is_err());
    assert!(dac.sent.is_empty());
}

#[test]
fn an_unrepresentable_filter_and_an_unrounded_draft_send_nothing() {
    let d = device("protocol-micro").unwrap();
    let mut dac = Dac::new(d, 0);
    let mut invalid = one(0., 10.);
    invalid.bands[0].kind = BandKind::LowShelfSlope;
    invalid.bands[0].q = 10.;
    assert!(rounded(d, invalid.clone()).is_none());
    assert!(write(d, &mut dac, &invalid).is_err());
    assert!(write(d, &mut dac, &one(-1.5, 0.)).is_err());
    assert!(dac.sent.is_empty());
}

#[test]
fn scheme_eleven_turns_high_shelves_into_low_shelves() {
    let d = device("hi-max").unwrap();
    let mut request = one(-5., 4.);
    request.bands[0].kind = BandKind::HighShelfSlope;
    let draft = rounded(d, request).unwrap();
    assert_eq!(draft.preamp_db, -1.);
    assert_eq!(draft.bands[0].kind, BandKind::LowShelfSlope);
    assert_eq!(draft.bands[0].gain_db, -4.);
    let mut dac = Dac::new(d, 101);
    write(d, &mut dac, &draft).unwrap();
    assert!(same(&draft, &super::read(d, &mut dac).unwrap().curve));
}

#[test]
fn headroom_guard_is_verified_even_though_it_is_outside_the_editor() {
    let d = device("protocol-max").unwrap();
    let mut dac = Dac::new(d, 0);
    let draft = rounded(d, one(-9., 9.)).unwrap();
    assert_eq!(draft.bands.len(), 9);
    assert_eq!(draft.preamp_db, -9.);
    write(d, &mut dac, &draft).unwrap();
    assert_eq!(&dac.rows[0][28..30], &23500u16.to_le_bytes());
    assert_eq!(dac.preamp, 0);
    assert!(same(&draft, &super::read(d, &mut dac).unwrap().curve));
    dac.rows[0][32] = 1;
    dac.sent.clear();
    assert!(store(d, &mut dac, &draft).is_err());
    assert!(dac.sent.is_empty());
}

#[test]
fn the_tp65_never_gets_a_preamp_or_flash_command() {
    let d = device("epz-tp65").unwrap();
    let mut dac = Dac::new(d, 0);
    let mut draft = rounded(d, one(0., -3.)).unwrap();
    assert!(rounded(d, one(-3., -2.)).is_none());
    write(d, &mut dac, &draft).unwrap();
    dac.sent.clear();
    draft.bands[2].gain_db = -2.;
    write(d, &mut dac, &draft).unwrap();
    store(d, &mut dac, &draft).unwrap();
    assert_eq!(dac.sent.len(), 2);
    assert_eq!(dac.sent[0].0[..6], [0x4b, 1, 9, 0x18, 0, 2]);
    assert_eq!(dac.sent[1], (latch(), 250));
    dac.preamp = 255;
    dac.sent.clear();
    assert!(write(d, &mut dac, &draft).is_err());
    assert!(dac.sent.is_empty());
}

#[test]
fn shelf_q_at_the_upper_limit_rounds_inward() {
    let d = device("black-pearl").unwrap();
    let mut request = one(-4., 4.);
    request.bands[0].kind = BandKind::LowShelf;
    request.bands[0].q = 8.;
    let held = rounded(d, request).unwrap();
    assert!((7.99..=8.).contains(&held.bands[0].q));
    let mut dac = Dac::new(d, 1);
    write(d, &mut dac, &held).unwrap();
    assert!(same(&held, &super::read(d, &mut dac).unwrap().curve));
}
