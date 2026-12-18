//! Live data definitions: which values to read from a module (presets for the
//! main values, every `STATUS_*` job as the expert fallback), matching them
//! against what a variant file offers, sample history and CSV recording.
//! Nothing here talks to the car.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use best::ResultValue;
use sgbd::Sgbd;

/// Samples kept per value, and so the longest sparkline.
pub const HISTORY: usize = 120;

/// One value a preset can show. Several candidates share a label: the first one the
/// module's variant file really offers wins, so one preset works for every engine.
pub struct Value {
    pub label_en: &'static str,
    pub label_de: &'static str,
    pub unit: &'static str,
    pub job: &'static str,
    pub args: &'static str,
    pub result: &'static str,
    /// The job answers what `args` ask for, so its result names are not in the
    /// job description. Only the job has to exist.
    pub dynamic: bool,
}

const fn val(
    label_en: &'static str,
    label_de: &'static str,
    unit: &'static str,
    job: &'static str,
    result: &'static str,
) -> Value {
    Value {
        label_en,
        label_de,
        unit,
        job,
        args: "",
        result,
        dynamic: false,
    }
}

/// Like `val`, for a job that takes `args` and answers with undocumented results.
const fn dynamic(
    label_en: &'static str,
    label_de: &'static str,
    unit: &'static str,
    job: &'static str,
    args: &'static str,
    result: &'static str,
) -> Value {
    Value {
        label_en,
        label_de,
        unit,
        job,
        args,
        result,
        dynamic: true,
    }
}

pub struct Preset {
    /// Group file name, like `Module::id`.
    pub module: &'static str,
    pub title: &'static str,
    pub candidates: &'static [Value],
}

/// Measurement block of the diesel engine ECUs (D60M47A0 and friends), as the
/// Deep OBD sample page asks for it. One telegram answers all values below.
const DIESEL_BLOCK: &str = "NEIN;IUBAT;ITKUM;CTSCD_tClntLin;ITKRS;ILMKG;ILMMG;SLMMG;ITUMG;IPLAD;SPLAD;ITLAL;IPUMG;IPRDR;SPRDR;ITAVO;ITAVP1;IPDIP;IDSLRE;IREAN;EGT_st;ISRBF;ISOED;ISBLS;IFPWG;IVKMH;IAFZG";
const DIESEL_JOB: &str = "STATUS_MESSWERTBLOCK_LESEN";

