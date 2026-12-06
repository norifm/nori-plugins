// nori-dlna: a nori plugin that plays on UPnP/DLNA renderers.
// Copyright (C) 2026 Askamov. Licensed under AGPL-3.0-or-later; see LICENSE.

//! Finds UPnP/DLNA renderers (network receivers, speakers, TVs) over SSDP and offers them in nori's
//! devices list. Picking one casts to it as a sink: nori serves its final audio at a LAN URL, and the
//! renderer is told to play that URL. nori moves the audio; this plugin only controls the renderer.

mod upnp;

use std::time::{Duration, Instant};

use nori_plugin_sdk::audio_out::{self, Encoding};
use nori_plugin_sdk::cast::{self, Kind, Target};
use nori_plugin_sdk::hooks::Event;
use nori_plugin_sdk::http::{self, Method, Request};
use nori_plugin_sdk::sockets::Udp;
use nori_plugin_sdk::types::Header;
use nori_plugin_sdk::{log, notices, session, timers, Category, Hook, Hooks, Lifecycle, Manifest, Permission};

use upnp::Renderer;

/// How long renderers have to answer a search; they are asked to within a second.
const SEARCH: Duration = Duration::from_millis(1500);
/// How long a renderer has to answer a request.
const ANSWER_MS: u32 = 3000;
/// The timer that looks whether the renderer still plays the cast.
const WATCH: u32 = 1;
const WATCH_MS: u32 = 5000;
/// Looks in a row that find the renderer stopped before the cast ends.
const LOST_AFTER: u8 = 2;
/// What a volume key changes, of 100.
const VOLUME_STEP: i32 = 2;
/// What a renderer holds before it plays, ms: the seek bar and lyrics move by it.
const LATENCY_MS: u32 = 2000;
/// What the audio is served as: WAV, which every renderer takes. nori's FLAC is no smaller (its frames
/// are verbatim), and some decoders refuse it (Yamaha's network module).
const MIME: &str = "audio/wav";

fn warn(line: &str) {
    log::write(log::Level::Warn, line);
}

fn header(name: &str, value: &str) -> Header {
    Header { name: name.into(), value: value.into() }
}

/// Calls `action` of `service` at its control URL; the answer's body.
fn call(control: &str, service: &str, action: &str, args: &[(&str, &str)]) -> Result<String, String> {
    let request = Request {
        method: Method::Post,
        url: control.into(),
        headers: vec![header("Content-Type", "text/xml; charset=\"utf-8\""), header("SOAPACTION", &upnp::soap_action(service, action))],
        body: Some(upnp::envelope(service, action, args).into_bytes()),
        timeout_ms: Some(ANSWER_MS),
    };
    let answer = http::fetch(&request).map_err(|e| format!("{action}: {:?} {}", e.kind, e.detail))?;
    let body = String::from_utf8_lossy(&answer.body).into_owned();
    if answer.status == 200 {
        Ok(body)
    } else {
        Err(format!("{action}: HTTP {}, UPnP error {}", answer.status, upnp::text(&body, "errorCode").unwrap_or("unknown")))
    }
}

/// The renderer described at `location`.
fn described(location: &str) -> Option<Renderer> {
    let request = Request { method: Method::Get, url: location.into(), headers: Vec::new(), body: None, timeout_ms: Some(ANSWER_MS) };
    let answer = http::fetch(&request).map_err(|e| warn(&format!("{location}: {:?} {}", e.kind, e.detail))).ok()?;
    upnp::renderer(&String::from_utf8_lossy(&answer.body), location)
}

/// A cast that runs.
struct Casting {
    to: Renderer,
    /// Where nori serves the audio.
    url: String,
    /// Looks in a row that found the renderer stopped while nori played.
    lost: u8,
}

impl Casting {
    fn transport(&self, action: &str, args: &[(&str, &str)]) -> Result<String, String> {
        call(&self.to.transport, "AVTransport", action, &[&[("InstanceID", "0")], args].concat())
    }

