// No console window in release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod audio;
mod net;
mod pitch;
mod proto;
mod soundboard;
mod vcable;

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Color32, RichText};

use audio::AudioShared;
use net::Net;
use soundboard::Board;

const GREEN: Color32 = Color32::from_rgb(80, 200, 120);
const RED: Color32 = Color32::from_rgb(200, 60, 60);
const ORANGE: Color32 = Color32::from_rgb(230, 160, 50);

fn main() -> eframe::Result<()> {
    // Elevated helper mode (virtual mic setup), started by the GUI via a UAC prompt.
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a.starts_with("--")) {
        std::process::exit(vcable::elevated_main(&args));
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("ChudMic")
            .with_inner_size([380.0, 660.0])
            .with_min_inner_size([320.0, 420.0]),
        ..Default::default()
    };
    eframe::run_native(
        "ChudMic",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

// ---------- settings, stored in %APPDATA%\ChudMic\settings.txt ----------

struct Settings {
    volume: f32,
    pitch: f32,
    hear_myself: bool,
    hear_sounds: bool,
    sfx_volume: f32,
}

fn settings_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("ChudMic").join("settings.txt")
}

fn load_settings() -> Settings {
    let mut s = Settings {
        volume: 100.0,
        pitch: 0.0,
        hear_myself: false,
        hear_sounds: true,
        sfx_volume: 100.0,
    };
    if let Ok(text) = std::fs::read_to_string(settings_path()) {
        for line in text.lines() {
            if let Some((k, v)) = line.split_once('=') {
                match k.trim() {
                    "volume" => s.volume = v.trim().parse().unwrap_or(100.0f32).clamp(0.0, 200.0),
                    "pitch" => {
                        s.pitch = (v.trim().parse().unwrap_or(0.0f32) * 2.0)
                            .round()
                            .clamp(-12.0, 12.0)
                            / 2.0
                    }
                    "hear_myself" => s.hear_myself = v.trim() == "1",
                    "hear_sounds" => s.hear_sounds = v.trim() == "1",
                    "sfx_volume" => {
                        s.sfx_volume = v.trim().parse().unwrap_or(100.0f32).clamp(0.0, 200.0)
                    }
                    _ => {}
                }
            }
        }
    }
    s
}

fn save_settings(s: &Settings) {
    let path = settings_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let text = format!(
        "volume={}\npitch={}\nhear_myself={}\nhear_sounds={}\nsfx_volume={}\n",
        s.volume.round(),
        s.pitch,
        s.hear_myself as u8,
        s.hear_sounds as u8,
        s.sfx_volume.round()
    );
    let _ = std::fs::write(path, text);
}

// ---------- QR code ----------

fn qr_image(text: &str) -> Option<egui::ColorImage> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let w = code.width();
    let quiet = 4;
    let size = w + quiet * 2;
    let colors = code.to_colors();
    let mut img = egui::ColorImage::new([size, size], Color32::WHITE);
    for y in 0..w {
        for x in 0..w {
            if matches!(colors[y * w + x], qrcode::Color::Dark) {
                img.pixels[(y + quiet) * size + x + quiet] = Color32::BLACK;
            }
        }
    }
    Some(img)
}

// ---------- app ----------

/// Result of the background virtual-mic setup: None while running.
type SetupJob = Arc<Mutex<Option<Result<String, String>>>>;

struct App {
    audio: Arc<AudioShared>,
    monitor: Arc<AudioShared>,
    net: Net,
    stream: Option<cpal::Stream>,
    monitor_stream: Option<cpal::Stream>,
    monitor_err: Option<String>,
    cable_ok: bool,
    mic_named: bool,
    device_checked: Instant,
    setup: Option<SetupJob>,
    setup_msg: Option<Result<String, String>>,
    board: Arc<Board>,
    /// Errors from the background "add sounds" job: None while running.
    adding: Option<Arc<Mutex<Option<Vec<String>>>>>,
    add_errors: Vec<String>,
    renaming: Option<(u32, String)>,
    settings: Settings,
    save_at: Option<Instant>,
    muted: bool,
    level: f32,
    ip: Option<Ipv4Addr>,
    ip_checked: Option<Instant>,
    qr: Option<egui::TextureHandle>,
}

impl App {
    fn new(_cc: &eframe::CreationContext<'_>) -> Self {
        let settings = load_settings();
        let audio = AudioShared::new(settings.volume / 100.0);
        let monitor = AudioShared::new(settings.volume / 100.0);
        monitor.lock().enabled = false;
        let board = Board::load([audio.clone(), monitor.clone()], settings.hear_sounds);
        let net = Net::start(audio.clone(), monitor.clone(), board.clone());
        let mut app = App {
            audio,
            monitor,
            net,
            stream: None,
            monitor_stream: None,
            monitor_err: None,
            cable_ok: false,
            mic_named: false,
            device_checked: Instant::now(),
            setup: None,
            setup_msg: None,
            board,
            adding: None,
            add_errors: Vec::new(),
            renaming: None,
            settings,
            save_at: None,
            muted: false,
            level: 0.0,
            ip: None,
            ip_checked: None,
            qr: None,
        };
        app.check_devices();
        app.update_monitor();
        app
    }

