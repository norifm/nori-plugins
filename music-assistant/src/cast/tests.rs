use super::*;
use std::cell::RefCell;
use std::collections::VecDeque;

struct Server(RefCell<VecDeque<(&'static str, Value, Value)>>);

impl Server {
    fn new(responses: impl IntoIterator<Item = (&'static str, Value, Value)>) -> Self {
        Self(RefCell::new(responses.into_iter().collect()))
    }

    fn done(&self) {
        assert!(self.0.borrow().is_empty());
    }
}

impl Api for Server {
    fn command(&self, name: &str, args: Value) -> Result<Value, Error> {
        let (expected, request, response) = self.0.borrow_mut().pop_front().expect("unexpected request");
        assert_eq!((name, args), (expected, request));
        Ok(response)
    }

    fn base(&self) -> &str {
        "http://ma.local"
    }
}

fn player() -> Value {
    json!({"player_id":"desk","type":"player","name":"Desk","available":true,
        "supported_features":["volume_set"],"volume_level":50})
}

#[test]
fn discovery_omits_followers_and_private_or_unplayable_devices() {
    for (field, value) in [
        ("type", json!("protocol")),
        ("type", json!("display")),
        ("enabled", json!(false)),
        ("available", json!(false)),
        ("needs_setup", json!(true)),
        ("private", json!(true)),
        ("hide_in_ui", json!(true)),
        ("active_group", json!("home")),
        ("synced_to", json!("a")),
        ("player_id", json!("")),
    ] {
        let mut hidden = player();
        hidden[field] = value;
        assert!(Player::parse(&hidden).is_none());
    }
    let server = Server::new([(
        "players/all",
        json!({}),
        json!([
            player(), player(), {"type":"multi_channel","player_id":"pair","name":"Bedroom","available":true},
            {"type":"group","player_id":"living","available":true,"volume_level":80,"volume_control":"none"}
        ]),
    )]);
    let speakers = Player::discover(&server).unwrap();
    assert_eq!(speakers.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Bedroom", "Desk", "living"]);
    assert_eq!(speakers[2].volume, None);
    server.done();
}

#[test]
fn only_transport_commands_use_the_queue_id() {
    let queue = json!({"queue_id":"music"});
    let server = Server::new([
        ("player_queues/get_active_queue", json!({"player_id":"desk"}), queue.clone()),
        ("player_queues/play_media", json!({"queue_id":"music","option":"replace","media":["library://track/8"],"shuffle":false}), Value::Null),
        ("player_queues/get", queue.clone(), json!({"current_item":{"media_item":{"uri":"library://track/8"},"duration":185.5,"queue_item_id":"copy1"}})),
        ("player_queues/seek", json!({"queue_id":"music","position":14}), Value::Null),
        ("players/cmd/volume_set", json!({"player_id":"desk","volume_level":95}), Value::Null),
        ("player_queues/get", queue.clone(), json!({"current_item":{"queue_item_id":"copy1"}})),
        ("player_queues/stop", queue, Value::Null),
    ]);
    let player = Player::parse(&player()).unwrap().resolve(&server).unwrap();
    let mut remote = Remote { player, playing: false, track: None };
    remote.play(&server, 3, "library://track/8", 0, 14999).unwrap();
    let track = remote.track.as_ref().unwrap();
    assert_eq!((track.index, track.duration_ms), (3, 185500));
    remote.player.volume(&server, 95).unwrap();
    remote.player.volume(&server, 95).unwrap();
    remote.player.volume(&server, 200).unwrap();
    remote.stop(&server).unwrap();
    remote.stop(&server).unwrap();
    server.done();
}

#[test]
fn repeated_uri_does_not_authorize_stopping_a_replacement_queue() {
    let queue = json!({"queue_id":"desk"});
    let mut item = json!({"current_item":{"media_item":{"uri":"library://track/8"},"queue_item_id":"original"}});
    let track = Track::loaded(&item, 7, "library://track/8", 180).unwrap();
    item["current_item"]["queue_item_id"] = json!("replacement");
    let server = Server::new([("player_queues/get", queue, item)]);
    let player = Player::parse(&player()).unwrap();
    let mut remote = Remote { player, playing: true, track: Some(track) };
    remote.stop(&server).unwrap();
    server.done();
}

#[test]
fn a_mapped_library_item_must_still_identify_the_requested_track() {
    let queue = json!({"current_item":{"queue_item_id":"key","media_item":{
        "uri":"library://track/78","provider_mappings":[{"provider_instance":"source_1","item_id":"a/b"}]
    }}});
    let track = Track::loaded(&queue, 0, "source_1://track/a/b", 100).unwrap();
    assert_eq!(track.duration_ms, 100000);
    assert!(Track::loaded(&queue, 0, "source_2://track/a/b", 100).is_err());
    assert!(Track::loaded(&queue, 0, "source_1://track/a", 100).is_err());
    assert!(track.matches(&json!({"ended":true,"current_item":{"queue_item_id":"key"}})));
}

#[test]
fn selecting_an_idle_player_and_invalid_items_never_starts_playback() {
    let server = Server::new([("player_queues/get_active_queue", json!({"player_id":"desk"}), Value::Null)]);
    let player = Player::parse(&player()).unwrap().resolve(&server).unwrap();
    assert_eq!(player.queue, "desk");
    let mut remote = Remote { player, playing: false, track: None };
    for uri in ["ext-1", "https://track/8", "library://album/7", "library://track/", "://track/4"] {
        assert!(remote.play(&server, 0, uri, 12, 0).is_err());
    }
    remote.stop(&server).unwrap();
    server.done();
}

// Replace just the nori imports the playback state machine calls.
thread_local! {
    static REPORTED: RefCell<Vec<(bool, u64)>> = const { RefCell::new(Vec::new()) };
    static WAKE: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
    static ADVANCE: RefCell<Vec<Option<u32>>> = const { RefCell::new(Vec::new()) };
}

pub mod cast {
    pub use nori_plugin_sdk::cast::{end, offer, start, Kind, Target};

    pub fn report(playing: bool, ms: u64, _: Option<u8>) {
        super::REPORTED.with_borrow_mut(|v| v.push((playing, ms)));
    }
}

pub mod timers {
    pub use nori_plugin_sdk::timers::When;

    pub fn start(id: u32, ms: u32, repeat: bool, when: When) {
        assert_eq!(repeat, matches!(when, When::WhileVisible));
        super::WAKE.with_borrow_mut(|v| v.push((id, ms)));
    }

    pub fn stop(id: u32) {
        super::WAKE.with_borrow_mut(|v| v.retain(|(timer, _)| *timer != id));
    }
}

pub mod session {
    pub use nori_plugin_sdk::session::{current_profile, NowPlaying, Repeat};
    use nori_plugin_sdk::types::{Explicit, Route, Song};

    pub fn now() -> NowPlaying {
        let song = Song {
            id: "library://track/8".into(),
            title: "Test".into(),
            artist: String::new(),
            artist_id: None,
            artists: vec![],
            album: String::new(),
            album_id: None,
            cover: None,
            duration: 180,
            track: 1,
            disc: 1,
            year: 0,
            genre: None,
            starred: false,
            external: false,
            explicit: Explicit::Unknown,
            replay_gain: None,
            bpm: 0,
            rating: 0,
        };
        NowPlaying {
            playing: true,
            song: Some(song),
            position_ms: 0,
            index: Some(5),
            shuffle: true,
            repeat: Repeat::Off,
            route: Route::Cast,
            output: String::new(),
        }
    }

    pub fn queue_length() -> u32 {
        6
    }
    pub fn next() {
        super::ADVANCE.with_borrow_mut(|v| v.push(None));
    }
    pub fn play_at(index: u32) {
        super::ADVANCE.with_borrow_mut(|v| v.push(Some(index)));
    }
}

fn current() -> Value {
    json!({"current_item":{"media_item":{"uri":"library://track/8"},"queue_item_id":"copy"}})
}

fn active() -> Remote {
    let player = Player::parse(&player()).unwrap();
    let track = Track::loaded(&current(), 5, "library://track/8", 180).unwrap();
    Remote { player, playing: true, track: Some(track) }
}

#[test]
fn pause_suspends_both_timers_and_resume_continues_the_same_item_once() {
    let queue = json!({"queue_id":"desk"});
    let server = Server::new([
        ("player_queues/get", queue.clone(), current()),
        ("player_queues/pause", queue.clone(), Value::Null),
        ("player_queues/get", queue.clone(), current()),
        ("player_queues/play", queue, Value::Null),
    ]);
    let mut remote = active();
    let mut now = session::now();
    now.position_ms = 27000;
    now.playing = false;
    remote.follow(&server, &now, None).unwrap();
    assert!(WAKE.take().is_empty());
    assert_eq!(REPORTED.take(), [(false, 27000)]);
    now.playing = true;
    remote.follow(&server, &now, None).unwrap();
    remote.follow(&server, &now, None).unwrap();
    assert_eq!(WAKE.take(), [(VISIBLE, 15000), (END, 154500)]);
    assert_eq!(REPORTED.take(), [(true, 27000)]);
    server.done();
}

#[test]
fn a_remote_pause_and_a_natural_end_have_different_effects() {
    for ended in [false, true] {
        let mut status = current();
        status["state"] = json!("idle");
        status["ended"] = json!(ended);
        status["elapsed_time"] = json!(57.5);
        let server = Server::new([("player_queues/get", json!({"queue_id":"desk"}), status)]);
        let mut remote = active();
        remote.check(&server, true).unwrap();
        remote.check(&server, false).unwrap();
        assert_eq!(REPORTED.take(), [(false, if ended { 0 } else { 57500 })]);
        assert_eq!(ADVANCE.take(), if ended { vec![None] } else { vec![] });
        assert!(WAKE.take().is_empty());
        server.done();
    }
}

#[test]
fn resuming_or_seeking_cannot_control_a_replacement_playing_the_same_uri() {
    for seek in [None, Some(43000)] {
        let mut other = current();
        other["current_item"]["queue_item_id"] = json!("new copy");
        let server = Server::new([("player_queues/get", json!({"queue_id":"desk"}), other)]);
        let mut remote = active();
        remote.playing = false;
        assert!(remote.follow(&server, &session::now(), seek).is_err());
        remote.stop(&server).unwrap();
        server.done();
    }
}

#[test]
fn the_next_copy_of_the_same_track_starts_a_new_queue_item() {
    let queue = json!({"queue_id":"desk"});
    let mut second = current();
    second["current_item"]["queue_item_id"] = json!("next copy");
    let server = Server::new([
        ("player_queues/get", queue.clone(), current()),
        ("player_queues/play_media", json!({"queue_id":"desk","option":"replace","media":["library://track/8"],"shuffle":false}), Value::Null),
        ("player_queues/get", queue, second),
    ]);
    let mut remote = active();
    let mut now = session::now();
    now.index = Some(6);
    remote.follow(&server, &now, None).unwrap();
    remote.follow(&server, &now, None).unwrap();
    let track = remote.track.as_ref().unwrap();
    assert_eq!((track.index, track.queue_item_id.as_str()), (6, "next copy"));
    assert_eq!(REPORTED.take(), [(true, 0)]);
    server.done();
}

#[test]
fn a_slow_speaker_gets_one_extra_boundary_check_and_no_background_polling() {
    let mut status = current();
    status["state"] = json!("playing");
    status["elapsed_time"] = json!(178.0);
    let server = Server::new((0..2).map(|_| ("player_queues/get", json!({"queue_id":"desk"}), status.clone())));
    let mut remote = active();
    remote.check(&server, true).unwrap();
    assert_eq!(WAKE.take(), [(VISIBLE, 15000), (END, 3500)]);
    remote.check(&server, true).unwrap();
    assert!(WAKE.take().is_empty());
    assert!(ADVANCE.take().is_empty());
    server.done();
}

#[test]
fn at_the_boundary_idle_can_precede_the_servers_end_flag() {
    for ended in [true, false] {
        let mut idle = current();
        idle["state"] = json!("idle");
        idle["elapsed_time"] = json!(179.6);
        let mut settled = idle.clone();
        settled["ended"] = json!(ended);
        let server = Server::new([idle, settled].map(|q| ("player_queues/get", json!({"queue_id":"desk"}), q)));
        let mut remote = active();
        remote.check(&server, true).unwrap();
        assert_eq!(WAKE.take(), [(END, 5500)]);
        assert!(ADVANCE.take().is_empty());
        assert!(REPORTED.take().is_empty());
        remote.check(&server, true).unwrap();
        assert!(WAKE.take().is_empty());
        assert_eq!(ADVANCE.take(), if ended { vec![None] } else { vec![] });
        assert_eq!(REPORTED.take(), [(false, if ended { 0 } else { 179600 })]);
        server.done();
    }
}

#[test]
fn paused_seeks_keep_the_remote_item_and_only_apply_the_last_position_on_resume() {
    let queue = json!({"queue_id":"desk"});
    let server = Server::new([
        ("player_queues/get", queue.clone(), current()),
        ("player_queues/pause", queue.clone(), Value::Null),
        ("player_queues/get", queue, current()),
        ("player_queues/play_index", json!({"queue_id":"desk","index":"copy","seek_position":53}), Value::Null),
    ]);
    let mut remote = active();
    let mut now = session::now();
    now.playing = false;
    remote.follow(&server, &now, None).unwrap();
    for ms in [3000, 53357] {
        now.position_ms = ms;
        remote.follow(&server, &now, Some(ms)).unwrap();
    }
    assert!(WAKE.take().is_empty());
    assert_eq!(REPORTED.take(), [(false, 0), (false, 3000), (false, 53357)]);
    now.playing = true;
    remote.follow(&server, &now, None).unwrap();
    remote.follow(&server, &now, None).unwrap();
    assert_eq!(REPORTED.take(), [(true, 53357)]);
    server.done();
}

#[test]
fn queued_seek_cannot_restart_a_different_occurrence_or_override_a_newer_seek() {
    let mut remote = active();
    let mut now = session::now();
    now.index = Some(8);
    remote.follow(&Server::new([]), &now, Some(43000)).unwrap();
    let server = Server::new([("player_queues/get", json!({"queue_id":"desk"}), current())]);
    // The host position is back at zero by the time the queue lookup completes.
    remote.button(&server, "seek:43000").unwrap();
    assert!(REPORTED.take().is_empty());
    server.done();
}

#[test]
fn known_track_durations_need_fewer_visible_checks() {
    let mut remote = active();
    remote.report(0);
    assert_eq!(WAKE.take(), [(VISIBLE, 15000), (END, 181500)]);
    remote.track.as_mut().unwrap().duration_ms = 0;
    remote.report(0);
    assert_eq!(WAKE.take(), [(VISIBLE, 5000)]);
}

#[test]
fn a_seek_back_to_zero_reaches_the_current_track() {
    let queue = json!({"queue_id":"desk"});
    let server = Server::new([("player_queues/get", queue, current()), ("player_queues/seek", json!({"queue_id":"desk","position":0}), Value::Null)]);
    let mut remote = active();
    let mut now = session::now();
    now.position_ms = 31_000;
    remote.follow(&server, &now, Some(0)).unwrap();
    assert_eq!(REPORTED.take(), [(true, 0)]);
    server.done();
}

#[test]
fn another_controller_replacing_the_paused_item_cancels_the_deferred_seek() {
    let mut remote = active();
    remote.playing = false;
    let mut now = session::now();
    now.playing = false;
    remote.follow(&Server::new([]), &now, Some(24_000)).unwrap();
    let mut replacement = current();
    replacement["current_item"]["queue_item_id"] = json!("replacement");
    let server = Server::new([("player_queues/get", json!({"queue_id":"desk"}), replacement)]);
    now.playing = true;
    assert!(remote.follow(&server, &now, None).is_err());
    remote.stop(&server).unwrap();
    server.done();
}
