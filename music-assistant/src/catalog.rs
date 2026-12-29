pub(crate) mod item;
#[cfg(test)]
mod tests;
mod write;

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use nori_plugin_sdk::provider::{AlbumSort, Page, Request};
use nori_plugin_sdk::types::{AlbumPage, ArtistAbout, ArtistPage, Error, ErrorKind, Found, PlaylistPage};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{error, Api};
use item::{album, artist, cover, playlist, song, text};

#[derive(Deserialize, PartialEq, Eq)]
struct Source {
    instance_id: String,
    domain: String,
    available: Option<bool>,
}

#[derive(Default)]
pub(crate) struct Catalog {
    sources: Vec<Source>,
    fetched: Option<Instant>,
    // Each shelf and its expanded grid may have a different page size. Only a
    // filtered page needs to translate the next visible offset to a server offset.
    offsets: BTreeMap<Listing, (u32, u32)>,
    playlist: Option<write::Displayed>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Listing {
    kind: &'static str,
    order: &'static str,
    favorites: bool,
    size: u32,
}

impl Listing {
    fn new(kind: &'static str, size: u32) -> Self {
        Self { kind, order: "sort_name", favorites: false, size }
    }

    fn albums(sort: AlbumSort, size: u32) -> Self {
        let order = match sort {
            AlbumSort::Recent => "last_played_desc",
            AlbumSort::Frequent => "play_count_desc",
            AlbumSort::Newest => "timestamp_added_desc",
            AlbumSort::Random => "random",
            AlbumSort::Starred | AlbumSort::Alphabetical => "sort_name",
        };
        Self { kind: "album", order, favorites: sort == AlbumSort::Starred, size }
    }
}

fn invalid() -> Error {
    error(ErrorKind::Parse, "Invalid Music Assistant catalog response")
}

fn rows(value: &Value) -> Result<&[Value], Error> {
    value.as_array().map(Vec::as_slice).ok_or_else(invalid)
}

fn valid(item: &Value, kind: &str) -> bool {
    item["media_type"] == kind && text(&item["uri"]).is_some() && text(&item["name"]).is_some()
}

fn get(api: &impl Api, uri: &str, kind: &str) -> Result<Value, Error> {
    let item = api.command("music/item_by_uri", json!({"uri": uri}))?;
    if valid(&item, kind) && text(&item["provider"]).is_some() && text(&item["item_id"]).is_some() {
        Ok(item)
    } else {
        Err(invalid())
    }
}

// MA's item_id can itself contain slashes and escaped delimiters. Use the
// provider's own identifiers for detail requests and preserve the URI for play.
fn related(api: &impl Api, item: &Value, command: &str, limit: u32) -> Result<Value, Error> {
    api.command(
        command,
        json!({
            "item_id": item["item_id"], "provider_instance_id_or_domain": item["provider"],
            "limit": limit,
        }),
    )
}

impl Catalog {
    fn refresh(&mut self, api: &impl Api) -> Result<(), Error> {
        // Opening Home requests several shelves together. Share one visibility
        // lookup across the burst and refresh on demand, without a timer.
        if self.fetched.is_some_and(|at| at.elapsed() < Duration::from_secs(30)) {
            return Ok(());
        }
        let mut sources: Vec<Source> = serde_json::from_value(api.command("providers", json!({"provider_type":"music"}))?).map_err(|_| invalid())?;
        sources.retain(|p| p.available != Some(false) && !p.instance_id.is_empty());
        sources.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        if sources != self.sources {
            self.sources = sources;
            self.offsets.clear();
        }
        self.fetched = Some(Instant::now());
        Ok(())
    }

    fn available(&self, item: &Value) -> bool {
        if item["available"] == false || (item["media_type"] == "track" && item["is_playable"] == false) {
            return false;
        }
        if let Some(mappings) = item["provider_mappings"].as_array().filter(|v| !v.is_empty()) {
            return mappings.iter().any(|m| m["available"] != false && self.sources.iter().any(|p| m["provider_instance"] == p.instance_id));
        }
        item["provider"] == "library" || self.sources.iter().any(|p| item["provider"] == p.instance_id || item["provider"] == p.domain)
    }

