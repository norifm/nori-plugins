use std::collections::BTreeMap;
use std::sync::Mutex;

use nori_plugin_sdk::provider::AlbumSort;

use super::*;
use account::unix_now;

/// Answers each request with the next queued answer and keeps what was asked; with none left the
/// network is down. Its store is a map of its own.
#[derive(Default)]
struct Fake {
    answers: Mutex<Vec<yt::Response>>,
    country: Option<u32>,
    selected: Option<String>,
    offered: Mutex<Vec<(String, String)>>,
    player: Mutex<Option<Vec<u8>>>,
    asked: Mutex<Vec<yt::Request>>,
    store: Mutex<BTreeMap<String, Vec<u8>>>,
    /// Each playlist part shown: its songs, and how many requests were asked by then.
    shown: Mutex<Vec<(Vec<String>, usize)>>,
}

impl Host for Fake {
    fn home_filter(&self) -> Option<String> {
        self.selected.clone()
    }

    fn offer_filters(&self, filters: &[(String, String)]) {
        *self.offered.lock().unwrap() = filters.to_vec();
    }

    fn home_country(&self) -> Option<u32> {
        self.country
    }

    fn cached_player(&self) -> Option<Vec<u8>> {
        self.player.lock().unwrap().clone()
    }

    fn cache_player(&self, value: Option<&[u8]>) {
        *self.player.lock().unwrap() = value.map(<[u8]>::to_vec);
    }

    fn fetch(&self, request: yt::Request) -> Result<yt::Response, Error> {
        // The visitor's session a client opens before its first search, given apart from what a test counts.
        if request.url.ends_with("/sw.js_data") {
            return Ok(yt::Response { status: 200, ..Default::default() });
        }
        self.asked.lock().unwrap().push(request);
        self.answers.lock().unwrap().pop().ok_or_else(|| Error { kind: ErrorKind::Network, detail: "down".into() })
    }

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.store.lock().unwrap().get(key).cloned()
    }

    fn set(&self, key: &str, value: &[u8]) {
        self.store.lock().unwrap().insert(key.into(), value.to_vec());
    }

    fn remove(&self, key: &str) {
        self.store.lock().unwrap().remove(key);
    }

    fn log(&self, _: &str) {}

    fn show_search(&self, _: &Found) {
        panic!("a synchronous search finishes before suggestions")
    }

    fn show_artist(&self, _: ArtistPage) {
        panic!("answered at once, an artist's page comes whole")
    }

    fn show_playlist(&self, page: &PlaylistPage) {
        self.shown.lock().unwrap().push((page.songs.iter().map(|s| s.id.clone()).collect(), self.asked.lock().unwrap().len()));
    }
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/{name}.json", yt::FIXTURES)).unwrap()
}

/// An answer of `status` with fixture `body` (or `{}`) and `set_cookies`.
fn answer(status: u16, body: &str, set_cookies: &[&str]) -> yt::Response {
    let body = if body.is_empty() { "{}".to_string() } else { fixture(body) };
    yt::Response { status, body: body.into_bytes(), set_cookies: set_cookies.iter().map(|c| c.to_string()).collect() }
}

fn profile(id: &str) -> Profile {
    Profile { id: id.into(), name: String::new(), address: String::new(), user: String::new(), password: String::new(), api_key: String::new() }
}

/// Profile "yt" opened over `store`, answering `answers`.
fn opened(store: BTreeMap<String, Vec<u8>>, answers: Vec<yt::Response>) -> YouTube<Fake> {
    let host = Fake { answers: Mutex::new(answers.into_iter().rev().collect()), store: Mutex::new(store), ..Default::default() };
    let mut yt = YouTube { host, open: Open::default() };
    yt.open(profile("yt"));
    yt
}

fn youtube(answers: Vec<yt::Response>) -> YouTube<Fake> {
    opened(BTreeMap::new(), answers)
}

const SESSION: &str = "SAPISID=sapi; __Secure-3PAPISID=sapi3; __Secure-1PSIDTS=ts1; SID=sid";

/// A store holding profile "yt"'s session of `cookies`, last rotated `ago` seconds before now.
fn session(cookies: &str, ago: u64, ended: bool) -> BTreeMap<String, Vec<u8>> {
    let kept = Kept { cookies: cookies.into(), rotated_at: unix_now() - ago, ended, quiet: false, account: None };
    BTreeMap::from([("yt/session".to_string(), serde_json::to_vec(&kept).unwrap())])
}

/// Profile "yt" signed in with [`SESSION`], last rotated `ago` seconds before now.
fn signed_in(ago: u64, answers: Vec<yt::Response>) -> YouTube<Fake> {
    opened(session(SESSION, ago, false), answers)
}

/// Profile "yt" with a [`SESSION`] YouTube ended.
fn ended(answers: Vec<yt::Response>) -> YouTube<Fake> {
    opened(session(SESSION, 0, true), answers)
}

/// Profile "yt"'s session as the store holds it.
fn stored(yt: &YouTube<Fake>) -> Option<Kept> {
    account::stored(&yt.host, "yt")
}

fn urls(yt: &YouTube<Fake>) -> Vec<String> {
    yt.host.asked.lock().unwrap().iter().map(|r| r.url.split('?').next().unwrap_or_default().to_string()).collect()
}

fn asked(yt: &YouTube<Fake>) -> usize {
    yt.host.asked.lock().unwrap().len()
}

fn header(yt: &YouTube<Fake>, request: usize, name: &str) -> Option<String> {
    yt.host.asked.lock().unwrap()[request].header(name).map(String::from)
}

/// Asserts `a` and `b` alike: the WIT's records have no `PartialEq`.
fn same(a: impl std::fmt::Debug, b: impl std::fmt::Debug) {
    assert_eq!(format!("{a:?}"), format!("{b:?}"));
}

fn rotated_ago(k: &Kept) -> u64 {
    unix_now().saturating_sub(k.rotated_at)
}

const ROTATE: &str = "https://accounts.youtube.com/RotateCookies";
const BROWSE: &str = "https://music.youtube.com/youtubei/v1/browse";
/// youtube.com's own browse, which the library's playlist list also asks.
const WEB_BROWSE: &str = "https://www.youtube.com/youtubei/v1/browse";
/// youtube.com's library with no playlist of its own to add.
fn nothing_added() -> yt::Response {
    answer(200, "", &[])
}
const ACCOUNT_MENU: &str = "https://music.youtube.com/youtubei/v1/account/account_menu";

#[test]
fn a_shelf_of_only_videos_is_left_out() {
    let song = |id: &str, video: bool| yt::Item::Song(yt::Song { video_id: id.into(), video, ..Default::default() });
    let videos = yt::Shelf { title: "Music videos for you".into(), items: vec![song("a", true), song("b", true)] };
    assert!(shelf(videos).is_none());
    let mixed = yt::Shelf { title: "Trending".into(), items: vec![song("a", true), song("b", false)] };
    assert_eq!(shelf(mixed).map(|f| f.songs.len()), Some(2), "a shelf of songs keeps its videos");
}

#[test]
fn a_live_video_is_left_out() {
    let live = yt::Shelf { title: "Live".into(), items: vec![yt::Item::Song(yt::Song { video_id: "l".into(), live: true, ..Default::default() }), yt::Item::Song(yt::Song { video_id: "s".into(), ..Default::default() })] };
    assert_eq!(shelf(live).unwrap().songs.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["yt-s"]);
}

#[test]
fn radio_reads_youtubes_watch_queue() {
    let mut yt = youtube(vec![answer(200, "radio", &[])]);
    let Page::Songs(songs) = yt.read(Request::SimilarSongs(("yt-dQw4w9WgXcQ".into(), 2))).unwrap() else { panic!() };
    assert_eq!(songs.iter().map(|s| (s.id.as_str(), s.title.as_str(), s.duration)).collect::<Vec<_>>(), [
        ("yt-dQw4w9WgXcQ", "Never Gonna Give You Up", 212),
        ("yt-djV11Xbc914", "Take On Me", 212),
    ]);
    assert!(yt.host.asked.lock().unwrap()[0].url.contains("/next?"));
    let Page::OneSong(Some(seed)) = yt.read(Request::Song(songs[0].id.clone())).unwrap() else { panic!() };
    assert_eq!(seed.id, songs[0].id);
    assert_eq!(asked(&yt), 1);
    let Page::OneSong(Some(next)) = yt.read(Request::Song(songs[1].id.clone())).unwrap() else { panic!() };
    assert_eq!(next.id, songs[1].id);
    assert_eq!(asked(&yt), 1);
    assert!(yt.read(Request::Song("yt-missing".into())).is_err());
}

#[test]
fn a_song_does_not_load_a_radio_station() {
    let mut yt = youtube(vec![answer(200, "queue", &[])]);
    let Page::OneSong(Some(s)) = yt.read(Request::Song("yt-hHZ4ej144rc".into())).unwrap() else { panic!() };
    assert_eq!(s.id, "yt-hHZ4ej144rc");
    assert!(s.duration > 0);
    let Page::OneSong(Some(again)) = yt.read(Request::Song(s.id.clone())).unwrap() else { panic!() };
    same(&again, &s);
    assert_eq!(asked(&yt), 1);
    assert!(yt.host.asked.lock().unwrap()[0].url.contains("/music/get_queue?"));
}

#[test]
fn a_song_absent_from_the_queue_uses_radio() {
    let mut yt = youtube(vec![answer(200, "queue", &[]), answer(200, "radio", &[])]);
    let Page::OneSong(Some(s)) = yt.read(Request::Song("yt-djV11Xbc914".into())).unwrap() else { panic!() };
    assert_eq!((s.id.as_str(), s.title.as_str(), s.duration), ("yt-djV11Xbc914", "Take On Me", 212));
    assert_eq!(asked(&yt), 2);
}

#[test]
fn ids() {
    assert_eq!(id("dQw4w9WgXcQ"), "yt-dQw4w9WgXcQ");
    assert_eq!(raw_id("yt-MPREb_x"), Some("MPREb_x"));
    assert_eq!(raw_id("ext-deezer-1"), None);
    assert_eq!(raw_id("yt-"), None);
}

/// YouTube's records become nori's under `yt-` ids, with the counts and lengths nori derives.
#[test]
fn records_are_noris_under_yt_ids() {
    let s = song(yt::Song { video_id: "v".into(), title: "T".into(), artist: "A & B".into(), artists: vec![yt::ArtistLink { id: "UCa".into(), name: "A".into() }, yt::ArtistLink { id: "UCb".into(), name: "B".into() }], album: Some(yt::AlbumLink { id: "MPREb_x".into(), name: "X".into() }), duration: 10, ..Default::default() }).unwrap();
    assert_eq!((s.id.as_str(), s.artist_id.as_deref(), s.album_id.as_deref(), s.album.as_str()), ("yt-v", Some("yt-UCa"), Some("yt-MPREb_x"), "X"));
    assert_eq!(s.artists.iter().map(|a| a.id.as_deref()).collect::<Vec<_>>(), [Some("yt-UCa"), Some("yt-UCb")]);
    let a = album(yt::Album { id: "MPREb_x".into(), title: "X".into(), artist: "A".into(), artists: vec![yt::ArtistLink { id: "UCa".into(), name: "A".into() }], year: 2013, release_type: Some("Album".into()), thumbnail: None });
    assert_eq!((a.id.as_str(), a.artist_id.as_deref(), a.year, a.kind), ("yt-MPREb_x", Some("yt-UCa"), 2013, Some(ReleaseKind::Album)));
    let kind = |release_type: Option<&str>| album(yt::Album { release_type: release_type.map(String::from), ..Default::default() }).kind;
    assert_eq!([kind(Some("Single")), kind(Some("EP")), kind(None), kind(Some("Audiobook"))], [Some(ReleaseKind::Single), Some(ReleaseKind::Ep), None, None]);
    let d = playlist_page(yt::PlaylistPage { playlist: yt::Playlist { id: "VLp".into(), ..Default::default() }, songs: vec![yt::Song { video_id: "v".into(), duration: 7, ..Default::default() }], saved: None });
    assert_eq!((d.playlist.id.as_str(), d.playlist.song_count, d.playlist.duration), ("yt-VLp", Some(1), 7));
}

