//! The SGBD reader against files made by `testkit::SgbdBuilder`. No BMW data.

use sgbd::{Error, Kind, Sgbd, read_summary};
use testkit::asm::{Asm, Imm8};
use testkit::writer::{MAX_NAME, SYNTHETIC};
use testkit::{JobDocSpec, Section, SgbdBuilder, TempDir, VersionSpec};

fn parse(b: &SgbdBuilder) -> Sgbd {
    Sgbd::parse(b.build()).expect("parse")
}

/// Plain bytecode of the job at `address`, `len` bytes.
fn code_at(s: &Sgbd, address: u32, len: usize) -> Vec<u8> {
    s.data()[address as usize..address as usize + len]
        .iter()
        .map(|b| b ^ 0xF7)
        .collect()
}

#[test]
fn empty_program() {
    let s = parse(&SgbdBuilder::program("d_test"));
    assert_eq!(s.kind, Kind::Program);
    assert!(s.jobs.is_empty() && s.tables.is_empty() && s.uses.is_empty());
    assert_eq!(s.array_size, 1024);
}

#[test]
fn group_kind() {
    let s = parse(&SgbdBuilder::group("d_test"));
    assert_eq!(s.kind, Kind::Group);
}

#[test]
fn file_names() {
    assert_eq!(SgbdBuilder::program("D_Test").file_name(), "d_test.prg");
    assert_eq!(SgbdBuilder::group("D_TEST").file_name(), "d_test.grp");
    assert_eq!(SgbdBuilder::group("D_TEST").name(), "D_TEST");
}

#[test]
fn array_size_zero_means_1024() {
    assert_eq!(
        parse(&SgbdBuilder::program("a").array_size(0)).array_size,
        1024
    );
    assert_eq!(
        parse(&SgbdBuilder::program("a").array_size(256)).array_size,
        256
    );
    assert_eq!(
        parse(&SgbdBuilder::program("a").array_size(65_536)).array_size,
        65_536
    );
}

#[test]
fn jobs_keep_names_addresses_and_code() {
    let mut a = Asm::new();
    a.ergb("A", Imm8(1)).eoj();
    let first = a.finish();
    let mut b = Asm::new();
    b.eoj();
    let second = b.finish();
    let s = parse(
        &SgbdBuilder::program("d_test")
            .job("FIRST", &first)
            .job("second", &second)
            .job("EMPTY", []),
    );
    assert_eq!(
        s.jobs.iter().map(|j| j.name.as_str()).collect::<Vec<_>>(),
        ["FIRST", "second", "EMPTY"]
    );
    assert_eq!(
        code_at(&s, s.jobs[0].address, first.bytes.len()),
        first.bytes
    );
    assert_eq!(
        s.jobs[1].address,
        s.jobs[0].address + first.bytes.len() as u32
    );
    assert_eq!(
        code_at(&s, s.jobs[1].address, second.bytes.len()),
        second.bytes
    );
    assert_eq!(
        s.jobs[2].address,
        s.jobs[1].address + second.bytes.len() as u32
    );
}

#[test]
fn many_jobs() {
    let mut b = SgbdBuilder::program("d_test");
    for i in 0..300u32 {
        b = b.job(&format!("JOB_{i}"), vec![i as u8, 1, 2]);
    }
    let s = parse(&b);
    assert_eq!(s.jobs.len(), 300);
    assert_eq!(s.jobs[299].name, "JOB_299");
    assert_eq!(code_at(&s, s.jobs[299].address, 3), [299u32 as u8, 1, 2]);
}

#[test]
fn job_name_of_exactly_64_bytes_has_no_terminator() {
    let long = "J".repeat(MAX_NAME);
    let s = parse(&SgbdBuilder::program("d_test").job(&long, [0]));
    assert_eq!(s.jobs[0].name, long);
}

