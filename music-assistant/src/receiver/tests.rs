use super::*;
use nori_plugin_sdk::receiver::Framing;

fn profile() -> Connection {
    Connection {
        profile_id: "home".into(),
        address: "https://music.example/ma/".into(),
        account_id: r#"["server","1"]"#.into(),
        user: "alex".into(),
        api_key: "example".into(),
        device_id: "local".into(),
        device_name: "Bedroom".into(),
    }
}

fn text(channel: u8, message: Value) -> Event {
    Event::Text((channel, message.to_string()))
}

fn sent(actions: &[Action], channel: u8) -> Value {
    actions
        .iter()
        .find_map(|action| match action {
            Action::Send((ch, text)) if *ch == channel => Some(serde_json::from_str(text).unwrap()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no message on channel {channel}: {actions:?}"))
}

fn response(request: &[Action], result: Value) -> Event {
    text(API, json!({"message_id":sent(request, API)["message_id"],"result":result}))
}

fn auth() -> Event {
    text(API, json!({"message_id":"auth","result":{"authenticated":true,"user":{"user_id":"1","username":"alex"}}}))
}

fn handshake(s: &mut Session) -> Vec<Action> {
    let a = s.receive(Event::Opened(API), 0);
    assert_eq!(sent(&a, API), json!({"command":"auth","message_id":"auth","args":{"token":"example"}}));
    assert!(s.receive(text(API, json!({"server_id":"server"})), 1).is_empty());
    assert!(matches!(s.receive(auth(), 2).as_slice(), [Action::Connect((AUDIO, path))] if path == "/sendspin"));
    let a = s.receive(Event::Opened(AUDIO), 3);
    assert_eq!(sent(&a, AUDIO), json!({"type":"auth","token":"example","client_id":"local"}));
    let a = s.receive(text(AUDIO, json!({"type":"auth_ok"})), 4);
    let hello = sent(&a, AUDIO);
    assert_eq!(hello["type"], "client/hello");
    assert_eq!(hello["payload"]["client_id"], "local");
    assert_eq!(hello["payload"]["player@v1_support"]["supported_formats"][0]["sample_rate"], 48000);
    let a = s.receive(text(AUDIO, json!({"type":"server/hello"})), 100);
    assert_eq!(sent(&a, AUDIO)["payload"]["client_transmitted"], 100);
    let a = s.receive(time(100, 520, 530), 150);
    assert_eq!(sent(&a, AUDIO)["type"], "client/state");
    assert_eq!(sent(&a, API)["command"], "player_queues/get");
    a
}

fn time(sent: i64, rx: i64, tx: i64) -> Event {
    text(AUDIO, json!({"type":"server/time","payload":{"client_transmitted":sent,"server_received":rx,"server_transmitted":tx}}))
}

fn snapshot(count: usize, index: u32) -> Value {
    json!({"queue_id":"local","state":"playing","items":count,"current_index":index,"elapsed_time":1.25})
}

fn push(event: &str, data: Value) -> Event {
    text(API, json!({"event":event,"object_id":"local","data":data}))
}

fn item(entry: usize, track: usize) -> Value {
    json!({"queue_item_id":format!("entry{entry}"),"media_item":{"uri":format!("library://track/{track}"),"name":"Track"}})
}

fn ready() -> Session {
    let mut s = Session::default();
    s.receive(Event::Open(profile()), 0);
    let get = handshake(&mut s);
    let page = s.receive(response(&get, snapshot(3, 0)), 200);
    let rows = json!([item(0, 7), item(1, 7), item(2, 8)]);
    let a = s.receive(response(&page, rows), 210);
    assert!(matches!(a.as_slice(), [Action::Replace(queue),Action::State(p)] if queue.songs.len() == 3 && p.changed && p.position_ms == 1250));
    s
}

#[test]
fn commands_wait_for_authenticated_clock_and_own_queue() {
    let mut s = Session::default();
    let a = s.receive(Event::Open(profile()), 0);
    assert!(matches!(a.as_slice(), [Action::Connect((API,path)),Action::WakeAfter(15000)] if path == "/ws"));
    assert!(s.receive(Event::Command(Control::Play), 0).is_empty());
    let get = handshake(&mut s);
    let a = s.receive(response(&get, Value::Null), 200);
    assert!(matches!(a.as_slice(), [Action::WakeAfter(350)]));
    assert!(s.receive(text(API, json!({"event":"queue_added","object_id":"other","data":snapshot(1,0)})), 300).is_empty());
    let retry = s.receive(Event::Wake, 350200);
    assert_eq!(sent(&retry, API)["command"], "player_queues/get");
    let a = s.receive(push("queue_added", snapshot(1, 0)), 350210);
    let play = sent(&a, API);
    assert_eq!(play["command"], "player_queues/play");
    assert_eq!(play["args"]["queue_id"], "local");
    assert!(s.receive(response(&retry, Value::Null), 350220).is_empty());
}

#[test]
fn auth_and_access_errors_stop_retries_without_exposing_credentials() {
    for account in [r#"["other","1"]"#, r#"["server","2"]"#, r#"["server","1"]"#] {
        let mut s = Session::default();
        s.receive(Event::Open(Connection { account_id: account.into(), ..profile() }), 0);
        s.receive(Event::Opened(API), 1);
        s.receive(text(API, json!({"server_id":"server"})), 2);
        let denied = text(API, json!({"message_id":"auth","error_code":22,"details":"example"}));
        let a = s.receive(if account == profile().account_id { denied } else { auth() }, 3);
        assert!(a.iter().any(|a| matches!(a, Action::Failure(msg) if !msg.contains("example"))));
        assert!(s.receive(Event::Wake, 90 * SECOND).is_empty());
    }
    let mut s = ready();
    let a = s.receive(Event::Command(Control::Pause), 220);
    let denied = text(API, json!({"message_id":sent(&a, API)["message_id"],"error_code":22}));
    let a = s.receive(denied, 230);
    assert!(a.iter().any(|a| matches!(a, Action::Disconnect)));
    assert!(s.receive(Event::Command(Control::Play), 240).is_empty());
}

fn stream(rate: u32) -> Event {
    text(AUDIO, json!({"type":"stream/start","payload":{"player":{"codec":"pcm","bit_depth":16,"channels":2,"sample_rate":rate}}}))
}

#[test]
fn clock_offset_converts_server_to_host_and_only_matching_replies_change_it() {
    let mut s = ready();
    let a = s.receive(stream(48000), 500);
    assert!(matches!(a.as_slice(), [Action::Clear, Action::Audio(Some(Framing { channel: AUDIO, tag: 4, offset_us: -400 })), Action::WakeAfter(15000)]));
    let t = 15 * SECOND + 100;
    let a = s.receive(Event::Wake, t);
    assert_eq!(sent(&a, AUDIO)["payload"]["client_transmitted"], t);
    assert!(s.receive(time(100, 400, 500), t + 5).is_empty());
    let a = s.receive(time(t, t - 150, t - 100), t + 150);
    assert!(matches!(a.as_slice(), [Action::Audio(Some(Framing { offset_us: 200, .. })), Action::WakeAfter(15000)]));
    assert!(matches!(s.receive(text(AUDIO, json!({"type":"stream/clear"})), t + 200).as_slice(), [Action::Clear]));
    assert!(matches!(s.receive(text(AUDIO, json!({"type":"stream/end"})), t + 300).as_slice(), [Action::Audio(None), Action::End]));
    let a = s.receive(stream(44100), t + 400);
    assert!(a.iter().any(|a| matches!(a, Action::Failure(_))));
    assert!(s.receive(Event::Wake, t + 50 * SECOND).is_empty());
}

#[test]
fn lost_time_reply_reconnects_both_sockets_and_close_cancels_backoff() {
    let mut s = ready();
    s.receive(stream(48000), 500);
    let t = 15 * SECOND + 100;
    s.receive(Event::Wake, t);
    let a = s.receive(Event::Wake, t + 10 * SECOND);
    assert!(a.iter().any(|a| matches!(a, Action::Disconnect)));
    assert!(matches!(a.last(), Some(Action::WakeAfter(1000))));
    assert!(s.receive(Event::Closed(AUDIO), t + 10 * SECOND).is_empty());
    let a = s.receive(Event::Wake, t + 11 * SECOND);
    assert!(matches!(a.first(), Some(Action::Connect((API, _)))));
    let a = s.receive(Event::Closed(API), t + 12 * SECOND);
    assert!(matches!(a.last(), Some(Action::WakeAfter(2000))));
    s.receive(Event::Close, t + 13 * SECOND);
    assert!(s.receive(Event::Wake, t + 14 * SECOND).is_empty());
}

#[test]
fn edits_use_occurrences_and_protect_both_sides_of_moves_even_when_repeat_wraps() {
    let mut s = ready();
    let a = s.receive(Event::Command(Control::PlayAt((1, 2025))), 230);
    assert_eq!(sent(&a, API)["args"], json!({"queue_id":"local","index":"entry1","seek_position":2}));
    let mut s = ready();
    for cmd in [Control::Remove(0), Control::Move((0, 1)), Control::Move((1, 0)), Control::Move((1, 1)), Control::Move((1, 3))] {
        assert!(s.receive(Event::Command(cmd), 240).is_empty());
    }
    let a = s.receive(Event::Command(Control::Move((2, 1))), 250);
    assert_eq!(sent(&a, API)["args"], json!({"queue_id":"local","queue_item_id":"entry2","pos_shift":-1}));
    let mut s = ready();
    let mut q = snapshot(3, 2);
    q["index_in_buffer"] = json!(0);
    let a = s.receive(push("queue_updated", q), 260);
    assert!(matches!(a.as_slice(), [Action::State(p)] if p.changed && p.index == Some(2)));
    for cmd in [Control::Clear, Control::Remove(2), Control::Move((1, 2))] {
        assert!(s.receive(Event::Command(cmd), 270).is_empty());
    }
    let a = s.receive(push("queue_updated", snapshot(3, 0)), 280);
    assert!(matches!(a.as_slice(), [Action::State(p)] if p.changed));
    let a = s.receive(Event::Command(Control::Clear), 290);
    assert_eq!(sent(&a, API)["args"]["item_id_or_index"], "entry2");
    let a = s.receive(response(&a, Value::Null), 300);
    assert_eq!(sent(&a, API)["args"]["item_id_or_index"], "entry1");
    let a = s.receive(response(&a, Value::Null), 310);
    assert_eq!(sent(&a, API)["command"], "player_queues/get");
}

#[test]
fn staged_selection_is_serial_and_ambiguous_duplicates_never_play() {
    for missing in [true, false] {
        let mut s = ready();
        let ids = [7, 9, 8, 7].map(|i| format!("library://track/{i}")).to_vec();
        let clear = s.receive(Event::Command(Control::Replace((ids, 3, false))), 220);
        assert_eq!(sent(&clear, API)["command"], "player_queues/clear");
        let add = s.receive(response(&clear, Value::Null), 230);
        assert_eq!(sent(&add, API)["args"]["option"], "add");
        assert!(s.receive(response(&clear, Value::Null), 235).is_empty());
        let query = s.receive(response(&add, Value::Null), 240);
        let mut rows = vec![item(1, 7), item(2, 8)];
        if !missing {
            rows.push(item(3, 7));
        }
        let page = s.receive(response(&query, snapshot(rows.len(), 0)), 250);
        let a = s.receive(response(&page, json!(rows)), 260);
        if missing {
            assert!(a.iter().any(|a| matches!(a, Action::Failure(_))));
            assert!(!a.iter().any(|a| matches!(a, Action::Send(_))));
        } else {
            assert_eq!(sent(&a, API)["command"], "player_queues/play_index");
            assert_eq!(sent(&a, API)["args"]["index"], "entry3");
        }
    }
}

#[test]
fn queue_changes_during_paging_restart_once_and_keep_external_slots() {
    let mut s = ready();
    let request = s.receive(push("queue_items_updated", snapshot(201, 0)), 220);
    let rows = (0..200).map(|i| item(i, i)).collect::<Vec<_>>();
    let next = s.receive(response(&request, json!(rows)), 230);
    assert_eq!(sent(&next, API)["args"]["offset"], 200);
    for _ in 0..3 {
        assert!(s.receive(push("queue_items_updated", snapshot(2, 1)), 240).is_empty());
    }
    let again = s.receive(response(&next, json!([item(200, 3)])), 250);
    assert_eq!(sent(&again, API)["args"]["offset"], 0);
    let rows = json!([{"queue_item_id":"external","name":"Announcement"},item(42,7)]);
    let a = s.receive(response(&again, rows), 260);
    assert!(
        matches!(a.as_slice(), [Action::Replace(q),Action::State(p)] if q.songs.len() == 2 && q.songs[0].title == "Announcement" && p.index == Some(1) && p.changed)
    );
    let a = s.receive(push("queue_time_updated", json!(5.125)), 270);
    assert!(matches!(a.as_slice(), [Action::State(p)] if p.position_ms == 5125 && !p.changed));
}

#[test]
fn playback_and_queue_options_are_sent_to_the_private_player() {
    for (control, name, args) in [
        (Control::Play, "play", json!({})),
        (Control::Pause, "pause", json!({})),
        (Control::Toggle, "play_pause", json!({})),
        (Control::Next, "next", json!({})),
        (Control::Previous, "previous", json!({})),
        (Control::Stop, "stop", json!({})),
        (Control::Seek(3210), "seek", json!({"position":3})),
        (Control::Repeat(1), "repeat", json!({"repeat_mode":"one"})),
        (Control::Shuffle(true), "shuffle", json!({"shuffle_enabled":true})),
        (Control::Remove(1), "delete_item", json!({"item_id_or_index":"entry1"})),
        (Control::Enqueue((vec!["library://track/7".into()], true)), "play_media", json!({"media":["library://track/7"],"option":"next"})),
        (
            Control::Replace((vec!["library://track/8".into()], 0, false)),
            "play_media",
            json!({"media":["library://track/8"],"option":"replace","shuffle":false}),
        ),
    ] {
        let mut s = ready();
        let a = s.receive(Event::Command(control), 220);
        let sent = sent(&a, API);
        let mut args = args;
        args["queue_id"] = json!("local");
        assert_eq!(sent["command"], format!("player_queues/{name}"));
        assert_eq!(sent["args"], args);
    }
    let mut s = ready();
    for id in ["ext-9", "https://track/abc", "file://track/path"] {
        let a = s.receive(Event::Command(Control::Replace((vec![id.into()], 0, false))), 230);
        assert!(matches!(a.as_slice(), [Action::Failure(_)]));
    }
}

#[test]
fn idle_player_refreshes_on_resume_without_delaying_pcm_or_applying_network_jitter() {
    let mut s = ready();
    let t = 600 * SECOND;
    assert!(s.receive(Event::Wake, t).is_empty());
    let a = s.receive(stream(48000), t);
    assert_eq!(sent(&a, AUDIO)["payload"]["client_transmitted"], t);
    assert!(a.iter().any(|a| matches!(a, Action::Audio(Some(Framing { offset_us: -400, .. })))));
    // A reply delayed on the way back does not move the audio timeline.
    let a = s.receive(time(t, t + 420, t + 430), t + 5000);
    assert!(matches!(a.as_slice(), [Action::WakeAfter(14995)]));
    s.receive(text(AUDIO, json!({"type":"stream/end"})), t + 6000);
    assert!(s.receive(Event::Wake, t + 15 * SECOND).is_empty());
    let a = s.receive(Event::Command(Control::Play), t + 90 * SECOND);
    assert_eq!(sent(&a, AUDIO)["type"], "client/time");
    assert_eq!(sent(&a, API)["command"], "player_queues/play");
}

#[test]
fn delayed_private_player_binding_gets_one_retry_and_explicit_lock_overrides_prefetch() {
    let mut s = Session::default();
    s.receive(Event::Open(profile()), 0);
    let get = handshake(&mut s);
    let error = |a| text(API, json!({"message_id":sent(a, API)["message_id"],"error_code":22}));
    let a = s.receive(error(&get), 200);
    assert!(matches!(a.as_slice(), [Action::WakeAfter(1000)]));
    let retry = s.receive(Event::Wake, SECOND + 200);
    let a = s.receive(error(&retry), SECOND + 201);
    assert!(a.iter().any(|a| matches!(a, Action::Disconnect)));
    assert!(s.receive(Event::Wake, 2 * SECOND).is_empty());

    let mut s = ready();
    let mut q = snapshot(3, 0);
    q["index_in_buffer"] = json!(1);
    q["last_locked_index"] = json!(0);
    s.receive(push("queue_updated", q), 230);
    let a = s.receive(Event::Command(Control::Remove(1)), 240);
    assert_eq!(sent(&a, API)["args"]["item_id_or_index"], "entry1");
}

#[test]
fn interrupted_replacement_cannot_continue_on_reconnect_or_another_profile() {
    let mut s = ready();
    let ids = vec!["library://track/1".into(), "library://track/2".into()];
    let a = s.receive(Event::Command(Control::Replace((ids, 1, false))), 220);
    assert_eq!(sent(&a, API)["command"], "player_queues/clear");
    s.receive(Event::Closed(API), 230);
    s.receive(Event::Wake, SECOND + 230);
    let query = handshake(&mut s);
    let a = s.receive(response(&query, snapshot(1, 0)), SECOND + 400);
    assert_eq!(sent(&a, API)["command"], "player_queues/items");
    assert!(s.receive(response(&a, json!([item(8, 1)])), SECOND + 500).iter().all(|a| !matches!(a, Action::Send(_))));
    s.receive(Event::Open(Connection { account_id: String::new(), ..profile() }), 2 * SECOND);
    s.receive(Event::Opened(API), 2 * SECOND + 1);
    s.receive(text(API, json!({"server_id":"server"})), 2 * SECOND + 2);
    assert!(matches!(s.receive(auth(), 2 * SECOND + 3).as_slice(), [Action::Connect((AUDIO, _))]));
}

#[test]
fn an_oversized_replacement_never_clears_the_current_queue() {
    let mut s = ready();
    let large = format!("library://track/{}", "a".repeat(512 * 1024));
    let a = s.receive(Event::Command(Control::Replace((vec![large, "library://track/8".into()], 0, false))), 220);
    assert!(matches!(a.as_slice(), [Action::Failure(_)]));
    let a = s.receive(Event::Command(Control::Play), 230);
    assert_eq!(sent(&a, API)["command"], "player_queues/play");
}

#[test]
fn pending_seeks_collapse_to_the_last_position() {
    let mut s = ready();
    let a = s.receive(Event::Command(Control::Seek(10_000)), 220);
    s.receive(Event::Command(Control::Seek(12_000)), 230);
    s.receive(Event::Command(Control::Seek(19_000)), 240);
    let next = s.receive(response(&a, Value::Null), 250);
    assert_eq!(sent(&next, API)["args"]["position"], 19);
}

#[test]
fn only_an_intentional_disconnect_releases_the_player() {
    let mut s = ready();
    let actions = s.receive(Event::Close, 300);
    assert_eq!(sent(&actions, AUDIO), json!({"type":"client/goodbye","payload":{"reason":"user_request"}}));
    assert!(s.receive(Event::Close, 310).is_empty());

    let mut s = ready();
    for event in [Event::Closed(API), Event::Close] {
        assert!(!s.receive(event, 300).iter().any(|a| matches!(a, Action::Send(_))));
    }
}

#[test]
fn a_stalled_player_limits_work_and_still_accepts_stop() {
    let mut s = ready();
    let first = s.receive(Event::Command(Control::Play), 300);
    let mut rejected = false;
    for t in 301..350 {
        let actions = s.receive(Event::Command(Control::Enqueue((vec!["library://track/7".into()], false))), t);
        rejected |= matches!(actions.as_slice(), [Action::Failure(_)]);
    }
    assert!(rejected);
    s.receive(Event::Command(Control::Stop), 350);
    let next = s.receive(response(&first, Value::Null), 360);
    assert_eq!(sent(&next, API)["command"], "player_queues/stop");
}

#[test]
fn play_at_during_a_refresh_targets_the_visible_occurrence() {
    let mut s = ready();
    let page = s.receive(push("queue_items_updated", snapshot(3, 0)), 220);
    s.receive(Event::Command(Control::PlayAt((1, 0))), 230);
    let next = s.receive(response(&page, json!([item(1, 7), item(0, 7), item(2, 8)])), 240);
    assert_eq!(sent(&next, API)["args"]["index"], "entry1");
    let error = text(API, json!({"message_id":sent(&next, API)["message_id"],"error_code":3}));
    // The host suspended PCM for the jump. A rejected selection cannot
    // rely on a new stream coming from the server to unblock it.
    assert!(s.receive(error, 250).iter().any(|a| matches!(a, Action::Clear)));
}

#[test]
fn disconnected_seek_does_not_apply_to_a_new_queue() {
    let mut s = ready();
    s.receive(Event::Closed(API), 220);
    s.receive(Event::Command(Control::Seek(30_000)), 230);
    s.receive(Event::Wake, SECOND + 220);
    let query = handshake(&mut s);
    let page = s.receive(response(&query, snapshot(1, 0)), SECOND + 400);
    assert_eq!(sent(&page, API)["command"], "player_queues/items");
    let actions = s.receive(response(&page, json!([item(8, 1)])), SECOND + 500);
    assert!(actions.iter().all(|a| !matches!(a, Action::Send(_))));
}

#[test]
fn rejecting_an_earlier_command_still_delivers_stop() {
    let mut s = ready();
    let first = s.receive(Event::Command(Control::Seek(10_000)), 220);
    s.receive(Event::Command(Control::Stop), 230);
    let error = text(API, json!({"message_id":sent(&first, API)["message_id"],"error_code":3}));
    assert_eq!(sent(&s.receive(error, 240), API)["command"], "player_queues/stop");
}

#[test]
fn rejecting_an_edit_releases_audio_held_for_a_cancelled_seek() {
    let mut s = ready();
    let first = s.receive(Event::Command(Control::Repeat(1)), 220);
    s.receive(Event::Command(Control::Seek(10_000)), 230);
    let error = text(API, json!({"message_id":sent(&first, API)["message_id"],"error_code":3}));
    assert!(s.receive(error, 240).iter().any(|a| matches!(a, Action::Clear)));
}
