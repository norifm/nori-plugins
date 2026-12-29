//! Keep one API request in flight. A push can invalidate a page, and a
//! command that replaced the queue can invalidate every old row at once.
use std::collections::VecDeque;

use nori_plugin_sdk::receiver::{Action, Connection, Control, Position, Queue};
use nori_plugin_sdk::types::Song;
use serde::Deserialize;
use serde_json::{json, value::RawValue, Value};

use super::{send, Fault, API, SECOND};
use crate::catalog::item::song;

const PAGE: usize = 200;
// The guest can receive commands throughout a reconnect. Bound the backlog
// here as well as in the host, especially for large enqueue requests.
const MAX_PENDING: usize = 16;
// The host accepts 512 KiB per send. Leave room for the command envelope,
// including the player ID. Check before staging a destructive queue clear.
const MAX_MEDIA: usize = 512 * 1024 - 512;

#[derive(Default)]
pub(super) struct Mirror {
    ready: bool,
    serial: u64,
    request: Option<Request>,
    retry: Option<i64>,
    awaiting_permission: bool,
    refresh: bool,
    reload: bool,
    pages: Option<Pages>,
    commands: VecDeque<Command>,
    entries: Vec<String>,
    locked: Option<u32>,
    current: Option<String>,
    index: Option<u32>,
    playing: bool,
    ms: u64,
    repeat: u8,
    shuffle: bool,
}

struct Request {
    kind: Kind,
    id: String,
    deadline: i64,
}

#[derive(PartialEq, Eq)]
enum Kind {
    Snapshot,
    Page,
    Command,
    Jump,
}

enum Command {
    Call(&'static str, Value),
    Select(Selection),
    Delete(Vec<String>),
}

struct Selection {
    uri: String,
    occurrence: usize,
    count: usize,
}

#[derive(Default)]
struct Pages {
    entries: Vec<String>,
    songs: Vec<Song>,
    matches: usize,
    selected: Option<String>,
}

// MA pushes library and player updates for the whole server. Keep their
// payloads borrowed, and skip the embedded tracks on position-only updates.
#[derive(Deserialize)]
struct Message<'a> {
    message_id: Option<&'a str>,
    error_code: Option<i32>,
    event: Option<&'a str>,
    object_id: Option<String>,
    #[serde(borrow)]
    data: Option<&'a RawValue>,
    #[serde(borrow)]
    result: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Snapshot<'a> {
    queue_id: &'a str,
    state: Option<&'a str>,
    items: Option<usize>,
    current_index: Option<u32>,
    index_in_buffer: Option<u32>,
    last_locked_index: Option<u32>,
    ended: Option<bool>,
    elapsed_time: Option<f64>,
    shuffle_enabled: Option<bool>,
    repeat_mode: Option<&'a str>,
}

fn decode<'a, T: Deserialize<'a>>(data: Option<&'a RawValue>) -> Result<T, Fault> {
    serde_json::from_str(data.ok_or(Fault::Lost)?.get()).map_err(|_| Fault::Lost)
}

fn millis(seconds: f64) -> u64 {
    (seconds * 1000.0).round() as u64
}

