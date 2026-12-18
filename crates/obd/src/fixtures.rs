//! Generator of the committed replay fixtures (`tests/replay/*.tlog`) and
//! tests of the replay machinery.
//!
//! The fixtures are synthetic: a scripted mock ECU answers made-up telegrams,
//! the interface records its telegram log, the log is the fixture. No BMW
//! data in them. After a change of the log format or the timing of the
//! interface regenerate them with
//! `BMWA_REPLAY_UPDATE=1 cargo test -p obd --lib fixtures`.

use std::path::PathBuf;

use best::iface::Interface;
use best::telegram::{calc_checksum_bmw_fast, calc_checksum_xor};

use crate::iface::ObdInterface;
use crate::link::SerialLink;
use crate::mock::Mock;
use crate::replay::{TIMING_TOLERANCE_US, compare_logs, run_protocol};
use crate::tlog::{Ev, FIXTURE_MARK, Tlog};

fn sum(v: &[u8]) -> Vec<u8> {
    let mut v = v.to_vec();
    v.push(calc_checksum_bmw_fast(&v, v.len()));
    v
}

fn xor(v: &[u8]) -> Vec<u8> {
    let mut v = v.to_vec();
    v.push(calc_checksum_xor(&v, v.len()));
    v
}

pub(crate) fn iface(mock: &Mock) -> ObdInterface {
    let m = mock.clone();
    let mut i = ObdInterface::with_opener(
        "fixture",
        Box::new(move |_| Ok(Box::new(m.clone()) as Box<dyn SerialLink>)),
    );
    i.set_use_comm_thread(false);
    i
}

/// BMW-FAST: 115200 baud, timeout 1200, regen 0, tel end 20, NR78 2x / 5000 ms.
const BMW_FAST: &[u32] = &[0x010F, 115200, 1200, 0, 20, 2, 5000, 1];
/// DS2: 9600 baud, even parity, timeout 1000, regen 0, tel end 20.
const DS2: &[u32] = &[0x0006, 9600, 0, 0, 0, 1000, 0, 20];

/// KWP2000 BMW: 10400 baud, timeout 1000, tel end 20, NR78 2x / 5000 ms,
/// tester present `81 12 F1 3E`, start communication `81 12 F1 81`.
fn kwp2000_bmw_pars() -> Vec<u32> {
    let mut p = vec![0u32; 34];
    p[0] = 0x010C;
    p[1] = 10400;
    p[2] = 1000;
    p[4] = 20;
    p[6] = 2;
    p[7] = 5000;
    p[8] = 2000;
    p[9] = 4;
    p[10..14].copy_from_slice(&[0x81, 0x12, 0xF1, 0x3E]);
    p[21] = 4;
    p[22..26].copy_from_slice(&[0x81, 0x12, 0xF1, 0x81]);
    p[33] = 1;
    p
}

/// Fixture text: the interface log with the fixture marks after the header.
fn finish(i: ObdInterface, what: &str) -> String {
    let log = i.log_handle();
    drop(i);
    let lines = log.lock().unwrap().clone();
    let mut out = vec![
        lines[0].clone(),
        FIXTURE_MARK.to_string(),
        format!("; {what}"),
        "; made up, no BMW data. Regenerate: BMWA_REPLAY_UPDATE=1 cargo test -p obd --lib fixtures"
            .to_string(),
    ];
    out.extend(lines[1..].iter().cloned());
    out.join("\n") + "\n"
}

const IDENT: [u8; 5] = [0x82, 0x12, 0xF1, 0x1A, 0x80];
const READ_ID: [u8; 6] = [0x83, 0x12, 0xF1, 0x22, 0xF1, 0x87];

fn ident_answer() -> Vec<u8> {
    sum(&[0x87, 0xF1, 0x12, 0x5A, 0x80, 0x00, 0x01, 0x02, 0x03, 0x04])
}

/// ECU answer "request received, response pending" (NR78) for service 0x22.
fn pending() -> Vec<u8> {
    sum(&[0x83, 0xF1, 0x12, 0x7F, 0x22, 0x78])
}