    fn play(&self) -> Result<(), String> {
        self.transport("Play", &[("Speed", "1")]).map(|_| ())
    }

    /// Has the renderer fetch the audio from now on.
    fn open(&self) -> Result<(), String> {
        self.transport("SetAVTransportURI", &[("CurrentURI", &self.url), ("CurrentURIMetaData", &upnp::didl(&self.url, MIME))])?;
        self.play()
    }

    /// PLAYING, PAUSED_PLAYBACK, TRANSITIONING, STOPPED or NO_MEDIA_PRESENT.
    fn state(&self) -> Result<String, String> {
        let answer = self.transport("GetTransportInfo", &[])?;
        upnp::text(&answer, "CurrentTransportState").map(str::to_string).ok_or_else(|| "GetTransportInfo: no state".to_string())
    }

    fn volume(&self) -> Option<i32> {
        let answer = call(self.to.rendering.as_ref()?, "RenderingControl", "GetVolume", &[("InstanceID", "0"), ("Channel", "Master")]).ok()?;
        upnp::text(&answer, "CurrentVolume")?.parse().ok()
    }
}

#[derive(Default)]
struct Dlna {
    /// The renderers the last search found.
    found: Vec<Renderer>,
    casting: Option<Casting>,
}

impl Dlna {
    fn offer(&self) {
        cast::offer(&self.found.iter().map(|r| Target { id: r.id.clone(), name: r.name.clone() }).collect::<Vec<_>>());
    }

    /// Asks the network for renderers and offers each as it answers. Those the last search found stay
    /// offered until this one ends without them.
    fn search(&mut self) {
        self.offer();
        let question = upnp::search();
        // Asked twice: a datagram may be lost.
        let asked = Udp::bind(0).and_then(|udp| {
            udp.send(upnp::GROUP, upnp::PORT, question.as_bytes())?;
            udp.send(upnp::GROUP, upnp::PORT, question.as_bytes())?;
            Ok(udp)
        });
        let udp = match asked {
            Ok(udp) => udp,
            Err(e) => return warn(&format!("search: {:?} {}", e.kind, e.detail)),
        };
        let (began, mut seen, mut answered) = (Instant::now(), Vec::new(), Vec::new());
        while let Some(left) = SEARCH.checked_sub(began.elapsed()) {
            let Ok(Some((_, _, answer))) = udp.receive((left.as_millis() as u32).max(1)) else { break };
            let answer = String::from_utf8_lossy(&answer);
            let Some(location) = upnp::location(&answer).filter(|l| !seen.iter().any(|s| s == l)) else { continue };
            seen.push(location.to_string());
            if let Some(renderer) = described(location) {
                answered.push(renderer.id.clone());
                self.found.retain(|r| r.id != renderer.id);
                self.found.push(renderer);
                self.offer();
            }
        }
        if self.found.len() != answered.len() {
            self.found.retain(|r| answered.contains(&r.id));
            self.offer();
        }
    }

    fn start(&mut self, id: &str) {
        self.stop(true);
        let Some(to) = self.found.iter().find(|r| r.id == id).cloned() else { return };
        let name = to.name.clone();
        let started = audio_out::serve(Encoding::Wav).map_err(|e| format!("serve: {:?} {}", e.kind, e.detail)).and_then(|url| {
            let casting = Casting { to, url, lost: 0 };
            casting.open().map(|_| casting)
        });
        match started {
            Ok(casting) => {
                cast::start(Kind::Sink, &name);
                audio_out::set_latency(LATENCY_MS);
                timers::start(WATCH, WATCH_MS, true, timers::When::Always);
                self.casting = Some(casting);
                self.volume(0);
            }
            Err(e) => {
                audio_out::stop();
                warn(&format!("{name}: {e}"));
                notices::show(notices::Tone::Problem, "failed", &[name]);
            }
        }
    }

