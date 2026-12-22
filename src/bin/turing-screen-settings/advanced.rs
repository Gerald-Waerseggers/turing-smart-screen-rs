//! The Advanced tab: the command line's tools, with their output.
//!
//! Tools that need the screen ask a running dashboard to let go of it first (see
//! `turing_screen::app::PAUSE_LOCK`). The dashboard takes the screen back when the window
//! resumes it, or closes.

use crate::dialog;
use eframe::egui::{self, Color32, RichText, TextWrapMode, Vec2};
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use turing_screen::app::{self, DASHBOARD_LOCK, PAUSE_LOCK, PAUSED_LOCK, RunOptions, SimLink};
use turing_screen::canvas::Rgb;
use turing_screen::device::{self, PortInfo, Screen};
use turing_screen::diff::DiffConfig;
use turing_screen::protocol::Orientation;
use turing_screen::replug;
use turing_screen::sensors::{Snapshot, win};
use turing_screen::settings::Settings;
use turing_screen::shutdown::{self, NamedLock};
use turing_screen::signalrgb;
use turing_screen::tools;

/// Whether the dashboard runs, and whether it has let go of the screen for this window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DashState {
    NotRunning,
    Running,
    /// Asked to let go of the screen, and not done yet.
    Pausing,
    Paused,
}

/// Watches the dashboard's locks, and holds the one that pauses it.
struct Control {
    running: bool,
    /// Held while this window wants the screen.
    hold: Option<NamedLock>,
    held_since: Instant,
    /// The dashboard holds PAUSED_LOCK: it has let go of the screen.
    paused: bool,
    next_check: Instant,
}

impl Control {
    fn new() -> Self {
        let mut c = Self { running: false, hold: None, held_since: Instant::now(), paused: false, next_check: Instant::now() };
        c.check();
        c
    }

    fn tick(&mut self) {
        if Instant::now() >= self.next_check {
            self.check();
        }
    }

    /// Looks at the locks: often while waiting for the dashboard, else once a second.
    fn check(&mut self) {
        self.running = shutdown::instance_running(DASHBOARD_LOCK);
        self.paused = self.hold.is_some() && shutdown::instance_running(PAUSED_LOCK);
        let wait = if self.state() == DashState::Pausing { 150 } else { 1000 };
        self.next_check = Instant::now() + Duration::from_millis(wait);
    }

    fn state(&self) -> DashState {
        match (self.running, self.hold.is_some(), self.paused) {
            (false, _, _) => DashState::NotRunning,
            (true, false, _) => DashState::Running,
            (true, true, false) => DashState::Pausing,
            (true, true, true) => DashState::Paused,
        }
    }

    fn pause(&mut self) {
        if self.hold.is_none() {
            self.hold = NamedLock::hold(PAUSE_LOCK);
            self.held_since = Instant::now();
            self.paused = false;
            self.next_check = Instant::now();
        }
    }

    fn resume(&mut self) {
        self.hold = None;
        self.paused = false;
        self.next_check = Instant::now() + Duration::from_millis(300);
    }

    /// Whether a tool may open the screen now.
    fn screen_free(&self) -> bool {
        matches!(self.state(), DashState::NotRunning | DashState::Paused)
    }
}

type Task = Box<dyn FnOnce(&AtomicBool, &mut dyn FnMut(&str)) -> anyhow::Result<()> + Send>;

/// A tool to run, perhaps once the dashboard has let go of the screen.
struct Request {
    title: String,
    /// Opens the screen's serial port.
    screen: bool,
    /// Stops early when asked.
    stoppable: bool,
    task: Task,
}

struct Job {
    title: String,
    screen: bool,
    stoppable: bool,
    stop: Arc<AtomicBool>,
    events: Receiver<Event>,
    started: Instant,
}

enum Event {
    Line(String),
    Done(Result<(), String>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Title,
    Out,
    Info,
    Done,
    Error,
}

struct Line {
    time: String,
    text: String,
    kind: Kind,
}

const MAX_LINES: usize = 5000;

/// The output, wrapped to the panel's width into rows of one height, so only the rows in view
/// are laid out.
#[derive(Default)]
struct Console {
    lines: Vec<Line>,
    /// Line index and byte range of each row.
    rows: Vec<(usize, Range<usize>)>,
    /// What `rows` were made for: the line count, the row width in characters, and `generation`.
    made_for: (usize, usize, u64),
    /// Changes when lines are removed.
    generation: u64,
}

impl Console {
    fn push(&mut self, line: Line) {
        self.lines.push(line);
        if self.lines.len() > MAX_LINES {
            self.lines.drain(..self.lines.len() - MAX_LINES);
            self.generation += 1;
        }
    }

    fn clear(&mut self) {
        self.lines.clear();
        self.generation += 1;
    }

    fn wrap(&mut self, width: usize) {
        let key = (self.lines.len(), width, self.generation);
        if self.made_for == key {
            return;
        }
        // New lines only add rows; anything else starts over.
        let (from, rows) = if self.made_for.1 == width && self.made_for.2 == self.generation {
            (self.made_for.0, std::mem::take(&mut self.rows))
        } else {
            (0, Vec::new())
        };
        self.rows = rows;
        for (i, line) in self.lines.iter().enumerate().skip(from) {
            self.rows.extend(wrap(&line.text, width).into_iter().map(|r| (i, r)));
        }
        self.made_for = key;
    }
}

/// Byte ranges of `text` in rows of at most `width` characters, broken at spaces where possible.
fn wrap(text: &str, width: usize) -> Vec<Range<usize>> {
    let width = width.max(16);
    let mut rows = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let rest = &text[start..];
        let Some((limit, _)) = rest.char_indices().nth(width) else {
            rows.push(start..text.len());
            break;
        };
        let cut = rest[..limit].rfind(' ').filter(|&i| i > 0).unwrap_or(limit);
        rows.push(start..start + cut);
        start += cut;
        start += text[start..].len() - text[start..].trim_start_matches(' ').len();
    }
    if rows.is_empty() {
        rows.push(0..0);
    }
    rows
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Screen,
    Device,
    Recovery,
    Diagnostics,
    Sensors,
    Log,
}

