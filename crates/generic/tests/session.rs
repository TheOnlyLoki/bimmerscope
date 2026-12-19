//! Sessions against a simulated K-line (`generic::sim`): scripted ECUs made
//! up from the ISO 14230 / 15031 telegram formats. No car, no BMW data.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use diag::{Gate, Mode};
use generic::kline::{Error, KLine, Timing};
use generic::kwp::{FaultEntry, FaultQuery, IdentResult, Module, ScanOptions, StartResult, scan};
use generic::obd2::{LIVE_PIDS, Obd2};
use generic::sim::SimBus;
use testkit::tmp::TempDir;

const FAULT_ANSWER: [u8; 8] = [0x58, 0x02, 0x2D, 0x2B, 0x20, 0x93, 0x45, 0xA0];

fn line(bus: &SimBus, mode: Mode) -> KLine {
    KLine::with_link(bus.link(), "sim", Gate::new(mode), Timing::default()).unwrap()
}

/// Engine ECU at 0x11 that listens to the functional OBD-II address.
fn obd_bus() -> (SimBus, Arc<AtomicBool>) {
    let bus = SimBus::new();
    let cleared = Arc::new(AtomicBool::new(false));
    let flag = cleared.clone();
    bus.add_ecu(0x11, true, move |req| {
        let d = req.data.as_slice();
        match d {
            [0x81] => vec![vec![0xC1, 0xEF, 0x8F]],
            [0x82] => vec![vec![0xC2]],
            [0x01, 0x00] => vec![vec![0x41, 0x00, 0xBE, 0x1F, 0xA8, 0x13]],
            [0x01, 0x20] => vec![vec![0x41, 0x20, 0x80, 0x00, 0x00, 0x01]],
            [0x01, 0x40] => vec![vec![0x41, 0x40, 0x40, 0x00, 0x00, 0x00]],
            [0x01, 0x01] => vec![vec![0x41, 0x01, 0x81, 0x07, 0xE5, 0x00]],
            [0x01, 0x0C] => vec![vec![0x41, 0x0C, 0x1A, 0xF8]],
            [0x01, 0x0D] => vec![vec![0x41, 0x0D, 0x3C]],
            [0x01, 0x05] => vec![vec![0x41, 0x05, 0x7B]],
            [0x01, 0x42] => vec![vec![0x41, 0x42, 0x38, 0x40]],
            // Answer too short for the PID.
            [0x01, 0x10] => vec![vec![0x41, 0x10, 0x01]],
            // Negative answer.
            [0x01, 0x11] => vec![vec![0x7F, 0x01, 0x12]],
            [0x03] if flag.load(Ordering::SeqCst) => vec![vec![0x43, 0, 0, 0, 0, 0, 0]],
            [0x03] => vec![
                vec![0x43, 0x03, 0x01, 0x01, 0x33, 0x00, 0x00],
                vec![0x43, 0xC1, 0x00, 0x00, 0x00, 0x00, 0x00],
            ],
            [0x07] => vec![vec![0x47, 0x01, 0x71, 0x00, 0x00, 0x00, 0x00]],
            [0x09, 0x02] => vec![
                vec![0x49, 0x02, 0x01, 0x00, 0x00, 0x00, b'W'],
                vec![0x49, 0x02, 0x02, b'B', b'M', b'0', b'0'],
                vec![0x49, 0x02, 0x03, b'1', b'2', b'3', b'4'],
                vec![0x49, 0x02, 0x04, b'5', b'A', b'B', b'C'],
                vec![0x49, 0x02, 0x05, b'6', b'7', b'8', b'9'],
            ],
            [0x04] => {
                flag.store(true, Ordering::SeqCst);
                vec![vec![0x44]]
            }
            _ => vec![],
        }
    });
    (bus, cleared)
}

#[test]
fn obd2_start_reads_key_bytes_and_ecu_address() {
    let (bus, _) = obd_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let obd = Obd2::start(&mut l).unwrap();
    assert_eq!(obd.ecu, 0x11);
    assert_eq!(obd.key_bytes, [0xEF, 0x8F]);
    drop(obd);
    assert_eq!(bus.wakes(), 1);
    // Start and stop communication, functional.
    assert_eq!(bus.sent_data(), [vec![0x81], vec![0x82]]);
    assert_eq!(bus.wire()[0], [0xC1, 0x33, 0xF1, 0x81]);
}

