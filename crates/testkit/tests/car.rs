//! The synthetic car through the plain `Ediabas` runner, job by job.

use best::{ResultSet, ResultValue};
use testkit::FakeCar;
use testkit::car::{DEFAULT_PLACE, ENGINE_SAMPLES, NOT_PRESENT, PRESENT};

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

fn float(set: &ResultSet, name: &str) -> f64 {
    match &set.get(name).unwrap_or_else(|| panic!("no {name}")).value {
        ResultValue::Float(v) => *v,
        other => panic!("{name} is {other:?}"),
    }
}

#[test]
fn group_resolves_to_the_variant_by_id_byte() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_motor").unwrap();
    assert_eq!(ed.variant_name(), "tkmot1");
    assert_eq!(ed.group_name(), "d_motor");
    ed.resolve_sgbd("d_kombi").unwrap();
    assert_eq!(ed.variant_name(), "tkkombi1");
}

#[test]
fn silent_module_does_not_resolve() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    assert!(ed.resolve_sgbd("d_pdc").is_err());
}

#[test]
fn ident_returns_raw_bytes_and_text() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_motor").unwrap();
    let sets = ed.execute_job("IDENT", "", "").unwrap();
    assert_eq!(int(&sets[1], "ID_SG_ADR"), 0x12);
    assert_eq!(
        sets[1].get("ID_ROH").unwrap().value,
        ResultValue::Bytes(vec![0x5A, 0x80, 0x21, 0x01, 0x02])
    );
    assert_eq!(text(&sets[1], "ID_KENNUNG"), "0x21");
    assert_eq!(text(&sets[1], "ID_NAME"), "TKTEST-0x21");
}

#[test]
fn fault_memory_has_one_set_per_fault() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_motor").unwrap();
    let sets = ed.execute_job("FS_LESEN", "", "").unwrap();
    // system set, F_ANZ set, three faults, JOB_STATUS
    assert_eq!(sets.len(), 6, "{sets:#?}");
    assert_eq!(int(&sets[1], "F_ANZ"), 3);
    assert_eq!(int(&sets[2], "F_ORT_NR"), 0x2A8F);
    assert_eq!(text(&sets[2], "F_ORT_TEXT"), "Coolant sensor: open circuit");
    assert_eq!(text(&sets[2], "F_VORHANDEN_TEXT"), PRESENT);
    assert_eq!(int(&sets[3], "F_ORT_NR"), 0x1234);
    assert_eq!(
        text(&sets[3], "F_ORT_TEXT"),
        "Kühlmittel Ladeluft: Wert zu hoch"
    );
    assert_eq!(text(&sets[3], "F_VORHANDEN_TEXT"), NOT_PRESENT);
    assert_eq!(int(&sets[4], "F_ORT_NR"), 0x0F42);
    assert_eq!(text(&sets[4], "F_ORT_TEXT"), DEFAULT_PLACE);
    assert_eq!(text(&sets[5], "JOB_STATUS"), "OKAY");
}

#[test]
fn module_without_faults() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_kombi").unwrap();
    let sets = ed.execute_job("FS_LESEN", "", "").unwrap();
    assert_eq!(sets.len(), 3);
    assert_eq!(int(&sets[1], "F_ANZ"), 0);
}

#[test]
fn clear_faults_answers_okay_or_rejected() {
    let car = FakeCar::builder()
        .module(testkit::ModuleSpec::engine())
        .module(testkit::ModuleSpec::cluster().rejecting_clear())
        .build();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_motor").unwrap();
    let sets = ed.execute_job("FS_LOESCHEN", "", "").unwrap();
    assert_eq!(text(&sets[1], "JOB_STATUS"), "OKAY");
    ed.resolve_sgbd("d_kombi").unwrap();
    let sets = ed.execute_job("FS_LOESCHEN", "", "").unwrap();
    assert_eq!(text(&sets[1], "JOB_STATUS"), "ERROR_ECU_REJECTED");
}

#[test]
fn live_values_follow_the_samples_in_turn() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_motor").unwrap();
    for sample in ENGINE_SAMPLES.iter().cycle().take(4) {
        let sets = ed.execute_job("STATUS_MESSWERTE", "", "").unwrap();
        let r = &sets[1];
        assert_eq!(float(r, "STAT_NMOT_WERT"), sample.rpm());
        assert_eq!(text(r, "STAT_NMOT_EINH"), "1/min");
        assert_eq!(int(r, "STAT_TMOT_WERT"), sample.coolant_c());
        assert_eq!(text(r, "STAT_TMOT_EINH"), "Grad C");
        assert_eq!(int(r, "STAT_TANS_WERT"), sample.intake_c());
        assert!((float(r, "STAT_UB_WERT") - sample.volt()).abs() < 1e-9);
        assert_eq!(text(r, "STAT_UB_EINH"), "Volt");
        assert_eq!(int(r, "STAT_VFZG_WERT"), sample.speed as i64);
        assert!((float(r, "STAT_WDKBA_WERT") - sample.throttle_pct()).abs() < 1e-9);
        assert_eq!(text(r, "STAT_WDKBA_EINH"), "%");
        assert_eq!(text(r, "JOB_STATUS"), "OKAY");
    }
}

#[test]
fn trapped_no_answer_becomes_job_status() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_motor").unwrap();
    let sets = ed.execute_job("STATUS_KEINE_ANTWORT", "", "").unwrap();
    assert_eq!(text(&sets[1], "JOB_STATUS"), "ERROR_ECU_NO_ANSWER");
}

#[test]
fn base_file_job_is_inherited() {
    let car = FakeCar::standard();
    let mut ed = car.ediabas();
    ed.resolve_sgbd("d_motor").unwrap();
    let sets = ed.execute_job("INFO", "", "").unwrap();
    assert_eq!(text(&sets[0], "OBJECT"), "tkbase");
    assert_eq!(int(&sets[1], "ZEILEN"), 7);
    assert_eq!(int(&sets[1], "SPALTEN"), 2);
}

#[test]
fn files_are_marked_synthetic() {
    let car = FakeCar::standard();
    let sgbd = sgbd::Sgbd::open(car.dir().join("tkmot1.prg")).unwrap();
    assert!(
        sgbd.description
            .get("ORIGIN")
            .unwrap()
            .contains("synthetic")
    );
    assert!(sgbd.version.author.contains("testkit"));
    assert!(
        car.script()
            .text()
            .starts_with("; bimmerscope test fixture")
    );
}
