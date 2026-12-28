//! WalkPlay HID settings from Contour's WalkPlaySettingsCodec. No setting is
//! inferred from a related model. In particular, changing the Ember filter can
//! briefly play at full volume and needs an independent quiet stream.

use super::{report, send, Dialect, Report};
use crate::{controls::Control, devices::Device, Link};

const FILTER: &str = "wp_filter";
const EMBER_FILTER: &str = "wp_ember_filter";
const OUTPUT: &str = "wp_output";
const SPACE_OUTPUT: &str = "wp_space_output";
const GAIN: &str = "wp_gain";
const KEYX_GAIN: &str = "wp_keyx_gain";
const BALANCE: &str = "wp_balance";
const MAX_BALANCE: &str = "wp_max_balance";
const KEYX_BALANCE: &str = "wp_keyx_balance";
const MIC: &str = "wp_mic";
const TRN_MIC: &str = "wp_trn_mic";
const DRE: &str = "wp_dre";
const VOLUME: &str = "wp_volume";

pub const ALL: &[Control] = &[
    Control::choice(FILTER, &["wp_fast_ll", "wp_fast_pc", "wp_slow_ll", "wp_slow_pc", "wp_non_os"]),
    Control::choice(EMBER_FILTER, &["wp_sd_sharp", "wp_sd_slow", "wp_sharp", "wp_slow", "wp_super_slow", "wp_low_dispersion"]).readonly(),
    Control::choice(OUTPUT, &["wp_class_h", "wp_class_ab"]),
    Control::choice(SPACE_OUTPUT, &["wp_class_ab", "wp_class_h"]),
    Control::choice(GAIN, &["wp_low", "wp_high"]),
    Control::choice(KEYX_GAIN, &["wp_low", "wp_medium", "wp_high"]),
    Control::level(BALANCE, -15, 15),
    Control::level(MAX_BALANCE, -20, 20),
    Control::level(KEYX_BALANCE, -18, 18),
    Control::toggle(DRE),
    Control::level(VOLUME, 0, 60),
    Control::level(MIC, -15, 15),
    Control::level(TRN_MIC, -15, 15).readonly(),
];

fn rows(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Trn => &[FILTER, OUTPUT, GAIN, BALANCE, TRN_MIC],
        Dialect::Max => &[FILTER, OUTPUT, MAX_BALANCE, MIC],
        Dialect::Space => &[FILTER, SPACE_OUTPUT, GAIN, BALANCE, DRE, VOLUME, MIC],
        Dialect::Keyx => &[FILTER, OUTPUT, KEYX_GAIN, KEYX_BALANCE, MIC],
        Dialect::Ember => &[EMBER_FILTER, BALANCE, MIC],
        _ => &[],
    }
}

pub const fn reports(d: &Device) -> (&'static [&'static str], &'static [&'static str]) {
    const FILTER_GET: &str = "4b 80 11 00";
    const OUTPUT_GET: &str = "4b 80 1d 00";
    const GAIN_GET: &str = "4b 80 19 00";
    const LEFT_GET: &str = "4b 80 16 02 00 00";
    const RIGHT_GET: &str = "4b 80 16 02 01 00";
    const MIC_GET: &str = "4b 80 02 00";
    const FILTER_SET: &str = "4b 01 11 01";
    const OUTPUT_SET: &str = "4b 01 1d 01";
    const GAIN_SET: &str = "4b 01 19 01";
    const LEFT_SET: &str = "4b 01 16 04 00 00";
    const RIGHT_SET: &str = "4b 01 16 04 01 00";
    const MIC_SET: &str = "4b 01 02 02";
    const MIC_SAVE: &str = "4b 01 01 00 00";
    match Dialect::of(d) {
        Some(Dialect::Trn) => (
            &[FILTER_GET, OUTPUT_GET, GAIN_GET, LEFT_GET, RIGHT_GET, MIC_GET],
            &[FILTER_SET, OUTPUT_SET, GAIN_SET, LEFT_SET, RIGHT_SET],
        ),
        Some(Dialect::Max) => (
            &[FILTER_GET, OUTPUT_GET, LEFT_GET, RIGHT_GET, MIC_GET],
            &[FILTER_SET, OUTPUT_SET, LEFT_SET, RIGHT_SET, MIC_SET, MIC_SAVE],
        ),
        Some(Dialect::Space) => (
            &[FILTER_GET, OUTPUT_GET, GAIN_GET, LEFT_GET, RIGHT_GET, MIC_GET, "4b 80 32 00", "4b 80 85 00"],
            &[FILTER_SET, OUTPUT_SET, GAIN_SET, LEFT_SET, RIGHT_SET, MIC_SET, MIC_SAVE, "4b 01 32 01", "4b 01 85 01", "4b 01 04 00 00"],
        ),
        Some(Dialect::Keyx) => (
            &[FILTER_GET, OUTPUT_GET, GAIN_GET, LEFT_GET, RIGHT_GET, MIC_GET],
            &[FILTER_SET, OUTPUT_SET, GAIN_SET, LEFT_SET, RIGHT_SET, MIC_SET, MIC_SAVE],
        ),
        Some(Dialect::Ember) => (
            &[FILTER_GET, LEFT_GET, RIGHT_GET, MIC_GET],
            &[LEFT_SET, RIGHT_SET, MIC_SET, MIC_SAVE],
        ),
        _ => (&[], &[]),
    }
}

