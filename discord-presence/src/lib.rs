//! Discord Rich Presence for nori: shows the song playing as "Listening to …" on your Discord profile.
//!
//! Discord's desktop app listens on a pipe (`discord-ipc-N`), which nori opens for the plugin once the
//! user allows it on the plugin's page (plugin API 10). Needs nori 1.3.5 or later.

mod ipc;
mod share;

use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use nori_plugin_sdk::hooks::Event;
use nori_plugin_sdk::types::{Song, Value};
use nori_plugin_sdk::{log, rows, session, timers, Category, Glyph, Hook, Hooks, Lifecycle, Manifest, Permission, Row, RowKind};
use serde_json::{json, Map};

use ipc::{Conn, Fail};

/// a placeholder application titled "Nori" on Discord's developer portal
/// used to set "Listening to {app name}" on the profile
const DEFAULT_APP_ID: &str = "1577059964424290354";
const LISTEN_LABEL: &str = "Listen in browser";

/// what's displayed on status row
/// 0 => app name
/// 1 => artist
/// 2 => song title
const DISPLAY_TYPES: [u8; 3] = [0, 1, 2];

#[derive(Default)]
struct Presence {
    conn: Option<Conn>,
    /// the client id `conn` was opened with; a change reconnects.
    conn_id: String,
    /// the last song nori said is playing.
    song: Option<Song>,
    /// the share link of the track playing, while it lasts.
    share: share::Kept,
    /// when the song started by the progress bar Discord shows (ms since the epoch); None while it
    /// shows none (paused, nothing sent).
    shown_start_ms: Option<u64>,
    /// after a failed update, when the timer may try again (ms since the epoch).
    retry_at_ms: u64,
    /// when the last few SET_ACTIVITY went out (ms since the epoch), for Discord's rate limit.
    sent_at: VecDeque<u64>,
    /// an update held back by the rate limit: the next event or timer tick sends what plays then.
    pending: bool,
}

/// the timer that watches the position: nori has no event for a seek or a repeated song.
const WATCH: u32 = 1;
const WATCH_MS: u32 = 2000;
/// how far nori's position may stray from Discord's bar before it is sent again. Discord's own
/// clock and the timer's period make a second or so of difference normal.
const DRIFT_MS: u64 = 2500;
/// how long the timer waits between tries while Discord can't be reached.
const RETRY_MS: u64 = 10_000;
/// Discord takes about 5 activity updates per 20 s on one connection; we stay under it.
const RATE_MAX: usize = 4;
const RATE_WINDOW_MS: u64 = 20_000;

impl Presence {
    /// sends what plays now to Discord (or clears it), connecting first when needed.
    fn update(&mut self) {
        let client_id = app_id();

        // Fast skipping: hold back, and send what plays then on the next event or timer tick.
        if !self.may_send() {
            self.pending = true;
            return status("st_held", &[]);
        }

        let now = session::now();
        if let Some(song) = now.song.clone() {
            self.song = Some(song);
        }
        // What the status line says about the buttons, since Discord hides your own from you.
        let mut sent = String::new();
        // The song's start by nori's position: the progress bar's start, while playing.
        let start_ms = now.playing.then(|| now_ms().saturating_sub(now.position_ms));
        // Nothing while paused: the status clears until the song plays again.
        let activity = match (&self.song, start_ms) {
            (Some(song), Some(start_ms)) => {
                // A share is made for any song on the server: its page is where the cover comes from.
                // The link itself goes on the status only when auto share is on.
                let share = self.share.link(song);
                let shared = switch_row("auto_share");
                let links = Links {
                    share: if shared { share.as_ref().ok().cloned() } else { None },
                    listen: shared && switch_row("listen_button"),
                    custom: custom_button(),
                };
                sent = match (&share, shared) {
                    (Err(why), true) => format!("no share link: {why}"),
                    _ => links.said(),
                };
                let image = cover_for(song, share.as_deref().ok());
                Some(activity(song, start_ms, &links, image))
            }
            _ => None,
        };

        // One retry: a kept connection may have died since the last update (Discord restarted, the
        // pipe was closed), and that only shows when we use it.
        for attempt in 0..2 {
            if self.conn.is_none() || self.conn_id != client_id {
                match Conn::open(&client_id) {
                    Ok(c) => {
                        self.conn = Some(c);
                        self.conn_id = client_id.clone();
                    }
                    Err(f) => return self.failed(f),
                }
            }
            match self.conn.as_mut().expect("opened above").set_activity(activity.clone()) {
                Ok(()) => {
                    self.sent_at.push_back(now_ms());
                    self.pending = false;
                    self.shown_start_ms = if activity.is_some() { start_ms } else { None };
                    return match &self.song {
                        Some(s) if activity.is_some() => status("st_showing", &[format!("{} – {}", s.artist, s.title), sent]),
                        _ => status("st_idle", &[]),
                    };
                }
                Err(Fail::Refused(why)) => return self.failed(Fail::Refused(why)),
                Err(f) => {
                    self.conn = None;
                    if attempt == 1 {
                        self.failed(f);
                    }
                }
            }
        }
    }

