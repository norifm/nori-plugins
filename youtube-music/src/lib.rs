//! YouTube Music as a nori provider: innertube-music's answers as nori's records under `yt-` ids, its
//! reads as pages, its library favorites, its songs' stream URLs. Best effort and server-less; signed
//! in or not (account.rs).
//!
//! Live videos are left out: nori plays one as an endless body made a piece at a time, which a
//! `stream-source` cannot say.

mod account;
mod channel;
mod host;
mod library;
mod playback;

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use innertube_music as yt;
use nori_plugin_sdk::provider::{
    AccountState, Change, Field, FieldSpec, Identity, IdentityKind, LibrarySection, Page, Profile, ProfileRules, ProviderInfo, Request, SignInResult, SignInWay, StarKind, StreamSource, StreamUse,
};
use nori_plugin_sdk::types::{Album, AlbumPage, Artist, ArtistAbout, ArtistPage, ArtistRef, Error, ErrorKind, Explicit, Found, Playlist, PlaylistPage, ReleaseKind, Shelf, Song};
use nori_plugin_sdk::{Account, Category, GuestStreams, Listening, Manifest, PlaylistRows, Provider, Row, SignInCopy, SongLink};

use account::Kept;
use host::{block, Host, Nori, Wire};
use playback::Streams;

/// Prefix of every YouTube id in nori (songs, albums, artists, playlists): nori's stream store and
/// cover cache are shared by all profiles.
const ID_PREFIX: &str = "yt-";

/// Songs fetched ahead of the one playing: each costs a player request and a whole download.
const AHEAD: u32 = 1;

/// The account's liked songs, a list YouTube makes: it is changed by liking, not as a playlist.
const LIKED: &str = "VLLM";
/// Who made a playlist that names no one and is not the account's own.
const YOUTUBE: &str = "YouTube Music";
/// The account's list of podcast episodes saved for later, among its playlists.
const EPISODES: &str = "VLSE";

/// nori's id for a YouTube id.
fn id(raw: &str) -> String {
    format!("{ID_PREFIX}{raw}")
}

/// YouTube's id inside nori's `id`; None when it is not a YouTube id.
fn raw_id(id: &str) -> Option<&str> {
    id.strip_prefix(ID_PREFIX).filter(|r| !r.is_empty())
}

/// The YouTube id inside nori's `id`, or a parse error naming it.
fn raw(id: &str) -> Result<&str, Error> {
    raw_id(id).ok_or_else(|| Error { kind: ErrorKind::Parse, detail: format!("{id} is no YouTube id") })
}

/// The YouTube ids of nori's song `ids`.
fn videos(ids: &[String]) -> Result<Vec<String>, Error> {
    ids.iter().map(|id| raw(id).map(str::to_string)).collect()
}

/// A request YouTube Music has nowhere to send.
fn nowhere() -> Error {
    Error { kind: ErrorKind::Unsupported, detail: "YouTube Music has nowhere to send it".into() }
}

fn error(e: yt::Error<Error>) -> Error {
    let (kind, detail) = match e {
        yt::Error::Transport(e) => return e,
        yt::Error::Status(status @ (401 | 403)) => (ErrorKind::Unauthorized, format!("HTTP {status}")),
        yt::Error::Status(404) => (ErrorKind::NotFound, "HTTP 404".into()),
        yt::Error::Status(status) => (ErrorKind::Other, format!("HTTP {status}")),
        yt::Error::Parse(reason) => (ErrorKind::Parse, reason),
        yt::Error::Unplayable(reason) => (ErrorKind::Refused, format!("YouTube will not play it: {reason}")),
        yt::Error::SignedOut => (ErrorKind::Unauthorized, "signed out of YouTube Music".into()),
        yt::Error::Refused => (ErrorKind::Refused, "YouTube Music answered as if signed out".into()),
        yt::Error::Unchanged(status) => (ErrorKind::Refused, format!("YouTube Music left it as it was: {status}")),
    };
    Error { kind, detail }
}

/// Local playback, downloads, radio and history are there signed out; signing in adds the account's
/// library (its albums, artists, songs and playlists) and likes, and plays go into its history.
fn rules(signed_in: bool) -> ProfileRules {
    let mut sections = if signed_in {
        vec![LibrarySection::Albums, LibrarySection::Favorites, LibrarySection::Artists, LibrarySection::Songs, LibrarySection::Playlists]
    } else {
        Vec::new()
    };
    sections.extend([LibrarySection::Downloads, LibrarySection::History]);
    ProfileRules { account: signed_in, downloads: true, radio: true, feed: true, stars: signed_in, scrobbles: signed_in, sections, measures: true, ahead: Some(AHEAD) }
}