#[test]
fn home_choices_use_the_providers_params_only_on_the_first_page() {
    use serde_json::{json, Value};
    let mut first: Value = serde_json::from_str(&fixture("home")).unwrap();
    let chip = |name, id, params| json!({"chipCloudChipRenderer": {
        "text": {"runs": [{"text": name}]},
        "navigationEndpoint": {"browseEndpoint": {"browseId": id, "params": params}}
    }});
    first["contents"]["singleColumnBrowseResultsRenderer"]["tabs"][0]["tabRenderer"]["content"]["sectionListRenderer"]["header"] =
        json!({"chipCloudRenderer": {"chips": [
            chip("Lo-fi", "FEmusic_home", "x%2By"), chip("Podcasts", "FEmusic_home", "p"),
            chip("Other", "not-home", "z"), chip("Empty", "FEmusic_home", "")
        ]}});
    let mut page = answer(200, "home", &[]);
    page.body = first.to_string().into_bytes();
    let mut yt = youtube(vec![page, answer(200, "home_more", &[]), answer(200, "queue", &[]),
        answer(200, "home", &[]), answer(200, "home_more", &[]), answer(200, "queue", &[])]);
    yt.read(Request::HomeFeed).unwrap();
    assert_eq!(*yt.host.offered.lock().unwrap(), [("x%2By".into(), "Lo-fi".into())]);
    yt.host.selected = Some("x%2By".into());
    yt.read(Request::HomeFeed).unwrap();
    let requests = yt.host.asked.lock().unwrap();
    let bodies: Vec<Value> = requests.iter().filter(|r| r.url.contains("/browse")).map(|r| serde_json::from_str(r.body.as_ref().unwrap()).unwrap()).collect();
    assert_eq!(bodies[2]["params"], "x%2By");
    assert!(bodies[0].get("params").is_none() && bodies[3].get("params").is_none());
    assert_eq!(bodies[3]["continuation"], "FIXTURE_CONTINUATION");
}

#[test]
fn the_country_follows_every_home_page_and_changes_without_reopening() {
    let pages = || [answer(200, "home", &[]), answer(200, "home_more", &[]), answer(200, "queue", &[])];
    let mut yt = signed_in(30, (0..4).flat_map(|_| pages()).collect());
    let japan = COUNTRIES.iter().position(|&s| s == "JP").unwrap() as u32;
    for (choice, expected) in [(None, None), (Some(japan), Some("JP")), (Some(0), None), (Some(u32::MAX), None)] {
        yt.host.country = choice;
        yt.read(Request::HomeFeed).unwrap();
        let asked = std::mem::take(&mut *yt.host.asked.lock().unwrap());
        assert_eq!(asked.iter().filter(|r| r.url.contains("/browse")).count(), 2);
        for r in asked {
            let body: serde_json::Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
            assert_eq!(body["context"]["client"].get("gl"), expected.filter(|_| r.url.contains("/browse")).map(serde_json::Value::from).as_ref());
        }
    }
}

/// The visitor id YouTube gave one session goes with the next session's first request, so Home is
/// the same visitor's feed.
#[test]
fn the_visitor_id_is_kept_between_sessions() {
    let mut first = youtube(vec![answer(200, "home", &[]), answer(200, "home_more", &[])]);
    first.read(Request::HomeFeed).unwrap();
    assert_eq!(header(&first, 0, "X-Goog-Visitor-Id"), None);
    let mut again = opened(first.host.store.into_inner().unwrap(), vec![answer(200, "home", &[]), answer(200, "home_more", &[])]);
    again.read(Request::HomeFeed).unwrap();
    assert_eq!(header(&again, 0, "X-Goog-Visitor-Id").as_deref(), Some("CgtGSVhUVVJFX0lEKAA%3D"));
}

/// Each profile has its own account: another profile's requests never carry its cookies.
#[test]
fn another_profile_never_uses_its_cookies() {
    let mut yt = signed_in(30, vec![answer(200, "search_all", &[]), answer(200, "search_songs", &[]), answer(200, "search_albums", &[]), answer(200, "search_artists", &[])]);
    yt.open(profile("other"));
    let Page::Found(v) = yt.read(Request::Search(("daft punk".into(), 1, 0, 0))).unwrap() else { panic!() };
    assert!(!v.songs.is_empty());
    assert!(yt.host.asked.lock().unwrap().iter().all(|r| r.header("Cookie").is_none()));
    assert_eq!(yt.account_state(), AccountState::SignedOut);
    assert_eq!(stored(&yt).unwrap().cookies, SESSION, "the first profile's stays");
}

#[test]
fn a_song_search_takes_one_request() {
    let mut yt = youtube(vec![answer(200, "search_songs", &[]), answer(200, "queue", &[])]);
    let Page::Found(v) = yt.read(Request::Search(("daft punk da funk".into(), 2, 0, 0))).unwrap() else { panic!() };
    assert_eq!(v.songs[0].title, "Da Funk");
    assert_eq!(yt.host.asked.lock().unwrap().iter().filter(|r| r.url.contains("/search?")).count(), 1);
}

/// A search keeps at most as many songs, albums and artists as asked, and its playlists under `yt-` ids.
#[test]
fn a_search_is_cut_to_the_counts_asked() {
    let mut yt = youtube(vec![answer(200, "search_all", &[]), answer(200, "search_songs", &[]), answer(200, "search_albums", &[]), answer(200, "search_artists", &[])]);
    let Page::Found(v) = yt.read(Request::Search(("daft punk".into(), 2, 10, 1))).unwrap() else { panic!() };
    assert_eq!(v.songs.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(), ["Fragments of Time (feat. Todd Edwards)", "Aerodynamic"]);
    assert_eq!(v.albums.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["Random Access Memories"]);
    assert_eq!(v.artists.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["yt-UCRr1xG_2WIDs18a6cIiCxeA"]);
    assert_eq!(v.playlists.iter().map(|p| (p.id.as_str(), p.comment.as_deref())).collect::<Vec<_>>(), [("yt-VLPLqP3lYoQXDt7bqs9876k5BLSeTihDiyCu", Some("TimeStats • 223 views"))]);
}

#[test]
fn returning_to_a_search_uses_its_results_for_the_open_profile() {
    let mut yt = youtube(vec![answer(200, "search_all", &[]), answer(200, "search_songs", &[]), answer(200, "search_albums", &[]), answer(200, "search_artists", &[]), answer(200, "queue", &[])]);
    let search = || Request::Search((" DAFT  punk ".into(), 1, 0, 0));
    let Page::Found(first) = yt.read(Request::Search(("daft punk".into(), 10, 1, 1))).unwrap() else { panic!() };
    let count = asked(&yt);
    let track = first.songs.iter().find(|s| s.title == "Robot Rock (Edit)").unwrap();
    let Page::OneSong(Some(selected)) = yt.read(Request::Song(track.id.clone())).unwrap() else { panic!() };
    same(&selected, track);
    let recent = &yt.open.recent;
    let at = recent.searches[0].at;
    assert!(recent.song(raw(&track.id).unwrap(), at + RECENT).is_none());
    assert!(recent.song(raw(&first.songs[0].id).unwrap(), at).is_none(), "look up the missing album");
    let Page::Found(last) = yt.read(search()).unwrap() else { panic!() };
    assert_eq!(last.songs.len(), 1);
    assert_eq!(last.songs[0].id, first.songs[0].id);
    assert!(last.albums.is_empty() && last.artists.is_empty());
    assert_eq!(asked(&yt), count);
    yt.open(profile("other"));
    assert!(yt.read(search()).is_err());
    assert!(asked(&yt) > count);
}

#[test]
fn a_song_search_does_not_replace_a_full_search() {
    let mut yt = youtube(vec![answer(200, "search_all", &[]), answer(200, "search_songs", &[]), answer(200, "search_artists", &[]), answer(200, "queue", &[])]);
    yt.read(Request::Search(("q".into(), 1, 0, 0))).unwrap();
    assert!(yt.read(Request::Search(("q".into(), 1, 1, 1))).is_err());
}

#[test]
fn old_queries_and_other_channels_are_fetched_again() {
    let mut yt = signed_in(30, vec![answer(200, "accounts_list", &[]), answer(200, "search_all", &[]), answer(200, "search_songs", &[]), answer(200, "search_artists", &[]), answer(200, "queue", &[])]);
    listed(&mut yt);
    let search = || Request::Search(("q".into(), 1, 0, 0));
    yt.read(search()).unwrap();
    let at = yt.open.recent.searches[0].at;
    assert!(yt.open.recent.search("q", true, at + RECENT).is_none());
    yt.choose_identity(1).unwrap();
    assert!(yt.read(search()).is_err());
}

/// An album's page counts its songs and their length; an id that is not YouTube's asks nothing.
#[test]
fn an_album_page_counts_its_songs() {
    let mut yt = youtube(vec![answer(200, "album", &[])]);
    let Page::Album(v) = yt.read(Request::Album("yt-MPREb_K8qWMWVqXGi".into())).unwrap() else { panic!() };
    assert_eq!((v.album.name.as_str(), v.songs.len(), v.album.song_count, v.album.duration), ("Random Access Memories", 3, 3, 276 + 323 + 545));
    assert!(matches!(yt.read(Request::Album("al-1".into())), Err(Error { kind: ErrorKind::Parse, .. })));
    assert_eq!(asked(&yt), 1);
}

#[test]
fn an_album_answers_song_lookups_until_the_profile_changes() {
    let mut yt = youtube(vec![answer(200, "album", &[])]);
    let Page::Album(page) = yt.read(Request::Album("yt-MPREb_K8qWMWVqXGi".into())).unwrap() else { panic!() };
    let track = &page.songs[0];
    let request = || Request::Song(track.id.clone());
    let Page::OneSong(Some(found)) = yt.read(request()).unwrap() else { panic!() };
    same(&found, track);
    assert_eq!(asked(&yt), 1);
    let at = yt.open.recent.tracks.back().unwrap().0;
    assert!(yt.open.recent.song(raw(&track.id).unwrap(), at + RECENT).is_none());
    yt.open(profile("other"));
    assert!(yt.read(request()).is_err());
    assert_eq!(asked(&yt), 2);
}

#[test]
fn edits_and_channel_changes_forget_recent_tracks() {
    let mut yt = signed_in(30, vec![answer(200, "accounts_list", &[]), answer(200, "album", &[]), answer(200, "", &[]), answer(200, "album", &[])]);
    listed(&mut yt);
    let album = || Request::Album("yt-MPREb_K8qWMWVqXGi".into());
    let Page::Album(page) = yt.read(album()).unwrap() else { panic!() };
    let id = &page.songs[0].id;
    let known = |yt: &YouTube<Fake>| yt.open.recent.song(raw(id).unwrap(), Instant::now()).is_some();
    assert!(known(&yt));
    yt.write(Change::Star((StarKind::Song, id.clone(), true))).unwrap();
    assert!(!known(&yt));
    yt.read(album()).unwrap();
    assert!(known(&yt));
    yt.choose_identity(1).unwrap();
    assert!(!known(&yt));
}