#[test]
fn obd2_supported_pids_walks_the_bitmaps() {
    let (bus, _) = obd_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut obd = Obd2::start(&mut l).unwrap();
    let pids = obd.supported_pids().unwrap();
    assert!(pids.contains(&0x0C) && pids.contains(&0x20) && pids.contains(&0x21));
    assert!(pids.contains(&0x40) && pids.contains(&0x42) && !pids.contains(&0x41));
    assert!(!pids.contains(&0x02));
    // Bitmaps 00, 20, 40 were asked; 40 says nothing about 60.
    let asked: Vec<Vec<u8>> = bus
        .sent_data()
        .into_iter()
        .filter(|d| d[0] == 0x01)
        .collect();
    assert_eq!(asked, [[0x01, 0x00], [0x01, 0x20], [0x01, 0x40]]);
}

#[test]
fn obd2_readings_and_snapshot() {
    let (bus, _) = obd_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut obd = Obd2::start(&mut l).unwrap();
    let r = obd.read(0x0C).unwrap();
    assert_eq!((r.value, r.unit), (1726.0, "rpm"));
    assert_eq!(obd.read(0x0D).unwrap().value, 60.0);
    assert_eq!(obd.read(0x05).unwrap().value, 83.0);
    assert!((obd.read(0x42).unwrap().value - 14.4).abs() < 1e-9);
    let m = obd.mil_status().unwrap();
    assert!(m.mil_on);
    assert_eq!(m.dtc_count, 1);

    let snap = obd.snapshot(&[0x0C, 0x11, 0x10, 0xFE, 0x0F]);
    // Negative answer, too short, not in the table, nobody answers.
    assert!(snap[0].1.is_ok());
    assert!(matches!(
        snap[1].1,
        Err(Error::Negative {
            sid: 0x01,
            nrc: 0x12,
            ..
        })
    ));
    assert!(matches!(snap[2].1, Err(Error::Unexpected(_))));
    assert!(matches!(snap[3].1, Err(Error::Unexpected(_))));
    assert!(matches!(snap[4].1, Err(Error::NoAnswer)));
    // The PID that is not in the table never reached the car.
    assert!(!bus.sent_data().contains(&vec![0x01, 0xFE]));
    // Live set: every PID has a definition.
    assert!(!LIVE_PIDS.is_empty());
}

#[test]
fn obd2_dtcs_over_two_messages() {
    let (bus, _) = obd_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut obd = Obd2::start(&mut l).unwrap();
    let stored: Vec<String> = obd
        .stored_dtcs()
        .unwrap()
        .iter()
        .map(|d| d.code())
        .collect();
    assert_eq!(stored, ["P0301", "P0133", "U0100"]);
    let pending: Vec<String> = obd
        .pending_dtcs()
        .unwrap()
        .iter()
        .map(|d| d.code())
        .collect();
    assert_eq!(pending, ["P0171"]);
}

#[test]
fn obd2_vin_is_assembled_and_masked() {
    let (bus, _) = obd_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut obd = Obd2::start(&mut l).unwrap();
    let vin = obd.vin().unwrap();
    assert_eq!(vin.reveal(), "WBM0012345ABC6789");
    assert_eq!(vin.to_string(), "*************6789");
}

#[test]
fn obd2_clear_is_refused_in_read_only_mode_and_nothing_is_sent() {
    let (bus, cleared) = obd_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut obd = Obd2::start(&mut l).unwrap();
    assert!(matches!(obd.clear_dtcs(), Err(Error::Refused(_))));
    assert!(!cleared.load(Ordering::SeqCst));
    assert!(!bus.sent_data().contains(&vec![0x04]));
    // The gate is latched: even a read is refused now.
    assert!(matches!(obd.stored_dtcs(), Err(Error::Refused(_))));
}

