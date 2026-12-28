//! One resolver per open profile. Only the public player's prepared functions survive a restart.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use innertube_music as yt;
use nori_plugin_sdk::provider::{StreamSource, StreamUse};
use nori_plugin_sdk::types::{Error, ErrorKind};

use crate::host::{block, Host, Wire};
use crate::YouTube;

/// Leave enough time to finish loading a song opened just before expiry.
const MARGIN: Duration = Duration::from_secs(5 * 60);
const MAX_STREAMS: usize = 64;

#[derive(Default)]
pub(crate) struct Streams {
    kept: HashMap<String, Entry>,
    premium: Option<yt::Premium>,
}

struct Entry {
    stream: yt::Stream,
    until: Instant,
    refused: bool,
}

impl Streams {
    fn get(&self, video: &str, now: Instant) -> Option<&yt::Format> {
        self.kept.get(video).filter(|e| !e.refused && now < e.until).map(|e| &e.stream.format)
    }

    fn keep(&mut self, video: &str, mut stream: yt::Stream, now: Instant) {
        self.kept.retain(|id, e| id != video && now < e.until);
        let Some(until) = now.checked_add(stream.expires_in.saturating_sub(MARGIN)).filter(|&t| t > now) else { return };
        if self.kept.len() == MAX_STREAMS {
            if let Some(id) = self.kept.iter().min_by_key(|(_, entry)| entry.until).map(|(id, _)| id.clone()) {
                self.kept.remove(&id);
            }
        }
        // Only a refused Premium Opus stream can use an alternate URL.
        if stream.format.itag == 774 {
            stream.formats.retain(|f| f.itag == 141);
        } else {
            stream.formats = Vec::new();
        }
        self.kept.insert(video.to_string(), Entry { stream, until, refused: false });
    }

    pub(crate) fn refused(&mut self, video: &str) {
        if let Some(entry) = self.kept.get_mut(video) {
            entry.refused = true;
        }
    }

    fn resolve<H: Host + Sync>(&mut self, host: &H, api: &yt::InnerTube, video: &str, now: Instant) -> yt::Result<yt::Stream, Error> {
        let wire = Wire(host);
        let premium = self.premium.get_or_insert_with(|| restore(host));
        let cached = premium.cached_player().is_some();
        let result = if let Some(entry) = self.kept.remove(video).filter(|e| e.refused && now < e.until) {
            let failed = entry.stream;
            block(async {
                let mut next = premium.fallback(api, &wire, video, failed).await?;
                // nori retries a 403 once. Check the AAC backup only on that retry.
                if next.format.itag == 141 {
                    let request = yt::Request { url: range(&next.format.url, 0, 0), headers: Vec::new(), body: None };
                    if !host.fetch(request).is_ok_and(|r| matches!(r.status, 200 | 206) && r.body.len() == 1) {
                        return premium.fallback(api, &wire, video, next).await;
                    }
                    next.expires_in = entry.until.duration_since(now) + MARGIN;
                }
                Ok(next)
            })
        } else {
            block(premium.player(api, &wire, video))
        };
        match (cached, premium.cached_player()) {
            (false, Some(player)) => {
                if let Ok(bytes) = serde_json::to_vec(&player) {
                    host.cache_player(Some(&bytes));
                }
            }
            (true, None) => host.cache_player(None),
            _ => {}
        }
        result
    }
}

fn restore(host: &impl Host) -> yt::Premium {
    let Some(bytes) = host.cached_player() else { return yt::Premium::default() };
    let premium = serde_json::from_slice(&bytes).map(|(ts, program)| yt::Premium::from_cache(ts, program)).unwrap_or_default();
    if premium.cached_player().is_none() {
        host.cache_player(None);
    }
    premium
}

fn range(url: &str, from: u64, to: u64) -> String {
    let join = if url.contains('?') { '&' } else { '?' };
    format!("{url}{join}range={from}-{to}")
}

/// Playback asks in parts. A download requests the rest in the URL so YouTube sends it at full speed.
fn source(format: &yt::Format, use_: StreamUse) -> StreamSource {
    let length = format.length.filter(|&n| n > 0);
    let url = match (use_, length) {
        (StreamUse::Download(from), Some(n)) if from < n => range(&format.url, from, n - 1),
        _ => format.url.clone(),
    };
    StreamSource { url, length, part: Some(yt::PART) }
}