/// Petrol MEV9 (N46) has STATUS_MESSWERTE, which answers many values in one
/// telegram: listed first because the K-line is slow. The single-value jobs
/// come second, for variants without it.
static ENGINE: &[Value] = &[
    val(
        "Engine speed",
        "Motordrehzahl",
        "rpm",
        "STATUS_MESSWERTE",
        "STAT_NMOT_WERT",
    ),
    val(
        "Engine speed",
        "Motordrehzahl",
        "rpm",
        "STATUS_MOTORDREHZAHL",
        "STAT_MOTORDREHZAHL_WERT",
    ),
    val(
        "Coolant temperature",
        "Kühlmitteltemperatur",
        "°C",
        "STATUS_MESSWERTE",
        "STAT_TMOT_WERT",
    ),
    dynamic(
        "Coolant temperature",
        "Kühlmitteltemperatur",
        "°C",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_KUEHLMITTELTEMPERATUR_WERT",
    ),
    val(
        "Coolant temperature",
        "Kühlmitteltemperatur",
        "°C",
        "STATUS_MOTORTEMPERATUR",
        "STAT_MOTORTEMPERATUR_WERT",
    ),
    val(
        "Oil temperature",
        "Öltemperatur",
        "°C",
        "OELSENSOR_LESEN",
        "OEL_TEMP_WERT",
    ),
    val(
        "Intake air temperature",
        "Ansauglufttemperatur",
        "°C",
        "STATUS_MESSWERTE",
        "STAT_TANS_WERT",
    ),
    dynamic(
        "Intake air temperature",
        "Ansauglufttemperatur",
        "°C",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_LADELUFTTEMPERATUR_WERT",
    ),
    val(
        "Intake air temperature",
        "Ansauglufttemperatur",
        "°C",
        "STATUS_AN_LUFTTEMPERATUR",
        "STAT_AN_LUFTTEMPERATUR_WERT",
    ),
    val(
        "Battery voltage",
        "Batteriespannung",
        "V",
        "STATUS_MESSWERTE",
        "STAT_UB_WERT",
    ),
    dynamic(
        "Battery voltage",
        "Batteriespannung",
        "V",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_UBATT_WERT",
    ),
    val(
        "Battery voltage",
        "Batteriespannung",
        "V",
        "STATUS_UBATT",
        "STAT_UBATT_WERT",
    ),
    val(
        "Vehicle speed",
        "Fahrgeschwindigkeit",
        "km/h",
        "STATUS_MESSWERTE",
        "STAT_VFZG_WERT",
    ),
    dynamic(
        "Vehicle speed",
        "Fahrgeschwindigkeit",
        "km/h",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_GESCHWINDIGKEIT_WERT",
    ),
    val(
        "Throttle opening",
        "Drosselklappe",
        "%",
        "STATUS_MESSWERTE",
        "STAT_WDKBA_WERT",
    ),
    dynamic(
        "Accelerator pedal",
        "Fahrpedal",
        "%",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_FAHRERWUNSCH_PEDAL_WERT",
    ),
    val(
        "Air mass",
        "Luftmasse",
        "kg/h",
        "STATUS_MESSWERTE",
        "STAT_MSHFM_WERT",
    ),
    dynamic(
        "Air mass",
        "Luftmasse",
        "kg/h",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_LUFTMASSE_WERT",
    ),
    val(
        "Air mass",
        "Luftmasse",
        "kg/h",
        "STATUS_LMM_MASSE",
        "STAT_LMM_MASSE_WERT",
    ),
    val(
        "Oxygen sensor voltage",
        "Lambdasondenspannung",
        "V",
        "STATUS_L_SONDE",
        "STAT_L_SONDE_WERT",
    ),
    dynamic(
        "Boost pressure",
        "Ladedruck",
        "hPa",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_LADEDRUCK_WERT",
    ),
    dynamic(
        "Rail pressure",
        "Raildruck",
        "bar",
        DIESEL_JOB,
        DIESEL_BLOCK,
        "STAT_RAILDRUCK_WERT",
    ),
];

static DSC: &[Value] = &[
    val(
        "Wheel front left",
        "Rad vorne links",
        "km/h",
        "STATUS_RADGESCHWINDIGKEIT",
        "STAT_RAD_GESCHW_VL_WERT",
    ),
    val(
        "Wheel front right",
        "Rad vorne rechts",
        "km/h",
        "STATUS_RADGESCHWINDIGKEIT",
        "STAT_RAD_GESCHW_VR_WERT",
    ),
    val(
        "Wheel rear left",
        "Rad hinten links",
        "km/h",
        "STATUS_RADGESCHWINDIGKEIT",
        "STAT_RAD_GESCHW_HL_WERT",
    ),
    val(
        "Wheel rear right",
        "Rad hinten rechts",
        "km/h",
        "STATUS_RADGESCHWINDIGKEIT",
        "STAT_RAD_GESCHW_HR_WERT",
    ),
    val(
        "Steering angle",
        "Lenkwinkel",
        "°",
        "STATUS_ANALOG",
        "STAT_SUMMEN_LENKWINKEL_WERT_AFS",
    ),
    val(
        "Steering angle",
        "Lenkwinkel",
        "°",
        "STATUS_SENSOREN",
        "STAT_LENKWINKEL_WERT",
    ),
    val(
        "Acceleration forward",
        "Längsbeschleunigung",
        "m/s²",
        "STATUS_ANALOG",
        "STAT_LAENGSBESCHLEUNIGUNG_WERT",
    ),
    val(
        "Acceleration forward",
        "Längsbeschleunigung",
        "g",
        "STATUS_SENSOREN",
        "STAT_LAENGSBESCHLEUNIGUNG_WERT",
    ),
    val(
        "Acceleration sideways",
        "Querbeschleunigung",
        "m/s²",
        "STATUS_ANALOG",
        "STAT_QUERBESCHLEUNIGUNG_WERT_1",
    ),
    val(
        "Acceleration sideways",
        "Querbeschleunigung",
        "g",
        "STATUS_SENSOREN",
        "STAT_QUERBESCHLEUNIGUNG_WERT",
    ),
];

