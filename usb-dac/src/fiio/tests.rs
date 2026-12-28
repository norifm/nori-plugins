use super::*;
use crate::{captured::{active_eq, hex, Replies}, devices::{device, Family, DEVICES}};
use nori_plugin_sdk::onboard_eq::{Band, BandKind};
use std::collections::VecDeque;

#[test]
fn a_slot_changed_midway_or_a_damaged_reply_is_no_curve() {
    for id in ["ka15", "ja11", "k13-r2r"] {
        let d = device(id).unwrap();
        let replies = active_eq(&format!("{id}/"));
        assert!(read(d, &mut Replies::new(replies.clone())).is_ok());
        let mut moved = replies.clone();
        let last = moved.last_mut().unwrap();
        last[7] ^= 1;
        last[8] = match id {
            "ka15" => crc8(&last[1..8]),
            "ja11" => crc8(&last[3..8]),
            _ => 0,
        };
        assert!(read(d, &mut Replies::new(moved)).is_err(), "{id}: a button was pressed");
        if id != "k13-r2r" {
            let mut damaged = replies;
            damaged[5][9] ^= 1;
            assert!(read(d, &mut Replies::new(damaged)).is_err(), "{id}: its checksum tells");
        }
    }
}

#[test]
fn a_ka15_with_its_equalizer_off_is_flat() {
    let mut replies = active_eq("ka15/");
    for at in [0, 13] {
        replies[at][7] = 10;
        replies[at][8] = crc8(&replies[at][1..8]);
    }
    let a = read(device("ka15").unwrap(), &mut Replies::new(replies)).unwrap();
    assert!(a.curve.bands.is_empty() && a.curve.preamp_db == 0. && a.slot == Some(10));
}

#[test]
fn a_retro_nano_on_close_eq_does_not_answer_with_a_preamp() {
    let d = device("snowsky-retro-nano").unwrap();
    let m = model(d);
    let response = |cmd, data| m.frame(false, 0, cmd, &[data]);
    let slot = response(SLOT, 11);
    let mut link = Replies::new(vec![slot.clone(), response(COUNT, 10), response(COUNT, 0), slot]);
    let a = read(d, &mut link).unwrap();
    assert_eq!(a.slot, Some(11));
    assert!(a.curve.bands.is_empty() && saving(d, a.slot).is_none());
    assert_eq!(link.asked.iter().map(|r| r[5]).collect::<Vec<_>>(), [SLOT, COUNT, PREAMP, SLOT]);
}

#[test]
fn only_valid_user_slots_on_supported_usb_modes_can_be_saved() {
    for d in DEVICES.iter().filter(|d| d.family == Family::Fiio) {
        let filter = filter(d);
        let read_only = matches!(d.product, 0x0101 | 0x0127 | 0x0150);
        assert_eq!(filter.writes.is_empty(), read_only);
        assert_eq!(filter.stores.is_empty(), read_only);
        assert!(saving(d, Some(model(d).bypass())).is_none());
        assert!(saving(d, Some(0)).is_none());
        assert!(destination(d, 0).is_none());
        for (i, slot) in model(d).users().enumerate() {
            assert_eq!(destination(d, (i + 1) as u8), Some(slot));
            assert_eq!(saving(d, Some(slot)).is_some(), !read_only);
        }
        assert!(destination(d, model(d).users().count() as u8 + 1).is_none());
    }
}

struct Bench {
    slot: Option<u8>,
    reports: VecDeque<(String, Vec<u8>)>,
    delays: Vec<u32>,
    expected: Option<Curve>,
}

impl Link for Bench {
    fn send(&mut self, report: &[u8]) -> Result<(), String> {
        let (direction, bytes) = self.reports.pop_front().unwrap();
        assert_eq!(direction, "TX");
        assert_eq!(bytes, report);
        Ok(())
    }

    fn receive(&mut self, _: u32) -> Result<Vec<u8>, String> {
        let (direction, bytes) = self.reports.pop_front().unwrap();
        assert_eq!(direction, "RX");
        Ok(bytes)
    }