/// Song `s`; None for a live stream, which nori cannot play from here.
fn song(s: yt::Song) -> Option<Song> {
    if s.live {
        return None;
    }
    let artists: Vec<ArtistRef> = s.artists.into_iter().map(|a| ArtistRef { id: Some(id(&a.id)), name: a.name }).collect();
    let (album, album_id) = s.album.map_or((String::new(), None), |a| (a.name, Some(id(&a.id))));
    Some(Song {
        id: id(&s.video_id),
        title: s.title,
        artist: s.artist,
        artist_id: artists.first().and_then(|a| a.id.clone()),
        artists,
        album,
        album_id,
        cover: s.thumbnail.as_deref().map(cover),
        duration: s.duration,
        track: s.track,
        disc: 0,
        year: s.year,
        genre: None,
        starred: s.liked,
        external: false,
        explicit: if s.explicit { Explicit::Explicit } else { Explicit::Unknown },
        replay_gain: None,
        bpm: 0,
        rating: 0,
    })
}

fn songs(s: Vec<yt::Song>) -> Vec<Song> {
    s.into_iter().filter_map(song).collect()
}

fn album(a: yt::Album) -> Album {
    Album {
        id: id(&a.id),
        name: a.title,
        artist: a.artist,
        artist_id: a.artists.first().map(|r| id(&r.id)),
        cover: a.thumbnail.as_deref().map(cover),
        song_count: 0,
        duration: 0,
        year: a.year,
        // YouTube Music shows only the year.
        released: None,
        kind: a.release_type.as_deref().and_then(release_kind),
        genre: None,
        starred: false,
        external: false,
    }
}

/// What YouTube Music calls a release ("Single" in "Single • 2026"); an artist's Albums shelf names none.
fn release_kind(name: &str) -> Option<ReleaseKind> {
    match name {
        "Album" => Some(ReleaseKind::Album),
        "EP" => Some(ReleaseKind::Ep),
        "Single" => Some(ReleaseKind::Single),
        _ => None,
    }
}

fn artist(a: yt::Artist) -> Artist {
    Artist { id: id(&a.id), name: a.name, cover: a.thumbnail.as_deref().map(cover), image_url: None, album_count: None, starred: false, external: false }
}

/// A thumbnail as nori's cover: its URL with `{size}` where the pixels go (innertube's sizing).
fn cover(thumbnail: &str) -> String {
    // Sized at a marker, then the marker made nori's placeholder: innertube says how a size is asked.
    const MARK: u32 = 987_654_321;
    yt::thumbnail_url(thumbnail, MARK).replace(&MARK.to_string(), "{size}")
}

/// Only copy rows the caller will see. A live row does not use up a place.
fn first_songs(rows: &[yt::Song], count: u32) -> Vec<Song> {
    rows.iter().filter(|s| !s.live).take(count as usize).cloned().filter_map(song).collect()
}

fn found(r: &yt::SearchResults, songs: u32, albums: u32, artists: u32) -> Found {
    Found {
        songs: first_songs(&r.songs, songs),
        albums: r.albums.iter().take(albums as usize).cloned().map(album).collect(),
        artists: r.artists.iter().take(artists as usize).cloned().map(artist).collect(),
        playlists: r.playlists.iter().cloned().map(|p| playlist(p, &[])).collect(),
    }
}

fn saved_albums(albums: Vec<yt::Album>) -> Vec<Album> {
    albums.into_iter().map(|a| Album { starred: true, ..album(a) }).collect()
}

fn subscriptions(artists: Vec<yt::Artist>) -> Vec<Artist> {
    artists.into_iter().map(|a| Artist { starred: true, ..artist(a) }).collect()
}

fn album_page(p: yt::AlbumPage) -> AlbumPage {
    let songs = songs(p.songs);
    let mut a = album(p.album);
    a.starred = p.saved;
    a.song_count = songs.len() as u32;
    a.duration = songs.iter().map(|s| s.duration).sum();
    AlbumPage { album: a, songs }
}

/// The artist's albums and songs, and the page's about part.
fn artist_page(p: yt::ArtistPage) -> (ArtistPage, ArtistAbout) {
    let about = ArtistAbout {
        biography: p.description,
        image_url: p.artist.thumbnail.as_deref().map(cover),
        similar: p.similar.into_iter().map(artist).collect(),
    };
    let albums: Vec<Album> = p.albums.into_iter().map(album).collect();
    let mut a = artist(p.artist);
    a.starred = p.subscribed;
    a.album_count = Some(albums.len() as u32);
    (ArtistPage { artist: a, albums, top_songs: songs(p.top_songs) }, about)
}

