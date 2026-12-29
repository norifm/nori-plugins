use nori_plugin_sdk::receiver::{Action, Framing};
use serde_json::{json, Value};

use super::{send, Fault, Phase, Player, AUDIO, SECOND};

const SYNC_INTERVAL: i64 = 15 * SECOND;

#[derive(Default)]
pub(super) struct Stream {
    sent: Option<i64>,
    synced: Option<i64>,
    offset: Option<i64>,
    playing: bool,
}

impl Stream {
    pub(super) fn next_wake(&self) -> Option<i64> {
        if let Some(sent) = self.sent {
            return Some(sent.saturating_add(10 * SECOND));
        }
        // Both WebSockets have server heartbeats. No clock traffic is needed
        // while no PCM timestamps are being consumed.
        self.synced.filter(|_| self.playing).map(|t| t.saturating_add(SYNC_INTERVAL))
    }

    pub(super) fn wake(&mut self, now: i64, out: &mut Vec<Action>) -> Result<(), Fault> {
        if self.next_wake().is_some_and(|at| now >= at) {
            if self.sent.is_some() {
                return Err(Fault::Lost);
            }
            self.measure(now, out);
        }
        Ok(())
    }

    pub(super) fn refresh(&mut self, now: i64, out: &mut Vec<Action>) {
        if self.sent.is_none() && self.synced.is_some_and(|t| now.saturating_sub(t) >= SYNC_INTERVAL) {
            self.measure(now, out);
        }
    }

    fn measure(&mut self, now: i64, out: &mut Vec<Action>) {
        self.sent = Some(now);
        out.push(send(AUDIO, json!({"type":"client/time","payload":{"client_transmitted":now}})));
    }

    fn time(&mut self, payload: &Value, now: i64, out: &mut Vec<Action>) -> bool {
        let Some(sent) = self.sent else { return false };
        if payload["client_transmitted"].as_i64() != Some(sent) || now < sent || now.abs_diff(sent) > 2_000_000 {
            return false;
        }
        let (Some(rx), Some(tx)) = (payload["server_received"].as_i64(), payload["server_transmitted"].as_i64()) else { return false };
        // The host adds this difference to each server timestamp. Use wide
        // intermediates because the two clocks can have unrelated epochs.
        let delta = (i128::from(sent) + i128::from(now) - i128::from(rx) - i128::from(tx)) / 2;
        let Ok(offset) = i64::try_from(delta) else { return false };
        if tx < rx {
            return false;
        }
        self.sent = None;
        self.synced = Some(sent);
        // Asymmetric network delay alone can move the midpoint by half
        // the round trip. Keep a still-plausible offset to avoid adding
        // silence or trimming PCM on every resync.
        let network = now.abs_diff(sent).saturating_sub(tx.abs_diff(rx));
        if self.offset.is_some_and(|old| old.abs_diff(offset) <= network / 2) {
            return false;
        }
        let first = self.offset.replace(offset).is_none();
        if self.playing {
            self.frame(out);
        }
        first
    }

    fn frame(&self, out: &mut Vec<Action>) {
        if let Some(offset_us) = self.offset {
            out.push(Action::Audio(Some(Framing { channel: AUDIO, tag: 4, offset_us })));
        }
    }
}

impl Player {
    pub(super) fn sendspin(&mut self, message: Value, now: i64, out: &mut Vec<Action>) -> Result<(), Fault> {
        let payload = &message["payload"];
        match message["type"].as_str() {
            Some("auth_ok") if self.phase == Phase::AuthorizingPlayer => {
                self.phase = Phase::Hello;
                // Older MA releases use the product name to recognize a
                // private app player. Newer ones look for the dedicated role.
                // Keep hello-level commands for the nine-byte PCM header.
                out.push(send(
                    AUDIO,
                    json!({
                        "type":"client/hello",
                        "payload":{
                            "version":1, "client_id":self.config.device_id, "name":self.config.device_name,
                            "device_info":{"manufacturer":"nori","product_name":"Mobile Application","software_version":env!("CARGO_PKG_VERSION")},
                            "supported_roles":["player@v1","_ma_builtin_client@v1"],
                            "player@v1_support":{
                                "supported_formats":[{"codec":"pcm","channels":2,"sample_rate":48000,"bit_depth":16}],
                                "buffer_capacity":1048576, "supported_commands":[]
                            }
                        }
                    }),
                ));
            }
            Some("server/hello") if self.phase == Phase::Hello => {
                self.phase = Phase::Syncing;
                self.spin.measure(now, out);
            }
            Some("server/time") if self.spin.time(payload, now, out) => {
                self.phase = Phase::Running;
                self.deadline = Some(now.saturating_add(15 * SECOND));
                out.push(send(
                    AUDIO,
                    json!({"type":"client/state","payload":{
                        "available":true, "player":{"output_delay_ms":0,"static_delay_ms":0,"supported_commands":[],"min_buffer_ms":500,"required_lead_time_ms":250}
                    }}),
                ));
            }
            Some("stream/start") if matches!(self.phase, Phase::Syncing | Phase::Running) => {
                let format = &payload["player"];
                if format["codec"] != "pcm" || format["channels"] != 2 || format["sample_rate"] != 48000 || format["bit_depth"] != 16 {
                    return Err(Fault::Refused("Music Assistant sent an unsupported audio format."));
                }
                out.push(Action::Clear);
                self.spin.playing = true;
                // An external player can start this stream after a long idle.
                // Keep accepting PCM while the new measurement is in flight.
                self.spin.frame(out);
                self.spin.refresh(now, out);
            }
            Some("stream/clear") if self.spin.playing => out.push(Action::Clear),
            Some("stream/end") if self.spin.playing => {
                self.spin.playing = false;
                out.extend([Action::Audio(None), Action::End]);
            }
            Some("auth_error") => return Err(Fault::Refused("Check the Music Assistant access token.")),
            Some("server/goodbye") => return Err(Fault::Lost),
            _ => {}
        }
        Ok(())
    }
}
