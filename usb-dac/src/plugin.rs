//! The DACs in nori: each `onboard-eq` call opens the DAC, asks what it needs and lets it go. nori holds it
//! open over the steps of a save, and sends nothing the filters below don't list for the step.

use nori_plugin_sdk::onboard_eq::{Curve, State};
use nori_plugin_sdk::types::{Error, ErrorKind};
use nori_plugin_sdk::usb_hid::{connected, Connection};
use nori_plugin_sdk::{Category, Equalizer, EqualizerPort, Manifest, OnboardEq, UsbFilter};

use crate::devices::{device, Device, Protocol, DEVICES};
use crate::{fiio, ka15, walkplay, Link};

/// How long a reply is waited for.
const REPLY_MS: u32 = 500;

#[derive(Default)]
struct UsbDac;

struct Hid {
    dac: Connection,
    /// Why the last report failed, as nori says it: a DAC the user hasn't allowed isn't one that is silent.
    failed: Option<Error>,
}

impl Link for Hid {
    fn ask(&mut self, report: &[u8]) -> Result<Vec<u8>, String> {
        let answer = self.dac.send(report).and_then(|()| self.dac.receive(REPLY_MS));
        answer.map_err(|e| {
            let said = e.detail.clone();
            self.failed = Some(e);
            said
        })
    }
}

fn error(kind: ErrorKind, detail: impl Into<String>) -> Error {
    Error { kind, detail: detail.into() }
}

/// `f` with device `id`, the only one of its model attached.
fn with<R>(id: &str, f: impl FnOnce(&'static Device, &mut Hid) -> Result<R, String>) -> Result<R, Error> {
    let d = device(id).ok_or_else(|| error(ErrorKind::NotFound, format!("no DAC {id}")))?;
    let mut found = connected().into_iter().filter(|c| (c.vendor, c.product) == (d.vendor, d.product));
    let one = found.next().ok_or_else(|| error(ErrorKind::NotFound, "not attached"))?;
    if found.next().is_some() {
        return Err(error(ErrorKind::Refused, "two of them are attached, and which one plays is unknown"));
    }
    let mut hid = Hid { dac: Connection::open(&one.id)?, failed: None };
    f(d, &mut hid).map_err(|why| hid.failed.take().unwrap_or_else(|| error(ErrorKind::Parse, why)))
}

/// Saving is proven for the KA15 alone.
fn saves(id: &str) -> bool {
    id == "ka15"
}

fn read_only() -> Error {
    error(ErrorKind::Refused, "only the FiiO KA15 can be saved to")
}

impl OnboardEq for UsbDac {
    fn read(&mut self, device: String) -> Result<State, Error> {
        with(&device, |d, hid| {
            let a = d.read(hid)?;
            let saving = (saves(d.id) && a.slot == Some(ka15::USER1)).then(ka15::saving);
            Ok(State { slot: a.slot.map(|s| d.slot(s)), curve: a.curve, saving })
        })
    }

    fn rounded(&mut self, device: String, curve: Curve) -> Option<Curve> {
        if saves(&device) { ka15::rounded(curve) } else { None }
    }

    fn write(&mut self, device: String, curve: Curve) -> Result<(), Error> {
        if !saves(&device) {
            return Err(read_only());
        }
        with(&device, |_, hid| ka15::write(hid, &curve))
    }

    fn store(&mut self, device: String, _: Curve) -> Result<(), Error> {
        if !saves(&device) {
            return Err(read_only());
        }
        with(&device, |_, hid| ka15::store(hid))
    }
}

const fn filter(d: &Device) -> UsbFilter {
    match d.protocol {
        Protocol::WalkPlay(_) => UsbFilter::new(d.vendor, d.product, d.interface, walkplay::READS),
        Protocol::Fiio(fiio::Quirks::KA15) => UsbFilter::new(d.vendor, d.product, d.interface, fiio::starts(fiio::Quirks::KA15)).saved(ka15::WRITES, ka15::STORES),
        Protocol::Fiio(q) => UsbFilter::new(d.vendor, d.product, d.interface, fiio::starts(q)),
    }
}

const FILTERS: [UsbFilter; DEVICES.len()] = {
    let mut all = [filter(&DEVICES[0]); DEVICES.len()];
    let mut n = 1;
    while n < DEVICES.len() {
        all[n] = filter(&DEVICES[n]);
        n += 1;
    }
    all
};

/// Each DAC's output goes by the DAC's name or the one it gives itself.
const OUTPUTS: [[&str; 2]; DEVICES.len()] = {
    let mut all = [[""; 2]; DEVICES.len()];
    let mut n = 0;
    while n < DEVICES.len() {
        all[n] = [DEVICES[n].output, DEVICES[n].name];
        n += 1;
    }
    all
};

const EQUALIZERS: [Equalizer; DEVICES.len()] = {
    let mut all = [Equalizer { id: "", name: "", port: EqualizerPort::Usb, outputs: &[] }; DEVICES.len()];
    let mut n = 0;
    while n < DEVICES.len() {
        all[n] = Equalizer { id: DEVICES[n].id, name: DEVICES[n].name, port: EqualizerPort::Usb, outputs: &OUTPUTS[n] };
        n += 1;
    }
    all
};

const MANIFEST: Manifest = Manifest { usb: &FILTERS, equalizers: &EQUALIZERS, category: Category::Device, ..Manifest::new("fm.nori.usb-dac") };
nori_plugin_sdk::plugin!(UsbDac, MANIFEST, onboard_eq);
