//! Settings window for the Turing Smart Screen dashboard.
//!
//! The Design and Screen tabs show the dashboard as the chosen settings would draw it,
//! rendered by the dashboard's own code from this PC's sensors, and save the settings to the
//! file a running dashboard follows (see `turing_screen::settings`). The Advanced tab has the
//! command line's tools; the ones that need the screen pause a running dashboard first.

#![windows_subsystem = "windows"]

mod advanced;
mod dialog;

use advanced::{Advanced, DashState};
use clap::Parser;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use turing_screen::canvas::{Canvas, Fonts, Rgb};
use turing_screen::dashboard::{self, DESIGNS, Dashboard, Design, DesignInfo, HEIGHT, WIDTH};
use turing_screen::frame::Frame;
use turing_screen::link::ExitAction;
use turing_screen::protocol::Orientation;
use turing_screen::replug;
use turing_screen::sensors::fps::Fps;
use turing_screen::sensors::{Sensors, Snapshot, win};
use turing_screen::settings::{self, Settings};
use turing_screen::theme::{THEMES, Theme};

/// The scheduled task that `scripts/autostart.ps1` sets up.
const TASK: &str = "Turing Screen Dashboard";
/// Size of the design miniatures, in points.
const THUMB: Vec2 = Vec2::new(72.0, 108.0);

#[derive(Parser)]
#[command(name = "turing-screen-settings", version, about = "Settings for the Turing Smart Screen dashboard")]
struct Cli {
    /// Settings file [default: %APPDATA%\turing-screen\settings.toml].
    #[arg(long, value_name = "FILE")]
    settings: Option<PathBuf>,
}

fn main() -> eframe::Result {
    // The administrator half of installing or removing the replug helper: `replug::install`
    // and `replug::uninstall` start this executable again with these arguments, elevated.
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let [command, option] = args.as_slice()
        && command == "replug"
    {
        let result = match option.as_str() {
            "--install" => replug::install().map(drop),
            "--uninstall" => replug::uninstall(),
            _ => Err(anyhow::anyhow!("unknown option {option}")),
        };
        std::process::exit(i32::from(result.is_err()));
    }

    let path = Cli::try_parse().ok().and_then(|c| c.settings).or_else(settings::path);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Turing Screen Settings")
            .with_inner_size([920.0, 760.0])
            .with_min_inner_size([800.0, 640.0])
            .with_icon(icon()),
        ..Default::default()
    };
    eframe::run_native(
        "turing-screen-settings",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, path)?))),
    )
}

struct Message {
    text: String,
    error: bool,
    at: Instant,
}

impl Message {
    fn info(text: impl Into<String>) -> Option<Self> {
        Some(Self { text: text.into(), error: false, at: Instant::now() })
    }

