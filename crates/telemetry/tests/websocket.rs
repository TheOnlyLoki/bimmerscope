//! Starts the Foxglove WebSocket server on an ephemeral port and talks to it
//! with a bare tungstenite client.

use std::net::TcpStream;
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use telemetry::{Options, Sample, SessionInfo, Telemetry};
use tungstenite::client::IntoClientRequest;
use tungstenite::{Message, WebSocket};

fn sample(id: &str, value: f64) -> Sample {
    Sample {
        t: SystemTime::now(),
        module: "engine".into(),
        id: id.into(),
        label: id.into(),
        unit: "1/min".into(),
        value,
    }
}

fn connect(addr: std::net::SocketAddr) -> WebSocket<TcpStream> {
    let mut req = format!("ws://{addr}").into_client_request().unwrap();
    req.headers_mut()
        .insert("sec-websocket-protocol", "foxglove.sdk.v1".parse().unwrap());
    let stream = TcpStream::connect(addr).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let (ws, resp) = tungstenite::client(req, stream).unwrap();
    assert_eq!(resp.headers()["sec-websocket-protocol"], "foxglove.sdk.v1");
    ws
}

/// Reads until a text message with this `op` arrives.
fn read_op(ws: &mut WebSocket<TcpStream>, op: &str) -> Value {
    loop {
        if let Message::Text(t) = ws.read().unwrap() {
            let v: Value = serde_json::from_str(&t).unwrap();
            if v["op"] == op {
                return v;
            }
        }
    }
}

/// Reads until a binary message data frame arrives: `(subscription, log_time, json)`.
fn read_data(ws: &mut WebSocket<TcpStream>) -> (u32, u64, Value) {
    loop {
        if let Message::Binary(b) = ws.read().unwrap() {
            assert_eq!(b[0], 1, "message data opcode");
            let sub = u32::from_le_bytes(b[1..5].try_into().unwrap());
            let time = u64::from_le_bytes(b[5..13].try_into().unwrap());
            return (sub, time, serde_json::from_slice(&b[13..]).unwrap());
        }
    }
}

fn channel_id(adv: &Value, topic: &str) -> u64 {
    adv["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["topic"] == topic)
        .unwrap_or_else(|| panic!("{topic} not advertised: {adv}"))["id"]
        .as_u64()
        .unwrap()
}

#[test]
fn advertise_subscribe_and_receive() {
    let t = Telemetry::new(Options {
        mcap_path: None,
        ws_bind: Some("127.0.0.1:0".parse().unwrap()),
    })
    .unwrap();
    let addr = t.ws_addr().unwrap();
    assert_ne!(addr.port(), 0);

    t.log_session(&SessionInfo {
        started: SystemTime::now(),
        app_version: "0.1.0".into(),
        vehicle: None,
        port: None,
        sim: true,
    })
    .unwrap();
    t.log_sample(&sample("engine_speed", 800.0)).unwrap();

    let mut ws = connect(addr);
    let info = read_op(&mut ws, "serverInfo");
    assert_eq!(info["name"], "bmwa");
    let adv = read_op(&mut ws, "advertise");
    assert_eq!(t.client_count(), 1);
    let live = channel_id(&adv, "/car/live/engine/engine_speed");
    let session = channel_id(&adv, "/session");
    let ch = adv["channels"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == live)
        .unwrap();
    assert_eq!(ch["encoding"], "json");
    assert_eq!(ch["schemaName"], "bmwa.LiveValue");
    assert_eq!(ch["schemaEncoding"], "jsonschema");

    ws.send(Message::text(
        json!({
            "op": "subscribe",
            "subscriptions": [
                { "id": 1, "channelId": live },
                { "id": 2, "channelId": session },
            ],
        })
        .to_string(),
    ))
    .unwrap();

    // Late subscriber gets the session replayed.
    let (sub, _, v) = read_data(&mut ws);
    assert_eq!(sub, 2);
    assert_eq!(v["sim"], true);

    // New values arrive.
    t.log_sample(&sample("engine_speed", 1234.0)).unwrap();
    let (sub, time, v) = read_data(&mut ws);
    assert_eq!(sub, 1);
    assert!(time > 0);
    assert_eq!(v["value"], 1234.0);
    assert_eq!(v["unit"], "1/min");

    // A channel registered after the client connected is advertised.
    t.log_sample(&sample("coolant", 90.0)).unwrap();
    let adv = read_op(&mut ws, "advertise");
    channel_id(&adv, "/car/live/engine/coolant");

    t.close().unwrap();
}

#[test]
fn close_disconnects_clients() {
    let t = Telemetry::new(Options {
        mcap_path: None,
        ws_bind: Some("127.0.0.1:0".parse().unwrap()),
    })
    .unwrap();
    let mut ws = connect(t.ws_addr().unwrap());
    read_op(&mut ws, "serverInfo");
    t.close().unwrap();
    // The server closes the connection: reads end with Close or an error.
    loop {
        match ws.read() {
            Ok(Message::Close(_)) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

#[test]
fn start_and_stop_without_clients() {
    let t = Telemetry::new(Options {
        mcap_path: None,
        ws_bind: Some("127.0.0.1:0".parse().unwrap()),
    })
    .unwrap();
    assert!(t.ws_addr().is_some());
    t.close().unwrap();
}

#[test]
fn bind_error_is_reported() {
    let first = Telemetry::new(Options {
        mcap_path: None,
        ws_bind: Some("127.0.0.1:0".parse().unwrap()),
    })
    .unwrap();
    let err = Telemetry::new(Options {
        mcap_path: None,
        ws_bind: first.ws_addr(),
    })
    .unwrap_err();
    assert!(matches!(err, telemetry::Error::WebSocket { .. }), "{err}");
}