/// Playlist `l`, of which `songs` are shown. One naming no owner is the account's own to nori, which
/// lets it be changed: the liked songs' list, which YouTube makes, names YouTube Music.
fn playlist(l: yt::Playlist, songs: &[Song]) -> Playlist {
    let made = (l.id == LIKED).then(|| YOUTUBE.to_string());
    Playlist {
        id: id(&l.id),
        name: l.title,
        comment: l.description,
        owner: l.author.or(made),
        // Unknown until opened where YouTube does not count it (Liked Music): nori says no count rather than 0.
        song_count: l.song_count.or((!songs.is_empty()).then_some(songs.len() as u32)),
        duration: songs.iter().map(|s| s.duration).sum(),
        cover: l.thumbnail.as_deref().map(cover),
        starred: None,
    }
}

/// Someone else's playlist the library lists: saved there, so its heart takes it out.
fn saved_playlist(l: yt::Playlist) -> Playlist {
    let saved = !l.own && l.author.is_some();
    let mut p = playlist(l, &[]);
    p.starred = saved.then_some(true);
    p
}

fn playlist_page(p: yt::PlaylistPage) -> PlaylistPage {
    playlist_with(p.playlist, p.saved, songs(p.songs))
}

/// A playlist's page, which says whether it is the account's own: any other names who made it.
fn playlist_with(header: yt::Playlist, saved: Option<bool>, songs: Vec<Song>) -> PlaylistPage {
    let own = header.own;
    let mut playlist = playlist(header, &songs);
    playlist.owner = if own { None } else { playlist.owner.or_else(|| Some(YOUTUBE.to_string())) };
    playlist.starred = if own { None } else { saved };
    PlaylistPage { playlist, songs }
}

/// A feed shelf, its items sorted by kind; none for a shelf of only videos ("Music videos for you"):
/// nori plays music, not videos.
fn shelf(s: yt::Shelf) -> Option<Shelf> {
    if !s.items.is_empty() && s.items.iter().all(|i| matches!(i, yt::Item::Song(s) if s.video)) {
        return None;
    }
    let mut f = Shelf { title: s.title, songs: Vec::new(), albums: Vec::new(), artists: Vec::new(), playlists: Vec::new() };
    for item in s.items {
        match item {
            yt::Item::Song(s) => f.songs.extend(song(s)),
            yt::Item::Album(a) => f.albums.push(album(a)),
            yt::Item::Artist(a) => f.artists.push(artist(a)),
            yt::Item::Playlist(p) => f.playlists.push(playlist(p, &[])),
        }
    }
    Some(f)
}

/// Keep the last few queries as typed, before the screen cuts each list to size.
#[derive(Default)]
struct Recent {
    searches: VecDeque<Search>,
    radio: Option<(String, Instant, Vec<yt::Song>)>,
    /// Complete rows from a page just opened, and direct song lookups.
    tracks: VecDeque<(Instant, yt::Song)>,
}

const RECENT: Duration = Duration::from_secs(60);
const RECENT_TRACKS: usize = 128;

struct Search {
    query: String,
    at: Instant,
    tracks_only: bool,
    results: yt::SearchResults,
}

/// A sparse card still needs the single-song lookup for its duration or credits.
fn complete(s: &yt::Song) -> bool {
    !s.live && !s.video && s.duration > 0 && s.album.is_some() && s.thumbnail.is_some() && !s.artists.is_empty()
}

impl Recent {
    /// Keep a bounded prefix even for a playlist with thousands of songs.
    fn keep_tracks<'a>(&mut self, rows: impl IntoIterator<Item = &'a yt::Song>) {
        let now = Instant::now();
        for row in rows.into_iter().take(RECENT_TRACKS).filter(|s| complete(s)) {
            self.keep_song(row, now);
        }
    }

    fn keep_song(&mut self, row: &yt::Song, now: Instant) {
        if self.tracks.len() == RECENT_TRACKS {
            self.tracks.pop_front();
        }
        self.tracks.push_back((now, row.clone()));
    }

    fn song(&self, video: &str, now: Instant) -> Option<&yt::Song> {
        self.tracks.iter().rev().take_while(|(at, _)| now.duration_since(*at) < RECENT)
            .find_map(|(_, s)| (s.video_id == video).then_some(s))
            .or_else(|| self.radio.as_ref().filter(|(_, at, _)| now.duration_since(*at) < RECENT)
                .and_then(|(_, _, rows)| rows.iter().find(|s| s.video_id == video)))
            .or_else(|| self.searches.iter().rev().filter(|s| now.duration_since(s.at) < RECENT)
                .flat_map(|s| &s.results.songs)
                .find(|s| s.video_id == video && complete(s)))
    }

    fn search(&self, query: &str, tracks_only: bool, now: Instant) -> Option<&yt::SearchResults> {
        self.searches.iter().rev().find(|s| s.query == query && (!s.tracks_only || tracks_only) && now.duration_since(s.at) < RECENT).map(|s| &s.results)
    }
}

