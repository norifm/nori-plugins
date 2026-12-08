//! Ratings: rate songs and albums on a Subsonic server from their menu, and show a song's rating in
//! its Details sheet.

use nori_plugin_sdk::slots::InfoLine;
use nori_plugin_sdk::types::{Item, Song};
use nori_plugin_sdk::{log, notices, subsonic, Category, Glyph, ItemKind, Manifest, MenuAction, Permission, Place, Slots};

/// What the plugin asks of nori, behind a trait so unit tests answer it.
trait Host {
    fn set_rating(&self, id: &str, rating: u8) -> Result<Vec<u8>, String>;
    fn fail_notice(&self);
    fn log(&self, line: &str);
}

#[derive(Default)]
struct Nori;

impl Host for Nori {
    fn set_rating(&self, id: &str, rating: u8) -> Result<Vec<u8>, String> {
        let params = vec![("id".to_string(), id.to_string()), ("rating".to_string(), rating.to_string())];
        subsonic::call("setRating", &params).map_err(|e| e.detail)
    }

    fn fail_notice(&self) {
        notices::show(notices::Tone::Problem, "failed", &[]);
    }

    fn log(&self, line: &str) {
        log::write(log::Level::Warn, line);
    }
}

/// Parses `"rate:<n>"` where `<n>` is `0..=5`.
fn parse_action(action: &str) -> Option<u8> {
    let n: u8 = action.strip_prefix("rate:")?.parse().ok()?;
    (n <= 5).then_some(n)
}

/// Whether a Subsonic JSON response reported `"status":"ok"`.
fn subsonic_ok(body: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(body) else { return false };
    let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    compact.contains("\"status\":\"ok\"")
}

/// Item id to send to `setRating`; None for external items or unsupported kinds.
fn ratable_id(item: &Item) -> Option<&str> {
    match item {
        Item::Song(s) if !s.external && !s.id.is_empty() => Some(&s.id),
        Item::Album(a) if !a.external && !a.id.is_empty() => Some(&a.id),
        _ => None,
    }
}

fn apply_menu(host: &dyn Host, action: &str, items: &[Item]) {
    let Some(rating) = parse_action(action) else { return };
    for id in items.iter().filter_map(ratable_id) {
        match host.set_rating(id, rating) {
            Ok(body) if subsonic_ok(&body) => {}
            Ok(body) => {
                host.log(&format!("setRating {id}={rating} refused: {}", String::from_utf8_lossy(&body)));
                host.fail_notice();
            }
            Err(e) => {
                host.log(&format!("setRating {id}={rating} failed: {e}"));
                host.fail_notice();
            }
        }
    }
}

fn info_for(song: &Song) -> Vec<InfoLine> {
    if (1..=5).contains(&song.rating) {
        vec![InfoLine { words: format!("{} / 5", song.rating), link: None }]
    } else {
        Vec::new()
    }
}

#[derive(Default)]
struct Ratings;

impl Slots for Ratings {
    fn menu(&mut self, action: String, items: Vec<Item>) {
        apply_menu(&Nori, &action, &items);
    }

    fn song_info(&mut self, song: Song) -> Vec<InfoLine> {
        info_for(&song)
    }
}

const MANIFEST: Manifest = Manifest {
    category: Category::Other,
    permissions: &[Permission::Subsonic],
    places: &[Place::SongInfo],
    menu: &[MenuAction::scale("rate", Glyph::Sparkle, &[ItemKind::Song, ItemKind::Album], 5)],
    ..Manifest::new("fm.nori.ratings")
};

nori_plugin_sdk::plugin!(Ratings, MANIFEST, slots);

#[cfg(test)]
mod tests {
    use super::*;
    use nori_plugin_sdk::types::{Album, Explicit};
    use std::cell::RefCell;

    struct FakeHost {
        answer: Result<Vec<u8>, String>,
        calls: RefCell<Vec<(String, u8)>>,
        notices: RefCell<u32>,
    }

    impl FakeHost {
        fn ok() -> Self {
            Self {
                answer: Ok(br#"{"subsonic-response":{"status":"ok","version":"1.16.1"}}"#.to_vec()),
                calls: Default::default(),
                notices: Default::default(),
            }
        }
    }

    impl Host for FakeHost {
        fn set_rating(&self, id: &str, rating: u8) -> Result<Vec<u8>, String> {
            self.calls.borrow_mut().push((id.to_string(), rating));
            self.answer.clone()
        }
        fn fail_notice(&self) {
            *self.notices.borrow_mut() += 1;
        }
        fn log(&self, _: &str) {}
    }

    fn song(id: &str, rating: u8, external: bool) -> Song {
        Song {
            id: id.into(),
            title: "One".into(),
            artist: "Ada".into(),
            artist_id: None,
            artists: Vec::new(),
            album: "First".into(),
            album_id: None,
            cover: None,
            duration: 120,
            track: 1,
            disc: 1,
            year: 2024,
            genre: None,
            starred: false,
            external,
            explicit: Explicit::Unknown,
            replay_gain: None,
            bpm: 0,
            rating,
        }
    }

    fn album(id: &str, external: bool) -> Album {
        Album {
            id: id.into(),
            name: "First".into(),
            artist: "Ada".into(),
            artist_id: None,
            cover: None,
            song_count: 8,
            duration: 900,
            year: 2024,
            released: None,
            kind: None,
            genre: None,
            starred: false,
            external,
        }
    }

    #[test]
    fn rates_and_clears_songs_and_albums() {
        let h = FakeHost::ok();
        apply_menu(&h, "rate:4", &[Item::Song(song("s1", 0, false))]);
        apply_menu(&h, "rate:0", &[Item::Album(album("a1", false))]);
        assert_eq!(*h.calls.borrow(), vec![("s1".into(), 4), ("a1".into(), 0)]);
        assert_eq!(*h.notices.borrow(), 0);
    }

    #[test]
    fn skips_external_and_invalid_actions() {
        let h = FakeHost::ok();
        apply_menu(&h, "rate:5", &[Item::Song(song("ext-1", 0, true)), Item::Album(album("ext-a", true))]);
        apply_menu(&h, "rate:6", &[Item::Song(song("s1", 0, false))]);
        apply_menu(&h, "other", &[Item::Song(song("s1", 0, false))]);
        assert!(h.calls.borrow().is_empty());
    }

    #[test]
    fn server_failure_notifies_the_listener() {
        let refused = FakeHost {
            answer: Ok(br#"{"subsonic-response":{"status":"failed","error":{"code":70}}}"#.to_vec()),
            calls: Default::default(),
            notices: Default::default(),
        };
        apply_menu(&refused, "rate:3", &[Item::Song(song("s1", 0, false))]);
        assert_eq!(*refused.notices.borrow(), 1);

        let err = FakeHost { answer: Err("offline".into()), calls: Default::default(), notices: Default::default() };
        apply_menu(&err, "rate:3", &[Item::Song(song("s1", 0, false))]);
        assert_eq!(*err.notices.borrow(), 1);
    }

    #[test]
    fn song_info_shows_rating_only_when_rated() {
        assert!(info_for(&song("s1", 0, false)).is_empty());
        let lines = info_for(&song("s1", 4, false));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].words, "4 / 5");
    }
}
