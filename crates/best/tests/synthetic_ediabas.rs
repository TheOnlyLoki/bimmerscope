//! `Ediabas` end to end on files made by `testkit`: group resolving, init and
//! exit jobs, inherited jobs, tables from base files, system and error
//! results, arguments. No BMW data.

use best::sim::SimInterface;
use best::{Ediabas, ErrorCode, ResultSet, ResultType, ResultValue, VmError};
use testkit::asm::*;
use testkit::car::{COMM, NO_ANSWER_MASK};
use testkit::recording::{Call, CallLog, Recording};
use testkit::script::{SimScript, TESTER, frame};
use testkit::{FakeCar, JobDocSpec, SgbdBuilder, TempDir, VersionSpec};

fn text(set: &ResultSet, name: &str) -> String {
    match &set.get(name).unwrap_or_else(|| panic!("no {name}")).value {
        ResultValue::Str(s) => s.clone(),
        other => panic!("{name} is {other:?}"),
    }
}

fn int(set: &ResultSet, name: &str) -> i64 {
    match &set.get(name).unwrap_or_else(|| panic!("no {name}")).value {
        ResultValue::Int(v) => *v,
        other => panic!("{name} is {other:?}"),
    }
}

fn init_job() -> Code {
    let mut a = Asm::new();
    a.xconnect()
        .xsetpar(&comm_params_u32(&COMM))
        .ergb("DONE", Imm8(1))
        .eoj();
    a.finish()
}

fn init_only() -> Code {
    let mut a = Asm::new();
    a.ergb("DONE", Imm8(1)).eoj();
    a.finish()
}

fn exit_job() -> Code {
    let mut a = Asm::new();
    a.xhangup().eoj();
    a.finish()
}

fn eoj() -> Code {
    let mut a = Asm::new();
    a.eoj();
    a.finish()
}

fn send(ecu: u8, data: &[u8]) -> Vec<u8> {
    frame(ecu, TESTER, data)
}

/// Directory with a sim-less program file `t.prg`: INITIALISIERUNG plus `jobs`.
fn program_dir(jobs: Vec<(&str, Code)>) -> TempDir {
    let dir = TempDir::new("ed");
    let mut b = SgbdBuilder::program("t").job("INITIALISIERUNG", init_only());
    for (name, code) in jobs {
        b = b.job(name, code);
    }
    b.write_to(dir.path());
    dir
}

fn open(dir: &TempDir) -> Ediabas {
    let mut ed = Ediabas::new(dir.path());
    ed.resolve_sgbd("t").unwrap();
    ed
}

#[test]
fn init_and_exit_jobs_wrap_the_work_in_order() {
    let car = FakeCar::standard();
    let log = CallLog::new();
    let mut ed = Ediabas::new(car.dir());
    ed.set_interface(Box::new(Recording::new(car.interface(), log.clone())));
    ed.resolve_sgbd("d_motor").unwrap();
    // The group file ran INITIALISIERUNG and IDENTIFIKATION.
    let ident = send(0x12, &[0x1A, 0x80]);
    assert_eq!(
        log.calls(),
        vec![
            Call::Connect,
            Call::SetCommParameter(COMM.to_vec()),
            Call::Transmit(ident.clone()),
        ]
    );
    log.clear();

    ed.execute_job("IDENT", "", "").unwrap();
    // Switching to the variant closed the group file (its ENDE hangs up) and
    // opened the variant (INITIALISIERUNG connects again).
    assert_eq!(
        log.calls(),
        vec![
            Call::Disconnect,
            Call::Connect,
            Call::SetCommParameter(COMM.to_vec()),
            Call::Transmit(ident),
        ]
    );
    log.clear();

    // Same SGBD: no new init.
    ed.execute_job("IDENT", "", "").unwrap();
    assert_eq!(log.count(|c| matches!(c, Call::Connect)), 0);
    assert_eq!(log.count(|c| matches!(c, Call::Transmit(_))), 1);

    // close() runs ENDE once.
    log.clear();
    ed.close().unwrap();
    assert_eq!(log.calls(), vec![Call::Disconnect]);
    log.clear();
    ed.close().unwrap();
    assert!(log.calls().is_empty());
}

