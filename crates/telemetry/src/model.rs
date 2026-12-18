//! Plain data types that go into a recording.

use std::time::SystemTime;

/// One measured value of one ECU (rpm, coolant temperature, ...).
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// When the value was measured. Becomes the MCAP log time.
    pub t: SystemTime,
    /// ECU name, e.g. `engine`. Sanitized to `[a-z0-9_]` for the topic.
    pub module: String,
    /// Value id, e.g. `engine_speed`. Sanitized to `[a-z0-9_]` for the topic.
    pub id: String,
    /// Human readable name, e.g. `Engine speed`.
    pub label: String,
    pub unit: String,
    /// NaN and infinity are written as JSON `null`.
    pub value: f64,
}

/// One fault memory entry of one ECU.
#[derive(Debug, Clone, PartialEq)]
pub struct Fault {
    pub t: SystemTime,
    pub module: String,
    /// Fault code. Shown as hex (`0x2A81`) in the payload.
    pub code: u32,
    pub text: String,
    /// `true` while the fault is present, `false` when it is stored only.
    pub present: bool,
    /// Environment data, in the order the ECU reports it.
    pub details: Vec<(String, String)>,
}

/// Result of talking to one ECU.
#[derive(Debug, Clone, PartialEq)]
pub enum ModuleState {
    Ok,
    /// ECU answered and reports this many faults.
    Faults(u32),
    NoAnswer,
    Error(String),
}

/// Scan result for one ECU.
#[derive(Debug, Clone, PartialEq)]
pub struct ModuleStatus {
    pub t: SystemTime,
    pub module: String,
    pub label: String,
    pub state: ModuleState,
    /// ECU variant, e.g. `D60M47A0`.
    pub variant: Option<String>,
}

/// What this recording is about. Logged once at the start.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionInfo {
    pub started: SystemTime,
    pub app_version: String,
    pub vehicle: Option<String>,
    /// Serial port or adapter.
    pub port: Option<String>,
    /// `true` when the data comes from the simulator, not a car.
    pub sim: bool,
}

/// Severity of a notice on the `/log` topic (values of `foxglove.Log`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug = 1,
    Info = 2,
    Warning = 3,
    Error = 4,
    Fatal = 5,
}