#[test]
#[should_panic(expected = "longer than")]
fn job_name_over_64_bytes_is_refused_by_the_writer() {
    SgbdBuilder::program("d_test")
        .job(&"J".repeat(MAX_NAME + 1), [0])
        .build();
}

#[test]
fn uses_list_with_long_and_special_names() {
    let long = "u".repeat(255);
    let s = parse(
        &SgbdBuilder::program("d_test")
            .uses("base1")
            .uses("Bäse_2")
            .uses(&long),
    );
    assert_eq!(s.uses, ["base1", "Bäse_2", long.as_str()]);
}

#[test]
fn tables() {
    let s = parse(
        &SgbdBuilder::program("d_test")
            .table(
                "FORT",
                &["ORT", "TEXT"],
                &[&["0x01", "eins"], &["0x02", "zwei"]],
            )
            .table("LEER", &["A", "B", "C"], &[])
            .table("EINE_SPALTE", &["A"], &[&["x"], &[""], &["z"]])
            .table("OHNE_SPALTEN", &[], &[]),
    );
    assert_eq!(s.tables.len(), 4);
    let fort = s.table("fort").expect("case-insensitive lookup");
    assert_eq!(fort.name, "FORT");
    assert_eq!(fort.columns, ["ORT", "TEXT"]);
    assert_eq!(fort.rows, [["0x01", "eins"], ["0x02", "zwei"]]);

    let leer = s.table("LEER").unwrap();
    assert_eq!(leer.columns, ["A", "B", "C"]);
    assert!(leer.rows.is_empty());

    let one = s.table("EINE_SPALTE").unwrap();
    assert_eq!(one.rows, [["x"], [""], ["z"]]);

    let none = s.table("OHNE_SPALTEN").unwrap();
    assert!(none.columns.is_empty() && none.rows.is_empty());
    assert!(s.table("NOPE").is_none());
}

#[test]
fn short_rows_are_padded() {
    let s = parse(&SgbdBuilder::program("t").table("T", &["A", "B"], &[&["only"]]));
    assert_eq!(s.tables[0].rows, [["only", ""]]);
}

#[test]
#[should_panic(expected = "wider than")]
fn wide_rows_are_refused_by_the_writer() {
    SgbdBuilder::program("t")
        .table("T", &["A"], &[&["1", "2"]])
        .build();
}

#[test]
fn windows_1252_text_everywhere() {
    let s = parse(
        &SgbdBuilder::program("d_test")
            .uses("bäse")
            .job("JÖB", [0])
            .table("TÄB", &["SPÄLTE"], &[&["ß € – ü \u{a9}"]])
            .global("ECUCOMMENT", "Kühlmitteltemperatur")
            .version(VersionSpec {
                author: "Müller".into(),
                ..VersionSpec::default()
            }),
    );
    assert_eq!(s.uses, ["bäse"]);
    assert_eq!(s.jobs[0].name, "JÖB");
    let t = &s.tables[0];
    assert_eq!(t.name, "TÄB");
    assert_eq!(t.columns, ["SPÄLTE"]);
    assert_eq!(t.rows[0][0], "ß € – ü ©");
    assert!(s.description.ecu_comment().contains("Kühlmitteltemperatur"));
    assert_eq!(s.version.author, "Müller");
}

#[test]
#[should_panic(expected = "not Windows-1252")]
fn text_outside_windows_1252_is_refused() {
    SgbdBuilder::program("d_test").uses("日本").build();
}

#[test]
fn version_fields() {
    let s = parse(&SgbdBuilder::program("d_test").version(VersionSpec {
        bip_version: 0x07_0703,
        revision: "12.345".into(),
        author: "A".repeat(0x40),
        from: "F".repeat(0x20),
        package: -7,
    }));
    assert_eq!(s.version.bip_version, 0x07_0703);
    assert_eq!(s.version.revision, "12.345");
    assert_eq!(s.version.author, "A".repeat(0x40));
    assert_eq!(s.version.from, "F".repeat(0x20));
    assert_eq!(s.version.package, -7);
}