#[test]
fn a_resolved_group_is_not_identified_twice() {
    let car = FakeCar::standard();
    let log = CallLog::new();
    let mut ed = Ediabas::new(car.dir());
    ed.set_interface(Box::new(Recording::new(car.interface(), log.clone())));
    ed.resolve_sgbd("d_motor").unwrap();
    let n = log.count(|c| matches!(c, Call::Transmit(_)));
    assert_eq!(n, 1);
    // Same name in other spellings.
    ed.resolve_sgbd("d_motor").unwrap();
    ed.resolve_sgbd("D_MOTOR.grp").unwrap();
    assert_eq!(log.count(|c| matches!(c, Call::Transmit(_))), n);
    // Another group, then back: the mapping is remembered.
    ed.resolve_sgbd("d_kombi").unwrap();
    assert_eq!(log.count(|c| matches!(c, Call::Transmit(_))), 2);
    ed.resolve_sgbd("d_motor").unwrap();
    assert_eq!(ed.variant_name(), "tkmot1");
    assert_eq!(log.count(|c| matches!(c, Call::Transmit(_))), 2);
    // Forgetting the mapping identifies again.
    ed.clear_group_mapping();
    ed.resolve_sgbd("d_kombi").unwrap();
    ed.resolve_sgbd("d_motor").unwrap();
    assert_eq!(log.count(|c| matches!(c, Call::Transmit(_))), 4);
}

#[test]
fn group_ident_job_reads_the_standard_argument() {
    let dir = TempDir::new("ed-grp");
    let mut a = Asm::new();
    a.pars(sr(1), 1)
        .ergs("VARIANTE", sr(1))
        .ergs("FAMILIE", "fam")
        .eoj();
    SgbdBuilder::group("d_x")
        .job("INITIALISIERUNG", init_only())
        .job("IDENTIFIKATION", a.finish())
        .write_to(dir.path());
    for v in ["one", "two"] {
        let mut a = Asm::new();
        a.ergs("WHO", v).eoj();
        SgbdBuilder::program(v)
            .job("INITIALISIERUNG", init_only())
            .job("WHO", a.finish())
            .write_to(dir.path());
    }
    let mut ed = Ediabas::new(dir.path());
    ed.set_arg_string_std("Two");
    ed.resolve_sgbd("d_x").unwrap();
    assert_eq!(ed.family_name(), "fam");
    let sets = ed.execute_job("WHO", "", "").unwrap();
    assert_eq!(text(&sets[1], "WHO"), "two");
    assert_eq!(text(&sets[0], "GRUPPE"), "d_x");
    assert_eq!(text(&sets[0], "FAMILIE"), "fam");

    // The binary form works the same.
    let mut ed = Ediabas::new(dir.path());
    ed.set_arg_binary_std(b"one");
    ed.resolve_sgbd("d_x").unwrap();
    assert_eq!(ed.variant_name(), "one");
}

#[test]
fn group_without_a_variant_fails_and_forgets() {
    let car = FakeCar::builder()
        .module(testkit::ModuleSpec::new("d_motor", "tkmot1", 0x12, 0x21))
        .build();
    // Same car files, but the sim answers with an id the group table lacks.
    let mut script = SimScript::new();
    script.on_ecu(0x12, &[0x1A, 0x80], &[0x5A, 0x80, 0x77, 1, 2]);
    let mut ed = Ediabas::new(car.dir());
    ed.set_interface(Box::new(script.interface()));
    let e = ed.resolve_sgbd("d_motor").unwrap_err();
    assert!(
        matches!(&e, VmError::File(m) if m.contains("No variant")),
        "{e:?}"
    );
    assert_eq!(ed.sgbd_file_name(), "");
    assert_eq!(ed.group_name(), "");
}

#[test]
fn silent_ecu_fails_resolving_with_no_response() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    let e = ed.resolve_sgbd("d_pdc").unwrap_err();
    assert!(
        matches!(e, VmError::Raised(ErrorCode::EDIABAS_IFH_0009)),
        "{e:?}"
    );
    // The failure left the runner usable.
    ed.resolve_sgbd("d_kombi").unwrap();
    assert_eq!(ed.variant_name(), "tkkombi1");
}

