//! An explicit user action can reselect Custom when a cable restarts on a factory preset.

use super::*;
use crate::controls::Control;

pub const ALL: &[Control] = &[
    Control::choice("md_dusk", &["md_custom", "md_default", "md_v", "md_harman", "md_bass_plus", "md_diffuse"]),
    Control::choice("md_may", &["md_custom", "md_standard", "md_bass", "md_reference", "md_no_bass", "md_harman_style"]).readonly(),
    Control::toggle("md_activate"),
    Control::level("md_bank", 0, 255).readonly(),
    Control::level("md_pre", -300, 0).tenths(),
    Control::level("md_pre_view", -1280, 0).tenths().readonly(),
    Control::level("md_global", -180, 0).tenths().readonly(),
];

pub const fn reports(d: &Device) -> (&'static [&'static str], &'static [&'static str]) {
    match d.product {
        DUSK => (&[], &["01 00 0d 00 5a 00 00 23 2d b3 5a 00 00 00"]),
        MAY => (&[], &["01 00 0d 00 5a 00 00 23 2d b3 5a 00 00 00 00 00 00 00"]),
        DAWN => (&[], &["4b 01 23 02"]),
        _ => (&[], &[]),
    }
}

pub fn read(d: &Device, link: &mut dyn Link) -> Result<Vec<(&'static str, i32)>, String> {
    let tenths = |db: f32| (db * 10. + 0.5).floor() as i32;
    match d.product {
        DUSK => Ok(vec![("md_dusk", cable::preset(link)? as i32)]),
        MAY => {
            let index = cable::preset(link)?;
            Ok(vec![("md_may", index as i32), ("md_activate", i32::from(index == 0))])
        }
        MINI | DAWN => {
            let slot = if d.product == MINI { native::mini_bank(link)? } else { native::bank(link)? };
            let mut rows = vec![("md_bank", slot as i32)];
            if let Ok(pre) = native::preamp(link) {
                let edit = d.product == DAWN && matches!(slot, 7 | 9) && pre >= -30.;
                rows.push((if edit { "md_pre" } else { "md_pre_view" }, tenths(pre)));
            }
            if d.product == DAWN {
                if let Ok(gain) = native::global_gain(link) {
                    rows.push(("md_global", tenths(gain)));
                }
            }
            Ok(rows)
        }
        _ => Err("unknown DAC".into()),
    }
}

pub fn apply(d: &Device, link: &mut dyn Link, id: &str, value: i32) -> Result<(), String> {
    match (d.product, id, value) {
        (DUSK, "md_dusk", 0..=5) | (MAY, "md_activate", 1) => {
            let index = if d.product == MAY { 0 } else { value as u8 };
            if cable::preset(link)? != index {
                cable::select(d, link, index)?;
            }
            Ok(())
        }
        (DAWN, "md_pre", -300..=0) => native::set_dawn_preamp(link, value),
        _ => Err("unsupported setting or value".into()),
    }
}
