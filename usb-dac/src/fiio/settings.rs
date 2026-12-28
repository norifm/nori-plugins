//! FiiO settings from Contour's DacSettings, DacWrite and FiioSettingsSession. The same
//! command may have different meanings on different DACs (LIGHT and LED BRIGHTNESS).

use super::{crc8, model, Model};
use crate::{controls::Control, devices::Device, Link};

#[derive(Clone, Copy)]
struct Setting(u8, Control);

const STEPS: &[&str] = &["fiio_steps_60", "fiio_steps_120"];
const UAC: &[&str] = &["fiio_uac1", "fiio_uac2"];

macro_rules! define_settings {
    ($($name:ident = $command:literal, $control:expr;)*) => {
        $(const $name: Setting = Setting($command, $control);)*
        pub const ALL: &[Control] = &[$($name.1),*];
    };
}

define_settings! {
    VOLUME = 0x02, Control::level("fiio_volume", 0, 60);
    VOLUME_120 = 0x02, Control::level("fiio_volume_120", 0, 120);
    VOLUME_STEPS = 0x0c, Control::choice("fiio_steps", STEPS);
    STEPS_READ = 0x0c, Control::choice("fiio_steps_read", STEPS).readonly();
    BALANCE = 0x07, Control::level("fiio_balance", -12, 12);
    FILTER = 0x03, Control::choice("fiio_filter", &["fiio_min_fast", "fiio_lin_fast", "fiio_min_slow", "fiio_lin_slow", "fiio_nos"]);
    OUTPUT = 0x05, Control::choice("fiio_output", &["fiio_class_ab", "fiio_class_h"]);
    DRE = 0x32, Control::toggle("fiio_dre");
    USB_AUDIO = 0x20, Control::choice("fiio_uac", UAC);
    UAC_READ = 0x20, Control::choice("fiio_uac_read", UAC).readonly();
    BRIGHTNESS = 0x0e, Control::level("fiio_brightness", 0, 10);
    SCREEN_OFF = 0x0f, Control::choice("fiio_screen_off", &["fiio_15s", "fiio_30s", "fiio_1m", "fiio_2m", "fiio_5m", "fiio_10m", "fiio_30m"]);
    ROTATION = 0x10, Control::toggle("fiio_rotation");
    LANGUAGE = 0x11, Control::choice("fiio_language", &["fiio_chinese", "fiio_english"]);
    GAIN = 0x04, Control::choice("fiio_gain", &["fiio_high", "fiio_low"]);
    MIC = 0x12, Control::toggle("fiio_mic");
    LIGHT = 0x06, Control::toggle("fiio_light");
    BUTTONS = 0x0d, Control::choice("fiio_buttons", &["fiio_mode_a", "fiio_mode_b"]);
    LED_BRIGHTNESS = 0x06, Control::level("fiio_led_brightness", 0, 10);
    LDAC = 0x46, Control::choice("fiio_ldac", &["fiio_quality", "fiio_standard", "fiio_connection"]);
    APTX = 0x45, Control::choice("fiio_aptx", &["fiio_low_latency", "fiio_high_quality"]);
}

// Read volume steps before the level. Finish with a small choice value so a stale SnowSky
// slot response never contains the volume or brightness instead of a preset.
fn settings(m: Model) -> &'static [Setting] {
    match m {
        Model::Ka15 => &[VOLUME_STEPS, VOLUME, BALANCE, BRIGHTNESS, FILTER, OUTPUT, DRE, USB_AUDIO, SCREEN_OFF, ROTATION, LANGUAGE],
        Model::Ja11 => &[VOLUME, MIC, UAC_READ],
        Model::Jiezi => &[STEPS_READ, VOLUME, BALANCE, MIC, UAC_READ],
        Model::Melody => &[VOLUME_STEPS, VOLUME, BALANCE, FILTER, GAIN, OUTPUT, DRE, MIC, LIGHT, BUTTONS, UAC_READ],
        Model::Tiny => &[VOLUME_STEPS, VOLUME, BALANCE, MIC, LIGHT, UAC_READ],
        Model::AirLink => &[LED_BRIGHTNESS, LDAC, APTX],
        Model::K13 | Model::RetroNano => &[],
    }
}

pub const fn reports(d: &Device) -> (&'static [&'static str], &'static [&'static str]) {
    macro_rules! commands {
        ($report:literal; $($w:literal),*; $($r:literal),*) => {
            (
                &[$(concat!($report, " bb 0b 00 ?? ", $w, " 00"),)* $(concat!($report, " bb 0b 00 ?? ", $r, " 00"),)*] as &'static [&'static str],
                &[$(concat!($report, " aa 0a 00 00 ", $w),)*] as &'static [&'static str],
            )
        };
    }
    let (reads, writes) = match model(d) {
        Model::Ka15 => commands!("07"; "02","0c","07","03","05","32","20","0e","0f","10","11";),
        Model::Ja11 => commands!("02"; "02","12"; "20"),
        Model::Jiezi => commands!("07"; "02","07","12"; "0c","20"),
        Model::Melody => commands!("07"; "02","0c","07","03","04","05","32","12","06","0d"; "20"),
        Model::Tiny => commands!("07"; "02","0c","07","12","06"; "20"),
        Model::AirLink => commands!("07"; "06","46","45";),
        Model::RetroNano | Model::K13 => return (&[], &[]),
    };
    (reads, if d.read_only { &[] } else { writes })
}