    fn wait(&mut self, ms: u32) -> Result<(), String> {
        self.delays.push(ms);
        Ok(())
    }

    fn target(&self) -> Option<u8> { self.slot }
    fn explicit(&self) -> bool { true }
    fn expected(&self) -> Option<&Curve> { self.expected.as_ref() }
}

fn given(json: &serde_json::Value) -> Curve {
    let band = |b: &serde_json::Value| {
        let value = |k: &str| b[k].as_f64().unwrap() as f32;
        let kind = match b["type"].as_str().unwrap() {
            "PEAK" => BandKind::Peaking,
            "LS" => BandKind::LowShelf,
            "HS" => BandKind::HighShelf,
            "BP" => BandKind::BandPass,
            "HP" => BandKind::HighPass,
            other => panic!("{other}"),
        };
        Band { kind, freq_hz: value("freq"), gain_db: value("gain"), q: value("q") }
    };
    Curve { bands: json["bands"].as_array().unwrap().iter().map(band).collect(), preamp_db: json["preamp"].as_f64().unwrap() as f32 }
}

/// Contour's bench/proven logs with names traffic removed, zero padding restored by length.
#[test]
fn the_hardware_sessions_send_the_captured_reports() {
    for case in include_str!("../../captures/fiio/bench.txt").split("# ").skip(1) {
        let mut lines = case.lines();
        let name = lines.next().unwrap().split('/').next().unwrap();
        let d = device(match name {
            "jiezi" => "fiio-jiezi",
            "melody" => "snowsky-melody",
            "tiny-a" => "snowsky-tiny-a",
            "retro-nano" => "snowsky-retro-nano",
            other => other,
        }).unwrap();
        let given_json: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
        let slot = given_json["slot"].as_u64().unwrap() as u8;
        let reports = lines.map(|l| {
            let mut words = l.split_whitespace();
            let direction = words.next().unwrap().to_string();
            let length = words.next().unwrap().parse().unwrap();
            let mut bytes = hex(words.next().unwrap());
            bytes.resize(length, 0);
            (direction, bytes)
        }).collect();
        let mut bench = Bench { slot: Some(slot), reports, delays: Vec::new(), expected: None };
        // nori adds a slot guard before STORE. Replay the same query and reply here.
        let guard = [bench.reports[0].clone(), bench.reports[1].clone()];
        let before = read(d, &mut bench).unwrap();
        if model(d).stale_slot(before.slot.unwrap()) {
            assert!(saving(d, before.slot).is_none());
        }
        let preview = rounded(d, given(&given_json)).unwrap();
        write(d, &mut bench, &preview).unwrap();
        if !model(d).snow() {
            for pair in guard.iter().rev() {
                bench.reports.push_front(pair.clone());
            }
        }
        bench.expected = Some(preview.clone());
        store(d, &mut bench, &preview).unwrap();
        if model(d).snow() {
            // Simulate nori's extra read before STORE, when band traffic leaves 0x16 stale.
            let fresh = bench.reports.clone();
            bench.reports[1] = guard[1].clone();
            let stale = bench.reports.clone();
            let check = read(d, &mut bench).unwrap();
            assert_eq!(check.slot, Some(slot));
            assert!(registers::same(&check.curve, &preview));
            // STORE restores 0x16. The same stale reply cannot verify the saved bank.
            bench.slot = None;
            bench.reports = stale;
            assert!(read(d, &mut bench).is_err());
            bench.reports = fresh;
        }
        if !d.restarts {
            let after = read(d, &mut bench).unwrap();
            assert_eq!(after.slot, Some(slot));
            assert!(registers::same(&after.curve, &preview), "{name}: {:?}", after.curve);
        }
        assert!(bench.reports.is_empty(), "{name}");
        if d.gap_ms > 0 {
            assert_eq!(bench.delays[0], d.gap_ms);
            assert_eq!(bench.delays[1], d.gap_ms + 100);
            assert_eq!(&bench.delays[2..2 + d.bands as usize], vec![d.gap_ms; d.bands as usize]);
        }
    }
}