#[test]
fn default_version_says_synthetic() {
    let s = parse(&SgbdBuilder::program("d_test"));
    assert_eq!(s.version.revision, "1.0");
    assert!(s.version.author.contains("testkit"));
    assert!(s.description.get("ORIGIN").unwrap().contains("synthetic"));
    assert!(SYNTHETIC.contains("not BMW data"));
}

#[test]
#[should_panic(expected = "major.minor")]
fn revision_needs_a_dot() {
    SgbdBuilder::program("d")
        .version(VersionSpec {
            revision: "7".into(),
            ..VersionSpec::default()
        })
        .build();
}

#[test]
fn absent_sections_read_as_empty() {
    let b = SgbdBuilder::program("d_test")
        .uses("x")
        .job("J", [0])
        .table("T", &["A"], &[])
        .omit(Section::Uses)
        .omit(Section::Jobs)
        .omit(Section::Tables)
        .omit(Section::Description)
        .omit(Section::Version);
    let s = parse(&b);
    assert!(s.uses.is_empty() && s.jobs.is_empty() && s.tables.is_empty());
    assert!(s.description.global.is_empty() && s.description.jobs.is_empty());
    assert_eq!(s.version.bip_version, 0);
    assert_eq!(s.version.revision, "");
}

#[test]
fn each_section_can_be_left_out_alone() {
    let full = || {
        SgbdBuilder::program("d_test")
            .uses("x")
            .job("J", [0])
            .table("T", &["A"], &[&["1"]])
            .doc("J", JobDocSpec::new().comment("c"))
    };
    let s = parse(&full().omit(Section::Tables));
    assert!(s.tables.is_empty());
    assert_eq!(s.jobs.len(), 1);
    assert_eq!(s.uses, ["x"]);
    let s = parse(&full().omit(Section::Jobs));
    assert!(s.jobs.is_empty());
    assert_eq!(s.tables.len(), 1);
    let s = parse(&full().omit(Section::Description));
    assert!(s.description.jobs.is_empty());
    assert_eq!(s.tables.len(), 1);
    let s = parse(&full().omit(Section::Uses));
    assert!(s.uses.is_empty());
    assert_eq!(s.jobs.len(), 1);
}

#[test]
fn description_globals_and_job_docs() {
    let s = parse(
        &SgbdBuilder::program("d_test")
            .global("REVISION", "1.23")
            .global("ECUCOMMENT", "second line")
            .job_with_doc(
                "IDENT",
                [0],
                JobDocSpec::new()
                    .comment("first")
                    .comment("second")
                    .arg("MODE", "string", "which")
                    .arg("N", "int", "")
                    .result("ID", "string", "the id")
                    .result("RAW", "binary", ""),
            )
            .doc("OHNE_CODE", JobDocSpec::new()),
    );
    let d = &s.description;
    assert_eq!(d.get("ecu"), Some("D_TEST"));
    assert_eq!(d.get("REVISION"), Some("1.23"));
    assert!(d.ecu_comment().ends_with("second line"));
    let j = d.job("ident").unwrap();
    assert_eq!(j.comments, ["first", "second"]);
    assert_eq!(j.args.len(), 2);
    assert_eq!(
        (j.args[0].name.as_str(), j.args[0].ty.as_str()),
        ("MODE", "string")
    );
    assert_eq!(j.args[0].comments, ["which"]);
    assert!(j.args[1].comments.is_empty());
    assert_eq!(j.results[0].comments, ["the id"]);
    assert_eq!(j.results[1].ty, "binary");
    assert!(d.job("OHNE_CODE").is_some());
    assert!(s.jobs.iter().all(|j| j.name != "OHNE_CODE"));
}

#[test]
fn description_without_default_globals() {
    let s = parse(&SgbdBuilder::program("d_test").no_default_globals());
    assert!(s.description.global.is_empty());
}