/// The profile open: its id, innertube-music's session (the visitor id, the account's cookies), the
/// session as kept, whether an ended one was asked about again, and the streams resolved so far.
#[derive(Default)]
struct Open {
    profile: String,
    api: yt::InnerTube,
    kept: Option<Kept>,
    rechecked: bool,
    /// When a rotation last failed without ending the session; the next waits a whole period.
    rotation_failed: Option<u64>,
    streams: Streams,
    recent: Recent,
    library: library::Library,
    /// The account's channels as last listed, which `choose-identity` picks from.
    channels: Vec<yt::Channel>,
    /// The half of an artist's page not yet handed to nori, which reads the page and its about part
    /// one after the other.
    artist: Option<ArtistHalf>,
    /// The art each playlist's card last showed, by its id: YouTube draws a mix's art anew for every
    /// answer, so its page shows the card's.
    card_art: HashMap<String, String>,
    written: Written,
}

impl Open {
    fn forget_identity(&mut self) {
        self.streams = Streams::default();
        self.written = Written::default();
        self.card_art.clear();
        self.forget_pages();
    }

    fn forget_pages(&mut self) {
        self.recent = Recent::default();
        self.library = library::Library::default();
        self.artist = None;
    }
}

/// Keep the art the cards show, including when revisiting a cached search.
fn keep_art<'a>(art: &mut HashMap<String, String>, cards: impl IntoIterator<Item = &'a yt::Playlist>) {
    art.extend(cards.into_iter().filter_map(|p| Some((p.id.clone(), p.thumbnail.clone()?))));
}

/// The account's playlists as changed here: YouTube lists a new playlist, a new name or a deletion
/// some seconds late, so its answers show each change until they agree with it, or for [`WRITTEN`].
#[derive(Default)]
struct Written(Vec<(Edit, Instant)>);

enum Edit {
    Made(yt::Playlist),
    Named { id: String, title: String },
    Gone(String),
}

/// How long a change to the account's playlists is laid over YouTube's answers that don't show it.
const WRITTEN: Duration = Duration::from_secs(60);

impl Edit {
    /// Whether YouTube's `lists` show this change already.
    fn shown(&self, lists: &[yt::Playlist]) -> bool {
        match self {
            Edit::Made(p) => lists.iter().any(|l| l.id == p.id),
            Edit::Named { id, title } => lists.iter().any(|l| &l.id == id && &l.title == title),
            Edit::Gone(id) => lists.iter().all(|l| &l.id != id),
        }
    }
}

impl Written {
    fn keep(&mut self, edit: Edit, now: Instant) {
        self.0.push((edit, now));
    }

    /// The account's `lists` with the changes YouTube doesn't show yet; those it shows are let go.
    fn lists(&mut self, mut lists: Vec<yt::Playlist>, now: Instant) -> Vec<yt::Playlist> {
        self.0.retain(|(edit, at)| now.duration_since(*at) < WRITTEN && !edit.shown(&lists));
        for (edit, _) in &self.0 {
            match edit {
                Edit::Made(p) => lists.insert(0, p.clone()),
                Edit::Named { id, title } => lists.iter_mut().filter(|l| &l.id == id).for_each(|l| l.title = title.clone()),
                Edit::Gone(id) => lists.retain(|l| &l.id != id),
            }
        }
        lists
    }

    /// The name last given here to playlist `id` (`VL...`), while YouTube may not show it yet.
    fn name(&self, id: &str, now: Instant) -> Option<String> {
        self.0.iter().rev().filter(|(_, at)| now.duration_since(*at) < WRITTEN).find_map(|(edit, _)| match edit {
            Edit::Named { id: named, title } if named == id => Some(title.clone()),
            Edit::Made(p) if p.id == id => Some(p.title.clone()),
            _ => None,
        })
    }
}

/// One browse of artist `id` answers both [`Request::Artist`] and [`Request::ArtistAbout`]: what the one not
/// asked for yet needs, kept from `at` for [`ARTIST_HALF`].
struct ArtistHalf {
    id: String,
    rest: Rest,
    at: Instant,
}

enum Rest {
    About(ArtistAbout),
    /// The page goes on from the browse its about part came with.
    Page(yt::ArtistOverview),
}

/// How long the other half of an artist's page answers its read.
const ARTIST_HALF: Duration = Duration::from_secs(60);

/// The YouTube Music provider, over nori's imports or a test's.
#[derive(Default)]
struct YouTube<H = Nori> {
    host: H,
    open: Open,
}