#[test]
fn obd2_clear_in_read_and_clear_mode_goes_out_once_and_closes_again() {
    let (bus, cleared) = obd_bus();
    let mut l = line(&bus, Mode::ReadAndClear);
    let mut obd = Obd2::start(&mut l).unwrap();
    assert_eq!(obd.stored_dtcs().unwrap().len(), 3);
    obd.clear_dtcs().unwrap();
    assert!(cleared.load(Ordering::SeqCst));
    assert!(obd.stored_dtcs().unwrap().is_empty());
    // A raw 0x04 outside clear_dtcs is refused again (and latches).
    let tel_before = bus.wire().len();
    assert!(matches!(
        obd.line().request(0x33, true, &[0x04]),
        Err(Error::Refused(_))
    ));
    assert_eq!(bus.wire().len(), tel_before);
    assert_eq!(bus.sent_data().iter().filter(|d| **d == [0x04]).count(), 1);
}

#[test]
fn obd2_silent_car_is_no_answer_and_start_fails_cleanly() {
    let bus = SimBus::new();
    let mut l = line(&bus, Mode::ReadOnly);
    assert!(matches!(Obd2::start(&mut l), Err(Error::NoAnswer)));
    // Wake and the request went out.
    assert_eq!(bus.wakes(), 1);
    assert_eq!(bus.sent_data(), [vec![0x81]]);
}

#[test]
fn cable_without_echo_is_a_line_error() {
    let (bus, _) = obd_bus();
    bus.set_echo(false);
    let mut l = line(&bus, Mode::ReadOnly);
    let e = Obd2::start(&mut l).err().unwrap();
    assert!(matches!(&e, Error::Line(m) if m.contains("echo")), "{e}");
}

#[test]
fn response_pending_is_waited_for() {
    let bus = SimBus::new();
    bus.add_ecu(0x12, false, |req| match req.data.as_slice() {
        [0x81] => vec![vec![0xC1, 0xEF, 0x8F]],
        [0x82] => vec![vec![0xC2]],
        [0x22, 0xF1, 0x90] => vec![
            vec![0x7F, 0x22, 0x78],
            vec![0x7F, 0x22, 0x78],
            vec![0x62, 0xF1, 0x90, 0xAB],
        ],
        _ => vec![],
    });
    let mut l = line(&bus, Mode::ReadOnly);
    let mut m = Module::start(&mut l, 0x12).unwrap();
    let r = m.read_common(0xF190).unwrap();
    assert_eq!(r.payload, [0xAB]);
    assert!(r.id_echoed);
}

#[test]
fn response_pending_that_never_ends_is_a_negative_0x78() {
    let bus = SimBus::new();
    bus.add_ecu(0x12, false, |req| match req.data.as_slice() {
        [0x81] => vec![vec![0xC1, 0xEF, 0x8F]],
        [0x22, ..] => vec![vec![0x7F, 0x22, 0x78]; 4],
        _ => vec![],
    });
    let timing = Timing {
        pending_retries: 1,
        ..Timing::default()
    };
    let mut l = KLine::with_link(bus.link(), "sim", Gate::new(Mode::ReadOnly), timing).unwrap();
    let mut m = Module::start(&mut l, 0x12).unwrap();
    assert!(matches!(
        m.read_common(0xF190),
        Err(Error::Negative {
            sid: 0x22,
            nrc: 0x78,
            ..
        })
    ));
}

// ---------------------------------------------------------------- KWP2000

