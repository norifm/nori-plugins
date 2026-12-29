//! Music Assistant's HTTP API returns the command result directly. Keep the token
//! in the Authorization header, including when a reverse proxy adds a path prefix.

use nori_plugin_sdk::http::{self, Method, Request, Response};
use nori_plugin_sdk::provider::Profile;
use nori_plugin_sdk::types::{Error, ErrorKind, Header};
use serde_json::{json, Value};
use std::cell::{Cell, OnceCell};
use url::Url;

use crate::{error, Api};

type Fetch = fn(&Request) -> Result<Response, Error>;

pub(crate) struct Connection {
    pub profile_id: String,
    base: String,
    token: String,
    user: String,
    identity: OnceCell<Identity>,
    pub expired: Cell<bool>,
    fetch: Fetch,
}

struct Identity {
    account: String,
    username: String,
}

fn address(raw: &str) -> Result<String, Error> {
    let invalid = || error(ErrorKind::Refused, "Enter a Music Assistant server address without credentials, query, or fragment.");
    let input = raw.trim();
    if input.is_empty() || input.contains(['\\', '?', '#']) || input.chars().any(char::is_whitespace) {
        return Err(invalid());
    }
    let url = if input.contains("://") { input.to_owned() } else { format!("https://{input}") };
    let (_, rest) = url.split_once("://").ok_or_else(invalid)?;
    let authority = rest.split('/').next().unwrap_or_default();
    if authority.is_empty() || authority.contains('@') {
        return Err(invalid());
    }
    let url = Url::parse(&url).map_err(|_| invalid())?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() || url.port() == Some(0) {
        return Err(invalid());
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

fn invalid_response() -> Error {
    error(ErrorKind::Parse, "Invalid response from Music Assistant.")
}

fn field<'a>(object: &'a Value, name: &str) -> Result<&'a str, Error> {
    object[name].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(invalid_response)
}

impl Connection {
    pub fn new(profile: &Profile) -> Result<Self, Error> {
        let token = profile.api_key.trim();
        if token.is_empty() || !token.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(error(ErrorKind::Unauthorized, "Enter a Music Assistant access token."));
        }
        Ok(Self {
            profile_id: profile.id.clone(),
            base: address(&profile.address)?,
            token: token.to_owned(),
            user: profile.user.clone(),
            identity: OnceCell::new(),
            expired: Cell::new(false),
            fetch: http::fetch,
        })
    }

    pub fn same_profile(&self, other: &Self) -> bool {
        self.profile_id == other.profile_id && self.base == other.base && self.token == other.token && self.user == other.user
    }

    fn send(&self, payload: Option<Value>) -> Result<Value, Error> {
        let mut request = Request { method: Method::Get, url: format!("{}/info", self.base), headers: Vec::new(), body: None, timeout_ms: Some(15_000) };
        if let Some(payload) = payload {
            request.method = Method::Post;
            request.url = format!("{}/api", self.base);
            request.headers = vec![
                Header { name: "Authorization".into(), value: format!("Bearer {}", self.token) },
                Header { name: "Content-Type".into(), value: "application/json".into() },
            ];
            request.body = Some(payload.to_string().into_bytes());
        }
        let response = (self.fetch)(&request).map_err(|e| {
            let message = match e.kind {
                ErrorKind::Refused => "Check the plugin's network permissions for this server.",
                _ => "Could not reach Music Assistant.",
            };
            error(e.kind, message)
        })?;
        let kind = match response.status {
            200..=299 => {
                if response.status == 204 {
                    return Ok(Value::Null);
                }
                // Never echo proxy responses or raw serde errors into the log.
                return serde_json::from_slice(&response.body).map_err(|_| invalid_response());
            }
            401 => {
                self.expired.set(true);
                ErrorKind::Unauthorized
            }
            403 => ErrorKind::Refused,
            404 => ErrorKind::NotFound,
            408 | 504 => ErrorKind::Timeout,
            _ => ErrorKind::Other,
        };
        Err(error(kind, format!("Music Assistant returned HTTP {}.", response.status)))
    }

    fn identify(&self) -> Result<&Identity, Error> {
        // The worker can serve other profiles in between calls. A revoked
        // token must not keep reporting its old account or retry for each shelf.
        if self.expired.get() {
            return Err(error(ErrorKind::Unauthorized, "Update the Music Assistant access token."));
        }
        if let Some(identity) = self.identity.get() {
            return Ok(identity);
        }
        let info = self.send(None)?;
        let server = field(&info, "server_id")?;
        if info["schema_version"].as_u64().ok_or_else(invalid_response)? < 65 {
            return Err(error(ErrorKind::Unsupported, "Music Assistant API schema 65 or newer is required."));
        }
        let user = self.send(Some(json!({"message_id":"nori","command":"auth/me","args":{}})))?;
        let username = field(&user, "username")?;
        let account = json!([server, field(&user, "user_id")?]).to_string();
        if !self.user.is_empty() && self.user != username {
            return Err(error(ErrorKind::Refused, "The Music Assistant user changed. Add a new profile for this account."));
        }
        Ok(self.identity.get_or_init(|| Identity { account, username: username.into() }))
    }

    pub fn check(&self, mut profile: Profile) -> Result<Profile, Error> {
        let identity = self.identify()?;
        profile.address.clone_from(&self.base);
        profile.api_key.clone_from(&self.token);
        profile.user.clone_from(&identity.username);
        if profile.name.trim().is_empty() {
            profile.name = "Music Assistant".to_owned();
        }
        Ok(profile)
    }

    pub fn account_id(&self) -> Option<String> {
        self.identify().ok().map(|identity| identity.account.clone())
    }
}