impl<H: Host + Sync> YouTube<H> {
    /// What is kept of artist `id`'s browse, once: read again, the artist is asked anew.
    fn artist_kept(&mut self, id: &str) -> Option<Rest> {
        self.open.artist.take().filter(|k| k.id == id && k.at.elapsed() < ARTIST_HALF).map(|k| k.rest)
    }

    fn artist_browsed(&mut self, id: &str) -> Result<yt::ArtistOverview, Error> {
        let overview = block(self.open.api.artist_overview(&Wire(&self.host), raw(id)?));
        self.after(overview)
    }

    /// Artist `id`'s page. Its first releases and songs show while the rest are on their way.
    fn artist(&mut self, id: &str) -> Result<ArtistPage, Error> {
        let at = Instant::now();
        let overview = match self.artist_kept(id) {
            Some(Rest::Page(overview)) => overview,
            _ => self.artist_browsed(id)?,
        };
        let part = |p: &yt::ArtistPage| self.host.show_artist(artist_page(p.clone()).0);
        let pages = block(self.open.api.artist_in_parts(&Wire(&self.host), &overview, part));
        let (mut p, channel) = self.after(Ok(pages))?;
        // The videos of the artist's own channel are the artist's too; unfound, the page goes without them.
        if let Some(channel) = channel {
            let listed: HashSet<_> = p.top_songs.iter().map(|s| s.video_id.as_str()).collect();
            let videos: Vec<_> = channel.top_songs.into_iter().filter(|v| !listed.contains(v.video_id.as_str())).collect();
            p.top_songs.extend(videos);
        }
        self.open.recent.keep_tracks(&p.top_songs);
        let (page, about) = artist_page(p);
        self.open.artist = Some(ArtistHalf { id: id.to_string(), rest: Rest::About(about), at });
        Ok(page)
    }

    /// Artist `id`'s about part, which waits for no more than the browse.
    fn artist_about(&mut self, id: &str) -> Result<ArtistAbout, Error> {
        let at = Instant::now();
        if let Some(Rest::About(about)) = self.artist_kept(id) {
            return Ok(about);
        }
        let overview = self.artist_browsed(id)?;
        let about = artist_page(overview.page().clone()).1;
        self.open.artist = Some(ArtistHalf { id: id.to_string(), rest: Rest::Page(overview), at });
        Ok(about)
    }

    fn search(&mut self, query: &str, songs: u32, albums: u32, artists: u32) -> Result<Found, Error> {
        let tracks_only = albums == 0 && artists == 0;
        let key = query.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        let page = |r: &yt::SearchResults| found(r, songs, albums, artists);
        if let Some(results) = self.open.recent.search(&key, tracks_only, Instant::now()) {
            let shown = page(results);
            keep_art(&mut self.open.card_art, &results.playlists);
            return Ok(shown);
        }
        let (api, wire) = (&self.open.api, &Wire(&self.host));
        let answer = if tracks_only {
            block(api.find_tracks(wire, query))
        } else if songs == 0 {
            block(api.search(wire, query))
        } else {
            block(api.search_progressive(wire, query, |r| self.host.show_search(&page(&r))))
        };
        let results = self.after(answer)?;
        keep_art(&mut self.open.card_art, &results.playlists);
        let shown = page(&results);
        let searches = &mut self.open.recent.searches;
        if searches.len() == 8 {
            searches.pop_front();
        }
        searches.push_back(Search { query: key, at: Instant::now(), tracks_only, results });
        Ok(shown)
    }

    fn playlist(&mut self, list: &str) -> Result<PlaylistPage, Error> {
        let art = self.open.card_art.get(list).cloned();
        let name = self.open.written.name(list, Instant::now());
        let shown = |mut header: yt::Playlist| {
            header.thumbnail = art.clone().or(header.thumbnail);
            header.title = name.clone().unwrap_or(header.title);
            header
        };
        // Between previews innertube only appends rows. Count its input, including
        // live rows we skip, so repeated videos keep their places.
        let (mut read, mut rows) = (0, Vec::new());
        let part = |p: &yt::PlaylistPage| {
            rows.extend(p.songs[read..].iter().cloned().filter_map(song));
            read = p.songs.len();
            let page = playlist_with(shown(p.playlist.clone()), p.saved, std::mem::take(&mut rows));
            self.host.show_playlist(&page);
            rows = page.songs;
        };
        let answer = block(self.open.api.playlist_in_parts(&Wire(&self.host), list, part));
        // The final answer fills in missing lengths and credits even on earlier pages.
        drop(rows);
        let mut page = self.after(answer)?;
        self.open.recent.keep_tracks(&page.songs);
        page.playlist = shown(page.playlist);
        Ok(playlist_page(page))
    }

