//! Music Assistant normally streams to a registered player. The exception is a
//! track added by URL, whose builtin mapping is the user's original stream.

use crate::{error, Api};
use nori_plugin_sdk::provider::{StreamSource, StreamUse};
use nori_plugin_sdk::types::{Error, ErrorKind};
use serde_json::{json, Value};
use std::net::IpAddr;
use url::{Host, Url};

fn stream_address(raw: &str) -> Option<String> {
    // Don't let the URL parser repair a malformed authority or silently drop a
    // newline from a URL before handing it to the native stream loader.
    let rest = raw.strip_prefix("http://").or_else(|| raw.strip_prefix("https://"))?;
    if rest.starts_with('/') || raw.contains(|c: char| c.is_control() || c.is_whitespace() || c == '\\') {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() || url.port() == Some(0) {
        return None;
    }
    let ip = match url.host()? {
        Host::Domain(name) => {
            let name = name.trim_end_matches('.');
            if name.is_empty() || name == "localhost" || name.ends_with(".localhost") {
                return None;
            }
            None
        }
        Host::Ipv4(addr) => Some(IpAddr::V4(addr)),
        Host::Ipv6(addr) => Some(IpAddr::V6(addr).to_canonical()),
    };
    if let Some(ip) = ip {
        let local = match ip {
            IpAddr::V4(addr) => addr.is_link_local() || addr.is_broadcast(),
            IpAddr::V6(addr) => addr.is_unicast_link_local(),
        };
        if local || ip.is_loopback() || ip.is_unspecified() || ip.is_multicast() {
            return None;
        }
    }
    Some(url.into())
}

pub(crate) fn source(api: &impl Api, id: &str, _max_kbps: Option<u32>, usage: StreamUse) -> Result<StreamSource, Error> {
    if matches!(usage, StreamUse::Download(_)) {
        return Err(error(ErrorKind::Unsupported, "Music Assistant downloads are unavailable"));
    }
    // A provider source can be requested speculatively. Never start, replace or
    // probe a player queue here, and never substitute a 30-second preview.
    let needs_player = || error(ErrorKind::Unsupported, "Choose a Music Assistant player for this track");
    let (track, requested) = if let Some(raw) = id.strip_prefix("builtin://track/") {
        // Asking item_by_uri about a builtin URL would make MA probe it even
        // if it had never been added. Only look up an existing library mapping.
        let url = stream_address(raw).ok_or_else(needs_player)?;
        let track = api.command(
            "music/get_library_item",
            json!({
                "media_type": "track", "provider_instance_id_or_domain": "builtin", "item_id": raw,
            }),
        )?;
        (track, Some(url))
    } else if id.strip_prefix("library://track/").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())) {
        (api.command("music/item_by_uri", json!({ "uri": id }))?, None)
    } else {
        return Err(needs_player());
    };
    if track["media_type"] != "track" || track["available"] == false || (requested.is_none() && track["uri"] != id) {
        return Err(needs_player());
    }
    let url = track["provider_mappings"]
        .as_array()
        .and_then(|mappings| {
            mappings.iter().find_map(|mapping| {
                if mapping["provider_domain"] != "builtin" || mapping["available"] == false {
                    return None;
                }
                let url = stream_address(mapping.get("item_id").and_then(Value::as_str)?)?;
                requested.as_ref().is_none_or(|raw| raw == &url).then_some(url)
            })
        })
        .ok_or_else(needs_player)?;
    Ok(StreamSource { url, length: None, part: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake(Value);

    impl Api for Fake {
        fn command(&self, command: &str, args: Value) -> Result<Value, Error> {
            match command {
                "music/item_by_uri" => assert_eq!(args, json!({"uri": "library://track/73"})),
                "music/get_library_item" => assert_eq!(
                    args,
                    json!({
                        "media_type": "track", "provider_instance_id_or_domain": "builtin", "item_id": "https://music.example/a.flac",
                    })
                ),
                _ => panic!("unexpected command {command}"),
            }
            Ok(self.0.clone())
        }

        fn base(&self) -> &str {
            "https://server.example"
        }
    }

    fn track() -> Fake {
        Fake(json!({
            "uri": "library://track/73", "media_type": "track",
            "metadata": { "preview": "https://music.example/preview" },
            "provider_mappings": [
                { "provider_domain": "another", "item_id": "https://music.example/web-link" },
                { "provider_domain": "builtin", "item_id": "https://music.example/gone", "available": false },
                { "provider_domain": "builtin", "item_id": "https://music.example/a.flac" }
            ]
        }))
    }

    #[test]
    fn only_a_confirmed_builtin_track_can_play_by_url() {
        for id in ["library://track/73", "builtin://track/https://music.example/a.flac"] {
            let stream = source(&track(), id, None, StreamUse::Playback).unwrap();
            assert_eq!(stream.url, "https://music.example/a.flac");
            assert_eq!((stream.length, stream.part), (None, None));
        }
        let mut changed = track();
        changed.0["provider_mappings"][2]["item_id"] = json!("https://music.example/different.flac");
        assert!(source(&changed, "builtin://track/https://music.example/a.flac", None, StreamUse::Playback).is_err());
    }

    #[test]
    fn no_other_mapping_or_preview_is_audio() {
        let mut item = track();
        item.0["provider_mappings"].as_array_mut().unwrap().pop();
        assert_eq!(source(&item, "library://track/73", None, StreamUse::Playback).unwrap_err().kind, ErrorKind::Unsupported);
        for (field, value) in [("available", json!(false)), ("media_type", json!("album")), ("uri", json!("library://track/99"))] {
            let mut item = track();
            item.0[field] = value;
            assert!(source(&item, "library://track/73", None, StreamUse::Playback).is_err());
        }
    }

    #[test]
    fn no_request_for_downloads_invalid_ids_or_managed_providers() {
        // Fake panics if any of these URIs reach the server.
        assert!(source(&track(), "library://track/12", None, StreamUse::Download(0)).is_err());
        for id in ["https://url", "library://album/1", "builtin://track/file:///music/a", "other://track/1", "library://track/abc"] {
            assert!(source(&track(), id, None, StreamUse::Playback).is_err());
        }
    }

    #[test]
    fn addresses_are_uncredentialed_http_streams() {
        for raw in [
            "file:///local",
            "javascript:alert(1)",
            "//example.org/music",
            "http:///missing.host",
            "http://user:pass@music.example/path",
            "http://localhost./music",
            "http://127.1/music",
            "https://[::ffff:127.0.0.1]/",
            "http://169.254.169.254/",
            "http://[fe80::a]/",
            "http://0.0.0.0/",
            "http://foo/\nbar",
            "http://host\\@attacker",
            "https://music.example/path#frag",
        ] {
            assert!(stream_address(raw).is_none(), "{raw}");
        }
        let lan = "http://192.168.1.50:8080/a%20song.flac?track=2";
        assert_eq!(stream_address(lan).as_deref(), Some(lan));
    }
}