impl Section {
    const ALL: [Section; 6] =
        [Section::Screen, Section::Device, Section::Recovery, Section::Diagnostics, Section::Sensors, Section::Log];

    fn title(self) -> &'static str {
        match self {
            Section::Screen => "Screen",
            Section::Device => "Device",
            Section::Recovery => "Freeze recovery",
            Section::Diagnostics => "Diagnostics",
            Section::Sensors => "Sensors",
            Section::Log => "Dashboard log",
        }
    }

    fn blurb(self) -> &'static str {
        match self {
            Section::Screen => {
                "Control the screen directly. A running dashboard pauses while these tools use the screen, \
                 and stays paused so their picture stays, until you resume it."
            }
            Section::Device => "Which port the tools here use, what the panel says it is, and a reboot.",
            Section::Recovery => {
                "Bring back a screen whose USB has locked up, and set up the helper that lets the dashboard \
                 do it by itself."
            }
            Section::Diagnostics => "Measure the panel and its link, and try the dashboard with other link settings.",
            Section::Sensors => "The readings the dashboards draw, from this PC.",
            Section::Log => "What the background dashboard has written, newest at the bottom.",
        }
    }
}

/// Link settings for the test run and the simulation (the dashboard's `--gap-ms` and so on).
#[derive(Clone, Copy)]
struct Tuning {
    gap_ms: f64,
    settle_ms: f64,
    max_rate: f64,
    diff: DiffConfig,
}

impl Default for Tuning {
    fn default() -> Self {
        Self { gap_ms: 1.0, settle_ms: 0.0, max_rate: 0.0, diff: DiffConfig::default() }
    }
}

pub struct Advanced {
    ctx: egui::Context,
    section: Section,
    control: Control,
    pending: Option<Request>,
    job: Option<Job>,
    console: Console,
    /// Said once per pause: the dashboard waits to be resumed.
    told_paused: bool,
    image_dialog: Option<Receiver<Option<PathBuf>>>,

    // Screen.
    brightness: u8,
    color: [u8; 3],
    image: String,
    image_fill: bool,
    image_orientation: Orientation,

    // Device.
    port: Option<String>,
    ports: Vec<PortInfo>,
    ports_error: Option<String>,

    // Freeze recovery.
    task_installed: Option<bool>,
    next_task_check: Instant,
    task_check: Option<Receiver<bool>>,
    signalrgb_running: bool,
    next_signalrgb_check: Instant,

    // Diagnostics.
    bench_full: bool,
    demo_fps: u32,
    demo_seconds: u64,
    demo_brightness: u8,
    stress_size: (u16, u16),
    stress_seconds: u64,
    stress_gap_ms: f64,
    stress_pause_ms: f64,
    test_seconds: u64,
    sim_seconds: u64,
    tuning: Tuning,

    // Dashboard log.
    log_lines: Vec<String>,
    log_error: Option<String>,
    next_log_read: Instant,
    log_freezes_only: bool,
}

impl Advanced {
    pub fn new(ctx: egui::Context, brightness: u8) -> Self {
        let mut adv = Self {
            ctx,
            section: Section::Screen,
            control: Control::new(),
            pending: None,
            job: None,
            console: Console::default(),
            told_paused: false,
            image_dialog: None,
            brightness,
            color: [255, 122, 0],
            image: String::new(),
            image_fill: false,
            image_orientation: Orientation::Portrait,
            port: None,
            ports: Vec::new(),
            ports_error: None,
            task_installed: None,
            next_task_check: Instant::now(),
            task_check: None,
            signalrgb_running: false,
            next_signalrgb_check: Instant::now(),
            bench_full: false,
            demo_fps: 30,
            demo_seconds: 60,
            demo_brightness: brightness,
            stress_size: (16, 4),
            stress_seconds: 180,
            stress_gap_ms: 1.0,
            stress_pause_ms: 0.0,
            test_seconds: 60,
            sim_seconds: 30,
            tuning: Tuning::default(),
            log_lines: Vec::new(),
            log_error: None,
            next_log_read: Instant::now(),
            log_freezes_only: false,
        };
        adv.refresh_ports();
        adv
    }

    pub fn dash_state(&self) -> DashState {
        self.control.state()
    }

