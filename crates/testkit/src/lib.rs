//! Test support that needs no BMW files.
//!
//! - [`writer`]: builds valid SGBD files (`.prg`, `.grp`) from jobs, tables,
//!   descriptions and versions.
//! - [`asm`]: a BEST/2 mini assembler (and disassembler) for the job code.
//! - [`script`]: builds sim file text for `best::sim::SimInterface`.
//! - [`car`]: a synthetic car (group and program files plus a simulation).
//! - [`scripted`]: an interface wrapper whose handler answers by state.
//! - [`demo`]: the car behind `bmwa --demo`, with moving live values.
//! - [`recording`]: an interface wrapper that logs what reaches the interface.
//!
//! Everything is generated at test time into temp directories ([`tmp`]) and
//! marked synthetic. Other crates use it as a dev-dependency; `bmwa` also uses it
//! at run time for `--demo`.

pub mod asm;
pub mod car;
pub mod demo;
pub mod recording;
pub mod script;
pub mod scripted;
pub mod tmp;
pub mod writer;

pub use asm::{Asm, Code};
pub use car::{FakeCar, ModuleSpec};
pub use script::SimScript;
pub use tmp::TempDir;
pub use writer::{JobDocSpec, Section, SgbdBuilder, VersionSpec};