    /// Look for the virtual cable and (re)open the output into it.
    fn check_devices(&mut self) {
        self.device_checked = Instant::now();
        self.cable_ok = audio::cable_installed();
        self.mic_named = self.cable_ok && audio::mic_is_named();
        self.stream = None;
        if self.cable_ok {
            if let Ok((stream, _)) = audio::start_cable_output(self.audio.clone()) {
                self.stream = Some(stream);
            }
        }
    }

    /// Open or close the speakers stream: it is needed for "Hear myself"
    /// (your voice) and/or "Hear sounds" (the soundboard).
    fn update_monitor(&mut self) {
        let need = self.settings.hear_myself || self.settings.hear_sounds;
        self.monitor_err = None;
        self.monitor.clear();
        if !need {
            self.monitor_stream = None;
        } else if self.monitor_stream.is_none() {
            match audio::start_monitor_output(self.monitor.clone()) {
                Ok((stream, _)) => self.monitor_stream = Some(stream),
                Err(e) => self.monitor_err = Some(e),
            }
        }
        self.monitor.lock().enabled = self.settings.hear_myself && self.monitor_stream.is_some();
        self.board.hear.store(
            self.settings.hear_sounds,
            std::sync::atomic::Ordering::Relaxed,
        );
        if !self.settings.hear_sounds {
            self.monitor.stop_sfx();
        }
    }

    /// Ask for audio files and add them to the soundboard in the background.
    fn add_sounds(&mut self) {
        let Some(files) = rfd::FileDialog::new()
            .set_title("Add sounds to the ChudMic soundboard")
            .add_filter(
                "Audio",
                &["mp3", "wav", "ogg", "flac", "m4a", "aac", "opus"],
            )
            .add_filter("All files", &["*"])
            .pick_files()
        else {
            return;
        };
        let job = Arc::new(Mutex::new(None));
        let out = job.clone();
        let board = self.board.clone();
        std::thread::spawn(move || {
            let errors: Vec<String> = files.iter().filter_map(|f| board.add(f).err()).collect();
            *out.lock().unwrap() = Some(errors);
        });
        self.adding = Some(job);
        self.add_errors.clear();
    }

    /// Run the virtual-mic setup (or rename only) in the background.
    fn start_setup(&mut self, rename_only: bool) {
        let job: SetupJob = Arc::new(Mutex::new(None));
        let out = job.clone();
        std::thread::spawn(move || {
            let result = if rename_only {
                vcable::describe_exit(vcable::run_elevated("--rename"))
            } else {
                match vcable::prepare_pack() {
                    Ok(dir) => vcable::describe_exit(vcable::run_elevated(&format!(
                        "--setup \"{}\"",
                        dir.display()
                    ))),
                    Err(e) => Err(e),
                }
            };
            *out.lock().unwrap() = Some(result);
        });
        self.setup = Some(job);
        self.setup_msg = None;
    }

    fn refresh_ip(&mut self, ctx: &egui::Context) {
        let due = self
            .ip_checked
            .map_or(true, |t| t.elapsed() > Duration::from_secs(5));
        if !due {
            return;
        }
        self.ip_checked = Some(Instant::now());
        let ip = net::local_ipv4();
        if ip != self.ip || self.qr.is_none() {
            self.ip = ip;
            self.qr = ip.and_then(|ip| {
                let text = format!(
                    "CHUDMIC|1|{}|{}|{}",
                    ip,
                    proto::SESSION_PORT,
                    self.net.pc_name
                );
                qr_image(&text)
                    .map(|img| ctx.load_texture("qr", img, egui::TextureOptions::NEAREST))
            });
        }
    }
}