    /// A tool that uses the screen is running or waiting.
    pub fn screen_busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| j.screen) || self.pending.as_ref().is_some_and(|r| r.screen)
    }

    /// Lets the dashboard take the screen back.
    pub fn resume(&mut self) {
        if self.control.hold.is_some() {
            self.control.resume();
            self.say(Kind::Info, "Resumed the dashboard.");
        }
    }

    /// Looks at the dashboard again shortly (after starting it).
    pub fn check_soon(&mut self) {
        self.control.next_check = Instant::now() + Duration::from_millis(1500);
    }

    fn busy(&self) -> bool {
        self.job.is_some() || self.pending.is_some()
    }

    fn say(&mut self, kind: Kind, text: impl Into<String>) {
        let t = win::local_time();
        let time = format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second);
        self.console.push(Line { time, text: text.into(), kind });
    }

    /// Runs `task` on its own thread; one that needs the screen waits for the dashboard to
    /// let go of it.
    fn request(
        &mut self,
        title: &str,
        screen: bool,
        stoppable: bool,
        task: impl FnOnce(&AtomicBool, &mut dyn FnMut(&str)) -> anyhow::Result<()> + Send + 'static,
    ) {
        if self.busy() {
            return;
        }
        let request = Request { title: title.to_string(), screen, stoppable, task: Box::new(task) };
        if screen && !self.control.screen_free() {
            self.control.pause();
            if !self.told_paused {
                self.say(Kind::Info, "Asking the dashboard to let go of the screen...");
            }
            self.pending = Some(request);
        } else {
            self.start(request);
        }
    }

    fn start(&mut self, r: Request) {
        if !self.console.lines.is_empty() {
            self.say(Kind::Out, "");
        }
        self.say(Kind::Title, r.title.clone());
        let (tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (ctx, flag) = (self.ctx.clone(), Arc::clone(&stop));
        let task = r.task;
        std::thread::Builder::new()
            .name("tool".into())
            .spawn(move || {
                let lines = tx.clone();
                let repaint = ctx.clone();
                let mut out = move |line: &str| {
                    let _ = lines.send(Event::Line(line.to_string()));
                    repaint.request_repaint();
                };
                let result = task(&flag, &mut out);
                let _ = tx.send(Event::Done(result.map_err(|e| format!("{e:#}"))));
                ctx.request_repaint();
            })
            .expect("spawning a tool thread");
        self.job = Some(Job { title: r.title, screen: r.screen, stoppable: r.stoppable, stop, events, started: Instant::now() });
    }

    /// Once per frame: the dashboard's state, tool output, a tool waiting for the screen, and
    /// the file dialog.
    pub fn tick(&mut self) {
        self.control.tick();

        let mut lines = Vec::new();
        let mut done = None;
        if let Some(job) = &self.job {
            while let Ok(event) = job.events.try_recv() {
                match event {
                    Event::Line(l) => lines.push(l),
                    Event::Done(r) => done = Some(r),
                }
            }
        }
        for l in lines {
            self.say(Kind::Out, l);
        }
        if let Some(result) = done
            && let Some(job) = self.job.take()
        {
            let took = took(job.started.elapsed());
            match result {
                Ok(()) if job.stop.load(Ordering::Relaxed) => self.say(Kind::Done, format!("Stopped after {took}.")),
                Ok(()) => self.say(Kind::Done, format!("Done in {took}.")),
                Err(e) => self.say(Kind::Error, format!("{} failed: {e}", job.title)),
            }
            if job.screen && self.control.state() == DashState::Paused && !self.told_paused {
                self.told_paused = true;
                self.say(Kind::Info, "The dashboard stays paused, so it does not draw over the screen. Resume it at the bottom of the window.");
            }
            // An install or removal changes the task.
            self.next_task_check = Instant::now();
        }

        if self.pending.is_some() {
            if self.control.screen_free() {
                if let Some(r) = self.pending.take() {
                    self.start(r);
                }
            } else if self.control.held_since.elapsed() > Duration::from_secs(10) {
                self.pending = None;
                self.control.resume();
                self.say(
                    Kind::Error,
                    "The dashboard did not let go of the screen within 10 s. An older dashboard cannot pause: \
                     install the new one (scripts\\autostart.ps1), or stop it, and try again.",
                );
            }
        }
        if self.control.hold.is_none() {
            self.told_paused = false;
        }

        if let Some(rx) = &self.image_dialog
            && let Ok(choice) = rx.try_recv()
        {
            self.image_dialog = None;
            if let Some(p) = choice {
                self.image = p.display().to_string();
            }
        }

        if self.busy() || self.control.state() == DashState::Pausing {
            self.ctx.request_repaint_after(Duration::from_millis(150));
        }
    }

    fn refresh_ports(&mut self) {
        match device::list_ports() {
            Ok(p) => {
                self.ports = p;
                self.ports_error = None;
            }
            Err(e) => self.ports_error = Some(format!("{e:#}")),
        }
    }

    pub fn ui(&mut self, ui: &mut egui::Ui, edit: &Settings, latest: Option<&Snapshot>) {
        // An image dropped on the window goes to the image tool.
        if let Some(path) = ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf())) {
            self.image = path.display().to_string();
            self.section = Section::Screen;
        }
        egui::Panel::left("adv-nav").resizable(false).exact_size(168.0).show(ui, |ui| {
            ui.add_space(10.0);
            for s in Section::ALL {
                let text = RichText::new(s.title()).size(14.5);
                let button = egui::Button::selectable(self.section == s, text).min_size(Vec2::new(ui.available_width(), 32.0));
                if ui.add(button).clicked() {
                    self.section = s;
                }
            }
        });
        egui::Panel::bottom("console").resizable(true).default_size(150.0).min_size(90.0).show(ui, |ui| self.console_ui(ui));
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                ui.add_space(6.0);
                ui.heading(self.section.title());
                ui.label(RichText::new(self.section.blurb()).color(ui.visuals().weak_text_color()));
                ui.add_space(4.0);
                match self.section {
                    Section::Screen => self.screen_ui(ui),
                    Section::Device => self.device_ui(ui),
                    Section::Recovery => self.recovery_ui(ui),
                    Section::Diagnostics => self.diagnostics_ui(ui, edit),
                    Section::Sensors => self.sensors_ui(ui, latest),
                    Section::Log => self.log_ui(ui),
                }
                ui.add_space(8.0);
            });
        });
    }

    fn console_ui(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            ui.strong("Output");
            if let Some(job) = &self.job {
                ui.add_space(8.0);
                ui.spinner();
                ui.label(format!("{}, {:.0} s", job.title, job.started.elapsed().as_secs_f64()));
                if job.stoppable && ui.button("Stop").clicked() {
                    job.stop.store(true, Ordering::Relaxed);
                }
            } else if let Some(r) = &self.pending {
                ui.add_space(8.0);
                ui.spinner();
                ui.label(format!("{}: waiting for the dashboard to pause", r.title));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let any = !self.console.lines.is_empty();
                if ui.add_enabled(any, egui::Button::new("Clear")).clicked() {
                    self.console.clear();
                }
                if ui.add_enabled(any, egui::Button::new("Copy")).clicked() {
                    let text: Vec<String> = self.console.lines.iter().map(|l| format!("{}  {}", l.time, l.text)).collect();
                    ui.ctx().copy_text(text.join("\n"));
                }
            });
        });
        ui.add_space(4.0);
        let row = ui.text_style_height(&egui::TextStyle::Monospace);
        let v = ui.visuals().clone();
        // Characters per row: the panel's width less the time, the gap and the scroll bar.
        let font = egui::TextStyle::Monospace.resolve(ui.style());
        let char_w = ui.painter().layout_no_wrap("0".repeat(32), font, v.text_color()).size().x / 32.0;
        let gap = ui.spacing().item_spacing.x;
        let width = ((ui.available_width() - 9.0 * char_w - gap - 18.0) / char_w.max(1.0)).floor().max(16.0) as usize;
        self.console.wrap(width);
        let console = &self.console;
        egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show_rows(ui, row, console.rows.len(), |ui, rows| {
            if console.lines.is_empty() {
                ui.label(RichText::new("What the tools report appears here.").color(v.weak_text_color()));
            }
            for (i, range) in &console.rows[rows] {
                let line = &console.lines[*i];
                let color = match line.kind {
                    Kind::Title => v.strong_text_color(),
                    Kind::Out => v.text_color(),
                    Kind::Info => v.weak_text_color(),
                    Kind::Done => Color32::from_rgb(64, 190, 96),
                    Kind::Error => v.error_fg_color,
                };
                ui.horizontal(|ui| {
                    // The time on a line's first row only.
                    let time = if range.start == 0 && !line.text.is_empty() { line.time.as_str() } else { "" };
                    ui.label(RichText::new(format!("{time:8}")).monospace().color(v.weak_text_color()));
                    let text = RichText::new(&line.text[range.clone()]).monospace().color(color);
                    ui.add(egui::Label::new(text).wrap_mode(TextWrapMode::Extend));
                });
            }
        });
    }

    fn screen_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy();
        card(ui, "Backlight", |ui| {
            ui.horizontal(|ui| {
                ui.label("Brightness");
                ui.add(egui::Slider::new(&mut self.brightness, 0..=100).suffix(" %"));
                if run(ui, busy, "Set").clicked() {
                    let (port, b) = (self.port.clone(), self.brightness);
                    self.request("Set the brightness", true, false, move |_, out| {
                        Screen::open(port.as_deref())?.set_brightness(b)?;
                        out(&format!("Brightness {b} %"));
                        Ok(())
                    });
                }
            });
            ui.horizontal(|ui| {
                if run(ui, busy, "Turn on").clicked() {
                    let port = self.port.clone();
                    self.request("Turn the screen on", true, false, move |_, _| Screen::open(port.as_deref())?.screen_on());
                }
                if run(ui, busy, "Turn off").clicked() {
                    let port = self.port.clone();
                    self.request("Turn the screen off", true, false, move |_, _| Screen::open(port.as_deref())?.screen_off());
                }
            });
        });

        card(ui, "Color", |ui| {
            ui.horizontal(|ui| {
                ui.color_edit_button_srgb(&mut self.color);
                let [r, g, b] = self.color;
                ui.monospace(format!("#{r:02x}{g:02x}{b:02x}"));
                ui.add_space(8.0);
                if run(ui, busy, "Fill the screen").clicked() {
                    let (port, c, light) = (self.port.clone(), Rgb(r, g, b), self.brightness);
                    self.request("Fill the screen with a color", true, false, move |_, out| tools::fill(port.as_deref(), c, Some(light), out));
                }
            });
            ui.horizontal(|ui| {
                ui.label("Firmware fills:");
                if run(ui, busy, "White").clicked() {
                    let (port, light) = (self.port.clone(), self.brightness);
                    self.request("Clear to white (firmware)", true, false, move |_, _| tools::clear_white(port.as_deref(), Some(light)));
                }
                if run(ui, busy, "Black").on_hover_text("The vendor lists this command as untested.").clicked() {
                    let (port, light) = (self.port.clone(), self.brightness);
                    self.request("Fill black (firmware)", true, false, move |_, _| tools::to_black(port.as_deref(), Some(light)));
                }
            });
        });

        card(ui, "Image", |ui| {
            ui.horizontal(|ui| {
                let field = egui::TextEdit::singleline(&mut self.image)
                    .hint_text("A PNG or JPEG file, or drop one on this window")
                    .desired_width(ui.available_width() - 90.0);
                ui.add(field);
                if ui.add_enabled(self.image_dialog.is_none(), egui::Button::new("Browse...")).clicked() {
                    self.image_dialog = Some(dialog::show(dialog::Kind::OpenImage));
                }
            });
            egui::Grid::new("image-options").num_columns(2).spacing([14.0, 8.0]).show(ui, |ui| {
                ui.label("Size");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.image_fill, false, "Whole image");
                    ui.radio_value(&mut self.image_fill, true, "Fill the screen (crops)");
                });
                ui.end_row();
                ui.label("Orientation");
                egui::ComboBox::from_id_salt("image-orientation")
                    .width(180.0)
                    .selected_text(orientation_label(self.image_orientation))
                    .show_ui(ui, |ui| {
                        for o in [Orientation::Portrait, Orientation::ReversePortrait, Orientation::Landscape, Orientation::ReverseLandscape] {
                            ui.selectable_value(&mut self.image_orientation, o, orientation_label(o));
                        }
                    });
                ui.end_row();
            });
            ui.add_space(4.0);
            let path = PathBuf::from(self.image.trim().trim_matches('"'));
            let ready = path.is_file();
            if run(ui, busy || !ready, "Show the image").clicked() {
                let (port, fill, o, light) = (self.port.clone(), self.image_fill, self.image_orientation, self.brightness);
                self.request("Show an image", true, false, move |_, out| tools::show_image(port.as_deref(), &path, fill, o, Some(light), out));
            }
            note(ui, "A full picture takes about 2.5 s to arrive: the panel takes in about 125 KB/s.");
        });
    }

    fn device_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy();
        card(ui, "Port", |ui| {
            ui.horizontal(|ui| {
                let label = |p: &PortInfo| {
                    if p.is_screen() { format!("{} (Turing Smart Screen)", p.name) } else { p.name.clone() }
                };
                let current = match &self.port {
                    None => "Find the screen automatically".to_string(),
                    Some(name) => self.ports.iter().find(|p| &p.name == name).map_or(name.clone(), label),
                };
                egui::ComboBox::from_id_salt("port").width(260.0).selected_text(current).show_ui(ui, |ui| {
                    ui.selectable_value(&mut self.port, None, "Find the screen automatically");
                    for p in &self.ports {
                        ui.selectable_value(&mut self.port, Some(p.name.clone()), label(p));
                    }
                });
                if ui.button("Refresh").clicked() {
                    self.refresh_ports();
                }
            });
            if let Some(e) = &self.ports_error {
                ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
            }
            note(ui, "The tools here use this port. The dashboard always finds the screen by its USB ID.");
        });
        card(ui, "Panel", |ui| {
            tool_row(ui, busy, "Identify", "Asks the panel for its model and times the reply.", || {
                let port = self.port.clone();
                self.request("Identify the screen", true, false, move |_, out| tools::info(port.as_deref(), out));
            });
            tool_row(ui, busy, "List ports", "Shows every serial port, and which one is the screen.", || {
                self.request("List serial ports", false, false, |_, out| tools::list(out));
            });
            tool_row(ui, busy, "Reboot", "Restarts the panel's firmware, which also clears a transfer cut short.", || {
                let port = self.port.clone();
                self.request("Reboot the panel", true, false, move |_, out| tools::reset(port.as_deref(), out));
            });
        });
    }

    fn recovery_ui(&mut self, ui: &mut egui::Ui) {
        let busy = self.busy();
        // schtasks takes a moment: ask on another thread.
        if let Some(rx) = &self.task_check
            && let Ok(installed) = rx.try_recv()
        {
            self.task_installed = Some(installed);
            self.task_check = None;
        }
        if Instant::now() >= self.next_task_check && self.task_check.is_none() && !busy {
            let (tx, rx) = mpsc::channel();
            let ctx = self.ctx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(replug::task_installed());
                ctx.request_repaint();
            });
            self.task_check = Some(rx);
            self.next_task_check = Instant::now() + Duration::from_secs(5);
            self.ctx.request_repaint_after(Duration::from_secs(5));
        }
        if Instant::now() >= self.next_signalrgb_check {
            // A process snapshot: quick enough for the UI thread.
            self.signalrgb_running = signalrgb::running();
            self.next_signalrgb_check = Instant::now() + Duration::from_secs(2);
            self.ctx.request_repaint_after(Duration::from_secs(2));
        }
        if self.signalrgb_running {
            card(ui, "SignalRGB", |ui| {
                ui.horizontal(|ui| {
                    status_dot(ui, Color32::from_rgb(220, 72, 60));
                    ui.label("Freezes the screen");
                });
                note(ui, signalrgb::ADVICE);
            });
        }
        card(ui, "Replug", |ui| {
            tool_row(
                ui,
                busy,
                "Replug",
                "Power-cycles the screen's USB port, as if it were unplugged and plugged back in. A running \
                 dashboard reconnects by itself.",
                || self.request("Replug the screen", false, false, |_, out| tools::replug_now(out)),
            );
            tool_row(ui, busy, "Check", "Reports the screen's USB port, whether it responds, and whether the helper is set up.", || {
                self.request("Check the USB connection", false, false, |_, out| tools::replug_status(out));
            });
        });
        card(ui, "Helper", |ui| {
            ui.horizontal(|ui| {
                let (dot, text) = match self.task_installed {
                    Some(true) => (Color32::from_rgb(64, 200, 96), "Installed"),
                    Some(false) => (Color32::from_gray(128), "Not installed"),
                    None => (Color32::from_gray(128), "Checking..."),
                };
                status_dot(ui, dot);
                ui.label(text);
                ui.add_space(12.0);
                let installed = self.task_installed;
                let label = if installed == Some(true) { "Remove..." } else { "Install..." };
                if installed.is_some() && run(ui, busy, label).clicked() {
                    if installed == Some(true) {
                        self.request("Remove the replug helper", false, false, |_, out| {
                            replug::uninstall()?;
                            out(&format!("Removed the scheduled task \"{}\".", replug::TASK_NAME));
                            Ok(())
                        });
                    } else {
                        self.request("Install the replug helper", false, false, |_, out| {
                            let helper = replug::install()?;
                            out(&format!("Installed {} and the scheduled task \"{}\".", helper.display(), replug::TASK_NAME));
                            Ok(())
                        });
                    }
                }
            });
            note(
                ui,
                "A scheduled task that power-cycles the port with administrator rights, so the dashboard can \
                 bring the screen back after a freeze without asking. Installing or removing it asks for \
                 administrator rights once.",
            );
        });
    }

    fn diagnostics_ui(&mut self, ui: &mut egui::Ui, edit: &Settings) {
        let busy = self.busy();
        card(ui, "Benchmark", |ui| {
            ui.horizontal(|ui| {
                ui.radio_value(&mut self.bench_full, false, "Quick (about 20 s)");
                ui.radio_value(&mut self.bench_full, true, "Full (about a minute)");
            });
            ui.add_space(4.0);
            if run(ui, busy, "Run the benchmark").clicked() {
                let (port, quick) = (self.port.clone(), !self.bench_full);
                self.request("Benchmark", true, true, move |stop, out| app::bench(port.as_deref(), quick, stop, out));
            }
            note(ui, "Measures the panel's throughput and update latency, then leaves the screen black.");
        });

        card(ui, "Demo", |ui| {
            fields(ui, "demo", |ui| {
                ui.label("Frame rate");
                ui.add(egui::Slider::new(&mut self.demo_fps, 1..=60).suffix(" fps"));
                ui.end_row();
                ui.label("Length");
                ui.add(egui::Slider::new(&mut self.demo_seconds, 5..=600).logarithmic(true).suffix(" s"));
                ui.end_row();
                ui.label("Brightness");
                ui.add(egui::Slider::new(&mut self.demo_brightness, 0..=100).suffix(" %"));
                ui.end_row();
            });
            if run(ui, busy, "Run the demo").clicked() {
                let (port, fps, secs, b) = (self.port.clone(), self.demo_fps, self.demo_seconds, self.demo_brightness);
                self.request("Demo", true, true, move |stop, out| app::demo(port.as_deref(), fps, secs, b, stop, out));
            }
            note(ui, "An animated gauge, a clock in tenths of a second and a live link meter, sent as partial updates.");
        });

        card(ui, "Stress test", |ui| {
            fields(ui, "stress", |ui| {
                ui.label("Bitmap size");
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut self.stress_size.0).range(1..=320).suffix(" px"));
                    ui.label("by");
                    ui.add(egui::DragValue::new(&mut self.stress_size.1).range(1..=480).suffix(" px"));
                });
                ui.end_row();
                ui.label("Length");
                ui.add(egui::Slider::new(&mut self.stress_seconds, 5..=3600).logarithmic(true).suffix(" s"));
                ui.end_row();
                ui.label("Gap between writes");
                ui.add(egui::Slider::new(&mut self.stress_gap_ms, 0.0..=20.0).fixed_decimals(1).suffix(" ms"));
                ui.end_row();
                ui.label("Pause after a bitmap");
                ui.add(egui::Slider::new(&mut self.stress_pause_ms, 0.0..=200.0).fixed_decimals(1).suffix(" ms"));
                ui.end_row();
            });
            if run(ui, busy, "Run the stress test").clicked() {
                let (port, size, secs, gap, pause) =
                    (self.port.clone(), self.stress_size, self.stress_seconds, self.stress_gap_ms, self.stress_pause_ms);
                self.request("Stress test", true, true, move |stop, out| tools::stress(port.as_deref(), size, secs, gap, pause, stop, out));
            }
            note(ui, "Sends bitmaps of one size at random places, as fast as the gap allows, until the panel fails or the time is up.");
        });

        card(ui, "Test run", |ui| {
            fields(ui, "test-run", |ui| {
                ui.label("Length");
                ui.add(egui::Slider::new(&mut self.test_seconds, 5..=3600).logarithmic(true).suffix(" s"));
                ui.end_row();
            });
            {
                if run(ui, busy, "Run the dashboard here").clicked() {
                    let tuning = self.tuning;
                    let opts = RunOptions {
                        port: self.port.clone(),
                        settings: edit.clone(),
                        follow: None,
                        stats: true,
                        diff: tuning.diff,
                        seconds: self.test_seconds,
                        pace: Duration::from_secs_f64(tuning.gap_ms / 1000.0),
                        settle: Duration::from_secs_f64(tuning.settle_ms / 1000.0),
                        max_rate: tuning.max_rate,
                        pausable: false,
                    };
                    self.request("Test run of the dashboard", true, true, move |stop, out| app::run_dashboard(&opts, stop, out));
                }
            }
            note(ui, "Runs the dashboard in this window with the Design and Screen tabs' settings and the link settings below, and reports the link's statistics every 5 s.");
            ui.add_space(4.0);
            egui::CollapsingHeader::new("Link settings").id_salt("tuning").show(ui, |ui| self.tuning_ui(ui));
        });

        card(ui, "Simulation", |ui| {
            fields(ui, "simulation", |ui| {
                ui.label("Length");
                ui.add(egui::Slider::new(&mut self.sim_seconds, 5..=600).logarithmic(true).suffix(" s"));
                ui.end_row();
            });
            {
                if run(ui, busy, "Simulate").clicked() {
                    let t = self.tuning;
                    let (design, theme, fps, secs) = (edit.design(), edit.theme(), edit.fps, self.sim_seconds);
                    let classic_theme = edit.theme_for(turing_screen::dashboard::Design::Classic);
                    let link = SimLink {
                        pace: Duration::from_secs_f64(t.gap_ms / 1000.0),
                        settle: Duration::from_secs_f64(t.settle_ms / 1000.0),
                        max_rate: t.max_rate,
                    };
                    self.request("Simulate the link", false, true, move |stop, out| {
                        let png = std::env::temp_dir().join("turing-screen-simulation.png");
                        app::preview(&png, design, theme, classic_theme, secs, fps, t.diff, link, stop, out)
                    });
                }
            }
            note(
                ui,
                "Runs the chosen design in real time without the screen, and works out how much the link would \
                 carry with the link settings above.",
            );
        });
    }

    fn tuning_ui(&mut self, ui: &mut egui::Ui) {
        let t = &mut self.tuning;
        egui::Grid::new("tuning-grid").num_columns(3).spacing([12.0, 6.0]).show(ui, |ui| {
            ui.label("Gap between writes");
            ui.add(egui::DragValue::new(&mut t.gap_ms).range(0.0..=100.0).speed(0.05).suffix(" ms"));
            weak(ui, "The vendor app waits 1 ms; none locked the panel up.");
            ui.end_row();
            ui.label("Rest after a bitmap");
            ui.add(egui::DragValue::new(&mut t.settle_ms).range(0.0..=1000.0).speed(0.1).suffix(" ms"));
            weak(ui, "Pause before the next command.");
            ui.end_row();
            ui.label("Most updates");
            ui.add(egui::DragValue::new(&mut t.max_rate).range(0.0..=60.0).speed(0.1).suffix(" /s"));
            weak(ui, "0 sends as fast as the panel takes them.");
            ui.end_row();
            ui.label("Change tiles");
            ui.add(egui::DragValue::new(&mut t.diff.tile).range(2..=64).suffix(" px"));
            weak(ui, "Edge of the squares the changes are found in.");
            ui.end_row();
            ui.label("Cost of a bitmap");
            ui.add(egui::DragValue::new(&mut t.diff.command_cost).range(0..=100_000).suffix(" B"));
            weak(ui, "Decides when nearby changes are merged.");
            ui.end_row();
            ui.label("Grid");
            ui.add(egui::DragValue::new(&mut t.diff.align).range(1..=16).suffix(" px"));
            weak(ui, "Updated areas are snapped to it.");
            ui.end_row();
            ui.label("Smallest bitmap");
            ui.add(egui::DragValue::new(&mut t.diff.min_pixels).range(1..=153_600).suffix(" px"));
            weak(ui, "Smaller changes are widened to it.");
            ui.end_row();
        });
        if ui.button("Defaults").clicked() {
            self.tuning = Tuning::default();
        }
    }

    fn sensors_ui(&mut self, ui: &mut egui::Ui, latest: Option<&Snapshot>) {
        let busy = self.busy();
        card(ui, "Readings", |ui| match latest {
            Some(s) => {
                for line in tools::describe_snapshot(s) {
                    ui.add(egui::Label::new(RichText::new(line).monospace()).wrap_mode(TextWrapMode::Wrap));
                }
            }
            None => {
                ui.label("Waiting for the first reading...");
            }
        });
        card(ui, "AMD GPU", |ui| {
            tool_row(ui, busy, "List sensors", "Every sensor AMD's driver reports for each GPU.", || {
                self.request("AMD GPU sensors", false, false, |_, out| tools::adl_dump(out));
            });
        });
    }

    fn log_ui(&mut self, ui: &mut egui::Ui) {
        let path = log_path();
        if Instant::now() >= self.next_log_read {
            self.next_log_read = Instant::now() + Duration::from_secs(2);
            match read_tail(&path, 256 * 1024) {
                Ok(lines) => {
                    self.log_lines = lines;
                    self.log_error = None;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.log_error = Some(
                        "No log yet. The background dashboard writes one next to itself once it has started at sign-in."
                            .to_string(),
                    );
                }
                Err(e) => self.log_error = Some(format!("Reading the log: {e}")),
            }
            self.ctx.request_repaint_after(Duration::from_secs(2));
        }
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.log_freezes_only, "Only freezes")
                .on_hover_text("The lines about the screen locking up, recovering and connecting.");
            if ui.button("Refresh").clicked() {
                self.next_log_read = Instant::now();
            }
            if ui.button("Show in Explorer").clicked() {
                let mut explorer = std::process::Command::new("explorer.exe");
                if path.is_file() {
                    explorer.arg(format!("/select,{}", path.display()));
                } else if let Some(dir) = path.parent() {
                    explorer.arg(dir);
                }
                let _ = explorer.spawn();
            }
        });
        ui.label(RichText::new(path.display().to_string()).size(12.0).color(ui.visuals().weak_text_color()));
        ui.add_space(4.0);
        if let Some(e) = &self.log_error {
            ui.label(RichText::new(e).color(ui.visuals().weak_text_color()));
            return;
        }
        let v = ui.visuals().clone();
        egui::Frame::group(ui.style()).show(ui, |ui| {
            egui::ScrollArea::both().id_salt("log").stick_to_bottom(true).max_height(ui.available_height().max(200.0)).show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                for line in self.log_lines.iter().filter(|l| !self.log_freezes_only || is_freeze(l)) {
                    let color = if line.contains("Screen unavailable") || line.contains("locked up") || line.contains("last error") {
                        v.error_fg_color
                    } else if line.contains("Paused") || line.contains("Resumed") || line.contains("letting go") {
                        v.warn_fg_color
                    } else {
                        v.text_color()
                    };
                    ui.add(egui::Label::new(RichText::new(line).monospace().size(12.0).color(color)).wrap_mode(TextWrapMode::Extend));
                }
            });
        });
    }
}