    fn radio(&mut self, id: &str, count: u32) -> Result<Vec<Song>, Error> {
        let video = raw(id)?;
        if let Some((seed, at, songs)) = &self.open.recent.radio {
            if seed == video && at.elapsed() < RECENT {
                return Ok(first_songs(songs, count));
            }
        }
        let songs = self.after(block(self.open.api.radio(&Wire(&self.host), video)))?;
        let shown = first_songs(&songs, count);
        self.open.recent.radio = Some((video.to_string(), Instant::now(), songs));
        Ok(shown)
    }
}

impl<H: Host + Sync> PlaylistRows for YouTube<H> {
    fn edit_row(&mut self, list: String, order: Vec<String>, from: u32, to: Option<u32>) -> Result<(), Error> {
        self.open.forget_pages();
        self.change_row(&list, Some(&order), from, to)
    }
}

impl<H: Host + Sync> YouTube<H> {
    fn change_row(&mut self, list: &str, order: Option<&[String]>, from: u32, to: Option<u32>) -> Result<(), Error> {
        self.fresh()?;
        if !self.signed_in() {
            return Err(nowhere());
        }
        let list = raw(list)?;
        let answer = block(self.open.api.playlist(&Wire(&self.host), list));
        let page = self.after(answer)?;
        // Positions count visible rows only. A changed order must never target a different occurrence.
        let rows: Vec<_> = page.songs.iter().filter(|s| !s.live).collect();
        if let Some(order) = order {
            if !order.iter().map(|s| raw_id(s)).eq(rows.iter().map(|s| Some(s.video_id.as_str()))) {
                return Err(Error { kind: ErrorKind::Refused, detail: "The playlist changed. Refresh it and try again.".into() });
            }
        }
        let missing = || Error { kind: ErrorKind::NotFound, detail: "No such playlist entry".into() };
        let row = rows.get(from as usize).ok_or_else(missing)?;
        let api = &self.open.api;
        let wire = Wire(&self.host);
        let result = match to {
            Some(to) if to as usize >= rows.len() => return Err(missing()),
            Some(to) if from == to => return Ok(()),
            Some(to) => {
                // Moving down removes a row before the destination.
                let next = rows.get(to as usize + usize::from(from < to)).copied();
                block(api.move_in_playlist(&wire, list, row, next))
            }
            None => block(api.remove_from_playlist(&wire, list, row)),
        };
        self.after(result)
    }
}

impl<H: Host + Sync> Listening for YouTube<H> {
    fn recent_plays(&mut self) -> Result<Vec<Song>, Error> {
        self.fresh()?;
        let plays = block(self.open.api.history(&Wire(&self.host)));
        self.after(plays).map(songs)
    }
}

impl<H: Host + Sync> Provider for YouTube<H> {
    fn info(&mut self) -> Option<ProviderInfo> {
        Some(ProviderInfo {
            fields: vec![FieldSpec { field: Field::Name, advanced: false }],
            sign_in: vec![SignInWay::WebPage(yt::auth::SIGN_IN_PAGE.to_string()), SignInWay::Paste],
            identities: Some(IdentityKind::Channel),
        })
    }

    fn ready(&mut self, _: Profile) -> bool {
        true
    }

    /// No server to check.
    fn check(&mut self, profile: Profile) -> Result<Profile, Error> {
        Ok(profile)
    }

    /// Signed in while the profile's kept session stands; never a jam guest's.
    fn rules(&mut self, profile: Profile, guest: bool) -> Option<ProfileRules> {
        if guest {
            return Some(ProfileRules { downloads: false, radio: false, measures: false, sections: Vec::new(), ..rules(false) });
        }
        Some(rules(account::stored(&self.host, &profile.id).is_some_and(|k| !k.ended)))
    }

    fn open(&mut self, profile: Profile) {
        self.load(profile.id)
    }

