//! Favorites and the individual library sections each read the same three lists. A list can
//! answer the other view once, never a refresh of the view that asked for it.
use std::future::{poll_fn, Future};
use std::task::Poll;
use std::time::{Duration, Instant};

use innertube_music as yt;
use nori_plugin_sdk::types::Error;

use crate::host::{block, Host, Wire};
use crate::YouTube;

#[derive(Default)]
pub(super) struct Library {
    albums: List<yt::Album>,
    artists: List<yt::Artist>,
    playlists: List<yt::Playlist>,
}

#[derive(PartialEq)]
enum View {
    Favorites,
    Section,
}

#[derive(Default)]
struct List<T>(Option<(View, Instant, Vec<T>)>);

// Keep only small lists for the next screen. Liked songs are never shared.
const MAX_ROWS: usize = 1024;
const FRESH: Duration = Duration::from_secs(30);

impl<T: Clone> List<T> {
    async fn read(&mut self, view: View, ask: impl Future<Output = yt::Result<Vec<T>, Error>>) -> yt::Result<Vec<T>, Error> {
        if let Some((from, at, rows)) = self.0.take() {
            if from != view && at.elapsed() < FRESH {
                return Ok(rows);
            }
        }
        let rows = ask.await?;
        if rows.len() <= MAX_ROWS {
            self.0 = Some((view, Instant::now(), rows.clone()));
        }
        Ok(rows)
    }
}

impl<H: Host + Sync> YouTube<H> {
    pub(super) fn library_albums(&mut self) -> Result<Vec<yt::Album>, Error> {
        let albums = block(self.open.library.albums.read(View::Section, self.open.api.library_albums(&Wire(&self.host))));
        self.after(albums)
    }

    pub(super) fn library_artists(&mut self) -> Result<Vec<yt::Artist>, Error> {
        let artists = block(self.open.library.artists.read(View::Section, self.open.api.library_artists(&Wire(&self.host))));
        self.after(artists)
    }

    pub(super) fn library_playlists(&mut self) -> Result<Vec<yt::Playlist>, Error> {
        let playlists = block(self.open.library.playlists.read(View::Section, self.open.api.library_playlists(&Wire(&self.host))));
        self.after(playlists)
    }

    pub(super) fn favorites(&mut self) -> Result<yt::SearchResults, Error> {
        let (api, wire, library) = (&self.open.api, &Wire(&self.host), &mut self.open.library);
        let albums = library.albums.read(View::Favorites, api.library_albums(wire));
        let artists = library.artists.read(View::Favorites, api.library_artists(wire));
        let playlists = library.playlists.read(View::Favorites, api.library_playlists(wire));
        // Like innertube's favorites(), ask all missing lists together. Only playlists are
        // optional. Keep the unfiltered list for the library, including the account's own.
        let result = block(async {
            let (songs, (albums, (artists, playlists))) = both(api.liked_songs(wire), both(albums, both(artists, playlists))).await;
            let playlists = playlists.unwrap_or_default().into_iter().filter(|p| p.author.is_some()).collect();
            Ok(yt::SearchResults { songs: songs?, albums: albums?, artists: artists?, playlists, ..Default::default() })
        });
        self.after(result)
    }
}

/// Poll each pending branch on every HTTP wake, even if the other is still waiting.
async fn both<A: Future, B: Future>(a: A, b: B) -> (A::Output, B::Output) {
    let (mut a, mut b) = (std::pin::pin!(a), std::pin::pin!(b));
    let (mut left, mut right) = (None, None);
    poll_fn(|cx| {
        if left.is_none() {
            if let Poll::Ready(value) = a.as_mut().poll(cx) {
                left = Some(value);
            }
        }
        if right.is_none() {
            if let Poll::Ready(value) = b.as_mut().poll(cx) {
                right = Some(value);
            }
        }
        if left.is_some() && right.is_some() {
            Poll::Ready((left.take().unwrap(), right.take().unwrap()))
        } else {
            Poll::Pending
        }
    }).await
}

#[test]
fn the_library_starts_other_lists_while_one_is_pending() {
    use std::cell::Cell;
    use std::task::{Context, Waker};

    let started = Cell::new(false);
    let waiting = poll_fn(|_| if started.get() { Poll::Ready(1) } else { Poll::Pending });
    let quick = async {
        started.set(true);
        2
    };
    let mut reading = std::pin::pin!(both(waiting, quick));
    let mut cx = Context::from_waker(Waker::noop());
    assert_eq!(reading.as_mut().poll(&mut cx), Poll::Pending);
    assert!(started.get());
    assert_eq!(reading.as_mut().poll(&mut cx), Poll::Ready((1, 2)));
}

#[test]
fn the_library_reloads_expired_and_oversized_lists() {
    let mut list = List::<usize>::default();
    let load = |n| std::future::ready(Ok(vec![1; n]));
    block(list.read(View::Section, load(1))).unwrap();
    list.0.as_mut().unwrap().1 -= FRESH;
    assert_eq!(block(list.read(View::Favorites, load(MAX_ROWS + 1))).unwrap().len(), MAX_ROWS + 1);
    assert_eq!(block(list.read(View::Section, load(2))).unwrap().len(), 2);
}
