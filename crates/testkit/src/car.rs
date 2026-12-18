//! A synthetic car: group and program files, written into a temp directory,
//! and a simulation that answers the telegrams their jobs send. Everything
//! here is made up (module names are the generic ones the diag crate scans,
//! the variants are `tk*`). No BMW data.
//!
//! Protocol: BMW-FAST (concept 0x010F), KWP2000 style services.
//!
//! | job            | request data  | answer data                          |
//! |----------------|---------------|--------------------------------------|
//! | IDENTIFIKATION | `1A 80`       | `5A 80 <variant id> <v1> <v2>`       |
//! | FS_LESEN       | `18 02 FF FF` | `58 <n>` then n times `<hi> <lo> <status>` |
//! | FS_LOESCHEN    | `14 FF 00`    | `54 FF 00` (or `7F 14 31`)           |
//! | STATUS_MESSWERTE (engine) | `21 01` | `61 01 <rpm u16> <coolant> <intake> <volt> <speed> <throttle>` |
//!
//! The group file (`d_motor.grp`) sends IDENTIFIKATION and picks the variant
//! from the id byte via its table `GRUPPE`. The program file has the other
//! jobs, the fault text tables `FORTTEXTE` and `FVORHANDEN`. The engine
//! variant `uses` the base file `tkbase.prg`, whose table `FEINHEITEN` gives
//! the units (read with `tabsetex`).

use std::path::Path;

use best::sim::SimInterface;
use best::{Ediabas, Interface};

use crate::asm::*;
use crate::recording::{CallLog, Recording};
use crate::script::{SimScript, TESTER, frame};
use crate::tmp::TempDir;
use crate::writer::{JobDocSpec, SgbdBuilder};

/// Comm parameters the INITIALISIERUNG jobs set (concept 0x010F, BMW-FAST).
pub const COMM: [u32; 7] = [0x010F, 115_200, 1000, 20, 20, 3, 5000];
/// Trap bit of IFH-0009 (no answer from the control unit).
pub const NO_ANSWER_MASK: u32 = 1 << 19;
/// Name of the base file the engine variant uses.
pub const BASE_FILE: &str = "tkbase";

#[derive(Debug, Clone, PartialEq)]
pub struct FaultSpec {
    pub code: u16,
    /// Bit 0: present now.
    pub status: u8,
    /// Texts in the fault table. `None`: the code is not in the table, the
    /// job shows the default row.
    pub texts: Option<FaultTexts>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FaultTexts {
    pub place: String,
    pub symptom: String,
    pub warning: String,
}

impl FaultSpec {
    pub fn new(code: u16, status: u8, place: &str, symptom: &str, warning: &str) -> Self {
        Self {
            code,
            status,
            texts: Some(FaultTexts {
                place: place.into(),
                symptom: symptom.into(),
                warning: warning.into(),
            }),
        }
    }

    /// A fault code the text table does not know.
    pub fn unknown(code: u16, status: u8) -> Self {
        Self {
            code,
            status,
            texts: None,
        }
    }
}

/// Text the default (last) row of the fault table gives.
pub const DEFAULT_PLACE: &str = "unknown fault location";
pub const DEFAULT_SYMPTOM: &str = "no symptom stored";
pub const DEFAULT_WARNING: &str = "no warning lamp";
pub const PRESENT: &str = "present";
pub const NOT_PRESENT: &str = "not present now";

/// One engine reading as the ECU sends it, and what the job should report.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiveSample {
    pub rpm_raw: u16,
    pub coolant_raw: u8,
    pub intake_raw: u8,
    pub volt_raw: u8,
    pub speed: u8,
    pub throttle_raw: u8,
}

impl LiveSample {
    pub fn rpm(&self) -> f64 {
        self.rpm_raw as f64 * 0.25
    }
    pub fn coolant_c(&self) -> i64 {
        self.coolant_raw as i64 - 40
    }
    pub fn intake_c(&self) -> i64 {
        self.intake_raw as i64 - 40
    }
    pub fn volt(&self) -> f64 {
        self.volt_raw as f64 * 0.1
    }
    pub fn throttle_pct(&self) -> f64 {
        self.throttle_raw as f64 * 0.5
    }