    /// the timer's check: sends again when Discord's progress bar no longer matches nori's position
    /// (a seek, a repeated or restarted song), or tries again after a failure. Reads only nori's own
    /// state unless something is off, so it costs nothing most ticks.
    fn watch(&mut self) {
        if self.pending && self.may_send() {
            return self.update();
        }
        let now = session::now();
        let at = now_ms();
        if self.conn.is_none() {
            // Not connected: after a failure (Discord still starting, say), once per RETRY_MS.
            if now.song.is_some() && at >= self.retry_at_ms {
                self.update();
            }
            return;
        }
        let (Some(shown), true) = (self.shown_start_ms, now.playing) else { return };
        let start = at.saturating_sub(now.position_ms);
        if start.abs_diff(shown) > DRIFT_MS {
            self.update();
        }
    }

    /// whether one more SET_ACTIVITY stays within the rate limit.
    fn may_send(&mut self) -> bool {
        let at = now_ms();
        while self.sent_at.front().is_some_and(|&t| at.saturating_sub(t) >= RATE_WINDOW_MS) {
            self.sent_at.pop_front();
        }
        self.sent_at.len() < RATE_MAX
    }

    fn failed(&mut self, f: Fail) {
        self.conn = None;
        self.shown_start_ms = None;
        self.retry_at_ms = now_ms() + RETRY_MS;
        match f {
            Fail::NotAllowed => status("st_not_allowed", &[]),
            Fail::NoPipes => status("st_no_pipes", &[]),
            Fail::NoDiscord => status("st_no_discord", &[]),
            Fail::Refused(why) => {
                log::write(log::Level::Warn, &format!("Discord refused: {why}"));
                status("st_refused", &[why]);
            }
            Fail::Broken(why) => {
                log::write(log::Level::Warn, &format!("connection to Discord failed: {why}"));
                status("st_error", &[why]);
            }
        }
    }
}