    /// Signed in, the library's reads are the account's: its saved albums, the artists it subscribes to
    /// and the songs and playlists in its library. Favorites includes liked songs, saved albums and subscriptions.
    /// Reads it has nothing for are the empty page.
    fn read(&mut self, request: Request) -> Result<Page, Error> {
        self.fresh()?;
        let signed_in = self.signed_in();
        let (api, t) = (&self.open.api, &Wire(&self.host));
        Ok(match request {
            Request::SimilarSongs((id, count)) => Page::Songs(self.radio(&id, count)?),
            Request::Song(id) => {
                let video = raw(&id)?;
                let found = match self.open.recent.song(video, Instant::now()) {
                    Some(row) => Some(row.clone()),
                    None => {
                        let found = self.after(block(api.song(t, video)))?;
                        if let Some(s) = found.as_ref().filter(|s| !s.live && s.duration > 0) {
                            self.open.recent.keep_song(s, Instant::now());
                        }
                        found
                    }
                };
                Page::OneSong(found.and_then(song))
            }
            Request::Search((query, songs, albums, artists)) => Page::Found(self.search(&query, songs, albums, artists)?),
            Request::Album(id) => {
                let page = self.after(block(api.album(t, raw(&id)?)))?;
                self.open.recent.keep_tracks(&page.songs);
                Page::Album(album_page(page))
            }
            Request::Artist(id) => Page::Artist(self.artist(&id)?),
            Request::ArtistAbout(id) => Page::About(self.artist_about(&id)?),
            Request::Playlist(id) => Page::Playlist(self.playlist(raw(&id)?)?),
            Request::HomeFeed => {
                let country = self.host.home_country().filter(|&i| i != 0).and_then(|i| COUNTRIES.get(i as usize)).copied();
                let filter = self.host.home_filter();
                let (shelves, mut filters) = self.after(block(api.home_feed(t, country, filter.as_deref())))?;
                if filter.is_none() {
                    // WEB_REMIX requests English labels. Nori cannot play podcasts.
                    filters.retain(|(_, label)| label != "Podcasts");
                    self.host.offer_filters(&filters);
                }
                let items = shelves.iter().flat_map(|s| &s.items);
                keep_art(&mut self.open.card_art, items.clone().filter_map(|i| if let yt::Item::Playlist(p) = i { Some(p) } else { None }));
                self.open.recent.keep_tracks(items.filter_map(|i| if let yt::Item::Song(s) = i { Some(s) } else { None }));
                Page::Feed(shelves.into_iter().filter_map(shelf).collect())
            }
            // "Episodes for Later" holds podcasts, which nori doesn't play.
            Request::Playlists if signed_in => {
                let lists = self.library_playlists()?;
                keep_art(&mut self.open.card_art, &lists);
                let lists = self.open.written.lists(lists, Instant::now());
                Page::Playlists(lists.into_iter().filter(|p| p.id != EPISODES).map(saved_playlist).collect())
            }
            Request::Albums((_, count, offset)) if signed_in => Page::Albums(saved_albums(self.library_albums(count, offset)?)),
            Request::Artists if signed_in => Page::Artists(subscriptions(self.library_artists()?)),
            Request::Songs((count, offset)) if signed_in => Page::Songs(self.library_songs(count, offset)?),
            Request::Starred if signed_in => {
                let favorites = self.favorites()?;
                let liked = songs(favorites.songs).into_iter().map(|s| Song { starred: true, ..s }).collect();
                Page::Found(Found { songs: liked, albums: saved_albums(favorites.albums), artists: subscriptions(favorites.artists), playlists: favorites.playlists.into_iter().map(saved_playlist).collect() })
            }
            _ => Page::None,
        })
    }

    /// Signed-in favorites change song likes, saved albums, saved playlists and artist subscriptions.
    /// Only completed plays go into history. New playlists are private.
    fn write(&mut self, change: Change) -> Result<(), Error> {
        if !self.signed_in() {
            return Err(nowhere());
        }
        if !matches!(change, Change::Scrobble(_)) {
            self.open.forget_pages();
        }
        match change {
            Change::Star((kind, id, on)) => {
                self.fresh()?;
                let (api, wire, id) = (&self.open.api, &Wire(&self.host), raw(&id)?);
                let r = match kind {
                    StarKind::Song => block(api.like(wire, id, on)),
                    StarKind::Artist => block(api.subscribe(wire, id, on)),
                    StarKind::Album => block(api.save_album(wire, id, on)),
                    StarKind::Playlist => block(api.save_playlist(wire, id, on)),
                };
                self.after(r)
            }
            Change::Scrobble((id, true, _)) => {
                self.fresh()?;
                let r = block(self.open.api.report_play(&Wire(&self.host), raw(&id)?));
                self.after(r)
            }
            Change::Scrobble((_, false, _)) => Ok(()),
            Change::CreatePlaylist((name, songs)) => {
                self.fresh()?;
                let r = block(self.open.api.create_playlist(&Wire(&self.host), &name, &videos(&songs)?));
                let id = self.after(r)?;
                let made = yt::Playlist { id, title: name, song_count: Some(songs.len() as u32), own: true, ..Default::default() };
                self.open.written.keep(Edit::Made(made), Instant::now());
                Ok(())
            }
            Change::AddToPlaylist((id, songs)) => {
                self.fresh()?;
                let r = block(self.open.api.add_to_playlist(&Wire(&self.host), raw(&id)?, &videos(&songs)?));
                self.after(r)
            }
            Change::RemoveFromPlaylist((id, index)) => self.change_row(&id, None, index, None),
            Change::RenamePlaylist((id, name)) => {
                self.fresh()?;
                let r = block(self.open.api.rename_playlist(&Wire(&self.host), raw(&id)?, &name));
                self.after(r)?;
                self.open.written.keep(Edit::Named { id: raw(&id)?.to_string(), title: name }, Instant::now());
                Ok(())
            }
            Change::DeletePlaylist(id) => {
                self.fresh()?;
                let r = block(self.open.api.delete_playlist(&Wire(&self.host), raw(&id)?));
                self.after(r)?;
                self.open.written.keep(Edit::Gone(raw(&id)?.to_string()), Instant::now());
                Ok(())
            }
        }
    }

