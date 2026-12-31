//! One resolver per open profile. Stream URLs never survive a restart.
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
    /// When YouTube starts serving the stream's own URL.
    opens: Instant,
    refused: bool,
}

impl Streams {
    fn get(&self, video: &str, now: Instant) -> Option<(&yt::Stream, Duration)> {
        let entry = self.kept.get(video).filter(|e| !e.refused && now < e.until)?;
        Some((&entry.stream, entry.opens.saturating_duration_since(now)))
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
        let opens = now + stream.opens_in;
        self.kept.insert(video.to_string(), Entry { stream, until, opens, refused: false });
    }

    /// False when only the start of the song ended: the rest plays from its own URL.
    pub(crate) fn refused(&mut self, video: &str, now: Instant) -> bool {
        let Some(entry) = self.kept.get_mut(video) else { return true };
        if now < entry.opens && entry.stream.start.take().is_some() {
            return false;
        }
        entry.refused = true;
        true
    }

    fn resolve<H: Host + Sync>(&mut self, host: &H, api: &yt::InnerTube, profile: &str, video: &str, now: Instant) -> yt::Result<yt::Stream, Error> {
        let wire = Wire(host);
        let premium = self.premium.get_or_insert_with(|| restore(host, profile));
        let paired = !premium.paired_for().is_zero();
        let cached = premium.cached_player().map(|(timestamp, _)| timestamp);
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
            (before, Some(player)) if before != Some(player.0) => {
                if let Ok(bytes) = serde_json::to_vec(&player) {
                    host.cache_player(Some(&bytes));
                }
            }
            (Some(_), None) => host.cache_player(None),
            _ => {}
        }
        let remaining = premium.paired_for();
        if paired && remaining.is_zero() {
            host.remove(&pair_key(profile));
        } else if !paired && !remaining.is_zero() {
            host.set(&pair_key(profile), &(crate::account::unix_now() + remaining.as_secs()).to_le_bytes());
        }
        result
    }
}

pub(crate) fn pair_key(profile: &str) -> String {
    format!("{profile}/paired-until")
}