static CLIMATE: &[Value] = &[
    val(
        "Inside temperature",
        "Innentemperatur",
        "°C",
        "STATUS_REGLERGROESSEN",
        "STAT_TINNEN_WERT",
    ),
    val(
        "Inside temperature",
        "Innentemperatur",
        "°C",
        "STATUS_IHX_WERTE",
        "STAT_T_INNEN_WERT",
    ),
    val(
        "Outside temperature",
        "Außentemperatur",
        "°C",
        "STATUS_REGLERGROESSEN",
        "STAT_TAUSSEN_WERT",
    ),
    val(
        "Outside temperature",
        "Außentemperatur",
        "°C",
        "STATUS_IHX_WERTE",
        "STAT_T_AUSSEN_WERT",
    ),
    val(
        "Evaporator temperature",
        "Verdampfertemperatur",
        "°C",
        "STATUS_ANALOGEINGAENGE",
        "STAT_TEMP_VERDAMFER_WERT",
    ),
    val(
        "Evaporator temperature",
        "Verdampfertemperatur",
        "°C",
        "STATUS_IHX_WERTE",
        "STAT_T_VERDAMPFER_WERT",
    ),
    val(
        "Heat exchanger temperature",
        "Wärmetauscher",
        "°C",
        "STATUS_REGLERGROESSEN",
        "STAT_WT_RE_WERT",
    ),
    val(
        "Refrigerant pressure",
        "Kältemitteldruck",
        "bar",
        "STATUS_IHX_WERTE",
        "STAT_DRUCK_KAELTEMITTEL_WERT",
    ),
];

pub static PRESETS: &[Preset] = &[
    Preset {
        module: "d_motor",
        title: "Engine",
        candidates: ENGINE,
    },
    Preset {
        module: "d_dsc",
        title: "Brakes and wheels",
        candidates: DSC,
    },
    Preset {
        module: "d_klima",
        title: "Climate",
        candidates: CLIMATE,
    },
];

pub fn preset_for(group: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.module == group)
}

/// Job as documented in the variant file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct CatJob {
    pub name: String,
    /// Number of documented arguments. Jobs with arguments are not polled blindly.
    pub args: usize,
    pub results: Vec<CatResult>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct CatResult {
    pub name: String,
    pub ty: String,
    pub comment: String,
}

/// What a module's resolved variant file offers.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Catalog {
    pub group: String,
    pub variant: String,
    pub jobs: Vec<CatJob>,
}

impl Catalog {
    pub fn from_sgbd(group: &str, variant: &str, sgbd: &Sgbd) -> Self {
        let jobs = sgbd
            .description
            .jobs
            .iter()
            .map(|j| CatJob {
                name: j.name.clone(),
                args: j.args.len(),
                results: j
                    .results
                    .iter()
                    .map(|r| CatResult {
                        name: r.name.clone(),
                        ty: r.ty.clone(),
                        comment: r.comments.first().cloned().unwrap_or_default(),
                    })
                    .collect(),
            })
            .collect();
        Self {
            group: group.into(),
            variant: variant.into(),
            jobs,
        }
    }

    fn job(&self, name: &str) -> Option<&CatJob> {
        self.jobs.iter().find(|j| j.name.eq_ignore_ascii_case(name))
    }

    /// Whether the job exists and, unless `loose`, documents the result.
    fn offers(&self, job: &str, result: &str, loose: bool) -> bool {
        self.job(job).is_some_and(|j| {
            loose
                || j.results
                    .iter()
                    .any(|r| r.name.eq_ignore_ascii_case(result))
        })
    }

    /// Every number of every `STATUS_*` job that needs no arguments.
    pub fn expert_items(&self) -> Vec<Item> {
        let mut out = Vec::new();
        for job in &self.jobs {
            if !job.name.to_ascii_uppercase().starts_with("STATUS_") || job.args > 0 {
                continue;
            }
            for r in &job.results {
                if !is_numeric_result(r) {
                    continue;
                }
                out.push(Item {
                    label_en: pretty(&r.name),
                    label_de: r.comment.clone(),
                    unit: String::new(),
                    job: job.name.clone(),
                    args: String::new(),
                    result: r.name.clone(),
                });
            }
        }
        out
    }
}

