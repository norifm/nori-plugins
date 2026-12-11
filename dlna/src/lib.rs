// nori-dlna: a nori plugin that plays on UPnP/DLNA renderers.
// Copyright (C) 2026 Askamov. Licensed under AGPL-3.0-or-later; see LICENSE.

//! Finds UPnP/DLNA renderers (network receivers, speakers, TVs) over SSDP and offers them in nori's
//! devices list. Picking one casts to it in one of two ways:
//!
//! - nori's sound (a sink): nori serves its final audio at a LAN URL, and the renderer is told to play
//!   that URL. nori moves the audio; this plugin only controls the renderer.
//! - the original files (a target), with the `original` row on: the renderer fetches each song from the
//!   server itself, and nori's queue follows it. A profile whose songs have no URL casts nori's sound.

mod upnp;

use std::time::{Duration, Instant};

use nori_plugin_sdk::audio_out::{self, Encoding};
use nori_plugin_sdk::cast::{self, Kind, Target};
use nori_plugin_sdk::hooks::Event;
use nori_plugin_sdk::http::{self, Method, Request};
use nori_plugin_sdk::sockets::Udp;
use nori_plugin_sdk::types::{Header, Song, Value};
use nori_plugin_sdk::{log, media, notices, rows, session, subsonic, timers, Category, Hook, Hooks, Lifecycle, Manifest, Permission, Row};

use upnp::{About, Renderer};

/// How long renderers have to answer a search; they are asked to within a second.
const SEARCH: Duration = Duration::from_millis(1500);
/// How long a renderer has to answer a request.
const ANSWER_MS: u32 = 3000;
/// The timer that looks whether the renderer still plays the cast.
const WATCH: u32 = 1;
const WATCH_MS: u32 = 5000;
/// Casting files, the renderer is looked at less often: the song's end has its own timer.
const FILES_WATCH_MS: u32 = 15_000;
/// The timer at the end of the song the renderer plays.
const END: u32 = 2;
/// What the end timer waits past the song's end, and how soon after a song starts it looks whether it
/// plays, ms.
const PAST_END_MS: u64 = 500;
const LOAD_CHECK_MS: u32 = 3000;
/// How close to its end a song that stopped counts as ended, ms.
const NEAR_END_MS: u64 = 3000;
/// Consecutive checks that find the renderer unreachable or unexpectedly stopped.
const LOST_AFTER: u8 = 2;
/// The row with what a volume key changes, of 100.
const VOLUME_STEP: &str = "volume_step";
/// How long after nori set the renderer's volume a look at it isn't believed: some renderers answer with
/// the volume they had for a moment.
const VOLUME_SETTLE: Duration = Duration::from_secs(4);
/// What a renderer holds before it plays, ms: the seek bar and lyrics move by it.
const LATENCY_MS: u32 = 2000;
/// What the audio is served as: WAV, which every renderer takes. nori's FLAC is no smaller (its frames
/// are verbatim), and some decoders refuse it (Yamaha's network module).
const MIME: &str = "audio/wav";
/// The row that casts the songs' own files.
const ORIGINAL: &str = "original";
/// The cover's size the renderer is given, px.
const COVER_PX: u32 = 600;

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

/// The string value of `key` in a JSON answer, as the first one written.
fn json_text(json: &str, key: &str) -> Option<String> {
    let from = json.find(&format!("\"{key}\":\""))? + key.len() + 4;
    let value = &json[from..from + json[from..].find('"')?];
    Some(value.replace("\\/", "/"))
}

/// What song `id`'s file is (`audio/flac`), as the server says; any when it doesn't.
fn mime_of(id: &str) -> String {
    let answer = subsonic::call("getSong", &[("id".to_string(), id.to_string())]);
    answer.ok().and_then(|body| json_text(&String::from_utf8_lossy(&body), "contentType")).unwrap_or_else(|| "*".into())
}

/// Whether casts send the songs' own files.
fn original() -> bool {
    matches!(rows::get(ORIGINAL), Some(Value::Switch(true)))
}