#[test]
fn group_pointing_at_a_missing_program_file() {
    let car = FakeCar::standard();
    std::fs::remove_file(car.dir().join("tkkombi1.prg")).unwrap();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_kombi").unwrap();
    assert_eq!(ed.sgbd_file_name(), "tkkombi1.prg");
    let e = ed.execute_job("IDENT", "", "").unwrap_err();
    assert!(
        matches!(&e, VmError::File(m) if m.contains("Open SGBD failed")),
        "{e:?}"
    );
}

#[test]
fn unreadable_program_file_is_an_sgbd_error() {
    let dir = TempDir::new("ed-bad");
    std::fs::write(
        dir.path().join("t.prg"),
        b"not an sgbd at all, but long enough......",
    )
    .unwrap();
    let mut ed = Ediabas::new(dir.path());
    ed.resolve_sgbd("t").unwrap();
    let e = ed.execute_job("X", "", "").unwrap_err();
    assert!(matches!(e, VmError::Sgbd(sgbd::Error::BadMagic)), "{e:?}");
}

#[test]
fn file_type_of_prg_and_grp() {
    let car = FakeCar::standard();
    let ed = car.ediabas();
    assert_eq!(ed.get_file_type("d_motor").unwrap(), 0);
    assert_eq!(ed.get_file_type("tkmot1").unwrap(), 1);
    assert_eq!(ed.get_file_type("tkmot1.prg").unwrap(), 1);
    assert!(matches!(ed.get_file_type("nope"), Err(VmError::File(_))));
    let dir = TempDir::new("ed-short");
    std::fs::write(dir.path().join("s.prg"), b"abc").unwrap();
    let ed = Ediabas::new(dir.path());
    assert!(matches!(ed.get_file_type("s"), Err(VmError::File(m)) if m.contains("size")));
}

#[test]
fn a_path_in_the_name_sets_the_ecu_dir() {
    let dir = program_dir(vec![("J", eoj())]);
    let mut ed = Ediabas::new("/nonexistent");
    ed.resolve_sgbd(dir.path().join("t.prg").to_str().unwrap())
        .unwrap();
    assert_eq!(ed.ecu_dir(), dir.path());
    ed.execute_job("J", "", "").unwrap();
}

#[test]
fn system_results() {
    let dir = program_dir(vec![("J", {
        let mut a = Asm::new();
        a.ergb("A", Imm8(1))
            .enewset()
            .ergb("A", Imm8(2))
            .eoj_status("MY_STATUS");
        a.finish()
    })]);
    let mut ed = open(&dir);
    let sets = ed.execute_job("J", "", "").unwrap();
    let sys = &sets[0];
    assert_eq!(text(sys, "VARIANTE"), "T");
    assert_eq!(text(sys, "OBJECT"), "t");
    assert_eq!(text(sys, "JOBNAME"), "J");
    assert_eq!(text(sys, "JOBSTATUS"), "MY_STATUS");
    assert_eq!(int(sys, "SAETZE"), 2);
    assert_eq!(sys.get("SAETZE").unwrap().ty, ResultType::W);
    assert_eq!(int(sys, "UBATTCURRENT"), -1);
    assert_eq!(sets.len(), 3);

    // SystemResults=0 keeps only the basic ones.
    ed.set_config_property("SystemResults", Some("0"));
    let sets = ed.execute_job("J", "", "").unwrap();
    assert!(sets[0].get("JOBSTATUS").is_none());
    assert!(sets[0].get("SAETZE").is_some());
}

#[test]
fn job_name_lookup_ignores_case() {
    let dir = program_dir(vec![("MY_JOB", eoj())]);
    let mut ed = open(&dir);
    assert!(!ed.is_job_existing("my_job"), "not open yet");
    ed.execute_job("my_job", "", "").unwrap();
    assert!(ed.is_job_existing("my_job"));
    assert!(!ed.is_job_existing("other"));
    assert_eq!(ed.job_names().unwrap(), ["INITIALISIERUNG", "MY_JOB"]);
}

