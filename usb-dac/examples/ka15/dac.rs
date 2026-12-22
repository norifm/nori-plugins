//! A simulated FiiO KA15, as Contour's capture of a whole save shows it: it plays the active slot from
//! memory, a store copies that to the slot, and every reply counts up.

use std::collections::HashMap;

use usb_dac::Link;

fn hex(line: &str) -> Vec<u8> {
    line.as_bytes().chunks(2).map(|b| u8::from_str_radix(std::str::from_utf8(b).unwrap(), 16).unwrap()).collect()
}

/// The capture's reports, each with its reply.
pub fn session() -> Vec<(Vec<u8>, Vec<u8>)> {
    let lines: Vec<&str> = include_str!("../../captures/ka15-session.txt").lines().filter(|l| !l.starts_with('#')).collect();
    lines.chunks(2).map(|p| (hex(p[0].strip_prefix("TX ").unwrap()), hex(p[1].strip_prefix("RX ").unwrap()))).collect()
}

fn crc8(data: &[u8]) -> u8 {
    data.iter().fold(0, |crc, byte| (0..8).fold(crc ^ byte, |c, _| if c & 1 == 1 { (c >> 1) ^ 0x8c } else { c >> 1 }))
}

/// A slot's registers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bank {
    pub preamp: [u8; 2],
    pub bands: [[u8; 7]; 10],
}

pub struct Ka15 {
    slot: u8,
    playing: Bank,
    stored: HashMap<u8, Bank>,
    counter: u16,
    asked: usize,
}

impl Ka15 {
    /// As the capture's first read found it: USER1 active.
    pub fn captured() -> Ka15 {
        let mut dac = Ka15 { slot: 0, playing: Bank::default(), stored: HashMap::new(), counter: 0, asked: 0 };
        for (_, r) in session().iter().take(18) {
            let data = &r[7..7 + r[6] as usize];
            match r[5] {
                0x16 => dac.slot = data[0],
                0x17 => dac.playing.preamp = data.try_into().unwrap(),
                0x15 => dac.playing.bands[data[0] as usize] = data[1..8].try_into().unwrap(),
                _ => {}
            }
        }
        dac.stored.insert(dac.slot, dac.playing.clone());
        dac
    }

    pub fn plays(&self) -> Bank {
        self.playing.clone()
    }

    pub fn stored(&self, slot: u8) -> Option<Bank> {
        self.stored.get(&slot).cloned()
    }

    pub fn slot(&self) -> u8 {
        self.slot
    }

    /// How many reports came.
    pub fn asked(&self) -> usize {
        self.asked
    }

    /// Its button: another slot plays, one never stored flat.
    pub fn press(&mut self, slot: u8) {
        self.slot = slot;
        let flat = Bank { preamp: [0, 120], bands: [[0, 0, 0, 100, 0, 100, 0]; 10] };
        self.playing = self.stored.get(&slot).cloned().unwrap_or(flat);
    }

    /// The reply to `r`; none to what the DAC wouldn't understand.
    pub fn reply(&mut self, r: &[u8]) -> Option<Vec<u8>> {
        self.asked += 1;
        let end = 7 + *r.get(6)? as usize;
        if r.len() != 64 || end > 62 || r[0] != 7 || r[end] != crc8(&r[1..end]) || r[end + 1] != 0xee {
            return None;
        }
        self.counter = self.counter.wrapping_add(1);
        let [c1, c2] = self.counter.to_be_bytes();
        let (command, data) = (r[5], &r[7..end]);
        let answer = match ([r[1], r[2]], command) {
            // Stores what it plays, whatever slot it is told.
            ([0xaa, 0x0a], 0x19) => {
                self.stored.insert(self.slot, self.playing.clone());
                let mut out = vec![7, 0, 0xee, c1, c2];
                out.resize(64, 0);
                return Some(out);
            }
            ([0xaa, 0x0a], 0x17) => {
                self.playing.preamp = data.try_into().ok()?;
                data.to_vec()
            }
            ([0xaa, 0x0a], 0x15) => {
                *self.playing.bands.get_mut(data[0] as usize)? = data.get(1..8)?.try_into().ok()?;
                data.to_vec()
            }
            ([0xaa, 0x0a], 0x18) if data == [10] => data.to_vec(),
            ([0xbb, 0x0b], 0x16) => vec![self.slot],
            ([0xbb, 0x0b], 0x18) => vec![10],
            ([0xbb, 0x0b], 0x17) => self.playing.preamp.to_vec(),
            ([0xbb, 0x0b], 0x15) => [data, self.playing.bands.get(data[0] as usize)?].concat(),
            _ => return None,
        };
        let mut out = vec![7, r[1], r[2], c1, c2, command, answer.len() as u8];
        out.extend(answer);
        out.extend([crc8(&out[1..]), 0xee]);
        out.resize(64, 0);
        Some(out)
    }
}

impl Link for Ka15 {
    fn ask(&mut self, report: &[u8]) -> Result<Vec<u8>, String> {
        self.reply(report).ok_or("silent".into())
    }
}