    fn visible(&self, item: &Value, kind: &str) -> bool {
        valid(item, kind) && self.available(item)
    }

    fn library<T>(&mut self, api: &impl Api, listing: Listing, offset: u32, map: fn(&str, &Value) -> T) -> Result<Vec<T>, Error> {
        let mut result = Vec::new();
        let mut raw = self.offsets.get(&listing).filter(|(next, _)| *next == offset).map_or(offset, |(_, raw)| *raw);
        let mut args = json!({
            "order_by": listing.order,
            "reachable_via": self.sources.iter().map(|p| &p.instance_id).collect::<Vec<_>>(),
        });
        if listing.favorites {
            args["favorite"] = json!(true);
        }
        let command = format!("music/{}s/library_items", listing.kind);
        let mut last = None;
        while result.len() < listing.size as usize {
            let count = listing.size.min(200) as usize;
            args["limit"] = json!(count);
            args["offset"] = json!(raw);
            let page = api.command(&command, args.clone())?;
            let items = rows(&page)?;
            if let Some(first) = items.first() {
                let uri = text(&first["uri"]).ok_or_else(invalid)?;
                // A server or reverse proxy ignoring offset must not trap a
                // request for a whole library in an endless loop.
                if last.as_deref() == Some(uri) {
                    return Err(invalid());
                }
                last = Some(uri.to_owned());
            }
            for item in items {
                raw = raw.checked_add(1).ok_or_else(invalid)?;
                if self.visible(item, listing.kind) {
                    result.push(map(api.base(), item));
                    if result.len() == listing.size as usize {
                        break;
                    }
                }
            }
            if items.len() < count || listing.order == "random" {
                break;
            }
        }
        self.offsets.remove(&listing);
        let next = offset.checked_add(result.len() as u32).ok_or_else(invalid)?;
        if next != raw && result.len() == listing.size as usize && listing.order != "random" {
            self.offsets.insert(listing, (next, raw));
        }
        Ok(result)
    }

    fn select<T>(&self, api: &impl Api, value: &Value, kind: &str, limit: u32, map: fn(&str, &Value) -> T) -> Result<Vec<T>, Error> {
        Ok(rows(value)?.iter().filter(|item| self.visible(item, kind)).take(limit as usize).map(|item| map(api.base(), item)).collect())
    }

    fn search(&self, api: &impl Api, query: String, songs: u32, albums: u32, artists: u32) -> Result<Found, Error> {
        let limit = songs.max(albums).max(artists);
        let requested = [("track", songs), ("album", albums), ("artist", artists), ("playlist", songs)];
        let types: Vec<_> = requested.iter().filter(|(_, n)| *n > 0).map(|(kind, _)| *kind).collect();
        let result = api.command("music/search", json!({"search_query":query, "media_types":types, "limit":limit}))?;
        let fields = result.as_object().ok_or_else(invalid)?;
        let empty = json!([]);
        let list = |name| fields.get(name).unwrap_or(&empty);
        Ok(Found {
            songs: self.select(api, list("tracks"), "track", songs, song)?,
            albums: self.select(api, list("albums"), "album", albums, album)?,
            artists: self.select(api, list("artists"), "artist", artists, artist)?,
            playlists: self.select(api, list("playlists"), "playlist", songs, playlist)?,
        })
    }