    /// Answer data of STATUS_MESSWERTE.
    pub fn data(&self) -> Vec<u8> {
        let r = self.rpm_raw.to_be_bytes();
        vec![
            0x61,
            0x01,
            r[0],
            r[1],
            self.coolant_raw,
            self.intake_raw,
            self.volt_raw,
            self.speed,
            self.throttle_raw,
        ]
    }
}

/// The engine answers these in turn, then starts over.
pub const ENGINE_SAMPLES: [LiveSample; 3] = [
    LiveSample {
        rpm_raw: 3200,
        coolant_raw: 130,
        intake_raw: 60,
        volt_raw: 138,
        speed: 0,
        throttle_raw: 20,
    },
    LiveSample {
        rpm_raw: 3400,
        coolant_raw: 131,
        intake_raw: 60,
        volt_raw: 139,
        speed: 0,
        throttle_raw: 24,
    },
    LiveSample {
        rpm_raw: 8000,
        coolant_raw: 132,
        intake_raw: 61,
        volt_raw: 140,
        speed: 50,
        throttle_raw: 90,
    },
];

#[derive(Debug, Clone, PartialEq)]
pub struct ModuleSpec {
    /// Group file name without extension (one of `diag::modules::MODULES`).
    pub group: String,
    pub variant: String,
    pub family: String,
    pub address: u8,
    /// Byte in the IDENTIFIKATION answer that selects the variant.
    pub variant_id: u8,
    pub faults: Vec<FaultSpec>,
    /// What the fault memory holds after a clear, for scripted interfaces
    /// (the plain simulation answers `faults` for ever). Their texts are in the
    /// fault table.
    pub faults_after_clear: Vec<FaultSpec>,
    /// False: the module is in the car's file set but never answers.
    pub answers: bool,
    /// The module answers a clear request with a negative response.
    pub rejects_clear: bool,
    /// FS_LESEN of this variant sends a write request (0x2E), a broken file.
    pub writes_on_read: bool,
    /// STATUS_* jobs, the base file and the engine samples.
    pub live: bool,
}

impl ModuleSpec {
    pub fn new(group: &str, variant: &str, address: u8, variant_id: u8) -> Self {
        Self {
            group: group.into(),
            variant: variant.into(),
            family: variant
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .into(),
            address,
            variant_id,
            faults: Vec::new(),
            faults_after_clear: Vec::new(),
            answers: true,
            rejects_clear: false,
            writes_on_read: false,
            live: false,
        }
    }

    /// Engine: live data, two faults and one the table does not know.
    pub fn engine() -> Self {
        Self::new("d_motor", "tkmot1", 0x12, 0x21)
            .fault(FaultSpec::new(
                0x2A8F,
                0x01,
                "Coolant sensor: open circuit",
                "no signal",
                "lamp on",
            ))
            .fault(FaultSpec::new(
                0x1234,
                0x00,
                "Kühlmittel Ladeluft: Wert zu hoch",
                "value too high",
                "no lamp",
            ))
            .fault(FaultSpec::unknown(0x0F42, 0x01))
            .with_live()
    }

    /// Instrument cluster without faults.
    pub fn cluster() -> Self {
        Self::new("d_kombi", "tkkombi1", 0x60, 0x31)
    }

    pub fn fault(mut self, f: FaultSpec) -> Self {
        self.faults.push(f);
        self
    }

    /// A fault that is present again after the memory was cleared.
    pub fn fault_after_clear(mut self, f: FaultSpec) -> Self {
        self.faults_after_clear.push(f);
        self
    }

    pub fn silent(mut self) -> Self {
        self.answers = false;
        self
    }

    pub fn rejecting_clear(mut self) -> Self {
        self.rejects_clear = true;
        self
    }

