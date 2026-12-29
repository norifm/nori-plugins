use std::cell::RefCell;
use std::collections::VecDeque;

use nori_plugin_sdk::provider::{Change, StarKind};
use nori_plugin_sdk::types::Explicit;

use super::*;

struct Server {
    responses: RefCell<VecDeque<(&'static str, Value)>>,
    calls: RefCell<Vec<Value>>,
}

impl Server {
    fn new(responses: impl IntoIterator<Item = (&'static str, Value)>) -> Self {
        Self { responses: RefCell::new(responses.into_iter().collect()), calls: RefCell::new(Vec::new()) }
    }
}

impl Api for Server {
    fn base(&self) -> &str {
        "https://home.example/ma"
    }

    fn command(&self, command: &str, args: Value) -> Result<Value, Error> {
        if command == "providers" {
            assert_eq!(args, json!({"provider_type":"music"}));
            return Ok(json!([
                {"instance_id":"local--1","domain":"local"},
                {"instance_id":"local--2","domain":"local","available":false}
            ]));
        }
        let (expected, answer) = self.responses.borrow_mut().pop_front().expect("unexpected command");
        assert_eq!(command, expected);
        self.calls.borrow_mut().push(args);
        Ok(answer)
    }
}

fn item(kind: &str, id: u32) -> Value {
    json!({"provider":"library","item_id":id.to_string(),"uri":format!("library://{kind}/{id}"),"media_type":kind,"name":format!("Item {id}")})
}

#[test]
fn search_keeps_reachable_sources_and_proxy_prefix_and_respects_each_limit() {
    let image = "a".repeat(64);
    let mut track = item("track", 1);
    track["provider_mappings"] = json!([{"provider_instance":"local--2"},{"provider_instance":"local--1","in_library":false}]);
    track["artists"] = json!([{"name":"First","uri":"library://artist/2"},{"name":"Second"}]);
    track["album"] = json!({"name":"Album","year":"2019","image":{"proxy_id":image}});
    track["duration"] = json!(245.8);
    track["track_number"] = json!("17");
    track["disc_number"] = json!(-5);
    track["metadata"] = json!({"explicit":false, "genres":["Ambient"], "images":[{"proxy_id":"../../admin","path":"file:///bad","remotely_accessible":true}]});
    track["audio_metadata"] = json!({"bpm":120.4});
    let mut disabled = item("track", 2);
    disabled["provider_mappings"] = json!([{"provider_instance":"local--2"}]);
    let mut summary = item("track", 3);
    summary["provider_mappings"] = json!([]);
    let api = Server::new([(
        "music/search",
        json!({
            "tracks":[disabled, track, summary, item("track",4)], "albums":[item("album",1)],"playlists":[item("playlist",2)]
        }),
    )]);
    let Page::Found(result) = Catalog::default().read(&api, Request::Search(("Find".into(), 2, 0, 3))).unwrap() else { panic!() };
    assert_eq!(api.calls.borrow()[0], json!({"search_query":"Find","media_types":["track","artist","playlist"],"limit":3}));
    assert!(result.albums.is_empty());
    assert_eq!(result.playlists.len(), 1);
    assert_eq!(result.songs.len(), 2);
    assert_eq!(result.songs[1].id, "library://track/3");
    let song = &result.songs[0];
    assert_eq!(song.artist, "First, Second");
    assert_eq!(song.artist_id.as_deref(), Some("library://artist/2"));
    assert_eq!(song.cover, Some(format!("{}/imageproxy/{image}?size={{size}}", api.base())));
    assert_eq!((song.duration, song.year, song.track, song.disc, song.bpm), (245, 2019, 17, 0, 120));
    assert_eq!(song.explicit, Explicit::Clean);
    assert_eq!(song.genre.as_deref(), Some("Ambient"));
}

#[test]
fn filtered_page_does_not_repeat_the_last_song_when_another_shelf_opens() {
    let command = "music/tracks/library_items";
    let mut missing = item("track", 1);
    missing["available"] = json!(false);
    let api = Server::new([
        (command, json!([missing, item("track", 2)])),
        (command, json!([item("track", 3), item("track", 4)])),
        (command, json!([item("track", 2)])),
        (command, json!([item("track", 4)])),
    ]);
    let mut catalog = Catalog::default();
    let mut read = |size, offset| {
        let Page::Songs(songs) = catalog.read(&api, Request::Songs((size, offset))).unwrap() else { panic!() };
        songs.into_iter().map(|s| s.id).collect::<Vec<_>>()
    };
    assert_eq!(read(2, 0), ["library://track/2", "library://track/3"]);
    assert_eq!(read(1, 0), ["library://track/2"]);
    assert_eq!(read(2, 2), ["library://track/4"]);
    let calls = api.calls.borrow();
    assert_eq!(calls[3]["offset"], 3);
    assert_eq!(calls[3]["reachable_via"], json!(["local--1"]));
}

#[test]
fn item_details_use_wire_ids_even_when_the_uri_is_an_alias() {
    let mut record = item("album", 4);
    record["item_id"] = json!("prefix/song%2F#4 + π");
    record["provider"] = json!("local--1");
    let api = Server::new([("music/item_by_uri", record), ("music/albums/album_tracks", json!([item("track", 5)]))]);
    let Page::Album(page) = Catalog::default().read(&api, Request::Album("alias".into())).unwrap() else { panic!() };
    assert_eq!(page.album.song_count, 1);
    assert_eq!(api.calls.borrow()[1], json!({"provider_instance_id_or_domain":"local--1","item_id":"prefix/song%2F#4 + π","limit":0}));
}

#[test]
fn unliking_a_provider_track_resolves_its_library_identity_without_marking_it_disliked() {
    let api = Server::new([("music/favorites/add_item", Value::Null), ("music/item_by_uri", item("track", 74)), ("music/favorites/remove_item", Value::Null)]);
    let mut catalog = Catalog::default();
    for on in [true, false] {
        catalog.write(&api, Change::Star((StarKind::Song, "local--1://track/33".into(), on))).unwrap();
    }
    let calls = api.calls.borrow();
    assert_eq!(calls[0], json!({"item":"local--1://track/33"}));
    assert_eq!(calls[2], json!({"library_item_id":"74","media_type":"track"}));
}

#[test]
fn remove_maps_visible_duplicates_back_to_their_own_position_and_rejects_stale_rows() {
    let mut playlist = item("playlist", 15);
    playlist["is_editable"] = json!(true);
    let mut tracks = json!([item("radio", 3), item("track", 7), item("track", 9), item("track", 7)]);
    for (index, row) in tracks.as_array_mut().unwrap().iter_mut().enumerate() {
        row["position"] = json!(index + 1);
    }
    tracks[2]["available"] = json!(false);
    let mut changed = tracks.clone();
    changed[3]["uri"] = json!("library://track/27");
    let api = Server::new([
        ("music/item_by_uri", playlist.clone()),
        ("music/playlists/playlist_tracks", tracks.clone()),
        ("music/item_by_uri", playlist.clone()),
        ("music/playlists/playlist_tracks", changed),
        ("music/item_by_uri", playlist),
        ("music/playlists/playlist_tracks", tracks),
        ("music/playlists/remove_playlist_tracks", Value::Null),
    ]);
    let uri = "library://playlist/15";
    let mut catalog = Catalog::default();
    let Page::Playlist(page) = catalog.read(&api, Request::Playlist(uri.into())).unwrap() else { panic!() };
    assert_eq!(page.playlist.song_count, Some(2));
    assert_eq!(page.songs[0].id, page.songs[1].id);
    let order: Vec<_> = page.songs.into_iter().map(|s| s.id).collect();
    assert_eq!(catalog.remove(&api, uri, &order, 1).unwrap_err().kind, ErrorKind::Refused);
    catalog.remove(&api, uri, &order, 1).unwrap();
    assert_eq!(api.calls.borrow()[6], json!({"db_playlist_id":"15","positions_to_remove":[4],"uris":["library://track/7"]}));
    assert_eq!(catalog.remove(&api, uri, &order, 1).unwrap_err().kind, ErrorKind::Refused);
}

#[test]
fn creating_a_playlist_appends_in_order_and_read_only_playlists_reject_edits() {
    let api = Server::new([
        ("music/playlists/create_playlist", item("playlist", 32)),
        ("music/playlists/add_playlist_tracks", Value::Null),
        ("music/item_by_uri", item("playlist", 19)),
    ]);
    let mut catalog = Catalog::default();
    let songs = vec!["library://track/7".to_owned(), "library://track/2".to_owned()];
    catalog.write(&api, Change::CreatePlaylist(("Sunday".into(), songs.clone()))).unwrap();
    assert_eq!(api.calls.borrow()[1], json!({"db_playlist_id":"32", "uris":songs}));
    assert_eq!(catalog.write(&api, Change::DeletePlaylist("library://playlist/19".into())).unwrap_err().kind, ErrorKind::Refused);
}

#[test]
fn malformed_lists_and_repeating_pages_are_rejected() {
    let artists: Vec<_> = (0..200).map(|id| item("artist", id)).collect();
    let api = Server::new([
        ("music/playlists/library_items", json!({"error":"bad reply"})),
        ("music/artists/library_items", json!(artists)),
        ("music/artists/library_items", json!(artists)),
    ]);
    let mut catalog = Catalog::default();
    assert_eq!(catalog.read(&api, Request::Playlists).unwrap_err().kind, ErrorKind::Parse);
    assert_eq!(catalog.read(&api, Request::Artists).unwrap_err().kind, ErrorKind::Parse);
}

#[test]
fn empty_requests_skip_the_network_and_adjacent_shelves_share_source_discovery() {
    #[derive(Default)]
    struct Home(std::cell::Cell<u32>);
    impl Api for Home {
        fn base(&self) -> &str {
            "https://home.example"
        }
        fn command(&self, command: &str, args: Value) -> Result<Value, Error> {
            if command == "providers" {
                self.0.set(self.0.get() + 1);
                return Ok(json!([{"instance_id":"local--1","domain":"local"}]));
            }
            assert_eq!(command, "music/albums/library_items");
            assert_eq!(args["limit"], 12);
            assert_eq!(args["favorite"], true);
            Ok(json!([]))
        }
    }

    let api = Home::default();
    let mut catalog = Catalog::default();
    catalog.read(&api, Request::Search(("  ".into(), 5, 5, 5))).unwrap();
    catalog.read(&api, Request::Songs((0, 0))).unwrap();
    catalog.read(&api, Request::SimilarSongs(("ignored".into(), 0))).unwrap();
    assert_eq!(api.0.get(), 0);
    for _ in 0..2 {
        catalog.read(&api, Request::Albums((AlbumSort::Starred, 12, 0))).unwrap();
    }
    assert_eq!(api.0.get(), 1);
}

#[test]
fn a_read_only_playlist_keeps_no_removal_index() {
    let api = Server::new([("music/item_by_uri", item("playlist", 19)), ("music/playlists/playlist_tracks", json!([item("track", 5)]))]);
    let mut catalog = Catalog::default();
    let Page::Playlist(page) = catalog.read(&api, Request::Playlist("library://playlist/19".into())).unwrap() else { panic!() };
    assert_eq!(page.songs.len(), 1);
    assert!(catalog.playlist.is_none());
}

#[test]
fn a_background_read_cannot_retarget_a_visible_playlist_edit() {
    let mut playlist = item("playlist", 15);
    playlist["is_editable"] = json!(true);
    let tracks = |ids: &[u32]| ids.iter().enumerate().map(|(i, &id)| {
        let mut row = item("track", id);
        row["position"] = json!(i + 1);
        row
    }).collect::<Vec<_>>();
    let new = json!(tracks(&[9, 1, 2]));
    let api = Server::new([
        ("music/item_by_uri", playlist.clone()),
        ("music/playlists/playlist_tracks", json!(tracks(&[1, 2]))),
        ("music/item_by_uri", playlist.clone()),
        ("music/playlists/playlist_tracks", new.clone()),
        ("music/item_by_uri", playlist),
        ("music/playlists/playlist_tracks", new),
        ("music/playlists/remove_playlist_tracks", Value::Null),
    ]);
    let uri = "library://playlist/15";
    let mut catalog = Catalog::default();
    let Page::Playlist(page) = catalog.read(&api, Request::Playlist(uri.into())).unwrap() else { panic!() };
    let order: Vec<_> = page.songs.into_iter().map(|s| s.id).collect();
    catalog.read(&api, Request::Playlist(uri.into())).unwrap();
    assert_eq!(order[1], "library://track/2");
    assert_eq!(catalog.remove(&api, uri, &order, 1).unwrap_err().kind, ErrorKind::Refused);
    assert_eq!(catalog.write(&api, Change::RemoveFromPlaylist((uri.into(), 1))).unwrap_err().kind, ErrorKind::Refused);
    assert!(api.calls.borrow().iter().all(|args| args["positions_to_remove"].is_null()));
}
