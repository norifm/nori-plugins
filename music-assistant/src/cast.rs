//! Route a Music Assistant profile to one of its server's players. nori keeps the
//! queue order (including shuffle and duplicates). MA resolves just the current URI,
//! so neither a profile token nor a signed stream URL goes to the speaker.

use crate::{error, Api};
use nori_plugin_sdk::hooks::Event;
use nori_plugin_sdk::types::{Error, ErrorKind, Value as Setting};
#[cfg(not(test))]
use nori_plugin_sdk::{cast, session, timers};
use nori_plugin_sdk::{notices, settings};
use serde_json::{json, Value};
#[cfg(test)]
use tests::{cast, session, timers};

const VISIBLE: u32 = 1;
const END: u32 = 2;

#[derive(Default)]
pub(crate) struct Cast {
    players: Vec<Player>,
    active: Option<Remote>,
}

#[derive(Clone)]
struct Player {
    id: String,
    name: String,
    queue: String,
    volume: Option<u8>,
}

impl Player {
    fn parse(row: &Value) -> Option<Self> {
        let id = row["player_id"].as_str()?.trim();
        if id.is_empty()
            || !matches!(row["type"].as_str()?, "player" | "group" | "stereo_pair" | "multi_channel")
            || row["available"] != true
            || row["enabled"] == false
            || ["needs_setup", "private", "hide_in_ui"].iter().any(|key| row[key] == true)
            // Picking a follower can ungroup it or replace the leader's queue.
            || ["synced_to", "active_group"].iter().filter_map(|key| row[key].as_str()).any(|parent| !parent.is_empty() && parent != id)
        {
            return None;
        }
        let name = row["name"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or(id);
        let volume = row["volume_level"].as_u64().filter(|v| {
            *v <= 100 && row["volume_control"] != "none" && row["supported_features"].as_array().is_some_and(|fs| fs.iter().any(|f| f == "volume_set"))
        });
        Some(Self { id: id.into(), queue: id.into(), name: name.into(), volume: volume.map(|v| v as u8) })
    }

    fn discover(api: &impl Api) -> Result<Vec<Self>, Error> {
        let rows = api.command("players/all", json!({}))?;
        let rows = rows.as_array().ok_or_else(|| error(ErrorKind::Parse, "Invalid Music Assistant player list"))?;
        let mut players: Vec<_> = rows.iter().filter_map(Self::parse).collect();
        players.sort_by(|a, b| a.id.cmp(&b.id));
        players.dedup_by(|a, b| a.id == b.id);
        players.sort_by_cached_key(|p| p.name.to_lowercase());
        Ok(players)
    }

    fn resolve(mut self, api: &impl Api) -> Result<Self, Error> {
        // Volume always belongs to the player. Transport commands belong to
        // its active queue, or its own queue if a native input is selected.
        let queue = api.command("player_queues/get_active_queue", json!({"player_id":self.id}))?;
        if !queue.is_null() {
            if queue["available"] == false {
                return Err(error(ErrorKind::Refused, "Music Assistant player unavailable"));
            }
            self.queue =
                queue["queue_id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| error(ErrorKind::Parse, "Missing Music Assistant queue ID"))?.into();
        }
        Ok(self)
    }

    fn command(&self, api: &impl Api, method: &str, mut args: Value) -> Result<Value, Error> {
        args["queue_id"] = json!(self.queue);
        api.command(&format!("player_queues/{method}"), args)
    }

    fn seek(&self, api: &impl Api, position_ms: u64) -> Result<(), Error> {
        self.command(api, "seek", json!({"position":position_ms / 1000}))?;
        Ok(())
    }

    fn volume(&mut self, api: &impl Api, to: u8) -> Result<(), Error> {
        if self.volume.is_some_and(|v| v != to) && to <= 100 {
            api.command("players/cmd/volume_set", json!({"player_id":self.id,"volume_level":to}))?;
            self.volume = Some(to);
        }
        Ok(())
    }
}

struct Remote {
    player: Player,
    track: Option<Track>,
    playing: bool,
}

#[derive(PartialEq)]
enum EndCheck {
    Expected,
    Late,
    Settling,
}

struct Track {
    index: u32,
    uri: String,
    duration_ms: u64,
    end_check: EndCheck,
    resume_ms: Option<u64>,
    // A replacement queue can contain the very same song.
    queue_item_id: String,
}

impl Track {
    fn loaded(queue: &Value, index: u32, uri: &str, duration: u32) -> Result<Self, Error> {
        let item = &queue["current_item"];
        let media = &item["media_item"];
        // MA may resolve a provider URI to a copy of the track in its library.
        let mapped = media["provider_mappings"].as_array().into_iter().flatten().any(|mapping| {
            let Some((source, id)) = uri.split_once("://track/") else { return false };
            mapping["item_id"] == id && (mapping["provider_instance"] == source || mapping["provider_domain"] == source)
        });
        if queue["available"] == false || (media["uri"] != uri && !mapped) {
            return Err(error(ErrorKind::Refused, "Music Assistant did not load this track"));
        }
        let queue_item_id =
            item["queue_item_id"].as_str().filter(|id| !id.is_empty()).ok_or_else(|| error(ErrorKind::Parse, "Missing Music Assistant queue item ID"))?;
        let seconds = item["duration"].as_f64().filter(|d| *d > 0.0).unwrap_or(f64::from(duration));
        Ok(Self {
            index,
            uri: uri.into(),
            duration_ms: (seconds * 1000.0).min(u32::MAX as f64) as u64,
            queue_item_id: queue_item_id.into(),
            end_check: EndCheck::Expected,
            resume_ms: None,
        })
    }

    fn matches(&self, queue: &Value) -> bool {
        queue["current_item"]["queue_item_id"] == self.queue_item_id
    }
}

impl Remote {
    fn play(&mut self, api: &impl Api, index: u32, uri: &str, duration: u32, position_ms: u64) -> Result<(), Error> {
        // Do not hand arbitrary URLs from a stale or imported queue to MA.
        if !uri.split_once("://track/").is_some_and(|(provider, id)| {
            !provider.is_empty()
                && !id.is_empty()
                && !matches!(provider, "http" | "https" | "file")
                && provider.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.'))
        }) {
            return Err(error(ErrorKind::Refused, "Expected a Music Assistant track URI"));
        }
        self.player.command(api, "play_media", json!({"media":[uri],"option":"replace","shuffle":false}))?;
        self.track = None;
        let queue = self.player.command(api, "get", json!({}))?;
        let track = Track::loaded(&queue, index, uri, duration)?;
        let seekable = track.duration_ms > position_ms;
        self.track = Some(track);
        self.playing = true;
        if position_ms >= 1000 && seekable {
            self.player.seek(api, position_ms)?;
        }
        Ok(())
    }

    // A different controller can replace the remote queue while the screen
    // is off or nori is paused. Never send it commands for the previous item.
    fn current(&mut self, api: &impl Api) -> Result<Value, Error> {
        let queue = self.player.command(api, "get", json!({}))?;
        if queue["available"] == false || !self.track.as_ref().is_some_and(|t| t.matches(&queue)) {
            self.track = None;
            return Err(error(ErrorKind::Refused, "Music Assistant queue changed"));
        }
        Ok(queue)
    }

    fn stop(&mut self, api: &impl Api) -> Result<(), Error> {
        self.playing = false;
        if let Some(track) = self.track.take() {
            // MA may have been taken over in another room while nori was asleep.
            let queue = self.player.command(api, "get", json!({}))?;
            if track.matches(&queue) && queue["ended"] != true {
                self.player.command(api, "stop", json!({}))?;
            }
        }
        Ok(())
    }

    fn report(&self, position_ms: u64) {
        cast::report(self.playing, position_ms, self.player.volume);
        timers::stop(VISIBLE);
        timers::stop(END);
        if self.playing {
            // Tracks with a known end get a separate boundary wake. Poll those
            // only for drift or intervention from another controller.
            let timed = self.track.as_ref().filter(|t| t.duration_ms > 0);
            let interval = if timed.is_some() { 15_000 } else { 5000 };
            timers::start(VISIBLE, interval, true, timers::When::WhileVisible);
            // The host parks its decoder during a target cast. Wake once at the
            // expected boundary to let nori advance even with its screen off.
            if let Some(track) = timed {
                let left = track.duration_ms.saturating_sub(position_ms);
                timers::start(END, (left + 1500).min(u32::MAX as u64) as u32, false, timers::When::Always);
            }
        }
    }

    fn follow(&mut self, api: &impl Api, now: &session::NowPlaying, seek: Option<u64>) -> Result<(), Error> {
        let (Some(index), Some(song)) = (now.index, now.song.as_ref()) else {
            self.stop(api)?;
            self.report(0);
            return Ok(());
        };
        let same = self.track.as_ref().is_some_and(|t| t.index == index && t.uri == song.id);
        // A seek queued before a skip must not start or seek another occurrence.
        if seek.is_some() && !same {
            return Ok(());
        }
        if !now.playing {
            if !same {
                self.stop(api)?;
            } else {
                if self.playing {
                    self.current(api)?;
                    self.player.command(api, "pause", json!({}))?;
                    self.playing = false;
                } else if seek.is_none() {
                    return Ok(());
                }
                // MA can start playback on seek. Retain the queue item while
                // paused and apply only the final position when Play arrives.
                if let (Some(track), Some(ms)) = (&mut self.track, seek) {
                    track.resume_ms = Some(ms);
                }
            }
        } else if !same {
            if self.track.is_some() {
                self.current(api)?;
            }
            self.play(api, index, &song.id, song.duration, now.position_ms)?;
        } else if seek.is_some() || !self.playing {
            let checking = std::time::Instant::now();
            self.current(api)?;
            let Some(track) = &mut self.track else { return Ok(()) };
            if let Some(ms) = seek {
                // The host queues the button before publishing the new position.
                // Recheck after the ownership lookup in case a skip or newer
                // seek won while we waited. Allow the host's one-second tolerance.
                let latest = session::now();
                if !latest.playing
                    || latest.index != Some(index)
                    || latest.song.as_ref().is_none_or(|s| s.id != song.id)
                    || latest.position_ms.abs_diff(ms) > checking.elapsed().as_millis() as u64 + 1000
                {
                    return Ok(());
                }
                self.player.seek(api, ms)?;
            } else if let Some(ms) = track.resume_ms.take() {
                self.player.command(api, "play_index", json!({"index":track.queue_item_id,"seek_position":ms / 1000}))?;
            } else {
                self.player.command(api, "play", json!({}))?;
            }
            self.playing = true;
            track.resume_ms = None;
            track.end_check = EndCheck::Expected;
        } else {
            return Ok(());
        }
        self.report(seek.unwrap_or(now.position_ms));
        Ok(())
    }

    fn button(&mut self, api: &impl Api, button: &str) -> Result<(), Error> {
        match button {
            "volume-up" | "volume-down" => {
                let Some(level) = self.player.volume else { return Ok(()) };
                let step = match settings::stored("castVolumeStep") {
                    Some(Setting::Level(n)) => n.round().clamp(1.0, 100.0) as u8,
                    _ => 5,
                };
                let to = if button == "volume-up" { level.saturating_add(step).min(100) } else { level.saturating_sub(step) };
                self.player.volume(api, to)?;
            }
            _ => match button.split_once(':') {
                Some(("seek", value)) => {
                    let Ok(ms) = value.parse() else { return Ok(()) };
                    return self.follow(api, &session::now(), Some(ms));
                }
                Some(("volume", value)) => {
                    let Ok(to) = value.parse() else { return Ok(()) };
                    self.player.volume(api, to)?;
                }
                // A jump always comes with SongChanged, including repeated URIs.
                _ => return Ok(()),
            },
        }
        cast::report(self.playing, session::now().position_ms, self.player.volume);
        Ok(())
    }

    fn check(&mut self, api: &impl Api, end: bool) -> Result<(), Error> {
        if !self.playing || self.track.is_none() {
            return Ok(());
        }
        let queue = self.current(api)?;
        let Some(track) = self.track.as_mut() else { return Ok(()) };
        // A skip or pause during the HTTP call wins over the previous song.
        let now = session::now();
        if now.index != Some(track.index) || !now.playing || now.song.as_ref().is_none_or(|s| s.id != track.uri) {
            return Ok(());
        }
        let position_ms = (queue["elapsed_time"].as_f64().unwrap_or_default() * 1000.0) as u64;
        if queue["ended"] == true {
            let index = track.index;
            self.track = None;
            self.playing = false;
            self.report(0);
            match now.repeat {
                session::Repeat::One => session::play_at(index),
                session::Repeat::All if session::queue_length() == 1 => session::play_at(0),
                // The list index is not its position in shuffled play order.
                // nori handles a next at the end of the queue, too.
                _ => session::next(),
            }
        } else if queue["state"] == "idle"
            && track.end_check != EndCheck::Settling
            && (track.duration_ms == 0 || track.duration_ms.saturating_sub(position_ms) <= 5000)
        {
            // MA waits five seconds for more queue items before setting ended.
            // Recheck once, so a manual stop doesn't advance the queue.
            track.end_check = EndCheck::Settling;
            timers::stop(VISIBLE);
            timers::stop(END);
            timers::start(END, 5500, false, timers::When::Always);
        } else if matches!(queue["state"].as_str(), Some("paused" | "idle")) {
            self.playing = false;
            self.report(position_ms);
        } else if end || position_ms.abs_diff(now.position_ms) > 2500 {
            // A slow start can leave audio to play at the expected boundary.
            // One grace check is enough. Never poll a stalled speaker in the dark.
            if end && track.end_check == EndCheck::Late {
                return Ok(());
            }
            track.end_check = if end { EndCheck::Late } else { EndCheck::Expected };
            self.report(position_ms);
        }
        Ok(())
    }
}

impl Cast {
    fn offered(&mut self, players: Vec<Player>) {
        self.players = players;
        cast::offer(&self.players.iter().map(|p| cast::Target { id: p.id.clone(), name: p.name.clone() }).collect::<Vec<_>>());
    }

    fn stop(&mut self, api: &impl Api) -> Result<(), Error> {
        let Some(mut remote) = self.active.take() else { return Ok(()) };
        timers::stop(VISIBLE);
        timers::stop(END);
        remote.stop(api)
    }

    fn finish(&mut self, api: &impl Api) {
        if self.active.is_some() {
            if self.stop(api).is_err() {
                notices::show(notices::Tone::Problem, "cast_failed", &[]);
            }
            cast::end();
        }
    }

    pub(crate) fn reset(&mut self, api: &impl Api) {
        self.finish(api);
        if !self.players.is_empty() {
            self.offered(Vec::new());
        }
    }

    pub(crate) fn action(&mut self, api: &impl Api, profile_id: &str, id: &str) {
        let Some(id) = id.strip_prefix("cast:") else { return };
        let Some(player) = self.players.iter().find(|p| p.id == id).cloned() else { return };
        if !is_current(profile_id) {
            return self.reset(api);
        }
        let Ok(player) = player.resolve(api) else {
            notices::show(notices::Tone::Problem, "cast_failed", &[]);
            return;
        };
        // Switching speakers keeps the local decoder parked.
        if self.stop(api).is_err() {
            return self.failed(api);
        }
        cast::start(cast::Kind::Target, &player.name);
        let mut remote = Remote { player, playing: false, track: None };
        let result = remote.follow(api, &session::now(), None);
        self.active = Some(remote);
        if result.is_err() {
            self.failed(api);
        }
    }

    fn failed(&mut self, api: &impl Api) {
        // Never start local audio unexpectedly on a lost connection.
        cast::report(false, session::now().position_ms, None);
        let _ = self.stop(api);
        cast::end();
        notices::show(notices::Tone::Problem, "cast_failed", &[]);
    }

    pub(crate) fn event(&mut self, api: &impl Api, profile_id: &str, event: Event) {
        match event {
            Event::ProfileOpened(ref id) if id != profile_id => return self.reset(api),
            Event::OutputPicker(true) => {
                if !is_current(profile_id) {
                    return self.reset(api);
                }
                let players = Player::discover(api).unwrap_or_else(|_| {
                    notices::show(notices::Tone::Problem, "cast_discovery", &[]);
                    Vec::new()
                });
                return self.offered(players);
            }
            Event::MediaButton(ref b) if b == "cast-stop" => return self.finish(api),
            _ => {}
        }
        let Some(remote) = &mut self.active else { return };
        if !is_current(profile_id) {
            return self.reset(api);
        }
        let result = match event {
            // The direct jump/play/pause buttons precede the host updating
            // session::now(). These hooks follow that update, even for repeats.
            Event::SongChanged(_) | Event::PlaybackStarted | Event::PlaybackPaused => remote.follow(api, &session::now(), None),
            Event::MediaButton(button) if button.starts_with("volume") => {
                if remote.button(api, &button).is_err() {
                    notices::show(notices::Tone::Problem, "cast_failed", &[]);
                }
                return;
            }
            Event::MediaButton(button) => remote.button(api, &button),
            Event::Timer(id @ (VISIBLE | END)) => remote.check(api, id == END),
            _ => return,
        };
        if result.is_err() {
            self.failed(api);
        }
    }
}

fn is_current(profile_id: &str) -> bool {
    session::current_profile().is_some_and(|p| p.id == profile_id && p.kind == crate::MANIFEST.id)
}

#[cfg(test)]
mod tests;