#[test]
#[should_panic(expected = "line break")]
fn description_values_cannot_hold_line_breaks() {
    SgbdBuilder::program("d").global("X", "a\nb").build();
}

#[test]
fn bad_magic() {
    let mut b = SgbdBuilder::program("d_test").build();
    b[0] = b'X';
    assert!(matches!(Sgbd::parse(b), Err(Error::BadMagic)));
    assert!(matches!(Sgbd::parse(Vec::new()), Err(Error::BadMagic)));
    assert!(matches!(
        Sgbd::parse(b"@EDIABAS".to_vec()),
        Err(Error::BadMagic)
    ));
}

#[test]
fn truncated_files_report_eof() {
    let full = SgbdBuilder::program("d_test")
        .uses("x")
        .job("J", [0])
        .table("T", &["A"], &[&["1"]])
        .build();
    // Only the magic: the header words are missing.
    assert!(matches!(
        Sgbd::parse(full[..15].to_vec()),
        Err(Error::Eof(_))
    ));
    // Cut at every length: never a panic, and anything but the whole file is
    // an error or (when only the code is cut) still readable.
    let mut errors = 0;
    for n in 0..full.len() {
        match Sgbd::parse(full[..n].to_vec()) {
            Err(Error::Eof(_)) | Err(Error::BadMagic) => errors += 1,
            Err(e) => panic!("unexpected {e} at {n}"),
            Ok(_) => {}
        }
    }
    assert!(errors > full.len() / 2);
    assert!(Sgbd::parse(full).is_ok());
}

#[test]
fn unterminated_table_cell_is_an_error() {
    // Drop the last byte of the file: the final cell loses its terminator.
    let mut b = SgbdBuilder::program("d_test")
        .table("T", &["A"], &[&["1"]])
        .build();
    b.pop();
    assert!(matches!(Sgbd::parse(b), Err(Error::Eof(_))));
}

#[test]
fn open_and_summary_read_from_disk() {
    let dir = TempDir::new("sgbd");
    let path = SgbdBuilder::group("d_test")
        .job("IDENTIFIKATION", [0])
        .write_to(dir.path());
    assert_eq!(path.file_name().unwrap(), "d_test.grp");
    let s = Sgbd::open(&path).unwrap();
    assert_eq!(s.kind, Kind::Group);
    assert_eq!(s.jobs[0].name, "IDENTIFIKATION");
    let (kind, desc) = read_summary(&path).unwrap();
    assert_eq!(kind, Kind::Group);
    assert_eq!(desc.get("ECU"), Some("D_TEST"));
    assert!(matches!(
        Sgbd::open(dir.path().join("nope.prg")),
        Err(Error::Io(_))
    ));
    assert!(matches!(
        read_summary(dir.path().join("nope.prg")),
        Err(Error::Io(_))
    ));
}

#[test]
fn summary_of_a_non_sgbd_file_is_bad_magic() {
    let dir = TempDir::new("sgbd-bad");
    let path = dir.path().join("x.prg");
    std::fs::write(&path, b"hello").unwrap();
    assert!(matches!(read_summary(&path), Err(Error::BadMagic)));
    assert!(matches!(Sgbd::open(&path), Err(Error::BadMagic)));
}

#[test]
fn clone_and_empty() {
    let e = Sgbd::empty();
    assert_eq!(e.kind, Kind::Program);
    assert_eq!(e.array_size, 1024);
    assert!(e.data().is_empty());
    let s = parse(&SgbdBuilder::program("d_test").job("J", [1, 2]));
    let c = s.clone();
    assert_eq!(c.data(), s.data());
    assert_eq!(c.jobs[0].name, "J");
}

#[test]
fn errors_print() {
    assert_eq!(Error::BadMagic.to_string(), "not an EDIABAS object");
    assert!(Error::Eof(0x10).to_string().contains("0x10"));
    let io = Error::Io(std::io::Error::other("x"));
    assert!(io.to_string().starts_with("io:"));
}
