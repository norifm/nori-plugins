//! Exercise the real Discord frames and Navidrome requests with in-memory host imports.
use super::*;
use nori_plugin_sdk::types::{Error, ErrorKind, Explicit};
use serde_json::Value as Json;
use std::cell::{Cell, RefCell};

thread_local! {
    static CLOSE_ON_READY: Cell<bool> = const { Cell::new(false) };
    static SWITCH_ON_SHARE: Cell<bool> = const { Cell::new(false) };
    static ALLOWED: Cell<bool> = const { Cell::new(true) };
    static SERVER_ART: Cell<bool> = const { Cell::new(false) };
    static IMAGE: Cell<&'static str> = const { Cell::new("https://music.example.org/base/share/img/a.b-c_d?size=1200") };
    static SHARING: Cell<bool> = const { Cell::new(false) };
    static PLAYING: Cell<bool> = const { Cell::new(true) };
    static PROFILE: Cell<&'static str> = const { Cell::new("one") };
    static SHARES: Cell<usize> = const { Cell::new(0) };
    static SENT: RefCell<Vec<Json>> = const { RefCell::new(Vec::new()) };
}

pub mod log {
    pub use nori_plugin_sdk::log::Level;
    pub fn write(_: Level, _: &str) {}
}

pub mod rows {
    use super::*;
    pub fn get(id: &str) -> Option<Value> {
        match id {
            "auto_share" => Some(Value::Switch(SHARING.get())),
            "server_art" => Some(Value::Switch(SERVER_ART.get())),
            _ => None,
        }
    }
    pub fn set_status(_: &str, _: &str, _: &[String]) {}
}

pub mod session {
    use super::*;
    use nori_plugin_sdk::session::{NowPlaying, Profile, Repeat};
    pub fn current_profile() -> Option<Profile> {
        Some(Profile { id: PROFILE.get().into(), kind: "subsonic".into(), name: String::new() })
    }
    pub fn now() -> NowPlaying {
        let song = Song {
            id: "42".into(), title: "Song".into(), artist: "Ada".into(), artist_id: None, artists: vec![],
            album: String::new(), album_id: Some("al-42".into()), cover: Some("https://music.example.org/rest/getCoverArt?u=user&t=secret".into()), duration: 120, track: 1, disc: 1, year: 2026,
            genre: None, starred: false, external: false, explicit: Explicit::Unknown, replay_gain: None, bpm: 0, rating: 0,
        };
        NowPlaying {
            playing: PLAYING.get(), song: Some(song), position_ms: 0, index: Some(0), shuffle: false,
            repeat: Repeat::Off, route: nori_plugin_sdk::types::Route::Speaker, output: String::new(),
        }
    }
}

pub mod subsonic {
    use super::*;
    pub fn call(method: &str, params: &[(String, String)]) -> Result<Vec<u8>, Error> {
        if method == "getAlbumInfo2" {
            assert!(SERVER_ART.get() || SHARING.get());
            assert_eq!(params, &[("id".into(), "al-42".into())]);
            if SWITCH_ON_SHARE.replace(false) { PROFILE.set("two"); }
            return Ok(json!({"subsonic-response":{"status":"ok","albumInfo":{"largeImageUrl":IMAGE.get()}}}).to_string().into_bytes());
        }
        assert_eq!(method, "createShare");
        assert_eq!(params[0].1, "42");
        SHARES.set(SHARES.get() + 1);
        if SWITCH_ON_SHARE.replace(false) { PROFILE.set("two"); }
        let url = format!("https://{}.example.org/share/song", PROFILE.get());
        Ok(json!({"subsonic-response":{"status":"ok","shares":{"share":[{"url":url}]}}}).to_string().into_bytes())
    }
}