/// Modules: 0x12 answers everything, 0x44 refuses the start, 0x60 starts but
/// does not identify.
fn kwp_bus() -> (SimBus, Arc<Mutex<Vec<Vec<u8>>>>) {
    let bus = SimBus::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    let cleared = Arc::new(AtomicBool::new(false));
    bus.add_ecu(0x12, false, move |req| {
        log.lock().unwrap().push(req.data.clone());
        match req.data.as_slice() {
            [0x81] => vec![vec![0xC1, 0xEF, 0x8F]],
            [0x82] => vec![vec![0xC2]],
            [0x3E] => vec![vec![0x7E]],
            [0x1A, 0x80] => vec![vec![0x5A, 0x80, 0x01, 0x02, 0x03]],
            [0x1A, 0x86] => vec![vec![0x7F, 0x1A, 0x12]],
            [0x18, 0x02, 0xFF, 0x00] if cleared.load(Ordering::SeqCst) => vec![vec![0x58, 0x00]],
            [0x18, 0x02, 0xFF, 0x00] => vec![FAULT_ANSWER.to_vec()],
            [0x18, 0x00, 0xFF, 0x00] => vec![vec![0x7F, 0x18, 0x12]],
            // Malformed: count says 3, one entry.
            [0x18, 0x01, 0xFF, 0x00] => vec![vec![0x58, 0x03, 0x01, 0x02, 0x03]],
            // Not even the right service.
            [0x18, 0x03, 0xFF, 0x00] => vec![vec![0x59, 0x01]],
            [0x14, 0xFF, 0x00] => {
                cleared.store(true, Ordering::SeqCst);
                vec![vec![0x54, 0xFF, 0x00]]
            }
            [0x21, 0x05] => vec![vec![0x61, 0x05, 0xDE, 0xAD]],
            [0x22, 0x10, 0x00] => vec![vec![0x7F, 0x22, 0x31]],
            [0x22, 0xF1, 0x90] => vec![vec![0x62, 0xF1, 0x90, 0x01, 0x02]],
            _ => vec![],
        }
    });
    bus.add_script(
        0x44,
        false,
        vec![(vec![0x81], vec![vec![0x7F, 0x81, 0x11]])],
    );
    bus.add_script(
        0x60,
        false,
        vec![
            (vec![0x81], vec![vec![0xC1, 0x8F, 0xEF]]),
            (vec![0x82], vec![vec![0xC2]]),
        ],
    );
    (bus, seen)
}

fn opts(addresses: &[u8]) -> ScanOptions {
    ScanOptions {
        addresses: addresses.to_vec(),
        ..ScanOptions::default()
    }
}

#[test]
fn scan_finds_modules_and_skips_timeouts() {
    let (bus, _) = kwp_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut calls = Vec::new();
    let found = scan(&mut l, &opts(&[0x10, 0x12, 0x44, 0x60, 0x61]), |p| {
        calls.push((p.done, p.total, p.address, p.found.is_some()));
        true
    })
    .unwrap();
    assert_eq!(
        calls,
        [
            (1, 5, 0x10, false),
            (2, 5, 0x12, true),
            (3, 5, 0x44, true),
            (4, 5, 0x60, true),
            (5, 5, 0x61, false)
        ]
    );
    assert_eq!(
        found.iter().map(|m| m.address).collect::<Vec<_>>(),
        [0x12, 0x44, 0x60]
    );

    let m12 = &found[0];
    assert_eq!(
        m12.start,
        StartResult::Positive {
            key_bytes: vec![0xEF, 0x8F]
        }
    );
    assert_eq!(m12.idents.len(), 2);
    assert_eq!(
        (m12.idents[0].option, &m12.idents[0].result),
        (0x80, &IdentResult::Data(vec![0x5A, 0x80, 0x01, 0x02, 0x03]))
    );
    assert_eq!(m12.idents[1].result, IdentResult::Negative(0x12));

    // A module that refuses to start is still found, and not identified.
    assert_eq!(found[1].start, StartResult::Negative { nrc: 0x11 });
    assert!(found[1].idents.is_empty());
    // A module that starts but does not identify.
    assert!(matches!(found[2].start, StartResult::Positive { .. }));
    assert!(
        found[2]
            .idents
            .iter()
            .all(|i| i.result == IdentResult::NoAnswer)
    );

    // One wake up per address; stop communication only for started modules.
    assert_eq!(bus.wakes(), 5);
    let stops = bus.wire().iter().filter(|t| t[3] == 0x82).count();
    assert_eq!(stops, 2);
    // Physical addressing, never the functional format byte.
    assert!(bus.wire().iter().all(|t| t[0] & 0xC0 == 0x80));
}

#[test]
fn scan_can_be_stopped_from_the_callback_and_restores_the_timeout() {
    let (bus, _) = kwp_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let before = l.timing().timeout_ms;
    let found = scan(
        &mut l,
        &ScanOptions {
            timeout_ms: 77,
            ..opts(&[0x12, 0x44, 0x60])
        },
        |p| p.done < 2,
    )
    .unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(l.timing().timeout_ms, before);
}

