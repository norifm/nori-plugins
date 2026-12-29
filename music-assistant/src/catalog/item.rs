//! Music Assistant returns both compact library summaries and full media items.
use nori_plugin_sdk::types::{Album, Artist, ArtistRef, Explicit, Playlist, ReleaseKind, Song};
use serde_json::Value;
use url::Url;

pub(super) fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

// Some providers report durations with fractions or use a negative sentinel for missing tags.
fn number(value: &Value) -> Option<u32> {
    let n = value.as_f64().or_else(|| value.as_str()?.parse().ok())?;
    (0.0..=u32::MAX as f64).contains(&n).then_some(n as u32)
}

fn artwork(base: &str, image: &Value) -> Option<String> {
    if let Some(id) = text(&image["proxy_id"]).filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())) {
        return Some(format!("{base}/imageproxy/{id}?size={{size}}"));
    }
    if image["remotely_accessible"] != true {
        return None;
    }
    let url = Url::parse(text(&image["path"])?).ok()?;
    (matches!(url.scheme(), "https" | "http") && url.has_host() && url.username().is_empty() && url.password().is_none()).then(|| url.into())
}

pub(super) fn cover(base: &str, item: &Value) -> Option<String> {
    let images = item["metadata"]["images"].as_array().into_iter().flatten();
    images
        .clone()
        .filter(|image| image["type"] == "thumb")
        .find_map(|image| artwork(base, image))
        .or_else(|| artwork(base, &item["image"]))
        .or_else(|| images.filter(|image| image["type"] != "thumb").find_map(|image| artwork(base, image)))
}

fn artists(item: &Value) -> (String, Option<String>, Vec<ArtistRef>) {
    let credits: Vec<_> = item["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|artist| Some(ArtistRef { name: text(&artist["name"])?.into(), id: text(&artist["uri"]).map(String::from) }))
        .collect();
    let names = credits.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ");
    (names, credits.first().and_then(|a| a.id.clone()), credits)
}

fn genre(item: &Value) -> Option<String> {
    item["metadata"]["genres"].as_array()?.iter().find_map(text).map(String::from)
}

pub(crate) fn song(base: &str, item: &Value) -> Song {
    let (artist, artist_id, artists) = artists(item);
    let release = &item["album"];
    let tags = &item["metadata"];
    Song {
        id: item["uri"].as_str().unwrap_or_default().into(),
        title: item["name"].as_str().unwrap_or_default().into(),
        artist,
        artist_id,
        artists,
        album: text(&release["name"]).unwrap_or_default().into(),
        album_id: text(&release["uri"]).map(String::from),
        cover: cover(base, item).or_else(|| cover(base, release)),
        duration: number(&item["duration"]).unwrap_or_default(),
        track: number(&item["track_number"]).unwrap_or_default(),
        disc: number(&item["disc_number"]).unwrap_or_default(),
        year: number(&item["year"]).filter(|n| *n > 0).or_else(|| number(&release["year"])).unwrap_or_default(),
        genre: genre(item).or_else(|| genre(release)),
        starred: item["favorite"] == true,
        external: false,
        explicit: match tags["explicit"].as_bool() {
            Some(true) => Explicit::Explicit,
            Some(false) => Explicit::Clean,
            None => Explicit::Unknown,
        },
        replay_gain: None,
        bpm: number(&item["audio_metadata"]["bpm"]).unwrap_or_default(),
        rating: 0,
    }
}

pub(super) fn album(base: &str, item: &Value) -> Album {
    let (artist, artist_id, _) = artists(item);
    Album {
        id: item["uri"].as_str().unwrap_or_default().into(),
        name: item["name"].as_str().unwrap_or_default().into(),
        artist,
        artist_id,
        cover: cover(base, item),
        song_count: number(&item["track_count"]).unwrap_or_default(),
        duration: number(&item["duration"]).unwrap_or_default(),
        year: number(&item["year"]).unwrap_or_default(),
        released: None,
        kind: match item["album_type"].as_str().unwrap_or_default() {
            "album" => Some(ReleaseKind::Album),
            "single" => Some(ReleaseKind::Single),
            "ep" => Some(ReleaseKind::Ep),
            "compilation" => Some(ReleaseKind::Compilation),
            "live" => Some(ReleaseKind::Live),
            "soundtrack" => Some(ReleaseKind::Soundtrack),
            "remix" => Some(ReleaseKind::Remix),
            _ => None,
        },
        genre: genre(item),
        starred: item["favorite"] == true,
        external: false,
    }
}

pub(super) fn artist(base: &str, item: &Value) -> Artist {
    Artist {
        id: item["uri"].as_str().unwrap_or_default().into(),
        name: item["name"].as_str().unwrap_or_default().into(),
        cover: cover(base, item),
        image_url: None,
        album_count: number(&item["album_count"]),
        starred: item["favorite"] == true,
        external: false,
    }
}

pub(super) fn playlist(base: &str, item: &Value) -> Playlist {
    Playlist {
        id: item["uri"].as_str().unwrap_or_default().into(),
        name: item["name"].as_str().unwrap_or_default().into(),
        comment: text(&item["metadata"]["description"]).map(String::from),
        owner: text(&item["owner"]).map(String::from),
        song_count: number(&item["track_count"]),
        duration: number(&item["duration"]).unwrap_or_default(),
        cover: cover(base, item),
        starred: (item["is_editable"] != true).then_some(item["favorite"] == true),
    }
}
