//! The host owns the USB session and authorizes each phase. We retain only the selected
//! hardware identity, destination and rounded values needed across calls in a save.

use crate::devices::{Device, Family, DEVICES, FILTER_INDEX, MODELS};
use crate::{moondrop, Link};
use nori_plugin_sdk::onboard_eq::{Curve, State};
use nori_plugin_sdk::types::{Error, ErrorKind};
use nori_plugin_sdk::usb_hid::{connected, Connection};
use nori_plugin_sdk::{usb_reports, Category, Equalizer, EqualizerPort, Manifest, OnboardEq, UsbFilter};

mod panel;

#[derive(Default)]
struct UsbDac {
    last: Option<Destination>,
    expected: Option<Curve>,
    stored: bool,
    panel: panel::Panel,
}

#[derive(Clone)]
struct Destination {
    device: &'static Device,
    unit: String,
    slot: Option<u8>,
    explicit: bool,
    writable: bool,
}

struct Hid {
    dac: Connection,
    unit: String,
    device: &'static Device,
    slot: Option<u8>,
    explicit: bool,
    expected: Option<Curve>,
    readonly: bool,
    restarting: bool,
}

impl Link for Hid {
    fn send(&mut self, r: &[u8]) -> Result<(), String> {
        self.dac.send(r).map_err(|e| e.detail)
    }
    fn receive(&mut self, ms: u32) -> Result<Vec<u8>, String> {
        self.dac.receive(ms).map_err(|e| e.detail)
    }
    fn get_report(&mut self, feature: bool, id: u8, size: u16) -> Result<Vec<u8>, String> {
        usb_reports::get_report(&self.dac, feature, id, size).map_err(|e| e.detail)
    }
    fn wait(&mut self, mut ms: u32) -> Result<(), String> {
        while ms > 0 {
            let pause = ms.min(1000);
            usb_reports::wait(&self.dac, pause).map_err(|e| e.detail)?;
            ms -= pause;
        }
        Ok(())
    }
    fn target(&self) -> Option<u8> {
        self.slot
    }
    fn explicit(&self) -> bool {
        self.explicit
    }
    fn expected(&self) -> Option<&Curve> {
        self.expected.as_ref()
    }
    fn read_only(&mut self) {
        self.readonly = true;
    }
    fn restarting(&mut self) {
        self.restarting = true;
    }
}

fn refused(detail: &str) -> Error {
    Error { kind: ErrorKind::Refused, detail: detail.into() }
}

fn protocol(detail: String) -> Error {
    Error { kind: ErrorKind::Parse, detail }
}

impl Hid {
    // An EQ request names its output. The settings page requires exactly one supported DAC.
    fn open(id: Option<&str>) -> Result<Self, Error> {
        let mut found = connected().into_iter().filter_map(|usb| {
            let d = DEVICES.iter().find(|d| id.is_none_or(|id| id == d.id) && d.matches(usb.vendor, usb.product, &usb.name))?;
            Some((d, usb.id))
        });
        let (device, unit) = found.next().ok_or(Error { kind: ErrorKind::NotFound, detail: "No matching USB DAC".into() })?;
        if found.next().is_some() {
            return Err(refused("More than one matching DAC is attached"));
        }
        let dac = Connection::open(&unit)?;
        Ok(Self { dac, unit, device, slot: None, explicit: false, expected: None, readonly: device.read_only, restarting: false })
    }

    fn destination(&mut self, target: &Destination) -> Result<(), Error> {
        if self.unit != target.unit || self.device.key != target.device.key || !target.writable || self.readonly {
            return Err(refused("The DAC or its write access changed"));
        }
        self.slot = target.slot;
        self.explicit = target.explicit;
        Ok(())
    }
}

