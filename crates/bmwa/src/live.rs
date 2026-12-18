//! Live data, UI side: the model of the polled samples, dial and gauge scales,
//! and the number formatting. What to read and how it is recorded is in
//! `diag::live`; the polling runs in the `diag` worker.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Instant;

use best::ResultValue;
use diag::live::{
    Catalog, History, Item, Key, Recorded, Recorder, as_number, group_jobs, key, plain_unit,
    preset_for,
};
use diag::modules::{self, Module};
use diag::{Command, Event, Found};

/// Round times kept for the update rate.
const RATE_WINDOW: usize = 8;

/// Number for the big card text: fewer decimals for bigger numbers.
pub fn format_value(v: f64) -> String {
    let decimals = match v.abs() {
        _ if v.fract() == 0.0 => 0,
        a if a >= 1000.0 => 0,
        a if a >= 10.0 => 1,
        _ => 2,
    };
    format!("{v:.decimals$}")
}

/// How a value stands against its sane range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    Ok,
    Warn,
    Bad,
}

/// Sane range of a value, for a bar gauge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    pub min: f64,
    pub max: f64,
    pub warn_low: Option<f64>,
    pub warn_high: Option<f64>,
}

impl Range {
    /// Bad outside the scale, warn beyond the warning limits, else ok.
    pub fn zone(&self, v: f64) -> Zone {
        if v < self.min || v > self.max {
            Zone::Bad
        } else if self.warn_low.is_some_and(|w| v < w) || self.warn_high.is_some_and(|w| v > w) {
            Zone::Warn
        } else {
            Zone::Ok
        }
    }

    /// Position on the scale, 0..=1.
    pub fn fraction(&self, v: f64) -> f64 {
        fraction(v, self.min, self.max)
    }
}

/// Bar gauge range for a value, by its label.
pub fn range_for(label_en: &str) -> Option<Range> {
    match label_en {
        "Coolant temperature" | "Oil temperature" => Some(Range {
            min: -20.0,
            max: 140.0,
            warn_low: None,
            warn_high: Some(115.0),
        }),
        "Battery voltage" => Some(Range {
            min: 10.0,
            max: 16.0,
            warn_low: Some(11.8),
            warn_high: Some(15.0),
        }),
        _ => None,
    }
}

/// Round dial: scale, colour zones and tick spacing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dial {
    pub min: f64,
    pub max: f64,
    pub yellow_from: f64,
    pub red_from: f64,
    /// Tick spacing. Every tick gets a label unless `label_every` says otherwise.
    pub major: f64,
    /// Label every n-th tick.
    pub label_every: usize,
    /// Label text is the tick value divided by this.
    pub label_div: f64,
}

impl Dial {
    pub fn zone(&self, v: f64) -> Zone {
        if v >= self.red_from {
            Zone::Bad
        } else if v >= self.yellow_from {
            Zone::Warn
        } else {
            Zone::Ok
        }
    }
}

/// Dial for a value, by its label.
pub fn dial_for(label_en: &str) -> Option<Dial> {
    match label_en {
        "Engine speed" => Some(Dial {
            min: 0.0,
            max: 7000.0,
            yellow_from: 5500.0,
            red_from: 6500.0,
            major: 1000.0,
            label_every: 1,
            label_div: 1000.0,
        }),
        "Vehicle speed" => Some(Dial {
            min: 0.0,
            max: 260.0,
            yellow_from: 180.0,
            red_from: 220.0,
            major: 20.0,
            label_every: 2,
            label_div: 1.0,
        }),
        _ => None,
    }
}

/// The dial arc starts at 210 degrees (lower left) and runs clockwise through
/// the top to -30 degrees (lower right), in maths orientation.
pub const ARC_START: f64 = 210.0;
pub const ARC_SWEEP: f64 = 240.0;

fn fraction(v: f64, min: f64, max: f64) -> f64 {
    if max <= min {
        0.0
    } else {
        ((v - min) / (max - min)).clamp(0.0, 1.0)
    }
}

/// Needle angle in degrees for a value, clamped to the arc.
pub fn needle_angle(v: f64, min: f64, max: f64) -> f64 {
    ARC_START - ARC_SWEEP * fraction(v, min, max)
}

/// Modules offered in the picker: the ones that answered the scan, else all.
pub fn picker(found: &[Found]) -> Vec<&'static Module> {
    let list: Vec<&Module> = found.iter().filter_map(|f| modules::find(&f.id)).collect();
    if list.is_empty() {
        modules::MODULES.iter().collect()
    } else {
        list
    }
}

