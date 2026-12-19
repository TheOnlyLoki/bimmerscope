//! Backend that needs no ECU description files (experimental, phase 1).
//!
//! Talks plain protocols to the car over the K+DCAN cable (K-line, 10400 baud):
//!
//! - [`obd2`]: OBD-II, SAE J1979 / ISO 15031-5 over ISO 14230-4. Supported
//!   PIDs, engine live data, stored and pending fault codes, VIN, clear.
//! - [`kwp`]: KWP2000, ISO 14230-3, physical addressing per module: scan
//!   (start communication and identify), fault memory by status, clear, raw
//!   reads for a later lab view. Faults and identification are returned
//!   as raw bytes: no BMW specific meaning is known here.
//! - [`kline`]: the session on top of `crates/obd` (framing, echo, timing)
//!   with the safety gate of `crates/diag` in front of every telegram.
//! - [`sim`]: a simulated K-line with scripted ECUs, for tests.
//!
//! Not verified on a real car. What is assumed is marked `ASSUMED` in the
//! code and listed in `docs/car-test.md` (section "Generic backend").
//!
//! No front end yet; see the `probe` example and `tools/generic_car_test.sh`.

pub mod kline;
pub mod kwp;
pub mod obd2;
pub mod sim;

pub use kline::{Error, KLine, Telegram, Timing};
