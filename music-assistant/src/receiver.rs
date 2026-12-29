//! Music Assistant owns the queue. Its API connection must sign in before the
//! Sendspin proxy can bind the private player to the same token.
mod queue;
mod sendspin;
#[cfg(test)]
mod tests;

use nori_plugin_sdk::receiver::{Action, Connection, Control, Event};
use nori_plugin_sdk::Receiver;
use serde_json::{json, Value};

use crate::MusicAssistant;

const API: u8 = 0;
const AUDIO: u8 = 1;
const SECOND: i64 = 1_000_000;

#[derive(Default)]
pub(crate) struct Session {
    player: Option<Player>,
    wake: Option<i64>,
}

#[derive(PartialEq, Eq)]
enum Phase {
    Connecting,
    SigningIn,
    OpeningPlayer,
    AuthorizingPlayer,
    Hello,
    Syncing,
    Running,
    Backoff,
}

struct Player {
    config: Connection,
    phase: Phase,
    server: Option<String>,
    deadline: Option<i64>,
    retry_seconds: i64,
    spin: sendspin::Stream,
    queue: queue::Mirror,
}

enum Fault {
    Lost,
    Refused(&'static str),
}

fn send(channel: u8, message: Value) -> Action {
    Action::Send((channel, message.to_string()))
}

impl Receiver for MusicAssistant {
    fn receive(&mut self, event: Event, now_us: i64) -> Vec<Action> {
        self.receiver.receive(event, now_us)
    }
}

impl Session {
    fn receive(&mut self, event: Event, now: i64) -> Vec<Action> {
        let mut out = Vec::new();
        if matches!(event, Event::Wake | Event::Open(_) | Event::Close) {
            self.wake = None;
        }
        match event {
            Event::Open(config) => {
                if self.player.take().is_some() {
                    close(&mut out);
                }
                if config.device_id.trim().is_empty() || config.api_key.trim().is_empty() {
                    out.push(Action::Failure("Check the Music Assistant profile.".into()));
                    return out;
                }
                let mut player = Player {
                    phase: Phase::Connecting,
                    server: None,
                    config,
                    deadline: None,
                    retry_seconds: 1,
                    spin: Default::default(),
                    queue: Default::default(),
                };
                player.connect(now, &mut out);
                self.player = Some(player);
            }
            Event::Close => {
                if let Some(player) = self.player.take() {
                    // A plain socket loss keeps the player available for reconnection.
                    if matches!(player.phase, Phase::Syncing | Phase::Running) {
                        out.push(send(AUDIO, json!({"type":"client/goodbye","payload":{"reason":"user_request"}})));
                    }
                    close(&mut out);
                }
                return out;
            }
            event => {
                let Some(player) = &mut self.player else { return out };
                if let Err(fault) = player.step(event, now, &mut out) {
                    out.clear();
                    close(&mut out);
                    player.queue.offline(&mut out);
                    match fault {
                        Fault::Refused(message) => {
                            self.player = None;
                            out.push(Action::Failure(message.into()));
                            return out;
                        }
                        Fault::Lost => {
                            if player.retry_seconds == 1 {
                                out.push(Action::Failure("Music Assistant player disconnected.".into()));
                            }
                            player.phase = Phase::Backoff;
                            player.deadline = Some(now.saturating_add(player.retry_seconds * SECOND));
                            player.retry_seconds = (2 * player.retry_seconds).min(60);
                            player.spin = Default::default();
                        }
                    }
                }
            }
        }
        // Keep a single one-shot timer. Queue time updates and unrelated API
        // notifications usually leave it untouched.
        if let Some(due) = self.player.as_ref().and_then(Player::next_wake) {
            if self.wake != Some(due) {
                let delay = due.saturating_sub(now).max(0) as u64;
                out.push(Action::WakeAfter(delay.div_ceil(1000).min(u32::MAX as u64) as u32));
                self.wake = Some(due);
            }
        }
        out
    }
}

fn close(out: &mut Vec<Action>) {
    out.extend([Action::Audio(None), Action::Clear, Action::End, Action::Disconnect]);
}

impl Player {
    fn connect(&mut self, now: i64, out: &mut Vec<Action>) {
        self.phase = Phase::Connecting;
        self.server = None;
        self.deadline = Some(now.saturating_add(15 * SECOND));
        out.push(Action::Connect((API, "/ws".into())));
    }