pub mod http {
    use super::*;
    pub use nori_plugin_sdk::http::{Method, Request, Response};
    pub fn fetch(request: &Request) -> Result<Response, Error> {
        let image = request.url.replace("/share/song", "/share/img/cover");
        let body = format!(r#"<meta property="og:image" content="{image}">"#).into_bytes();
        Ok(Response { status: 200, headers: vec![], body })
    }
}

#[derive(Default)]
pub struct Pipe(RefCell<Vec<u8>>);

impl Pipe {
    pub fn connect(_: &str, _: u32) -> Result<Self, Error> {
        ALLOWED.get().then(Self::default).ok_or(Error { kind: ErrorKind::Refused, detail: String::new() })
    }
    pub fn read(&self, _: u32, _: u32) -> Result<Vec<u8>, Error> {
        if !ALLOWED.get() { return Ok(vec![]) }
        if self.0.borrow().is_empty() { return Err(Error { kind: ErrorKind::Timeout, detail: String::new() }) }
        Ok(self.0.take())
    }
    pub fn write(&self, frame: &[u8]) -> Result<(), Error> {
        if frame[0] == 4 { return Ok(()) } // PONG has no reply.
        let body: Json = serde_json::from_slice(&frame[8..]).unwrap();
        let reply = if frame[0] == 0 {
            json!({"evt":"READY"})
        } else {
            SENT.with_borrow_mut(|sent| sent.push(body["args"]["activity"].clone()));
            json!({"nonce":body["nonce"]})
        }.to_string();
        self.0.replace([&1u32.to_le_bytes()[..], &(reply.len() as u32).to_le_bytes(), reply.as_bytes()].concat());
        if frame[0] == 0 && CLOSE_ON_READY.get() {
            // READY, PING and CLOSE can all arrive together.
            self.0.borrow_mut().extend_from_slice(&[3, 0, 0, 0, 2, 0, 0, 0, b'{', b'}']);
            self.0.borrow_mut().extend_from_slice(&[2, 0, 0, 0, 2, 0, 0, 0, b'{', b'}']);
        }
        Ok(())
    }
}

#[test]
fn no_share_without_opt_in_and_discord_access() {
    let mut p = Presence::default();
    p.update();
    assert_eq!(SHARES.get(), 0);
    SENT.with_borrow(|sent| assert_eq!(sent[0]["assets"], Json::Null));
    SHARING.set(true);
    ALLOWED.set(false);
    p.update(); // closed pipe
    p.update(); // denied from the start
    assert_eq!(SHARES.get(), 0);
}

#[test]
fn links_and_artwork_follow_the_profile_and_sharing_switch() {
    SHARING.set(true);
    let mut p = Presence::default();
    p.update();
    p.update();
    assert_eq!(SHARES.get(), 1);
    PROFILE.set("two");
    p.update();
    assert_eq!(SHARES.get(), 2);
    SHARING.set(false);
    p.changed("auto_share".into(), Value::Switch(false));
    SENT.with_borrow(|sent| {
        assert_eq!(sent[2]["assets"]["large_url"], "https://two.example.org/share/song");
        assert_eq!(sent[2]["assets"]["large_image"], "https://two.example.org/share/img/cover?size=512");
        assert_eq!(sent[3]["assets"], Json::Null);
    });
}

#[test]
fn pause_clears_a_rate_limited_activity_without_a_timer_tick() {
    let mut p = Presence::default();
    for _ in 0..=RATE_MAX { p.update(); }
    assert!(p.pending);
    PLAYING.set(false);
    p.on(Event::PlaybackPaused);
    assert!(!p.pending);
    SENT.with_borrow(|sent| assert_eq!(sent.last(), Some(&Json::Null)));
}

#[test]
fn a_close_in_the_handshake_prevents_sharing() {
    SHARING.set(true);
    CLOSE_ON_READY.set(true);
    Presence::default().update();
    assert_eq!(SHARES.get(), 0);
}

#[test]
fn a_share_returned_after_a_profile_switch_is_discarded() {
    SHARING.set(true);
    SWITCH_ON_SHARE.set(true);
    let mut p = Presence::default();
    p.update();
    SENT.with_borrow(|sent| assert!(sent.iter().all(|a| a["assets"]["large_url"].is_null())));
    PROFILE.set("one");
    p.update();
    assert_eq!(SHARES.get(), 2);
    SENT.with_borrow(|sent| assert_eq!(sent.last().unwrap()["assets"]["large_url"], "https://one.example.org/share/song"));
}

#[test]
fn album_art_without_a_playable_share() {
    SERVER_ART.set(true);
    let mut p = Presence::default();
    p.update();
    SERVER_ART.set(false);
    p.changed("server_art".into(), Value::Switch(false));
    assert_eq!(SHARES.get(), 0);
    SENT.with_borrow(|sent| {
        assert_eq!(sent[0]["assets"], json!({"large_image":"https://music.example.org/base/share/img/a.b-c_d?size=1200"}));
        assert!(sent[1]["assets"].is_null());
    });
}

#[test]
fn subsonic_album_art_preserves_public_cdn_urls() {
    SERVER_ART.set(true);
    IMAGE.set("https://cdn.example.org/art/42.jpg?width=600&format=jpg");
    Presence::default().update();
    assert_eq!(SHARES.get(), 0);
    SENT.with_borrow(|sent| assert_eq!(sent[0]["assets"]["large_image"], IMAGE.get()));
}

#[test]
fn album_art_must_be_public() {
    SERVER_ART.set(true);
    for url in [
        "https://music.example.org/rest/getCoverArt?u=user&t=secret",
        "https://music.example.org/rest/getCoverArt?path=/share/img/token",
        "https://user:pass@music.example.org/share/img/token",
        "https://192.168.1.1/share/img/token",
        "http://music.example.org/share/img/token",
        "https://music.example.org/REST/get%43overArt.view",
        "https://music.example.org/art.jpg?%74=secret",
        "https://cdn.example.org/art.jpg?apiKey=secret",
        "https://music.local./art.jpg",
        "https://127.1/art.jpg",
    ] {
        IMAGE.set(url);
        Presence::default().update();
    }
    SENT.with_borrow(|sent| assert!(sent.iter().all(|a| a["assets"].is_null())));
}

#[test]
fn album_art_is_discarded_when_the_profile_changes_during_lookup() {
    SERVER_ART.set(true);
    SWITCH_ON_SHARE.set(true);
    Presence::default().update();
    SENT.with_borrow(|sent| assert!(sent.is_empty()));
}