    pub(crate) fn read(&mut self, api: &impl Api, request: Request) -> Result<Page, Error> {
        match &request {
            Request::Search((query, s, a, r)) if query.trim().is_empty() || *s.max(a).max(r) == 0 => {
                return Ok(Page::Found(Found { songs: vec![], albums: vec![], artists: vec![], playlists: vec![] }));
            }
            Request::SimilarSongs((_, 0)) | Request::Songs((0, _)) => return Ok(Page::Songs(vec![])),
            Request::Albums((_, 0, _)) => return Ok(Page::Albums(vec![])),
            Request::HomeFeed => return Ok(Page::None),
            _ => {}
        }
        self.refresh(api)?;
        let all = |kind, favorites| Listing { favorites, ..Listing::new(kind, u32::MAX) };
        let detail = |uri: &str, kind| {
            let item = get(api, uri, kind)?;
            if !self.available(&item) {
                return Err(error(ErrorKind::NotFound, "Music Assistant item is unavailable"));
            }
            Ok(item)
        };
        let base = api.base();
        Ok(match request {
            Request::Search((query, s, a, r)) => Page::Found(self.search(api, query, s, a, r)?),
            Request::Songs((count, offset)) => Page::Songs(self.library(api, Listing::new("track", count), offset, song)?),
            Request::Albums((sort, count, offset)) => Page::Albums(self.library(api, Listing::albums(sort, count), offset, album)?),
            Request::Artists => Page::Artists(self.library(api, all("artist", false), 0, artist)?),
            Request::Playlists => Page::Playlists(self.library(api, all("playlist", false), 0, playlist)?),
            Request::Starred => Page::Found(Found {
                songs: self.library(api, all("track", true), 0, song)?,
                albums: self.library(api, all("album", true), 0, album)?,
                artists: self.library(api, all("artist", true), 0, artist)?,
                playlists: self.library(api, all("playlist", true), 0, playlist)?,
            }),
            Request::Song(uri) => Page::OneSong(Some(song(base, &detail(&uri, "track")?))),
            Request::SimilarSongs((uri, count)) => {
                let item = detail(&uri, "track")?;
                let list = related(api, &item, "music/tracks/similar_tracks", count)?;
                Page::Songs(self.select(api, &list, "track", count, song)?)
            }
            Request::Album(uri) => {
                let item = detail(&uri, "album")?;
                let list = related(api, &item, "music/albums/album_tracks", 0)?;
                let songs = self.select(api, &list, "track", u32::MAX, song)?;
                let mut album = album(base, &item);
                album.song_count = songs.len() as u32;
                album.duration = songs.iter().fold(0u32, |total, s| total.saturating_add(s.duration));
                Page::Album(AlbumPage { album, songs })
            }
            Request::Artist(uri) => {
                let item = detail(&uri, "artist")?;
                let releases = related(api, &item, "music/artists/artist_albums", 0)?;
                let albums = self.select(api, &releases, "album", u32::MAX, album)?;
                let tracks = related(api, &item, "music/artists/artist_tracks", 50)?;
                let top_songs = self.select(api, &tracks, "track", 50, song)?;
                Page::Artist(ArtistPage { artist: artist(base, &item), albums, top_songs })
            }
            Request::ArtistAbout(uri) => {
                let item = detail(&uri, "artist")?;
                Page::About(ArtistAbout { biography: text(&item["metadata"]["description"]).map(String::from), image_url: cover(base, &item), similar: vec![] })
            }
            Request::Playlist(uri) => {
                let item = detail(&uri, "playlist")?;
                let tracks = related(api, &item, "music/playlists/playlist_tracks", 0)?;
                let visible = rows(&tracks)?.iter().filter(|row| self.visible(row, "track"));
                let songs: Vec<_> = visible.clone().map(|row| song(base, row)).collect();
                self.playlist = (item["is_editable"] == true).then(|| write::Displayed::new(uri, visible));
                let mut playlist = playlist(base, &item);
                playlist.song_count = Some(songs.len() as u32);
                playlist.duration = songs.iter().fold(0u32, |total, s| total.saturating_add(s.duration));
                Page::Playlist(PlaylistPage { playlist, songs })
            }
            Request::HomeFeed => Page::None,
        })
    }
}
