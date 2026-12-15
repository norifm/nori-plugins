//! Discord's local RPC (IPC) protocol, over Discord's own pipe (`discord-ipc-0` to `-9`), which nori
//! opens for the plugin once the user allows it (`pipes`, plugin API 8). Desktop only: Android has no pipes.
//!
//! Discord frame: opcode (u32 LE), length (u32 LE), JSON.
//! Opcodes:
//! 0 handshake
//! 1 frame
//! 2 close
//! 3 ping
//! 4 pong

use std::time::{Duration, Instant};

#[cfg(not(test))]
use nori_plugin_sdk::pipes::Pipe;
#[cfg(test)]
use crate::tests::Pipe;
use nori_plugin_sdk::types::ErrorKind;
use serde_json::{json, Value};

/// each of Discord's pipes, tried in turn: a second client (Canary, PTB) takes the next number.
const PIPES: u32 = 10;
const CONNECT_MS: u32 = 300;
const READY_MS: u64 = 3000;
const REPLY_MS: u64 = 2000;
/// the pid Discord is told the activity belongs to. A plugin has no process of its own to name, and
/// Discord wants a nonzero one; the activity ends with the pipe anyway, when nori closes it.
const PID: u32 = 1;

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

const TIMED_OUT: &str = "Discord didn't answer in time";

/// why is there no connection for the status row.
#[derive(Debug, Clone)]
pub enum Fail {
    /// nori won't open Discord's pipe: the user hasn't allowed it on the plugin's page.
    NotAllowed,
    /// this nori has no pipes at all: Android.
    NoPipes,
    /// no Discord pipe: Discord's desktop app isn't running.
    NoDiscord,
    /// Discord closed the connection (bad client id and the like), with its message.
    Refused(String),
    /// anything else: a broken pipe, a timeout, garbage.
    Broken(String),
}

pub struct Conn {
    pipe: Pipe,
    buf: Vec<u8>,
    nonce: u64,
}

impl Conn {
    /// opens Discord's pipe and does its handshake for `client_id`.
    pub fn open(client_id: &str) -> Result<Conn, Fail> {
        let mut last = Fail::NoDiscord;
        for n in 0..PIPES {
            match Pipe::connect(&format!("discord-ipc-{n}"), CONNECT_MS) {
                Ok(pipe) => return Conn { pipe, buf: Vec::new(), nonce: 0 }.handshake(client_id),
                // nori refuses a pipe the user hasn't allowed, the same for every name. it also refuses another
                // user's pipe, a 9th open pipe and a stopped plugin, but this plugin holds one pipe at most,
                // and a stopped plugin shows no status.
                Err(e) if e.kind == ErrorKind::Refused => return Err(Fail::NotAllowed),
                // Android: nori opens no pipes there, and Discord's app has none to open.
                Err(e) if e.kind == ErrorKind::Unsupported => return Err(Fail::NoPipes),
                // no pipe, check next one
                Err(e) if e.kind == ErrorKind::NotFound => {}
                Err(e) => last = Fail::Broken(e.detail),
            }
        }
        Err(last)
    }

    fn handshake(mut self, client_id: &str) -> Result<Conn, Fail> {
        let conn = &mut self;
        conn.send(OP_HANDSHAKE, &json!({ "v": 1, "client_id": client_id }))?;
        // READY, or a close saying why not
        let (op, body) = conn.frame(Duration::from_millis(READY_MS))?;
        if op == OP_FRAME && body["evt"] == "READY" {
            // READY and CLOSE can arrive in the same read.
            if !conn.is_open() {
                return Err(Fail::NoDiscord);
            }
            Ok(self)
        } else {
            Err(Fail::Refused(message(&body)))
        }
    }