    pub fn writing_on_read(mut self) -> Self {
        self.writes_on_read = true;
        self
    }

    pub fn with_live(mut self) -> Self {
        self.live = true;
        self
    }

    fn ident_data(&self) -> Vec<u8> {
        vec![0x5A, 0x80, self.variant_id, 0x01, 0x02]
    }

    fn fault_reply(&self) -> Vec<u8> {
        fault_data(&self.faults)
    }
}

/// Answer data of FS_LESEN for these faults.
pub fn fault_data(faults: &[FaultSpec]) -> Vec<u8> {
    let mut d = vec![0x58, faults.len() as u8];
    for f in faults {
        d.extend(f.code.to_be_bytes());
        d.push(f.status);
    }
    d
}

pub struct CarBuilder {
    modules: Vec<ModuleSpec>,
}

impl CarBuilder {
    pub fn module(mut self, m: ModuleSpec) -> Self {
        self.modules.push(m);
        self
    }

    pub fn modules(mut self, list: impl IntoIterator<Item = ModuleSpec>) -> Self {
        self.modules.extend(list);
        self
    }

    pub fn build(self) -> FakeCar {
        FakeCar::from_modules(self.modules)
    }
}

pub struct FakeCar {
    dir: TempDir,
    script: SimScript,
    modules: Vec<ModuleSpec>,
}

impl FakeCar {
    pub fn builder() -> CarBuilder {
        CarBuilder {
            modules: Vec::new(),
        }
    }

    /// Engine and cluster answer; the park distance module `d_pdc` has its
    /// files but stays silent.
    pub fn standard() -> Self {
        Self::builder()
            .module(ModuleSpec::engine())
            .module(ModuleSpec::cluster())
            .module(ModuleSpec::new("d_pdc", "tkpdc1", 0x66, 0x41).silent())
            .build()
    }

    fn from_modules(modules: Vec<ModuleSpec>) -> Self {
        let dir = TempDir::new("car");
        let mut script = SimScript::new();
        script.ubatt(12_400).ignition(12_300);
        for m in &modules {
            group_file(m).write_to(dir.path());
            variant_file(m).write_to(dir.path());
            if m.answers {
                add_answers(&mut script, m);
            }
        }
        if modules.iter().any(|m| m.live) {
            base_file().write_to(dir.path());
        }
        Self {
            dir,
            script,
            modules,
        }
    }

    /// The ECU directory: pass it to `Ediabas::new` or `diag::spawn`.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    pub fn script(&self) -> &SimScript {
        &self.script
    }

    pub fn modules(&self) -> &[ModuleSpec] {
        &self.modules
    }

    pub fn module(&self, group: &str) -> &ModuleSpec {
        self.modules
            .iter()
            .find(|m| m.group == group)
            .unwrap_or_else(|| panic!("no module {group} in the car"))
    }

    /// A fresh simulation interface answering for this car.
    pub fn interface(&self) -> SimInterface {
        self.script.interface()
    }

    /// An `Ediabas` over the car's files and a fresh simulation interface.
    pub fn ediabas(&self) -> Ediabas {
        let mut ed = Ediabas::new(self.dir());
        ed.set_interface(Box::new(self.interface()));
        ed
    }

    /// Interface maker for `diag::spawn`. The interface is built on the
    /// worker's thread, as `spawn` requires.
    pub fn interface_factory(
        &self,
    ) -> impl FnOnce() -> Option<Box<dyn Interface>> + Send + 'static {
        let text = self.script.text();
        move || {
            Some(
                Box::new(SimInterface::new(best::sim::SimFile::parse(&text))) as Box<dyn Interface>,
            )
        }
    }

    /// Like `interface_factory`, and everything the jobs do to the interface
    /// is logged in `log`.
    pub fn recording_factory(
        &self,
        log: CallLog,
    ) -> impl FnOnce() -> Option<Box<dyn Interface>> + Send + 'static {
        let text = self.script.text();
        move || {
            let sim = SimInterface::new(best::sim::SimFile::parse(&text));
            Some(Box::new(Recording::new(sim, log)) as Box<dyn Interface>)
        }
    }
}