    fn source(&mut self, id: String, _max_kbps: Option<u32>, use_: StreamUse) -> Result<StreamSource, Error> {
        self.stream(raw(&id)?, use_)
    }

    fn refused(&mut self, id: String) {
        if let Some(video) = raw_id(&id) {
            if self.open.streams.refused(video, Instant::now()) {
                // A stream cut short for this visitor (playback.rs `capped`) under a mark not known yet: the
                // retry is a new visitor's.
                self.forget_visitor();
            }
        }
    }

    fn sign_in_done(&mut self, address: String, cookies: String) -> bool {
        yt::auth::signed_in_at(&address, &cookies)
    }

    fn sign_in(&mut self, answer: String) -> Option<SignInResult> {
        Some(self.sign_in_with(answer))
    }

    fn sign_out(&mut self) {
        self.forget_session()
    }

    fn account(&mut self) -> Option<AccountState> {
        Some(self.account_state())
    }

    fn reminds(&mut self) -> bool {
        self.reminds_to_sign_in()
    }

    fn stop_reminding(&mut self) {
        self.quiet_reminder()
    }

    fn identities(&mut self) -> Result<Vec<Identity>, Error> {
        self.channels()
    }

    fn choose_identity(&mut self, index: u32) -> Result<(), Error> {
        self.choose_channel(index)
    }

    fn account_picture(&mut self) -> Option<String> {
        self.channel_picture()
    }
}

impl<H: Host + Sync> Account for YouTube<H> {
    fn id(&mut self) -> Option<String> {
        self.account_id()
    }
}

const HOME_COUNTRY: &str = "home_country";

// Choice indices are stored in backups. Append countries to keep earlier selections stable.
const COUNTRIES: &[&str] = &[
    "automatic", "DZ", "AR", "AU", "AT", "AZ", "BH", "BD", "BY", "BE", "BO", "BA", "BR", "BG", "KH", "CA", "CL", "CO", "CR", "HR", "CY",
    "CZ", "DK", "DO", "EC", "EG", "SV", "EE", "FI", "FR", "GE", "DE", "GH", "GR", "GT", "HN", "HK", "HU", "IS", "IN", "ID", "IQ", "IE",
    "IL", "IT", "JM", "JP", "JO", "KZ", "KE", "KW", "LA", "LV", "LB", "LY", "LI", "LT", "LU", "MY", "MT", "MX", "ME", "MA", "NP", "NL",
    "NZ", "NI", "NG", "MK", "NO", "OM", "PK", "PA", "PG", "PY", "PE", "PH", "PL", "PT", "PR", "QA", "RO", "RU", "SA", "SN", "RS", "SG",
    "SK", "SI", "ZA", "KR", "ES", "LK", "SE", "CH", "TW", "TZ", "TH", "TN", "TR", "UG", "UA", "AE", "GB", "US", "UY", "VE", "VN", "YE",
    "ZW",
];

const MANIFEST: Manifest = Manifest {
    rows: &[Row::choice(HOME_COUNTRY, COUNTRIES, 0).hint("home_country_hint")],
    cache_mb: 1,
    net: &[
        "music.youtube.com",
        // The streams' player.
        "www.youtube.com",
        // The session's cookie rotation.
        "accounts.youtube.com",
        // A play reported to the account's history.
        "s.youtube.com",
        "*.googlevideo.com",
        "i.ytimg.com",
        "yt3.googleusercontent.com",
        "lh3.googleusercontent.com",
    ],
    signin: &["*.youtube.com"],
    category: Category::Service,
    // Request row art at nori's 320 px. Keep the high-resolution player artwork.
    cover_sizes: &[226, 320, 544, 1200],
    song_link: Some(SongLink { ids: ID_PREFIX, url: "https://music.youtube.com/watch?v={id}" }),
    // A browser session that YouTube keeps replacing.
    sign_in_copy: SignInCopy::EachDevice,
    // An address names the device that asked, but YouTube served it to other networks for its six hours.
    guest_streams: GuestStreams::HostAddress,
    ..Manifest::new("fm.nori.youtube-music")
};

nori_plugin_sdk::plugin!(YouTube, MANIFEST, provider, account, listening, playlist_rows, playback_range);

#[cfg(test)]
mod tests;