    /// No request is outstanding here. Drain queued frames before sharing, since a PING
    /// can precede a CLOSE. A quiet pipe is ready. A partial frame or EOF isn't.
    pub fn is_open(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_millis(CONNECT_MS.into());
        while Instant::now() < deadline {
            if self.buf.is_empty() {
                match self.pipe.read(16 * 1024, 1) {
                    Ok(bytes) if bytes.is_empty() => return false,
                    Ok(bytes) => self.buf = bytes,
                    Err(e) => return e.kind == ErrorKind::Timeout,
                }
            }
            if self.read_frame(deadline).is_err() {
                return false;
            }
        }
        false
    }

    /// sets the activity (status row) for the plugin's client id, or clears it if `None`
    pub fn set_activity(&mut self, activity: Option<Value>) -> Result<(), Fail> {
        self.nonce += 1;
        let nonce = self.nonce.to_string();
        let cmd = json!({
            "cmd": "SET_ACTIVITY",
            "args": { "pid": PID, "activity": activity },
            "nonce": nonce,
        });
        self.send(OP_FRAME, &cmd)?;
        loop {
            let (op, body) = self.frame(Duration::from_millis(REPLY_MS))?;
            if op != OP_FRAME || body["nonce"] != nonce.as_str() {
                continue;
            }
            return if body["evt"] == "ERROR" { Err(Fail::Refused(message(&body["data"]))) } else { Ok(()) };
        }
    }

    fn send(&mut self, op: u32, body: &Value) -> Result<(), Fail> {
        let json = body.to_string().into_bytes();
        let mut frame = Vec::with_capacity(8 + json.len());
        frame.extend_from_slice(&op.to_le_bytes());
        frame.extend_from_slice(&(json.len() as u32).to_le_bytes());
        frame.extend_from_slice(&json);
        self.pipe.write(&frame).map_err(|e| Fail::Broken(e.detail))
    }

    /// read frame, pong if ping, close if close, or return the opcode and JSON body
    /// timeout is for the whole frame, not just the body
    fn frame(&mut self, timeout: Duration) -> Result<(u32, Value), Fail> {
        let deadline = Instant::now() + timeout;
        loop {
            let (op, body) = self.read_frame(deadline)?;
            if op != OP_PING {
                return Ok((op, body));
            }
        }
    }

    fn read_frame(&mut self, deadline: Instant) -> Result<(u32, Value), Fail> {
        let left = deadline.saturating_duration_since(Instant::now());
        let head = self.read_exact(8, left)?;
        let op = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
        let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        if len > 64 * 1024 {
            return Err(Fail::Broken(format!("a frame of {len} bytes")));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        let body = self.read_exact(len, left.max(Duration::from_millis(200)))?;
        let body: Value = serde_json::from_slice(&body).map_err(|e| Fail::Broken(e.to_string()))?;
        match op {
            OP_PING => self.send(OP_PONG, &body)?,
            OP_CLOSE => return Err(Fail::Refused(message(&body))),
            _ => {}
        }
        Ok((op, body))
    }

    /// exactly `n` bytes, from what was read before and then the socket, bytes past `n` stay buffered.
    /// nightmare nightmare nightmare
    fn read_exact(&mut self, n: usize, timeout: Duration) -> Result<Vec<u8>, Fail> {
        let deadline = Instant::now() + timeout;
        while self.buf.len() < n {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Fail::Broken(TIMED_OUT.into()));
            }
            let got = self.pipe.read(16 * 1024, left.as_millis().max(1) as u32).map_err(|e| match e.kind {
                ErrorKind::Timeout => Fail::Broken(TIMED_OUT.into()),
                _ => Fail::Broken(e.detail),
            })?;
            if got.is_empty() {
                return Err(Fail::Broken(format!("{} closed the connection", "Discord")));
            }
            self.buf.extend_from_slice(&got);
        }
        Ok(self.buf.drain(..n).collect())
    }
}

fn message(body: &Value) -> String {
    body["message"].as_str().or(body["data"]["message"].as_str()).unwrap_or("no reason given").to_string()
}