// ---------------------------------------------------------------------------
// Files

fn hex2(v: u8) -> String {
    format!("0x{v:02X}")
}

fn hex4(v: u16) -> String {
    format!("0x{v:04X}")
}

fn request(m: &ModuleSpec, data: &[u8]) -> Vec<u8> {
    frame(m.address, TESTER, data)
}

fn init_job() -> Code {
    let mut a = Asm::new();
    a.xconnect()
        .xsetpar(&comm_params_u32(&COMM))
        .ergb("DONE", Imm8(1))
        .eoj();
    a.finish()
}

fn exit_job() -> Code {
    let mut a = Asm::new();
    a.xhangup().eoj();
    a.finish()
}

fn group_file(m: &ModuleSpec) -> SgbdBuilder {
    let mut a = Asm::new();
    a.mov(sr(1), Bytes(&request(m, &[0x1A, 0x80])))
        .xsend(sr(2), sr(1))
        .mov(br(0), idx(sr(2), 5))
        .fix2hex(sr(3), br(0))
        .tabset("GRUPPE")
        .tabseek("ID", sr(3))
        .jz("unknown")
        .tabget(sr(4), "VARIANTE")
        .tabget(sr(5), "FAMILIE")
        .ergs("VARIANTE", sr(4))
        .ergs("FAMILIE", sr(5))
        .ergs("JOB_STATUS", "OKAY")
        .eoj()
        .label("unknown")
        .ergs("JOB_STATUS", "ERROR_UNKNOWN_VARIANT")
        .eoj();
    let ident = a.finish();

    SgbdBuilder::group(&m.group)
        .table_rows(
            "GRUPPE",
            &["ID", "VARIANTE", "FAMILIE"],
            vec![
                vec!["0xEE".into(), "tkdecoy".into(), "TKDECOY".into()],
                vec![hex2(m.variant_id), m.variant.clone(), m.family.clone()],
            ],
        )
        .job("INITIALISIERUNG", init_job())
        .job("ENDE", exit_job())
        .job_with_doc(
            "IDENTIFIKATION",
            ident,
            JobDocSpec::new()
                .comment("Finds the variant (synthetic)")
                .result("VARIANTE", "string", "variant file name")
                .result("FAMILIE", "string", "")
                .result("JOB_STATUS", "string", "OKAY or an error text"),
        )
}

fn variant_file(m: &ModuleSpec) -> SgbdBuilder {
    let mut b = SgbdBuilder::program(&m.variant)
        .job("INITIALISIERUNG", init_job())
        .job("ENDE", exit_job())
        .job_with_doc("IDENT", ident_job(m), ident_doc())
        .job_with_doc("FS_LESEN", read_faults_job(m), fault_doc())
        .job_with_doc(
            "FS_LOESCHEN",
            clear_faults_job(m),
            JobDocSpec::new()
                .comment("Clears the fault memory (synthetic)")
                .result("JOB_STATUS", "string", "OKAY or an error text"),
        )
        .table_rows(
            "FORTTEXTE",
            &["ORT", "ORTTEXT", "SYMPTOM", "WARNUNG"],
            fault_rows(m),
        )
        .table(
            "FVORHANDEN",
            &["STATUS", "TEXT"],
            &[&["0", NOT_PRESENT], &["1", PRESENT], &["0xFF", "unknown"]],
        );
    if m.live {
        b = b
            .uses(BASE_FILE)
            .job_with_doc("STATUS_MESSWERTE", live_job(m), live_doc())
            .job_with_doc("STATUS_KEINE_ANTWORT", no_answer_job(m), no_answer_doc())
            .job_with_doc(
                "STATUS_SCHREIBTEST",
                write_probe_job(m),
                JobDocSpec::new()
                    .comment("Sends a write request. A broken job, to test the gate.")
                    .result("JOB_STATUS", "string", ""),
            );
    }
    b
}