#[test]
fn error_results_trapped_error_reports_in_job_status() {
    let dir = TempDir::new("ed-err");
    let mut a = Asm::new();
    a.settmr(NO_ANSWER_MASK)
        .mov(sr(1), Bytes(&send(0x12, &[0x21, 0x7F])))
        .xsend(sr(2), sr(1))
        .jt("failed")
        .ergs("JOB_STATUS", "OKAY")
        .eoj()
        .label("failed")
        .ergs("JOB_STATUS", "ERROR_ECU_NO_ANSWER")
        .eoj_status("ERROR_ECU_NO_ANSWER");
    SgbdBuilder::program("t")
        .job("INITIALISIERUNG", init_job())
        .job("ASK", a.finish())
        .write_to(dir.path());
    let mut ed = Ediabas::new(dir.path());
    ed.set_interface(Box::new(SimScript::new().interface()));
    ed.resolve_sgbd("t").unwrap();
    let sets = ed.execute_job("ASK", "", "").unwrap();
    assert_eq!(text(&sets[1], "JOB_STATUS"), "ERROR_ECU_NO_ANSWER");
    assert_eq!(text(&sets[0], "JOBSTATUS"), "ERROR_ECU_NO_ANSWER");
}

#[test]
fn untrapped_error_fails_the_job_but_keeps_the_result_sets() {
    let dir = TempDir::new("ed-err2");
    let mut a = Asm::new();
    a.ergs("BEFORE", "yes")
        .enewset()
        .mov(sr(1), Bytes(&send(0x12, &[0x21, 0x7F])))
        .xsend(sr(2), sr(1))
        .ergs("AFTER", "never")
        .eoj();
    SgbdBuilder::program("t")
        .job("INITIALISIERUNG", init_job())
        .job("ASK", a.finish())
        .write_to(dir.path());
    let mut ed = Ediabas::new(dir.path());
    ed.set_interface(Box::new(SimScript::new().interface()));
    ed.resolve_sgbd("t").unwrap();
    let e = ed.execute_job("ASK", "", "").unwrap_err();
    assert!(
        matches!(e, VmError::Raised(ErrorCode::EDIABAS_IFH_0009)),
        "{e:?}"
    );
    let sets = ed.result_sets();
    assert_eq!(sets.len(), 2, "system set and the finished set");
    assert_eq!(text(&sets[1], "BEFORE"), "yes");
    assert!(sets[1].get("AFTER").is_none());
    assert_eq!(text(&sets[0], "JOBNAME"), "ASK");
    assert!(e.to_string().contains("IFH"));
}

#[test]
fn error_in_the_init_job_closes_the_file_so_it_reloads() {
    let dir = TempDir::new("ed-init");
    let mut bad = Asm::new();
    bad.generr(ErrorCode::EDIABAS_RUN_0001 as u32).eoj();
    SgbdBuilder::program("t")
        .job("INITIALISIERUNG", bad.finish())
        .job("J", eoj())
        .write_to(dir.path());
    let mut ed = Ediabas::new(dir.path());
    ed.resolve_sgbd("t").unwrap();
    for _ in 0..2 {
        let e = ed.execute_job("J", "", "").unwrap_err();
        assert!(
            matches!(e, VmError::Raised(ErrorCode::EDIABAS_RUN_0001)),
            "{e:?}"
        );
    }
    assert!(ed.vm().request_init);
}

#[test]
fn init_job_may_ask_for_a_new_init() {
    let dir = TempDir::new("ed-reinit");
    let mut ini = Asm::new();
    ini.ergb("DONE", Imm8(1)).eoj();
    let mut job = Asm::new();
    job.ergsysi("!INITIALISIERUNG", Imm8(1))
        .ergb("X", Imm8(1))
        .eoj();
    SgbdBuilder::program("t")
        .job("INITIALISIERUNG", ini.finish())
        .job("J", job.finish())
        .write_to(dir.path());
    let mut ed = open(&dir);
    ed.execute_job("J", "", "").unwrap();
    assert!(ed.vm().request_init);
}

