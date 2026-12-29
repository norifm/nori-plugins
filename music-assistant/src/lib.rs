//! Music Assistant as a library and an output for nori.

mod api;
mod cast;
mod catalog;
mod playback;
mod receiver;

use api::Connection;
use nori_plugin_sdk::hooks::Event;
use nori_plugin_sdk::provider::{
    AccountState, Change, Field, FieldSpec, LibrarySection, Page, Profile, ProfileRules, ProviderInfo, Request, StreamSource, StreamUse,
};
use nori_plugin_sdk::types::{Error, ErrorKind};
use nori_plugin_sdk::{notices, Account, Category, Hook, Hooks, Lifecycle, Manifest, Permission, Provider};
use serde_json::Value;

trait Api {
    fn command(&self, command: &str, args: Value) -> Result<Value, Error>;
    fn base(&self) -> &str;
}

fn error(kind: ErrorKind, detail: impl Into<String>) -> Error {
    Error { kind, detail: detail.into() }
}

#[derive(Default)]
struct MusicAssistant {
    connection: Option<Connection>,
    catalog: catalog::Catalog,
    cast: cast::Cast,
    receiver: receiver::Session,
    suggested_player: bool,
}

impl MusicAssistant {
    fn close(&mut self) {
        if let Some(old) = self.connection.take() {
            self.cast.reset(&old);
        }
        self.catalog = catalog::Catalog::default();
        self.suggested_player = false;
    }
}

fn connected(connection: &Option<Connection>) -> Result<&Connection, Error> {
    connection.as_ref().ok_or_else(|| error(ErrorKind::Unauthorized, "Check the Music Assistant profile."))
}

impl Provider for MusicAssistant {
    fn info(&mut self) -> Option<ProviderInfo> {
        Some(ProviderInfo {
            fields: [Field::Name, Field::Address, Field::ApiKey].into_iter().map(|field| FieldSpec { field, advanced: false }).collect(),
            sign_in: vec![],
            identities: None,
        })
    }

    fn ready(&mut self, profile: Profile) -> bool {
        Connection::new(&profile).is_ok()
    }

    fn check(&mut self, profile: Profile) -> Result<Profile, Error> {
        Connection::new(&profile)?.check(profile)
    }

    fn open(&mut self, profile: Profile) {
        let next = Connection::new(&profile).ok();
        if let (Some(old), Some(new)) = (&self.connection, &next) {
            if old.same_profile(new) && !old.expired.get() {
                return;
            }
        }
        self.close();
        self.connection = next;
    }

    fn rules(&mut self, _: Profile, guest: bool) -> Option<ProfileRules> {
        use LibrarySection::*;
        Some(ProfileRules {
            account: !guest,
            downloads: false,
            radio: false,
            feed: false,
            stars: !guest,
            scrobbles: false,
            sections: if guest { vec![] } else { vec![Songs, Albums, Artists, Playlists, Favorites, History] },
            measures: false,
            ahead: Some(0),
        })
    }

    fn account(&mut self) -> Option<AccountState> {
        Some(match &self.connection {
            None => AccountState::SignedOut,
            Some(c) if c.expired.get() => AccountState::Ended,
            Some(_) => AccountState::SignedIn,
        })
    }

    fn sign_out(&mut self) {
        self.close();
    }

    fn read(&mut self, request: Request) -> Result<Page, Error> {
        self.catalog.read(connected(&self.connection)?, request)
    }

    fn write(&mut self, change: Change) -> Result<(), Error> {
        self.catalog.write(connected(&self.connection)?, change)
    }

    fn source(&mut self, id: String, kbps: Option<u32>, usage: StreamUse) -> Result<StreamSource, Error> {
        let answer = playback::source(connected(&self.connection)?, &id, kbps, usage);
        if matches!(usage, StreamUse::Playback) && matches!(&answer, Err(e) if e.kind == ErrorKind::Unsupported) && !self.suggested_player {
            self.suggested_player = true;
            notices::show(notices::Tone::Problem, "choose_player", &[]);
        }
        answer
    }
}

impl nori_plugin_sdk::PlaylistRows for MusicAssistant {
    fn edit_row(&mut self, list: String, order: Vec<String>, from: u32, to: Option<u32>) -> Result<(), Error> {
        if to.is_some() {
            return Err(error(ErrorKind::Unsupported, "Music Assistant does not support moving playlist tracks"));
        }
        self.catalog.remove(connected(&self.connection)?, &list, &order, from)
    }
}

impl Account for MusicAssistant {
    fn id(&mut self) -> Option<String> {
        self.connection.as_ref()?.account_id()
    }
}

impl Lifecycle for MusicAssistant {
    fn action(&mut self, id: String) {
        if let Some(api) = &self.connection {
            self.cast.action(api, &api.profile_id, &id);
        }
    }
}

impl Hooks for MusicAssistant {
    fn on(&mut self, event: Event) {
        if let Some(api) = &self.connection {
            self.cast.event(api, &api.profile_id, event);
        }
    }
}

const MANIFEST: Manifest = Manifest {
    // At profile setup the new server isn't yet the active profile. Public
    // addresses require nori's separate network grant.
    net: &["lan", "server", "*"],
    category: Category::Service,
    cover_sizes: &[80, 160, 256, 512, 1024],
    permissions: &[Permission::PlaybackRead, Permission::PlaybackControl],
    hooks: &[Hook::OutputPicker, Hook::PlaybackStarted, Hook::PlaybackPaused, Hook::SongChanged, Hook::ProfileOpened],
    ..Manifest::new("community.music-assistant")
};

nori_plugin_sdk::plugin!(MusicAssistant, MANIFEST, provider, account, lifecycle, hooks, playlist_rows, receiver);