/// Whether YouTube marked stream `url` as one it serves only the start of: the experiment `52227522` among
/// its `fexp` flags.
fn capped(url: &str) -> bool {
    url.split(['?', '&']).filter_map(|p| p.strip_prefix("fexp=")).any(|flags| flags.split("%2C").flat_map(|f| f.split(',')).any(|f| f == "52227522"))
}

impl<H: Host + Sync> YouTube<H> {
    /// Video `video`'s stream as YouTube gives it now: through the account's players while signed in.
    fn resolve(&mut self, video: &str, now: Instant) -> Result<yt::Stream, Error> {
        let signed_in = self.signed_in();
        let result = if signed_in {
            self.open.streams.resolve(&self.host, &self.open.api, video, now)
        } else {
            block(self.open.api.player(&Wire(&self.host), video))
        };
        // An account would play it: nori offers to sign in. YouTube's other refusals are the song's alone.
        let wanted = result.as_ref().is_err_and(|e| matches!(e, yt::Error::SignedOut) || !signed_in && e.bot_check());
        self.after(result).map_err(|e| {
            let kind = match e.kind {
                _ if wanted => ErrorKind::Unauthorized,
                ErrorKind::Unauthorized => ErrorKind::Refused,
                kind => kind,
            };
            Error { kind, ..e }
        })
    }

    pub(crate) fn stream(&mut self, video: &str, use_: StreamUse) -> Result<StreamSource, Error> {
        let now = Instant::now();
        if let Some(format) = self.open.streams.get(video, now) {
            return Ok(source(format, use_));
        }
        // An expired session can still play through the signed-out player.
        if self.signed_in() {
            self.fresh_session(crate::account::unix_now());
        }
        let mut stream = self.resolve(video, now)?;
        if capped(&stream.format.url) {
            // YouTube serves some visitors' streams only up to about their first megabyte (a minute or so),
            // then answers 403 (the URL's `fexp` holds 52227522; seen since late November 2026). A new visitor
            // is served whole streams.
            self.host.log(&format!("YouTube stream of {video} stops after its first minute: asked again as a new visitor"));
            self.forget_visitor();
            stream = self.resolve(video, now)?;
        }
        self.host.log(&format!("YouTube stream of {video}: itag {}, {}", stream.format.itag, stream.format.mime));
        let src = source(&stream.format, use_);
        self.open.streams.keep(video, stream, now);
        Ok(src)
    }
}

#[test]
fn a_stream_is_kept_until_shortly_before_it_expires() {
    let s = yt::Stream { format: yt::Format { itag: 251, url: "u".into(), mime: "audio/webm".into(), bit_rate: 1, length: None }, formats: vec![], expires_in: Duration::from_secs(21_540) };
    let mut streams = Streams::default();
    let t0 = Instant::now();
    streams.keep("v", s.clone(), t0);
    assert_eq!(streams.get("v", t0 + Duration::from_secs(21_540) - MARGIN - Duration::from_secs(1)), Some(&s.format));
    assert_eq!(streams.get("v", t0 + Duration::from_secs(21_540) - MARGIN), None);
    assert_eq!(streams.get("w", t0), None);
    streams.refused("v");
    assert_eq!(streams.get("v", t0), None);
    // Expired ones go when another is kept.
    streams.keep("v", s.clone(), t0);
    streams.keep("w", s, t0 + Duration::from_secs(30_000));
    assert_eq!(streams.kept.len(), 1);
}

#[test]
fn the_stream_cache_only_keeps_usable_backups() {
    let now = Instant::now();
    let audio = |itag| yt::Format { itag, url: format!("u{itag}"), mime: "audio/webm".into(), bit_rate: 1, length: None };
    let mut streams = Streams::default();
    for (video, itag, backups) in [("standard", 251, vec![]), ("premium", 774, vec![audio(141)])] {
        let stream = yt::Stream { format: audio(itag), formats: vec![audio(itag), audio(141), audio(140)], expires_in: Duration::from_secs(3600) };
        streams.keep(video, stream, now);
        assert_eq!(streams.kept[video].stream.formats, backups);
    }
    for i in 0..64 {
        streams.keep(&i.to_string(), yt::Stream { format: audio(251), formats: vec![], expires_in: Duration::from_secs(3600) }, now);
    }
    assert_eq!(streams.kept.len(), 64);
    assert!(streams.get("63", now).is_some());
    streams.keep("63", yt::Stream { format: audio(251), formats: vec![], expires_in: Duration::MAX }, now);
    assert!(streams.get("63", now).is_none());
}