impl Api for Connection {
    fn command(&self, command: &str, args: Value) -> Result<Value, Error> {
        self.identify()?;
        self.send(Some(json!({"message_id":"nori", "command":command, "args":args})))
    }

    fn base(&self) -> &str {
        &self.base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Profile {
        Profile {
            id: "profile".into(),
            address: "  https://home.example/ma/  ".into(),
            name: String::new(),
            user: String::new(),
            password: String::new(),
            api_key: "  example-token ".into(),
        }
    }

    fn reply(status: u16, value: Value) -> Result<Response, Error> {
        Ok(Response { status, headers: vec![], body: value.to_string().into_bytes() })
    }

    fn server(request: &Request) -> Result<Response, Error> {
        if request.method == Method::Get {
            assert_eq!(request.url, "https://home.example/ma/info");
            assert!(request.headers.is_empty() && request.body.is_none());
            return reply(200, json!({"schema_version":133,"server_id":"server"}));
        }
        assert_eq!(request.url, "https://home.example/ma/api");
        assert_eq!(request.method, Method::Post);
        assert!(request.headers.iter().any(|h| h.name == "Authorization" && h.value == "Bearer example-token"));
        let body: Value = serde_json::from_slice(request.body.as_ref().unwrap()).unwrap();
        assert_eq!(body["message_id"], "nori");
        assert_eq!(body["args"], json!({}));
        match body["command"].as_str().unwrap() {
            "auth/me" => reply(200, json!({"username":"alex","user_id":"account"})),
            "players/all" => reply(403, json!("sensitive response")),
            "providers" => reply(401, json!("sensitive response")),
            _ => panic!("unexpected command"),
        }
    }

    #[test]
    fn addresses_and_tokens_are_validated_before_network_access() {
        assert_eq!(address("host:8095/assistant///").unwrap(), "https://host:8095/assistant");
        assert_eq!(address("http://[::1]:8095/").unwrap(), "http://[::1]:8095");
        for raw in ["", "ftp://host", "http://", "https:///host", "https://a@b", "host/?s=secret", "a#p", "host:0", "h\\x", "a\nb"] {
            assert!(address(raw).is_err(), "{raw}");
        }
        for key in ["", "   ", "a b", "a\r\nAuthorization: b", "a\0b"] {
            assert!(Connection::new(&Profile { api_key: key.into(), ..profile() }).is_err());
        }
    }

    #[test]
    fn setup_checks_identity_and_preserves_a_proxy_prefix() {
        let mut connection = Connection::new(&profile()).unwrap();
        connection.fetch = server;
        let checked = connection.check(profile()).unwrap();
        assert_eq!(checked.user, "alex");
        assert_eq!(checked.name, "Music Assistant");
        assert_eq!(checked.address, "https://home.example/ma");
        assert_eq!(checked.api_key, "example-token");
        assert_eq!(connection.account_id().unwrap(), r#"["server","account"]"#);
        let mut wrong = Connection::new(&Profile { user: "different".into(), ..checked }).unwrap();
        wrong.fetch = server;
        assert_eq!(wrong.command("players/all", json!({})).unwrap_err().kind, ErrorKind::Refused);
        assert!(wrong.account_id().is_none());
    }

    #[test]
    fn permission_denial_does_not_expire_the_profile_or_echo_secrets() {
        let mut connection = Connection::new(&profile()).unwrap();
        connection.fetch = server;
        let denied = connection.command("players/all", json!({})).unwrap_err();
        assert_eq!(denied.kind, ErrorKind::Refused);
        assert!(!denied.detail.contains("sensitive"));
        assert!(!connection.expired.get());
        assert_eq!(connection.command("providers", json!({})).unwrap_err().kind, ErrorKind::Unauthorized);
        assert!(connection.expired.get());
        connection.fetch = |_| panic!("a revoked token must not be sent again");
        assert!(connection.account_id().is_none());
        assert_eq!(connection.command("providers", json!({})).unwrap_err().kind, ErrorKind::Unauthorized);
    }

    #[test]
    fn old_or_malformed_servers_do_not_receive_a_token() {
        let mut connection = Connection::new(&profile()).unwrap();
        connection.fetch = |req| {
            assert!(req.headers.is_empty());
            reply(200, json!({"schema_version":64, "server_id":"old"}))
        };
        assert_eq!(connection.check(profile()).unwrap_err().kind, ErrorKind::Unsupported);
        connection.fetch = |req| {
            assert!(req.headers.is_empty());
            Ok(Response { status: 200, headers: vec![], body: b"<html>secrets</html>".to_vec() })
        };
        let failure = connection.check(profile()).unwrap_err();
        assert_eq!(failure.kind, ErrorKind::Parse);
        assert!(!failure.detail.contains("secrets"));
    }
}