fn ident_doc() -> JobDocSpec {
    JobDocSpec::new()
        .comment("Identification (synthetic)")
        .result("ID_SG_ADR", "int", "address")
        .result("ID_ROH", "binary", "raw answer data")
        .result("ID_KENNUNG", "string", "variant id as hex")
        .result("ID_NAME", "string", "")
        .result("JOB_STATUS", "string", "OKAY")
}

fn fault_doc() -> JobDocSpec {
    JobDocSpec::new()
        .comment("Reads the fault memory (synthetic)")
        .result("F_ANZ", "int", "number of faults")
        .result("F_ORT_NR", "int", "fault location number")
        .result("F_ORT_TEXT", "string", "")
        .result("F_SYMPTOM_TEXT", "string", "")
        .result("F_WARNUNG_TEXT", "string", "")
        .result("F_VORHANDEN_TEXT", "string", "")
        .result("JOB_STATUS", "string", "OKAY")
}

fn live_doc() -> JobDocSpec {
    let mut d = JobDocSpec::new().comment("Engine measurement values (synthetic)");
    for (name, ty, unit) in [
        ("NMOT", "real", "engine speed"),
        ("TMOT", "int", "coolant temperature"),
        ("TANS", "int", "intake air temperature"),
        ("UB", "real", "battery voltage"),
        ("VFZG", "int", "vehicle speed"),
        ("WDKBA", "real", "throttle opening"),
    ] {
        d = d.result(&format!("STAT_{name}_WERT"), ty, unit).result(
            &format!("STAT_{name}_EINH"),
            "string",
            "unit",
        );
    }
    d.result("JOB_STATUS", "string", "OKAY")
}

fn no_answer_doc() -> JobDocSpec {
    JobDocSpec::new()
        .comment("Asks something the ECU does not answer; reports the error as JOB_STATUS")
        .result("STAT_NIE_WERT", "int", "")
        .result("JOB_STATUS", "string", "")
}

fn fault_rows(m: &ModuleSpec) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = m
        .faults
        .iter()
        .chain(&m.faults_after_clear)
        .filter_map(|f| {
            f.texts.as_ref().map(|t| {
                vec![
                    hex4(f.code),
                    t.place.clone(),
                    t.symptom.clone(),
                    t.warning.clone(),
                ]
            })
        })
        .collect();
    // A seek that misses selects the last row: it is the default.
    rows.push(vec![
        "0xFFFF".into(),
        DEFAULT_PLACE.into(),
        DEFAULT_SYMPTOM.into(),
        DEFAULT_WARNING.into(),
    ]);
    rows
}

fn ident_job(m: &ModuleSpec) -> Code {
    let mut a = Asm::new();
    a.mov(sr(1), Bytes(&request(m, &[0x1A, 0x80])))
        .xsend(sr(2), sr(1))
        .ergb("ID_SG_ADR", Imm8(m.address))
        .ergy("ID_ROH", slice(sr(2), 3, 5))
        .mov(br(0), idx(sr(2), 5))
        .fix2hex(sr(3), br(0))
        .ergs("ID_KENNUNG", sr(3))
        .mov(sr(4), "TKTEST-")
        .strcat(sr(4), sr(3))
        .ergs("ID_NAME", sr(4))
        .ergs("JOB_STATUS", "OKAY")
        .eoj();
    a.finish()
}