    /// Ends the cast. `tell`: the renderer still plays it and is told to stop.
    fn stop(&mut self, tell: bool) {
        let Some(casting) = self.casting.take() else { return };
        timers::stop(WATCH);
        if tell {
            let _ = casting.transport("Stop", &[]);
        }
        audio_out::stop();
        cast::end();
    }

    /// nori paused or plays again: the renderer does what nori does now. What nori does is asked, not
    /// taken from the event: a cast that starts brings both events at once, as nori moves its output,
    /// and a renderer paused or stopped then drops the audio it had just begun to fetch.
    ///
    /// A paused renderer reads no more, and nori closes a connection that takes nothing for two
    /// seconds. So a renderer that was paused fetches the audio anew: told only to play on, it would
    /// play what it held and stop at the end of a stream that is gone.
    fn follow(&mut self) {
        let Some(casting) = &mut self.casting else { return };
        casting.lost = 0;
        let (playing, state) = (session::now().playing, casting.state());
        log::write(log::Level::Info, &format!("{}: nori {}, the renderer {state:?}", casting.to.name, if playing { "plays" } else { "paused" }));
        let followed = match (playing, state.as_deref()) {
            (true, Ok("PLAYING" | "TRANSITIONING")) => Ok(()),
            (true, _) => casting.open(),
            // Paused, the renderer is silent at once; stopped, it would play out what it holds.
            (false, Ok("PLAYING")) => casting.transport("Pause", &[]).map(|_| ()),
            (false, _) => Ok(()),
        };
        if let Err(e) = followed {
            warn(&e);
        }
    }

    /// Ends the cast once the renderer stopped playing it: switched to another input, turned off, gone.
    /// It is not told to stop: what it plays now is no longer nori's.
    fn watch(&mut self) {
        let Some(casting) = &mut self.casting else { return };
        if !session::now().playing {
            casting.lost = 0;
            return;
        }
        match casting.state().as_deref() {
            Ok("PLAYING" | "TRANSITIONING" | "PAUSED_PLAYBACK") => casting.lost = 0,
            state => {
                casting.lost += 1;
                if casting.lost >= LOST_AFTER {
                    warn(&format!("{}: no longer plays the cast ({state:?})", casting.to.name));
                    self.stop(false);
                }
            }
        }
    }

    /// Moves the renderer's volume by `by` and tells nori where it is.
    fn volume(&mut self, by: i32) {
        let Some(casting) = &self.casting else { return };
        let (Some(control), Some(now)) = (&casting.to.rendering, casting.volume()) else { return };
        let next = (now + by).clamp(0, 100);
        if next != now {
            if let Err(e) = call(control, "RenderingControl", "SetVolume", &[("InstanceID", "0"), ("Channel", "Master"), ("DesiredVolume", &next.to_string())]) {
                return warn(&e);
            }
        }
        cast::report(session::now().playing, 0, Some(next as u8));
    }
}

impl Lifecycle for Dlna {
    fn action(&mut self, id: String) {
        if let Some(renderer) = id.strip_prefix("cast:") {
            self.start(renderer);
        }
    }
}

impl Hooks for Dlna {
    fn on(&mut self, event: Event) {
        match event {
            // Searches only when a picker could list what it finds.
            Event::OutputPicker(true) => self.search(),
            Event::PlaybackPaused | Event::PlaybackStarted => self.follow(),
            Event::Timer(WATCH) => self.watch(),
            Event::MediaButton(button) => match button.as_str() {
                "cast-stop" => self.stop(true),
                "volume-up" => self.volume(VOLUME_STEP),
                "volume-down" => self.volume(-VOLUME_STEP),
                _ => {}
            },
            _ => {}
        }
    }
}

const MANIFEST: Manifest = Manifest {
    net: &["lan"],
    permissions: &[Permission::PlaybackRead],
    hooks: &[Hook::OutputPicker, Hook::MediaButton, Hook::PlaybackStarted, Hook::PlaybackPaused],
    category: Category::Device,
    ..Manifest::new("community.dlna")
};

nori_plugin_sdk::plugin!(Dlna, MANIFEST, lifecycle, hooks);
