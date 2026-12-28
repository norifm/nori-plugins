//! DS3 settings use the same mailbox as its EQ. USB mode and game changes
//! can take the device off the bus. They have no in-session readback.

use super::*;
use crate::controls::Control;

const FILTERS: &[&str] =
    &["fosi_min", "fosi_lin_apod", "fosi_lin_fast", "fosi_lin_fast_lr", "fosi_lin_slow", "fosi_min_fast", "fosi_min_slow", "fosi_min_fast_ld"];
const GAINS: &[&str] = &["fosi_low", "fosi_high"];

pub const ALL: &[Control] = &[
    Control::toggle("fosi_eq"),
    Control::choice(
        "fosi_preset",
        &["fosi_jazz", "fosi_pop", "fosi_rock", "fosi_classic", "fosi_rb", "fosi_3a", "fosi_fps", "fosi_custom1", "fosi_custom2", "fosi_custom3"],
    ),
    Control::choice("fosi_filter", FILTERS),
    Control::toggle("fosi_light"),
    Control::choice("fosi_gain", GAINS),
    Control::level("fosi_volume", 0, 60),
    Control::toggle("fosi_upsampling"),
    Control::choice("fosi_filter_view", FILTERS).readonly(),
    Control::toggle("fosi_light_view").readonly(),
    Control::choice("fosi_gain_view", GAINS).readonly(),
    Control::level("fosi_volume_view", 0, 60).readonly(),
    Control::toggle("fosi_upsampling_view").readonly(),
    Control::choice("fosi_usb", &["fosi_uac2", "fosi_uac1"]),
    Control::choice("fosi_game", &["fosi_none", "fosi_fps", "fosi_surround"]),
    Control::choice("fosi_led", &["fosi_off", "fosi_steady", "fosi_slow", "fosi_fast", "fosi_breathing"]).readonly(),
    Control::level("fosi_red", 0, 255).readonly(),
    Control::level("fosi_green", 0, 255).readonly(),
    Control::level("fosi_blue", 0, 255).readonly(),
    Control::choice("fosi_format", &["fosi_pcm", "fosi_dop", "fosi_dsd"]).readonly(),
    Control::level("fosi_rate", 8000, 768000).readonly(),
];

pub const fn reports(d: &Device) -> (&'static [&'static str], &'static [&'static str]) {
    if d.bands == 8 {
        (&["01 77 a3", "01 77 97 00", "01 77 a1", "01 77 94", "01 77 98 00", "01 77 a5"], &["01 77 9d", "01 77 92", "01 77 9b", "01 77 a4"])
    } else {
        (
            &["01 77 a3", "01 77 97 00", "01 77 a1", "01 77 94", "01 77 98 00"],
            &["01 77 9d", "01 77 92", "01 77 a2", "01 77 96 00", "01 77 a0", "01 77 93", "01 77 80", "01 77 9b"],
        )
    }
}

fn mode(d: &Device, link: &mut dyn Link) -> Result<u8, String> {
    let mode = ask(link, 0x9c, 0, 0)?[3];
    if mode != u8::from(d.bands == 8) {
        return Err("USB mode differs from the attached device".into());
    }
    Ok(mode)
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Vec<(&'static str, i32)>, String> {
    let usb = mode(d, link)?;
    let version = firmware(link)?;
    if version < [1, 4, 15] || ask(link, 0x91, 0, 0)?[3..5] != [10, 7] {
        return Err("unsupported DS3 firmware or slot layout".into());
    }
    let mut rows = vec![("fosi_usb", usb as i32), ("fosi_preset", active(link)?[3] as i32)];
    if let Ok(r) = ask(link, 0x9e, 0, 0) {
        rows.push(("fosi_eq", r[3] as i32));
    }
    for (id, view, cmd) in [
        ("fosi_filter", "fosi_filter_view", 0xa3),
        ("fosi_light", "fosi_light_view", 0x97),
        ("fosi_gain", "fosi_gain_view", 0xa1),
        ("fosi_volume", "fosi_volume_view", 0x94),
        ("fosi_upsampling", "fosi_upsampling_view", 0x81),
    ] {
        if let Ok(r) = ask(link, cmd, 0, 0) {
            rows.push((if usb == 0 { id } else { view }, if cmd == 0x97 { r[4] } else { r[3] } as i32));
        }
    }
    if usb == 1 {
        if let Ok(r) = ask(link, 0xa5, 0, 0) {
            rows.push(("fosi_game", r[3] as i32));
        }
    }
    if let Ok(r) = ask(link, 0x98, 0, 0) {
        rows.extend([("fosi_led", r[7] as i32), ("fosi_red", r[4] as i32), ("fosi_green", r[5] as i32), ("fosi_blue", r[6] as i32)]);
    }
    if let Ok(r) = ask(link, 0x9f, 0, 0) {
        rows.extend([("fosi_rate", word(&r, 3)), ("fosi_format", r[7] as i32)]);
    }
    rows.retain(|(id, v)| ALL.iter().any(|c| c.row.id == *id && c.display(*v).is_some()));
    Ok(rows)
}

pub fn apply(d: &Device, link: &mut dyn Link, id: &str, value: i32) -> Result<(), String> {
    if !ALL.iter().any(|c| c.row.id == id && c.writable && c.display(value).is_some()) {
        return Err("invalid DS3 control or value".into());
    }
    let v = value as u8;
    let usb = mode(d, link)?;
    let version = firmware(link)?;
    if version < [1, 4, 15] || ask(link, 0x91, 0, 0)?[3..5] != [10, 7] {
        return Err("unsupported DS3 firmware or slot layout".into());
    }
    if id == "fosi_preset" {
        if active(link)?[3] != v {
            tell(link, &report(0x92, v, 0), 3, 50)?;
        }
        return Ok(());
    }
    let (read_cmd, write_cmd) = match id {
        "fosi_usb" => (0x9c, 0x9b),
        "fosi_game" if usb == 1 => (0xa5, 0xa4),
        "fosi_eq" => (0x9e, 0x9d),
        "fosi_volume" if usb == 0 => (0x94, 0x93),
        "fosi_filter" if usb == 0 => (0xa3, 0xa2),
        "fosi_light" if usb == 0 => (0x97, 0x96),
        "fosi_gain" if usb == 0 => (0xa1, 0xa0),
        "fosi_upsampling" if usb == 0 => (0x81, 0x80),
        _ => return Err("setting unavailable in this USB mode".into()),
    };
    let before = ask(link, read_cmd, 0, 0)?[if read_cmd == 0x97 { 4 } else { 3 }];
    if !ALL.iter().any(|c| c.row.id == id && c.display(before as i32).is_some()) {
        return Err("unexpected current value".into());
    }
    if before == v {
        return Ok(());
    }
    // Never disable another feature in response to a single switch change.
    if usb == 0 && v == 1 {
        if id == "fosi_eq" && ask(link, 0x81, 0, 0)?[3] != 0 {
            return Err("turn off upsampling first".into());
        }
        if id == "fosi_upsampling" && ask(link, 0x9e, 0, 0)?[3] != 0 {
            return Err("turn off the DAC EQ first".into());
        }
    }
    match write_cmd {
        0x9b | 0xa4 => {
            link.restarting();
            link.send(&report(write_cmd, v, 0))
        }
        0x96 => tell(link, &report(write_cmd, 0, v), 4, 50),
        _ => tell(link, &report(write_cmd, v, 0), 3, 50),
    }
}