    fn error(text: impl Into<String>) -> Option<Self> {
        Some(Self { text: text.into(), error: true, at: Instant::now() })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Design,
    Screen,
    Advanced,
}

struct App {
    path: Option<PathBuf>,
    watch: Option<settings::Watch>,
    /// What the settings file holds (the defaults when there is none).
    saved: Settings,
    /// What the controls show.
    edit: Settings,
    dash: Dashboard,
    /// Newest sensor sample from the sampling thread, and the one before it was taken.
    snapshot: Arc<Mutex<Option<Snapshot>>>,
    latest: Option<Snapshot>,
    sample_ms: Arc<AtomicU64>,
    texture: egui::TextureHandle,
    /// Whether the preview is drawn at a whole multiple of the panel's pixels.
    crisp: bool,
    last_render: Instant,
    /// One miniature per design, in the order of `DESIGNS`.
    thumbs: Vec<egui::TextureHandle>,
    next_thumbs: Instant,
    message: Option<Message>,
    next_poll: Instant,
    tab: Tab,
    adv: Advanced,
    save_dialog: Option<Receiver<Option<PathBuf>>>,
    /// When the window opened: the clock of the Gaming preview's made-up game.
    opened: Instant,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, path: Option<PathBuf>) -> anyhow::Result<Self> {
        let mut message = None;
        let saved = match path.as_deref().map(Settings::load_from) {
            Some(Ok(Some(s))) => s,
            Some(Ok(None)) => Settings::default(),
            Some(Err(e)) => {
                message = Message::error(format!("{e:#}. Showing the defaults."));
                Settings::default()
            }
            None => {
                message = Message::error("APPDATA is not set, so the settings cannot be saved.");
                Settings::default()
            }
        };
        let snapshot = Arc::new(Mutex::new(None));
        let sample_ms = Arc::new(AtomicU64::new(saved.sample_ms));
        start_sampler(cc.egui_ctx.clone(), Arc::clone(&snapshot), Arc::clone(&sample_ms));
        let blank = egui::ColorImage::filled([usize::from(WIDTH), usize::from(HEIGHT)], Color32::BLACK);
        let thumbs = DESIGNS
            .iter()
            .map(|d| cc.egui_ctx.load_texture(format!("design-{}", d.name), blank.clone(), thumb_filter()))
            .collect();
        Ok(Self {
            watch: path.clone().map(settings::Watch::new),
            path,
            dash: Dashboard::new(Fonts::system()?, saved.design(), saved.theme()),
            adv: Advanced::new(cc.egui_ctx.clone(), saved.brightness),
            edit: saved.clone(),
            saved,
            snapshot,
            latest: None,
            sample_ms,
            texture: cc.egui_ctx.load_texture("preview", blank, egui::TextureOptions::NEAREST),
            crisp: true,
            // Due at once, so the first frame already shows the preview.
            last_render: Instant::now().checked_sub(Duration::from_secs(1)).unwrap_or_else(Instant::now),
            thumbs,
            next_thumbs: Instant::now(),
            message,
            next_poll: Instant::now(),
            tab: Tab::Design,
            save_dialog: None,
            opened: Instant::now(),
        })
    }

    /// Once a second: changes made to the file elsewhere, and messages that have had their time.
    fn poll(&mut self) {
        let now = Instant::now();
        if now < self.next_poll {
            return;
        }
        self.next_poll = now + Duration::from_secs(1);
        if let Some(watch) = self.watch.as_mut()
            && watch.changed()
            && let Ok(Some(file)) = Settings::load_from(watch.path())
        {
            if self.edit == self.saved {
                self.edit = file.clone();
            }
            self.saved = file;
        }
        if self.message.as_ref().is_some_and(|m| !m.error && m.at.elapsed() > Duration::from_secs(8)) {
            self.message = None;
        }
    }

    /// Feeds the newest sensor sample to the dashboard.
    fn take_sample(&mut self) {
        self.sample_ms.store(self.edit.sample_ms, Ordering::Relaxed);
        if let Some(mut s) = self.snapshot.lock().unwrap().take() {
            // The window measures no frame rate (the dashboard does), so the Gaming preview
            // shows a made-up game.
            if s.fps == Fps::Off {
                s.fps = dashboard::demo_fps(self.opened.elapsed().as_secs_f32());
            }
            self.dash.update(&s);
            self.latest = Some(s);
        }
    }

    /// Renders the next preview frame when it is due, at the chosen frame rate.
    fn render(&mut self, ctx: &egui::Context) {
        let (design, theme) = (self.edit.design(), self.edit.theme());
        if self.dash.design() != design {
            self.dash.set_design(design);
        }
        if self.dash.theme() != theme {
            self.dash.set_theme(theme);
        }
        let frame_time = Duration::from_secs_f64(1.0 / f64::from(self.edit.fps.clamp(1, 60)));
        let since = self.last_render.elapsed();
        if since >= frame_time {
            self.dash.animate(since.as_secs_f32().min(0.5));
            self.last_render = Instant::now();
            let frame = self.dash.render(&win::local_time());
            let filter = if self.crisp { egui::TextureOptions::NEAREST } else { egui::TextureOptions::LINEAR };
            self.texture.set(to_image(&frame), filter);
        }
        ctx.request_repaint_after(frame_time.saturating_sub(self.last_render.elapsed()));
    }

