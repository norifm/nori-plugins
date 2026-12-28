//! Only a tap of Read settings queries hardware. Stage one change at a time, and
//! bind it to that enumeration, so plugging another unit in cannot redirect Apply.

use super::{protocol, refused, Hid, UsbDac};
use crate::{controls::Control, devices::Device, fiio, fosi, ktmicro, moondrop, walkplay};
use nori_plugin_sdk::{
    rows,
    types::{Error, Value},
    Lifecycle, Row, RowKind,
};

const GROUPS: &[&[Control]] = &[ktmicro::settings::ALL, fiio::settings::ALL, walkplay::settings::ALL, moondrop::settings::ALL, fosi::settings::ALL];
const BANKS: &[(&str, &[&str])] = &[
    ("one", &["current", "custom"]),
    ("three", &["current", "user1", "user2", "user3"]),
    ("ten", &["current", "user1", "user2", "user3", "user4", "user5", "user6", "user7", "user8", "user9", "user10"]),
];
// These models implement a volume ceiling as extra attenuation in the saved preamp.
// The DAC cannot report the two components separately, so remember this part locally.
const CUTS: &[(&str, &str, f64)] = &[("crinear-protocol-micro", "micro_cut", 1.), ("truthear-keyx", "keyx_cut", 2.)];

pub(super) fn attenuation(d: &Device) -> Option<f32> {
    let Some(&(_, key, step)) = CUTS.iter().find(|c| c.0 == d.key) else { return Some(0.) };
    match rows::get(key) {
        Some(Value::Level(db)) if (-30.0..=0.).contains(&db) && db % step == 0. => Some(db as f32),
        None => Some(0.),
        _ => None,
    }
}

const COUNT: usize = {
    let mut count = 3 + BANKS.len() + CUTS.len();
    let mut i = 0;
    while i < GROUPS.len() {
        count += GROUPS[i].len();
        i += 1;
    }
    count
};

pub(super) const ROWS: [Row; COUNT] = {
    let mut result = [Row::new("refresh", RowKind::Action); COUNT];
    result[1] = Row::new("attached", RowKind::Status);
    let mut i = 0;
    while i < BANKS.len() {
        result[i + 2] = Row::choice(BANKS[i].0, BANKS[i].1, 0).hint("bank_hint");
        i += 1;
    }
    let mut next = i + 2;
    i = 0;
    while i < CUTS.len() {
        let (_, id, step) = CUTS[i];
        result[next] = Row::level(id, -30., 0., step, 0.).unit("decibels").hint("cut_hint");
        next += 1;
        i += 1;
    }
    i = 0;
    while i < GROUPS.len() {
        let mut j = 0;
        while j < GROUPS[i].len() {
            result[next] = GROUPS[i][j].row;
            next += 1;
            j += 1;
        }
        i += 1;
    }
    result[next] = Row::new("usb_apply", RowKind::Action).hint("apply_hint");
    result
};

fn controls() -> impl Iterator<Item = &'static Control> {
    GROUPS.iter().flat_map(|group| group.iter())
}

fn bank(d: &Device) -> Option<&'static str> {
    BANKS.iter().rev().find(|(_, options)| d.destination((options.len() - 1) as u8).is_some()).map(|b| b.0)
}