fn get(link: &mut dyn Link, cmd: u8, channel: Option<u8>) -> Result<Report, String> {
    let ask = match channel {
        Some(c) => report(&[0x80, cmd, 2, c, 0]),
        None => report(&[0x80, cmd, 0]),
    };
    let reply: Report = link.ask(&ask)?.try_into().map_err(|_| "short WalkPlay setting reply")?;
    if reply[..3] != ask[..3] || channel.is_some_and(|c| reply[4] != c) {
        return Err("unrelated WalkPlay setting reply".into());
    }
    Ok(reply)
}

fn balance_limit(dialect: Dialect) -> i32 {
    match dialect {
        Dialect::Max => 20,
        Dialect::Keyx => 18,
        _ => 15,
    }
}

fn value(link: &mut dyn Link, dialect: Dialect, id: &str) -> Result<i32, String> {
    let mut one = |cmd, max| -> Result<i32, String> {
        let v = get(link, cmd, None)?[4] as i32;
        (v <= max).then_some(v).ok_or("invalid WalkPlay setting".into())
    };
    match id {
        FILTER | EMBER_FILTER => {
            let index = one(0x11, if id == EMBER_FILTER { 6 } else { 5 })?;
            (index > 0).then_some(index - 1).ok_or("unknown WalkPlay filter".into())
        }
        GAIN | KEYX_GAIN => one(0x19, if id == KEYX_GAIN { 2 } else { 1 }),
        OUTPUT | SPACE_OUTPUT => one(0x1d, 1),
        DRE => Ok(1 - one(0x32, 1)?),
        VOLUME => one(0x85, 60),
        MIC | TRN_MIC => {
            let b = get(link, 2, None)?;
            let gain = if id == TRN_MIC {
                b[5] as i8 as i32
            } else {
                (i16::from_le_bytes([b[4], b[5]]) as f64 * 15. / 32767.).round() as i32
            };
            (-15..=15).contains(&gain).then_some(gain).ok_or("invalid WalkPlay mic gain".into())
        }
        BALANCE | MAX_BALANCE | KEYX_BALANCE => {
            let max = balance_limit(dialect);
            let mut steps = |channel| -> Result<i32, String> {
                let v = get(link, 0x16, Some(channel))?[6] as i8 as i32;
                // The Max also accepts boosts. Above +6 its output stops rising.
                if dialect == Dialect::Max {
                    return Ok(-v.min(6));
                }
                (-max..=0).contains(&v).then_some(-v).ok_or("invalid WalkPlay channel level".into())
            };
            let difference = steps(0)? - steps(1)?;
            Ok(if dialect == Dialect::Ember { -difference } else { difference.clamp(-max, max) })
        }
        _ => Err("unknown WalkPlay control".into()),
    }
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Vec<(&'static str, i32)>, String> {
    let dialect = Dialect::of(d).ok_or("unknown WalkPlay device")?;
    Ok(rows(dialect).iter().filter_map(|&id| value(link, dialect, id).ok().map(|v| (id, v))).collect())
}

pub fn apply(d: &Device, link: &mut dyn Link, id: &str, v: i32) -> Result<(), String> {
    let dialect = Dialect::of(d).ok_or("unknown WalkPlay device")?;
    if d.read_only || !rows(dialect).contains(&id) || !ALL.iter().any(|c| c.row.id == id && c.writable && c.display(v).is_some()) {
        return Err("unsupported WalkPlay control".into());
    }
    // Changing the codec can make it stop answering if it is polled too soon.
    let ms = match (dialect, id) {
        (Dialect::Max, FILTER | OUTPUT) | (Dialect::Space, FILTER | SPACE_OUTPUT | GAIN | DRE) => 800,
        _ => 100,
    };
    let frame = match id {
        FILTER => report(&[1, 0x11, 1, (v + 1) as u8]),
        OUTPUT | SPACE_OUTPUT => report(&[1, 0x1d, 1, v as u8]),
        GAIN | KEYX_GAIN => report(&[1, 0x19, 1, v as u8]),
        DRE => report(&[1, 0x32, 1, (1 - v) as u8]),
        VOLUME => report(&[1, 0x85, 1, v as u8]),
        MIC => {
            let raw = (v as f64 * 32767. / 15.).round().clamp(-32512., 32512.) as i16;
            let [lo, hi] = raw.to_le_bytes();
            report(&[1, 2, 2, lo, hi])
        }
        BALANCE | MAX_BALANCE | KEYX_BALANCE => {
            // Channel one is the left side only on the Ember.
            let delta = if dialect == Dialect::Ember { -v } else { v };
            send(link, &report(&[1, 0x16, 4, 1, 0, delta.min(0) as u8]), ms)?;
            report(&[1, 0x16, 4, 0, 0, (-delta).min(0) as u8])
        }
        _ => return Err("read-only or invalid WalkPlay setting".into()),
    };
    send(link, &frame, ms)?;
    match id {
        MIC => send(link, &report(&[1, 1, 0]), 200),
        VOLUME => send(link, &report(&[1, 4, 0]), 200),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{device, Family, DEVICES};

    #[derive(Default)]
    struct Capture {
        sent: Vec<(Report, u32)>,
        queries: Vec<Report>,
    }

    impl Link for Capture {
        fn ask(&mut self, r: &[u8]) -> Result<Vec<u8>, String> {
            self.queries.push(r.try_into().unwrap());
            let mut answer = r.to_vec();
            match r[2] {
                0x11 => answer[4] = 1,
                0x16 => answer[6] = if r[4] == 0 { 0xfe } else { 0 },
                _ => {}
            }
            Ok(answer)
        }

        fn send(&mut self, r: &[u8]) -> Result<(), String> {
            self.sent.push((r.try_into().unwrap(), 0));
            Ok(())
        }

        fn wait(&mut self, ms: u32) -> Result<(), String> {
            self.sent.last_mut().unwrap().1 += ms;
            Ok(())
        }
    }

    fn allowed(starts: &[&str], r: &Report) -> bool {
        starts.iter().any(|s| r.starts_with(&crate::captured::hex(s)))
    }

    #[test]
    fn only_a_recorded_control_can_write_and_all_reports_are_declared() {
        for d in DEVICES.iter().filter(|d| d.family == Family::WalkPlay) {
            let (reads, writes) = reports(d);
            let mut dac = Capture::default();
            let controls = read(d, &mut dac).unwrap();
            assert!(dac.queries.iter().all(|r| allowed(reads, r)), "{}", d.key);
            for c in ALL {
                let id = c.row.id;
                let available = controls.iter().any(|(key, _)| *key == id);
                dac.sent.clear();
                assert!(apply(d, &mut dac, id, i32::MIN).is_err());
                assert!(dac.sent.is_empty());
                let writable = c.writable && available;
                assert_eq!(apply(d, &mut dac, id, 1).is_ok(), writable, "{} {id}", d.key);
                assert_eq!(!dac.sent.is_empty(), writable);
                assert!(dac.sent.iter().all(|(r, _)| allowed(writes, r)), "{} {id}", d.key);
            }
        }
    }

    #[test]
    fn mic_gain_matches_the_space_ii_bench_capture_and_uses_its_own_save() {
        let d = device("space-2").unwrap();
        let mut dac = Capture::default();
        apply(d, &mut dac, MIC, -1).unwrap();
        // Contour bench/proven/space-2/setting-mic.log, firmware 1.2.
        assert_eq!(dac.sent, [(report(&[1, 2, 2, 0x78, 0xf7]), 100), (report(&[1, 1, 0]), 200)]);
        let mut replies = crate::captured::Replies::new(vec![report(&[0x80, 2, 2, 0, 0xf7, 0xff, 0xff]).to_vec()]);
        assert_eq!(value(&mut replies, Dialect::Space, MIC).unwrap(), -1);
        dac.sent.clear();
        apply(d, &mut dac, VOLUME, 38).unwrap();
        assert_eq!(dac.sent, [(report(&[1, 0x85, 1, 38]), 100), (report(&[1, 4, 0]), 200)]);
    }

    #[test]
    fn balance_uses_both_channels_and_swaps_them_only_on_ember() {
        for (key, expected, right, left) in [("ember-01", -2, 0xfc, 0), ("black-pearl", 2, 0, 0xfc)] {
            let d = device(key).unwrap();
            let mut dac = Capture::default();
            let before = read(d, &mut dac).unwrap();
            assert!(before.contains(&(BALANCE, expected)));
            apply(d, &mut dac, BALANCE, 4).unwrap();
            assert_eq!(dac.sent, [(report(&[1, 0x16, 4, 1, 0, right]), 100), (report(&[1, 0x16, 4, 0, 0, left]), 100)]);
        }
        let channel = report(&[0x80, 0x16, 2, 0, 0, 0xfd]).to_vec();
        let mut repeated = crate::captured::Replies::new(vec![channel; 2]);
        assert!(value(&mut repeated, Dialect::Trn, BALANCE).is_err());
    }

    #[test]
    fn codec_changes_wait_for_the_dac_and_reject_the_ember_filter() {
        for (key, ms) in [("protocol-max", 800), ("space-2", 800), ("truthear-keyx", 100), ("black-pearl", 100)] {
            let mut dac = Capture::default();
            apply(device(key).unwrap(), &mut dac, FILTER, 1).unwrap();
            assert_eq!(dac.sent, [(report(&[1, 0x11, 1, 2]), ms)]);
        }
        let mut dac = Capture::default();
        for id in [FILTER, EMBER_FILTER] {
            assert!(apply(device("ember-01").unwrap(), &mut dac, id, 1).is_err());
        }
        assert!(dac.sent.is_empty());
    }
}