    /// Redraws the design miniatures every two seconds, or at once after a change.
    fn render_thumbs(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        if now >= self.next_thumbs {
            self.next_thumbs = now + Duration::from_secs(2);
            let t = win::local_time();
            for (texture, d) in self.thumbs.iter_mut().zip(DESIGNS) {
                let frame = self.dash.render_as(d.design, self.edit.theme_for(d.design), &t);
                texture.set(to_image(&frame), thumb_filter());
            }
        }
        ctx.request_repaint_after(self.next_thumbs.saturating_duration_since(now));
    }

    fn apply(&mut self) {
        let Some(path) = &self.path else {
            self.message = Message::error("APPDATA is not set, so the settings cannot be saved.");
            return;
        };
        self.message = match self.edit.save_to(path) {
            Ok(()) => {
                self.saved = self.edit.clone();
                match self.adv.dash_state() {
                    DashState::Running => Message::info("Saved. The screen changes within a second."),
                    DashState::Pausing | DashState::Paused => Message::info("Saved. The dashboard uses them when it resumes."),
                    DashState::NotRunning => Message::info("Saved. The dashboard uses these settings when it starts."),
                }
            }
            Err(e) => Message::error(format!("{e:#}")),
        };
    }

    fn start_dashboard(&mut self) {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        // It would start paused while this window holds the screen.
        self.adv.resume();
        let result = std::process::Command::new("schtasks.exe")
            .args(["/Run", "/TN", TASK])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        self.message = match result {
            Ok(out) if out.status.success() => {
                self.adv.check_soon();
                Message::info("Starting the dashboard...")
            }
            Ok(_) => Message::error("The dashboard is not set up to start at sign-in: run scripts\\autostart.ps1 once."),
            Err(e) => Message::error(format!("Starting the dashboard: {e}")),
        };
    }

    /// Writes the current design, as the screen would show it, to a PNG.
    fn save_picture(&mut self, path: &Path) {
        self.dash.render(&win::local_time());
        self.message = match self.dash.canvas().to_image().save(path) {
            Ok(()) => Message::info(format!("Saved {}", path.display())),
            Err(e) => Message::error(format!("Saving {}: {e}", path.display())),
        };
    }