fn read_faults_job(m: &ModuleSpec) -> Code {
    let mut a = Asm::new();
    if m.writes_on_read {
        a.mov(sr(1), Bytes(&request(m, &[0x2E, 0xF1, 0x90, 0x01])))
            .xsend(sr(2), sr(1))
            .ergs("JOB_STATUS", "OKAY")
            .eoj();
        return a.finish();
    }
    a.mov(sr(1), Bytes(&request(m, &[0x18, 0x02, 0xFF, 0xFF])))
        .xsend(sr(2), sr(1))
        // S2: format, target, source, 58, count, then 3 bytes per fault
        .mov(br(0), idx(sr(2), 4))
        .ergb("F_ANZ", br(0))
        .enewset()
        .comp(br(0), Imm8(0))
        .jz("done")
        .mov(ir(1), Imm16(5))
        .label("next")
        .mov(br(5), idx_reg(sr(2), ir(1)))
        .adds(ir(1), Imm8(1))
        .mov(br(4), idx_reg(sr(2), ir(1)))
        .adds(ir(1), Imm8(1))
        .mov(br(6), idx_reg(sr(2), ir(1)))
        .adds(ir(1), Imm8(1))
        // I2 is B4 and B5: the fault code
        .ergw("F_ORT_NR", ir(2))
        .fix2hex(sr(3), ir(2))
        .tabset("FORTTEXTE")
        .tabseek("ORT", sr(3))
        .tabget(sr(4), "ORTTEXT")
        .ergs("F_ORT_TEXT", sr(4))
        .tabget(sr(4), "SYMPTOM")
        .ergs("F_SYMPTOM_TEXT", sr(4))
        .tabget(sr(4), "WARNUNG")
        .ergs("F_WARNUNG_TEXT", sr(4))
        .and(br(6), Imm8(1))
        .tabset("FVORHANDEN")
        .tabseeku("STATUS", br(6))
        .tabget(sr(4), "TEXT")
        .ergs("F_VORHANDEN_TEXT", sr(4))
        .enewset()
        .subb(br(0), Imm8(1))
        .jnz("next")
        .label("done")
        .ergs("JOB_STATUS", "OKAY")
        .eoj();
    a.finish()
}

fn clear_faults_job(m: &ModuleSpec) -> Code {
    let mut a = Asm::new();
    a.mov(sr(1), Bytes(&request(m, &[0x14, 0xFF, 0x00])))
        .xsend(sr(2), sr(1))
        .mov(br(0), idx(sr(2), 3))
        .comp(br(0), Imm8(0x54))
        .jnz("rejected")
        .ergs("JOB_STATUS", "OKAY")
        .eoj()
        .label("rejected")
        .ergs("JOB_STATUS", "ERROR_ECU_REJECTED")
        .eoj();
    a.finish()
}

fn live_job(m: &ModuleSpec) -> Code {
    let mut a = Asm::new();
    a.mov(sr(1), Bytes(&request(m, &[0x21, 0x01])))
        .xsend(sr(2), sr(1))
        .mov(br(0), idx(sr(2), 3))
        .comp(br(0), Imm8(0x61))
        .jnz("rejected")
        // units live in the base file
        .tabsetex("FEINHEITEN", BASE_FILE);

    let unit = |a: &mut Asm, name: &str| {
        a.tabseek("NAME", name)
            .tabget(sr(5), "EINHEIT")
            .ergs(&format!("STAT_{name}_EINH"), sr(5));
    };

    // engine speed: u16 into I2 (B5 high, B4 low), times 0.25
    a.clear(lr(1))
        .mov(br(5), idx(sr(2), 5))
        .mov(br(4), idx(sr(2), 6))
        .fix2flt(fr(0), ir(2))
        .a2flt(fr(1), "0.25")
        .fmul(fr(0), fr(1))
        .ergr("STAT_NMOT_WERT", fr(0));
    unit(&mut a, "NMOT");

    // temperatures: raw - 40, 16 bit signed
    for (name, at) in [("TMOT", 7u16), ("TANS", 8)] {
        a.clear(lr(1))
            .mov(br(4), idx(sr(2), at))
            .subb(ir(2), Imm8(40))
            .ergi(&format!("STAT_{name}_WERT"), ir(2));
        unit(&mut a, name);
    }

    // battery voltage: raw * 0.1
    a.clear(lr(1))
        .mov(br(4), idx(sr(2), 9))
        .fix2flt(fr(0), ir(2))
        .a2flt(fr(1), "0.1")
        .fmul(fr(0), fr(1))
        .ergr("STAT_UB_WERT", fr(0));
    unit(&mut a, "UB");

    a.clear(lr(1))
        .mov(br(4), idx(sr(2), 10))
        .ergw("STAT_VFZG_WERT", ir(2));
    unit(&mut a, "VFZG");

    a.clear(lr(1))
        .mov(br(4), idx(sr(2), 11))
        .fix2flt(fr(0), ir(2))
        .a2flt(fr(1), "0.5")
        .fmul(fr(0), fr(1))
        .ergr("STAT_WDKBA_WERT", fr(0));
    unit(&mut a, "WDKBA");

    a.ergs("JOB_STATUS", "OKAY")
        .eoj()
        .label("rejected")
        .ergs("JOB_STATUS", "ERROR_ECU_REJECTED")
        .eoj();
    a.finish()
}

