use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::{ListState, TableState};
use sgbd::Sgbd;

use crate::cable::{self, Port};
use crate::index::{EcuFile, Update};
use crate::live::{self, LiveState};
use crate::telemetry_feed::{Feed, LiveCtx};
use diag::live::Item;
use diag::modules::Module;
use diag::{Command, FaultMemory, Found, ScanState, Worker};

const CABLE_RESCAN: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Ecus,
    Faults,
    Live,
    Adapter,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Ecus, Tab::Faults, Tab::Live, Tab::Adapter];

    pub fn title(self) -> &'static str {
        match self {
            Tab::Ecus => "ECU files",
            Tab::Faults => "Fault memory",
            Tab::Live => "Live data",
            Tab::Adapter => "Adapter",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Files,
    Items,
    Detail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Items {
    Jobs,
    Tables,
}

pub struct Loaded {
    pub name: String,
    pub sgbd: Result<Sgbd, String>,
}

pub struct App {
    pub ecu_dir: PathBuf,
    pub files: Vec<EcuFile>,
    pub visible: Vec<usize>,
    pub indexed: usize,
    index_rx: Receiver<Update>,

    pub tab: Tab,
    pub focus: Focus,
    pub items: Items,
    pub filter: String,
    pub editing_filter: bool,

    pub file_state: ListState,
    pub item_state: ListState,
    pub table_state: TableState,
    pub detail_scroll: u16,
    pub loaded: Option<Loaded>,

    pub ports: Vec<Port>,
    last_scan: Instant,
    /// Tab follows the cable (switches to Fault memory) until the user picks a tab.
    tab_auto: bool,
    had_ftdi: bool,
    /// Started with `--demo`: a simulated car and a made-up cable.
    pub demo: bool,

    pub worker: Worker,
    /// Started with `--read-only`: clearing faults is disabled.
    pub read_only: bool,
    pub memory: FaultMemory,
    pub fault_list: ListState,
    /// First fault card shown for the selected module. Reset when the module changes.
    pub fault_scroll: usize,
    pub confirm_clear: bool,
    pub live: LiveState,
    /// MCAP recording and Foxglove live view.
    pub feed: Feed,
    pub quit: bool,
}

impl App {
    pub fn new(
        ecu_dir: PathBuf,
        files: Vec<EcuFile>,
        index_rx: Receiver<Update>,
        worker: Worker,
        read_only: bool,
        demo: bool,
        feed: Feed,
    ) -> Self {
        // The demo shows a made-up cable and never looks at the real USB devices.
        let ports = if demo {
            cable::demo_ports()
        } else {
            cable::scan()
        };
        let had_ftdi = ports.iter().any(Port::is_ftdi);
        let mut app = Self {
            ecu_dir,
            visible: (0..files.len()).collect(),
            files,
            indexed: 0,
            index_rx,
            tab: Tab::Ecus,
            focus: Focus::Files,
            items: Items::Jobs,
            filter: String::new(),
            editing_filter: false,
            file_state: ListState::default(),
            item_state: ListState::default(),
            table_state: TableState::default(),
            detail_scroll: 0,
            loaded: None,
            ports,
            last_scan: Instant::now(),
            tab_auto: true,
            had_ftdi,
            demo,
            worker,
            read_only,
            memory: FaultMemory::default(),
            fault_list: ListState::default(),
            fault_scroll: 0,
            confirm_clear: false,
            live: LiveState::default(),
            feed,
            quit: false,
        };
        if !app.visible.is_empty() {
            app.file_state.select(Some(0));
            app.load_selected();
        }
        app
    }

    /// Background work between frames: index updates, cable rescans, worker events.
    pub fn tick(&mut self) {
        let mut changed = false;
        while let Ok(u) = self.index_rx.try_recv() {
            let f = &mut self.files[u.index];
            f.haystack = format!("{} {}", f.name, u.comment).to_lowercase();
            f.kind = u.kind;
            f.comment = u.comment;
            self.indexed += 1;
            changed = true;
        }
        if changed && !self.filter.is_empty() {
            self.refilter();
        }
        if !self.demo && self.last_scan.elapsed() >= CABLE_RESCAN {
            self.ports = cable::scan();
            self.last_scan = Instant::now();
        }
        let ftdi = self.ports.iter().any(Port::is_ftdi);
        if ftdi && !self.had_ftdi && self.tab_auto {
            self.set_tab(Tab::Faults);
        }
        self.had_ftdi = ftdi;

        while let Some(ev) = self.worker.try_recv() {
            self.feed_telemetry(&ev);
            if ev.is_live() {
                self.live.apply(ev);
            } else {
                self.memory.apply(ev);
            }
        }
        if let Some(notice) = self.feed.take_notice() {
            self.memory.notice = Some(notice.clone());
            self.live.notice = Some(notice);
        }
        self.fix_module_selection();
        self.ensure_faults();
        if self.live.restart {
            self.live.restart = false;
            if self.live.running {
                self.start_live();
            }
        }
        self.ensure_catalog();
    }

    /// Passes a worker event to the recording and the live view.
    fn feed_telemetry(&mut self, ev: &diag::Event) {
        if !self.feed.active() {
            return;
        }
        let live = &self.live;
        let unit = |item: &Item| live.unit(item);
        let ctx = live.group.as_deref().map(|group| LiveCtx {
            group,
            run: live.run,
            items: live.items(group),
            unit: &unit,
        });
        self.feed.event(ev, ctx.as_ref());
    }

    /// Switches tab. Leaving Live data ends polling and recording.
    fn set_tab(&mut self, tab: Tab) {
        if self.tab == Tab::Live && tab != Tab::Live {
            self.stop_live();
        }
        self.tab = tab;
    }

    /// Modules the Live data picker offers.
    pub fn live_modules(&self) -> Vec<&'static Module> {
        live::picker(&self.memory.found)
    }

    /// Keeps the picker on a module that exists and asks the worker for its
    /// variant description once.
    fn ensure_catalog(&mut self) {
        if self.tab != Tab::Live {
            return;
        }
        let list = self.live_modules();
        let valid = self
            .live
            .selected
            .as_deref()
            .is_some_and(|s| list.iter().any(|m| m.id == s));
        if !valid {
            self.stop_live();
            self.live.selected = list.first().map(|m| m.id.to_string());
            self.reset_live_view();
        }
        let Some(group) = self.live.selected.clone() else {
            return;
        };
        if self.live.needs_catalog(&group) {
            self.live.requested.insert(group.clone());
            self.send(Command::Catalog(group));
        }
    }

    fn reset_live_view(&mut self) {
        self.live.chart = 0;
        self.live.list.select(Some(0));
    }

    pub fn selected_file(&self) -> Option<&EcuFile> {
        self.file_state
            .selected()
            .and_then(|i| self.visible.get(i))
            .map(|&i| &self.files[i])
    }

    pub fn selected_module(&self) -> Option<&Found> {
        self.fault_list
            .selected()
            .and_then(|i| self.memory.found.get(i))
    }

    pub fn sgbd(&self) -> Option<&Sgbd> {
        self.loaded.as_ref().and_then(|l| l.sgbd.as_ref().ok())
    }

    pub fn item_count(&self) -> usize {
        self.sgbd().map_or(0, |s| match self.items {
            Items::Jobs => s.jobs.len(),
            Items::Tables => s.tables.len(),
        })
    }

    fn refilter(&mut self) {
        let keep = self.selected_file().map(|f| f.name.clone());
        let needle = self.filter.to_lowercase();
        self.visible = (0..self.files.len())
            .filter(|&i| {
                needle
                    .split_whitespace()
                    .all(|w| self.files[i].haystack.contains(w))
            })
            .collect();
        let pos = keep.and_then(|n| self.visible.iter().position(|&i| self.files[i].name == n));
        self.file_state
            .select(pos.or((!self.visible.is_empty()).then_some(0)));
        let now = self.selected_file().map(|f| f.name.as_str());
        if now != self.loaded.as_ref().map(|l| l.name.as_str()) {
            self.load_selected();
        }
    }

    fn load_selected(&mut self) {
        self.loaded = self.selected_file().map(|f| Loaded {
            name: f.name.clone(),
            sgbd: Sgbd::open(&f.path).map_err(|e| e.to_string()),
        });
        self.reset_items();
    }

    fn reset_items(&mut self) {
        self.item_state.select((self.item_count() > 0).then_some(0));
        self.reset_detail();
    }

    fn reset_detail(&mut self) {
        self.detail_scroll = 0;
        self.table_state = TableState::default().with_selected(Some(0));
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if self.editing_filter {
            match key.code {
                KeyCode::Esc => {
                    self.editing_filter = false;
                    self.filter.clear();
                    self.refilter();
                }
                KeyCode::Enter => self.editing_filter = false,
                KeyCode::Backspace => {
                    self.filter.pop();
                    self.refilter();
                }
                KeyCode::Char(c) => {
                    self.filter.push(c);
                    self.refilter();
                }
                _ => self.on_move(key.code),
            }
            return;
        }
        if self.tab == Tab::Faults && self.confirm_clear {
            self.on_confirm_key(key.code);
            return;
        }
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => self.quit = true,
            KeyCode::Char(c @ '1'..='4') => {
                self.set_tab(Tab::ALL[c as usize - '1' as usize]);
                self.tab_auto = false;
            }
            _ if self.tab == Tab::Faults => self.on_faults_key(key.code),
            _ if self.tab == Tab::Live => self.on_live_key(key.code),
            _ if self.tab != Tab::Ecus => {}
            KeyCode::Char('/') => {
                self.editing_filter = true;
                self.focus = Focus::Files;
            }
            KeyCode::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refilter();
            }
            KeyCode::Char('t') => {
                self.items = match self.items {
                    Items::Jobs => Items::Tables,
                    Items::Tables => Items::Jobs,
                };
                self.reset_items();
            }
            KeyCode::Tab | KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                self.focus = match self.focus {
                    Focus::Files => Focus::Items,
                    _ => Focus::Detail,
                }
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.focus = match self.focus {
                    Focus::Detail => Focus::Items,
                    _ => Focus::Files,
                }
            }
            code => self.on_move(code),
        }
    }

    fn on_faults_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('s' | 'S') => self.start_scan(),
            KeyCode::Char('c' | 'C') if self.read_only => {
                self.memory.notice =
                    Some("Read-only mode (--read-only): clearing faults is disabled.".into());
            }
            KeyCode::Char('c' | 'C') => self.confirm_clear = self.selected_module().is_some(),
            KeyCode::Char('x' | 'X') if self.memory.gate_closed.is_some() => {
                self.send(Command::ResetGate)
            }
            KeyCode::Up => self.move_module(-1),
            KeyCode::Down => self.move_module(1),
            KeyCode::PageDown | KeyCode::Char('j') => self.scroll_faults(1),
            KeyCode::PageUp | KeyCode::Char('k') => self.scroll_faults(-1),
            _ => {}
        }
    }

    fn on_live_key(&mut self, code: KeyCode) {
        let expert = self.live.expert;
        match code {
            KeyCode::Enter => self.toggle_live(),
            KeyCode::Char('a' | 'A') => {
                self.live.expert = !expert;
                self.reset_live_view();
            }
            KeyCode::Char('r' | 'R') => self.toggle_recording(),
            KeyCode::Char('m' | 'M') => self.live.notice = Some(self.feed.toggle_mcap()),
            KeyCode::Char(' ') if expert => self.toggle_watched(),
            KeyCode::Left => self.move_live_module(-1),
            KeyCode::Right => self.move_live_module(1),
            KeyCode::Up => self.scroll_live(-1),
            KeyCode::Down => self.scroll_live(1),
            KeyCode::Char('j') => self.scroll_live(1),
            KeyCode::Char('k') => self.scroll_live(-1),
            KeyCode::PageDown => self.scroll_live(if expert { 10 } else { 3 }),
            KeyCode::PageUp => self.scroll_live(if expert { -10 } else { -3 }),
            KeyCode::Char('g' | 'G') if !expert => self.live.overlay = !self.live.overlay,
            _ => {}
        }
    }

    /// Moves the expert list cursor, or the value the chart shows.
    fn scroll_live(&mut self, delta: isize) {
        let group = self.live.selected.clone().unwrap_or_default();
        let len = if self.live.expert {
            self.live.all_items.get(&group).map_or(0, Vec::len)
        } else {
            self.live.items(&group).len()
        };
        let cur = if self.live.expert {
            self.live.list.selected().unwrap_or(0)
        } else {
            self.live.chart
        };
        let next = (cur as isize + delta).clamp(0, (len as isize - 1).max(0)) as usize;
        if self.live.expert {
            self.live.list.select(Some(next));
        } else {
            self.live.chart = next;
        }
    }

    fn move_live_module(&mut self, delta: isize) {
        let list = self.live_modules();
        let cur = self
            .live
            .selected
            .as_deref()
            .and_then(|s| list.iter().position(|m| m.id == s))
            .unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, list.len() as isize - 1) as usize;
        if next as isize != cur {
            self.stop_live();
            self.live.selected = Some(list[next].id.to_string());
            self.reset_live_view();
        }
    }

    fn toggle_live(&mut self) {
        if self.live.running {
            self.stop_live();
            return;
        }
        let Some(group) = self.live.selected.clone() else {
            return;
        };
        if matches!(self.live.catalogs.get(&group), Some(Err(_))) {
            // Try reading the module again.
            self.live.catalogs.remove(&group);
            self.live.requested.remove(&group);
        } else {
            self.start_live();
        }
    }

    /// Starts (or restarts) polling the watched values of the selected module.
    fn start_live(&mut self) {
        let Some(group) = self.live.selected.clone() else {
            return;
        };
        if self.live.catalog(&group).is_none() {
            self.live.notice = Some("Still reading the module...".into());
            return;
        }
        match self.live.start(&group) {
            Ok(cmd) => self.send(cmd),
            Err(message) => {
                self.stop_live();
                self.live.notice = Some(message);
            }
        }
    }

    /// Stops polling and a running recording.
    fn stop_live(&mut self) {
        if self.live.running {
            self.send(Command::StopLive);
        }
        if let Some(rec) = self.live.stop() {
            self.live.notice = Some(rec.message());
        }
    }

    fn toggle_recording(&mut self) {
        if self.demo {
            self.live.notice = Some("Recording is off in demo mode.".into());
            return;
        }
        if let Some(rec) = self.live.stop_recording() {
            self.live.notice = Some(rec.message());
            return;
        }
        if !self.live.running {
            self.start_live();
        }
        let Some(group) = self.live.selected.clone().filter(|_| self.live.running) else {
            return;
        };
        let Some(dir) = diag::live::state_dir() else {
            self.live.notice =
                Some("No place to save: neither XDG_STATE_HOME nor HOME is set.".into());
            return;
        };
        self.live.notice = Some(match self.live.start_recording(&dir, &group) {
            Ok(path) => format!("Recording to {}", path.display()),
            Err(e) => format!("Cannot record: {e}"),
        });
    }

    /// Adds or removes the value under the expert list cursor.
    fn toggle_watched(&mut self) {
        let Some(group) = self.live.selected.clone() else {
            return;
        };
        let item = self
            .live
            .list
            .selected()
            .and_then(|i| self.live.all_items.get(&group)?.get(i))
            .cloned();
        if let Some(item) = item {
            self.live.toggle(&group, &item);
            if self.live.running {
                self.start_live();
            }
        }
    }

    /// Fault cards stored for the selected module.
    pub fn selected_fault_count(&self) -> usize {
        self.selected_module()
            .and_then(|m| self.memory.faults.get(&m.id))
            .map_or(0, Vec::len)
    }

    fn scroll_faults(&mut self, delta: isize) {
        let n = self.selected_fault_count();
        self.fault_scroll = if n == 0 {
            0
        } else {
            (self.fault_scroll as isize + delta).clamp(0, n as isize - 1) as usize
        };
    }

    /// Moves the module selection. Scroll goes back to the top when the module changes.
    fn select_module(&mut self, sel: Option<usize>) {
        if sel != self.fault_list.selected() {
            self.fault_list.select(sel);
            self.fault_scroll = 0;
        }
    }

    fn on_confirm_key(&mut self, code: KeyCode) {
        match code {
            KeyCode::Char('y' | 'Y') => {
                self.confirm_clear = false;
                if let Some(id) = self.selected_module().map(|m| m.id.clone()) {
                    self.send(Command::ClearFaults(id));
                }
            }
            KeyCode::Char('n' | 'N') | KeyCode::Esc => self.confirm_clear = false,
            _ => {}
        }
    }

    fn start_scan(&mut self) {
        if matches!(self.memory.scan, ScanState::Running { .. }) {
            return;
        }
        self.memory.begin_scan();
        self.select_module(None);
        self.send(Command::Scan);
    }

    fn move_module(&mut self, delta: isize) {
        let n = self.memory.found.len();
        if n == 0 {
            return;
        }
        let cur = self.fault_list.selected().unwrap_or(0) as isize;
        self.select_module(Some((cur + delta).clamp(0, n as isize - 1) as usize));
    }

    fn fix_module_selection(&mut self) {
        let n = self.memory.found.len();
        let sel = (n > 0).then(|| self.fault_list.selected().filter(|&i| i < n).unwrap_or(0));
        self.select_module(sel);
    }

    /// Asks the worker for the selected module's faults once, unless already cached.
    fn ensure_faults(&mut self) {
        let Some(id) = self.selected_module().map(|m| m.id.clone()) else {
            return;
        };
        if self.memory.needs_read(&id) {
            self.memory.requested.insert(id.clone());
            self.send(Command::ReadFaults(id));
        }
    }

    fn send(&self, cmd: Command) {
        // A dead worker shows up as no events; nothing else to do here.
        let _ = self.worker.send(cmd);
    }

    fn on_move(&mut self, code: KeyCode) {
        let delta: isize = match code {
            KeyCode::Up | KeyCode::Char('k') => -1,
            KeyCode::Down | KeyCode::Char('j') => 1,
            KeyCode::PageUp => -20,
            KeyCode::PageDown => 20,
            KeyCode::Home | KeyCode::Char('g') => isize::MIN / 2,
            KeyCode::End | KeyCode::Char('G') => isize::MAX / 2,
            _ => return,
        };
        let step = |cur: Option<usize>, len: usize| -> Option<usize> {
            (len > 0).then(|| {
                (cur.unwrap_or(0) as isize)
                    .saturating_add(delta)
                    .clamp(0, len as isize - 1) as usize
            })
        };
        match self.focus {
            Focus::Files => {
                let next = step(self.file_state.selected(), self.visible.len());
                if next != self.file_state.selected() {
                    self.file_state.select(next);
                    self.load_selected();
                }
            }
            Focus::Items => {
                let next = step(self.item_state.selected(), self.item_count());
                if next != self.item_state.selected() {
                    self.item_state.select(next);
                    self.reset_detail();
                }
            }
            Focus::Detail => match self.items {
                Items::Jobs => {
                    self.detail_scroll = (self.detail_scroll as isize)
                        .saturating_add(delta)
                        .clamp(0, u16::MAX as isize)
                        as u16;
                }
                Items::Tables => {
                    let rows = self
                        .sgbd()
                        .zip(self.item_state.selected())
                        .map_or(0, |(s, i)| s.tables[i].rows.len());
                    let next = step(self.table_state.selected(), rows);
                    self.table_state.select(next);
                }
            },
        }
    }
}
