//! Topic names, JSON payloads and JSON schemas.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::model::{Fault, LogLevel, ModuleState, ModuleStatus, Sample, SessionInfo};

pub const TOPIC_FAULTS: &str = "/car/faults";
pub const TOPIC_MODULES: &str = "/car/modules";
pub const TOPIC_SESSION: &str = "/session";
pub const TOPIC_LOG: &str = "/log";

pub const SCHEMA_LIVE: &str = "bmwa.LiveValue";
pub const SCHEMA_FAULT: &str = "bmwa.Fault";
pub const SCHEMA_MODULE: &str = "bmwa.ModuleStatus";
pub const SCHEMA_SESSION: &str = "bmwa.SessionInfo";
pub const SCHEMA_LOG: &str = "foxglove.Log";

/// Lower case, everything outside `[a-z0-9_]` becomes `_`, runs of `_` are
/// collapsed, leading and trailing `_` are cut. Empty result becomes `_`.
pub fn sanitize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else {
            '_'
        };
        if c == '_' && out.ends_with('_') {
            continue;
        }
        out.push(c);
    }
    let out = out.trim_matches('_');
    if out.is_empty() {
        "_".to_string()
    } else {
        out.to_string()
    }
}

/// `/car/live/<module>/<id>`
pub fn live_topic(module: &str, id: &str) -> String {
    format!("/car/live/{}/{}", sanitize(module), sanitize(id))
}