/// The artist page's about part: its biography, its picture at 800 px and similar artists.
#[test]
fn an_artists_about_comes_from_its_page() {
    let mut yt = youtube(vec![answer(200, "artist", &[])]);
    let Page::About(v) = yt.read(Request::ArtistAbout("yt-UCRr1xG_2WIDs18a6cIiCxeA".into())).unwrap() else { panic!() };
    assert!(v.biography.as_deref().is_some_and(|b| b.starts_with("Daft Punk were")));
    assert!(v.image_url.as_deref().is_some_and(|u| u.ends_with("=w{size}-h{size}-p-l90-rj")), "sized by nori");
    assert!(v.similar.len() == 3 && v.similar.iter().all(|a| a.id.starts_with("yt-UC")));
}

/// nori reads an artist's page and then its about part: one browse answers both, either way round;
/// another artist, or the same one read again, asks again.
#[test]
fn one_browse_answers_an_artists_page_and_its_about() {
    const ID: &str = "yt-UCRr1xG_2WIDs18a6cIiCxeA";
    let mut yt = youtube((0..40).map(|_| answer(200, "artist", &[])).collect());
    assert!(matches!(yt.read(Request::Artist(ID.into())), Ok(Page::Artist(_))));
    let one = asked(&yt);
    assert!(matches!(yt.read(Request::ArtistAbout(ID.into())), Ok(Page::About(a)) if a.biography.is_some()));
    assert_eq!(asked(&yt), one, "the page's browse answers its about");
    assert!(matches!(yt.read(Request::ArtistAbout(ID.into())), Ok(Page::About(_))));
    assert!(matches!(yt.read(Request::Artist(ID.into())), Ok(Page::Artist(_))));
    assert_eq!(asked(&yt), 2 * one, "about first, then the page");
    assert!(matches!(yt.read(Request::Artist(ID.into())), Ok(Page::Artist(_))));
    assert_eq!(asked(&yt), 3 * one, "read again: asked again");
    assert!(matches!(yt.read(Request::ArtistAbout("yt-UCother".into())), Ok(Page::About(_))));
    // An alias can have a different number of release shelves. Count the
    // requested overview itself, independently of those lookups.
    let requests = yt.host.asked.lock().unwrap();
    let overviews = requests[3 * one..].iter().filter(|r| {
        let body: serde_json::Value = serde_json::from_str(r.body.as_deref().unwrap()).unwrap();
        body["browseId"] == "UCother"
    });
    assert_eq!(overviews.count(), 1, "another artist's about");
}

/// The Singles & EPs shelf's cards say what each is; the Albums shelf's say only the year.
#[test]
fn an_artists_singles_say_they_are_singles() {
    let mut yt = youtube(vec![answer(200, "artist", &[])]);
    let Page::Artist(v) = yt.read(Request::Artist("yt-UCRr1xG_2WIDs18a6cIiCxeA".into())).unwrap() else { panic!() };
    let kinds: Vec<(&str, Option<ReleaseKind>)> = v.albums.iter().map(|a| (a.name.as_str(), a.kind)).collect();
    assert_eq!(&kinds[2..4], [("TRON: Legacy", None), ("GLBTM (Studio Outtakes)", Some(ReleaseKind::Single))]);
}

/// Signed out, the account's reads are empty pages and writes fail, with no request.
#[test]
fn signed_out_the_account_has_nothing() {
    let mut yt = youtube(vec![]);
    for r in [Request::Playlists, Request::Albums((AlbumSort::Newest, 60, 0)), Request::Artists, Request::Songs((50, 0)), Request::Starred] {
        assert!(matches!(yt.read(r), Ok(Page::None)));
    }
    assert!(matches!(yt.write(Change::Star((StarKind::Song, "yt-x".into(), true))), Err(Error { kind: ErrorKind::Unsupported, .. })));
    assert!(yt.write(Change::Scrobble(("yt-x".into(), true, None))).is_err());
    assert_eq!(asked(&yt), 0);
}

/// A stream is asked once and kept, whatever the bitrate asked; refused, it is asked again.
#[test]
fn a_stream_is_resolved_once_until_refused() {
    let mut yt = youtube(vec![answer(200, "player", &[]), answer(200, "player", &[])]);
    let first = yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Playback).unwrap();
    assert!(first.url.contains("itag=251") && first.url.contains("googlevideo.com"), "{}", first.url);
    assert_eq!(yt.source("yt-dQw4w9WgXcQ".into(), Some(128), StreamUse::Playback).unwrap().url, first.url);
    assert_eq!((first.length, first.part), (Some(3_433_755), Some(yt::PART)), "played in parts of its length");
    let whole = yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Download(0)).unwrap();
    assert_eq!(whole.url, format!("{}&range=0-3433754", first.url), "a download asks it whole");
    let rest = yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Download(1000)).unwrap();
    assert_eq!(rest.url, format!("{}&range=1000-3433754", first.url), "a resumed one, the rest");
    assert_eq!(asked(&yt), 1);
    yt.refused("yt-dQw4w9WgXcQ".into());
    assert!(yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Playback).is_ok());
    assert_eq!(asked(&yt), 2);
    assert!(yt.source("yt-gone".into(), None, StreamUse::Playback).is_err(), "a failed request fails the source");
}

/// The player fixture's answer, its streams flagged `fexp` and its visitor `visitor`.
fn player_with(fexp: &str, visitor: &str) -> yt::Response {
    let mut v: serde_json::Value = serde_json::from_str(&fixture("player")).unwrap();
    for f in v["streamingData"]["adaptiveFormats"].as_array_mut().unwrap() {
        let url = format!("{}&fexp={fexp}", f["url"].as_str().unwrap());
        f["url"] = url.into();
    }
    v["responseContext"] = serde_json::json!({ "visitorData": visitor });
    response(v.to_string())
}

/// YouTube serves some visitors only the first megabyte of a stream, then 403 (`fexp` 52227522): such a
/// stream is asked again at once as a new visitor, whose id is kept in place of the old.
#[test]
fn a_stream_served_only_in_part_is_asked_again_as_a_new_visitor() {
    let store = BTreeMap::from([("yt/visitor".to_string(), b"OLD".to_vec())]);
    let mut yt = opened(store, vec![player_with("51565116%2C52227522", "OLD"), player_with("51565116", "NEW")]);
    let src = yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Playback).unwrap();
    assert!(src.url.ends_with("fexp=51565116"), "{}", src.url);
    assert_eq!(asked(&yt), 2);
    assert_eq!(header(&yt, 0, "X-Goog-Visitor-Id").as_deref(), Some("OLD"));
    assert!(header(&yt, 1, "X-Goog-Visitor-Id").is_none(), "asked as a new visitor");
    assert_eq!(yt.host.get("yt/visitor").as_deref(), Some(&b"NEW"[..]));
    // A stream YouTube serves whole keeps its visitor.
    let mut yt = opened(BTreeMap::from([("yt/visitor".to_string(), b"OLD".to_vec())]), vec![player_with("51565116%2C52338435", "OLD")]);
    yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Playback).unwrap();
    assert_eq!((asked(&yt), yt.host.get("yt/visitor")), (1, Some(b"OLD".to_vec())));
}

/// A stream refused under a mark not known yet is asked again as a new visitor.
#[test]
fn a_refused_stream_is_asked_again_as_a_new_visitor() {
    let store = BTreeMap::from([("yt/visitor".to_string(), b"OLD".to_vec())]);
    let mut yt = opened(store, vec![player_with("1", "OLD"), player_with("1", "NEW")]);
    yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Playback).unwrap();
    yt.refused("yt-dQw4w9WgXcQ".into());
    yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Playback).unwrap();
    assert!(header(&yt, 1, "X-Goog-Visitor-Id").is_none());
    assert_eq!(yt.host.get("yt/visitor").as_deref(), Some(&b"NEW"[..]));
}

fn response(body: impl Into<Vec<u8>>) -> yt::Response {
    yt::Response { status: 200, body: body.into(), ..Default::default() }
}

fn premium() -> yt::Response {
    response(serde_json::json!({
        "playabilityStatus":{"status":"OK"},
        "playbackTracking":{"videostatsPlaybackUrl":{"baseUrl":"https://s.youtube.com/api/stats/playback?docid=x"}},
        "streamingData":{"expiresInSeconds":"2000", "adaptiveFormats":[
            {"itag":141,"url":"https://r.googlevideo.com/a?itag=141","mimeType":"audio/mp4","contentLength":"900"},
            {"itag":774,"url":"https://r.googlevideo.com/a?itag=774","mimeType":"audio/webm","contentLength":"1000"}
        ]}
    }).to_string())
}

#[test]
fn premium_reuses_the_stream_for_parts_downloads_and_history() {
    let mut yt = signed_in(0, vec![answer(200, "accounts_list", &[]), premium(), answer(204, "", &[])]);
    yt.identities().unwrap();
    let src = yt.source("yt-x".into(), None, StreamUse::Playback).unwrap();
    assert!(src.url.ends_with("itag=774"));
    assert_eq!((src.length, src.part), (Some(1000), Some(yt::PART)));
    assert_eq!(yt.source("yt-x".into(), None, StreamUse::Playback).unwrap().url, src.url);
    assert_eq!(yt.source("yt-x".into(), None, StreamUse::Download(30)).unwrap().url, format!("{}&range=30-999", src.url));
    assert_eq!(asked(&yt), 2);
    yt.write(Change::Scrobble(("yt-x".into(), true, None))).unwrap();
    assert_eq!(urls(&yt)[1..], ["https://music.youtube.com/youtubei/v1/player", "https://s.youtube.com/api/stats/playback"]);
}

#[test]
fn premium_refusal_uses_the_single_retry_for_aac_or_standard() {
    for (probe, expected) in [(response([42]), "itag=141"), (answer(403, "", &[]), "itag=251")] {
        let mut yt = signed_in(0, vec![answer(200, "accounts_list", &[]), premium(), probe, answer(200, "player", &[])]);
        assert!(yt.source("yt-x".into(), None, StreamUse::Playback).unwrap().url.ends_with("itag=774"));
        yt.refused("yt-x".into());
        assert_eq!(asked(&yt), 2);
        let next = yt.source("yt-x".into(), None, StreamUse::Playback).unwrap();
        assert!(next.url.contains(expected));
        assert_eq!(yt.host.asked.lock().unwrap()[2].url, "https://r.googlevideo.com/a?itag=141&range=0-0");
        assert!(header(&yt, 2, "Cookie").is_none());
        assert_eq!(yt.source("yt-x".into(), None, StreamUse::Playback).unwrap().url, next.url);
        assert_eq!(asked(&yt), if expected == "itag=141" { 3 } else { 4 });
    }
}

#[test]
fn premium_streams_stay_with_their_channel_and_account() {
    let mut list: serde_json::Value = serde_json::from_str(&fixture("accounts_list")).unwrap();
    let rows = list.pointer_mut("/actions/0/updateChannelSwitcherPageAction/page/channelSwitcherPageRenderer/contents").unwrap();
    rows[2]["accountItemRenderer"]["unlimitedStatus"] = serde_json::json!([{"simpleText":"Premium Lite"}]);
    let mut yt = signed_in(0, vec![response(list.to_string()), premium(), answer(200, "player", &[]), premium(), answer(200, "player", &[])]);
    yt.identities().unwrap();
    let play = |yt: &mut YouTube<Fake>| yt.source("yt-x".into(), None, StreamUse::Playback).unwrap().url;
    assert!(play(&mut yt).contains("itag=774"));
    yt.choose_identity(1).unwrap();
    assert!(play(&mut yt).contains("itag=251"));
    yt.choose_identity(0).unwrap();
    assert!(play(&mut yt).contains("itag=774"));
    yt.sign_out();
    assert!(play(&mut yt).contains("itag=251"));
    assert_eq!(asked(&yt), 5);
    for i in [2, 4] {
        assert!(header(&yt, i, "Cookie").is_none());
    }
}