    fn tabs(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            for (tab, label) in [(Tab::Design, "Design"), (Tab::Screen, "Screen"), (Tab::Advanced, "Advanced")] {
                let button = egui::Button::selectable(self.tab == tab, RichText::new(label).size(15.0)).min_size(Vec2::new(100.0, 30.0));
                if ui.add(button).clicked() {
                    self.tab = tab;
                }
            }
        });
        ui.add_space(4.0);
    }

    fn design_controls(&mut self, ui: &mut egui::Ui) {
        ui.add_space(8.0);
        ui.heading("Design");
        ui.add_space(6.0);
        let current = self.edit.design();
        let mut picked = None;
        egui::Grid::new("designs").spacing([8.0, 8.0]).show(ui, |ui| {
            for (i, (d, thumb)) in DESIGNS.iter().zip(&self.thumbs).enumerate() {
                if design_card(ui, thumb, d, d.design == current).clicked() {
                    picked = Some(d.design);
                }
                if i % 3 == 2 {
                    ui.end_row();
                }
            }
        });
        if let Some(d) = picked {
            self.edit.design = d.name().to_string();
        }
        let current = self.edit.design();
        ui.add_space(6.0);
        ui.label(RichText::new(current.info().summary).color(ui.visuals().weak_text_color()));
        if current == Design::Gaming {
            note(
                ui,
                "The preview shows a made-up game. The screen shows this design while a game is in front \
                 on your main screen (one that draws non-stop and fills the screen, or that Windows knows \
                 as a game), and the Classic design in its own theme the rest of the time.",
            );
        }

        section(ui, &format!("Theme for {}", current.label()));
        let selected = self.edit.theme_for(current);
        let mut chosen = None;
        egui::Grid::new("themes").num_columns(2).spacing([8.0, 6.0]).show(ui, |ui| {
            for (i, t) in THEMES.iter().enumerate() {
                if theme_chip(ui, t, *t == selected).clicked() {
                    chosen = Some(*t);
                }
                if i % 2 == 1 {
                    ui.end_row();
                }
            }
        });
        if let Some(t) = chosen {
            self.edit.set_theme(current, t);
            self.next_thumbs = Instant::now();
        }
        note(ui, "Each design keeps its own theme.");
        ui.add_space(8.0);
    }

    fn screen_controls(&mut self, ui: &mut egui::Ui) {
        let e = &mut self.edit;
        section(ui, "Screen");
        egui::Grid::new("screen").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
            ui.label("Brightness");
            ui.add(egui::Slider::new(&mut e.brightness, 0..=100).suffix(" %"));
            ui.end_row();
            ui.label("Mounted");
            ui.horizontal(|ui| {
                ui.radio_value(&mut e.orientation, Orientation::Portrait, "Upright");
                ui.radio_value(&mut e.orientation, Orientation::ReversePortrait, "Upside down");
            });
            ui.end_row();
            ui.label("Animation").on_hover_text(
                "Frames drawn per second. Only the parts that change are sent, so more frames \
                 smooth the gauges without resending the rest.",
            );
            ui.add(egui::Slider::new(&mut e.fps, 1..=60).suffix(" fps"));
            ui.end_row();
            ui.label("Sensors every");
            ui.add(egui::Slider::new(&mut e.sample_ms, 100..=10_000).logarithmic(true).suffix(" ms"));
            ui.end_row();
        });

        section(ui, "Behavior");
        egui::Grid::new("behavior").num_columns(2).spacing([14.0, 10.0]).show(ui, |ui| {
            ui.label("On exit and sleep")
                .on_hover_text("What the screen does when the dashboard stops, and when the PC sleeps or shuts down");
            egui::ComboBox::from_id_salt("on-exit")
                .width(200.0)
                .selected_text(exit_label(e.on_exit))
                .show_ui(ui, |ui| {
                    for action in [ExitAction::Dim, ExitAction::Keep, ExitAction::Off] {
                        ui.selectable_value(&mut e.on_exit, action, exit_label(action));
                    }
                });
            ui.end_row();
            ui.label("Freezes");
            ui.checkbox(&mut e.replug, "Recover automatically");
            ui.end_row();
        });
        if e.on_exit == ExitAction::Off {
            ui.add_space(4.0);
            ui.label(
                RichText::new("On the test unit the screen stopped answering after the screen-off command, until it was replugged.")
                    .size(12.0)
                    .color(ui.visuals().warn_fg_color),
            );
        }
        note(ui, "Recovering power-cycles the screen's USB port when it stops responding, as if it had been replugged.");
        ui.add_space(8.0);
    }

    fn actions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let state = self.adv.dash_state();
            let (dot, text) = match state {
                DashState::Running => (Color32::from_rgb(64, 200, 96), "Dashboard running"),
                DashState::Pausing => (Color32::from_rgb(232, 168, 56), "Pausing the dashboard..."),
                DashState::Paused => (Color32::from_rgb(232, 168, 56), "Dashboard paused for the screen tools"),
                DashState::NotRunning => (Color32::from_gray(128), "Dashboard not running"),
            };
            let (r, _) = ui.allocate_exact_size(Vec2::splat(12.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 5.0, dot);
            ui.label(text);
            match state {
                DashState::NotRunning => {
                    let start = ui
                        .add_enabled(!self.adv.screen_busy(), egui::Button::new("Start"))
                        .on_hover_text(format!("Runs the \"{TASK}\" scheduled task"))
                        .on_disabled_hover_text("Wait for the tool to finish");
                    if start.clicked() {
                        self.start_dashboard();
                    }
                }
                DashState::Pausing | DashState::Paused => {
                    let resume = ui
                        .add_enabled(!self.adv.screen_busy(), egui::Button::new("Resume"))
                        .on_hover_text("Let the dashboard draw on the screen again")
                        .on_disabled_hover_text("Wait for the tool to finish");
                    if resume.clicked() {
                        self.adv.resume();
                    }
                }
                DashState::Running => {}
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let dirty = self.edit != self.saved;
                let apply = egui::Button::new(RichText::new("Apply").strong()).min_size(Vec2::new(88.0, 28.0));
                if ui
                    .add_enabled(dirty, apply)
                    .on_hover_text("Save the settings (Ctrl+S). A running dashboard applies them within a second.")
                    .clicked()
                {
                    self.apply();
                }
                if ui.add_enabled(dirty, egui::Button::new("Revert").min_size(Vec2::new(0.0, 28.0))).clicked() {
                    self.edit = self.saved.clone();
                    self.next_thumbs = Instant::now();
                }
                let defaults = egui::Button::new("Defaults").min_size(Vec2::new(0.0, 28.0));
                if ui.add_enabled(self.edit != Settings::default(), defaults).clicked() {
                    self.edit = Settings::default();
                    self.next_thumbs = Instant::now();
                }
                ui.add_space(8.0);
                if let Some(m) = &self.message {
                    let color = if m.error { ui.visuals().error_fg_color } else { ui.visuals().weak_text_color() };
                    ui.label(RichText::new(&m.text).color(color));
                } else if dirty {
                    ui.label(RichText::new("Unsaved changes").color(ui.visuals().warn_fg_color));
                }
            });
        });
    }

    fn preview(&mut self, ui: &mut egui::Ui) {
        let avail = ui.available_rect_before_wrap();
        let ppp = ui.ctx().pixels_per_point();
        let (w, h) = (f32::from(WIDTH), f32::from(HEIGHT));
        let bezel = 14.0;
        let caption = 44.0;
        // Panel pixels to screen pixels: a whole number when it fits, so the preview stays sharp.
        let fit = ((avail.width() - 2.0 * bezel) * ppp / w).min((avail.height() - 2.0 * bezel - caption) * ppp / h);
        let scale = if fit >= 1.0 { fit.floor() } else { fit.max(0.2) };
        self.crisp = fit >= 1.0;
        let size = Vec2::new(w, h) * scale / ppp;
        let center = Pos2::new(avail.center().x, avail.min.y + (avail.height() - caption) / 2.0);
        let snap = |v: f32| (v * ppp).round() / ppp;
        let screen = Rect::from_min_size(Pos2::new(snap(center.x - size.x / 2.0), snap(center.y - size.y / 2.0)), size);

        let p = ui.painter();
        let case = screen.expand(bezel);
        p.rect_filled(case, 18.0, Color32::from_rgb(12, 13, 15));
        p.rect_stroke(case, 18.0, Stroke::new(1.0, Color32::from_gray(58)), StrokeKind::Inside);
        // The backlight scales light linearly; pixel values are gamma-encoded.
        let light = (f32::from(self.edit.brightness) / 100.0).powf(1.0 / 2.2);
        let tint = Color32::from_gray((light * 255.0).round() as u8);
        p.image(self.texture.id(), screen, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);

        let mut text = format!(
            "{} design, {} theme, live from this PC's sensors",
            self.edit.design().label(),
            self.edit.theme().label
        );
        if self.edit.brightness == 0 {
            text.push_str(" (backlight off)");
        }
        p.text(
            Pos2::new(center.x, case.max.y + 20.0),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(13.0),
            ui.visuals().weak_text_color(),
        );
        ui.allocate_rect(avail, Sense::hover());
        let button = Rect::from_min_size(Pos2::new(avail.max.x - 132.0, avail.min.y + 2.0), Vec2::new(128.0, 26.0));
        let save = ui
            .put(button, egui::Button::new("Save picture..."))
            .on_hover_text("Save this frame as a PNG at the screen's resolution");
        if save.clicked() && self.save_dialog.is_none() {
            let name = format!("turing-{}-{}.png", self.edit.design().name(), self.edit.theme().name);
            self.save_dialog = Some(dialog::show(dialog::Kind::SavePng(name)));
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll();
        self.take_sample();
        self.adv.tick();
        if let Some(rx) = &self.save_dialog
            && let Ok(choice) = rx.try_recv()
        {
            self.save_dialog = None;
            if let Some(path) = choice {
                self.save_picture(&path);
            }
        }
        if ui.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, egui::Key::S)) && self.edit != self.saved {
            self.apply();
        }

        egui::Panel::top("tabs").show(ui, |ui| self.tabs(ui));
        egui::Panel::bottom("actions").show(ui, |ui| {
            ui.add_space(6.0);
            self.actions(ui);
            ui.add_space(6.0);
        });
        match self.tab {
            Tab::Design | Tab::Screen => {
                self.render(&ctx);
                if self.tab == Tab::Design {
                    self.render_thumbs(&ctx);
                }
                egui::Panel::left("settings").resizable(false).exact_size(344.0).show(ui, |ui| {
                    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                        if self.tab == Tab::Design {
                            self.design_controls(ui);
                        } else {
                            self.screen_controls(ui);
                        }
                    });
                });
                egui::CentralPanel::default().show(ui, |ui| self.preview(ui));
            }
            Tab::Advanced => {
                egui::CentralPanel::default().show(ui, |ui| self.adv.ui(ui, &self.edit, self.latest.as_ref()));
            }
        }
    }
}