fn big_button(ui: &mut egui::Ui, text: &str, fill: Option<Color32>) -> bool {
    let mut b = egui::Button::new(RichText::new(text).size(18.0));
    if let Some(c) = fill {
        b = b.fill(c);
    }
    ui.add_sized([ui.available_width(), 40.0], b).clicked()
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(50));
        self.refresh_ip(ctx);

        // Push GUI controls to the audio thread, read the level meter.
        {
            let mut b = self.audio.lock();
            b.volume = self.settings.volume / 100.0;
            b.muted = self.muted;
            b.pitch = self.settings.pitch;
            self.level = b.level.max(self.level * 0.85);
            b.level = 0.0;
        }
        {
            let mut m = self.monitor.lock();
            m.volume = self.settings.volume / 100.0;
            m.muted = self.muted;
            m.sfx_volume = self.settings.sfx_volume / 100.0;
        }
        self.audio.lock().sfx_volume = self.settings.sfx_volume / 100.0;
        // Finished adding sounds?
        let added = self.adding.as_ref().and_then(|j| j.lock().unwrap().take());
        if let Some(errors) = added {
            self.adding = None;
            self.add_errors = errors;
        }
        // Finished setup?
        let finished = self.setup.as_ref().and_then(|j| j.lock().unwrap().take());
        if let Some(result) = finished {
            self.setup = None;
            self.setup_msg = Some(result);
            self.check_devices();
        }
        // Re-check for the virtual cable now and then until it shows up.
        if !self.cable_ok
            && self.setup.is_none()
            && self.device_checked.elapsed() > Duration::from_secs(5)
        {
            self.check_devices();
        }
        let (session, phones) = {
            let mut st = self.net.state();
            st.pc_muted = self.muted;
            (st.session.clone(), st.phones())
        };

        if self.save_at.is_some_and(|t| Instant::now() >= t) {
            self.save_at = None;
            save_settings(&self.settings);
        }

        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.heading("ChudMic");
                ui.weak("Your phone as a Wi-Fi microphone");
                ui.add_space(6.0);
                for e in &self.net.errors {
                    ui.colored_label(ORANGE, e);
                }
                ui.separator();

                // ----- connection -----
                match &session {
                    Some(s) => {
                        ui.label(
                            RichText::new(format!("Connected to {}", s.name))
                                .color(GREEN)
                                .size(16.0),
                        );
                        ui.weak(s.addr.ip().to_string());
                        if s.phone_muted {
                            ui.colored_label(ORANGE, "The phone has muted its mic");
                        }
                        ui.add_space(4.0);
                        if big_button(ui, "Disconnect", None) {
                            self.net.disconnect();
                        }
                    }
                    None => {
                        ui.label(RichText::new("Not connected").size(16.0));
                        ui.add_space(4.0);
                        ui.label("Phones on this Wi-Fi:");
                        if phones.is_empty() {
                            ui.weak("None found yet. Open ChudMic on your phone.");
                        }
                        for p in &phones {
                            ui.horizontal(|ui| {
                                if ui.button("Connect").clicked() {
                                    self.net.request_connect(p.ip);
                                }
                                ui.label(&p.name);
                                ui.weak(p.ip.to_string());
                            });
                        }
                    }
                }
                ui.separator();

                // ----- mute + volume -----
                let (label, fill) = if self.muted {
                    ("Unmute", Some(RED))
                } else {
                    ("Mute", None)
                };
                if big_button(ui, label, fill) {
                    self.muted = !self.muted;
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.label("Volume");
                    let r = ui.add(
                        egui::Slider::new(&mut self.settings.volume, 0.0..=200.0)
                            .suffix("%")
                            .integer(),
                    );
                    if r.changed() {
                        self.save_at = Some(Instant::now() + Duration::from_millis(600));
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Pitch");
                    let r = ui
                        .add(
                            egui::Slider::new(&mut self.settings.pitch, -6.0..=6.0)
                                .step_by(0.5)
                                .custom_formatter(|v, _| {
                                    if v == 0.0 {
                                        "0 (off)".to_string()
                                    } else {
                                        format!("{v:+} st")
                                    }
                                }),
                        )
                        .on_hover_text(
                            "Shift your voice up or down. Adds about 50 ms of delay when not 0.",
                        );
                    if r.changed() {
                        self.save_at = Some(Instant::now() + Duration::from_millis(600));
                    }
                    if self.settings.pitch != 0.0 && ui.small_button("Reset").clicked() {
                        self.settings.pitch = 0.0;
                        self.save_at = Some(Instant::now() + Duration::from_millis(600));
                    }
                });
                ui.add(egui::ProgressBar::new(self.level.sqrt().min(1.0)));
                ui.separator();

                // ----- virtual microphone -----
                ui.label(RichText::new("Microphone for Windows & apps").strong());
                if self.setup.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Setting up... click Yes on the Windows prompt.");
                    });
                } else if !self.cable_ok {
                    ui.colored_label(ORANGE, "The ChudMic microphone isn't set up yet.");
                    if big_button(
                        ui,
                        "Set up ChudMic microphone",
                        Some(Color32::from_rgb(40, 110, 70)),
                    ) {
                        self.start_setup(false);
                    }
                    ui.weak("One time only. Windows will ask for admin permission.");
                } else if self.mic_named {
                    ui.colored_label(
                        GREEN,
                        "Ready: choose \"ChudMic\" as your microphone in Discord, OBS, games...",
                    );
                } else {
                    ui.colored_label(
                        GREEN,
                        "Ready: the mic currently shows up as \"CABLE Output\".",
                    );
                    if ui.button("Rename it to \"ChudMic\"").clicked() {
                        self.start_setup(true);
                    }
                }
                match &self.setup_msg {
                    Some(Ok(m)) => {
                        ui.colored_label(GREEN, m);
                        ui.horizontal_wrapped(|ui| {
                            ui.weak("If your PC sound went quiet, pick your speakers again in");
                            if ui.link("Sound settings").clicked() {
                                vcable::open("ms-settings:sound");
                            }
                        });
                    }
                    Some(Err(e)) => {
                        ui.colored_label(RED, e);
                    }
                    None => {}
                }
                ui.add_space(4.0);
                let mut hear = self.settings.hear_myself;
                if ui
                    .checkbox(&mut hear, "Hear myself (play the mic on my speakers)")
                    .changed()
                {
                    self.settings.hear_myself = hear;
                    self.update_monitor();
                    save_settings(&self.settings);
                }
                if let Some(e) = &self.monitor_err {
                    ui.colored_label(ORANGE, e);
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.weak("Virtual mic driver: VB-CABLE by VB-Audio, donationware.");
                    ui.hyperlink_to("Support it at vb-cable.com", vcable::DONATE_URL);
                });

                // ----- QR -----
                if session.is_none() {
                    ui.separator();
                    ui.label("Phone not listed? Tap \"Scan QR\" in the phone app:");
                    match (&self.qr, self.ip) {
                        (Some(tex), Some(ip)) => {
                            ui.vertical_centered(|ui| {
                                ui.add(egui::Image::new(egui::load::SizedTexture::new(
                                    tex.id(),
                                    egui::vec2(200.0, 200.0),
                                )));
                                ui.weak(format!("{}:{}", ip, proto::SESSION_PORT));
                            });
                        }
                        _ => {
                            ui.colored_label(ORANGE, "No network connection found.");
                        }
                    }
                }

                // ----- soundboard -----
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Soundboard").strong().size(16.0));
                    if ui
                        .add_enabled(
                            self.adding.is_none(),
                            egui::Button::new(RichText::new(" + ").size(16.0)),
                        )
                        .on_hover_text("Add audio files")
                        .clicked()
                    {
                        self.add_sounds();
                    }
                    if ui
                        .add_enabled(self.board.playing(), egui::Button::new("Stop"))
                        .clicked()
                    {
                        self.board.stop();
                    }
                    if self.adding.is_some() {
                        ui.spinner();
                        ui.weak("Adding...");
                    }
                });
                for e in &self.add_errors {
                    ui.colored_label(RED, format!("Couldn't add {e}"));
                }
                ui.horizontal(|ui| {
                    ui.label("Sound volume");
                    let r = ui.add(
                        egui::Slider::new(&mut self.settings.sfx_volume, 0.0..=200.0)
                            .suffix("%")
                            .integer(),
                    );
                    if r.changed() {
                        self.save_at = Some(Instant::now() + Duration::from_millis(600));
                    }
                });
                let mut hear_sounds = self.settings.hear_sounds;
                if ui
                    .checkbox(&mut hear_sounds, "Hear sounds on my speakers")
                    .changed()
                {
                    self.settings.hear_sounds = hear_sounds;
                    self.update_monitor();
                    save_settings(&self.settings);
                }
                let sounds = self.board.list();
                if sounds.is_empty() {
                    ui.weak("No sounds yet. Click + to add MP3, WAV, OGG or FLAC files.");
                } else {
                    ui.weak("Click to play, right-click to rename or remove.");
                }
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    for (id, name) in &sounds {
                        let label = if name.chars().count() > 18 {
                            format!("{}...", name.chars().take(16).collect::<String>())
                        } else {
                            name.clone()
                        };
                        let r = ui
                            .add_sized([104.0, 44.0], egui::Button::new(label))
                            .on_hover_text(name);
                        if r.clicked() {
                            self.board.play(*id);
                        }
                        r.context_menu(|ui| {
                            if ui.button("Rename").clicked() {
                                self.renaming = Some((*id, name.clone()));
                                ui.close_menu();
                            }
                            if ui.button("Remove").clicked() {
                                self.board.remove(*id);
                                ui.close_menu();
                            }
                        });
                    }
                });
            });
        });

        // Rename dialog
        if let Some((id, mut name)) = self.renaming.take() {
            let mut keep = true;
            egui::Window::new("Rename sound")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    let r = ui.text_edit_singleline(&mut name);
                    r.request_focus();
                    ui.horizontal(|ui| {
                        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        if ui.button("OK").clicked() || enter {
                            self.board.rename(id, &name);
                            keep = false;
                        }
                        if ui.button("Cancel").clicked() {
                            keep = false;
                        }
                    });
                });
            if keep {
                self.renaming = Some((id, name));
            }
        }
    }
}