#[test]
fn arguments_reach_the_job() {
    let dir = program_dir(vec![("ARGS", {
        let mut a = Asm::new();
        a.parn(br(0))
            .ergb("N", br(0))
            .pars(sr(1), 1)
            .ergs("FIRST", sr(1))
            .parl(lr(1), 2)
            .ergd("SECOND", lr(1))
            .pary(sr(2))
            .ergy("RAW", sr(2))
            .eoj();
        a.finish()
    })]);
    let mut ed = open(&dir);
    let sets = ed.execute_job("ARGS", "abc;0x10;7", "").unwrap();
    assert_eq!(int(&sets[1], "N"), 3);
    assert_eq!(text(&sets[1], "FIRST"), "abc");
    assert_eq!(int(&sets[1], "SECOND"), 16);
    assert_eq!(
        sets[1].get("RAW").unwrap().value,
        ResultValue::Bytes(b"abc;0x10;7".to_vec())
    );

    let sets = ed.execute_job_bin("ARGS", &[0xFF, 0x00, 0x41], "").unwrap();
    assert_eq!(
        sets[1].get("RAW").unwrap().value,
        ResultValue::Bytes(vec![0xFF, 0x00, 0x41])
    );

    // Arguments do not stay for the next job.
    let sets = ed.execute_job("ARGS", "", "").unwrap();
    assert_eq!(int(&sets[1], "N"), 0);
}

#[test]
fn requested_results_filter_the_sets() {
    let dir = program_dir(vec![("J", {
        let mut a = Asm::new();
        a.jmp_with("etag", "s1", "ONE")
            .ergb("ONE", Imm8(1))
            .label("s1")
            .jmp_with("etag", "s2", "TWO")
            .ergb("TWO", Imm8(2))
            .label("s2")
            .eoj();
        a.finish()
    })]);
    let mut ed = open(&dir);
    let sets = ed.execute_job("J", "", "two").unwrap();
    assert!(sets[1].get("ONE").is_none());
    assert_eq!(int(&sets[1], "TWO"), 2);
    let sets = ed.execute_job("J", "", "").unwrap();
    assert_eq!(sets[1].0.len(), 2);
}

#[test]
fn inherited_jobs_and_tables_come_from_the_uses_file() {
    let dir = TempDir::new("ed-uses");
    let mut base_job = Asm::new();
    base_job
        .tabset("T")
        .tabseek("K", "1")
        .tabget(sr(1), "V")
        .ergs("FROM_TABLE", sr(1))
        .eoj();
    let mut own = Asm::new();
    own.ergs("WHO", "main").eoj();
    let mut shadowed = Asm::new();
    shadowed.ergs("WHO", "base").eoj();
    SgbdBuilder::program("base")
        .job("INITIALISIERUNG", init_job())
        .job("ENDE", exit_job())
        .job("SHARED", base_job.finish())
        .job("OWN", shadowed.finish())
        .table("T", &["K", "V"], &[&["1", "base value"]])
        .write_to(dir.path());
    SgbdBuilder::program("main")
        .uses("base")
        .job("INITIALISIERUNG", init_job())
        .job("OWN", own.finish())
        .table("T", &["K", "V"], &[&["1", "main value"]])
        .write_to(dir.path());
    let mut ed = Ediabas::new(dir.path());
    ed.set_interface(Box::new(SimScript::new().interface()));
    ed.resolve_sgbd("main").unwrap();
    let sets = ed.execute_job("SHARED", "", "").unwrap();
    // The inherited job runs from the base file: its table first.
    assert_eq!(text(&sets[0], "OBJECT"), "base");
    assert_eq!(text(&sets[0], "VARIANTE"), "MAIN");
    assert_eq!(text(&sets[1], "FROM_TABLE"), "base value");
    // The main file's job of the same name wins.
    let sets = ed.execute_job("OWN", "", "").unwrap();
    assert_eq!(text(&sets[0], "OBJECT"), "main");
    assert_eq!(text(&sets[1], "WHO"), "main");
    // The base file's own init and exit jobs are not callable.
    assert_eq!(
        ed.job_names().unwrap(),
        ["INITIALISIERUNG", "OWN", "SHARED"]
    );
}