fn gap(m: Model) -> u32 {
    match m {
        Model::Ka15 | Model::Ja11 | Model::AirLink => 200,
        Model::Tiny | Model::Jiezi => 50,
        _ => 100,
    }
}

impl Setting {
    /// Codec mode options count from one. Balance is a pair of left and right attenuation amounts.
    fn base(self) -> i32 { i32::from(matches!(self.0, 0x45 | 0x46)) }

    fn parse(self, bytes: &[u8]) -> Option<i32> {
        let value = match (self.0, bytes) {
            (0x07, &[left, right]) if left == 0 || right == 0 => i32::from(left) - i32::from(right),
            (0x07, _) => return None,
            (_, &[value]) => i32::from(value) - self.base(),
            _ => return None,
        };
        self.1.display(value).map(|_| value)
    }

    fn encode(self, value: i32) -> Option<Vec<u8>> {
        self.1.display(value)?;
        Some(if self.0 == BALANCE.0 {
            vec![value.max(0) as u8, (-value).max(0) as u8]
        } else {
            vec![(value + self.base()) as u8]
        })
    }

    fn frame(self, m: Model, seq: u8, data: &[u8]) -> Vec<u8> {
        // Settings frames always have a CRC, even on models whose EQ reports don't.
        let mut frame = m.frame(!data.is_empty(), seq, self.0, data);
        frame[4] = seq;
        let end = 7 + data.len();
        frame[end] = crc8(&frame[1..end]);
        frame
    }

