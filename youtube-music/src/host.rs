//! What the plugin asks of nori, behind [`Host`] so tests answer it with fixtures.

use std::future::Future;

use innertube_music as yt;
use nori_plugin_sdk::types::{ArtistPage, Error, Found, Header, PlaylistPage};
use nori_plugin_sdk::{cache, fetching, http, log, parts, store};

/// nori's HTTP, the plugin's store and its log.
pub(crate) trait Host {
    fn home_country(&self) -> Option<u32>;
    fn home_filter(&self) -> Option<String>;
    fn offer_filters(&self, filters: &[(String, String)]);
    fn fetch(&self, request: yt::Request) -> Result<yt::Response, Error>;
    /// [`Host::fetch`] on its way beside others polled with it.
    fn send(&self, request: yt::Request) -> impl Future<Output = Result<yt::Response, Error>> + Send {
        std::future::ready(self.fetch(request))
    }
    fn get(&self, key: &str) -> Option<Vec<u8>>;
    fn set(&self, key: &str, value: &[u8]);
    fn remove(&self, key: &str);
    fn cached_player(&self) -> Option<Vec<u8>>;
    fn cache_player(&self, value: Option<&[u8]>);
    fn log(&self, line: &str);
    fn show_search(&self, matches: &Found);
    /// The playlist read now, as far as it is known, shown before the whole comes.
    fn show_playlist(&self, page: &PlaylistPage);
    /// The artist read now, as [`Host::show_playlist`].
    fn show_artist(&self, page: ArtistPage);
}

/// The host's imports.
#[derive(Default)]
pub(crate) struct Nori;

/// A body goes as a JSON POST, as innertube-music sends every one.
fn request(mut r: yt::Request) -> http::Request {
    let method = if r.body.is_some() {
        if r.header("Content-Type").is_none() {
            r.headers.push(("Content-Type".into(), "application/json".into()));
        }
        http::Method::Post
    } else {
        http::Method::Get
    };
    let headers = r.headers.into_iter().map(|(name, value)| Header { name, value }).collect();
    http::Request { method, url: r.url, headers, body: r.body.map(String::into_bytes), timeout_ms: None }
}

fn response(a: http::Response) -> yt::Response {
    let set_cookies = a.headers.into_iter().filter(|h| h.name.eq_ignore_ascii_case("set-cookie")).map(|h| h.value).collect();
    yt::Response { status: a.status, body: a.body, set_cookies }
}

const PLAYER: &str = "player-v1";

impl Host for Nori {
    fn home_filter(&self) -> Option<String> {
        nori_plugin_sdk::home_filters::selected()
    }

    fn offer_filters(&self, filters: &[(String, String)]) {
        nori_plugin_sdk::home_filters::offer(filters);
    }

    fn home_country(&self) -> Option<u32> {
        match nori_plugin_sdk::rows::get(crate::HOME_COUNTRY) {
            Some(nori_plugin_sdk::types::Value::Choice(i)) => Some(i),
            _ => None,
        }
    }

    fn cached_player(&self) -> Option<Vec<u8>> {
        cache::get(PLAYER)
    }

    fn cache_player(&self, value: Option<&[u8]>) {
        match value {
            Some(bytes) => {
                if let Err(e) = cache::put(PLAYER, bytes) {
                    self.log(&format!("could not cache the YouTube player: {}", e.detail));
                }
            }
            None => cache::remove(PLAYER),
        }
    }

    fn fetch(&self, r: yt::Request) -> Result<yt::Response, Error> {
        http::fetch(&request(r)).map(response)
    }

    fn send(&self, r: yt::Request) -> impl Future<Output = Result<yt::Response, Error>> + Send {
        let sent = fetching::send(request(r));
        async move { sent.await.map(response) }
    }

    fn get(&self, key: &str) -> Option<Vec<u8>> {
        store::get(key)
    }

    fn set(&self, key: &str, value: &[u8]) {
        if let Err(e) = store::set(key, value) {
            self.log(&format!("could not keep {key}: {}", e.detail));
        }
    }

    fn remove(&self, key: &str) {
        store::remove(key)
    }

    fn log(&self, line: &str) {
        log::write(log::Level::Info, line)
    }

    fn show_search(&self, matches: &Found) {
        parts::show_search(matches)
    }

    fn show_playlist(&self, page: &PlaylistPage) {
        parts::show_playlist(page)
    }

    /// Shown as a search's matches: a nori that takes an artist's page so reads it, an older one drops it.
    fn show_artist(&self, page: ArtistPage) {
        parts::show_search(&Found { artists: vec![page.artist], albums: page.albums, songs: page.top_songs, playlists: Vec::new() })
    }
}

/// The host's HTTP as innertube-music's client: the requests it asks for together are on their way at
/// once.
pub(crate) struct Wire<'a, H>(pub(crate) &'a H);

impl<H: Host + Sync> yt::Http for Wire<'_, H> {
    type Error = Error;

    fn send(&self, request: yt::Request) -> impl Future<Output = Result<yt::Response, Error>> + Send {
        self.0.send(request)
    }
}

/// `f`'s answer, its requests waited for together.
pub(crate) fn block<F: Future>(f: F) -> F::Output {
    fetching::run(f)
}

#[test]
fn only_posts_declare_json_once() {
    for headers in [vec![], vec![("content-type".into(), "application/json".into())]] {
        let post = request(yt::Request { headers, body: Some("{}".into()), ..Default::default() });
        let types: Vec<_> = post.headers.iter().filter(|h| h.name.eq_ignore_ascii_case("Content-Type")).map(|h| h.value.as_str()).collect();
        assert_eq!(types, ["application/json"]);
    }
    assert!(request(yt::Request::default()).headers.is_empty());
}