/// A framed group with a title.
fn card(ui: &mut egui::Ui, title: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(8.0);
    egui::Frame::group(ui.style()).inner_margin(12.0).corner_radius(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong().size(15.0));
        ui.add_space(6.0);
        add(ui);
    });
}

/// How long a tool took, in words.
fn took(d: Duration) -> String {
    if d < Duration::from_secs(1) { format!("{} ms", d.as_millis()) } else { format!("{:.1} s", d.as_secs_f64()) }
}

/// Labelled fields, one per row.
fn fields(ui: &mut egui::Ui, id: &str, add: impl FnOnce(&mut egui::Ui)) {
    egui::Grid::new(id).num_columns(2).spacing([14.0, 8.0]).min_col_width(130.0).show(ui, add);
    ui.add_space(6.0);
}

/// A button that runs a tool, disabled while another one runs.
fn run(ui: &mut egui::Ui, disabled: bool, text: &str) -> egui::Response {
    ui.add_enabled(!disabled, egui::Button::new(text).min_size(Vec2::new(0.0, 26.0)))
}

/// A tool's button and what it does.
fn tool_row(ui: &mut egui::Ui, busy: bool, button: &str, what: &str, on_click: impl FnOnce()) {
    ui.horizontal(|ui| {
        let clicked = ui.add_enabled(!busy, egui::Button::new(button).min_size(Vec2::new(96.0, 26.0))).clicked();
        ui.add(egui::Label::new(RichText::new(what).color(ui.visuals().weak_text_color())).wrap_mode(TextWrapMode::Wrap));
        if clicked {
            on_click();
        }
    });
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.add_space(4.0);
    ui.label(RichText::new(text).size(12.0).color(ui.visuals().weak_text_color()));
}