#[test]
fn air_link_mutes_first_and_sends_the_cuts_before_the_boosts() {
    let d = device("fiio-air-link").unwrap();
    let band = |freq_hz, gain_db| Band { kind: BandKind::Peaking, freq_hz, gain_db, q: 2. };
    let curve = Curve { preamp_db: -3.1, bands: vec![band(8000., 3.), band(16000., -6.)] };
    let preview = rounded(d, curve).unwrap();
    let frames = model(d).plan(d, &preview).unwrap();
    assert_eq!(preview.bands[0].gain_db, -6.);
    assert_eq!(preview.bands[9].gain_db, 3.);
    assert_eq!(frames[0][5], COUNT);
    assert_eq!(frames[1][5], PREAMP);
    assert_eq!(frames[1][7..9], (-800i16).to_be_bytes());
    assert_eq!(frames[12][5], PREAMP);
    assert_eq!(frames[12][7..9], 29i16.to_be_bytes());
    assert!(frames.iter().all(|f| f.len() == 65));
}

#[test]
fn air_link_peak_single_matches_contours_wire_plan() {
    // fixtures/fiio-air-link/plans.lock, peak-single. The first nine bands are flat padding.
    let d = device("fiio-air-link").unwrap();
    let m = model(d);
    let curve = Curve { preamp_db: -3., bands: vec![Band { kind: BandKind::Peaking, freq_hz: 1000., gain_db: 3., q: 1. }] };
    let preview = rounded(d, curve).unwrap();
    let mut reports = VecDeque::new();
    let mut tx = |report: &str| {
        let mut bytes = hex(report);
        bytes.resize(65, 0);
        reports.push_back(("TX".into(), bytes));
    };
    tx("07aa0a000018010a00ee");
    tx("07aa0a00001702fce000ee");
    for n in 0..9 {
        tx(&format!("07aa0a000015080{n}0000006400640000ee"));
    }
    tx("07aa0a0000150809001e03e800640000ee");
    tx("07aa0a00001702001e00ee");
    tx("07aa0a00001901a000ee");
    let mut bench = Bench { slot: Some(160), reports, delays: Vec::new(), expected: None };
    m.apply(d, &mut bench, &m.plan(d, &preview).unwrap()).unwrap();
    m.commit(&mut bench, 160).unwrap();
    assert!(bench.reports.is_empty());
    assert_eq!(bench.delays[0], 140);
    assert_eq!(bench.delays[1..13], [40; 12]);
    assert_eq!(bench.delays[13], 100);
    assert_eq!(saving(d, Some(160)).unwrap().settle_ms, 2000);
}

#[test]
fn air_link_drains_bluetooth_status_and_an_interrupted_send_can_be_recovered_but_not_verified() {
    let d = device("fiio-air-link").unwrap();
    let m = model(d);
    let mut reports = VecDeque::new();
    for (command, answer) in [(SWITCH, vec![1]), (SLOT, vec![160]), (COUNT, vec![0]), (PREAMP, AIR_LINK_MUTE.to_be_bytes().to_vec()), (SLOT, vec![160])] {
        reports.push_back(("TX".into(), m.frame(false, 0, command, &[])));
        if command == SWITCH {
            for _ in 0..8 {
                reports.push_back(("RX".into(), m.frame(false, 0, 0x46, &[1])));
            }
        }
        reports.push_back(("RX".into(), m.frame(false, 0, command, &answer)));
    }
    let mut link = Bench { slot: Some(160), reports: reports.clone(), delays: Vec::new(), expected: None };
    let before = read(d, &mut link).unwrap();
    assert_eq!(before.curve.preamp_db, -30.);
    link.expected = Some(before.curve);
    link.reports = reports;
    assert!(read(d, &mut link).is_err());
}