/// A documented result worth graphing: a number type, or a `_WERT` string
/// (some jobs send numbers as text).
fn is_numeric_result(r: &CatResult) -> bool {
    let name = r.name.to_ascii_uppercase();
    if name.starts_with('_') || name == "JOB_STATUS" || name.ends_with("_TEXT") {
        return false;
    }
    let ty = r.ty.to_ascii_lowercase();
    match ty.as_str() {
        "binary" => false,
        "string" | "" => name.ends_with("_WERT"),
        _ => true,
    }
}

/// `STAT_OEL_TEMP_WERT` -> `OEL TEMP`.
fn pretty(result: &str) -> String {
    let s = result.strip_prefix("STAT_").unwrap_or(result);
    let s = s.strip_suffix("_WERT").unwrap_or(s);
    s.replace('_', " ")
}

/// One value being watched: what to ask the car and how to show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label_en: String,
    pub label_de: String,
    /// Empty: the job reports the unit itself (`..._EINH` result).
    pub unit: String,
    pub job: String,
    pub args: String,
    pub result: String,
}

/// Identifies a result across events: job and result name, upper case.
pub type Key = (String, String);

pub fn key(job: &str, result: &str) -> Key {
    (job.to_ascii_uppercase(), result.to_ascii_uppercase())
}

impl Item {
    pub fn key(&self) -> Key {
        key(&self.job, &self.result)
    }

    fn from_value(v: &Value) -> Self {
        Self {
            label_en: v.label_en.into(),
            label_de: v.label_de.into(),
            unit: v.unit.into(),
            job: v.job.into(),
            args: v.args.into(),
            result: v.result.into(),
        }
    }
}

impl Preset {
    /// The values this variant can deliver, one per label, in label order.
    /// Jobs in `skip` (upper case) are not used, so a failing job can be replaced.
    pub fn resolve(&self, cat: &Catalog, skip: &HashSet<String>) -> Vec<Item> {
        let mut labels: Vec<&str> = Vec::new();
        for c in self.candidates {
            if !labels.contains(&c.label_en) {
                labels.push(c.label_en);
            }
        }
        labels
            .into_iter()
            .filter_map(|label| {
                self.candidates
                    .iter()
                    .filter(|c| c.label_en == label)
                    .find(|c| {
                        !skip.contains(&c.job.to_ascii_uppercase())
                            && cat.offers(c.job, c.result, c.dynamic)
                    })
                    .map(Item::from_value)
            })
            .collect()
    }
}

/// Distinct `(job, args)` to run, in order. One run feeds every value of that job.
pub fn group_jobs(items: &[Item]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for i in items {
        if !out
            .iter()
            .any(|(j, a)| j.eq_ignore_ascii_case(&i.job) && *a == i.args)
        {
            out.push((i.job.clone(), i.args.clone()));
        }
    }
    out
}

/// Number in a result: integers, floats, and numbers sent as text.
pub fn as_number(v: &ResultValue) -> Option<f64> {
    match v {
        ResultValue::Int(i) => Some(*i as f64),
        ResultValue::Float(f) => f.is_finite().then_some(*f),
        ResultValue::Str(s) => s
            .trim()
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite()),
        ResultValue::Bytes(_) => None,
    }
}

/// Unit text as ECU files write it, in the form people expect.
pub fn plain_unit(raw: &str) -> String {
    let raw = raw
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim();
    match raw.to_ascii_lowercase().as_str() {
        "grad celsius" | "grad c" | "deg c" | "°c" => "°C".into(),
        "1/min" | "u/min" | "rpm" => "rpm".into(),
        "volt" | "v" => "V".into(),
        "grad" | "deg" => "°".into(),
        "grad/s" | "grad/sec" => "°/s".into(),
        "m/s*s" => "m/s²".into(),
        _ => raw.into(),
    }
}

/// Last `HISTORY` samples of one value, with their time in seconds since the run began.
#[derive(Debug, Default)]
pub struct History(VecDeque<(f64, f64)>);

impl History {
    pub fn push(&mut self, t: f64, v: f64) {
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back((t, v));
    }