/// UI-side model of the Live data tab.
#[derive(Default)]
pub struct LiveState {
    /// Variant descriptions by group, or the reason there is none.
    pub catalogs: HashMap<String, Result<Catalog, String>>,
    /// Groups whose catalog is asked for or loaded.
    pub requested: HashSet<String>,
    /// Expert list per group.
    pub all_items: HashMap<String, Vec<Item>>,
    /// Watched values per group: the preset's, plus what the user added.
    pub watch: HashMap<String, Vec<Item>>,
    /// Upper case jobs that stopped answering, per group.
    failed: HashMap<String, HashSet<String>>,
    /// Run counter. Events of older runs are stale and ignored.
    pub run: u64,
    pub running: bool,
    /// Module of the current or last run.
    pub group: Option<String>,
    pub samples: HashMap<Key, History>,
    /// Units reported by `..._EINH` results.
    units: HashMap<Key, String>,
    /// Last error per job (upper case), cleared by its next good answer.
    pub errors: HashMap<String, String>,
    rounds: VecDeque<Instant>,
    pub recorder: Option<Recorder>,
    pub expert: bool,
    /// Expert list cursor.
    pub list: ratatui::widgets::ListState,
    /// Value shown in the chart, as index into the watched values.
    pub chart: usize,
    /// Chart overlays up to three values instead of one.
    pub overlay: bool,
    /// Start of the current run, the zero of the chart's time axis.
    t0: Option<Instant>,
    /// Time of the newest sample in seconds since `t0`.
    pub last_t: f64,
    /// Module chosen in the picker.
    pub selected: Option<String>,
    pub notice: Option<String>,
    /// A job was dropped: the app has to start the run again with the new set.
    pub restart: bool,
}

impl LiveState {
    pub fn catalog(&self, group: &str) -> Option<&Catalog> {
        self.catalogs.get(group).and_then(|c| c.as_ref().ok())
    }

    pub fn items(&self, group: &str) -> &[Item] {
        self.watch.get(group).map_or(&[], Vec::as_slice)
    }

    pub fn needs_catalog(&self, group: &str) -> bool {
        !self.requested.contains(group)
    }

    /// Unit to show: the preset's, else what the job reported.
    pub fn unit(&self, item: &Item) -> String {
        if !item.unit.is_empty() {
            return item.unit.clone();
        }
        let upper = item.result.to_ascii_uppercase();
        let einh = match upper.strip_suffix("_WERT") {
            Some(base) => format!("{base}_EINH"),
            None => return String::new(),
        };
        self.units
            .get(&(item.job.to_ascii_uppercase(), einh))
            .map(|u| plain_unit(u))
            .unwrap_or_default()
    }

    pub fn latest(&self, item: &Item) -> Option<f64> {
        self.samples.get(&item.key()).and_then(History::latest)
    }

    /// Values the chart draws: the selected one, plus the next two when overlaying.
    pub fn chart_items(&self, group: &str) -> Vec<&Item> {
        let items = self.items(group);
        if items.is_empty() {
            return Vec::new();
        }
        let first = self.chart.min(items.len() - 1);
        let n = if self.overlay { items.len().min(3) } else { 1 };
        (0..n).map(|k| &items[(first + k) % items.len()]).collect()
    }

    /// Rounds per second over the last few rounds.
    pub fn rate(&self) -> Option<f64> {
        let (first, last) = (self.rounds.front()?, self.rounds.back()?);
        let secs = last.duration_since(*first).as_secs_f64();
        (self.rounds.len() >= 2 && secs > 0.0).then(|| (self.rounds.len() - 1) as f64 / secs)
    }

    /// Adds the item to the watched values of `group`, or removes it.
    pub fn toggle(&mut self, group: &str, item: &Item) {
        let list = self.watch.entry(group.into()).or_default();
        match list.iter().position(|i| i.key() == item.key()) {
            Some(pos) => {
                list.remove(pos);
            }
            None => list.push(item.clone()),
        }
    }

    pub fn is_watched(&self, group: &str, item: &Item) -> bool {
        self.items(group).iter().any(|i| i.key() == item.key())
    }

    /// Run command for the watched values of `group`, or why there is none.
    pub fn start(&mut self, group: &str) -> Result<Command, String> {
        let items = self.items(group);
        if items.is_empty() {
            return Err("Nothing selected. Press A and pick values with Space.".into());
        }
        let jobs = group_jobs(items);
        self.run += 1;
        self.running = true;
        self.group = Some(group.into());
        self.samples.clear();
        self.errors.clear();
        self.rounds.clear();
        self.t0 = Some(Instant::now());
        self.last_t = 0.0;
        self.notice = None;
        Ok(Command::Live {
            run: self.run,
            group: group.into(),
            jobs,
        })
    }

