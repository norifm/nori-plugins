//! A simulated FiiO KA15 for a nori built with `--features fake-usb`, so the plugin can be tried without a
//! DAC:
//!
//!     cargo run --example ka15 -- 127.0.0.1:7070
//!     NORI_FAKE_USB=127.0.0.1:7070 NORI_FAKE_OUTPUT="USB: FIIO KA15" nori-cli
//!
//! It prints each report that changes it. Type `press 8` for its button, `unplug` and `plug`.

mod dac;

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dac::Ka15;

struct Bench {
    dac: Ka15,
    plugged: bool,
    /// Another each time it is plugged in.
    id: u32,
    reply: Option<Vec<u8>>,
}

fn answer(b: &mut Bench, line: &str) -> String {
    let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
    if !b.plugged {
        return if what == "attached" { "none" } else { "unplugged" }.into();
    }
    match what {
        "attached" if rest.split(' ').any(|m| m == "2972:0104:0") => format!("{} 2972:0104:0 FIIO KA15", b.id),
        "open" if rest == b.id.to_string() => "ok".into(),
        "close" => "ok".into(),
        "send" => {
            let report: Vec<u8> = (0..rest.len() / 2).filter_map(|i| u8::from_str_radix(&rest[2 * i..2 * i + 2], 16).ok()).collect();
            if report.get(1) == Some(&0xaa) {
                println!("changed by {}", &rest[..rest.len().min(32)]);
            }
            b.reply = b.dac.reply(&report);
            if report.get(5) == Some(&0x19) && b.dac.stored(b.dac.slot()) == Some(b.dac.plays()) {
                println!("slot {} stored, after {} reports", b.dac.slot(), b.dac.asked());
            }
            "ok".into()
        }
        "receive" => b.reply.take().map_or("none".into(), |r| r.iter().map(|b| format!("{b:02x}")).collect()),
        _ => "none".into(),
    }
}

fn serve(link: TcpStream, bench: Arc<Mutex<Bench>>) {
    let mut out = link.try_clone().expect("a socket");
    for line in BufReader::new(link).lines().map_while(Result::ok) {
        // About as long as the DAC takes.
        std::thread::sleep(Duration::from_millis(8));
        let said = answer(&mut bench.lock().unwrap(), &line);
        if writeln!(out, "{said}").is_err() {
            return;
        }
    }
}

fn main() {
    let at = std::env::args().nth(1).unwrap_or("127.0.0.1:7070".into());
    let listener = TcpListener::bind(&at).expect("the address is free");
    println!("a FiiO KA15 at {at}, USER1 active");
    let bench = Arc::new(Mutex::new(Bench { dac: Ka15::captured(), plugged: true, id: 1, reply: None }));
    let typed = bench.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            let mut b = typed.lock().unwrap();
            match line.trim().split_once(' ').unwrap_or((line.trim(), "")) {
                ("press", slot) => b.dac.press(slot.parse().unwrap_or(7)),
                ("unplug", _) => b.plugged = false,
                ("plug", _) => (b.plugged, b.id) = (true, b.id + 1),
                _ => {}
            }
            println!("{line}: slot {}, {}", b.dac.slot(), if b.plugged { "plugged in" } else { "unplugged" });
        }
    });
    for link in listener.incoming().flatten() {
        let bench = bench.clone();
        std::thread::spawn(move || serve(link, bench));
    }
}