#[derive(Default)]
pub(super) struct Panel {
    unit: Option<String>,
    device: Option<&'static Device>,
    values: Vec<(&'static str, i32)>,
    pending: Option<(&'static str, i32)>,
    // After a restart only compare on the next read. Never repeat the command.
    reconnect: Option<(&'static str, &'static str, i32)>,
    choice: u8,
    readonly: bool,
}

impl Panel {
    pub(super) fn destination(&self, hid: &Hid) -> Option<u8> {
        if self.unit.as_ref() == Some(&hid.unit) && self.device.is_some_and(|d| d.key == hid.device.key) {
            hid.device.destination(self.choice)
        } else {
            None
        }
    }

    fn reset(&mut self, message: &str) {
        *self = Self::default();
        for r in &ROWS[2..] {
            rows::set_shown(r.id, false, false);
        }
        rows::set_status("attached", message, &[]);
    }

    fn show(&self) {
        let mut values = Vec::new();
        for c in controls() {
            let current = self.values.iter().find(|v| v.0 == c.row.id);
            // The cable accepts only the command to activate Custom. Hide it once active.
            let visible = current.filter(|v| v.0 != "md_activate" || v.1 == 0).and_then(|v| c.display(v.1));
            rows::set_shown(c.row.id, visible.is_some(), c.writable && !self.readonly);
            if let Some(value) = visible {
                values.push((c.row.id.into(), value));
            }
        }
        rows::set(&values);
        rows::set_shown("usb_apply", false, false);
    }

    fn refresh(&mut self) -> Result<(), Error> {
        let mut hid = Hid::open(None)?;
        let d = hid.device;
        let values = d.settings(&mut hid).map_err(protocol)?;
        if self.unit.as_ref() != Some(&hid.unit) || self.device.is_none_or(|old| old.product != d.product) {
            self.choice = 0;
        }
        self.readonly = hid.readonly;
        self.device = Some(d);
        self.unit = Some(hid.unit);
        self.pending = None;
        self.values = values;
        for &(model, key, _) in CUTS {
            rows::set_shown(key, d.key == model, !self.readonly);
        }
        for &(key, _) in BANKS {
            let active = bank(d) == Some(key) && !self.readonly;
            rows::set_shown(key, active, active);
            if active {
                rows::set(&[(key.into(), Value::Choice(self.choice.into()))]);
            }
        }
        self.show();
        let status = match self.reconnect.take() {
            Some((model, id, value)) if model == d.key => {
                if self.values.contains(&(id, value)) { "matches" } else { "mismatch" }
            }
            _ if self.values.is_empty() && bank(d).is_none() && !CUTS.iter().any(|c| c.0 == d.key) => "eq_only",
            _ => "connected",
        };
        rows::set_status("attached", status, &[d.name.into()]);
        Ok(())
    }

    fn change(&mut self, row: &str, value: &Value) {
        let Some(d) = self.device else { return };
        if bank(d) == Some(row) {
            if let Value::Choice(v) = value {
                self.choice = u8::try_from(*v).ok().filter(|n| d.destination(*n).is_some()).unwrap_or(0);
            }
            return;
        }
        let Some(c) = controls().find(|c| c.row.id == row) else { return };
        let Some((id, old)) = self.values.iter().find(|v| v.0 == row) else { return };
        if self.readonly {
            return;
        }
        if let Some((other, _)) = self.pending.filter(|p| p.0 != row) {
            // Moving to a different control discards the previous unsent edit.
            let previous = controls().find(|c| c.row.id == other);
            if let Some(v) = self.values.iter().find(|v| v.0 == other).and_then(|v| previous?.display(v.1)) {
                rows::set(&[(other.into(), v)]);
            }
        }
        self.pending = c.parse(value).filter(|n| n != old).map(|v| (*id, v));
        rows::set_shown("usb_apply", self.pending.is_some(), self.pending.is_some());
    }

    fn apply(&mut self) -> Result<(), Error> {
        let (id, value) = self.pending.take().ok_or_else(|| refused("No pending setting"))?;
        let mut hid = Hid::open(None)?;
        let d = hid.device;
        if self.readonly || hid.readonly || self.unit.as_ref() != Some(&hid.unit) || self.device.is_none_or(|old| old.key != d.key || old.product != d.product)
        {
            return Err(refused("The DAC changed"));
        }
        let previous = self.values.iter().find(|v| v.0 == id);
        let fresh = d.settings(&mut hid).map_err(protocol)?;
        if hid.readonly || previous.is_none() || previous != fresh.iter().find(|v| v.0 == id) {
            return Err(refused("The setting changed"));
        }
        d.apply(&mut hid, id, value).map_err(protocol)?;
        if hid.restarting {
            self.reset("reconnect");
            self.reconnect = Some((d.key, id, value));
        } else {
            let values = d.settings(&mut hid).map_err(protocol)?;
            if !values.contains(&(id, value)) {
                return Err(refused("The setting did not read back"));
            }
            self.values = values;
            self.readonly = hid.readonly;
            self.show();
            rows::set_status("attached", "verified", &[d.name.into()]);
        }
        Ok(())
    }
}

impl Lifecycle for UsbDac {
    fn start(&mut self) {
        self.panel.reset("idle");
    }

    fn changed(&mut self, row: String, value: Value) {
        self.panel.change(&row, &value);
    }

    fn action(&mut self, id: String) {
        let result = match id.as_str() {
            "refresh" => self.panel.refresh(),
            "usb_apply" => self.panel.apply(),
            _ => return,
        };
        if let Err(e) = result {
            nori_plugin_sdk::log::write(nori_plugin_sdk::log::Level::Info, &e.detail);
            let reconnect = self.panel.reconnect.take();
            self.panel.reset(if id == "usb_apply" { "unconfirmed" } else { "not_found" });
            self.panel.reconnect = reconnect;
        }
    }
}
