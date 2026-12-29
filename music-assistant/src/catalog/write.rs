use nori_plugin_sdk::provider::{Change, StarKind};
use nori_plugin_sdk::types::{Error, ErrorKind};
use serde_json::{json, Value};

use super::{get, invalid, related, rows, text, Catalog};
use crate::{error, Api};

// nori removes by index among visible songs. A mixed playlist can also
// contain podcasts, unavailable tracks and multiple copies of the same song.
pub(super) struct Displayed {
    uri: String,
    tracks: Vec<(Option<u64>, String)>,
}

impl Displayed {
    pub(super) fn new<'a>(uri: String, visible: impl Iterator<Item = &'a Value>) -> Self {
        let tracks = visible.map(|row| (row["position"].as_u64(), row["uri"].as_str().unwrap_or_default().into())).collect();
        Self { uri, tracks }
    }
}

fn library_id(item: &Value) -> Result<&str, Error> {
    if item["provider"] != "library" {
        return Err(error(ErrorKind::Refused, "This item is outside the Music Assistant library"));
    }
    text(&item["item_id"]).ok_or_else(invalid)
}

fn editable(api: &impl Api, uri: &str) -> Result<Value, Error> {
    let item = get(api, uri, "playlist")?;
    if item["uri"] != uri || item["is_editable"] != true {
        return Err(error(ErrorKind::Refused, "Music Assistant playlist is read-only"));
    }
    library_id(&item)?;
    Ok(item)
}

fn append(api: &impl Api, item: &Value, songs: Vec<String>) -> Result<(), Error> {
    if !songs.is_empty() {
        api.command("music/playlists/add_playlist_tracks", json!({"db_playlist_id":library_id(item)?, "uris":songs}))?;
    }
    Ok(())
}

impl Catalog {
    pub(crate) fn remove(&mut self, api: &impl Api, uri: &str, order: &[String], index: u32) -> Result<(), Error> {
        let stale = || error(ErrorKind::Refused, "Refresh the Music Assistant playlist before removing a track");
        let shown = self.playlist.as_ref().filter(|p| p.uri == uri).ok_or_else(stale)?;
        // A background read can replace the cached mapping while an older page stays visible.
        if !shown.tracks.iter().map(|(_, id)| id).eq(order) {
            return Err(stale());
        }
        let Some((Some(position), song)) = shown.tracks.get(index as usize) else { return Err(stale()) };
        let item = editable(api, uri)?;
        let current = related(api, &item, "music/playlists/playlist_tracks", 0)?;
        let visible = rows(&current)?.iter().filter(|row| self.visible(row, "track"));
        let actual = visible.map(|row| (row["position"].as_u64(), row["uri"].as_str()));
        let expected = shown.tracks.iter().map(|(pos, id)| (*pos, Some(id.as_str())));
        if *position == 0 || !actual.eq(expected) {
            return Err(stale());
        }
        api.command(
            "music/playlists/remove_playlist_tracks",
            json!({"db_playlist_id":library_id(&item)?, "positions_to_remove":[position], "uris":[song]}),
        )?;
        self.playlist = None;
        Ok(())
    }

    pub(crate) fn write(&mut self, api: &impl Api, change: Change) -> Result<(), Error> {
        match change {
            Change::Star((kind, uri, on)) => {
                if on {
                    api.command("music/favorites/add_item", json!({"item":uri}))?;
                } else {
                    let media = match kind {
                        StarKind::Album => "album",
                        StarKind::Song => "track",
                        StarKind::Artist => "artist",
                        StarKind::Playlist => "playlist",
                    };
                    let item = get(api, &uri, media)?;
                    api.command("music/favorites/remove_item", json!({"media_type":media, "library_item_id":library_id(&item)?}))?;
                }
                self.offsets.clear();
            }
            Change::CreatePlaylist((name, songs)) => {
                let item = api.command("music/playlists/create_playlist", json!({"name":name}))?;
                append(api, &item, songs)?;
            }
            Change::AddToPlaylist((uri, songs)) => append(api, &editable(api, &uri)?, songs)?,
            // A bare index from an older host cannot identify the row after another read.
            Change::RemoveFromPlaylist(_) => return Err(error(ErrorKind::Refused, "Update nori to remove Music Assistant playlist tracks safely")),
            Change::RenamePlaylist((uri, name)) => {
                let mut item = editable(api, &uri)?;
                item["name"] = json!(name);
                item["sort_name"] = json!(name);
                api.command("music/playlists/update", json!({"item_id":library_id(&item)?, "update":item, "overwrite":true}))?;
            }
            Change::DeletePlaylist(uri) => {
                let item = editable(api, &uri)?;
                api.command("music/library/remove_item", json!({"media_type":"playlist", "library_item_id":library_id(&item)?, "recursive":false}))?;
                self.playlist = None;
            }
            Change::Scrobble(_) => return Err(error(ErrorKind::Unsupported, "Music Assistant records plays on its players")),
        }
        Ok(())
    }
}
