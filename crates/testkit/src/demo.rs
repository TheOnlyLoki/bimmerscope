//! The car behind `bmwa --demo`: a synthetic car that looks like a real one
//! (engine, brakes, airbag, cluster, climate, lights, park distance), with a
//! few invented faults and live values that move. Nothing here comes from BMW
//! files: names are the generic module names, fault texts are made up.
//!
//! On top of [`FakeCar`] it adds an interface that answers by state:
//!
//! - The engine's measurement values follow a short drive: idle, pull away,
//!   speed up and down again. Every request is the next step ([`engine_sample`]).
//! - Clearing the faults of a module empties its fault memory, except for the
//!   faults it lists in `faults_after_clear`: those are still present.

use std::collections::HashSet;
use std::f64::consts::TAU;
use std::path::Path;
use std::time::Duration;

use best::Interface;
use best::sim::{SimFile, SimInterface};

use crate::car::{FakeCar, FaultSpec, LiveSample, ModuleSpec, fault_data};
use crate::scripted::{Scripted, answer, request_parts};

/// Engine control unit address of the demo car.
pub const ENGINE: u8 = 0x12;

/// Answer delay of everything but the live values, so a scan takes a moment
/// like it does on a car.
pub const LATENCY: Duration = Duration::from_millis(60);

/// Polling steps of the live drive (a round takes 250 ms) before it starts over.
pub const DRIVE_STEPS: u32 = 80;

fn modules() -> Vec<ModuleSpec> {
    let engine = ModuleSpec::new("d_motor", "tkmot1", ENGINE, 0x21)
        .fault(FaultSpec::new(
            0x2D02,
            0x00,
            "Ignition coil cylinder 2: misfire",
            "engine ran rough",
            "engine warning lamp",
        ))
        .fault(FaultSpec::new(
            0x2A31,
            0x00,
            "Coolant temperature sensor: signal implausible",
            "temperature reading jumps",
            "no lamp",
        ))
        .fault_after_clear(FaultSpec::new(
            0x2F40,
            0x01,
            "Oxygen sensor heater, bank 1: open circuit",
            "sensor stays cold",
            "engine warning lamp",
        ))
        .with_live();
    let park_distance = ModuleSpec::new("d_pdc", "tkpdc1", 0x66, 0x41).fault(FaultSpec::new(
        0x6B01,
        0x00,
        "Rear left sensor: no signal",
        "no distance warning on that side",
        "no lamp",
    ));
    vec![
        engine,
        ModuleSpec::new("d_dsc", "tkdsc1", 0x34, 0x22),
        ModuleSpec::new("d_mrs", "tkmrs1", 0x5A, 0x23),
        ModuleSpec::new("d_kombi", "tkkombi1", 0x60, 0x31),
        ModuleSpec::new("d_klima", "tkklima1", 0x78, 0x24),
        ModuleSpec::new("d_lm", "tklm1", 0x6C, 0x25),
        park_distance,
    ]
}

/// Steps of one pull-away: speed rises to [`TOP_SPEED`] and falls back to 0.
const PULL_AWAY: f64 = 64.0;
/// Idle steps before the pull-away.
const IDLE_STEPS: u32 = 8;
const TOP_SPEED: f64 = 55.0;

/// One reading of the engine in step `n`. Idle for the first steps (about
/// 800 rpm, a little unsteady), then the speed rises to 55 km/h and falls back
/// to 0, the rpm and throttle follow; after [`DRIVE_STEPS`] it starts over.
/// Coolant warms up by a degree every four steps (it does not start over),
/// the battery sits near 14 V, charging.
pub fn engine_sample(n: u32) -> LiveSample {
    let t = n as f64;
    let step = n % DRIVE_STEPS;
    let wobble = 22.0 * (t * 0.9).sin() + 12.0 * (t * 2.3).sin();
    let drive = step.saturating_sub(IDLE_STEPS) as f64;
    let (speed, accel) = if step < IDLE_STEPS || drive >= PULL_AWAY {
        (0.0, 0.0)
    } else {
        let phase = TAU * drive / PULL_AWAY;
        // Speed, and its rate of change per step (drives the throttle).
        (
            TOP_SPEED * (1.0 - phase.cos()) / 2.0,
            TOP_SPEED * TAU / (2.0 * PULL_AWAY) * phase.sin(),
        )
    };
    let rpm = 800.0 + wobble + speed * 38.0 + accel.max(0.0) * 60.0;
    let throttle_pct = 3.0 + accel.max(0.0) * 7.0 + speed * 0.1;
    let coolant = (74.0 + t / 4.0).min(92.0);
    let volt = 14.0 + 0.1 * ((t * 0.7).sin() * 1.4).round();
    LiveSample {
        rpm_raw: (rpm * 4.0).round() as u16,
        coolant_raw: (coolant.round() as i64 + 40) as u8,
        intake_raw: ((28.0 + t / 20.0).min(40.0).round() as u8) + 40,
        volt_raw: (volt * 10.0).round() as u8,
        speed: speed.round() as u8,
        throttle_raw: (throttle_pct * 2.0).round() as u8,
    }
}