fn bmw_fast() -> String {
    let mock = Mock::new();
    let mut i = iface(&mock);
    i.interface_connect().unwrap();
    i.set_comm_parameter(BMW_FAST.to_vec()).unwrap();
    i.set_comm_repeats(1);
    let ident = ident_answer();

    // plain request, then the same request again
    for _ in 0..2 {
        mock.expect(&sum(&IDENT), &[(30, &ident)]);
        assert_eq!(i.transmit_data(&IDENT).unwrap(), ident);
    }

    // answer with a length byte (more than 63 data bytes would need 2 length bytes)
    let mut data = vec![0x80, 0xF1, 0x12, 63, 0x62, 0xF1, 0x90];
    data.extend((0..60u8).map(|n| 0x30 + n % 10));
    let long = sum(&data);
    mock.expect(&sum(&[0x83, 0x12, 0xF1, 0x22, 0xF1, 0x90]), &[(45, &long)]);
    assert_eq!(
        i.transmit_data(&[0x83, 0x12, 0xF1, 0x22, 0xF1, 0x90])
            .unwrap(),
        long
    );

    // NR78: pending answer, then the real one after 400 ms
    let done = sum(&[0x84, 0xF1, 0x12, 0x62, 0xF1, 0x87, 0x01]);
    mock.expect(&sum(&READ_ID), &[(15, &pending()), (400, &done)]);
    assert_eq!(i.transmit_data(&READ_ID).unwrap(), done);

    // no answer, the repeat gets one
    mock.expect(&sum(&IDENT), &[]);
    mock.expect(&sum(&IDENT), &[(25, &ident)]);
    assert_eq!(i.transmit_data(&IDENT).unwrap(), ident);

    // wrong checksum, the repeat gets a good answer
    let mut bad = ident.clone();
    *bad.last_mut().unwrap() ^= 0xFF;
    mock.expect(&sum(&IDENT), &[(30, &bad)]);
    mock.expect(&sum(&IDENT), &[(30, &ident)]);
    assert_eq!(i.transmit_data(&IDENT).unwrap(), ident);

    // no answer and no repeat: error
    i.set_comm_repeats(0);
    mock.expect(&sum(&IDENT), &[]);
    assert!(i.transmit_data(&IDENT).is_err());

    finish(
        i,
        "BMW-FAST (concept 010F) over a K+DCAN cable: request, repeat, long answer, NR78, retries, error",
    )
}

fn kwp2000_bmw() -> String {
    let mock = Mock::new();
    let mut i = iface(&mock);
    i.interface_connect().unwrap();
    i.set_comm_parameter(kwp2000_bmw_pars()).unwrap();
    i.set_comm_repeats(1);
    let ident = ident_answer();
    let start = sum(&[0x81, 0x12, 0xF1, 0x81]);
    let start_ok = sum(&[0x83, 0xF1, 0x12, 0xC1, 0xEF, 0x8F]);

    // first request: fast init and start communication come first
    mock.expect(&start, &[(25, &start_ok)]);
    mock.expect(&sum(&IDENT), &[(30, &ident)]);
    assert_eq!(i.transmit_data(&IDENT).unwrap(), ident);

    // same request again, connection stays
    mock.expect(&sum(&IDENT), &[(30, &ident)]);
    assert_eq!(i.transmit_data(&IDENT).unwrap(), ident);

    // NR78
    let done = sum(&[0x84, 0xF1, 0x12, 0x62, 0xF1, 0x87, 0x01]);
    mock.expect(&sum(&READ_ID), &[(15, &pending()), (400, &done)]);
    assert_eq!(i.transmit_data(&READ_ID).unwrap(), done);

    // no answer: the repeat starts the connection again (fast init)
    mock.expect(&sum(&IDENT), &[]);
    mock.expect(&start, &[(25, &start_ok)]);
    mock.expect(&sum(&IDENT), &[(30, &ident)]);
    assert_eq!(i.transmit_data(&IDENT).unwrap(), ident);

    finish(
        i,
        "KWP2000 BMW (concept 010C): fast init, start communication, repeat, NR78, reconnect after a lost answer",
    )
}

fn ds2() -> String {
    let mock = Mock::new();
    let mut i = iface(&mock);
    i.interface_connect().unwrap();
    i.set_comm_parameter(DS2.to_vec()).unwrap();
    i.set_comm_answer_len(vec![-1, 0]).unwrap();
    i.set_comm_repeats(1);
    let req = [0x12, 0x04, 0x00];
    let resp = xor(&[0x12, 0x07, 0xA0, 0x01, 0x02, 0x03]);

    // request, same request again
    for _ in 0..2 {
        mock.expect(&xor(&req), &[(40, &resp)]);
        assert_eq!(i.transmit_data(&req).unwrap(), resp);
    }

    // other module, longer answer
    let req2 = [0x44, 0x03];
    let resp2 = xor(&[0x44, 0x0A, 0xA0, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60]);
    mock.expect(&xor(&req2), &[(120, &resp2)]);
    assert_eq!(i.transmit_data(&req2).unwrap(), resp2);

    // no answer, the repeat gets one
    mock.expect(&xor(&req), &[]);
    mock.expect(&xor(&req), &[(40, &resp)]);
    assert_eq!(i.transmit_data(&req).unwrap(), resp);

    // no answer, no repeat: error
    i.set_comm_repeats(0);
    mock.expect(&xor(&req), &[]);
    assert!(i.transmit_data(&req).is_err());

    finish(
        i,
        "DS2 (concept 0006), 9600 baud even parity: request, repeat, two modules, retry, error",
    )
}

/// All fixtures: (file stem, text).
pub fn scenarios() -> Vec<(&'static str, String)> {
    vec![
        ("bmw_fast", bmw_fast()),
        ("kwp2000_bmw", kwp2000_bmw()),
        ("ds2", ds2()),
    ]
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/replay")
}