/// What a volume key changes, of 100.
fn volume_step() -> i32 {
    match rows::get(VOLUME_STEP) {
        Some(Value::Level(step)) => (step.round() as i32).clamp(1, 10),
        _ => 5,
    }
}

/// What a renderer is told of `song` at `url`: its DIDL item, and the song's length in ms.
fn item(song: &Song, url: &str) -> (String, u64) {
    let cover = media::cover_url(&song.id, COVER_PX).ok();
    let about = About { title: &song.title, artist: &song.artist, album: &song.album, cover: cover.as_deref(), length_ms: song.duration as u64 * 1000 };
    (upnp::didl(url, &mime_of(&song.id), &about), about.length_ms)
}

/// The song the renderer was told to play after the one it plays.
struct Next {
    /// Its index in nori's queue, and its id there.
    index: u32,
    id: String,
    url: String,
    length_ms: u64,
}

/// The song the renderer plays, casting files.
struct Track {
    /// Its index in nori's queue.
    index: u32,
    /// 0 when unknown.
    length_ms: u64,
    /// Whether the renderer was told to play.
    playing: bool,
    /// Where the renderer was last heard to be, and when.
    heard_ms: u64,
    heard_at: Instant,
    /// The renderer was heard playing it: stopping now means it ended, not that it couldn't fetch it.
    began: bool,
    /// Its end was told to nori, which has not moved on yet.
    ended: bool,
    next: Option<Next>,
}

impl Track {
    /// Where the renderer is now, as last heard.
    fn at(&self) -> u64 {
        self.heard_ms + if self.playing { self.heard_at.elapsed().as_millis() as u64 } else { 0 }
    }

    fn heard(&mut self, ms: u64) {
        (self.heard_ms, self.heard_at) = (ms, Instant::now());
    }

    /// Sets the end timer to the song's end, or stops it while there is none to wait for. With a next
    /// song told, it first wakes just before the end: nori's next song may have changed (repeat one,
    /// shuffle).
    fn time_end(&self) {
        match self.length_ms.checked_sub(self.at()).filter(|_| self.playing && !self.ended && self.length_ms > 0) {
            Some(left) => {
                let ms = if self.next.is_some() && left > NEAR_END_MS { left - NEAR_END_MS } else { left + PAST_END_MS };
                timers::start(END, ms.min(u32::MAX as u64) as u32, false, timers::When::Always)
            }
            None => timers::stop(END),
        }
    }
}

/// What the renderer is sent.
enum Feed {
    /// nori's final audio, served at this URL.
    Sound(String),
    /// The songs' own files; the song it has, once one is loaded.
    Files(Option<Track>),
}

#[derive(Debug, PartialEq)]
enum Check {
    Wait,
    Follow,
    Next,
    QueueEnd,
    Disconnect,
}

/// A cast that runs.
struct Casting {
    to: Renderer,
    feed: Feed,
    lost: u8,
    /// The renderer's volume, of 100, once known; nori's own count after it sets it.
    volume: Option<u8>,
    /// When nori last set the renderer's volume.
    volume_set: Option<Instant>,
    /// The renderer takes the next song ahead (SetNextAVTransportURI); off once it refuses.
    gapless: bool,
    /// The renderer went on to queue song `index` by itself; nori was told and hasn't followed yet.
    moved: Option<u32>,
}

impl Casting {
    fn new(to: Renderer, feed: Feed) -> Self {
        let gapless = matches!(feed, Feed::Files(_));
        Self { to, feed, lost: 0, volume: None, volume_set: None, gapless, moved: None }
    }

    fn transport(&self, action: &str, args: &[(&str, &str)]) -> Result<String, String> {
        call(&self.to.transport, "AVTransport", action, &[&[("InstanceID", "0")], args].concat())
    }

    fn play(&self) -> Result<(), String> {
        self.transport("Play", &[("Speed", "1")]).map(|_| ())
    }

    fn seek(&self, ms: u64) -> Result<(), String> {
        self.transport("Seek", &[("Unit", "REL_TIME"), ("Target", &upnp::clock(ms))]).map(|_| ())
    }

