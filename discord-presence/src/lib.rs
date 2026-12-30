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
#[cfg(test)]
mod tests;

#[cfg(test)]
use tests::{log, rows, session};
#[cfg(not(test))]
use nori_plugin_sdk::{log, rows, session};
use nori_plugin_sdk::{timers, Category, Glyph, Hook, Hooks, Lifecycle, Manifest, Permission, Row, RowKind};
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
/// Reserve Discord's fifth update for clearing the activity, even with the window closed.
const RATE_MAX: usize = 4;
const RATE_WINDOW_MS: u64 = 20_000;

impl Presence {
    fn connect(&mut self, client_id: &str) -> Result<(), Fail> {
        if self.conn.is_none() || self.conn_id != client_id {
            self.conn = Some(Conn::open(client_id)?);
            self.conn_id = client_id.to_string();
        }
        Ok(())
    }

    fn update(&mut self) {
        let auto_share = switch_row("auto_share");
        let server_art = switch_row("server_art");
        let profile = (auto_share || server_art).then(session::current_profile).flatten();
        let now = session::now();
        let song = now.song.filter(|_| now.playing);
        if !self.may_send() {
            self.pending = song.is_some();
            // The visible-only timer can't clear a paused song in the background.
            if !self.pending {
                return self.clear();
            }
            return status("st_held", &[]);
        }

        let client_id = app_id();
        // A kept pipe can have closed since the previous song. Check before creating a public link.
        if profile.is_some() && song.is_some() && self.conn.as_mut().is_some_and(|c| !c.is_open()) {
            self.conn = None;
        }
        if let Err(f) = self.connect(&client_id) {
            return self.failed(f);
        }
        let Some(song) = song else { return self.clear() };
        let start_ms = now_ms().saturating_sub(now.position_ms);
        let mut image = song.cover.as_deref().and_then(public_cover);
        let mut links = Links {
            share: None,
            listen: auto_share && profile.is_some() && switch_row("listen_button"),
            custom: custom_button(),
        };
        let mut sent = links.said();
        if let Some(profile) = profile.as_ref().filter(|_| auto_share) {
            match self.share.link(&profile.id, &song) {
                Ok(url) => {
                    links.share = Some(url);
                    image = image.or_else(|| self.share.cover());
                    sent = links.said();
                }
                Err(why) => sent = format!("no share link: {why}"),
            }
        }
        if image.is_none() && server_art {
            if let Some(profile) = &profile {
                image = share::album_cover(&profile.id, &song);
            }
        }
        // Only custom applications may have an uploaded "nori" asset.
        if image.is_none() && client_id != DEFAULT_APP_ID {
            image = Some("nori".into());
        }
        let activity = activity(&song, start_ms, &links, image);

        // Retry a broken pipe once, without making another share.
        for attempt in 0..2 {
            // The profile or sharing setting may have changed during network I/O.
            if let Some(profile) = &profile {
                if (auto_share && !switch_row("auto_share")) || (server_art && !switch_row("server_art")) || !share::current(&profile.id) {
                    self.share = share::Kept::default();
                    return self.clear();
                }
            }
            match self.conn.as_mut().expect("connected above").set_activity(Some(activity.clone())) {
                Ok(()) => {
                    self.sent_at.push_back(now_ms());
                    self.pending = false;
                    self.shown_start_ms = Some(start_ms);
                    return status("st_showing", &[format!("{} – {}", song.artist, song.title), sent]);
                }
                Err(f @ Fail::Refused(_)) => return self.failed(f),
                Err(f) if attempt == 1 => return self.failed(f),
                Err(_) => {
                    self.conn = None;
                    if let Err(f) = self.connect(&client_id) {
                        return self.failed(f);
                    }
                }
            }
        }
    }

    fn clear(&mut self) {
        self.pending = false;
        let Some(conn) = &mut self.conn else { return };
        if self.shown_start_ms.take().is_some() {
            if let Err(f) = conn.set_activity(None) {
                return self.failed(f);
            }
            self.sent_at.push_back(now_ms());
        }
        status("st_idle", &[]);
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
    if let Some(image) = image {
        assets.insert("large_image".into(), json!(image));
    }
    if !song.album.is_empty() {
        assets.insert("large_text".into(), json!(field(&song.album)));
    }
    // With auto share, a click on the cover opens the track in the browser.
    if let Some(url) = &links.share {
        assets.insert("large_url".into(), json!(url));
    }
    if !assets.is_empty() {
        a.insert("assets".into(), assets.into());
    }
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
    if url.len() > 256 {
        return None;
    }
    let parsed = public_https(&url)?;
    if parsed.fragment().is_some() {
        return None;
    }
    let path = percent_encoding::percent_decode_str(parsed.path()).decode_utf8().ok()?;
    if path.to_ascii_lowercase().contains("/rest/getcoverart") {
        return None;
    }
    const SECRET: &[&str] = &[
        "u", "t", "s", "p", "user", "username", "password", "token", "apikey", "api_key",
        "api-key", "jwt", "auth", "authorization", "access_token", "session", "key", "sig",
        "signature", "x-amz-signature", "x-goog-signature",
    ];
    if parsed.query_pairs().any(|(key, _)| SECRET.contains(&key.to_ascii_lowercase().as_str())) {
        return None;
    }
    Some(url)
}

/// an https URL whose host is a public name: not localhost, a .local/.lan name, a bare IP or a
/// single-label name. Discord's viewers could reach nothing else, and those would say where you live.
pub(crate) fn public_https(url: &str) -> Option<url::Url> {
    let parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    // domain() excludes IP literals, including abbreviated IPv4 addresses.
    let host = parsed.domain()?.trim_end_matches('.');
    if !host.contains('.') || [".localhost", ".local", ".lan", ".internal", ".home.arpa"].iter().any(|suffix| host.ends_with(suffix)) {
        return None;
    }
    Some(parsed)
}

/// a share link fit for Discord: the server's own, when it is public https.
pub(crate) fn public_link(url: &str) -> Option<String> {
    public_https(url).map(|_| url.to_string())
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
    (!label.is_empty() && public_https(&url).is_some() && url.len() <= 512).then_some((label, url))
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

    fn changed(&mut self, row: String, value: Value) {
        if matches!(row.as_str(), "auto_share" | "server_art") && matches!(value, Value::Switch(false)) && !self.may_send() {
            self.clear();
        }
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
            Event::ProfileOpened(_) => {
                self.share = share::Kept::default();
                self.clear();
            }
            Event::SongChanged(_) | Event::PlaybackStarted | Event::PlaybackPaused => self.update(),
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
    // Auto share uses createShare for the song link and its cover.
    permissions: &[Permission::PlaybackRead, Permission::Subsonic],
    hooks: &[Hook::PlaybackStarted, Hook::PlaybackPaused, Hook::SongChanged, Hook::ProfileOpened],
    rows: &[
        Row::new("status", RowKind::Status),
        Row::choice("display", &["show_app", "show_artist", "show_song"], 1),
        Row::new("app_id", RowKind::Text).hint("app_id_hint"),
        Row::switch("server_art", false).hint("server_art_hint"),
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