    pub fn latest(&self) -> Option<f64> {
        self.0.back().map(|&(_, v)| v)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Samples as chart points: x is seconds before `now`, so the newest is near 0.
    pub fn points(&self, now: f64) -> Vec<(f64, f64)> {
        self.0.iter().map(|&(t, v)| (t - now, v)).collect()
    }

    /// The newest `width` samples scaled to 0..=100 between their own min and
    /// max, for a sparkline. A flat line sits in the middle.
    pub fn bars(&self, width: usize) -> Vec<u64> {
        let skip = self.0.len().saturating_sub(width);
        let data: Vec<f64> = self.0.iter().skip(skip).map(|&(_, v)| v).collect();
        let min = data.iter().copied().fold(f64::INFINITY, f64::min);
        let max = data.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let span = max - min;
        data.iter()
            .map(|v| {
                if span < f64::EPSILON {
                    50
                } else {
                    ((v - min) / span * 100.0).round() as u64
                }
            })
            .collect()
    }
}

/// CSV field, quoted when it holds a comma, quote or newline.
fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.into()
    }
}

/// Header cells: `time_s`, then `label [unit]` per value. Labels that would
/// repeat get the job name added so every column is unambiguous.
pub fn csv_header(columns: &[(String, String, String)]) -> String {
    let name = |(label, unit, _): &(String, String, String)| {
        if unit.is_empty() {
            label.clone()
        } else {
            format!("{label} [{unit}]")
        }
    };
    let names: Vec<String> = columns.iter().map(name).collect();
    let mut cells = vec!["time_s".to_string()];
    for (n, (_, _, job)) in names.iter().zip(columns) {
        let repeated = names.iter().filter(|o| *o == n).count() > 1;
        let cell = if repeated {
            format!("{n} ({job})")
        } else {
            n.clone()
        };
        cells.push(csv_field(&cell));
    }
    cells.join(",")
}

/// One CSV row. Missing values are empty cells.
pub fn csv_row(time_s: f64, values: &[Option<f64>]) -> String {
    let mut cells = vec![format!("{time_s:.3}")];
    cells.extend(values.iter().map(|v| v.map_or(String::new(), csv_number)));
    cells.join(",")
}

