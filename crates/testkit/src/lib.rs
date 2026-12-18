//! Test support that needs no BMW files.
//!
//! - [`writer`]: builds valid SGBD files (`.prg`, `.grp`) from jobs, tables,
//!   descriptions and versions.
//! - [`asm`]: a BEST/2 mini assembler (and disassembler) for the job code.
//! - [`script`]: builds sim file text for `best::sim::SimInterface`.
//! - [`car`]: a synthetic car (group and program files plus a simulation).
//! - [`recording`]: an interface wrapper that logs what reaches the interface.
//!
//! Everything is generated at test time into temp directories ([`tmp`]) and
//! marked synthetic. Other crates use it as a dev-dependency only.

pub mod asm;
pub mod car;
pub mod recording;
pub mod script;
pub mod tmp;
pub mod writer;

pub use asm::{Asm, Code};
pub use car::{FakeCar, ModuleSpec};
pub use script::SimScript;
pub use tmp::TempDir;
pub use writer::{JobDocSpec, Section, SgbdBuilder, VersionSpec};