#[test]
fn tabsetex_reads_a_table_of_another_file() {
    let dir = TempDir::new("ed-tabex");
    SgbdBuilder::program("tables")
        .table("X", &["K", "V"], &[&["a", "from tables"]])
        .write_to(dir.path());
    let mut a = Asm::new();
    a.tabsetex("X", "tables")
        .tabseek("K", "A")
        .tabget(sr(1), "V")
        .ergs("EX", sr(1))
        // plain tabset goes back to the loaded file's tables
        .tabset("OWN")
        .tabget(sr(1), "V")
        .ergs("OWN", sr(1))
        .eoj();
    let mut missing = Asm::new();
    missing.tabsetex("X", "nofile").eoj();
    SgbdBuilder::program("t")
        .job("INITIALISIERUNG", init_only())
        .job("J", a.finish())
        .job("MISSING", missing.finish())
        .table("OWN", &["K", "V"], &[&["1", "own"]])
        .write_to(dir.path());
    let mut ed = Ediabas::new(dir.path());
    ed.resolve_sgbd("t").unwrap();
    let sets = ed.execute_job("J", "", "").unwrap();
    assert_eq!(text(&sets[1], "EX"), "from tables");
    assert_eq!(text(&sets[1], "OWN"), "own");
    let e = ed.execute_job("MISSING", "", "").unwrap_err();
    assert!(
        matches!(e, VmError::Raised(ErrorCode::EDIABAS_SYS_0002)),
        "{e:?}"
    );
}

#[test]
fn newer_bip_version_is_refused() {
    let dir = TempDir::new("ed-bip");
    SgbdBuilder::program("t")
        .version(VersionSpec {
            bip_version: 0x09_0000,
            ..VersionSpec::default()
        })
        .job("INITIALISIERUNG", init_only())
        .job("J", eoj())
        .write_to(dir.path());
    let mut ed = Ediabas::new(dir.path());
    ed.resolve_sgbd("t").unwrap();
    let e = ed.execute_job("J", "", "").unwrap_err();
    assert!(
        matches!(e, VmError::Raised(ErrorCode::EDIABAS_BIP_0009)),
        "{e:?}"
    );
}

#[test]
fn config_properties() {
    let dir = program_dir(vec![("J", {
        let mut a = Asm::new();
        a.op("cfgsg", sr(1), "BipEcuFile")
            .ergs("ECU_FILE", sr(1))
            .op("cfgig", lr(1), "Simulation")
            .ergd("SIM", lr(1))
            .eoj();
        a.finish()
    })]);
    let mut ed = open(&dir);
    let sets = ed.execute_job("J", "", "").unwrap();
    assert_eq!(text(&sets[1], "ECU_FILE"), "t");
    assert_eq!(int(&sets[1], "SIM"), 0);

    assert_eq!(ed.config_property("ediabasversion"), Some("7.7.3"));
    ed.set_config_property("MyKey", Some("v"));
    assert_eq!(ed.config_property("MYKEY"), Some("v"));
    ed.set_config_property("mykey", Some(""));
    assert_eq!(ed.config_property("MyKey"), None);
    ed.set_config_property("mykey", Some("again"));
    ed.set_config_property("mykey", None);
    assert_eq!(ed.config_property("MyKey"), None);
}

#[test]
fn changing_simulation_or_ecu_dir_reopens_the_sgbd() {
    let dir = program_dir(vec![("J", eoj())]);
    let other = program_dir(vec![("J", eoj())]);
    let mut ed = open(&dir);
    ed.execute_job("J", "", "").unwrap();
    assert!(!ed.vm().request_init);

    // Unchanged values do nothing.
    ed.set_config_property("Simulation", Some("0"));
    ed.set_ecu_dir(dir.path());
    ed.set_sgbd_file_name("t.prg");
    ed.execute_job("J", "", "").unwrap();
    assert!(!ed.vm().request_init);

    ed.set_config_property("Simulation", Some("1"));
    ed.execute_job("J", "", "").unwrap();
    assert!(!ed.vm().request_init, "init ran again and finished");
    ed.set_config_property("Simulation", Some("0"));

    ed.set_config_property("EcuPath", Some(other.path().to_str().unwrap()));
    assert_eq!(ed.ecu_dir(), other.path());
    ed.execute_job("J", "", "").unwrap();

    ed.close_sgbd();
    ed.execute_job("J", "", "").unwrap();
}