/// the cover Discord shows: the song's own cover when it's already public (a streaming plugin's CDN),
/// else your server's, through the song's share. None shows the app's "nori" art asset.
fn cover_for(song: &Song, share: Option<&str>) -> Option<String> {
    let server = || if song.external { None } else { share::cover(&song.id, share) };
    song.cover.as_deref().and_then(public_cover).or_else(server)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Discord's activity for `song`: type 2 is "Listening". `start_ms`: when the song started by its
/// position.
fn activity(song: &Song, start_ms: u64, links: &Links, image: Option<String>) -> serde_json::Value {
    let mut a = Map::new();
    a.insert("type".into(), json!(2));
    a.insert("details".into(), json!(field(&song.title)));
    a.insert("state".into(), json!(field(&song.artist)));
    let display = choice_row("display").min(DISPLAY_TYPES.len() as u32 - 1) as usize;
    a.insert("status_display_type".into(), json!(DISPLAY_TYPES[display]));

    let mut t = Map::new();
    t.insert("start".into(), json!(start_ms));
    if song.duration > 0 {
        t.insert("end".into(), json!(start_ms + song.duration as u64 * 1000));
    }
    a.insert("timestamps".into(), t.into());

    let mut assets = Map::new();
    // "nori" is an art asset the user may upload to their Discord app; missing, Discord shows none.
    assets.insert("large_image".into(), json!(image.unwrap_or_else(|| "nori".into())));
    if !song.album.is_empty() {
        assets.insert("large_text".into(), json!(field(&song.album)));
    }
    // With auto share, a click on the cover opens the track in the browser.
    if let Some(url) = &links.share {
        assets.insert("large_url".into(), json!(url));
    }
    a.insert("assets".into(), assets.into());
    let buttons = links.buttons();
    if !buttons.is_empty() {
        a.insert("buttons".into(), buttons.into());
    }
    a.into()
}

/// a cover URL that is safe to hand to Discord, which shows it to everyone who sees your profile.
/// Only plain https URLs on public hosts: a Subsonic cover URL carries your login (u/t/s/p) and points at
/// your own server, so those never leave nori.
fn public_cover(url: &str) -> Option<String> {
    let url = url.replace("{size}", "512");
    if url.len() > 256 || !public_https(&url) {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    if let Some((_, query)) = url.split_once('?') {
        const SECRET: [&str; 8] = ["u", "t", "s", "p", "token", "apikey", "api_key", "jwt"];
        let leaks = query.split('&').any(|kv| SECRET.contains(&kv.split('=').next().unwrap_or("").to_ascii_lowercase().as_str()));
        if leaks || rest.contains("/rest/getCoverArt") {
            return None;
        }
    }
    Some(url)
}

/// an https URL whose host is a public name: not localhost, a .local/.lan name, a bare IP or a
/// single-label name. Discord's viewers could reach nothing else, and those would say where you live.
pub(crate) fn public_https(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("").rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("").to_ascii_lowercase();
    !(host.is_empty()
        || host == "localhost"
        || host.ends_with(".local")
        || host.ends_with(".lan")
        || host.ends_with(".internal")
        || host.parse::<std::net::IpAddr>().is_ok()
        || !host.contains('.'))
}

/// a share link fit for Discord: the server's own, when it is public https.
pub(crate) fn public_link(url: &str) -> Option<String> {
    public_https(url).then(|| url.to_string())
}

/// buttons under the status (Discord shows at most two, labels of 1 to 32 characters) and the
/// link a click on the cover opens.
struct Links {
    /// the song's share link, with auto share on.
    share: Option<String>,
    /// a "Listen in browser" button for `share`.
    listen: bool,
    /// the user's own button: its label and address.
    custom: Option<(String, String)>,
}

impl Links {
    fn buttons(&self) -> Vec<serde_json::Value> {
        let mut b = Vec::new();
        if let (true, Some(url)) = (self.listen, &self.share) {
            b.push(json!({ "label": LISTEN_LABEL, "url": url }));
        }
        if let Some((label, url)) = &self.custom {
            b.push(json!({ "label": label, "url": url }));
        }
        b
    }

    /// what the status line says was sent, since Discord hides your own buttons from you.
    fn said(&self) -> String {
        let mut parts = Vec::new();
        if self.share.is_some() {
            parts.push("cover links to the song");
        }
        if self.listen && self.share.is_some() {
            parts.push("listen button");
        }
        if self.custom.is_some() {
            parts.push("your button");
        }
        if parts.is_empty() { "no links".into() } else { parts.join(", ") }
    }
}

/// application id on the plugin's page, or nori's own.
fn app_id() -> String {
    let id = text_row("app_id");
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) { id } else { DEFAULT_APP_ID.into() }
}

/// user's own button, when it is on and both its label and a public https address are filled in.
fn custom_button() -> Option<(String, String)> {
    if !switch_row("custom_button") {
        return None;
    }
    let label: String = text_row("button_label").chars().take(32).collect();
    let url = text_row("button_url");
    (!label.is_empty() && public_https(&url) && url.len() <= 512).then_some((label, url))
}

/// Discord takes 2 to 128 characters in its text fields: a shorter value gets dots ("A" -> "A.").
/// Spaces would not do, since Discord trims them and then refuses the field.
fn field(s: &str) -> String {
    let mut s: String = s.trim().chars().take(128).collect();
    while s.chars().count() < 2 {
        s.push('.');
    }
    s
}

fn switch_row(id: &str) -> bool {
    matches!(rows::get(id), Some(Value::Switch(true)))
}

fn text_row(id: &str) -> String {
    match rows::get(id) {
        Some(Value::Text(t)) => t.trim().to_string(),
        _ => String::new(),
    }
}

fn choice_row(id: &str) -> u32 {
    match rows::get(id) {
        Some(Value::Choice(i)) => i,
        _ => 0,
    }
}

fn status(words: &str, args: &[String]) {
    rows::set_status("status", words, args);
}

impl Lifecycle for Presence {
    fn start(&mut self) {
        // While nori's window is in view: that's where seeks happen, and on its return the first tick
        // catches up with what changed while it was hidden. Since nori 1.3.4 the desktop plays on with its
        // window closed: then only the hooks below update Discord.
        timers::start(WATCH, WATCH_MS, true, timers::When::WhileVisible);
        self.update();
    }

    fn changed(&mut self, _row: String, _value: Value) {
        self.update();
    }

    fn action(&mut self, id: String) {
        if id == "reconnect" {
            self.conn = None;
            self.update();
        }
    }
}

impl Hooks for Presence {
    fn on(&mut self, event: Event) {
        match event {
            Event::SongChanged(song) => {
                self.song = song;
                self.update();
            }
            Event::PlaybackStarted | Event::PlaybackPaused => self.update(),
            Event::Timer(WATCH) => self.watch(),
            _ => {}
        }
    }
}

/// your server's share pages name its covers, so the plugin must reach your server: `server` is the open
/// profile's own servers, their alternate addresses included (nori 1.3.4 and later).
const NET: &[&str] = &["server"];

/// Discord's pipes, any number (a second client takes the next).
const PIPES: &[&str] = &["discord-ipc-*"];

const MANIFEST: Manifest = Manifest {
    net: NET,
    pipes: PIPES,
    // Subsonic: createShare on your server, whose share page names the song's cover; with auto share on,
    // its link also goes on your status.
    permissions: &[Permission::PlaybackRead, Permission::Subsonic],
    hooks: &[Hook::PlaybackStarted, Hook::PlaybackPaused, Hook::SongChanged],
    rows: &[
        Row::new("status", RowKind::Status),
        Row::choice("display", &["show_app", "show_artist", "show_song"], 1),
        Row::new("app_id", RowKind::Text).hint("app_id_hint"),
        Row::switch("auto_share", false).hint("auto_share_hint"),
        Row::switch("listen_button", false).hint("listen_button_hint"),
        Row::switch("custom_button", false),
        Row::new("button_label", RowKind::Text).hint("button_label_hint"),
        Row::new("button_url", RowKind::Text).hint("button_url_hint"),
        Row::new("reconnect", RowKind::Action).glyph(Glyph::Gear),
    ],
    category: Category::Other,
    ..Manifest::new("net.arda0.discord-rich-presence")
};

nori_plugin_sdk::plugin!(Presence, MANIFEST, lifecycle, hooks);