    /// Has the renderer fetch nori's sound from now on.
    fn open(&self, url: &str) -> Result<(), String> {
        let about = About { title: "nori", ..About::default() };
        self.transport("SetAVTransportURI", &[("CurrentURI", url), ("CurrentURIMetaData", &upnp::didl(url, MIME, &about))])?;
        self.play()
    }

    /// Has the renderer fetch queue song `index`, `song`, from `url`, from `from_ms`, and play it if
    /// `play`.
    fn load(&mut self, index: u32, song: &Song, url: &str, play: bool, from_ms: u64) -> Result<(), String> {
        let (item, length_ms) = item(song, url);
        self.transport("SetAVTransportURI", &[("CurrentURI", url), ("CurrentURIMetaData", &item)])?;
        if play {
            self.play()?;
            // A renderer seeks only once it has the stream; one that can't starts at the beginning.
            if from_ms >= 1000 {
                if let Err(e) = self.seek(from_ms) {
                    warn(&e);
                }
            }
        }
        let track = Track { index, length_ms, playing: play, heard_ms: from_ms, heard_at: Instant::now(), began: false, ended: false, next: None };
        self.feed = Feed::Files(Some(track));
        (self.lost, self.moved) = (0, None);
        if play {
            timers::start(END, LOAD_CHECK_MS, false, timers::When::Always);
        }
        Ok(())
    }

    /// PLAYING, PAUSED_PLAYBACK, TRANSITIONING, STOPPED or NO_MEDIA_PRESENT.
    fn state(&self) -> Result<String, String> {
        let answer = self.transport("GetTransportInfo", &[])?;
        upnp::text(&answer, "CurrentTransportState").filter(|s| !s.is_empty()).map(str::to_string).ok_or_else(|| "GetTransportInfo: no state".to_string())
    }

    /// Only a reply from the renderer can confirm that a file finished.
    fn check(&mut self, playing: bool, state: Option<&str>) -> Check {
        let check = match (state, &self.feed) {
            (Some(_), _) if !playing => Check::Wait,
            (Some("PLAYING" | "TRANSITIONING" | "PAUSED_PLAYBACK"), _) => Check::Follow,
            (Some("STOPPED" | "NO_MEDIA_PRESENT"), Feed::Files(Some(track))) if track.ended => Check::QueueEnd,
            (Some("STOPPED" | "NO_MEDIA_PRESENT"), Feed::Files(Some(track))) if track.began && track.at() + NEAR_END_MS >= track.length_ms => Check::Next,
            _ => {
                self.lost += 1;
                return if self.lost >= LOST_AFTER { Check::Disconnect } else { Check::Wait };
            }
        };
        self.lost = 0;
        check
    }

    /// Where the renderer is in the song it plays, and that song's URL, where it says them.
    fn position(&self) -> (Option<u64>, Option<String>) {
        let Ok(answer) = self.transport("GetPositionInfo", &[]) else { return (None, None) };
        let uri = upnp::text(&answer, "TrackURI").filter(|u| !u.is_empty()).map(upnp::unescape);
        (upnp::text(&answer, "RelTime").and_then(upnp::ms), uri)
    }

    /// Tells the renderer the song nori plays after this one, so it goes on without a gap. Shuffled,
    /// the order is nori's own, and repeating one song, the renderer couldn't be heard moving on: then
    /// it is told of none, and waits for nori.
    fn queue_next(&mut self) {
        let Feed::Files(Some(track)) = &self.feed else { return };
        let now = session::now();
        if !self.gapless || !track.playing {
            return;
        }
        let index = match track.index + 1 {
            _ if now.shuffle || now.repeat == session::Repeat::One => None,
            next if next < session::queue_length() => Some(next),
            _ if now.repeat == session::Repeat::All => Some(0),
            _ => None,
        };
        let Some(index) = index else {
            if track.next.is_some() {
                if let Err(e) = self.transport("SetNextAVTransportURI", &[("NextURI", ""), ("NextURIMetaData", "")]) {
                    warn(&format!("{}: {e}", self.to.name));
                }
                if let Feed::Files(Some(track)) = &mut self.feed {
                    track.next = None;
                }
            }
            return;
        };
        let Some(song) = session::queue(index, 1).into_iter().next() else { return };
        if track.next.as_ref().is_some_and(|n| n.index == index && n.id == song.id) {
            return;
        }
        let Ok(url) = media::stream_url(&song.id) else { return };
        let (item, length_ms) = item(&song, &url);
        match self.transport("SetNextAVTransportURI", &[("NextURI", &url), ("NextURIMetaData", &item)]) {
            Ok(_) => {
                if let Feed::Files(Some(track)) = &mut self.feed {
                    track.next = Some(Next { index, id: song.id, url, length_ms });
                }
            }
            Err(e) => {
                warn(&format!("{}: {e}", self.to.name));
                // A renderer that answered doesn't take it; one that didn't may next time.
                self.gapless = !e.contains("UPnP error");
            }
        }
    }

