//! One resolver per open profile. Only the public player's prepared functions survive a restart.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use innertube_music as yt;
use nori_plugin_sdk::provider::{StreamSource, StreamUse};
use nori_plugin_sdk::types::Error;

use crate::host::{block, Host, Wire};
use crate::YouTube;

/// Leave enough time to finish loading a song opened just before expiry.
const MARGIN: Duration = Duration::from_secs(5 * 60);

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

    fn keep(&mut self, video: &str, stream: yt::Stream, now: Instant) {
        let until = now + stream.expires_in.saturating_sub(MARGIN);
        self.kept.retain(|_, e| now < e.until);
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

impl<H: Host + Sync> YouTube<H> {
    pub(crate) fn stream(&mut self, video: &str, use_: StreamUse) -> Result<StreamSource, Error> {
        let now = Instant::now();
        if let Some(format) = self.open.streams.get(video, now) {
            return Ok(source(format, use_));
        }
        // An expired session can still play through the signed-out player.
        if self.signed_in() {
            self.fresh_session(crate::account::unix_now());
        }
        let result = if self.signed_in() {
            self.open.streams.resolve(&self.host, &self.open.api, video, now)
        } else {
            block(self.open.api.player(&Wire(&self.host), video))
        };
        let stream = self.after(result)?;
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
