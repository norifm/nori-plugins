use super::*;
use crate::{
    captured::hex,
    devices::{device, DEVICES},
};

struct Ds3 {
    active: u8,
    target: u8,
    explicit: bool,
    usb: u8,
    upsampling: u8,
    firmware: [u8; 3],
    enabled: bool,
    read_only: bool,
    drop_band: Option<u8>,
    mailbox: Report,
    departed: bool,
    values: [u8; 256],
    stale: bool,
    writes: Vec<Report>,
    bands: [Report; 32],
}

impl Default for Ds3 {
    fn default() -> Self {
        Self {
            active: 7,
            target: 7,
            explicit: false,
            usb: 0,
            upsampling: 0,
            firmware: [1, 6, 0x0a],
            enabled: true,
            read_only: false,
            drop_band: None,
            mailbox: [0; 64],
            departed: false,
            values: [0; 256],
            stale: false,
            writes: vec![],
            bands: [[0; 64]; 32],
        }
    }
}

impl Link for Ds3 {
    fn restarting(&mut self) {
        self.departed = true;
    }

    fn send(&mut self, r: &[u8]) -> Result<(), String> {
        if self.departed {
            assert!(matches!(r[2], 0x9b | 0xa4));
        }
        let r: Report = r.try_into().unwrap();
        assert_eq!(&r[..2], &[1, 0x77]);
        let mut reply = r;
        match r[2] {
            0xa6 => reply[3..6].copy_from_slice(&self.firmware),
            0x91 => reply[3..5].copy_from_slice(&[10, 7]),
            0x9e => reply[3] = self.enabled as u8,
            0x8b => {
                if r[3] == 0xff {
                    reply[3] = self.active;
                }
                reply[4..8].copy_from_slice(&(-3_i32).to_le_bytes());
                reply[8..14].copy_from_slice(b"user 1");
            }
            0x9c => reply[3] = self.usb,
            0x81 => reply[3] = self.upsampling,
            0x97 => reply[4] = self.values[0x97],
            0x98 => reply[4..8].copy_from_slice(&[255, 0, 0, 1]),
            cmd @ (0xa3 | 0xa1 | 0x94 | 0xa5) => reply[3] = self.values[cmd as usize],
            0x9f => reply[3..7].copy_from_slice(&48000_i32.to_le_bytes()),
            0x8e => reply[5..22].copy_from_slice(&self.bands[r[4] as usize][5..22]),
            cmd => {
                self.writes.push(r);
                match cmd {
                    0x8d => {
                        if self.drop_band != Some(r[4]) {
                            self.bands[r[4] as usize] = r;
                        }
                    }
                    0x8c => (),
                    0x92 => {
                        self.active = r[3];
                        reply[3] = 0;
                    }
                    0x9d => self.enabled = r[3] == 1,
                    0x80 => self.upsampling = r[3],
                    0x9b => {
                        assert!(self.departed);
                        self.usb = r[3];
                    }
                    0x96 => {
                        assert_eq!(r[3], 0);
                        self.values[0x97] = r[4];
                    }
                    cmd @ (0xa2 | 0xa0 | 0x93 | 0xa4) => self.values[cmd as usize + 1] = r[3],
                    _ => panic!("unexpected command {cmd:#x}"),
                }
            }
        }
        self.mailbox = reply;
        self.stale = true;
        Ok(())
    }

    fn get_report(&mut self, feature: bool, id: u8, size: u16) -> Result<Vec<u8>, String> {
        assert_eq!((feature, id, size), (true, 1, 64));
        // Simulate the old response still in the mailbox after every command.
        if std::mem::take(&mut self.stale) {
            return Ok(vec![0; 64]);
        }
        Ok(self.mailbox.to_vec())
    }

    fn target(&self) -> Option<u8> {
        Some(self.target)
    }
    fn explicit(&self) -> bool {
        self.explicit
    }
    fn read_only(&mut self) {
        self.read_only = true;
    }
}

fn peak() -> Curve {
    Curve { preamp_db: -3., bands: vec![Band { kind: BandKind::Peaking, freq_hz: 1000., q: 1., gain_db: 3. }] }
}