fn track(uri: &str) -> bool {
    uri.split_once("://track/").is_some_and(|(provider, id)| {
        !provider.is_empty()
            && !id.is_empty()
            && !matches!(provider, "http" | "https" | "file")
            && provider.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}

impl Selection {
    // A provider URI may come back as its library copy.
    fn matches(&self, media: &Value) -> bool {
        if media["uri"] == self.uri {
            return true;
        }
        let Some((source, id)) = self.uri.split_once("://track/") else { return false };
        media["provider_mappings"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|mapping| mapping["item_id"] == id && (mapping["provider_instance"] == source || mapping["provider_domain"] == source))
    }
}

impl Mirror {
    pub(super) fn ready(&self) -> bool {
        self.ready
    }

    pub(super) fn next_wake(&self) -> Option<i64> {
        self.retry.or_else(|| self.request.as_ref().map(|r| r.deadline))
    }

    pub(super) fn offline(&mut self, out: &mut Vec<Action>) {
        // After a lost reply we cannot tell which edits landed. In particular,
        // never send the second half of a replacement to a new connection.
        if self.ready {
            self.playing = false;
            self.publish(out);
            self.commands.clear();
        }
        *self = Self { commands: std::mem::take(&mut self.commands), serial: self.serial, ..Self::default() };
    }

    fn editable(&self, i: u32) -> bool {
        self.locked.is_none_or(|last| i > last) && (i as usize) < self.entries.len()
    }

    pub(super) fn command(&mut self, command: Control, out: &mut Vec<Action>) {
        use Command::Call;
        use Control::*;
        // The engine holds audio until a stream boundary after a jump. Reject
        // stale seeks explicitly instead of applying them to a new occurrence.
        // PlayAt names the last displayed entry by its stable queue item ID.
        let refreshing = !self.ready || self.reload || self.pages.is_some();
        let jump = matches!(command, PlayAt(_) | Seek(_) | Next | Previous);
        if matches!(command, Seek(_)) && (refreshing || self.current.is_none())
            || matches!(command, PlayAt((at, _)) if self.entries.get(at as usize).is_none())
        {
            out.push(Action::Clear);
            return;
        }
        if matches!(command, Remove(_) | Move(_) | Clear) && refreshing {
            return;
        }
        if let Replace((ids, _, _)) | Enqueue((ids, _)) = &command {
            // Most URIs need no escaping. A quoted character can expand to six bytes.
            let bytes = ids.iter().map(|id| id.len() + 3).sum::<usize>();
            if bytes > MAX_MEDIA || (bytes > MAX_MEDIA / 6 && serde_json::to_string(ids).map_or(true, |s| s.len() > MAX_MEDIA)) {
                out.push(Action::Failure("Choose fewer tracks for this Music Assistant queue.".into()));
                return;
            }
        }
        // A slow or disconnected player should get the final scrub position.
        if matches!(command, Seek(_)) && matches!(self.commands.back(), Some(Call("seek", _))) {
            self.commands.pop_back();
        }
        if self.commands.len() >= MAX_PENDING && !matches!(command, Stop | Replace(_)) {
            if matches!(command, Pause) {
                self.commands.clear();
            } else {
                if jump {
                    out.push(Action::Clear);
                }
                out.push(Action::Failure("Too many pending Music Assistant commands. Try again after the player catches up.".into()));
                return;
            }
        }
        let operation = match command {
            Play => Call("play", json!({})),
            Pause => Call("pause", json!({})),
            Toggle => Call("play_pause", json!({})),
            Next => Call("next", json!({})),
            Previous => Call("previous", json!({})),
            Stop => {
                self.commands.clear();
                Call("stop", json!({}))
            }
            Seek(ms) => Call("seek", json!({"position":ms / 1000})),
            Shuffle(on) => Call("shuffle", json!({"shuffle_enabled":on})),
            Repeat(mode) => Call("repeat", json!({"repeat_mode":match mode {1 => "one", 2 => "all", _ => "off"}})),
            PlayAt((at, ms)) => {
                let Some(entry) = self.entries.get(at as usize) else { return };
                Call("play_index", json!({"index":entry,"seek_position":ms / 1000}))
            }
            Remove(i) if self.editable(i) => Call("delete_item", json!({"item_id_or_index":self.entries[i as usize]})),
            Move((from, to)) if from != to && self.editable(from) && self.editable(to) => {
                Call("move_item", json!({"queue_item_id":self.entries[from as usize],"pos_shift":i64::from(to) - i64::from(from)}))
            }
            Clear => {
                let start = self.locked.max(self.index).map_or(0, |i| i.saturating_add(1) as usize);
                // MA's clear would also stop the current song.
                if start >= self.entries.len() || self.commands.iter().any(|op| matches!(op, Command::Delete(_))) {
                    return;
                }
                // Snapshot the occurrences, then build only one request at a time.
                Command::Delete(self.entries[start..].to_vec())
            }
            Replace((ref ids, _, _)) | Enqueue((ref ids, _)) if ids.is_empty() || !ids.iter().all(|id| track(id)) => {
                out.push(Action::Failure("Expected Music Assistant track URIs.".into()));
                return;
            }
            Enqueue((ids, next)) => Call("play_media", json!({"media":ids,"option":if next {"next"} else {"add"}})),
            Replace((ids, start, shuffle)) => {
                let start = start as usize;
                let Some(uri) = ids.get(start) else { return };
                self.commands.clear();
                if ids.len() > 1 && !shuffle {
                    // start_item only applies to collections. Stage this list
                    // silently and play the requested occurrence by queue ID.
                    let select = Selection {
                        uri: uri.clone(),
                        occurrence: ids[..start].iter().filter(|s| *s == uri).count(),
                        count: ids.iter().filter(|s| *s == uri).count(),
                    };
                    self.commands.extend([
                        Call("clear", json!({})),
                        Call("play_media", json!({"option":"add","media":ids,"shuffle":false})),
                        Command::Select(select),
                    ]);
                    return;
                }
                Call("play_media", json!({"media":ids,"option":"replace","shuffle":shuffle}))
            }
            Volume(_) | Remove(_) | Move(_) => return,
        };
        self.commands.push_back(operation);
    }

    pub(super) fn drive(&mut self, player: &str, now: i64, out: &mut Vec<Action>) -> Result<(), Fault> {
        if let Some(request) = &self.request {
            return if now >= request.deadline { Err(Fault::Lost) } else { Ok(()) };
        }
        if self.retry.is_some_and(|at| at > now) {
            return Ok(());
        }
        self.retry = None;
        let (kind, method, mut args) = if let Some(Command::Delete(entries)) = self.commands.front_mut() {
            let entry = entries.pop().ok_or(Fault::Lost)?;
            if entries.is_empty() {
                self.commands.pop_front();
            }
            (Kind::Command, "delete_item", json!({"item_id_or_index":entry}))
        } else if self.ready && matches!(self.commands.front(), Some(Command::Call(..))) {
            let Some(Command::Call(method, args)) = self.commands.pop_front() else { unreachable!() };
            let kind = if matches!(method, "play_index" | "seek" | "next" | "previous") { Kind::Jump } else { Kind::Command };
            (kind, method, args)
        } else if !self.ready || std::mem::take(&mut self.refresh) {
            (Kind::Snapshot, "get", json!({}))
        } else if self.reload || self.pages.is_some() {
            if std::mem::take(&mut self.reload) {
                self.pages = Some(Pages::default());
            }
            let offset = self.pages.as_ref().map_or(0, |p| p.entries.len());
            (Kind::Page, "items", json!({"limit":PAGE,"offset":offset}))
        } else {
            return Ok(());
        };
        self.serial = self.serial.wrapping_add(1);
        let id = self.serial.to_string();
        args["queue_id"] = json!(player);
        out.push(send(API, json!({"message_id":id,"command":format!("player_queues/{method}"),"args":args})));
        self.request = Some(Request { kind, id, deadline: now.saturating_add(45 * SECOND) });
        Ok(())
    }

    pub(super) fn message(&mut self, config: &Connection, text: &str, now: i64, out: &mut Vec<Action>) -> Result<(), Fault> {
        let message: Message = serde_json::from_str(text).map_err(|_| Fault::Lost)?;
        let Some(id) = message.message_id else {
            if message.object_id.as_deref() != Some(&config.device_id) {
                return Ok(());
            }
            match message.event {
                Some("queue_time_updated") if self.ready => {
                    self.ms = millis(decode(message.data)?);
                    if !self.reload && self.pages.is_none() {
                        self.publish(out);
                    }
                }
                Some(event @ ("queue_added" | "queue_items_updated" | "queue_updated")) => {
                    let queue: Snapshot = decode(message.data)?;
                    if queue.queue_id != config.device_id {
                        return Ok(());
                    }
                    // A push supersedes an earlier query, even if its response
                    // arrives after this event.
                    if self.request.as_ref().is_some_and(|r| r.kind == Kind::Snapshot) {
                        self.request = None;
                    }
                    self.snapshot(queue, event != "queue_updated", out);
                }
                _ => {}
            }
            return Ok(());
        };
        let Some(request) = self.request.take_if(|r| r.id == id) else { return Ok(()) };
        match message.error_code {
            Some(20 | 21 | 23) => return Err(Fault::Refused("Check the Music Assistant access token.")),
            Some(22) if !self.ready && !self.awaiting_permission => {
                // A filtered user gains access when the proxy finishes binding
                // the new player. Give that event one chance to arrive.
                self.awaiting_permission = true;
                self.retry = Some(now.saturating_add(SECOND));
                return Ok(());
            }
            Some(22) => return Err(Fault::Refused("Music Assistant denied access to the player queue.")),
            _ => {}
        }
        match request.kind {
            Kind::Snapshot if message.result.is_none() && !self.ready => {
                // A new player may finish registering after the clock exchange.
                self.retry = Some(now.saturating_add(350_000));
            }
            Kind::Snapshot => {
                let queue: Snapshot = decode(message.result)?;
                if queue.queue_id != config.device_id {
                    return Err(Fault::Lost);
                }
                self.snapshot(queue, false, out);
            }
            Kind::Page if self.reload => {}
            Kind::Page => self.page(config, decode(message.result)?, out)?,
            Kind::Command | Kind::Jump => {
                if message.error_code.is_some() {
                    // Drop dependent edits, but never let a failed request swallow a later stop.
                    let jumping = request.kind == Kind::Jump || self.commands.iter().any(|op| matches!(op, Command::Call("play_index" | "seek" | "next" | "previous", _)));
                    self.commands.retain(|op| matches!(op, Command::Call("pause" | "stop", _)));
                    if jumping && self.commands.is_empty() {
                        out.push(Action::Clear);
                    }
                    out.push(Action::Failure("Music Assistant rejected the playback command.".into()));
                }
                self.refresh = true;
                if matches!(self.commands.front(), Some(Command::Select(_))) {
                    self.reload = true;
                }
            }
        }
        Ok(())
    }

    fn snapshot(&mut self, queue: Snapshot<'_>, items_changed: bool, out: &mut Vec<Action>) {
        let shuffle = queue.shuffle_enabled.unwrap_or(false);
        let repeat = match queue.repeat_mode {
            Some("one") => 1,
            Some("all") => 2,
            _ => 0,
        };
        self.index = queue.current_index;
        self.playing = queue.state == Some("playing");
        // MA knows whether its preloaded next item is still replaceable.
        // On older servers repeat may put the buffered index before the current one.
        self.locked = if queue.ended == Some(true) { None } else { queue.last_locked_index.or_else(|| self.index.max(queue.index_in_buffer)) };
        self.ms = millis(queue.elapsed_time.unwrap_or_default());
        let different_count = queue.items.is_some_and(|n| n != self.entries.len());
        self.reload |= !self.ready || items_changed || self.shuffle != shuffle || self.repeat != repeat || (different_count && self.pages.is_none());
        self.ready = true;
        self.retry = None;
        self.shuffle = shuffle;
        self.repeat = repeat;
        if !self.reload && self.pages.is_none() {
            self.publish(out);
        }
    }

    fn page(&mut self, config: &Connection, rows: Vec<&RawValue>, out: &mut Vec<Action>) -> Result<(), Fault> {
        if rows.len() > PAGE {
            return Err(Fault::Lost);
        }
        let pages = self.pages.as_mut().ok_or(Fault::Lost)?;
        // Keep only one detailed media object in guest memory at a time.
        for (i, raw) in rows.iter().enumerate() {
            let row: Value = decode(Some(raw))?;
            let entry = row["queue_item_id"].as_str().filter(|s| !s.is_empty()).ok_or(Fault::Lost)?;
            if row["queue_id"].as_str().is_some_and(|id| id != config.device_id) || (i == 0 && pages.entries.iter().step_by(PAGE).any(|first| first == entry)) {
                return Err(Fault::Lost);
            }
            let media = &row["media_item"];
            let mut item = song(config.address.trim_end_matches('/'), media);
            // Announcements and non-catalog items also occupy queue slots.
            if item.id.is_empty() {
                item.id = entry.into();
            }
            if item.title.is_empty() {
                item.title = row["name"].as_str().unwrap_or_default().into();
            }
            if item.duration == 0 {
                item.duration = row["duration"].as_f64().unwrap_or_default() as u32;
            }
            if let Some(Command::Select(wanted)) = self.commands.front() {
                if wanted.matches(media) {
                    if pages.matches == wanted.occurrence && row["available"] != false && media["is_playable"] != false && media["available"] != false {
                        pages.selected = Some(entry.to_owned());
                    }
                    pages.matches += 1;
                }
            }
            pages.entries.push(entry.to_owned());
            pages.songs.push(item);
        }
        if rows.len() == PAGE {
            return Ok(());
        }
        let pages = self.pages.take().ok_or(Fault::Lost)?;
        if let Some(Command::Select(wanted)) = self.commands.front() {
            // MA may drop unplayable tracks. A missing duplicate makes the
            // remaining occurrences ambiguous even when the index still fits.
            if let Some(id) = pages.selected.filter(|_| pages.matches == wanted.count) {
                self.commands.pop_front();
                self.commands.push_front(Command::Call("play_index", json!({"index":id})));
            } else {
                self.commands.clear();
                out.push(Action::Failure("Music Assistant could not queue the selected song.".into()));
            }
        }
        self.entries = pages.entries;
        out.push(Action::Replace(Queue { songs: pages.songs, index: self.valid_index(), shuffle: self.shuffle, repeat: self.repeat }));
        self.publish(out);
        Ok(())
    }

    fn valid_index(&self) -> Option<u32> {
        self.index.filter(|&i| (i as usize) < self.entries.len())
    }

    fn publish(&mut self, out: &mut Vec<Action>) {
        let index = self.valid_index();
        let entry = index.map(|i| &self.entries[i as usize]);
        let changed = self.current.as_ref() != entry;
        if changed {
            self.current = entry.cloned();
        }
        out.push(Action::State(Position { index, playing: self.playing, position_ms: self.ms, changed }));
    }
}