pub struct Demo {
    car: FakeCar,
    latency: Duration,
}

impl Demo {
    /// With the answer delay of a real car ([`LATENCY`]).
    pub fn new() -> Self {
        Self {
            car: FakeCar::builder().modules(modules()).build(),
            latency: LATENCY,
        }
    }

    /// Without any delay, for tests.
    pub fn fast() -> Self {
        Self {
            latency: Duration::ZERO,
            ..Self::new()
        }
    }

    /// The ECU directory with the synthetic files.
    pub fn dir(&self) -> &Path {
        self.car.dir()
    }

    pub fn car(&self) -> &FakeCar {
        &self.car
    }

    /// Interface maker for `diag::spawn`. Every call makes a car in its
    /// starting state: faults stored, drive at step 0.
    pub fn interface_factory(
        &self,
    ) -> impl FnOnce() -> Option<Box<dyn Interface>> + Send + 'static {
        let text = self.car.script().text();
        let modules = self.car.modules().to_vec();
        let latency = self.latency;
        move || {
            let sim = SimInterface::new(SimFile::parse(&text));
            let mut cleared: HashSet<u8> = HashSet::new();
            let mut steps = 0u32;
            let handler = move |request: &[u8]| {
                let (ecu, data) = request_parts(request)?;
                let module = modules.iter().find(|m| m.address == ecu && m.answers)?;
                if module.live && data == [0x21, 0x01] {
                    let sample = engine_sample(steps);
                    steps += 1;
                    return Some(answer(ecu, &sample.data()));
                }
                if !latency.is_zero() {
                    std::thread::sleep(latency);
                }
                match data {
                    [0x14, 0xFF, 0x00] if !module.rejects_clear => {
                        cleared.insert(ecu);
                        None
                    }
                    [0x18, 0x02, 0xFF, 0xFF] if cleared.contains(&ecu) => {
                        Some(answer(ecu, &fault_data(&module.faults_after_clear)))
                    }
                    _ => None,
                }
            };
            Some(Box::new(Scripted::new(sim, handler)) as Box<dyn Interface>)
        }
    }
}

impl Default for Demo {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_idles_then_drives() {
        let first = engine_sample(0);
        assert!((700.0..900.0).contains(&first.rpm()), "{}", first.rpm());
        assert_eq!(first.speed, 0);
        let peak = engine_sample(IDLE_STEPS + 32);
        assert_eq!(peak.speed, 55);
        assert!(peak.rpm() > 2000.0);
        // The drive ends at standstill and starts over.
        assert_eq!(engine_sample(DRIVE_STEPS - 1).speed, 0);
        assert_eq!(engine_sample(DRIVE_STEPS + 3).speed, 0);
        assert!(engine_sample(DRIVE_STEPS + IDLE_STEPS + 16).speed > 10);
    }

    #[test]
    fn engine_values_stay_plausible() {
        for n in 0..3 * DRIVE_STEPS {
            let s = engine_sample(n);
            assert!((600.0..3500.0).contains(&s.rpm()), "rpm {} at {n}", s.rpm());
            assert!((70..=95).contains(&s.coolant_c()), "coolant at {n}");
            assert!((13.5..14.5).contains(&s.volt()), "volt {} at {n}", s.volt());
            assert!(s.throttle_pct() < 40.0, "throttle at {n}");
        }
    }

    #[test]
    fn coolant_warms_up() {
        assert!(engine_sample(60).coolant_c() > engine_sample(0).coolant_c());
    }

    #[test]
    fn modules_use_group_names_of_the_list() {
        let demo = Demo::fast();
        for m in demo.car().modules() {
            assert!(m.group.starts_with("d_"));
            assert!(
                demo.dir().join(format!("{}.grp", m.group)).exists(),
                "{}",
                m.group
            );
        }
        assert!(demo.car().modules().len() >= 5);
    }
}