fn no_answer_job(m: &ModuleSpec) -> Code {
    let mut a = Asm::new();
    a.settmr(NO_ANSWER_MASK)
        // the sim has no answer for this request
        .mov(sr(1), Bytes(&request(m, &[0x21, 0x7F])))
        .xsend(sr(2), sr(1))
        .jt("failed")
        .ergs("JOB_STATUS", "OKAY")
        .eoj()
        .label("failed")
        .clrt()
        .ergs("JOB_STATUS", "ERROR_ECU_NO_ANSWER")
        .eoj();
    a.finish()
}

fn write_probe_job(m: &ModuleSpec) -> Code {
    let mut a = Asm::new();
    a.mov(sr(1), Bytes(&request(m, &[0x2E, 0xF1, 0x90, 0x01])))
        .xsend(sr(2), sr(1))
        .ergs("JOB_STATUS", "OKAY")
        .eoj();
    a.finish()
}

/// Base file the engine variant uses: units table, one job without telegram.
fn base_file() -> SgbdBuilder {
    let mut a = Asm::new();
    a.tabset("FEINHEITEN")
        .tabrows(br(0))
        .tabcols(br(1))
        .ergb("ZEILEN", br(0))
        .ergb("SPALTEN", br(1))
        .ergs("ECU", "TKBASE")
        .eoj_status("OKAY");
    SgbdBuilder::program(BASE_FILE)
        .job("INITIALISIERUNG", init_job())
        .job("ENDE", exit_job())
        .job_with_doc(
            "INFO",
            a.finish(),
            JobDocSpec::new()
                .comment("Base file info, no telegram (synthetic)")
                .result("ZEILEN", "int", "rows of FEINHEITEN plus header"),
        )
        .table(
            "FEINHEITEN",
            &["NAME", "EINHEIT"],
            &[
                &["NMOT", "1/min"],
                &["TMOT", "Grad C"],
                &["TANS", "Grad C"],
                &["UB", "Volt"],
                &["VFZG", "km/h"],
                &["WDKBA", "%"],
            ],
        )
}

fn add_answers(s: &mut SimScript, m: &ModuleSpec) {
    let ecu = m.address;
    s.on_ecu(ecu, &[0x1A, 0x80], &m.ident_data());
    s.on_ecu(ecu, &[0x18, 0x02, 0xFF, 0xFF], &m.fault_reply());
    let clear_reply: &[u8] = if m.rejects_clear {
        &[0x7F, 0x14, 0x31]
    } else {
        &[0x54, 0xFF, 0x00]
    };
    s.on_ecu(ecu, &[0x14, 0xFF, 0x00], clear_reply);
    if m.live {
        for sample in &ENGINE_SAMPLES {
            s.on_ecu(ecu, &[0x21, 0x01], &sample.data());
        }
    }
    // The sim answers a write too: only the gate may stop it.
    s.on_ecu(ecu, &[0x2E, 0xF1, 0x90, 0x01], &[0x6E, 0xF1, 0x90]);
}