#[test]
fn committed_fixtures_are_current() {
    let update = std::env::var_os("BMWA_REPLAY_UPDATE").is_some_and(|v| !v.is_empty());
    for (name, text) in scenarios() {
        let path = fixture_dir().join(format!("{name}.tlog"));
        if update {
            std::fs::create_dir_all(fixture_dir()).unwrap();
            std::fs::write(&path, &text).unwrap();
            continue;
        }
        let on_disk = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            on_disk == text,
            "{} is stale or missing: BMWA_REPLAY_UPDATE=1 cargo test -p obd --lib fixtures",
            path.display()
        );
    }
}

#[test]
fn fixtures_replay_without_differences() {
    for (name, text) in scenarios() {
        let log = Tlog::parse(&text).unwrap();
        assert!(log.fixture, "{name}");
        let o = run_protocol(&log);
        assert_eq!(o.skipped, None, "{name}");
        assert!(o.count >= 4, "{name}: {} requests", o.count);
        assert!(o.problems.is_empty(), "{name}: {:#?}", o.problems);
    }
}

fn scenario(name: &str) -> Tlog {
    let text = scenarios().into_iter().find(|(n, _)| *n == name).unwrap().1;
    Tlog::parse(&text).unwrap()
}

#[test]
fn replay_finds_a_changed_telegram() {
    let mut log = scenario("bmw_fast");
    // the interface would send something else than recorded
    let rec = log
        .records
        .iter_mut()
        .find(|r| matches!(&r.ev, Ev::Send(b) if b[3] == 0x22))
        .unwrap();
    if let Ev::Send(b) = &mut rec.ev {
        b[5] ^= 0x01;
    }
    let o = run_protocol(&log);
    let text = o.problems.join("\n");
    assert!(text.contains("differs from the recording"), "{text}");
    assert!(
        text.contains("recorded:") && text.contains("written:"),
        "{text}"
    );
}

#[test]
fn replay_finds_a_changed_result() {
    let mut log = scenario("ds2");
    let rec = log
        .records
        .iter_mut()
        .find(|r| matches!(r.ev, Ev::Result(Ok(_))))
        .unwrap();
    if let Ev::Result(Ok(b)) = &mut rec.ev {
        b[2] ^= 0x01;
    }
    let o = run_protocol(&log);
    assert!(
        o.problems.iter().any(|p| p.contains("recorded answer")),
        "{:#?}",
        o.problems
    );
}

#[test]
fn replay_finds_unused_recorded_telegrams() {
    // a job that no longer sends its last request
    let mut log = scenario("kwp2000_bmw");
    let last = log
        .records
        .iter()
        .rposition(|r| matches!(r.ev, Ev::Request(_)))
        .unwrap();
    log.records.retain({
        let mut n = 0;
        move |r| {
            n += 1;
            n - 1 < last || !matches!(r.ev, Ev::Request(_) | Ev::Result(_))
        }
    });
    let o = run_protocol(&log);
    let text = o.problems.join("\n");
    assert!(text.contains("never sent"), "{text}");
}

#[test]
fn replay_log_comparison_checks_timing() {
    let log = scenario("bmw_fast");
    let shift = |by_us: u64| {
        let mut l = log.records.clone();
        let i = l.iter().position(|r| matches!(r.ev, Ev::Resp(_))).unwrap();
        for r in &mut l[i..] {
            r.ts_us += by_us;
        }
        l
    };
    assert!(compare_logs(&log.records, &log.records, false).is_empty());
    assert!(compare_logs(&log.records, &shift(TIMING_TOLERANCE_US), false).is_empty());
    let p = compare_logs(&log.records, &shift(TIMING_TOLERANCE_US + 1000), false);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert!(p[0].starts_with("timing at entry"), "{p:#?}");
}

#[test]
fn replay_log_comparison_finds_missing_and_extra_entries() {
    let log = scenario("ds2");
    let mut short = log.records.clone();
    let i = short
        .iter()
        .rposition(|r| matches!(r.ev, Ev::Resp(_)))
        .unwrap();
    short.remove(i);
    // different entry
    let p = compare_logs(&log.records, &short, false);
    assert!(p[0].contains("differs at entry"), "{p:#?}");
    // replay stops early
    let cut = &log.records[..i];
    let p = compare_logs(&log.records, cut, false);
    assert!(p[0].contains("replay ends early"), "{p:#?}");
    // replay has more
    let p = compare_logs(cut, &log.records, false);
    assert!(p[0].contains("extra entries"), "{p:#?}");
    assert!(compare_logs(cut, &log.records, true).is_empty());
}

#[test]
fn fixtures_have_the_fast_init_and_port_setup() {
    let log = scenario("kwp2000_bmw");
    let text: Vec<&str> = log.records.iter().map(|r| r.text.as_str()).collect();
    assert!(text.contains(&"Fast init"));
    assert!(
        text.iter()
            .any(|t| t.starts_with("Line: concept=010C baud=10400 bits=8 parity=none"))
    );
    let log = scenario("ds2");
    assert!(log.records.iter().any(|r| {
        r.text
            .starts_with("Line: concept=0006 baud=9600 bits=8 parity=even")
    }));
}