fn weak(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(ui.visuals().weak_text_color()));
}

fn status_dot(ui: &mut egui::Ui, color: Color32) {
    let (r, _) = ui.allocate_exact_size(Vec2::splat(12.0), egui::Sense::hover());
    ui.painter().circle_filled(r.center(), 5.0, color);
}

fn orientation_label(o: Orientation) -> &'static str {
    match o {
        Orientation::Portrait => "Portrait",
        Orientation::ReversePortrait => "Portrait, upside down",
        Orientation::Landscape => "Landscape",
        Orientation::ReverseLandscape => "Landscape, flipped",
    }
}

/// The background dashboard's log: it writes it next to itself, which is next to this program
/// when installed, else in the folder `scripts/autostart.ps1` installs to.
fn log_path() -> PathBuf {
    const NAME: &str = "turing-screen-bg.log";
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(NAME)));
    let installed = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs").join("turing-screen").join(NAME));
    [here.clone(), installed]
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
        .or(here)
        .unwrap_or_else(|| PathBuf::from(NAME))
}

/// The last `max` bytes of a file, as whole lines.
fn read_tail(path: &Path, max: u64) -> std::io::Result<Vec<String>> {
    let mut f = std::fs::File::open(path)?;
    let start = f.metadata()?.len().saturating_sub(max);
    f.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&bytes).lines().map(str::to_string).collect();
    if start > 0 && !lines.is_empty() {
        // Cut in the middle.
        lines.remove(0);
    }
    Ok(lines)
}