    fn get_volume(&self) -> Option<i32> {
        let answer = call(self.to.rendering.as_ref()?, "RenderingControl", "GetVolume", &[("InstanceID", "0"), ("Channel", "Master")]).ok()?;
        upnp::text(&answer, "CurrentVolume")?.parse().ok()
    }

    /// Reports volume changes from the renderer and returns whether it answered.
    fn look_at_volume(&mut self) -> bool {
        if self.volume.is_none() || self.volume_set.is_some_and(|at| at.elapsed() < VOLUME_SETTLE) {
            return false;
        }
        let Some(now) = self.get_volume().map(|v| v.clamp(0, 100) as u8) else { return false };
        if self.volume.replace(now) != Some(now) && self.moved.is_none() {
            self.report();
        }
        true
    }

    /// Tells nori what the renderer does: casting files, nori's place in the song follows it.
    fn report(&self) {
        match &self.feed {
            Feed::Files(Some(track)) => cast::report(track.playing, track.at(), self.volume),
            _ => cast::report(session::now().playing, 0, self.volume),
        }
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

    /// Casts to `to`: its files when the row asks for them and the song playing has a URL, else
    /// nori's sound.
    fn start(&mut self, to: Renderer) {
        self.stop(true);
        let now = session::now();
        if let (Some(song), Some(index)) = (now.song.as_ref().filter(|_| original()), now.index) {
            match media::stream_url(&song.id) {
                Ok(url) => return self.start_files(to, index, song, &url, now.playing, now.position_ms),
                Err(e) => log::write(log::Level::Info, &format!("{}: no file to send ({:?} {}), nori's sound instead", song.id, e.kind, e.detail)),
            }
        }
        self.start_sound(to);
    }

    fn start_sound(&mut self, to: Renderer) {
        let name = to.name.clone();
        let started = audio_out::serve(Encoding::Wav).map_err(|e| format!("serve: {:?} {}", e.kind, e.detail)).and_then(|url| {
            let casting = Casting::new(to, Feed::Sound(url.clone()));
            casting.open(&url).map(|_| casting)
        });
        match started {
            Ok(casting) => {
                cast::start(Kind::Sink, &name);
                audio_out::set_latency(LATENCY_MS);
                timers::start(WATCH, WATCH_MS, true, timers::When::Always);
                self.casting = Some(casting);
                self.volume(|v| v);
            }
            Err(e) => {
                audio_out::stop();
                self.failed(&name, &e);
            }
        }
    }

    fn start_files(&mut self, to: Renderer, index: u32, song: &Song, url: &str, playing: bool, position_ms: u64) {
        let name = to.name.clone();
        let mut casting = Casting::new(to, Feed::Files(None));
        match casting.load(index, song, url, playing, position_ms) {
            Ok(()) => {
                cast::start(Kind::Target, &name);
                timers::start(WATCH, FILES_WATCH_MS, true, timers::When::Always);
                self.casting = Some(casting);
                self.volume(|v| v);
            }
            Err(e) => {
                timers::stop(END);
                self.failed(&name, &e);
            }
        }
    }

    fn failed(&self, name: &str, e: &str) {
        warn(&format!("{name}: {e}"));
        notices::show(notices::Tone::Problem, "failed", &[name.to_string()]);
    }

    /// Ends the cast. `tell`: the renderer still plays it and is told to stop.
    fn stop(&mut self, tell: bool) {
        let Some(casting) = self.casting.take() else { return };
        timers::stop(WATCH);
        timers::stop(END);
        if tell {
            let _ = casting.transport("Stop", &[]);
        }
        if matches!(casting.feed, Feed::Sound(_)) {
            audio_out::stop();
        }
        cast::end();
    }

    /// Casting files, has the renderer play queue song `index` from `from_ms`, as nori plays or not. A
    /// song with no file to send turns the cast to nori's sound.
    fn load(&mut self, index: u32, from_ms: u64) {
        let Some(casting) = &mut self.casting else { return };
        let Some(song) = session::queue(index, 1).into_iter().next() else { return };
        let playing = session::now().playing;
        let loaded = match media::stream_url(&song.id) {
            Ok(url) => casting.load(index, &song, &url, playing, from_ms),
            Err(e) => {
                log::write(log::Level::Info, &format!("{}: no file to send ({:?} {}), nori's sound instead", song.id, e.kind, e.detail));
                let to = casting.to.clone();
                self.stop(true);
                return self.start_sound(to);
            }
        };
        match loaded {
            Ok(()) => casting.report(),
            Err(e) => warn(&format!("{}: {e}", casting.to.name)),
        }
    }

    /// nori moved to queue song `index`: where the renderer went by itself, or it is sent there.
    fn jumped(&mut self, index: u32) {
        if let Some(casting) = self.casting.as_mut().filter(|c| c.moved == Some(index)) {
            casting.moved = None;
            return casting.report();
        }
        let now = session::now();
        self.load(index, if now.index == Some(index) { now.position_ms } else { 0 });
    }

    /// nori moved to `ms` in its song. After an end nori was told of, or the renderer going on by
    /// itself, it is the song nori stayed on (repeat one).
    fn sought(&mut self, ms: u64) {
        let Some(Casting { feed: Feed::Files(Some(track)), moved, .. }) = &self.casting else { return };
        if track.ended || moved.is_some() {
            if let Some(index) = session::now().index {
                self.load(index, ms);
            }
            return;
        }
        let Some(casting) = &mut self.casting else { return };
        if let Err(e) = casting.seek(ms) {
            warn(&e);
        }
        if let Feed::Files(Some(track)) = &mut casting.feed {
            track.heard(ms);
            track.time_end();
        }
        casting.report();
    }

    /// nori paused or plays again: the renderer does what nori does now. What nori does is asked, not
    /// taken from the event: a cast that starts brings both events at once, as nori moves its output,
    /// and a renderer paused or stopped then drops the audio it had just begun to fetch.
    ///
    /// Casting nori's sound, a paused renderer reads no more, and nori closes a connection that takes
    /// nothing for two seconds. So a renderer that was paused fetches the audio anew: told only to play
    /// on, it would play what it held and stop at the end of a stream that is gone.
    fn follow(&mut self) {
        let Some(casting) = &mut self.casting else { return };
        let (now, state) = (session::now(), casting.state());
        if state.is_ok() {
            casting.lost = 0;
        }
        log::write(log::Level::Info, &format!("{}: nori {}, the renderer {state:?}", casting.to.name, if now.playing { "plays" } else { "paused" }));
        let followed = match (&casting.feed, now.playing, state.as_deref()) {
            (_, true, Ok("PLAYING" | "TRANSITIONING")) => Ok(()),
            (Feed::Sound(url), true, _) => casting.open(&url.clone()),
            (Feed::Files(_), true, Ok("PAUSED_PLAYBACK")) => casting.play(),
            (Feed::Files(_), true, _) => match now.index {
                Some(index) => return self.load(index, now.position_ms),
                None => Ok(()),
            },
            // Paused, the renderer is silent at once; stopped, it would play out what it holds.
            (_, false, Ok("PLAYING")) => casting.transport("Pause", &[]).map(|_| ()),
            (_, false, _) => Ok(()),
        };
        if let Err(e) = followed {
            warn(&e);
        }
        if let Feed::Files(Some(track)) = &mut casting.feed {
            let at = track.at();
            track.heard(at);
            track.playing = now.playing;
            track.began |= matches!(state.as_deref(), Ok("PLAYING" | "PAUSED_PLAYBACK"));
            track.time_end();
            casting.queue_next();
        }
    }

    /// Ends the cast once the renderer stopped playing it: switched to another input, turned off, gone.
    /// It is not told to stop: what it plays now is no longer nori's.
    fn watch(&mut self) {
        let Some(casting) = &mut self.casting else { return };
        let nori_playing = session::now().playing;
        // While paused, a volume reply already tells us the renderer is reachable.
        if !nori_playing && casting.look_at_volume() {
            casting.lost = 0;
            return;
        }
        let state = casting.state();
        if nori_playing && state.is_ok() {
            casting.look_at_volume();
        }
        let check = casting.check(nori_playing, state.as_deref().ok());
        let playing = nori_playing && state.as_deref() == Ok("PLAYING");
        let (position, uri) = if playing && matches!(casting.feed, Feed::Files(Some(_))) { casting.position() } else { (None, None) };
        match (check, &mut casting.feed) {
            (Check::Disconnect, _) => {
                warn(&format!("{}: no longer plays the cast ({state:?})", casting.to.name));
                if state.is_err() {
                    // The picker shows the cast target again as soon as the cast ends.
                    self.found.retain(|r| r.id != casting.to.id || r.transport != casting.to.transport);
                    self.offer();
                }
                self.stop(false);
            }
            (Check::Follow, Feed::Files(Some(track))) => {
                // The renderer went on to the next song by itself: it says so, or it plays the start of a
                // song after this one should have ended. nori follows it.
                let over = track.length_ms > 0 && track.at() >= track.length_ms && position.is_some_and(|ms| ms + NEAR_END_MS < track.length_ms);
                if let Some(next) = track.next.take_if(|n| uri.as_ref() == Some(&n.url) || over) {
                    *track = Track { index: next.index, length_ms: next.length_ms, playing: true, heard_ms: 0, heard_at: Instant::now(), began: true, ended: false, next: None };
                    casting.moved = Some(next.index);
                    session::next();
                }
                track.began |= playing;
                if let Some(ms) = position {
                    track.heard(ms);
                }
                track.time_end();
                if casting.moved.is_none() {
                    casting.report();
                }
                casting.queue_next();
            }
            // nori moved on from the song that ended, or would have: at the queue's end it didn't.
            (Check::QueueEnd, Feed::Files(Some(track))) => {
                (track.playing, track.ended) = (false, false);
                track.time_end();
                casting.report();
            }
            (Check::Next, Feed::Files(Some(track))) => {
                let at = track.length_ms;
                track.heard(at);
                track.ended = true;
                session::next();
                // nori answers with the next song; without one, the queue ended.
                timers::start(END, LOAD_CHECK_MS, false, timers::When::Always);
            }
            _ => {}
        }
    }

    /// Sets the renderer's volume to what `to` makes of the one it has, and tells nori where it is. The
    /// volume nori counts is the one it moves from, not a fresh look: a renderer that is slow to take a
    /// change would answer with the old one, and the keys would put it back.
    fn volume(&mut self, to: impl FnOnce(i32) -> i32) {
        let Some(casting) = &mut self.casting else { return };
        let Some(control) = casting.to.rendering.clone() else { return };
        let Some(now) = casting.volume.map(i32::from).or_else(|| casting.get_volume()) else { return };
        let next = to(now).clamp(0, 100);
        if next != now {
            if let Err(e) = call(&control, "RenderingControl", "SetVolume", &[("InstanceID", "0"), ("Channel", "Master"), ("DesiredVolume", &next.to_string())]) {
                return warn(&e);
            }
            casting.volume_set = Some(Instant::now());
        }
        casting.volume = Some(next as u8);
        casting.report();
    }
}

impl Lifecycle for Dlna {
    fn action(&mut self, id: String) {
        if let Some(renderer) = id.strip_prefix("cast:").and_then(|id| self.found.iter().find(|r| r.id == id)).cloned() {
            self.start(renderer);
        }
    }