/// The channel list of an account on Premium Lite.
fn premium_lite() -> yt::Response {
    let mut list: serde_json::Value = serde_json::from_str(&fixture("accounts_list")).unwrap();
    let rows = list.pointer_mut("/actions/0/updateChannelSwitcherPageAction/page/channelSwitcherPageRenderer/contents").unwrap();
    rows[1]["accountItemRenderer"]["unlimitedStatus"] = serde_json::json!([{"simpleText":"Premium Lite"}]);
    response(list.to_string())
}

/// The account's own audio, as YouTube Music's player says it.
fn own_audio() -> yt::Response {
    response(r#"{"playabilityStatus":{"status":"OK"},"streamingData":{"expiresInSeconds":"2000","adaptiveFormats":[{"itag":251,"url":"https://r.googlevideo.com/own","mimeType":"audio/webm; codecs=\"opus\"","contentLength":"1000"}]}}"#)
}

/// The television player's script out of reach: YouTube Music's own audio plays.
fn no_television() -> yt::Response {
    answer(500, "", &[])
}

/// YouTube takes the signed-out player for a bot: the account's own audio plays, on Premium Lite too, and
/// the next song goes to the account at once.
#[test]
fn a_bot_check_plays_through_the_account() {
    let bot = || response(r#"{"responseContext":{"visitorData":"V"},"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you’re not a bot"}}"#);
    let mut yt = signed_in(0, vec![premium_lite(), bot(), bot(), no_television(), own_audio(), no_television(), own_audio()]);
    for id in ["yt-a", "yt-b"] {
        assert_eq!(yt.source(id.into(), None, StreamUse::Playback).unwrap().url, "https://r.googlevideo.com/own");
    }
    assert_eq!((1..asked(&yt)).map(|i| header(&yt, i, "Cookie").is_some()).collect::<Vec<_>>(), [false, false, false, true, false, true]);

    let mut blocked = signed_in(0, vec![premium_lite(), bot(), bot(), no_television(), bot(), no_television()]);
    assert_eq!(blocked.source("yt-a".into(), None, StreamUse::Playback).unwrap_err().kind, ErrorKind::Unauthorized, "signed in and blocked");

    let mut out = signed_in(0, vec![bot(), bot(), answer(403, "", &[])]);
    out.sign_out();
    let refused = out.source("yt-a".into(), None, StreamUse::Playback).unwrap_err();
    assert!(refused.kind == ErrorKind::Unauthorized && refused.detail.contains("not a bot"), "an account would play it");
    assert_eq!(out.source("yt-a".into(), None, StreamUse::Playback).unwrap_err().kind, ErrorKind::Refused, "an account may not help");
}

/// Some videos are "not available" to visitors only: the account plays them, and the next song asks as a
/// visitor again.
#[test]
fn a_video_refused_to_visitors_plays_through_the_account() {
    let refused = || response(r#"{"responseContext":{"visitorData":"V"},"playabilityStatus":{"status":"UNPLAYABLE","reason":"This video is not available"}}"#);
    let mut yt = signed_in(0, vec![premium_lite(), refused(), no_television(), own_audio(), refused(), no_television(), own_audio()]);
    for id in ["yt-a", "yt-b"] {
        assert_eq!(yt.source(id.into(), None, StreamUse::Playback).unwrap().url, "https://r.googlevideo.com/own");
    }
    assert_eq!((1..7).map(|i| header(&yt, i, "Cookie").is_some()).collect::<Vec<_>>(), [false, false, true, false, false, true]);

    let mut out = signed_in(0, vec![refused()]);
    out.sign_out();
    assert!(out.source("yt-a".into(), None, StreamUse::Playback).unwrap_err().detail.contains("not available"));
}

#[test]
fn premium_expired_session_still_plays_standard() {
    let mut yt = signed_in(yt::auth::ROTATE_EVERY.as_secs(), vec![answer(401, "", &[]), answer(200, "player", &[])]);
    assert!(yt.source("yt-x".into(), None, StreamUse::Playback).unwrap().url.contains("itag=251"));
    assert_eq!(urls(&yt)[0], ROTATE);
    assert!(stored(&yt).unwrap().ended);
}

/// A Premium song whose URL needs [script].
fn scripted() -> yt::Response {
    response(serde_json::json!({
        "playabilityStatus":{"status":"OK"}, "assets":{"js":"/s/player/mock/base.js"},
        "streamingData":{"adaptiveFormats":[{"itag":774,"mimeType":"audio/webm","url":"https://r.googlevideo.com/song?n=track"}]}
    }).to_string())
}

fn script() -> yt::Response {
    response(r#"(function(exports) {
        const config = {signatureTimestamp:24680}, unused = "page-only";
        function Media(url) { this.n = "token-" + url.split("?n=")[1] }
        Media.prototype.set = function(key, value) { this[key] = value };
        Media.prototype.get = function(key) { return this[key] };
        function build(url, key, value) {
            let item = new Media(url);
            item.set("alr","yes");
            item.set(key, "signed-" + value);
            return item;
        }
    })(api)"#)
}

#[test]
fn premium_keeps_only_the_player_across_reopens_and_evicts_it_after_refusal() {
    let (music, player) = (scripted, script());
    let list = || answer(200, "accounts_list", &[]);
    let mut yt = signed_in(0, vec![list(), music(), player, music(), music(), list(), music(), answer(200, "player", &[])]);
    let play = |yt: &mut YouTube<Fake>, id: &str| yt.source(id.into(), None, StreamUse::Playback).unwrap().url;
    assert!(play(&mut yt, "yt-a").ends_with("n=token-track"));
    let cached = String::from_utf8(yt.host.cached_player().unwrap()).unwrap();
    assert!(!cached.contains("page-only") && !cached.contains("track") && !cached.contains("SAPISID"));
    assert!(play(&mut yt, "yt-b").ends_with("n=token-track"));
    assert_eq!(asked(&yt), 5);
    yt.open(profile("yt"));
    assert!(play(&mut yt, "yt-a").ends_with("n=token-track"));
    assert_eq!(asked(&yt), 7);
    yt.refused("yt-a".into());
    assert!(play(&mut yt, "yt-a").contains("itag=251"));
    assert!(yt.host.cached_player().is_none());
}

/// A script saved long ago is replaced on disk too, or every start of nori would download the new one.
#[test]
fn a_replaced_player_script_is_saved() {
    let blocked = response(r#"{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you’re not a bot"}}"#);
    let no_television = yt::Response { status: 500, ..Default::default() };
    let mut yt = signed_in(0, vec![answer(200, "accounts_list", &[]), scripted(), blocked, no_television, scripted(), script(), scripted()]);
    yt.host.cache_player(Some(br#"[1,"broken"]"#));
    assert!(yt.source("yt-a".into(), None, StreamUse::Playback).unwrap().url.ends_with("n=token-track"));
    assert!(yt.host.cached_player().unwrap().starts_with(b"[24680,"));
}

#[test]
fn a_damaged_player_cache_does_not_block_premium_playback() {
    let mut yt = signed_in(0, vec![answer(200, "accounts_list", &[]), premium()]);
    yt.host.cache_player(Some(b"truncated"));
    assert!(yt.source("yt-x".into(), None, StreamUse::Playback).unwrap().url.ends_with("itag=774"));
    assert!(yt.host.cached_player().is_none());
}

/// An unplayable video's error carries YouTube's reason.
#[test]
fn an_unplayable_video_says_why() {
    let mut yt = youtube(vec![answer(200, "unplayable", &[])]);
    let e = yt.source("yt-x".into(), None, StreamUse::Playback).unwrap_err();
    assert_eq!((e.kind, e.detail.as_str()), (ErrorKind::Refused, "YouTube will not play it: This video is unavailable"));
}

/// A sized thumbnail is a template nori fills in; another host's is kept as it is.
#[test]
fn covers_are_youtubes_thumbnails_at_any_size() {
    assert_eq!(crate::cover("https://yt3.googleusercontent.com/abc"), "https://yt3.googleusercontent.com/abc=w{size}-h{size}-p-l90-rj");
    assert_eq!(crate::cover("https://i.ytimg.com/vi/x/hq.jpg"), "https://i.ytimg.com/vi/x/hq.jpg");
}

/// Signing in asks YouTube for the account's name and keeps the session, rotated cookies included;
/// the account's rules follow, and signing out forgets it.
#[test]
fn signing_in_keeps_the_session() {
    let mut yt = youtube(vec![answer(200, "account_menu", &["SIDCC=cc; Domain=.youtube.com"])]);
    assert_eq!(yt.account(), Some(AccountState::SignedOut));
    same(Provider::sign_in(&mut yt, format!("Cookie: {SESSION}")), Some(SignInResult::SignedIn("Ann Example".into())));
    assert_eq!(header(&yt, 0, "Cookie").as_deref(), Some(SESSION));
    let kept = stored(&yt).unwrap();
    assert_eq!(kept.cookies, format!("{SESSION}; SIDCC=cc"));
    assert!(rotated_ago(&kept) < 5, "fresh from the browser");
    assert_eq!(yt.account(), Some(AccountState::SignedIn));
    same(yt.rules(profile("yt"), false), Some(rules(true)));
    Provider::sign_out(&mut yt);
    assert_eq!((yt.account(), stored(&yt)), (Some(AccountState::SignedOut), None));
    same(yt.rules(profile("yt"), false), Some(rules(false)));
}

/// Text without a session's cookies asks nothing; cookies YouTube does not take change nothing.
#[test]
fn a_failed_sign_in_changes_nothing() {
    let mut yt = youtube(vec![answer(200, "signed_out", &[]), answer(429, "", &[]), answer(200, "signed_out", &[])]);
    same(yt.sign_in_with("VISITOR_INFO1_LIVE=v".into()), SignInResult::NoSession);
    assert_eq!(asked(&yt), 0);
    same(yt.sign_in_with(SESSION.into()), SignInResult::Refused);
    assert_eq!(urls(&yt)[1], ROTATE, "asked again after a rotation");
    assert!(matches!(yt.sign_in_with(SESSION.into()), SignInResult::Unreachable(_)), "the network is down");
    assert_eq!((yt.account_state(), stored(&yt)), (AccountState::SignedOut, None));
}

/// Google's page is done once it is back on YouTube Music holding a session.
#[test]
fn the_sign_in_page_is_googles_and_done_on_youtube_music() {
    let mut yt = youtube(vec![]);
    let info = yt.info().unwrap();
    assert!(matches!(&info.sign_in[0], SignInWay::WebPage(start) if start.starts_with("https://accounts.google.com/")));
    assert!(yt.sign_in_done("https://music.youtube.com/".into(), SESSION.into()));
    assert!(!yt.sign_in_done("https://accounts.google.com/x".into(), SESSION.into()));
}

/// A session last rotated ten minutes ago or more is rotated before the next call, and the new
/// cookies are kept at once; a fresher one is not.
#[test]
fn the_session_is_rotated_before_it_goes_stale() {
    let mut yt = signed_in(601, vec![answer(200, "", &["__Secure-1PSIDTS=ts2; Domain=.youtube.com; Secure"]), answer(200, "library_albums", &[])]);
    let Page::Albums(v) = yt.read(Request::Albums((AlbumSort::Alphabetical, 60, 0))).unwrap() else { panic!() };
    assert!(v.iter().all(|a| a.starred));
    assert_eq!(v.iter().map(|a| a.id.as_str()).collect::<Vec<_>>(), ["yt-MPREb_K8qWMWVqXGi", "yt-MPREb_NP5KiWDRCjf"]);
    assert_eq!(urls(&yt), [ROTATE, BROWSE]);
    assert!(header(&yt, 1, "Cookie").unwrap().contains("__Secure-1PSIDTS=ts2"));
    let kept = stored(&yt).unwrap();
    assert!(kept.cookies.contains("ts2") && rotated_ago(&kept) < 5);

    let mut yt = signed_in(30, vec![answer(200, "library_playlists", &[]), nothing_added()]);
    let Page::Playlists(v) = yt.read(Request::Playlists).unwrap() else { panic!() };
    assert_eq!(v.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["yt-VLLM", "yt-VLOLAK5uy_lNVBcjNtiCwq-n95uoxJ-Gd4vsfMkyZNs"]);
    assert_eq!(urls(&yt), [BROWSE, WEB_BROWSE], "rotated 30 s ago: not again");
}

/// A rotation that fails without a refusal keeps the session and is not asked again before each call,
/// only once it is due again.
#[test]
fn a_failed_rotation_waits_until_it_is_due_again() {
    let mut yt = signed_in(601, vec![answer(500, "", &[]), answer(200, "library_albums", &[]), answer(200, "library_playlists", &[]), nothing_added()]);
    assert!(yt.read(Request::Albums((AlbumSort::Alphabetical, 60, 0))).is_ok());
    assert!(yt.read(Request::Playlists).is_ok());
    assert_eq!(urls(&yt), [ROTATE, BROWSE, BROWSE, WEB_BROWSE]);
    assert!(!stored(&yt).unwrap().ended, "still signed in");
}

/// nori changes the playlists that name no owner: the account's own. The liked songs' list and
/// another's page name who made them.
#[test]
fn only_the_accounts_own_playlists_name_no_owner() {
    let mut yt = signed_in(30, vec![answer(200, "library_playlists", &[]), nothing_added(), answer(200, "playlist", &[])]);
    let Page::Playlists(v) = yt.read(Request::Playlists).unwrap() else { panic!() };
    assert_eq!(v.iter().find(|p| p.id == "yt-VLLM").unwrap().owner.as_deref(), Some("YouTube Music"));
    let Page::Playlist(theirs) = yt.read(Request::Playlist("yt-VLx".into())).unwrap() else { panic!() };
    assert!(theirs.playlist.owner.is_some());
    let own = yt::Playlist { own: true, author: Some("Me".into()), ..Default::default() };
    assert_eq!(playlist_page(yt::PlaylistPage { playlist: own.clone(), songs: Vec::new(), saved: None }).playlist.owner, None);
}

/// Someone else's playlist says whether it is saved to the library, so its heart can take it out; the
/// account's own offers no heart.
#[test]
fn a_saved_playlist_carries_its_heart() {
    let theirs = yt::Playlist { author: Some("Pasja informatyki".into()), ..Default::default() };
    for saved in [Some(true), Some(false), None] {
        assert_eq!(playlist_page(yt::PlaylistPage { playlist: theirs.clone(), songs: Vec::new(), saved }).playlist.starred, saved);
    }
    let own = yt::Playlist { own: true, ..Default::default() };
    assert_eq!(playlist_page(yt::PlaylistPage { playlist: own, songs: Vec::new(), saved: Some(true) }).playlist.starred, None);
}

/// A playlist's heart saves it as youtube.com's Save does, which lists it in the library at once.
#[test]
fn playlist_favorites_save_and_remove_it_on_youtube() {
    let mut yt = signed_in(30, vec![answer(200, "", &[]), answer(200, "", &[])]);
    for on in [true, false] {
        yt.write(Change::Star((StarKind::Playlist, "yt-VLPLOYHgt8dIdozLkGbbrfasEisIsgVm7OYc".into(), on))).unwrap();
    }
    assert_eq!(urls(&yt), ["https://www.youtube.com/youtubei/v1/like/like", "https://www.youtube.com/youtubei/v1/like/removelike"]);
}

/// A playlist of more than a page shows what came before each next page is asked, then comes whole.
#[test]
fn a_long_playlist_shows_each_page_as_it_comes() {
    // `name`'s songs at `list`, and a next page after them.
    let continued = |name: &str, list: &str, token: &str| {
        let mut v: serde_json::Value = serde_json::from_str(&fixture(name)).unwrap();
        let more = serde_json::json!({ "continuationItemRenderer": { "continuationEndpoint": { "continuationCommand": { "token": token } } } });
        v.pointer_mut(list).unwrap().as_array_mut().unwrap().push(more);
        yt::Response { status: 200, body: v.to_string().into_bytes(), set_cookies: Vec::new() }
    };
    let first = continued("playlist", "/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents/0/musicPlaylistShelfRenderer/contents", "SECOND");
    let second = continued("playlist_more", "/onResponseReceivedActions/0/appendContinuationItemsAction/continuationItems", "THIRD");
    let mut yt = opened(BTreeMap::new(), vec![first, second, answer(200, "playlist_more", &[])]);
    let Page::Playlist(whole) = yt.read(Request::Playlist("yt-VLx".into())).unwrap() else { panic!() };
    let shown = yt.host.shown.lock().unwrap();
    let [(one, 1), (two, 2)] = shown.as_slice() else { panic!("{shown:?}") };
    let ids: Vec<_> = whole.songs.into_iter().map(|s| s.id).collect();
    assert!(!one.is_empty() && one.len() < two.len() && two.len() < ids.len());
    assert_eq!(one, &ids[..one.len()]);
    assert_eq!(two, &ids[..two.len()]);
    // Pages two and three repeat the same videos. Both copies keep their positions.
    assert_eq!(ids[one.len()..two.len()], ids[two.len()..]);
}

/// Playlists saved on youtube.com, which YouTube Music's library leaves out, are listed after its own,
/// naming the channels that made them.
#[test]
fn playlists_saved_on_youtube_are_listed() {
    let mut yt = signed_in(30, vec![answer(200, "library_playlists", &[]), answer(200, "youtube_library_playlists", &[])]);
    let Page::Playlists(v) = yt.read(Request::Playlists).unwrap() else { panic!() };
    let listed: Vec<_> = v.iter().map(|p| (p.id.as_str(), p.owner.as_deref(), p.song_count, p.starred)).collect();
    // Those saved from others carry their heart; the account's own none.
    assert_eq!(
        listed[2..],
        [
            ("yt-VLPLmyownmix01", None, Some(201), None),
            ("yt-VLPL4qIyW8RUjK0JtUGqL6DwaoVhxI7H_b4g", Some("lekturek.pl"), Some(26), Some(true)),
            ("yt-VLPLOYHgt8dIdozLkGbbrfasEisIsgVm7OYc", Some("Pasja informatyki"), Some(7), Some(true))
        ]
    );
}

/// The account's saved podcast episodes are no playlist of nori's.
#[test]
fn the_podcast_list_is_left_out() {
    let episodes = yt::Response { status: 200, body: fixture("library_playlists").replace("VLLM", "VLSE").into_bytes(), set_cookies: Vec::new() };
    let mut yt = signed_in(30, vec![episodes]);
    let Page::Playlists(v) = yt.read(Request::Playlists).unwrap() else { panic!() };
    assert_eq!(v.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["yt-VLOLAK5uy_lNVBcjNtiCwq-n95uoxJ-Gd4vsfMkyZNs"]);
}

/// Cookies an answer changes are kept the moment it comes, not only a rotation's.
#[test]
fn rotated_cookies_from_any_answer_are_kept() {
    let mut yt = signed_in(30, vec![answer(200, "home", &["__Secure-3PSIDTS=new; Domain=.youtube.com"]), answer(200, "home_more", &[])]);
    let Page::Feed(v) = yt.read(Request::HomeFeed).unwrap() else { panic!() };
    assert_eq!(v.len(), 4);
    assert!(stored(&yt).unwrap().cookies.ends_with("; __Secure-3PSIDTS=new"));
}

/// The network failing, a rotation, or a refusal set right by one, keeps the session.
#[test]
fn a_transient_failure_keeps_the_session() {
    let mut yt = signed_in(601, vec![]);
    assert!(yt.read(Request::Playlists).is_err());
    assert_eq!(urls(&yt), [ROTATE, BROWSE, WEB_BROWSE]);
    let kept = stored(&yt).unwrap();
    assert!(!kept.ended && rotated_ago(&kept) >= 601, "still due: asked again next time");
    assert_eq!(yt.account_state(), AccountState::SignedIn);

    let mut yt = signed_in(30, vec![answer(401, "", &[]), answer(200, "", &["__Secure-1PSIDTS=ts2"]), answer(200, "library_playlists", &[]), nothing_added()]);
    assert!(matches!(yt.read(Request::Playlists), Ok(Page::Playlists(v)) if v.len() == 2));
    assert_eq!(urls(&yt), [BROWSE, ROTATE, BROWSE, WEB_BROWSE], "one refusal: rotated and asked again");
    assert_eq!(yt.account_state(), AccountState::SignedIn);
    assert!(stored(&yt).unwrap().cookies.contains("ts2"));
}

/// A rotation YouTube refuses ends the session: the call fails as unauthorized, so nori asks for the
/// rules anew; the cookies are kept for a look, and the profile goes on as a visitor's, signed out,
/// until signed in again. The ended session is asked about once more, not on every call.
#[test]
fn a_refused_session_ends_but_is_not_wiped() {
    let mut yt = signed_in(601, vec![answer(401, "", &[]), answer(401, "", &[]), answer(401, "", &[]), answer(200, "home", &[]), answer(200, "home_more", &[]), answer(200, "queue", &[])]);
    assert!(matches!(yt.read(Request::HomeFeed), Err(Error { kind: ErrorKind::Unauthorized, .. })));
    assert_eq!(yt.account_state(), AccountState::Ended);
    same(yt.rules(profile("yt"), false), Some(rules(false)));
    let kept = stored(&yt).unwrap();
    assert!(kept.ended && kept.cookies == SESSION);
    let Page::Feed(v) = yt.read(Request::HomeFeed).unwrap() else { panic!() };
    assert_eq!(v.len(), 4, "everyone's feed");
    assert_eq!(header(&yt, 3, "Cookie"), None, "asked as a visitor");
    assert!(matches!(yt.read(Request::Playlists), Ok(Page::None)));
    assert_eq!(urls(&yt)[..3], [ROTATE, ACCOUNT_MENU, ROTATE], "asked about once; the library is not asked");
    assert_eq!(asked(&yt), 6);
    assert_eq!(yt.account_state(), AccountState::Ended);
}

/// An ended session reminds to sign in until asked not to; signing in again and ending again reminds
/// again.
#[test]
fn an_ended_session_reminds_until_quieted() {
    assert!(!youtube(vec![]).reminds(), "never signed in");
    let mut yt = ended(vec![answer(200, "account_menu", &[])]);
    assert!(yt.reminds());
    yt.stop_reminding();
    assert!(!yt.reminds() && yt.account_state() == AccountState::Ended);
    assert!(stored(&yt).unwrap().quiet, "kept quiet in the store");
    assert!(matches!(yt.sign_in_with(SESSION.into()), SignInResult::SignedIn(_)));
    assert!(!yt.reminds());
    let kept = Kept { ended: true, ..stored(&yt).unwrap() };
    let again = opened(BTreeMap::from([("yt/session".to_string(), serde_json::to_vec(&kept).unwrap())]), vec![]);
    assert!(again.reminds_to_sign_in(), "ended again");
}

/// An ended session whose cookies YouTube still knows is signed in again when next used, keeping the
/// cookies it is given.
#[test]
fn an_ended_session_that_still_works_comes_back() {
    let mut yt = ended(vec![
        answer(200, "account_menu", &["SIDCC=cc2"]),
        answer(200, "playlist", &[]),
        answer(200, "library_albums", &[]),
        answer(200, "library_artists", &[]),
        answer(200, "library_playlists", &[]),
        answer(200, "youtube_library_playlists", &[]),
    ]);
    let Page::Found(v) = yt.read(Request::Starred).unwrap() else { panic!() };
    assert_eq!(v.songs.len(), 3);
    assert_eq!(urls(&yt)[..4], [ACCOUNT_MENU, BROWSE, BROWSE, BROWSE]);
    same((yt.account_state(), yt.rules(profile("yt"), false)), (AccountState::SignedIn, Some(rules(true))));
    assert!(stored(&yt).unwrap().cookies.contains("SIDCC=cc2"));
}

/// Another instance using the store rotated the cookies: they are taken from it, not rotated again
/// from stale ones.
#[test]
fn cookies_another_instance_rotated_are_taken_up() {
    let mut yt = signed_in(601, vec![answer(200, "home", &[]), answer(200, "home_more", &[]), answer(200, "queue", &[])]);
    yt.host.store.lock().unwrap().extend(session("SAPISID=sapi; __Secure-1PSIDTS=other", 0, false));
    yt.read(Request::HomeFeed).unwrap();
    assert!(!urls(&yt).contains(&ROTATE.to_string()));
    assert!(header(&yt, 0, "Cookie").unwrap().contains("__Secure-1PSIDTS=other"));
}

/// A refusal that a rotation does not set right ends the session too.
#[test]
fn refused_twice_the_session_ends() {
    let mut yt = signed_in(30, vec![answer(200, "signed_out", &[]), answer(200, "", &[]), answer(200, "signed_out", &[])]);
    assert!(matches!(yt.read(Request::Playlists), Err(Error { kind: ErrorKind::Unauthorized, .. })));
    assert_eq!(yt.account_state(), AccountState::Ended);
}

/// Song likes still target individual videos.
#[test]
fn song_favorites_are_likes() {
    let mut yt = signed_in(30, vec![answer(200, "", &[]), answer(200, "", &[])]);
    yt.write(Change::Star((StarKind::Song, "yt-v1".into(), true))).unwrap();
    yt.write(Change::Star((StarKind::Song, "yt-v1".into(), false))).unwrap();
    assert_eq!(urls(&yt), ["https://music.youtube.com/youtubei/v1/like/like", "https://music.youtube.com/youtubei/v1/like/removelike"]);
}

#[test]
fn artist_favorites_subscribe_and_unsubscribe() {
    let mut yt = signed_in(30, vec![answer(200, "artist_channel", &[]), answer(200, "", &[]), answer(200, "artist_channel", &[]), answer(200, "", &[])]);
    for on in [true, false] {
        yt.write(Change::Star((StarKind::Artist, "yt-UCtopic".into(), on))).unwrap();
    }
    assert_eq!(urls(&yt), [BROWSE, "https://music.youtube.com/youtubei/v1/subscription/subscribe", BROWSE, "https://music.youtube.com/youtubei/v1/subscription/unsubscribe"]);
}

#[test]
fn album_favorites_save_and_remove_the_release() {
    let mut yt = signed_in(30, vec![answer(200, "album", &[]), answer(200, "", &[]), answer(200, "album_videos", &[]), answer(200, "", &[])]);
    for on in [true, false] {
        yt.write(Change::Star((StarKind::Album, "yt-MPREb_x".into(), on))).unwrap();
    }
    assert_eq!(urls(&yt), [BROWSE, "https://music.youtube.com/youtubei/v1/like/like", BROWSE, "https://music.youtube.com/youtubei/v1/like/removelike"]);
}

#[test]
fn a_missing_album_target_or_refused_subscription_is_not_a_local_favorite() {
    let mut yt = signed_in(30, vec![answer(200, "", &[]), answer(403, "", &[])]);
    assert!(matches!(yt.write(Change::Star((StarKind::Album, "yt-MPREb_x".into(), true))), Err(Error { kind: ErrorKind::Parse, .. })));
    assert!(matches!(yt.write(Change::Star((StarKind::Artist, "yt-UCtopic".into(), true))), Err(Error { kind: ErrorKind::Unauthorized, .. })));
    assert_eq!(asked(&yt), 2);
}

#[test]
fn recent_history_uses_the_open_account() {
    let mut guest = opened(BTreeMap::new(), Vec::new());
    assert!(matches!(guest.recent_plays(), Err(Error { kind: ErrorKind::Unauthorized, .. })));
    assert_eq!(asked(&guest), 0);
    let mut yt = signed_in(30, vec![answer(200, "library_songs", &[])]);
    let plays = yt.recent_plays().unwrap();
    assert_eq!(plays.len(), 3);
    assert_eq!(plays[0].id, "yt-khnokW3Mw24");
    let requests = yt.host.asked.lock().unwrap();
    let body: serde_json::Value = serde_json::from_str(requests[0].body.as_deref().unwrap()).unwrap();
    assert_eq!(body["browseId"], "FEmusic_history");
    assert!(requests[0].header("Cookie").is_some());
}

/// Signed in, a song heard goes into the account's history; "now playing" asks nothing.
#[test]
fn a_play_goes_into_the_history() {
    let player = r#"{"playbackTracking":{"videostatsPlaybackUrl":{"baseUrl":"https://s.youtube.com/api/stats/playback?docid=v1"}}}"#;
    let mut yt = signed_in(30, vec![yt::Response { status: 200, body: player.into(), set_cookies: Vec::new() }, answer(204, "", &[])]);
    yt.write(Change::Scrobble(("yt-v1".into(), false, None))).unwrap();
    assert_eq!(asked(&yt), 0);
    yt.write(Change::Scrobble(("yt-v1".into(), true, Some(1)))).unwrap();
    assert_eq!(urls(&yt), ["https://music.youtube.com/youtubei/v1/player", "https://s.youtube.com/api/stats/playback"]);
}

/// Favorites still come when the library's playlists cannot be read.
#[test]
fn favorites_come_without_the_playlists_they_cannot_read() {
    let mut yt = signed_in(30, vec![answer(200, "playlist", &[]), answer(200, "library_albums", &[]), answer(200, "library_artists", &[]), answer(500, "", &[])]);
    let Page::Found(v) = yt.read(Request::Starred).unwrap() else { panic!() };
    assert_eq!((v.songs.len(), v.albums.len(), v.artists.len(), v.playlists.len()), (3, 2, 2, 0));
}

#[test]
fn favorites_include_likes_saved_albums_and_subscriptions() {
    let mut yt = signed_in(30, vec![
        answer(200, "playlist", &[]),
        answer(200, "library_albums", &[]),
        answer(200, "library_artists", &[]),
        answer(200, "library_playlists", &[]),
        answer(200, "youtube_library_playlists", &[]),
    ]);
    let Page::Found(v) = yt.read(Request::Starred).unwrap() else { panic!() };
    assert_eq!(v.songs.len(), 3);
    // Others' playlists saved to the library, each with its heart; the account's own are not favorites.
    let saved: Vec<(&str, Option<bool>)> = v.playlists.iter().map(|p| (p.id.as_str(), p.starred)).collect();
    assert_eq!(
        saved,
        [("yt-VLOLAK5uy_lNVBcjNtiCwq-n95uoxJ-Gd4vsfMkyZNs", Some(true)), ("yt-VLPL4qIyW8RUjK0JtUGqL6DwaoVhxI7H_b4g", Some(true)), ("yt-VLPLOYHgt8dIdozLkGbbrfasEisIsgVm7OYc", Some(true))]
    );
    assert!(v.songs.iter().all(|s| s.starred && s.id.starts_with("yt-")));
    assert_eq!((v.albums.len(), v.artists.len()), (2, 2));
    assert!(v.albums.iter().all(|a| a.starred && a.id.starts_with("yt-MPREb_")));
    assert!(v.artists.iter().all(|a| a.starred && a.id.starts_with("yt-UC")));
}

#[test]
fn feed_shelves_keep_their_kinds() {
    let mut yt = youtube(vec![answer(200, "home", &[]), answer(200, "home_more", &[])]);
    let Page::Feed(v) = yt.read(Request::HomeFeed).unwrap() else { panic!() };
    assert_eq!((v[0].title.as_str(), v[0].songs.len()), ("Quick picks", 3));
    assert!(v[0].songs[0].id == "yt-hHZ4ej144rc" && v[0].songs[0].album_id.as_deref() == Some("yt-MPREb_belO7bZVmAt"));
    assert_eq!((v[1].title.as_str(), v[1].playlists[0].id.as_str()), ("All hits", "yt-VLRDCLAK5uy_nHSqCJjDrW9HBhCNdF6tWPdnOMngOv0wA"));
    assert!(v[3].albums.iter().all(|a| a.id.starts_with("yt-MPREb_")));
    assert!(yt.host.asked.lock().unwrap().iter().all(|r| r.header("Cookie").is_none()), "signed out, a visitor's feed");
}

/// Signed in, Library's artists are those the account subscribes to and its songs those in its library,
/// including subsequent pages.
#[test]
fn the_library_lists_its_artists_and_songs() {
    let mut yt = signed_in(30, vec![answer(200, "library_artists", &[]), answer(200, "library_songs", &[])]);
    let Page::Artists(a) = yt.read(Request::Artists).unwrap() else { panic!("artists") };
    assert!(a.iter().all(|a| a.starred));
    assert_eq!(a.iter().map(|a| (a.id.as_str(), a.name.as_str())).collect::<Vec<_>>(), [("yt-UCRr1xG_2WIDs18a6cIiCxeA", "Daft Punk"), ("yt-UClYV6hHlupm_S_ObS1W-DYw", "The Weeknd")]);
    let Page::Songs(s) = yt.read(Request::Songs((2, 0))).unwrap() else { panic!("songs") };
    assert_eq!(s.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["yt-khnokW3Mw24", "yt-Rgrt_8mXrK8"], "as many as asked");
    let Page::Songs(rest) = yt.read(Request::Songs((2, 2))).unwrap() else { panic!("missing second page") };
    assert_eq!(rest.len(), 1);
    assert_eq!(asked(&yt), 2);
}

fn json_response(value: serde_json::Value) -> yt::Response {
    yt::Response { status: 200, body: value.to_string().into_bytes(), set_cookies: Vec::new() }
}

fn long_library() -> Vec<yt::Response> {
    use serde_json::json;
    let mut first: serde_json::Value = serde_json::from_str(&fixture("library_songs")).unwrap();
    let shelf = first.pointer_mut("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/itemSectionRenderer/contents/0/musicShelfRenderer").unwrap();
    let row = shelf["contents"][1].clone();
    let entries = |start, end| (start..end).map(|i| {
        let mut item = row.clone();
        item["musicResponsiveListItemRenderer"]["playlistItemData"]["videoId"] = json!(format!("track{i:06}"));
        item
    }).collect::<Vec<_>>();
    shelf["contents"] = json!(entries(0, 201));
    let more = |at| json!([{"nextContinuationData":{"continuation":format!("page{at}")}}]);
    shelf["continuations"] = more(201);
    let mut replies = vec![json_response(first)];
    for start in (201..5085).step_by(100) {
        let end = (start + 100).min(5085);
        let mut page = json!({"contents":entries(start, end)});
        if end < 5085 {
            page["continuations"] = more(end);
        }
        replies.push(json_response(json!({"continuationContents":{"musicShelfContinuation":page}})));
    }
    replies
}

#[test]
fn library_downloads_and_uncached_offsets_can_pass_forty_pages() {
    let replies = long_library();
    let mut yt = signed_in(30, replies.clone());
    let Page::Songs(all) = yt.read(Request::Songs((i32::MAX as u32, 0))).unwrap() else { panic!("no library") };
    assert_eq!(all.len(), 5085);
    yt.open.forget_pages();
    *yt.host.answers.lock().unwrap() = replies.into_iter().rev().collect();
    let Page::Songs(last) = yt.read(Request::Songs((200, 5000))).unwrap() else { panic!("no last page") };
    assert_eq!(last.len(), 85);
    assert_eq!(last[0].id, all[5000].id);
}

#[test]
fn library_pages_span_youtube_continuations_and_retry_after_an_interruption() {
    let mut replies = long_library();
    replies.insert(1, answer(503, "", &[]));
    let requests = replies.len();
    let mut yt = signed_in(30, replies);
    let page = |yt: &mut YouTube<Fake>, at| {
        let Page::Songs(v) = yt.read(Request::Songs((200, at))).unwrap() else { panic!("no page") };
        v.into_iter().map(|s| s.id).collect::<Vec<_>>()
    };
    let mut all = page(&mut yt, 0);
    assert_eq!((all.len(), asked(&yt)), (200, 1));
    assert!(yt.read(Request::Songs((200, 200))).is_err());
    for offset in (200..5085).step_by(200) {
        let batch = page(&mut yt, offset);
        assert_eq!(batch.len(), (5085 - offset).min(200) as usize);
        all.extend(batch);
    }
    assert_eq!(all, (0..5085).map(|i| format!("yt-track{i:06}")).collect::<Vec<_>>());
    assert_eq!(asked(&yt), requests);
}

#[test]
fn a_repeating_continuation_cannot_duplicate_a_whole_host_page() {
    use serde_json::json;
    let mut first: serde_json::Value = serde_json::from_str(&fixture("library_songs")).unwrap();
    let shelf = first.pointer_mut("/contents/singleColumnBrowseResultsRenderer/tabs/0/tabRenderer/content/sectionListRenderer/contents/0/itemSectionRenderer/contents/0/musicShelfRenderer").unwrap();
    shelf["contents"] = json!([shelf["contents"][1]]);
    shelf["continuations"] = json!([{"nextContinuationData":{"continuation":"again"}}]);
    let second = json!({"continuationContents":{"musicShelfContinuation":shelf}});
    let mut yt = signed_in(30, vec![json_response(first), json_response(second)]);
    yt.read(Request::Songs((1, 0))).unwrap();
    assert!(matches!(yt.read(Request::Songs((1, 1))), Err(Error { kind: ErrorKind::Parse, .. })));
    assert_eq!(asked(&yt), 2);
}

#[test]
fn library_album_offsets_and_a_fresh_first_page() {
    let mut yt = signed_in(30, vec![answer(200, "library_albums", &[]), answer(200, "", &[])]);
    let mut page = |offset| {
        let Page::Albums(v) = yt.read(Request::Albums((AlbumSort::Newest, 1, offset))).unwrap() else { panic!("albums") };
        v.into_iter().map(|a| a.id).collect::<Vec<_>>()
    };
    assert_ne!(page(0)[0], page(1)[0]);
    assert!(page(2).is_empty());
    assert!(page(0).is_empty());
    assert_eq!(asked(&yt), 2);
}

#[test]
fn edits_use_fresh_occurrences_and_refuse_changed_lists() {
    use serde_json::json;
    let playlist = || {
        let mut page: serde_json::Value = serde_json::from_str(&fixture("playlist")).unwrap();
        let rows = page.pointer_mut("/contents/twoColumnBrowseResultsRenderer/secondaryContents/sectionListRenderer/contents/0/musicPlaylistShelfRenderer/contents").unwrap().as_array_mut().unwrap();
        rows[2] = rows[0].clone();
        for (row, key) in rows.iter_mut().zip(["one", "two", "three"]) {
            row["musicResponsiveListItemRenderer"]["playlistItemData"]["playlistSetVideoId"] = json!(key);
        }
        json_response(page)
    };
    let list = "yt-VLPL1".to_string();
    let order = vec!["yt-khnokW3Mw24".into(), "yt-Rgrt_8mXrK8".into(), "yt-khnokW3Mw24".into()];
    for (from, to, place, next) in [(2, Some(0), "three", Some("one")), (0, Some(1), "one", Some("three")), (0, Some(2), "one", None), (2, None, "three", None)] {
        let mut yt = signed_in(30, vec![playlist(), json_response(json!({"status":"STATUS_SUCCEEDED"}))]);
        yt.edit_row(list.clone(), order.clone(), from, to).unwrap();
        let requests = yt.host.asked.lock().unwrap();
        let body: serde_json::Value = serde_json::from_str(requests[1].body.as_deref().unwrap()).unwrap();
        let action = &body["actions"][0];
        assert_eq!(action["setVideoId"], place);
        assert_eq!(action["movedSetVideoIdSuccessor"].as_str(), next);
        assert_eq!(action["action"], if to.is_some() { "ACTION_MOVE_VIDEO_BEFORE" } else { "ACTION_REMOVE_VIDEO" });
    }
    for to in [None, Some(0)] {
        let mut yt = signed_in(30, vec![playlist()]);
        assert!(yt.edit_row(list.clone(), order[..2].to_vec(), 1, to).is_err());
        assert_eq!(asked(&yt), 1);
    }
}

/// Signed in, playlists are the account's: made with their songs, added to, a song taken out by its
/// place in YouTube's list, named and deleted, each under YouTube's own ids. Signed out there is
/// nowhere to make one.
#[test]
fn playlists_are_the_accounts() {
    let said = |body: &str| yt::Response { status: 200, body: body.as_bytes().to_vec(), set_cookies: Vec::new() };
    let done = || said(r#"{"status":"STATUS_SUCCEEDED"}"#);
    let mut yt = signed_in(30, vec![said(r#"{"playlistId":"PL1"}"#), done(), answer(200, "playlist", &[]), done(), done(), said("{}")]);
    yt.write(Change::CreatePlaylist(("Mine".into(), vec!["yt-v1".into()]))).unwrap();
    yt.write(Change::AddToPlaylist(("yt-VLPL1".into(), vec!["yt-v2".into()]))).unwrap();
    yt.write(Change::RemoveFromPlaylist(("yt-VLPL1".into(), 0))).unwrap();
    yt.write(Change::RenamePlaylist(("yt-VLPL1".into(), "Ours".into()))).unwrap();
    yt.write(Change::DeletePlaylist("yt-VLPL1".into())).unwrap();
    let at = |path: &str| format!("https://music.youtube.com/youtubei/v1/{path}");
    assert_eq!(urls(&yt), [at("playlist/create"), at("browse/edit_playlist"), at("browse"), at("browse/edit_playlist"), at("browse/edit_playlist"), at("playlist/delete")]);
    let body = |n: usize| -> serde_json::Value { serde_json::from_str(yt.host.asked.lock().unwrap()[n].body.as_deref().unwrap()).unwrap() };
    assert_eq!(body(0)["videoIds"], serde_json::json!(["v1"]));
    assert_eq!((&body(1)["playlistId"], &body(1)["actions"][0]["addedVideoId"]), (&serde_json::json!("PL1"), &serde_json::json!("v2")));
    assert_eq!(body(3)["actions"], serde_json::json!([{ "action": "ACTION_REMOVE_VIDEO", "setVideoId": "56B44F6D10557CC6", "removedVideoId": "khnokW3Mw24" }]));
    assert_eq!(body(5)["playlistId"], "PL1");

    let mut out = youtube(Vec::new());
    assert!(matches!(out.write(Change::CreatePlaylist(("Mine".into(), Vec::new()))), Err(Error { kind: ErrorKind::Unsupported, .. })));
    assert_eq!(asked(&out), 0);
}

/// Signed in, the account's library, likes and history join; a jam guest only plays.
#[test]
fn its_rules_follow_the_account() {
    let (out, signed) = (rules(false), rules(true));
    assert!(out.feed && out.measures && out.downloads && out.radio && !out.account && !out.stars && !out.scrobbles);
    assert_eq!(out.sections, [LibrarySection::Downloads, LibrarySection::History]);
    assert!(signed.account && signed.stars && signed.scrobbles);
    assert_eq!(signed.sections, [LibrarySection::Albums, LibrarySection::Favorites, LibrarySection::Artists, LibrarySection::Songs, LibrarySection::Playlists, LibrarySection::Downloads, LibrarySection::History]);
    let mut yt = signed_in(30, vec![]);
    same(yt.rules(profile("yt"), false), Some(signed));
    let guest = yt.rules(profile("yt"), true).unwrap();
    assert!(guest.feed && !guest.downloads && !guest.radio && !guest.stars && !guest.measures && !guest.scrobbles && guest.sections.is_empty());
}

/// A session YouTube ended opens signed out.
#[test]
fn an_ended_session_opens_signed_out() {
    let mut yt = ended(vec![]);
    same((yt.account_state(), yt.rules(profile("yt"), false)), (AccountState::Ended, Some(rules(false))));
}

/// Every host its requests, streams and covers reach is among the manifest's.
#[test]
fn the_manifest_reaches_every_host() {
    let reaches = |host: &str| MANIFEST.net.iter().any(|d| d.strip_prefix("*.").map_or(host == *d, |base| host.ends_with(&format!(".{base}"))));
    let mut yt = signed_in(601, vec![
        answer(200, "", &[]), answer(200, "home", &[]), answer(200, "home_more", &[]), answer(200, "queue", &[]),
        answer(200, "accounts_list", &[]), answer(200, "", &[]), answer(200, "player", &[]),
    ]);
    let Page::Feed(feed) = yt.read(Request::HomeFeed).unwrap() else { panic!() };
    let stream = yt.source("yt-dQw4w9WgXcQ".into(), None, StreamUse::Playback).unwrap().url;
    let covers = feed.iter().flat_map(|s| s.songs.iter().filter_map(|x| x.cover.clone()).chain(s.albums.iter().filter_map(|x| x.cover.clone())));
    for url in urls(&yt).into_iter().chain(covers).chain([stream]) {
        let host = url.strip_prefix("https://").and_then(|r| r.split('/').next()).unwrap();
        assert!(reaches(host), "{host}");
    }
}

/// The account's channels as listed: name, handle, picture, chosen.
fn listed(yt: &mut YouTube<Fake>) -> Vec<(String, Option<String>, Option<String>, bool)> {
    yt.identities().unwrap().into_iter().map(|i| (i.name, i.detail, i.picture, i.chosen)).collect()
}

/// Who request `n` asks to be served as.
fn served_as(yt: &YouTube<Fake>, n: usize) -> Option<String> {
    let asked = yt.host.asked.lock().unwrap();
    let body: serde_json::Value = serde_json::from_str(asked[n].body.as_deref().unwrap()).unwrap();
    body.pointer("/context/user/onBehalfOfUser").and_then(serde_json::Value::as_str).map(String::from)
}

/// The account's channels are listed, its own first; one chosen is served from then on, and still is once
/// the profile opens again, until the account's own is chosen again.
#[test]
fn a_channel_chosen_is_served() {
    let mut yt = signed_in(30, vec![answer(200, "accounts_list", &[]), answer(200, "library_playlists", &[]), nothing_added()]);
    let picture = |p: &str| Some(format!("https://yt3.ggpht.com/{p}=w{{size}}-h{{size}}-p-l90-rj"));
    assert_eq!(listed(&mut yt), [("Ada".into(), Some("@ada".into()), picture("ada"), true), ("Ada's covers".into(), Some("@adacovers".into()), picture("covers"), false)]);
    yt.choose_identity(1).unwrap();
    yt.read(Request::Playlists).unwrap();
    assert_eq!(urls(&yt), ["https://www.youtube.com/youtubei/v1/account/accounts_list", BROWSE, WEB_BROWSE]);
    assert_eq!(served_as(&yt, 1).as_deref(), Some("100000000000000000001"));

    let store = yt.host.store.lock().unwrap().clone();
    let mut again = opened(store, vec![answer(200, "library_playlists", &[]), nothing_added(), answer(200, "accounts_list", &[]), answer(200, "library_playlists", &[]), nothing_added()]);
    again.read(Request::Playlists).unwrap();
    assert_eq!(served_as(&again, 0).as_deref(), Some("100000000000000000001"), "kept for the profile");
    assert_eq!(listed(&mut again).iter().map(|c| c.3).collect::<Vec<_>>(), [false, true]);
    again.choose_identity(0).unwrap();
    again.read(Request::Playlists).unwrap();
    assert_eq!(served_as(&again, 3), None, "the account's own");
}

/// The account's picture is the channel served now's, the channels listed once for it.
#[test]
fn the_picture_is_the_channel_served() {
    let mut yt = signed_in(30, vec![answer(200, "accounts_list", &[])]);
    let picture = |p: &str| Some(format!("https://yt3.ggpht.com/{p}=w{{size}}-h{{size}}-p-l90-rj"));
    assert_eq!(yt.account_picture(), picture("ada"));
    assert_eq!(yt.account_id().as_deref(), Some("100000000000000000002"));
    yt.choose_identity(1).unwrap();
    assert_eq!(yt.account_picture(), picture("covers"));
    assert_eq!(urls(&yt), ["https://www.youtube.com/youtubei/v1/account/accounts_list"]);
}

/// Signed out, the channel chosen is forgotten and none are listed.
#[test]
fn signing_out_forgets_the_channel() {
    let mut yt = signed_in(30, vec![answer(200, "accounts_list", &[])]);
    yt.identities().unwrap();
    yt.choose_identity(1).unwrap();
    yt.sign_out();
    assert!(channel::chosen(&yt.host, "yt").is_none());
    assert!(yt.identities().unwrap().is_empty());
    assert_eq!(yt.account_picture(), None);
}

/// A song is shared as its video on YouTube Music.
#[test]
fn a_song_is_shared_as_its_video() {
    let link = MANIFEST.song_link.unwrap();
    let s = song(yt::Song { video_id: "dQw4w9WgXcQ".into(), title: "T".into(), ..Default::default() }).unwrap();
    let rest = s.id.strip_prefix(link.ids).unwrap();
    assert_eq!(link.url.replace("{id}", rest), "https://music.youtube.com/watch?v=dQw4w9WgXcQ");
}

/// YouTube draws a mix's art anew for each answer: a playlist's page shows the art its card showed.
#[test]
fn a_playlist_page_keeps_its_cards_art() {
    let mut yt = signed_in(30, vec![answer(200, "library_playlists", &[]), nothing_added(), answer(200, "playlist", &[]), answer(200, "playlist", &[])]);
    let Page::Playlists(cards) = yt.read(Request::Playlists).unwrap() else { panic!() };
    let card = cards.iter().find(|p| p.cover.is_some()).unwrap();
    let Page::Playlist(unseen) = yt.read(Request::Playlist("yt-VLunseen".into())).unwrap() else { panic!() };
    assert_ne!(unseen.playlist.cover, card.cover, "the page's own art differs");
    let Page::Playlist(page) = yt.read(Request::Playlist(card.id.clone())).unwrap() else { panic!() };
    assert_eq!(page.playlist.cover, card.cover);
}

/// YouTube lists a playlist made, named or deleted here some seconds late: its lists show the change
/// meanwhile.
#[test]
fn playlists_show_the_changes_made_here_at_once() {
    let said = |body: &str| yt::Response { status: 200, body: body.as_bytes().to_vec(), set_cookies: Vec::new() };
    let done = || said(r#"{"status":"STATUS_SUCCEEDED"}"#);
    let lists = || answer(200, "library_playlists", &[]);
    let mut yt = signed_in(30, vec![said(r#"{"playlistId":"PL1"}"#), done(), said("{}"), lists(), nothing_added(), answer(200, "playlist", &[])]);
    let own = "yt-VLOLAK5uy_lNVBcjNtiCwq-n95uoxJ-Gd4vsfMkyZNs";
    yt.write(Change::CreatePlaylist(("Mine".into(), vec!["yt-v1".into(), "yt-v2".into()]))).unwrap();
    yt.write(Change::RenamePlaylist((own.into(), "Ours".into()))).unwrap();
    yt.write(Change::DeletePlaylist("yt-VLLM".into())).unwrap();
    let Page::Playlists(v) = yt.read(Request::Playlists).unwrap() else { panic!() };
    let shown: Vec<_> = v.iter().map(|p| (p.id.as_str(), p.name.as_str(), p.song_count)).collect();
    assert_eq!(shown[0], ("yt-VLPL1", "Mine", Some(2)));
    assert_eq!((shown[1].0, shown[1].1), (own, "Ours"));
    assert_eq!(v.len(), 2, "the liked songs' list is gone");
    let Page::Playlist(page) = yt.read(Request::Playlist(own.into())).unwrap() else { panic!() };
    assert_eq!(page.playlist.name, "Ours");
}

/// A change YouTube shows, or one older than a minute, is no longer laid over its lists.
#[test]
fn changes_go_once_youtube_shows_them() {
    let listed = |id: &str, title: &str| yt::Playlist { id: id.into(), title: title.into(), ..Default::default() };
    let t0 = Instant::now();
    let mut w = Written::default();
    w.keep(Edit::Named { id: "VL1".into(), title: "New".into() }, t0);
    w.keep(Edit::Gone("VL2".into()), t0);
    let caught_up = w.lists(vec![listed("VL1", "New"), listed("VL2", "Gone")], t0);
    assert_eq!(caught_up.len(), 1);
    assert_eq!(w.0.len(), 1, "only the deletion YouTube doesn't show yet stays");
    assert_eq!(w.lists(vec![listed("VL2", "Gone")], t0 + WRITTEN).len(), 1, "a minute on, YouTube's list stands");
    assert!(w.0.is_empty());
}

/// The account's id is its channel list's, asked once and kept with the session; signed out there is none.
#[test]
fn the_account_is_named_by_its_id_once_asked() {
    let mut yt = signed_in(30, vec![answer(200, "accounts_list", &[])]);
    assert_eq!(yt.account_id().as_deref(), Some("100000000000000000002"));
    assert_eq!(yt.account_id().as_deref(), Some("100000000000000000002"), "kept");
    assert!(yt.account_picture().is_some());
    assert_eq!(urls(&yt), ["https://www.youtube.com/youtubei/v1/account/accounts_list"]);
    let store = yt.host.store.lock().unwrap().clone();
    assert_eq!(opened(store, Vec::new()).account_id().as_deref(), Some("100000000000000000002"), "kept with the session");
    let mut out = youtube(vec![answer(200, "accounts_list", &[])]);
    assert_eq!(out.account_id(), None);
    assert!(urls(&out).is_empty());
}

/// Favorites and the three library lists ask for the same metadata. Only Favorites needs liked songs.
#[test]
fn the_library_and_favorites_share_each_list_once_in_either_order() {
    let sections = || ["library_albums", "library_artists", "library_playlists", "youtube_library_playlists"];
    let albums = || Request::Albums((AlbumSort::Newest, 60, 0));
    for favorites_first in [true, false] {
        let mut replies = sections().to_vec();
        replies.insert(if favorites_first { 0 } else { 4 }, "playlist");
        replies.extend(["library_albums", ""]);
        let mut yt = signed_in(30, replies.into_iter().map(|name| answer(200, name, &[])).collect());
        let mut reads = vec![albums(), Request::Artists, Request::Playlists];
        reads.insert(if favorites_first { 0 } else { 3 }, Request::Starred);
        for read in reads {
            match yt.read(read).unwrap() {
                Page::Albums(v) => assert_eq!(v.len(), 2),
                Page::Artists(v) => assert_eq!(v.len(), 2),
                Page::Playlists(v) => assert!(v.len() == 5 && v.iter().any(|p| p.owner.is_none())),
                Page::Found(v) => assert_eq!((v.songs.len(), v.albums.len(), v.artists.len(), v.playlists.len()), (3, 2, 2, 3)),
                _ => panic!(),
            }
        }
        assert_eq!(asked(&yt), 5, "favorites first: {favorites_first}");
        assert!(matches!(yt.read(albums()), Ok(Page::Albums(v)) if v.len() == 2));
        assert!(matches!(yt.read(albums()), Ok(Page::Albums(v)) if v.is_empty()));
        assert_eq!(asked(&yt), 7, "an explicit refresh always asks again");
    }
}

#[test]
fn the_library_retries_failed_playlists_and_forgets_lists_after_edits_and_channel_changes() {
    for switch_channel in [false, true] {
        let mut yt = signed_in(30, vec![
            answer(200, "playlist", &[]), answer(200, "library_albums", &[]), answer(200, "library_artists", &[]),
            answer(500, "", &[]), nothing_added(), answer(200, "library_playlists", &[]), nothing_added(),
            answer(200, if switch_channel { "accounts_list" } else { "" }, &[]), answer(200, "", &[]),
        ]);
        assert!(matches!(yt.read(Request::Starred), Ok(Page::Found(v)) if v.playlists.is_empty() && v.artists.len() == 2));
        assert!(matches!(yt.read(Request::Playlists), Ok(Page::Playlists(v)) if v.len() == 2));
        if switch_channel {
            yt.identities().unwrap();
            yt.choose_identity(1).unwrap();
        } else {
            yt.write(Change::Star((StarKind::Song, "yt-v1".into(), true))).unwrap();
        }
        assert!(matches!(yt.read(Request::Artists), Ok(Page::Artists(v)) if v.is_empty()));
        assert_eq!(asked(&yt), 9);
    }
}

#[test]
fn a_working_player_pair_survives_reopening_only_its_own_profile() {
    let bot = response(r#"{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in to confirm you’re not a bot"}}"#);
    let mut yt = signed_in(0, vec![premium_lite(), bot, own_audio(), own_audio(), own_audio(), own_audio()]);
    yt.open.api.set_visitor(Some("known".into()));
    yt.host.cache_player(Some(br#"[24680001,"unused by plain URLs"]"#));
    yt.source("yt-one".into(), None, StreamUse::Playback).unwrap();
    let remembered = yt.host.get("yt/paired-until").unwrap();
    yt.open(profile("yt"));
    yt.source("yt-two".into(), None, StreamUse::Playback).unwrap();
    assert_eq!(asked(&yt), 6);
    assert_eq!(yt.host.get("yt/paired-until"), Some(remembered));
    assert_eq!((4..6).map(|i| header(&yt, i, "X-YouTube-Client-Name").unwrap()).collect::<Vec<_>>(), ["67", "7"]);
    yt.sign_out();
    assert!(yt.host.get("yt/paired-until").is_none());
}