impl OnboardEq for UsbDac {
    fn read(&mut self, id: String) -> Result<State, Error> {
        let mut hid = Hid::open(Some(&id))?;
        let d = hid.device;
        let verifying = usb_reports::verifying(&hid.dac);
        let selected = if verifying {
            let target = self.last.as_ref().filter(|t| t.device.key == d.key && t.device.product == d.product).ok_or_else(|| refused("The DAC changed"))?;
            hid.slot = target.slot;
            // SnowSky's stale slot after band traffic is valid only between SELECT and SAVE.
            if self.stored && d.family == Family::Fiio {
                hid.slot = None;
            }
            hid.explicit = target.explicit;
            hid.expected = self.expected.clone();
            target.slot.filter(|_| target.explicit)
        } else {
            self.last = None;
            self.expected = None;
            self.stored = false;
            self.panel.destination(&hid)
        };
        let active = match (d.family, selected) {
            (Family::Fosi, Some(slot)) if !verifying => crate::fosi::read_target(d, &mut hid, slot),
            // These cables return to a factory preset on boot. Verify the saved bank,
            // never send a preset change to a newly enumerated USB device.
            (Family::MoondropGen1, _) if selected.is_some() || (verifying && self.stored) => moondrop::read_custom(d, &mut hid),
            _ => d.read(&mut hid),
        }
        .map_err(protocol)?;
        if verifying && active.slot != self.last.as_ref().and_then(|t| t.slot) {
            return Err(refused("The device switched banks during the save"));
        }
        let slot = selected.or(active.slot);
        let saving = if hid.readonly { None } else { d.saving(slot) };
        if !verifying {
            self.last = Some(Destination { device: d, unit: hid.unit, slot, explicit: selected.is_some(), writable: saving.is_some() });
        }
        let label = match (d.family, slot) {
            (Family::WalkPlay, _) | (_, None) => None,
            (_, Some(n)) if selected.is_some() => Some(format!("→ {}", d.slot(n))),
            (_, Some(n)) => Some(d.slot(n)),
        };
        Ok(State { slot: label, curve: active.curve, saving })
    }

    fn rounded(&mut self, id: String, mut curve: Curve) -> Option<Curve> {
        let t = self.last.as_ref().filter(|t| t.device.id == id && t.writable)?;
        let cut = panel::attenuation(t.device)?;
        if cut < 0. {
            curve.preamp_db = (curve.preamp_db + cut).max(-30.);
        }
        t.device.rounded(curve)
    }

    fn write(&mut self, id: String, curve: Curve) -> Result<(), Error> {
        let mut hid = Hid::open(Some(&id))?;
        let t = self.last.as_ref().ok_or_else(|| refused("Read the DAC before writing"))?;
        hid.destination(t)?;
        hid.device.write(&mut hid, &curve).map_err(protocol)?;
        self.expected = Some(curve);
        Ok(())
    }

    fn store(&mut self, id: String, curve: Curve) -> Result<(), Error> {
        let mut hid = Hid::open(Some(&id))?;
        let t = self.last.as_ref().ok_or_else(|| refused("No pending save"))?;
        hid.destination(t)?;
        hid.expected = self.expected.clone();
        hid.device.store(&mut hid, &curve).map_err(protocol)?;
        self.stored = true;
        Ok(())
    }
}

const FILTERS: [UsbFilter; FILTER_INDEX.len()] = {
    let mut all = [DEVICES[0].filter(); FILTER_INDEX.len()];
    let mut n = 0;
    while n < all.len() {
        all[n] = DEVICES[FILTER_INDEX[n]].filter();
        n += 1;
    }
    all
};

const EQUALIZERS: [Equalizer; MODELS] = {
    let mut all = [Equalizer { id: "", name: "", port: EqualizerPort::Usb, outputs: &[] }; MODELS];
    let mut n = 0;
    while n < MODELS {
        let d = &DEVICES[n];
        all[n] = Equalizer { id: d.id, name: d.name, port: EqualizerPort::Usb, outputs: d.outputs };
        n += 1;
    }
    all
};

const MANIFEST: Manifest =
    Manifest { usb: &FILTERS, equalizers: &EQUALIZERS, rows: &panel::ROWS, category: Category::Device, ..Manifest::new("fm.nori.usb-dac") };

nori_plugin_sdk::plugin!(UsbDac, MANIFEST, onboard_eq, lifecycle);