    /// Ends the run and a recording with it. Returns the file a recording went to.
    pub fn stop(&mut self) -> Option<Recorded> {
        self.running = false;
        self.rounds.clear();
        self.stop_recording()
    }

    pub fn stop_recording(&mut self) -> Option<Recorded> {
        self.recorder.take().map(|r| Recorded {
            path: r.path,
            rows: r.rows,
        })
    }

    /// Starts a CSV recording of the watched values of `group` into `dir`.
    pub fn start_recording(&mut self, dir: &Path, group: &str) -> io::Result<PathBuf> {
        let items = self.items(group).to_vec();
        let columns: Vec<(String, String, String)> = items
            .iter()
            .map(|i| (i.label_en.clone(), self.unit(i), i.job.clone()))
            .collect();
        let rec = Recorder::create(dir, &items, &columns)?;
        let path = rec.path.clone();
        self.recorder = Some(rec);
        Ok(path)
    }

    pub fn apply(&mut self, ev: Event) {
        match ev {
            Event::Catalog { group, catalog } => {
                if let Ok(c) = &catalog {
                    self.all_items.insert(group.clone(), c.expert_items());
                    if let Some(p) = preset_for(&group) {
                        let skip = self.failed.get(&group).cloned().unwrap_or_default();
                        self.watch
                            .entry(group.clone())
                            .or_insert_with(|| p.resolve(c, &skip));
                    } else {
                        self.watch.entry(group.clone()).or_default();
                    }
                }
                self.catalogs.insert(group, catalog);
            }
            Event::LiveValues {
                run,
                values,
                at,
                round_end,
            } => {
                if run != self.run {
                    return;
                }
                let t = self
                    .t0
                    .map_or(0.0, |t0| at.saturating_duration_since(t0).as_secs_f64());
                self.last_t = self.last_t.max(t);
                for (job, result, value) in values {
                    let k = key(&job, &result);
                    self.errors.remove(&k.0);
                    if let ResultValue::Str(s) = &value
                        && k.1.ends_with("_EINH")
                    {
                        self.units.insert(k, s.clone());
                    } else if let Some(x) = as_number(&value) {
                        self.samples.entry(k).or_default().push(t, x);
                    }
                }
                if round_end {
                    if self.rounds.len() == RATE_WINDOW {
                        self.rounds.pop_front();
                    }
                    self.rounds.push_back(at);
                    if let Some(rec) = &mut self.recorder {
                        rec.write_row(at, &self.samples);
                    }
                }
            }
            Event::LiveError {
                run,
                job,
                message,
                skipped,
            } => {
                if run != self.run {
                    return;
                }
                self.errors.insert(job.to_ascii_uppercase(), message);
                if skipped {
                    self.drop_job(&job);
                }
            }
            Event::LiveStopped { run, reason } => {
                if run != self.run {
                    return;
                }
                let saved = self.stop();
                self.notice = reason.or(saved.map(|r| r.message())).or(self.notice.take());
            }
            _ => {}
        }
    }