    fn get(self, m: Model, link: &mut dyn Link, seq: u8) -> Result<i32, String> {
        let length = if self.0 == BALANCE.0 { 2 } else { 1 };
        let data = m.request(link, &self.frame(m, seq, &[]), length)?;
        self.parse(&data).ok_or_else(|| "invalid FiiO setting response".into())
    }
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Vec<(&'static str, i32)>, String> {
    let m = model(d);
    let mut values = Vec::new();
    let mut steps = if m == Model::Ja11 { Some(0) } else { None };
    for (n, &setting) in settings(m).iter().enumerate() {
        let row = if setting.0 == VOLUME.0 {
            match steps {
                Some(0) => VOLUME,
                Some(1) => VOLUME_120,
                _ => continue,
            }
        } else {
            setting
        };
        if n > 0 {
            link.wait(gap(m))?;
        }
        if let Ok(value) = row.get(m, link, n as u8) {
            if row.0 == VOLUME_STEPS.0 {
                steps = Some(value);
            }
            values.push((row.1.row.id, value));
        }
    }
    Ok(values)
}

pub fn apply(d: &Device, link: &mut dyn Link, id: &str, value: i32) -> Result<(), String> {
    let m = model(d);
    if d.read_only {
        return Err("read-only USB mode".into());
    }
    let rows = settings(m);
    let mut row = rows.iter().copied().find(|r| r.1.row.id == id || (r.0 == VOLUME.0 && id == VOLUME_120.1.row.id))
        .filter(|r| r.1.writable).ok_or("unsupported FiiO setting")?;
    if row.0 == VOLUME.0 {
        // Re-read the current scale. A value from a 120-step slider is unsafe on a 60-step device.
        if let Some(steps) = rows.iter().find(|r| r.0 == VOLUME_STEPS.0) {
            if steps.get(m, link, 0)? == 1 {
                row = VOLUME_120;
            }
            link.wait(gap(m))?;
        }
        if row.1.row.id != id {
            return Err("volume scale changed".into());
        }
    }
    let data = row.encode(value).ok_or("FiiO setting outside its range")?;
    if row.get(m, link, 0)? == value {
        return Ok(());
    }
    link.wait(gap(m))?;
    let restarts = (m == Model::Ja11 && row.0 == MIC.0) || (m == Model::Ka15 && row.0 == USB_AUDIO.0);
    if restarts {
        link.restarting();
    }
    link.send(&row.frame(m, 0, &data))?;
    if restarts {
        return Ok(());
    }
    // Consume echoes before the next request. The JA11 and some KA15 settings (notably
    // FILTER) can be silent here. Only the subsequent independent GET proves the change.
    if let Ok(echo) = link.receive(500) {
        if m == Model::AirLink && echo.get(1..3) != Some(&[0xaa, 0x0a]) {
            // Unsolicited Bluetooth status. The next GET drains any remaining reports.
            return link.wait(gap(m));
        }
        let echoed = m.payload(&echo, true, row.0, data.len());
        if echoed != Some(data.as_slice()) {
            return Err("FiiO setting echo mismatch".into());
        }
    }
    let settle = if m == Model::Ka15 && row.0 == FILTER.0 { 1000 } else { 0 };
    link.wait(gap(m) + settle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{captured::hex, devices::{device, Family, DEVICES}};

    #[derive(Default)]
    struct Capture {
        replies: Vec<Vec<u8>>,
        sent: Vec<Vec<u8>>,
        delays: Vec<u32>,
        reconnect: bool,
    }

    impl Link for Capture {
        fn send(&mut self, r: &[u8]) -> Result<(), String> {
            self.sent.push(r.to_vec());
            Ok(())
        }

        fn receive(&mut self, _: u32) -> Result<Vec<u8>, String> {
            self.replies.pop().ok_or("silent".into())
        }

        fn wait(&mut self, ms: u32) -> Result<(), String> {
            self.delays.push(ms);
            Ok(())
        }

        fn restarting(&mut self) { self.reconnect = true; }
    }

    #[test]
    fn captured_setting_changes_and_replies() {
        // Contour bench/proven, setting-filter, setting-balance, setting-mic-0,
        // setting-volume-59, setting-light and setting-output. Restore zero padding below.
        for (id, row, value, before, sent, echo, after) in [
            ("ka15", FILTER, 3, "07bb0b059303010437ee", "07aa0a0000030103feee", "", "07bb0b0595030103bdee"),
            ("ka15", BALANCE, 1, "07bb0b057507020000aaee", "07aa0a00000702010010ee", "07aa0a0576070201000aee", "07bb0b057707020100edee"),
            ("ja11", MIC, 0, "02bb0b00001201019fee", "02aa0a0000120100fdee", "", "02bb0b0001120100b6ee"),
            ("ja11", VOLUME, 59, "02bb0b000002013c96ee", "02aa0a000002013b29ee", "", "02bb0b000102013b9aee"),
            ("snowsky-tiny-a", LIGHT, 0, "07bb0b00e6060101c6ee", "07aa0a000006010029ee", "07aa0a00e7060100e6ee", "07bb0b00e80601008dee"),
            ("snowsky-melody", OUTPUT, 0, "07bb0b00fb05010187ee", "07aa0a0000050100cdee", "07aa0a00fc050100aeee", "07bb0b00fd050100d0ee"),
        ] {
            let d = device(id).unwrap();
            let m = model(d);
            let padded = |s| {
                let mut bytes = hex(s);
                bytes.resize(m.report().1, 0);
                bytes
            };
            let mut dac = Capture::default();
            if !echo.is_empty() {
                dac.replies.push(padded(echo));
            }
            dac.replies.push(padded(before));
            apply(d, &mut dac, row.1.row.id, value).unwrap();
            assert_eq!(dac.sent.len(), 2);
            assert_eq!(dac.sent[1], padded(sent));
            assert_eq!(dac.reconnect, row.0 == MIC.0);
            if row.0 == FILTER.0 {
                assert!(dac.delays.contains(&1200));
            }
            dac.replies.push(padded(after));
            assert_eq!(row.get(m, &mut dac, 1), Ok(value));
        }
    }

    #[test]
    fn report_permissions_are_model_specific_and_match_the_controls() {
        for d in DEVICES.iter().filter(|d| d.family == Family::Fiio) {
            let m = model(d);
            let (reads, writes) = reports(d);
            let rows = settings(m);
            assert_eq!(reads.len(), rows.len());
            assert_eq!(writes.len(), rows.iter().filter(|r| r.1.writable && !d.read_only).count());
            for row in rows {
                let (report, _) = m.report();
                let command = row.0;
                let query = format!("{report:02x} bb 0b 00 ?? {command:02x} 00");
                let change = format!("{report:02x} aa 0a 00 00 {command:02x}");
                assert!(reads.contains(&query.as_str()), "{}", d.name);
                assert_eq!(writes.contains(&change.as_str()), row.1.writable && !d.read_only, "{}", d.name);
                assert!(!matches!(command, 0 | 0x15..=0x1c | 0x21 | 0x30 | 0x4f));
            }
        }
    }

    #[test]
    fn refuse_unverified_rows_and_changed_volume_scale_without_sending_a_set() {
        for (id, key, value) in [("ja11", "fiio_uac", 0), ("ka15", "fiio_gain", 1), ("fiio-jiezi", "fiio_steps_read", 1),
            ("snowsky-melody", "fiio_uac_read", 1), ("ka15", "fiio_balance", -13), ("fiio-air-link", "fiio_ldac", 3)] {
            let mut dac = Capture::default();
            assert!(apply(device(id).unwrap(), &mut dac, key, value).is_err());
            assert!(dac.sent.is_empty());
        }
        let mut steps = hex("07bb0b00d70c010035ee"); // Melody has reverted to 60 steps.
        steps.resize(64, 0);
        let mut dac = Capture { replies: vec![steps], ..Default::default() };
        assert!(apply(device("snowsky-melody").unwrap(), &mut dac, "fiio_volume_120", 90).is_err());
        assert_eq!(dac.sent.len(), 1);
        assert_eq!(dac.sent[0][1], 0xbb);
        assert_eq!(LDAC.encode(0), Some(vec![1]));
        assert_eq!(APTX.parse(&[2]), Some(1));
        assert_eq!(BALANCE.parse(&[2, 1]), None);
        assert_eq!(BALANCE.encode(-12), Some(vec![0, 12]));
    }
}
