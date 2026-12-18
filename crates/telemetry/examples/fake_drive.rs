//! Synthetic 60 s drive at 5 Hz, to try the MCAP file and the Foxglove view
//! without a car.
//!
//!     cargo run -p telemetry --example fake_drive -- --mcap /tmp/fake.mcap
//!     cargo run -p telemetry --example fake_drive -- --ws 127.0.0.1:8765 --realtime
//!
//! Flags: `--mcap <path>`, `--ws <addr:port>`, `--realtime` (sleep between
//! samples, for live viewing; with `--ws` it first waits for a client). With no output flag the MCAP goes to the
//! default state folder.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread::sleep;
use std::time::{Duration, SystemTime};

use telemetry::{
    Fault, LogLevel, ModuleState, ModuleStatus, Options, Sample, SessionInfo, Telemetry,
};

const RATE_HZ: u64 = 5;
const SECONDS: u64 = 60;
const FAULT_AT: f64 = 30.0;

fn usage() -> ExitCode {
    eprintln!("usage: fake_drive [--mcap <path>] [--ws <addr:port>] [--realtime]");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let mut mcap_path: Option<PathBuf> = None;
    let mut ws_bind: Option<SocketAddr> = None;
    let mut realtime = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--mcap" => match args.next() {
                Some(v) => mcap_path = Some(v.into()),
                None => return usage(),
            },
            "--ws" => match args.next().map(|v| v.parse()) {
                Some(Ok(v)) => ws_bind = Some(v),
                _ => return usage(),
            },
            "--realtime" => realtime = true,
            _ => return usage(),
        }
    }
    if mcap_path.is_none() && ws_bind.is_none() {
        mcap_path = telemetry::default_mcap_path();
    }

    let t = match Telemetry::new(Options { mcap_path, ws_bind }) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(p) = t.mcap_path() {
        println!("recording to {}", p.display());
    }
    if let Some(a) = t.ws_addr() {
        println!("Foxglove WebSocket: ws://{a}");
        if realtime {
            println!("waiting for a Foxglove client to connect (Ctrl-C to stop)");
            while t.client_count() == 0 {
                sleep(Duration::from_millis(100));
            }
            sleep(Duration::from_secs(2)); // let it subscribe
        }
    }
    if let Err(e) = run(&t, realtime) {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }
    if let Err(e) = t.close() {
        eprintln!("error: {e}");
        return ExitCode::FAILURE;
    }
    println!("done");
    ExitCode::SUCCESS
}

/// Speed in km/h: accelerate, cruise with a wobble, brake.
fn speed(t: f64) -> f64 {
    let s = if t < 20.0 {
        90.0 * (t / 20.0)
    } else if t < 45.0 {
        90.0 + 5.0 * ((t - 20.0) / 3.0).sin()
    } else {
        90.0 * ((60.0 - t) / 15.0).max(0.0)
    };
    s.max(0.0)
}

fn rpm(speed: f64) -> f64 {
    // gear steps: rpm falls at every shift
    let gear = [0.0, 25.0, 45.0, 65.0, 85.0]
        .iter()
        .filter(|&&limit| speed > limit)
        .count();
    let ratio = [0.0, 80.0, 48.0, 33.0, 25.0, 20.0][gear];
    800.0 + speed * ratio * 0.8
}

fn run(t: &Telemetry, realtime: bool) -> Result<(), telemetry::Error> {
    let start = SystemTime::now();
    t.log_session(&SessionInfo {
        started: start,
        app_version: env!("CARGO_PKG_VERSION").into(),
        vehicle: Some("fake E87".into()),
        port: None,
        sim: true,
    })?;
    t.log_notice(start, LogLevel::Info, "synthetic drive started")?;
    for (module, label) in [
        ("d_motor", "Engine"),
        ("d_dsc", "DSC"),
        ("d_kombi", "Cluster"),
    ] {
        t.log_module(&ModuleStatus {
            t: start,
            module: module.into(),
            label: label.into(),
            state: ModuleState::Ok,
            variant: None,
        })?;
    }

    let mut fault_logged = false;
    for i in 0..=(SECONDS * RATE_HZ) {
        let sec = i as f64 / RATE_HZ as f64;
        let now = start + Duration::from_millis(i * 1000 / RATE_HZ);
        let v = speed(sec);
        let coolant = 20.0 + 70.0 * (1.0 - (-sec / 25.0).exp());
        let battery = 13.9 + 0.2 * (sec / 4.0).sin() - if v < 1.0 { 0.6 } else { 0.0 };
        let mk = |module: &str, id: &str, label: &str, unit: &str, value: f64| Sample {
            t: now,
            module: module.into(),
            id: id.into(),
            label: label.into(),
            unit: unit.into(),
            value,
        };
        t.log_samples(&[
            mk("d_motor", "engine_speed", "Engine speed", "1/min", rpm(v)),
            mk("d_motor", "vehicle_speed", "Vehicle speed", "km/h", v),
            mk(
                "d_motor",
                "coolant_temperature",
                "Coolant temperature",
                "degC",
                coolant,
            ),
            mk(
                "d_motor",
                "battery_voltage",
                "Battery voltage",
                "V",
                battery,
            ),
        ])?;

        if !fault_logged && sec >= FAULT_AT {
            fault_logged = true;
            t.log_fault(&Fault {
                t: now,
                module: "d_motor".into(),
                code: 0x2A81,
                text: "Boost pressure: deviation".into(),
                present: true,
                details: vec![
                    ("Mileage".into(), "123456 km".into()),
                    ("Frequency".into(), "3".into()),
                ],
            })?;
            t.log_module(&ModuleStatus {
                t: now,
                module: "d_motor".into(),
                label: "Engine".into(),
                state: ModuleState::Faults(1),
                variant: None,
            })?;
            t.log_notice(now, LogLevel::Warning, "fault 0x2A81 in engine")?;
        }
        if realtime {
            sleep(Duration::from_millis(1000 / RATE_HZ));
        }
    }
    Ok(())
}