#[test]
fn scan_aborts_when_the_cable_does_not_echo() {
    let (bus, _) = kwp_bus();
    bus.set_echo(false);
    let mut l = line(&bus, Mode::ReadOnly);
    let mut calls = 0;
    let r = scan(&mut l, &opts(&[0x10, 0x11, 0x12, 0x13, 0x14]), |_| {
        calls += 1;
        true
    });
    assert!(matches!(r, Err(Error::Line(_))));
    assert_eq!(calls, 2);
}

#[test]
fn scan_with_the_default_range_skips_tester_and_obd_address() {
    let bus = SimBus::new();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut n = 0;
    // Stop after 3 addresses: the default range is long.
    let found = scan(&mut l, &ScanOptions::default(), |p| {
        n += 1;
        assert_eq!(p.total, 254);
        n < 3
    })
    .unwrap();
    assert!(found.is_empty());
    assert_eq!(n, 3);
}

#[test]
fn faults_default_query_and_parse() {
    let (bus, seen) = kwp_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut m = Module::start(&mut l, 0x12).unwrap();
    let f = m.faults(FaultQuery::default()).unwrap();
    assert_eq!(f.request, [0x18, 0x02, 0xFF, 0x00]);
    assert_eq!(f.raw, FAULT_ANSWER);
    assert_eq!(f.parse_error, None);
    assert_eq!(
        f.entries,
        [
            FaultEntry {
                code: 0x2D2B,
                status: 0x20
            },
            FaultEntry {
                code: 0x9345,
                status: 0xA0
            }
        ]
    );
    drop(m);
    assert!(seen.lock().unwrap().contains(&vec![0x18, 0x02, 0xFF, 0x00]));
}

#[test]
fn faults_negative_and_malformed_answers() {
    let (bus, _) = kwp_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut m = Module::start(&mut l, 0x12).unwrap();
    let e = m
        .faults(FaultQuery {
            status: 0x00,
            group: 0xFF00,
        })
        .unwrap_err();
    assert!(
        matches!(
            e,
            Error::Negative {
                sid: 0x18,
                nrc: 0x12,
                ..
            }
        ),
        "{e}"
    );
    let f = m
        .faults(FaultQuery {
            status: 0x01,
            group: 0xFF00,
        })
        .unwrap();
    assert_eq!(f.raw, [0x58, 0x03, 0x01, 0x02, 0x03]);
    assert_eq!(f.entries.len(), 1);
    assert!(f.parse_error.is_some());
    let f = m
        .faults(FaultQuery {
            status: 0x03,
            group: 0xFF00,
        })
        .unwrap();
    assert!(f.entries.is_empty() && f.parse_error.is_some());
    // The module is still usable.
    m.tester_present().unwrap();
    m.stop().unwrap();
}

#[test]
fn clear_faults_needs_read_and_clear_mode() {
    let (bus, _) = kwp_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut m = Module::start(&mut l, 0x12).unwrap();
    assert!(matches!(m.clear_faults(), Err(Error::Refused(_))));
    drop(m);
    assert!(!bus.sent_data().contains(&vec![0x14, 0xFF, 0x00]));

    let (bus, _) = kwp_bus();
    let mut l = line(&bus, Mode::ReadAndClear);
    let mut m = Module::start(&mut l, 0x12).unwrap();
    assert_eq!(m.faults(FaultQuery::default()).unwrap().entries.len(), 2);
    m.clear_faults().unwrap();
    assert!(m.faults(FaultQuery::default()).unwrap().entries.is_empty());
    // Clear window is closed again: a second raw 0x14 is refused.
    assert!(matches!(
        m.line().request(0x12, false, &[0x14, 0xFF, 0x00]),
        Err(Error::Refused(_))
    ));
}

#[test]
fn raw_reads() {
    let (bus, _) = kwp_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    let mut m = Module::start(&mut l, 0x12).unwrap();
    let r = m.read_local(0x05).unwrap();
    assert_eq!(r.payload, [0xDE, 0xAD]);
    assert_eq!(r.response, [0x61, 0x05, 0xDE, 0xAD]);
    let r = m.read_common(0xF190).unwrap();
    assert_eq!(r.payload, [0x01, 0x02]);
    assert!(matches!(
        m.read_common(0x1000),
        Err(Error::Negative { nrc: 0x31, .. })
    ));
    assert_eq!(m.identify(0x80).unwrap(), [0x5A, 0x80, 0x01, 0x02, 0x03]);
}

