//! Writes an MCAP file through the public API and reads it back.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use telemetry::{
    Fault, LogLevel, ModuleState, ModuleStatus, Options, Sample, SessionInfo, Telemetry,
};

fn at(ms: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(1_700_000_000_000 + ms)
}

fn sample(ms: u64, module: &str, id: &str, value: f64) -> Sample {
    Sample {
        t: at(ms),
        module: module.into(),
        id: id.into(),
        label: format!("label {id}"),
        unit: "1/min".into(),
        value,
    }
}

#[test]
fn roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub/dir/drive.mcap");
    let t = Telemetry::new(Options {
        mcap_path: Some(path.clone()),
        ws_bind: None,
    })
    .unwrap();

    t.log_session(&SessionInfo {
        started: at(0),
        app_version: "0.1.0".into(),
        vehicle: Some("E87".into()),
        port: Some("/dev/ttyUSB0".into()),
        sim: false,
    })
    .unwrap();
    t.log_samples(&[
        sample(100, "Engine", "Engine Speed", 800.0),
        sample(100, "Engine", "coolant", 90.5),
    ])
    .unwrap();
    t.log_sample(&sample(300, "Engine", "Engine Speed", 1500.0))
        .unwrap();
    t.log_fault(&Fault {
        t: at(400),
        module: "engine".into(),
        code: 0x2A81,
        text: "Boost".into(),
        present: true,
        details: vec![("km".into(), "1".into())],
    })
    .unwrap();
    t.log_module(&ModuleStatus {
        t: at(450),
        module: "engine".into(),
        label: "Engine".into(),
        state: ModuleState::Faults(1),
        variant: Some("D60M47A0".into()),
    })
    .unwrap();
    t.log_notice(at(500), LogLevel::Info, "hello").unwrap();
    t.flush().unwrap();
    t.close().unwrap();

    let buf = std::fs::read(&path).unwrap();

    // Summary section (index) exists.
    let summary = mcap::Summary::read(&buf).unwrap().expect("summary section");
    let mut topics: Vec<_> = summary.channels.values().map(|c| c.topic.clone()).collect();
    topics.sort();
    assert_eq!(
        topics,
        [
            "/car/faults",
            "/car/live/engine/coolant",
            "/car/live/engine/engine_speed",
            "/car/modules",
            "/log",
            "/session",
        ]
    );
    for ch in summary.channels.values() {
        assert_eq!(ch.message_encoding, "json", "{}", ch.topic);
        let schema = ch.schema.as_ref().expect("schema");
        assert_eq!(schema.encoding, "jsonschema");
        let parsed: serde_json::Value = serde_json::from_slice(&schema.data).unwrap();
        assert_eq!(parsed["type"], "object");
    }
    let live = summary
        .channels
        .values()
        .find(|c| c.topic == "/car/live/engine/engine_speed")
        .unwrap();
    assert_eq!(live.schema.as_ref().unwrap().name, "bmwa.LiveValue");
    assert_eq!(live.metadata["label"], "label Engine Speed");
    assert_eq!(live.metadata["unit"], "1/min");
    let stats = summary.stats.as_ref().expect("statistics");
    assert_eq!(stats.message_count, 7);
    assert_eq!(stats.channel_count, 6);

    // Messages: count, time order, content.
    let msgs: Vec<_> = mcap::MessageStream::new(&buf)
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(msgs.len(), 7);
    let times: Vec<u64> = msgs.iter().map(|m| m.log_time).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
    assert_eq!(times[0], 1_700_000_000_000_000_000);

    let rpm: Vec<_> = msgs
        .iter()
        .filter(|m| m.channel.topic == "/car/live/engine/engine_speed")
        .map(|m| serde_json::from_slice::<serde_json::Value>(&m.data).unwrap())
        .collect();
    assert_eq!(rpm.len(), 2);
    assert_eq!(rpm[1]["value"], 1500.0);
    assert_eq!(rpm[1]["unit"], "1/min");

    let fault = msgs
        .iter()
        .find(|m| m.channel.topic == "/car/faults")
        .unwrap();
    let fault: serde_json::Value = serde_json::from_slice(&fault.data).unwrap();
    assert_eq!(fault["code_hex"], "0x2A81");

    // Session also stored as metadata record.
    let has_meta = mcap::read::LinearReader::new(&buf)
        .unwrap()
        .filter_map(Result::ok)
        .any(|r| matches!(r, mcap::records::Record::Metadata(m) if m.name == "session"));
    assert!(has_meta);
}

#[test]
fn drop_finalizes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("drop.mcap");
    {
        let t = Telemetry::new(Options {
            mcap_path: Some(path.clone()),
            ws_bind: None,
        })
        .unwrap();
        t.log_sample(&sample(0, "engine", "rpm", 1.0)).unwrap();
    }
    let buf = std::fs::read(&path).unwrap();
    let summary = mcap::Summary::read(&buf).unwrap().expect("summary section");
    assert_eq!(summary.stats.unwrap().message_count, 1);
}

#[test]
fn non_finite_value_is_null() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nan.mcap");
    let t = Telemetry::new(Options {
        mcap_path: Some(path.clone()),
        ws_bind: None,
    })
    .unwrap();
    t.log_sample(&sample(0, "engine", "rpm", f64::NAN)).unwrap();
    t.close().unwrap();
    let buf = std::fs::read(&path).unwrap();
    let m = mcap::MessageStream::new(&buf)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&m.data).unwrap();
    assert!(v["value"].is_null());
}