fn restore(host: &impl Host, profile: &str) -> yt::Premium {
    let Some(bytes) = host.cached_player() else { return yt::Premium::default() };
    let mut premium = serde_json::from_slice(&bytes).map(|(ts, program)| yt::Premium::from_cache(ts, program)).unwrap_or_default();
    if premium.cached_player().is_none() {
        host.cache_player(None);
    } else if let Some(bytes) = host.get(&pair_key(profile)).and_then(|b| b.try_into().ok()) {
        premium.resume_pair(Duration::from_secs(u64::from_le_bytes(bytes).saturating_sub(crate::account::unix_now())));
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

/// A prefix serves only bytes before its end, even on a seek into it.
fn opened(stream: &yt::Stream, wait: Duration, use_: StreamUse, from: u64) -> (StreamSource, Duration) {
    if !wait.is_zero() && matches!(use_, StreamUse::Playback) {
        if let Some(start) = stream.start.as_ref().filter(|start| from < start.length) {
            let prefix = StreamSource { url: start.url.clone(), length: stream.format.length, part: Some(start.length - from) };
            return (prefix, Duration::ZERO);
        }
    }
    (source(&stream.format, use_), wait)
}

/// Older hosts cannot defer a request.
fn immediate((source, wait): (StreamSource, Duration)) -> Result<StreamSource, Error> {
    if wait.is_zero() {
        Ok(source)
    } else {
        Err(Error { kind: ErrorKind::Network, detail: format!("YouTube opens this stream in {} s", wait.as_secs() + 1) })
    }
}

impl<H: Host + Sync> nori_plugin_sdk::PlaybackRange for YouTube<H> {
    fn source_at(&mut self, id: String, _max_kbps: Option<u32>, from: u64, download: bool) -> Result<(StreamSource, u32), Error> {
        let use_ = if download { StreamUse::Download(from) } else { StreamUse::Playback };
        let (source, wait) = self.stream_at(crate::raw(&id)?, use_, from)?;
        Ok((source, wait.as_nanos().div_ceil(1_000_000) as u32))
    }
}

impl<H: Host + Sync> YouTube<H> {
    /// Video `video`'s stream as YouTube gives it now: through the account's players while signed in.
    fn resolve(&mut self, video: &str, now: Instant) -> Result<yt::Stream, Error> {
        let signed_in = self.signed_in();
        let result = if signed_in {
            self.open.streams.resolve(&self.host, &self.open.api, &self.open.profile, video, now)
        } else {
            block(self.open.api.player(&Wire(&self.host), video))
        };
        // Signed out, nori offers to sign in; signed in, it says that YouTube blocks playback. YouTube's other
        // refusals are the song's alone.
        let wanted = result.as_ref().is_err_and(|e| matches!(e, yt::Error::SignedOut) || e.bot_check());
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
        immediate(self.stream_at(video, use_, 0)?)
    }

    fn stream_at(&mut self, video: &str, use_: StreamUse, from: u64) -> Result<(StreamSource, Duration), Error> {
        let now = Instant::now();
        if let Some((stream, wait)) = self.open.streams.get(video, now) {
            return Ok(opened(stream, wait, use_, from));
        }
        // An expired session can still play through the signed-out player.
        if self.signed_in() {
            self.fresh_session(crate::account::unix_now());
        }
        let mut stream = self.resolve(video, now)?;
        if stream.opens_in.is_zero() && stream.format.capped() {
            // YouTube serves some visitors' streams only up to about their first megabyte (a minute or so),
            // then answers 403 (the URL's `fexp` holds 52227522; seen since late November 2026). A new visitor
            // is served whole streams.
            self.host.log(&format!("YouTube stream of {video} stops after its first minute: asked again as a new visitor"));
            self.forget_visitor();
            stream = self.resolve(video, now)?;
        }
        self.host.log(&format!("YouTube stream of {video}: itag {}, {}", stream.format.itag, stream.format.mime));
        let answer = opened(&stream, stream.opens_in, use_, from);
        // YouTube counts the time until the stream opens from its answer.
        let now = Instant::now();
        self.open.streams.keep(video, stream, now);
        Ok(answer)
    }
}

#[test]
fn a_stream_is_kept_until_shortly_before_it_expires() {
    let s = yt::Stream { format: yt::Format { itag: 251, url: "u".into(), mime: "audio/webm".into(), bit_rate: 1, length: None }, formats: vec![], expires_in: Duration::from_secs(21_540), opens_in: Duration::ZERO, start: None };
    let mut streams = Streams::default();
    let t0 = Instant::now();
    streams.keep("v", s.clone(), t0);
    assert_eq!(streams.get("v", t0 + Duration::from_secs(21_540) - MARGIN - Duration::from_secs(1)), Some((&s, Duration::ZERO)));
    assert_eq!(streams.get("v", t0 + Duration::from_secs(21_540) - MARGIN), None);
    assert_eq!(streams.get("w", t0), None);
    streams.refused("v", t0);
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
        let stream = yt::Stream { format: audio(itag), formats: vec![audio(itag), audio(141), audio(140)], expires_in: Duration::from_secs(3600), opens_in: Duration::ZERO, start: None };
        streams.keep(video, stream, now);
        assert_eq!(streams.kept[video].stream.formats, backups);
    }
    for i in 0..64 {
        streams.keep(&i.to_string(), yt::Stream { format: audio(251), formats: vec![], expires_in: Duration::from_secs(3600), opens_in: Duration::ZERO, start: None }, now);
    }
    assert_eq!(streams.kept.len(), 64);
    assert!(streams.get("63", now).is_some());
    streams.keep("63", yt::Stream { format: audio(251), formats: vec![], expires_in: Duration::MAX, opens_in: Duration::ZERO, start: None }, now);
    assert!(streams.get("63", now).is_none());
}

/// Without Premium, a blocked account's song starts from one URL while the other one opens.
#[test]
fn a_song_starts_before_its_own_url_opens() {
    let format = yt::Format { itag: 251, url: "https://tv/a?x=1".into(), mime: "audio/webm".into(), bit_rate: 1, length: Some(4_000_000) };
    let start = yt::Start { url: "https://web/a".into(), length: 500_000 };
    let s = yt::Stream { formats: vec![], expires_in: Duration::from_secs(21_540), opens_in: Duration::from_secs(7), start: Some(start), format };
    let mut streams = Streams::default();
    let t0 = Instant::now();
    let at = |streams: &Streams, s: u64, use_| {
        let (stream, wait) = streams.get("v", t0 + Duration::from_secs(s)).unwrap();
        immediate(opened(stream, wait, use_, 0))
    };
    let again = s.clone();
    streams.keep("v", s, t0);
    let first = at(&streams, 1, StreamUse::Playback).unwrap();
    assert_eq!((first.url.as_str(), first.length, first.part), ("https://web/a", Some(4_000_000), Some(500_000)));
    assert_eq!(at(&streams, 1, StreamUse::Download(0)).unwrap_err().kind, ErrorKind::Network, "a download waits for the whole");
    let (stream, wait) = streams.get("v", t0 + Duration::from_secs(2)).unwrap();
    let (inside, delay) = opened(stream, wait, StreamUse::Playback, 499_999);
    assert_eq!((inside.url.as_str(), inside.part, delay), ("https://web/a", Some(1), Duration::ZERO));
    for from in [500_000, 2_500_000] {
        let (rest, delay) = opened(stream, wait, StreamUse::Playback, from);
        assert_eq!((rest.url.as_str(), rest.part, delay), ("https://tv/a?x=1", Some(yt::PART), Duration::from_secs(5)));
    }
    let (download, delay) = opened(stream, wait, StreamUse::Download(10), 10);
    assert_eq!((download.url.as_str(), delay), ("https://tv/a?x=1&range=10-3999999", Duration::from_secs(5)));
    // Past the start: the song goes on from its own URL, asked again while that is closed.
    assert!(!streams.refused("v", t0 + Duration::from_secs(2)));
    assert_eq!(at(&streams, 2, StreamUse::Playback).unwrap_err().kind, ErrorKind::Network);
    assert_eq!(at(&streams, 7, StreamUse::Playback).unwrap().url, "https://tv/a?x=1");
    assert_eq!(at(&streams, 7, StreamUse::Download(10)).unwrap().url, "https://tv/a?x=1&range=10-3999999");
    // Refused itself, it is resolved anew, also when the start was never refused.
    let mut unused = Streams::default();
    unused.keep("v", again, t0);
    assert!(unused.refused("v", t0 + Duration::from_secs(8)));
    assert!(streams.refused("v", t0 + Duration::from_secs(8)));
    assert!(streams.get("v", t0 + Duration::from_secs(8)).is_none());
}