#[test]
fn shared_data_lives_in_one_runner_only() {
    let dir = program_dir(vec![
        ("PUT", {
            let mut a = Asm::new();
            a.op("shmset", "key", Bytes(&[1, 2, 3])).eoj();
            a.finish()
        }),
        ("GET", {
            let mut a = Asm::new();
            a.op("shmget", sr(1), "KEY")
                .jmp("jc", "none")
                .ergy("DATA", sr(1))
                .eoj()
                .label("none")
                .ergs("DATA", "none")
                .eoj();
            a.finish()
        }),
    ]);
    let mut a = open(&dir);
    let mut b = open(&dir);
    a.execute_job("PUT", "", "").unwrap();
    let sets = a.execute_job("GET", "", "").unwrap();
    assert_eq!(
        sets[1].get("DATA").unwrap().value,
        ResultValue::Bytes(vec![1, 2, 3])
    );
    let sets = b.execute_job("GET", "", "").unwrap();
    assert_eq!(text(&sets[1], "DATA"), "none");
}

#[test]
fn jobs_without_an_interface_fail_cleanly() {
    let dir = program_dir(vec![("CONNECT", {
        let mut a = Asm::new();
        a.xconnect().eoj();
        a.finish()
    })]);
    let mut ed = open(&dir);
    assert!(ed.iface_mut().is_none());
    let e = ed.execute_job("CONNECT", "", "").unwrap_err();
    assert!(matches!(e, VmError::Internal(_)), "{e:?}");
}

#[test]
fn interface_type_is_a_config_property() {
    let car = FakeCar::standard();
    let ed = car.ediabas();
    assert_eq!(ed.config_property("Interface"), Some("OBD"));
}

#[test]
fn array_size_limits_string_registers() {
    let dir = TempDir::new("ed-arr");
    let mut a = Asm::new();
    a.mov(sr(1), "1234")
        .mov(sr(2), "5678")
        .scat(sr(1), sr(2))
        .eoj();
    SgbdBuilder::program("t")
        .array_size(8)
        .job("INITIALISIERUNG", init_only())
        .job("J", a.finish())
        .write_to(dir.path());
    let mut ed = Ediabas::new(dir.path());
    ed.resolve_sgbd("t").unwrap();
    let e = ed.execute_job("J", "", "").unwrap_err();
    assert!(
        matches!(e, VmError::Raised(ErrorCode::EDIABAS_BIP_0001)),
        "{e:?}"
    );
}

#[test]
fn recording_interface_forwards_everything() {
    let log = CallLog::new();
    let mut r = Recording::new(SimScript::new().interface(), log.clone());
    use best::Interface;
    r.interface_connect().unwrap();
    assert!(r.connected());
    assert_eq!(r.interface_type(), "OBD");
    r.set_comm_parameter(COMM.to_vec()).unwrap();
    assert_eq!(r.comm_parameter(), COMM);
    r.set_comm_answer_len(vec![1, 2]).unwrap();
    assert_eq!(r.comm_answer_len(), [1, 2]);
    r.set_comm_repeats(3);
    assert_eq!(r.comm_repeats(), 3);
    assert_eq!(r.transmit_data(&[1, 2]), Err(ErrorCode::EDIABAS_IFH_0009));
    let _ = r.transmit_frequent(&[1]);
    let _ = r.receive_frequent();
    r.stop_frequent().unwrap();
    assert_eq!(r.raw_data(&[0xF1, 0x07]).unwrap(), [5, 3, 0]);
    r.interface_reset().unwrap();
    r.interface_boot().unwrap();
    assert!(r.battery_voltage().is_ok());
    assert!(r.ignition_voltage().is_ok());
    r.interface_connect().unwrap();
    assert!(r.key_bytes().is_ok());
    assert!(r.state().is_ok());
    assert!(r.loop_test().is_ok());
    assert!(r.get_port(0).is_ok());
    assert!(r.set_port(0, 0).is_ok());
    assert!(r.set_program_voltage(0).is_ok());
    assert!(r.switch_si_relais(0).is_ok());
    r.interface_disconnect().unwrap();
    assert_eq!(r.interface_version(), 209);
    let calls = log.calls();
    assert!(calls.contains(&Call::Raw(vec![0xF1, 0x07])));
    assert!(calls.contains(&Call::SetCommRepeats(3)));
    assert_eq!(log.transmits(), vec![vec![1, 2]]);
    let _: SimInterface = SimScript::new().interface();
    let _ = JobDocSpec::new();
}