/// Nanoseconds since the Unix epoch. Times before the epoch become 0.
pub fn unix_nanos(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn time_obj(t: SystemTime) -> Value {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or(Duration::ZERO);
    json!({ "sec": d.as_secs(), "nsec": d.subsec_nanos() })
}

/// `2026-12-18T20:19:03Z` (UTC, whole seconds).
pub fn rfc3339(t: SystemTime) -> String {
    let secs = t
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // days since 1970-01-01 to civil date (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// `{ value, unit, label }`. Non finite values leave `value` out.
pub fn live_json(s: &Sample) -> Value {
    let value = if s.value.is_finite() {
        json!(s.value)
    } else {
        Value::Null
    };
    without_nulls(json!({ "value": value, "unit": s.unit, "label": s.label }))
}

pub fn fault_json(f: &Fault) -> Value {
    json!({
        "module": f.module,
        "code": f.code,
        "code_hex": format!("0x{:04X}", f.code),
        "text": f.text,
        "present": f.present,
        "details": f.details.iter()
            .map(|(k, v)| json!({ "key": k, "value": v }))
            .collect::<Vec<_>>(),
    })
}

pub fn module_json(m: &ModuleStatus) -> Value {
    let (state, count, error) = match &m.state {
        ModuleState::Ok => ("ok", 0, Value::Null),
        ModuleState::Faults(n) => ("faults", *n, Value::Null),
        ModuleState::NoAnswer => ("no_answer", 0, Value::Null),
        ModuleState::Error(e) => ("error", 0, json!(e)),
    };
    without_nulls(json!({
        "module": m.module,
        "label": m.label,
        "state": state,
        "fault_count": count,
        "error": error,
        "variant": m.variant,
    }))
}

pub fn session_json(s: &SessionInfo) -> Value {
    without_nulls(json!({
        "started": time_obj(s.started),
        "started_iso": rfc3339(s.started),
        "app_version": s.app_version,
        "vehicle": s.vehicle,
        "port": s.port,
        "sim": s.sim,
    }))
}

pub fn log_json(t: SystemTime, level: LogLevel, message: &str) -> Value {
    json!({
        "timestamp": time_obj(t),
        "level": level as u8,
        "message": message,
        "name": "bmwa",
        "file": "",
        "line": 0,
    })
}

/// Drops `null` fields of a top-level object (see [`schema_json`]).
fn without_nulls(mut v: Value) -> Value {
    if let Value::Object(map) = &mut v {
        map.retain(|_, x| !x.is_null());
    }
    v
}

/// JSON schema for a topic's schema name.
pub fn schema_json(name: &str) -> Value {
    // Optional fields are left out instead of sent as `null`: Lichtblick (and
    // older Foxglove) cannot parse union types like `["string", "null"]`.
    let optional_string = json!({ "type": "string" });
    let time = json!({
        "type": "object",
        "properties": { "sec": { "type": "integer" }, "nsec": { "type": "integer" } },
    });
    match name {
        SCHEMA_LIVE => json!({
            "title": SCHEMA_LIVE,
            "type": "object",
            "properties": {
                "value": { "type": "number" },
                "unit": { "type": "string" },
                "label": { "type": "string" },
            },
        }),
        SCHEMA_FAULT => json!({
            "title": SCHEMA_FAULT,
            "type": "object",
            "properties": {
                "module": { "type": "string" },
                "code": { "type": "integer" },
                "code_hex": { "type": "string" },
                "text": { "type": "string" },
                "present": { "type": "boolean" },
                "details": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "key": { "type": "string" },
                            "value": { "type": "string" },
                        },
                    },
                },
            },
        }),
        SCHEMA_MODULE => json!({
            "title": SCHEMA_MODULE,
            "type": "object",
            "properties": {
                "module": { "type": "string" },
                "label": { "type": "string" },
                "state": { "type": "string", "enum": ["ok", "faults", "no_answer", "error"] },
                "fault_count": { "type": "integer" },
                "error": optional_string,
                "variant": optional_string,
            },
        }),
        SCHEMA_SESSION => json!({
            "title": SCHEMA_SESSION,
            "type": "object",
            "properties": {
                "started": time,
                "started_iso": { "type": "string" },
                "app_version": { "type": "string" },
                "vehicle": optional_string,
                "port": optional_string,
                "sim": { "type": "boolean" },
            },
        }),
        SCHEMA_LOG => json!({
            "title": SCHEMA_LOG,
            "type": "object",
            "properties": {
                "timestamp": time,
                "level": {
                    "type": "integer",
                    "enum": [0, 1, 2, 3, 4, 5],
                    "description": "0 unknown, 1 debug, 2 info, 3 warning, 4 error, 5 fatal",
                },
                "message": { "type": "string" },
                "name": { "type": "string" },
                "file": { "type": "string" },
                "line": { "type": "integer" },
            },
        }),
        other => panic!("unknown schema {other}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    /// Lichtblick rejects union types (`"type": [...]`); every schema field
    /// must have exactly one type.
    #[test]
    fn schemas_have_no_union_types() {
        fn check(v: &Value, path: &str) {
            match v {
                Value::Object(map) => {
                    if let Some(t) = map.get("type") {
                        assert!(t.is_string(), "{path}: type must be a string, got {t}");
                    }
                    for (k, x) in map {
                        check(x, &format!("{path}.{k}"));
                    }
                }
                Value::Array(items) => items.iter().for_each(|x| check(x, path)),
                _ => {}
            }
        }
        for name in [
            SCHEMA_LIVE,
            SCHEMA_FAULT,
            SCHEMA_MODULE,
            SCHEMA_SESSION,
            SCHEMA_LOG,
        ] {
            check(&schema_json(name), name);
        }
    }

    #[test]
    fn missing_values_are_left_out() {
        let m = ModuleStatus {
            t: at(1),
            module: "d_motor".into(),
            label: "Engine".into(),
            state: ModuleState::Ok,
            variant: None,
        };
        let v = module_json(&m);
        assert!(v.get("error").is_none() && v.get("variant").is_none());
        let s = Sample {
            t: at(1),
            module: "d_motor".into(),
            id: "x".into(),
            label: "X".into(),
            unit: "V".into(),
            value: f64::NAN,
        };
        assert!(live_json(&s).get("value").is_none());
    }

    #[test]
    fn sanitize_cases() {
        assert_eq!(sanitize("Engine Speed"), "engine_speed");
        assert_eq!(sanitize("DME/DDE (N47)"), "dme_dde_n47");
        assert_eq!(sanitize("__a--b__"), "a_b");
        assert_eq!(sanitize("Kühlmittel"), "k_hlmittel");
        assert_eq!(sanitize(""), "_");
        assert_eq!(sanitize("---"), "_");
        assert_eq!(sanitize("a1_b2"), "a1_b2");
    }

    #[test]
    fn live_topic_name() {
        assert_eq!(
            live_topic("Engine", "engine speed"),
            "/car/live/engine/engine_speed"
        );
    }

    #[test]
    fn rfc3339_known_dates() {
        assert_eq!(rfc3339(at(0)), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(at(951_782_400)), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(at(1_766_089_143)), "2025-12-18T20:19:03Z");
    }

    #[test]
    fn unix_nanos_clamps() {
        assert_eq!(unix_nanos(UNIX_EPOCH - Duration::from_secs(1)), 0);
        assert_eq!(unix_nanos(at(2)), 2_000_000_000);
    }

    #[test]
    fn live_payload() {
        let s = Sample {
            t: at(1),
            module: "engine".into(),
            id: "rpm".into(),
            label: "Engine speed".into(),
            unit: "1/min".into(),
            value: 850.5,
        };
        assert_eq!(
            live_json(&s),
            json!({ "value": 850.5, "unit": "1/min", "label": "Engine speed" })
        );
        let nan = Sample {
            value: f64::NAN,
            ..s
        };
        assert_eq!(live_json(&nan)["value"], Value::Null);
    }

    #[test]
    fn fault_payload() {
        let f = Fault {
            t: at(1),
            module: "engine".into(),
            code: 0x2A81,
            text: "Boost pressure".into(),
            present: true,
            details: vec![("Mileage".into(), "1234 km".into())],
        };
        let v = fault_json(&f);
        assert_eq!(v["code"], 0x2A81);
        assert_eq!(v["code_hex"], "0x2A81");
        assert_eq!(v["present"], true);
        assert_eq!(
            v["details"][0],
            json!({ "key": "Mileage", "value": "1234 km" })
        );
    }

    #[test]
    fn module_payload_states() {
        let mut m = ModuleStatus {
            t: at(1),
            module: "engine".into(),
            label: "Engine".into(),
            state: ModuleState::Faults(3),
            variant: Some("D60M47A0".into()),
        };
        let v = module_json(&m);
        assert_eq!(v["state"], "faults");
        assert_eq!(v["fault_count"], 3);
        assert_eq!(v["variant"], "D60M47A0");
        m.state = ModuleState::Error("timeout".into());
        m.variant = None;
        let v = module_json(&m);
        assert_eq!(v["state"], "error");
        assert_eq!(v["error"], "timeout");
        assert_eq!(v["variant"], Value::Null);
        m.state = ModuleState::NoAnswer;
        assert_eq!(module_json(&m)["state"], "no_answer");
        m.state = ModuleState::Ok;
        assert_eq!(module_json(&m)["state"], "ok");
    }

    #[test]
    fn session_payload() {
        let s = SessionInfo {
            started: at(1_766_089_143),
            app_version: "0.1.0".into(),
            vehicle: Some("E87 118d".into()),
            port: None,
            sim: true,
        };
        let v = session_json(&s);
        assert_eq!(v["started"]["sec"], 1_766_089_143u64);
        assert_eq!(v["started_iso"], "2025-12-18T20:19:03Z");
        assert_eq!(v["port"], Value::Null);
        assert_eq!(v["sim"], true);
    }

    #[test]
    fn log_payload() {
        let v = log_json(at(5), LogLevel::Warning, "cable unplugged");
        assert_eq!(v["level"], 3);
        assert_eq!(v["message"], "cable unplugged");
        assert_eq!(v["timestamp"]["sec"], 5);
    }

    #[test]
    fn every_schema_is_a_json_object_with_title() {
        for name in [
            SCHEMA_LIVE,
            SCHEMA_FAULT,
            SCHEMA_MODULE,
            SCHEMA_SESSION,
            SCHEMA_LOG,
        ] {
            let s = schema_json(name);
            assert_eq!(s["type"], "object");
            assert_eq!(s["title"], name);
            assert!(s["properties"].is_object());
        }
    }

    #[test]
    fn payloads_match_their_schema_properties() {
        // Every key a payload emits is declared in its schema.
        fn check(name: &str, payload: &Value) {
            let schema = schema_json(name);
            for key in payload.as_object().unwrap().keys() {
                assert!(
                    schema["properties"].get(key).is_some(),
                    "{name}: {key} missing in schema"
                );
            }
        }
        let t = at(1);
        check(
            SCHEMA_LIVE,
            &live_json(&Sample {
                t,
                module: "m".into(),
                id: "i".into(),
                label: "l".into(),
                unit: "u".into(),
                value: 1.0,
            }),
        );
        check(
            SCHEMA_FAULT,
            &fault_json(&Fault {
                t,
                module: "m".into(),
                code: 1,
                text: "t".into(),
                present: false,
                details: vec![],
            }),
        );
        check(
            SCHEMA_MODULE,
            &module_json(&ModuleStatus {
                t,
                module: "m".into(),
                label: "l".into(),
                state: ModuleState::Ok,
                variant: None,
            }),
        );
        check(
            SCHEMA_SESSION,
            &session_json(&SessionInfo {
                started: t,
                app_version: "v".into(),
                vehicle: None,
                port: None,
                sim: false,
            }),
        );
        check(SCHEMA_LOG, &log_json(t, LogLevel::Info, "x"));
    }
}
