//! UI-side model of the fault memory: the events of the worker folded into
//! the scan result, the faults per module and the read errors.

use std::collections::{HashMap, HashSet};

use crate::modules;
use crate::worker::{Event, Fault};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ScanState {
    #[default]
    Idle,
    Running {
        done: usize,
        total: usize,
        current: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub id: String,
    pub variant: String,
    pub fault_count: usize,
}

/// UI-side model: scan result, per-module faults, read errors.
#[derive(Debug, Default)]
pub struct FaultMemory {
    pub scan: ScanState,
    /// Found modules, in `modules::MODULES` order.
    pub found: Vec<Found>,
    /// Ids of modules that did not answer in the last scan.
    pub silent: Vec<String>,
    pub faults: HashMap<String, Vec<Fault>>,
    pub errors: HashMap<String, String>,
    /// Ids with a read in flight or done, so reads are not repeated every frame.
    pub requested: HashSet<String>,
    pub notice: Option<String>,
    /// Module whose faults were just cleared. The next re-read decides the notice.
    pub verify_clear: Option<String>,
    /// Why the safety gate is closed, until the user reopens it.
    pub gate_closed: Option<String>,
}

impl FaultMemory {
    /// Clears the previous result and enters the running state.
    pub fn begin_scan(&mut self) {
        *self = Self {
            scan: ScanState::Running {
                done: 0,
                total: 0,
                current: String::new(),
            },
            gate_closed: self.gate_closed.take(),
            ..Self::default()
        };
    }

    pub fn needs_read(&self, id: &str) -> bool {
        !self.faults.contains_key(id)
            && !self.errors.contains_key(id)
            && !self.requested.contains(id)
    }

    pub fn apply(&mut self, ev: Event) {
        match ev {
            Event::ScanProgress {
                done,
                total,
                current_name,
            } => {
                if done >= total {
                    self.scan = ScanState::Idle;
                    self.notice = Some(format!(
                        "Scan done: {} found, {} not answering.",
                        self.found.len(),
                        self.silent.len()
                    ));
                } else {
                    self.scan = ScanState::Running {
                        done,
                        total,
                        current: current_name,
                    };
                }
            }
            Event::ModuleFound {
                id,
                variant,
                fault_count,
            } => {
                self.found.push(Found {
                    id,
                    variant,
                    fault_count,
                });
                self.found.sort_by_key(|f| modules::position(&f.id));
            }
            Event::ModuleMissing { id } => self.silent.push(id),
            Event::Faults { id, faults } => {
                if let Some(f) = self.found.iter_mut().find(|f| f.id == id) {
                    f.fault_count = faults.len();
                }
                self.errors.remove(&id);
                if self.verify_clear.as_deref() == Some(id.as_str()) {
                    self.verify_clear = None;
                    self.notice = Some(if faults.is_empty() {
                        "Stored faults deleted.".into()
                    } else {
                        "Some faults came back. They are still present in the car.".into()
                    });
                }
                self.faults.insert(id, faults);
            }
            Event::Cleared { id, ok, message } => {
                if ok {
                    self.faults.remove(&id);
                    self.errors.remove(&id);
                    self.requested.remove(&id);
                    self.notice = Some("Checking stored faults...".into());
                    self.verify_clear = Some(id);
                } else {
                    self.notice = Some(message);
                }
            }
            Event::Error { id, message } => {
                if self.verify_clear.as_deref() == Some(id.as_str()) {
                    self.verify_clear = None;
                }
                if !id.is_empty() {
                    self.errors.insert(id, message.clone());
                }
                self.notice = Some(message);
            }
            Event::GateRefused { reason, .. } => {
                self.notice = Some(format!(
                    "Safety gate closed, nothing more is sent to the car: {reason}. Press X in Fault memory to reopen."
                ));
                self.gate_closed = Some(reason);
            }
            Event::GateReset => {
                self.gate_closed = None;
                self.notice = Some("Safety gate open again.".into());
            }
            // Live data events go to `LiveState`.
            Event::Catalog { .. }
            | Event::LiveValues { .. }
            | Event::LiveError { .. }
            | Event::LiveStopped { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::NO_ADAPTER;

    #[test]
    fn scan_events_fold_into_memory() {
        let mut m = FaultMemory::default();
        m.begin_scan();
        assert!(matches!(m.scan, ScanState::Running { .. }));

        m.apply(Event::ScanProgress {
            done: 0,
            total: 3,
            current_name: "Engine".into(),
        });
        assert_eq!(
            m.scan,
            ScanState::Running {
                done: 0,
                total: 3,
                current: "Engine".into()
            }
        );
        m.apply(Event::ModuleFound {
            id: "d_pdc".into(),
            variant: "pdc".into(),
            fault_count: 1,
        });
        m.apply(Event::ModuleMissing { id: "d_egs".into() });
        m.apply(Event::ModuleFound {
            id: "d_motor".into(),
            variant: "d60".into(),
            fault_count: 0,
        });

        // Found modules keep scan-list order, not arrival order.
        let ids: Vec<&str> = m.found.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["d_motor", "d_pdc"]);

        m.apply(Event::ScanProgress {
            done: 3,
            total: 3,
            current_name: String::new(),
        });
        assert_eq!(m.scan, ScanState::Idle);
        assert_eq!(
            m.notice.as_deref(),
            Some("Scan done: 2 found, 1 not answering.")
        );
    }

    #[test]
    fn begin_scan_resets_previous_result() {
        let mut m = FaultMemory::default();
        m.apply(Event::ModuleFound {
            id: "d_motor".into(),
            variant: "d60".into(),
            fault_count: 0,
        });
        m.faults.insert("d_motor".into(), Vec::new());
        m.begin_scan();
        assert!(m.found.is_empty());
        assert!(m.faults.is_empty());
    }

    #[test]
    fn fault_reads_and_clear_flow() {
        let mut m = FaultMemory::default();
        m.apply(Event::ModuleFound {
            id: "d_pdc".into(),
            variant: "pdc".into(),
            fault_count: 1,
        });
        assert!(m.needs_read("d_pdc"));
        m.requested.insert("d_pdc".into());
        assert!(!m.needs_read("d_pdc"));

        let fault = Fault {
            code: 0xE205,
            text: "t".into(),
            symptom: String::new(),
            present: String::new(),
            warning: String::new(),
        };
        m.apply(Event::Faults {
            id: "d_pdc".into(),
            faults: vec![fault],
        });
        assert_eq!(m.found[0].fault_count, 1);
        assert!(!m.needs_read("d_pdc"));

        m.apply(Event::Cleared {
            id: "d_pdc".into(),
            ok: false,
            message: "locked".into(),
        });
        assert_eq!(m.notice.as_deref(), Some("locked"));
        assert!(!m.needs_read("d_pdc"));

        m.apply(Event::Cleared {
            id: "d_pdc".into(),
            ok: true,
            message: String::new(),
        });
        assert!(m.faults.is_empty());
        assert!(m.needs_read("d_pdc"));
    }

    #[test]
    fn clear_notice_waits_for_reread() {
        let mut m = FaultMemory::default();
        m.apply(Event::ModuleFound {
            id: "d_pdc".into(),
            variant: "pdc".into(),
            fault_count: 1,
        });
        m.apply(Event::Cleared {
            id: "d_pdc".into(),
            ok: true,
            message: String::new(),
        });
        assert_ne!(m.notice.as_deref(), Some("Stored faults deleted."));

        let stuck = Fault {
            code: 0xE205,
            text: "t".into(),
            symptom: String::new(),
            present: String::new(),
            warning: String::new(),
        };
        m.apply(Event::Faults {
            id: "d_pdc".into(),
            faults: vec![stuck],
        });
        assert_eq!(
            m.notice.as_deref(),
            Some("Some faults came back. They are still present in the car.")
        );

        m.apply(Event::Cleared {
            id: "d_pdc".into(),
            ok: true,
            message: String::new(),
        });
        m.apply(Event::Faults {
            id: "d_pdc".into(),
            faults: Vec::new(),
        });
        assert_eq!(m.notice.as_deref(), Some("Stored faults deleted."));
    }

    #[test]
    fn read_error_is_kept_per_module() {
        let mut m = FaultMemory::default();
        m.apply(Event::Error {
            id: "d_egs".into(),
            message: "no answer".into(),
        });
        assert_eq!(m.errors.get("d_egs").map(String::as_str), Some("no answer"));
        assert!(!m.needs_read("d_egs"));
        m.apply(Event::Error {
            id: String::new(),
            message: NO_ADAPTER.into(),
        });
        assert!(!m.errors.contains_key(""));
    }

    #[test]
    fn gate_events_are_kept_across_scans() {
        let mut m = FaultMemory::default();
        m.apply(Event::GateRefused {
            job: "STEUERN_X".into(),
            telegram_hex: "83 12 F1 2E 01 02".into(),
            reason: "service 0x2E is not allowed".into(),
        });
        assert_eq!(
            m.gate_closed.as_deref(),
            Some("service 0x2E is not allowed")
        );
        assert!(m.notice.as_deref().is_some_and(|n| n.contains("0x2E")));
        m.begin_scan();
        assert!(m.gate_closed.is_some());
        m.apply(Event::GateReset);
        assert!(m.gate_closed.is_none());
    }
}