/// A log line about a freeze, a recovery or a connection.
fn is_freeze(line: &str) -> bool {
    ["Screen unavailable", "locked up", "Screen connected", "The writes before the failure", "last error"]
        .iter()
        .any(|w| line.contains(w))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_at_spaces_and_splits_long_words() {
        let text = "Stressing COM3 with 16x4 bitmaps (128 bytes each), 1 ms gaps";
        let rows: Vec<&str> = wrap(text, 20).into_iter().map(|r| &text[r]).collect();
        assert_eq!(rows, ["Stressing COM3 with", "16x4 bitmaps (128", "bytes each), 1 ms", "gaps"]);
        let long = "C:\\Users\\someone\\AppData\\Local\\Temp\\turing-screen-simulation.png";
        let rows = wrap(long, 16);
        assert!(rows.iter().all(|r| long[r.clone()].chars().count() <= 16));
        assert_eq!(rows.iter().map(|r| &long[r.clone()]).collect::<String>(), long);
        let (empty, short) = (wrap("", 20), wrap("short", 20));
        assert_eq!((empty.len(), empty[0].clone()), (1, 0..0));
        assert_eq!((short.len(), short[0].clone()), (1, 0..5));
        // Characters, not bytes.
        assert_eq!(wrap("59 °C 59 °C 59 °C", 16).len(), 2);
    }
}