    fn next_wake(&self) -> Option<i64> {
        [self.deadline, self.spin.next_wake(), self.queue.next_wake()].into_iter().flatten().min()
    }

    fn step(&mut self, event: Event, now: i64, out: &mut Vec<Action>) -> Result<(), Fault> {
        if self.phase == Phase::Backoff {
            if matches!(event, Event::Wake) && self.deadline.is_some_and(|at| now >= at) {
                self.connect(now, out);
            } else if let Event::Command(command) = event {
                self.queue.command(command, out);
            }
            return Ok(());
        }
        match event {
            Event::Opened(API) if self.phase == Phase::Connecting => {
                self.phase = Phase::SigningIn;
                out.push(send(API, json!({"command":"auth", "message_id":"auth","args":{"token":self.config.api_key.trim()}})));
            }
            Event::Opened(AUDIO) if self.phase == Phase::OpeningPlayer => {
                self.phase = Phase::AuthorizingPlayer;
                out.push(send(AUDIO, json!({"type":"auth","token":self.config.api_key.trim(),"client_id":self.config.device_id})));
            }
            Event::Closed(API | AUDIO) => return Err(Fault::Lost),
            Event::Text((API, text)) => {
                if self.phase == Phase::SigningIn {
                    self.sign_in(&serde_json::from_str(&text).map_err(|_| Fault::Lost)?, out)?;
                } else if self.phase == Phase::Running {
                    self.queue.message(&self.config, &text, now, out)?;
                }
            }
            Event::Text((AUDIO, text)) => self.sendspin(serde_json::from_str(&text).map_err(|_| Fault::Lost)?, now, out)?,
            Event::Command(command) => {
                if self.phase == Phase::Running
                    && matches!(command, Control::Play | Control::Toggle | Control::Next | Control::Previous | Control::PlayAt(_) | Control::Replace(_))
                {
                    self.spin.refresh(now, out);
                }
                self.queue.command(command, out);
            }
            Event::Wake => {
                if self.deadline.is_some_and(|at| now >= at) {
                    return Err(Fault::Lost);
                }
                self.spin.wake(now, out)?;
            }
            _ => {}
        }
        if self.phase == Phase::Running {
            if self.queue.ready() {
                self.deadline = None;
                self.retry_seconds = 1;
            }
            self.queue.drive(&self.config.device_id, now, out)?;
        }
        Ok(())
    }

    fn sign_in(&mut self, message: &Value, out: &mut Vec<Action>) -> Result<(), Fault> {
        if message["message_id"] != "auth" {
            if let Some(id) = message["server_id"].as_str().filter(|s| !s.is_empty()) {
                self.server = Some(id.to_owned());
            }
            return Ok(());
        }
        let result = &message["result"];
        let user = &result["user"];
        if result["authenticated"] != true {
            return Err(Fault::Refused("Check the Music Assistant access token."));
        }
        let server = self.server.as_ref().ok_or(Fault::Lost)?;
        let id = user["user_id"].as_str().filter(|s| !s.is_empty()).ok_or(Fault::Lost)?;
        let account = json!([server, id]).to_string();
        if (!self.config.user.is_empty() && user["username"] != self.config.user) || (!self.config.account_id.is_empty() && self.config.account_id != account) {
            return Err(Fault::Refused("Music Assistant account changed. Sign in again."));
        }
        self.config.account_id = account;
        self.phase = Phase::OpeningPlayer;
        out.push(Action::Connect((AUDIO, "/sendspin".into())));
        Ok(())
    }
}