fn csv_number(v: f64) -> String {
    let s = format!("{v:.4}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// `$XDG_STATE_HOME/bmwa` (else `~/.local/state/bmwa`).
pub fn state_dir() -> Option<PathBuf> {
    let set = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let base = set("XDG_STATE_HOME").or_else(|| set("HOME").map(|h| h.join(".local/state")))?;
    Some(base.join("bmwa"))
}

/// Writes one CSV row per polling round.
pub struct Recorder {
    pub path: PathBuf,
    start: Instant,
    keys: Vec<Key>,
    out: BufWriter<File>,
    pub rows: usize,
}

impl Recorder {
    /// Creates `live-<unix secs>.csv` in `dir` and writes the header.
    /// `columns` is `(label, unit, job)` per item.
    pub fn create(
        dir: &Path,
        items: &[Item],
        columns: &[(String, String, String)],
    ) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let path = dir.join(format!("live-{secs}.csv"));
        let mut out = BufWriter::new(File::create(&path)?);
        writeln!(out, "{}", csv_header(columns))?;
        out.flush()?;
        Ok(Self {
            path,
            start: Instant::now(),
            keys: items.iter().map(Item::key).collect(),
            out,
            rows: 0,
        })
    }

    /// Appends one row with the newest value of every column.
    pub fn write_row(&mut self, at: Instant, samples: &HashMap<Key, History>) {
        let values: Vec<Option<f64>> = self
            .keys
            .iter()
            .map(|k| samples.get(k).and_then(History::latest))
            .collect();
        let t = at.saturating_duration_since(self.start).as_secs_f64();
        // Flushed per row so an aborted run keeps what it recorded.
        if writeln!(self.out, "{}", csv_row(t, &values)).is_ok() && self.out.flush().is_ok() {
            self.rows += 1;
        }
    }
}

/// A finished recording.
#[derive(Debug, PartialEq)]
pub struct Recorded {
    pub path: PathBuf,
    pub rows: usize,
}

impl Recorded {
    pub fn message(&self) -> String {
        format!(
            "Recording saved: {} ({} rows)",
            self.path.display(),
            self.rows
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat(jobs: &[(&str, &[&str])]) -> Catalog {
        Catalog {
            group: "d_motor".into(),
            variant: "fake".into(),
            jobs: jobs
                .iter()
                .map(|(name, results)| CatJob {
                    name: (*name).into(),
                    args: 0,
                    results: results
                        .iter()
                        .map(|r| CatResult {
                            name: (*r).into(),
                            ty: "real".into(),
                            comment: String::new(),
                        })
                        .collect(),
                })
                .collect(),
        }
    }

    fn engine() -> &'static Preset {
        preset_for("d_motor").unwrap()
    }

    fn pair(items: &[Item]) -> Vec<(&str, &str)> {
        items
            .iter()
            .map(|i| (i.label_en.as_str(), i.job.as_str()))
            .collect()
    }

    #[test]
    fn combined_job_wins_over_single_value_jobs() {
        let c = cat(&[
            (
                "STATUS_MESSWERTE",
                &["STAT_NMOT_WERT", "STAT_TMOT_WERT", "STAT_UB_WERT"],
            ),
            ("STATUS_MOTORDREHZAHL", &["STAT_MOTORDREHZAHL_WERT"]),
            ("STATUS_UBATT", &["STAT_UBATT_WERT"]),
        ]);
        let items = engine().resolve(&c, &HashSet::new());
        assert_eq!(
            pair(&items),
            [
                ("Engine speed", "STATUS_MESSWERTE"),
                ("Coolant temperature", "STATUS_MESSWERTE"),
                ("Battery voltage", "STATUS_MESSWERTE"),
            ]
        );
        assert_eq!(group_jobs(&items), [("STATUS_MESSWERTE".into(), "".into())]);
    }

    #[test]
    fn falls_back_to_single_jobs_and_checks_result_names() {
        // STATUS_MESSWERTE exists but does not document STAT_NMOT_WERT.
        let c = cat(&[
            ("STATUS_MESSWERTE", &["STAT_TMOT_WERT"]),
            ("status_motordrehzahl", &["stat_motordrehzahl_wert"]),
            ("STATUS_LMM_MASSE", &["STAT_WRONG_WERT"]),
        ]);
        let items = engine().resolve(&c, &HashSet::new());
        assert_eq!(
            pair(&items),
            [
                ("Engine speed", "STATUS_MOTORDREHZAHL"),
                ("Coolant temperature", "STATUS_MESSWERTE"),
            ]
        );
    }

    #[test]
    fn dynamic_candidates_only_need_the_job() {
        let c = cat(&[(DIESEL_JOB, &["JOB_STATUS"])]);
        let items = engine().resolve(&c, &HashSet::new());
        let labels: Vec<&str> = items.iter().map(|i| i.label_en.as_str()).collect();
        assert!(labels.contains(&"Coolant temperature"));
        assert!(labels.contains(&"Battery voltage"));
        assert!(labels.contains(&"Rail pressure"));
        assert!(!labels.contains(&"Engine speed"));
        // Same job and args for all of them: one telegram.
        assert_eq!(
            group_jobs(&items),
            [(DIESEL_JOB.into(), DIESEL_BLOCK.into())]
        );
    }

    #[test]
    fn skipped_job_is_replaced_by_next_candidate() {
        let c = cat(&[
            ("STATUS_MESSWERTE", &["STAT_NMOT_WERT"]),
            ("STATUS_MOTORDREHZAHL", &["STAT_MOTORDREHZAHL_WERT"]),
        ]);
        let skip: HashSet<String> = ["STATUS_MESSWERTE".to_string()].into();
        let items = engine().resolve(&c, &skip);
        assert_eq!(pair(&items), [("Engine speed", "STATUS_MOTORDREHZAHL")]);
        assert_eq!(items[0].unit, "rpm");
    }

    #[test]
    fn no_matching_job_means_no_values() {
        let c = cat(&[("STATUS_NOTHING", &["STAT_X_WERT"])]);
        assert!(engine().resolve(&c, &HashSet::new()).is_empty());
    }

    #[test]
    fn expert_list_takes_numbers_of_argless_status_jobs() {
        let mut c = cat(&[
            (
                "STATUS_A",
                &["JOB_STATUS", "STAT_X_WERT", "STAT_X_EINH", "_TEL_ANTWORT"],
            ),
            ("IDENT", &["STAT_ID_WERT"]),
        ]);
        c.jobs[0].results[2].ty = "string".into();
        c.jobs[0].results[3].ty = "binary".into();
        c.jobs.push(CatJob {
            name: "STATUS_WITH_ARGS".into(),
            args: 1,
            results: c.jobs[0].results.clone(),
        });
        let items = c.expert_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].result, "STAT_X_WERT");
        assert_eq!(items[0].label_en, "X");
    }

    #[test]
    fn history_keeps_last_samples_only() {
        let mut h = History::default();
        for i in 0..(HISTORY + 30) {
            h.push(i as f64, i as f64);
        }
        assert_eq!(h.len(), HISTORY);
        assert_eq!(h.latest(), Some((HISTORY + 29) as f64));
        // Oldest kept sample is 30.
        let bars = h.bars(1000);
        assert_eq!(bars.len(), HISTORY);
        assert_eq!(bars[0], 0);
        assert_eq!(bars[HISTORY - 1], 100);
        assert_eq!(h.bars(10).len(), 10);
    }

    #[test]
    fn flat_history_sits_in_the_middle() {
        let mut h = History::default();
        h.push(0.0, 5.0);
        h.push(0.0, 5.0);
        assert_eq!(h.bars(10), [50, 50]);
        assert!(History::default().bars(10).is_empty());
    }

    #[test]
    fn numbers_come_from_ints_floats_and_text() {
        assert_eq!(as_number(&ResultValue::Int(3)), Some(3.0));
        assert_eq!(as_number(&ResultValue::Float(1.5)), Some(1.5));
        assert_eq!(as_number(&ResultValue::Str(" 25,8 ".into())), Some(25.8));
        assert_eq!(as_number(&ResultValue::Str("OKAY".into())), None);
        assert_eq!(as_number(&ResultValue::Float(f64::NAN)), None);
        assert_eq!(as_number(&ResultValue::Bytes(vec![1])), None);
    }

    fn col(label: &str, unit: &str, job: &str) -> (String, String, String) {
        (label.into(), unit.into(), job.into())
    }

    #[test]
    fn csv_header_and_rows() {
        let cols = [col("Engine speed", "rpm", "J1"), col("Flag", "", "J1")];
        assert_eq!(csv_header(&cols), "time_s,Engine speed [rpm],Flag");
        assert_eq!(csv_row(0.5, &[Some(750.0), None]), "0.500,750,");
        assert_eq!(
            csv_row(12.3456, &[Some(13.8412), Some(-0.5)]),
            "12.346,13.8412,-0.5"
        );
    }

    #[test]
    fn csv_quotes_commas_and_disambiguates_repeats() {
        let cols = [
            col("Temp, left", "°C", "J1"),
            col("Speed", "km/h", "J1"),
            col("Speed", "km/h", "J2"),
        ];
        assert_eq!(
            csv_header(&cols),
            "time_s,\"Temp, left [°C]\",Speed [km/h] (J1),Speed [km/h] (J2)"
        );
    }

    #[test]
    fn items_are_grouped_by_job_and_args() {
        let item = |job: &str, args: &str, result: &str| Item {
            label_en: result.into(),
            label_de: String::new(),
            unit: String::new(),
            job: job.into(),
            args: args.into(),
            result: result.into(),
        };
        let items = [
            item("A", "", "X"),
            item("B", "", "Y"),
            item("a", "", "Z"),
            item("A", "1", "W"),
        ];
        assert_eq!(
            group_jobs(&items),
            [
                ("A".into(), "".into()),
                ("B".into(), "".into()),
                ("A".into(), "1".into())
            ]
        );
    }

    #[test]
    fn samples_carry_time_since_run_start() {
        let mut h = History::default();
        h.push(1.0, 10.0);
        h.push(3.5, 20.0);
        assert_eq!(h.points(3.5), [(-2.5, 10.0), (0.0, 20.0)]);
    }

    #[test]
    fn plain_units() {
        assert_eq!(plain_unit("Grad Celsius"), "°C");
        assert_eq!(plain_unit("[Grad/sec]"), "°/s");
        assert_eq!(plain_unit("1/min"), "rpm");
        assert_eq!(plain_unit("kg/h"), "kg/h");
    }
}