#[test]
fn matches_every_persistent_report_of_the_ds3_peak_capture() {
    // Contour bench/proven/fosi-audio-ds3/eq-pk.log, output reports with trailing zeros omitted.
    let d = device("fosi-audio-ds3").unwrap();
    let mut dac = Ds3::default();
    let c = rounded(d, peak()).unwrap();
    write(d, &mut dac, &c).unwrap();
    store(d, &mut dac, &c).unwrap();
    let capture = include_str!("../../captures/fosi/eq-pk.txt")
        .lines()
        .map(|l| {
            let mut bytes = hex(l);
            bytes.resize(64, 0);
            Report::try_from(bytes).unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(dac.writes, capture);
    let back = read(d, &mut dac).unwrap();
    assert_eq!(back.slot, Some(7));
    assert_eq!(back.curve.bands.len(), 1);
    assert_eq!(back.curve.bands[0].q, 1.);
    assert_eq!(back.curve.preamp_db, -3.);
}

#[test]
fn usb_modes_and_slot_destinations_are_distinct() {
    let d = DEVICES.iter().find(|d| d.vendor == 0x20b1 && d.product == 0x80d5).unwrap();
    let mut dac = Ds3 { usb: 1, active: 0, enabled: false, explicit: true, target: destination(d, 3).unwrap(), ..Ds3::default() };
    assert_eq!(read_target(d, &mut dac, 9).unwrap().slot, Some(9));
    write(d, &mut dac, &peak()).unwrap();
    assert!(dac.enabled);
    assert_eq!(dac.active, 9);
    assert_eq!(dac.writes.iter().filter(|w| w[2] == 0x8d && w[3] == 9).count(), 8);
}

#[test]
fn refuses_a_changed_or_unsafe_destination_and_stops_on_a_missed_write() {
    let d = device("fosi-audio-ds3").unwrap();
    for mut dac in [
        Ds3 { active: 1, target: 1, ..Ds3::default() },
        Ds3 { active: 8, ..Ds3::default() },
        Ds3 { upsampling: 1, ..Ds3::default() },
        Ds3 { usb: 1, ..Ds3::default() },
        Ds3 { firmware: [1, 4, 0x14], ..Ds3::default() },
    ] {
        assert!(write(d, &mut dac, &peak()).is_err());
        assert!(dac.writes.is_empty());
    }
    let mut dac = Ds3 { drop_band: Some(0), ..Ds3::default() };
    assert!(write(d, &mut dac, &peak()).is_err());
    assert_eq!(dac.writes.len(), 1);
}

#[test]
fn register_compensation_round_trips_at_the_reported_sample_rate() {
    for rate in [44100., 48000., 96000.] {
        for kind in [BandKind::LowShelf, BandKind::HighShelf, BandKind::BandPass, BandKind::Peaking] {
            let b = Band { kind, freq_hz: 1000., q: 0.71, gain_db: if kind == BandKind::BandPass { 0. } else { -3. } };
            let frame = band_frame(7, 1, Some(&b), rate).unwrap();
            let played = decode(&frame, rate).unwrap().unwrap();
            assert_eq!((played.kind, played.freq_hz, played.q, played.gain_db), (kind, b.freq_hz, b.q, b.gain_db));
        }
    }
}

#[test]
fn settings_allow_one_action_in_the_current_mode_and_recheck_the_other_switch() {
    let d = device("fosi-audio-ds3").unwrap();
    let mut dac = Ds3::default();
    let rows = settings::read(d, &mut dac).unwrap();
    assert!(rows.contains(&("fosi_rate", 48000)));
    assert!(rows.contains(&("fosi_red", 255)));
    assert!(!rows.iter().any(|(key, _)| *key == "fosi_game"));
    for (id, value) in [("fosi_rate", 48000), ("fosi_upsampling", 1), ("fosi_volume", 61), ("fosi_game", 0), ("fosi_gain", -1)] {
        assert!(settings::apply(d, &mut dac, id, value).is_err());
    }
    assert!(dac.writes.is_empty());
    let changes = [
        ("fosi_preset", 3, 0x92),
        ("fosi_filter", 7, 0xa2),
        ("fosi_light", 1, 0x96),
        ("fosi_volume", 29, 0x93),
        ("fosi_gain", 1, 0xa0),
        ("fosi_eq", 0, 0x9d),
        ("fosi_upsampling", 1, 0x80),
    ];
    for (i, (id, value, cmd)) in changes.into_iter().enumerate() {
        settings::apply(d, &mut dac, id, value).unwrap();
        assert_eq!(dac.writes.len(), i + 1);
        assert_eq!(dac.writes[i][2], cmd);
        assert!(settings::read(d, &mut dac).unwrap().contains(&(id, value)));
    }
    assert!(settings::apply(d, &mut dac, "fosi_eq", 1).is_err());
    assert_eq!(dac.writes.len(), changes.len());
    settings::apply(d, &mut dac, "fosi_usb", 1).unwrap();
    assert!(dac.departed);
    dac.departed = false;
    let uac1 = DEVICES.iter().find(|d| d.vendor == 0x20b1 && d.product == 0x80d5).unwrap();
    assert!(settings::read(d, &mut dac).is_err());
    let rows = settings::read(uac1, &mut dac).unwrap();
    assert!(rows.contains(&("fosi_game", 0)));
    assert!(rows.contains(&("fosi_filter_view", 7)));
    assert!(!rows.iter().any(|(key, _)| *key == "fosi_filter"));
    assert!(settings::apply(uac1, &mut dac, "fosi_filter_view", 1).is_err());
    assert!(settings::apply(uac1, &mut dac, "fosi_filter", 1).is_err());
    settings::apply(uac1, &mut dac, "fosi_game", 2).unwrap();
    assert!(dac.departed);
    assert_eq!(dac.writes.last().unwrap()[..4], [1, 0x77, 0xa4, 2]);
}