/// One selectable design: a live miniature and its name.
fn design_card(ui: &mut egui::Ui, thumb: &egui::TextureHandle, d: &DesignInfo, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(98.0, 142.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, d.label));
    let v = ui.visuals();
    let p = ui.painter();
    if selected {
        p.rect(rect, 8.0, v.selection.bg_fill.gamma_multiply(0.35), v.selection.stroke, StrokeKind::Inside);
    } else if resp.hovered() {
        p.rect_filled(rect, 8.0, v.widgets.hovered.weak_bg_fill);
    }
    let image = Rect::from_center_size(Pos2::new(rect.center().x, rect.min.y + 10.0 + THUMB.y / 2.0), THUMB);
    p.rect_filled(image.expand(3.0), 5.0, Color32::from_rgb(12, 13, 15));
    p.image(thumb.id(), image, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    p.text(
        Pos2::new(rect.center().x, rect.max.y - 13.0),
        Align2::CENTER_CENTER,
        d.label,
        FontId::proportional(14.0),
        if selected { v.strong_text_color() } else { v.text_color() },
    );
    resp.on_hover_text(d.summary).on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// One selectable theme: a miniature of its panel colors and its name.
fn theme_chip(ui: &mut egui::Ui, t: &Theme, selected: bool) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(156.0, 32.0), Sense::click());
    resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, selected, t.label));
    let v = ui.visuals();
    let p = ui.painter();
    if selected {
        p.rect(rect, 7.0, v.selection.bg_fill.gamma_multiply(0.35), v.selection.stroke, StrokeKind::Inside);
    } else if resp.hovered() {
        p.rect_filled(rect, 7.0, v.widgets.hovered.weak_bg_fill);
    }
    let c = |c: Rgb| Color32::from_rgb(c.0, c.1, c.2);
    let swatch = Rect::from_min_size(rect.min + Vec2::new(6.0, 4.0), Vec2::new(46.0, 24.0));
    p.rect_filled(swatch, 6.0, c(t.bg));
    let panel = swatch.shrink(2.5);
    p.rect_filled(panel, 4.0, c(t.panel));
    // Two bars, like the dashboard's memory bars.
    let bar = |y: f32, fill: f32, color: Color32| {
        let track = Rect::from_min_size(Pos2::new(panel.left() + 5.0, y), Vec2::new(panel.width() - 10.0, 4.0));
        p.rect_filled(track, 2.0, c(t.track));
        p.rect_filled(Rect::from_min_size(track.min, Vec2::new(track.width() * fill, 4.0)), 2.0, color);
    };
    bar(panel.top() + 5.0, 0.7, c(t.accent));
    bar(panel.top() + 12.0, 0.45, c(t.accent2));
    p.text(
        Pos2::new(swatch.right() + 10.0, rect.center().y),
        Align2::LEFT_CENTER,
        t.label,
        FontId::proportional(14.0),
        if selected { v.strong_text_color() } else { v.text_color() },
    );
    resp.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn section(ui: &mut egui::Ui, title: &str) {
    ui.add_space(12.0);
    ui.heading(title);
    ui.add_space(6.0);
}