    /// A job gave up: use another candidate for its values, where the preset has one.
    fn drop_job(&mut self, job: &str) {
        let Some(group) = self.group.clone() else {
            return;
        };
        let upper = job.to_ascii_uppercase();
        self.failed
            .entry(group.clone())
            .or_default()
            .insert(upper.clone());
        let replacement = match (preset_for(&group), self.catalog(&group)) {
            (Some(p), Some(c)) => p.resolve(c, &self.failed[&group]),
            _ => Vec::new(),
        };
        let list = self.watch.entry(group).or_default();
        list.retain(|i| i.job.to_ascii_uppercase() != upper);
        for item in replacement {
            if !list.iter().any(|i| i.label_en == item.label_en) {
                list.push(item);
            }
        }
        self.restart = true;
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::time::Duration;

    use diag::live::{CatJob, CatResult};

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

    fn pair(items: &[Item]) -> Vec<(&str, &str)> {
        items
            .iter()
            .map(|i| (i.label_en.as_str(), i.job.as_str()))
            .collect()
    }

    fn state_with_engine() -> LiveState {
        let mut s = LiveState::default();
        let c = cat(&[
            ("STATUS_MESSWERTE", &["STAT_NMOT_WERT", "STAT_UB_WERT"]),
            ("STATUS_MOTORDREHZAHL", &["STAT_MOTORDREHZAHL_WERT"]),
        ]);
        s.apply(Event::Catalog {
            group: "d_motor".into(),
            catalog: Ok(c),
        });
        s
    }

    fn values(run: u64, round_end: bool, v: &[(&str, &str, ResultValue)]) -> Event {
        Event::LiveValues {
            run,
            values: v
                .iter()
                .map(|(j, r, x)| ((*j).into(), (*r).into(), x.clone()))
                .collect(),
            at: Instant::now(),
            round_end,
        }
    }

    #[test]
    fn catalog_event_fills_watch_list_once() {
        let mut s = state_with_engine();
        assert_eq!(s.items("d_motor").len(), 2);
        s.toggle("d_motor", &s.items("d_motor")[0].clone());
        assert_eq!(s.items("d_motor").len(), 1);
        // A second catalog does not undo the user's choice.
        let again = s.catalogs["d_motor"].clone();
        s.apply(Event::Catalog {
            group: "d_motor".into(),
            catalog: again,
        });
        assert_eq!(s.items("d_motor").len(), 1);
        assert!(s.all_items.contains_key("d_motor"));
    }

    #[test]
    fn run_collects_samples_and_ignores_stale_runs() {
        let mut s = state_with_engine();
        let Ok(Command::Live { run, jobs, .. }) = s.start("d_motor") else {
            panic!("no run");
        };
        assert_eq!(jobs, [("STATUS_MESSWERTE".to_string(), String::new())]);
        assert!(s.running);

        s.apply(values(
            run,
            false,
            &[
                (
                    "STATUS_MESSWERTE",
                    "STAT_NMOT_WERT",
                    ResultValue::Float(750.0),
                ),
                (
                    "STATUS_MESSWERTE",
                    "STAT_NMOT_EINH",
                    ResultValue::Str("1/min".into()),
                ),
                (
                    "STATUS_MESSWERTE",
                    "JOB_STATUS",
                    ResultValue::Str("OKAY".into()),
                ),
            ],
        ));
        s.apply(values(
            run - 1,
            true,
            &[(
                "STATUS_MESSWERTE",
                "STAT_NMOT_WERT",
                ResultValue::Float(9999.0),
            )],
        ));
        let rpm = s.items("d_motor")[0].clone();
        assert_eq!(s.latest(&rpm), Some(750.0));
        assert_eq!(s.rate(), None);

        s.apply(values(run, true, &[]));
        std::thread::sleep(Duration::from_millis(5));
        s.apply(values(run, true, &[]));
        assert!(s.rate().is_some_and(|r| r > 0.0));

        // Stale stop does not end the current run.
        s.apply(Event::LiveStopped {
            run: run - 1,
            reason: None,
        });
        assert!(s.running);
        s.apply(Event::LiveStopped {
            run,
            reason: Some("gone".into()),
        });
        assert!(!s.running);
        assert_eq!(s.notice.as_deref(), Some("gone"));
    }

    #[test]
    fn reported_unit_is_used_when_preset_has_none() {
        let mut s = LiveState {
            run: 1,
            ..Default::default()
        };
        let item = Item {
            label_en: "X".into(),
            label_de: String::new(),
            unit: String::new(),
            job: "STATUS_A".into(),
            args: String::new(),
            result: "STAT_X_WERT".into(),
        };
        assert_eq!(s.unit(&item), "");
        s.apply(values(
            1,
            false,
            &[(
                "STATUS_A",
                "STAT_X_EINH",
                ResultValue::Str("Grad Celsius".into()),
            )],
        ));
        assert_eq!(s.unit(&item), "°C");
    }

    #[test]
    fn skipped_job_switches_to_another_source_and_restarts() {
        let mut s = state_with_engine();
        let Ok(Command::Live { run, .. }) = s.start("d_motor") else {
            panic!("no run");
        };
        s.apply(Event::LiveError {
            run,
            job: "STATUS_MESSWERTE".into(),
            message: "no answer".into(),
            skipped: true,
        });
        assert!(s.restart);
        assert_eq!(
            s.errors.get("STATUS_MESSWERTE").map(String::as_str),
            Some("no answer")
        );
        // The rpm value moves to the single-value job, battery has no other source.
        assert_eq!(
            pair(s.items("d_motor")),
            [("Engine speed", "STATUS_MOTORDREHZAHL")]
        );
    }

    #[test]
    fn needle_angle_runs_along_the_arc_and_is_clamped() {
        assert_eq!(needle_angle(0.0, 0.0, 7000.0), 210.0);
        assert_eq!(needle_angle(3500.0, 0.0, 7000.0), 90.0);
        assert_eq!(needle_angle(7000.0, 0.0, 7000.0), -30.0);
        assert_eq!(needle_angle(-50.0, 0.0, 7000.0), 210.0);
        assert_eq!(needle_angle(9000.0, 0.0, 7000.0), -30.0);
        assert_eq!(needle_angle(130.0, 0.0, 260.0), 90.0);
        // A broken scale does not move the needle.
        assert_eq!(needle_angle(5.0, 10.0, 10.0), 210.0);
        assert_eq!(needle_angle(5.0, 10.0, 0.0), 210.0);
    }

    #[test]
    fn dial_zones_follow_the_limits() {
        let rpm = dial_for("Engine speed").unwrap();
        assert_eq!(rpm.zone(800.0), Zone::Ok);
        assert_eq!(rpm.zone(5499.0), Zone::Ok);
        assert_eq!(rpm.zone(5500.0), Zone::Warn);
        assert_eq!(rpm.zone(6499.0), Zone::Warn);
        assert_eq!(rpm.zone(6500.0), Zone::Bad);
        assert_eq!(rpm.zone(7000.0), Zone::Bad);
        let kmh = dial_for("Vehicle speed").unwrap();
        assert_eq!((kmh.min, kmh.max), (0.0, 260.0));
        assert_eq!(kmh.zone(120.0), Zone::Ok);
        assert!(dial_for("Air mass").is_none());
    }

    #[test]
    fn gauge_ranges_warn_and_clamp() {
        let coolant = range_for("Coolant temperature").unwrap();
        assert_eq!(coolant.zone(90.0), Zone::Ok);
        assert_eq!(coolant.zone(115.0), Zone::Ok);
        assert_eq!(coolant.zone(116.0), Zone::Warn);
        assert_eq!(coolant.zone(150.0), Zone::Bad);
        assert_eq!(coolant.fraction(60.0), 0.5);
        assert_eq!(coolant.fraction(500.0), 1.0);
        assert_eq!(coolant.fraction(-99.0), 0.0);
        let battery = range_for("Battery voltage").unwrap();
        assert_eq!(battery.zone(14.2), Zone::Ok);
        assert_eq!(battery.zone(11.5), Zone::Warn);
        assert_eq!(battery.zone(15.5), Zone::Warn);
        assert_eq!(battery.zone(9.0), Zone::Bad);
        assert!(range_for("Vehicle speed").is_none());
    }

    #[test]
    fn chart_shows_selected_value_or_three_overlaid() {
        let mut s = state_with_engine();
        // Only two values in this fake: overlay cannot exceed that.
        assert_eq!(s.chart_items("d_motor").len(), 1);
        s.overlay = true;
        assert_eq!(s.chart_items("d_motor").len(), 2);
        s.chart = 1;
        let labels: Vec<&str> = s
            .chart_items("d_motor")
            .iter()
            .map(|i| i.label_en.as_str())
            .collect();
        assert_eq!(labels, ["Battery voltage", "Engine speed"]);
        // A selection past the end falls back to the last value.
        s.chart = 40;
        s.overlay = false;
        assert_eq!(s.chart_items("d_motor")[0].label_en, "Battery voltage");
        assert!(s.chart_items("d_cas").is_empty());
    }

    #[test]
    fn start_without_values_explains_itself() {
        let mut s = LiveState::default();
        assert!(s.start("d_cas").is_err());
        assert!(!s.running);
    }

    #[test]
    fn recording_writes_header_and_one_row_per_round() {
        let dir = std::env::temp_dir().join(format!("bmwa-live-{}", std::process::id()));
        let mut s = state_with_engine();
        let Ok(Command::Live { run, .. }) = s.start("d_motor") else {
            panic!("no run");
        };
        let path = s.start_recording(&dir, "d_motor").unwrap();
        s.apply(values(
            run,
            false,
            &[(
                "STATUS_MESSWERTE",
                "STAT_NMOT_WERT",
                ResultValue::Float(750.0),
            )],
        ));
        s.apply(values(run, true, &[]));
        s.apply(values(
            run,
            true,
            &[("STATUS_MESSWERTE", "STAT_UB_WERT", ResultValue::Float(13.8))],
        ));
        assert_eq!(
            s.stop(),
            Some(Recorded {
                path: path.clone(),
                rows: 2
            })
        );
        assert!(s.recorder.is_none());

        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "time_s,Engine speed [rpm],Battery voltage [V]");
        assert_eq!(lines.len(), 3);
        assert!(lines[1].ends_with(",750,"));
        assert!(lines[2].ends_with(",750,13.8"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn value_text() {
        assert_eq!(format_value(745.0), "745");
        assert_eq!(format_value(745.26), "745.3");
        assert_eq!(format_value(1520.4), "1520");
        assert_eq!(format_value(13.84), "13.8");
        assert_eq!(format_value(-0.0271), "-0.03");
    }
}