    /// The cast that runs goes on in the way the row now asks.
    fn changed(&mut self, row: String, _: Value) {
        if let Some(to) = self.casting.as_ref().filter(|_| row == ORIGINAL).map(|c| c.to.clone()) {
            self.start(to);
        }
    }
}

impl Hooks for Dlna {
    fn on(&mut self, event: Event) {
        match event {
            // Searches only when a picker could list what it finds.
            Event::OutputPicker(true) => self.search(),
            Event::PlaybackPaused | Event::PlaybackStarted => self.follow(),
            Event::QueueChanged => {
                if let Some(casting) = &mut self.casting {
                    casting.queue_next();
                }
            }
            Event::Timer(WATCH | END) => self.watch(),
            Event::MediaButton(button) => match button.split_once(':') {
                Some(("jump", index)) => index.parse().into_iter().for_each(|i| self.jumped(i)),
                Some(("seek", ms)) => ms.parse().into_iter().for_each(|ms| self.sought(ms)),
                Some(("volume", percent)) => percent.parse().into_iter().for_each(|p: i32| self.volume(|_| p)),
                _ => match button.as_str() {
                    "cast-stop" => self.stop(true),
                    "volume-up" => self.volume(|v| v + volume_step()),
                    "volume-down" => self.volume(|v| v - volume_step()),
                    _ => {}
                },
            },
            _ => {}
        }
    }
}

const MANIFEST: Manifest = Manifest {
    net: &["lan"],
    rows: &[Row::switch(ORIGINAL, false).hint("original_hint"), Row::level(VOLUME_STEP, 1.0, 10.0, 1.0, 5.0).unit("percent")],
    permissions: &[Permission::PlaybackRead, Permission::PlaybackControl, Permission::Subsonic],
    hooks: &[Hook::OutputPicker, Hook::MediaButton, Hook::PlaybackStarted, Hook::PlaybackPaused, Hook::QueueChanged],
    category: Category::Device,
    ..Manifest::new("community.dlna")
};

nori_plugin_sdk::plugin!(Dlna, MANIFEST, lifecycle, hooks);

#[cfg(test)]
mod tests {
    use super::*;