#[test]
fn module_stop_communication_on_drop() {
    let (bus, _) = kwp_bus();
    let mut l = line(&bus, Mode::ReadOnly);
    {
        let _m = Module::start(&mut l, 0x12).unwrap();
    }
    assert_eq!(bus.sent_data(), [vec![0x81], vec![0x82]]);
}

// ------------------------------------------------------------------- gate

#[test]
fn writing_services_never_reach_the_wire() {
    let (bus, _) = kwp_bus();
    for (mode, functional, target) in [
        (Mode::ReadOnly, false, 0x12),
        (Mode::ReadAndClear, false, 0x12),
        (Mode::ReadAndClear, true, 0x33),
        (Mode::ReadAndClear, true, 0x12),
    ] {
        for data in [
            vec![0x27, 0x01],
            vec![0x2E, 0xF1, 0x90, 0x00],
            vec![0x31, 0x01, 0x00],
            vec![0x3B, 0x01, 0x00],
            vec![0x30, 0x01, 0x00],
            vec![0x34, 0x00, 0x00],
            vec![0x10, 0x85],
            vec![0x10, 0x02],
            vec![0x11, 0x01],
            vec![0x2C, 0x01],
        ] {
            let mut l = line(&bus, mode);
            let r = l.request(target, functional, &data);
            assert!(matches!(r, Err(Error::Refused(_))), "{mode:?} {data:02X?}");
        }
    }
    assert!(bus.wire().is_empty());
}

#[test]
fn obd2_modes_to_other_addresses_and_unknown_modes_never_reach_the_wire() {
    let (bus, _) = obd_bus();
    let mut l = line(&bus, Mode::ReadAndClear);
    // Mode 01 to a physical address.
    assert!(matches!(
        l.request(0x12, false, &[0x01, 0x0C]),
        Err(Error::Refused(_))
    ));
    let mut l = line(&bus, Mode::ReadAndClear);
    // Mode 08 (on-board control) to the functional address.
    assert!(matches!(
        l.request(0x33, true, &[0x08, 0x01]),
        Err(Error::Refused(_))
    ));
    let mut l = line(&bus, Mode::ReadAndClear);
    // Mode 04 without begin_clear.
    assert!(matches!(
        l.request(0x33, true, &[0x04]),
        Err(Error::Refused(_))
    ));
    assert!(bus.wire().is_empty());
}

// -------------------------------------------------------------- telegram log

#[test]
fn tlog_is_written_and_parses() {
    let (bus, _) = obd_bus();
    let dir = TempDir::new("generic-tlog");
    let path = dir.path().join("t.tlog");
    let mut l = line(&bus, Mode::ReadOnly);
    l.set_tlog(&path).unwrap();
    let mut obd = Obd2::start(&mut l).unwrap();
    obd.read(0x0C).unwrap();
    obd.stop().unwrap();
    drop(l);
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("# bimmerscope telegram log v1\n"));
    assert_eq!(text.matches("# bimmerscope telegram log v1").count(), 1);
    assert!(text.contains("Port sim opened"));
    assert!(text.contains("Fast init"));
    assert!(text.contains("Request: C2 33 F1 01 0C"));
    assert!(text.contains("Resp: 84 F1 11 41 0C 1A F8"));
    assert!(text.contains("# obd2: start communication"));
    let log = obd::tlog::Tlog::parse(&text).unwrap();
    assert!(log.request_count() >= 3);
}

#[test]
fn tlog_open_failure_is_an_error() {
    let bus = SimBus::new();
    let mut l = line(&bus, Mode::ReadOnly);
    let dir = TempDir::new("generic-tlog-missing");
    let r = l.set_tlog(&dir.path().join("no/such/dir/t.tlog"));
    assert!(matches!(r, Err(Error::Log(_))));
}

#[test]
fn opening_a_missing_port_fails_with_the_port_name() {
    let e = KLine::open(
        "/dev/does-not-exist-bmwa",
        Gate::new(Mode::ReadOnly),
        Timing::default(),
    )
    .err()
    .unwrap();
    assert!(matches!(&e, Error::Open { port, .. } if port == "/dev/does-not-exist-bmwa"));
    assert!(e.to_string().contains("does-not-exist"));
}
