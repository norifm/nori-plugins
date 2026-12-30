//! a public share link for the track playing, made on your own server with Subsonic's `createShare`
//! (signed by nori; the plugin never sees your password).
//! one track per share, expiring after 2 hours

use std::time::{SystemTime, UNIX_EPOCH};

use nori_plugin_sdk::types::{ErrorKind, Song};
use crate::{log, session};
#[cfg(not(test))]
use nori_plugin_sdk::{http, subsonic};
#[cfg(test)]
use crate::tests::{http, subsonic};
use serde_json::Value;

/// how long a share works.
const LIFETIME_MS: u64 = 2 * 60 * 60 * 1000; // 2 hours
/// a kept share is reused while at least this much of it is left, so a link someone opens from your
/// status doesn't die while they listen.
const LEFT_TO_REUSE_MS: u64 = 30 * 60 * 1000; // 30 minutes

/// Keep the artwork only as long as the share it came from. Song IDs are local to a profile.
#[derive(Default)]
pub struct Kept {
    profile: String,
    image: Option<String>,
    song: String,
    url: String,
    expires_ms: u64,
}

pub fn current(profile: &str) -> bool {
    session::current_profile().is_some_and(|p| p.id == profile)
}

impl Kept {
    /// a share link for `song`: the one kept while it has time left, else a new one. Err says why
    /// there is none, in a few words for the status line.
    pub fn link(&mut self, profile: &str, song: &Song) -> Result<String, String> {
        // Songs from other places (a streaming plugin, octo-fiesta's `ext-` ones) aren't on the server.
        if song.external || song.id.is_empty() {
            return Err("song isn't on your server".into());
        }

        let now = now_ms();
        if self.profile == profile && self.song == song.id && self.expires_ms > now + LEFT_TO_REUSE_MS {
            return Ok(self.url.clone());
        }
        if !current(profile) || !crate::switch_row("auto_share") {
            return Err("sharing settings changed".into());
        }
        let expires_ms = now + LIFETIME_MS;
        let params = [("id".to_string(), song.id.clone()), ("expires".to_string(), expires_ms.to_string()), ("description".to_string(), "Discord".to_string())];
        let body = subsonic::call("createShare", &params).map_err(|e| match e.kind {
            ErrorKind::Unsupported => "profile has no Subsonic API".to_string(),
            ErrorKind::Refused => format!("nori refused: {}", e.detail),
            _ => format!("server: {}", e.detail),
        })?;
        let answer: Value = serde_json::from_slice(&body).map_err(|_| "server answered something other than JSON".to_string())?;
        let r = &answer["subsonic-response"];
        if r["status"] != "ok" {
            // Navidrome answers this way when its EnableSharing is off.
            return Err(format!("server refused: {}", r["error"]["message"].as_str().unwrap_or("no reason given")));
        }
        let share = &r["shares"]["share"];
        let share = if share.is_array() { &share[0] } else { share };
        let url = share["url"].as_str().ok_or("server gave no link")?.to_string();
        let url = crate::public_link(&url).ok_or_else(|| {
            log::write(log::Level::Warn, &format!("share link not public: {url}"));
            format!("link isn't public: {url}")
        })?;

        if !current(profile) {
            return Err("profile changed".into());
        }
        *self = Kept { profile: profile.to_string(), image: None, song: song.id.clone(), url: url.clone(), expires_ms };
        Ok(url)
    }

    pub fn cover(&mut self) -> Option<String> {
        if self.image.is_none() {
            self.image = cover(&self.url);
        }
        self.image.clone()
    }
}

/// Subsonic servers can return public artwork independently of playable song shares.
pub fn album_cover(profile: &str, song: &Song) -> Option<String> {
    let album = song.album_id.as_deref().filter(|id| !id.is_empty())?;
    if song.external || !current(profile) {
        return None;
    }
    let body = subsonic::call("getAlbumInfo2", &[("id".into(), album.into())]).ok()?;
    let answer: Value = serde_json::from_slice(&body).ok()?;
    let response = &answer["subsonic-response"];
    if response["status"] != "ok" {
        return None;
    }
    let info = &response["albumInfo"];
    ["largeImageUrl", "mediumImageUrl", "smallImageUrl"].iter()
        .find_map(|key| crate::public_cover(info[*key].as_str()?))
}

/// pixels asked from the server; its share page offers 300.
const COVER_SIZE: &str = "512";

/// the song's cover on your own server, public through its share: Navidrome's share page names it
/// (`og:image`, `/share/img/<token>?size=300`) and serves it without a login. token is the track's
/// id signed by the server.
fn cover(share_url: &str) -> Option<String> {
    let request = http::Request { method: http::Method::Get, url: share_url.to_string(), headers: Vec::new(), body: None, timeout_ms: Some(4000) };
    let page = match http::fetch(&request) {
        Ok(r) if r.status == 200 => String::from_utf8_lossy(&r.body).into_owned(),
        Ok(r) => {
            log::write(log::Level::Warn, &format!("share page answered {}", r.status));
            return None;
        }
        Err(e) => {
            log::write(log::Level::Warn, &format!("share page failed: {}", e.detail));
            return None;
        }
    };
    let url = og_image(&page)?;
    // only the server's own share images: same host as the share, the path Navidrome uses.
    let host = |u: &str| u.strip_prefix("https://").and_then(|r| r.split('/').next()).map(str::to_ascii_lowercase);
    if host(&url) != host(share_url) {
        return None;
    }
    image_url(&url)
}

/// Accept only Navidrome's public image path, never a signed-in Subsonic endpoint.
fn image_url(url: &str) -> Option<String> {
    let base = url.split('?').next()?;
    let (authority, path) = base.strip_prefix("https://")?.split_once('/')?;
    if authority.contains('@') || base.contains(['#', '\\']) || crate::public_https(base).is_none() {
        return None;
    }
    let token = path.strip_prefix("share/img/").or_else(|| path.rsplit_once("/share/img/").map(|(_, t)| t))?;
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
        return None;
    }
    let url = format!("{base}?size={COVER_SIZE}");
    (url.len() <= 256).then_some(url)
}

/// `og:image` of an HTML page.
fn og_image(page: &str) -> Option<String> {
    let at = page.find("property=\"og:image\"")?;
    // tag around it: Navidrome writes `<meta property="og:image" content="…">`.
    let start = page[..at].rfind('<')?;
    let end = at + page[at..].find('>')?;
    let tag = &page[start..end];
    let content = tag.split_once("content=\"")?.1.split('"').next()?;
    Some(content.replace("&amp;", "&"))
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}