fn note(ui: &mut egui::Ui, text: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(text).size(12.0).color(ui.visuals().weak_text_color()));
}

fn exit_label(action: ExitAction) -> &'static str {
    match action {
        ExitAction::Dim => "Turn the backlight off",
        ExitAction::Keep => "Keep the last picture lit",
        ExitAction::Off => "Send the screen-off command",
    }
}

/// Smooth downscaling for the miniatures.
fn thumb_filter() -> egui::TextureOptions {
    egui::TextureOptions { mipmap_mode: Some(egui::TextureFilter::Linear), ..egui::TextureOptions::LINEAR }
}

/// The panel's RGB565 pixels as the panel shows them.
fn to_image(frame: &Frame) -> egui::ColorImage {
    let pixels = frame
        .pixels
        .iter()
        .map(|&p| {
            let (r, g, b) = ((p >> 11) & 31, (p >> 5) & 63, p & 31);
            Color32::from_rgb(((r << 3) | (r >> 2)) as u8, ((g << 2) | (g >> 4)) as u8, ((b << 3) | (b >> 2)) as u8)
        })
        .collect();
    egui::ColorImage::new([usize::from(frame.width), usize::from(frame.height)], pixels)
}

/// Samples the sensors on their own thread, so a slow reading never stalls the window.
fn start_sampler(ctx: egui::Context, out: Arc<Mutex<Option<Snapshot>>>, period_ms: Arc<AtomicU64>) {
    std::thread::Builder::new()
        .name("sensors".into())
        .spawn(move || {
            let mut sensors = Sensors::new();
            loop {
                let started = Instant::now();
                *out.lock().unwrap() = Some(sensors.sample());
                ctx.request_repaint();
                // Short naps, so a shorter period applies at once.
                while started.elapsed() < Duration::from_millis(period_ms.load(Ordering::Relaxed).max(100)) {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        })
        .expect("spawning the sensor thread");
}

/// The window icon: a gauge in the default theme's colors.
fn icon() -> egui::IconData {
    let t = Theme::default();
    let mut cv = Canvas::new(64, 64, Rgb(0, 0, 0));
    cv.rounded_rect(2.0, 2.0, 60.0, 60.0, 14.0, t.panel);
    cv.arc(32.0, 35.0, 21.0, 7.0, 225.0, 270.0, t.track, true);
    cv.arc(32.0, 35.0, 21.0, 7.0, 225.0, 175.0, t.accent, true);
    let rgba = cv
        .to_image()
        .pixels()
        .flat_map(|px| {
            let [r, g, b] = px.0;
            [r, g, b, if (r, g, b) == (0, 0, 0) { 0 } else { 255 }]
        })
        .collect();
    egui::IconData { rgba, width: 64, height: 64 }
}
