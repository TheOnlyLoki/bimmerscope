//! Diagnostics for front ends: the worker that runs jobs on the car, the
//! models of what it reports, and the safety gate in front of the car.
//!
//! The terminal app uses it; a ROS 2 bridge or an OBD-II backend can too. No
//! UI code in here.
//!
//! - [`spawn`] starts the worker on its own thread. Send [`Command`]s, drain
//!   [`Event`]s.
//! - [`gate`] decides which jobs and telegrams may reach the car
//!   ([`Mode::ReadOnly`] by default).
//! - [`live`] has the live data presets, sample history and CSV recording.
//! - [`FaultMemory`] folds the fault events into a model.

pub mod gate;
pub mod live;
pub mod memory;
pub mod modules;
pub mod worker;

pub use gate::{Gate, GatedInterface, Mode};
pub use memory::{FaultMemory, Found, ScanState};
pub use worker::{
    Command, Event, Fault, NO_ADAPTER, Options, Worker, code_hex, parse_faults, spawn,
};