    fn casting(feed: Feed) -> Casting {
        let to = Renderer { id: "1".into(), name: "speaker".into(), transport: "http://speaker/".into(), rendering: None };
        Casting::new(to, feed)
    }

    fn file_at_end() -> Feed {
        Feed::Files(Some(Track { index: 0, length_ms: 60_000, playing: true, heard_ms: 60_000, heard_at: Instant::now(), began: true, ended: false, next: None }))
    }

    #[test]
    fn only_consecutive_missed_replies_end_a_cast() {
        for (playing, reply, expected) in [(false, "STOPPED", Check::Wait), (true, "PLAYING", Check::Follow)] {
            for feed in [Feed::Sound("stream".into()), file_at_end()] {
                let mut cast = casting(feed);
                assert_eq!(cast.check(playing, None), Check::Wait);
                assert_eq!(cast.check(playing, Some(reply)), expected);
                assert_eq!(cast.check(playing, None), Check::Wait);
                assert_eq!(cast.check(playing, None), Check::Disconnect);
            }
        }
    }

    #[test]
    fn only_a_confirmed_stop_can_finish_a_file() {
        for (state, expected) in [("STOPPED", Check::Next), ("NO_MEDIA_PRESENT", Check::Next), ("", Check::Wait), ("UNKNOWN", Check::Wait)] {
            let mut cast = casting(file_at_end());
            assert_eq!(cast.check(true, Some(state)), expected, "{state:?}");
        }
    }

    #[test]
    fn a_json_answer_is_read_by_its_key() {
        let answer = r#"{"subsonic-response":{"status":"ok","song":{"id":"a1","suffix":"flac","contentType":"audio\/flac","size":1}}}"#;
        assert_eq!(json_text(answer, "contentType").as_deref(), Some("audio/flac"));
        assert_eq!(json_text(answer, "transcodedContentType"), None);
    }
}
