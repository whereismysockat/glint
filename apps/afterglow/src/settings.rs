//! Settings window, run as `afterglow.exe --settings` in the glint look
//! ([`glint_ui::settings`]): it edits config.toml and asks the tray app to apply it.

use eframe::egui::{self, Id, RichText, Ui};
use glint_core::config::{CodecName, MAX_FPS};
use glint_core::format::human_duration;
use glint_core::geom::monitor::Output;
use glint_core::icon::icon_rgba;
use glint_core::paths::app_dir_for;
use glint_media::clip::media::{self, Com};
use glint_shell::{explorer, monitors, window};
use windows::Win32::Media::MediaFoundation::{MFVideoFormat_AV1, MFVideoFormat_HEVC};
use glint_ui::audio::AudioEditor;
use glint_ui::capture::{Recorder, held_names, key_names};
use glint_ui::naming;
use glint_ui::settings::{self as frame, Pages};
use glint_ui::updates::{self, Updater};
use glint_ui::widgets::{self, Hotkey, HotkeyState, Kind, Look, anim, ease, glide, hint, mix, row};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, SW_SHOWNORMAL};
use windows::core::{HSTRING, w};

use glint_shell::afterglow::MAIN_CLASS;

use crate::app::{AMBER, BUILD, WM_HOTKEY_PAUSE, WM_PREVIEW_NOTE, WM_RELOAD};
use crate::config::{APP, Config, Encoder, LENGTHS, MEMORY_CAPS, MIN_MEMORY_MB, NAMES, Place, default_output_dir};

pub const SETTINGS_ARG: &str = "--settings";
pub const TITLE: &str = "afterglow settings";
const REPO_URL: &str = "https://github.com/nitreojs/glint";
const FPS_PRESETS: [u32; 5] = [0, 30, 60, 120, 144];

#[derive(Clone, Copy, PartialEq)]
pub enum Page {
    General,
    Video,
    Audio,
    Output,
    Updates,
    About,
}

const PAGES: [Page; 6] = [Page::General, Page::Video, Page::Audio, Page::Output, Page::Updates, Page::About];

/// Opens the window, or brings the open one forward.
pub fn run() {
    if let Some(h) = glint_ui::window::find(TITLE) {
        return glint_ui::window::bring_forward(h);
    }
    let (cfg, error) = match Config::load() {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("couldn't read the settings, showing defaults: {e}"))),
    };
    frame::run(TITLE, app_dir_for(APP).join("settings-window.json"), icon_rgba(64, AMBER), Settings::new(cfg, error, Updater::new(BUILD, MAIN_CLASS)));
}

fn release_tray_hotkey(release: bool) {
    window::post(MAIN_CLASS, WM_HOTKEY_PAUSE, usize::from(release));
}

pub struct Settings {
    saved: Config,
    cfg: Config,
    error: Option<String>,
    keys: Recorder,
    licences: bool,
    /// The monitors as the dropdown lists them, primary first.
    screens: Vec<Screen>,
    /// The bitrate to go back to after constant quality.
    last_bitrate: u32,
    /// Windows can decode hevc: the clips can be played and trimmed here.
    plays_hevc: bool,
    /// Windows can decode av1.
    plays_av1: bool,
    audio: AudioEditor,
    /// The tray app's update status.
    updater: Updater,
    /// The memory field is open to type a cap of one's own, and what's typed there.
    custom_memory: bool,
    memory_text: String,
    /// The frame rate field is open to type one of your own, and what's typed there.
    custom_fps: bool,
    fps_text: String,
}

/// A monitor the buffer can keep: what the dropdown calls it, its number in [`Config::monitor`],
/// and what the size estimates need.
struct Screen {
    label: String,
    n: u32,
    size: (u32, u32),
    hz: f64,
}

/// The quality presets, as glint's smaller / balanced / sharper, each a constant quality (qp) and
/// encoder effort pair; balanced is the default.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Preset {
    Smaller,
    Balanced,
    Sharper,
}

impl Preset {
    const ALL: [(Preset, &'static str); 3] =
        [(Preset::Smaller, "smaller"), (Preset::Balanced, "balanced"), (Preset::Sharper, "sharper")];

    fn values(self) -> (u32, u32) {
        match self {
            Preset::Smaller => (28, 50),
            Preset::Balanced => {
                let d = Config::default();
                (d.quality, d.effort)
            }
            Preset::Sharper => (20, 100),
        }
    }

    /// The preset the settings match (with a constant quality rather than a fixed bitrate).
    fn of(cfg: &Config) -> Option<Preset> {
        match cfg.bitrate {
            0 => Self::ALL.into_iter().map(|(p, _)| p).find(|p| p.values() == (cfg.quality, cfg.effort)),
            _ => None,
        }
    }
}

/// Where "fixed bitrate" starts when there's no earlier bitrate to go back to.
const BITRATE: u32 = 15;

fn length_label(secs: u32) -> String {
    match secs {
        s if s % 60 == 0 => format!("{} min", s / 60),
        s => format!("{s} s"),
    }
}

fn memory_label(mb: u32) -> String {
    match mb {
        m if m >= 1024 && m % 1024 == 0 => format!("{} GB", m / 1024),
        m => format!("{m} MB"),
    }
}

/// The cap a typed memory field means: whole MB, at least as much as a config may hold.
fn typed_memory(text: &str) -> Option<u32> {
    text.parse().ok().filter(|&mb| mb >= MIN_MEMORY_MB)
}

/// The frame rate a typed field means: 1 to [`MAX_FPS`]; 0 is the native preset.
fn typed_fps(text: &str) -> Option<u32> {
    text.parse().ok().filter(|&fps| (1..=MAX_FPS).contains(&fps))
}

/// `bytes` as the memory cap counts them: MB (tens of them past 100) or GB.
fn size_label(bytes: f64) -> String {
    let mb = bytes / 1_048_576.0;
    if mb >= 1000.0 {
        return format!("{:.1} GB", mb / 1024.0);
    }
    let step = if mb >= 100.0 { 10.0 } else { 1.0 };
    format!("{} MB", (mb / step).round() * step)
}

/// A frame rate in an estimate: `120 fps`, `59.94 fps`.
fn fps_label(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.01 { format!("{:.0} fps", fps) } else { format!("{fps:.2} fps") }
}

/// The frame rate an estimate assumes: a bitrate fixes the size, so only constant quality follows it.
fn fps_note(cfg: &Config, hz: f64) -> String {
    if cfg.bitrate == 0 { format!(" at {}", fps_label(cfg.fps_at(hz))) } else { String::new() }
}

fn quality_word(q: u32) -> &'static str {
    match q {
        0..=14 => "near lossless",
        15..=20 => "very sharp",
        21..=24 => "sharp",
        25..=29 => "balanced",
        _ => "small files",
    }
}

fn effort_word(e: u32) -> &'static str {
    match e {
        0..=24 => "fastest",
        25..=49 => "fast",
        50..=69 => "balanced",
        _ => "best compression",
    }
}

fn place_label(place: Place) -> &'static str {
    match place {
        Place::TopLeft => "top left",
        Place::Top => "top middle",
        Place::TopRight => "top right",
        Place::BottomLeft => "bottom left",
        Place::Bottom => "bottom middle",
        Place::BottomRight => "bottom right",
    }
}

/// Presets, plus the current value when it's none of them (typed into config.toml).
fn with_current<T: Copy + PartialEq + Ord>(presets: &[T], current: T) -> Vec<T> {
    let mut v = presets.to_vec();
    if !v.contains(&current) {
        v.push(current);
        v.sort();
    }
    v
}

impl Settings {
    fn new(cfg: Config, error: Option<String>, updater: Updater) -> Settings {
        let outputs = monitors::enumerate().unwrap_or_default();
        let screen = |label: String, n: u32, o: Option<&Output>| Screen {
            label,
            n,
            size: o.map_or((1920, 1080), |o| (o.rect.w as u32, o.rect.h as u32)),
            hz: o.map_or(60.0, |o| o.refresh_hz),
        };
        let size = |o: &Output| format!("{} × {}", o.rect.w, o.rect.h);
        let primary = outputs.iter().find(|o| o.rect.contains(0, 0));
        let mut screens = vec![screen(primary.map_or("primary".into(), |o| format!("primary ({})", size(o))), 0, primary)];
        screens.extend(outputs.iter().enumerate().map(|(i, o)| screen(format!("{} · {}", i + 1, size(o)), i as u32 + 1, Some(o))));
        let last_bitrate = if cfg.bitrate > 0 { cfg.bitrate } else { BITRATE };
        let keys = Recorder::new(release_tray_hotkey);
        let (plays_hevc, plays_av1) = {
            let _com = Com::init();
            (media::has_decoder(MFVideoFormat_HEVC), media::has_decoder(MFVideoFormat_AV1))
        };
        let audio = AudioEditor::default();
        let custom_memory = !MEMORY_CAPS.contains(&cfg.max_memory_mb);
        let memory_text = cfg.max_memory_mb.to_string();
        let custom_fps = !FPS_PRESETS.contains(&cfg.fps);
        let fps_text = cfg.fps.to_string();
        Settings {
            saved: cfg.clone(),
            cfg,
            error,
            keys,
            licences: false,
            screens,
            last_bitrate,
            plays_hevc,
            plays_av1,
            audio,
            updater,
            custom_memory,
            memory_text,
            custom_fps,
            fps_text,
        }
    }

    /// The monitor the buffer keeps: the chosen one, or the primary one it falls back to.
    fn screen(&self) -> &Screen {
        self.screens.iter().find(|s| s.n == self.cfg.monitor).unwrap_or(&self.screens[0])
    }

    fn general(&mut self, ui: &mut Ui, look: &Look) {
        let t3 = look.p.t3;
        let (size, hz) = (self.screen().size, self.screen().hz);
        self.hotkey_line(ui, look);
        let lengths = with_current(&LENGTHS, self.cfg.length);
        let labels: Vec<String> = lengths.iter().map(|&l| length_label(l)).collect();
        let options: Vec<(u32, &str)> = lengths.iter().copied().zip(labels.iter().map(String::as_str)).collect();
        row(ui, look, "length", 7.0, |ui| {
            widgets::segmented(ui, look, &mut self.cfg.length, &options, None);
            let (average, busy) = self.cfg.bytes_for(self.cfg.length as f64, size, hz);
            let (least, most) = (size_label(average), size_label(busy));
            let need = if least == most { least } else { format!("{least}–{most}") };
            let at = fps_note(&self.cfg, hz);
            let cap = self.cfg.max_memory_mb as f64 * 1_048_576.0;
            let over = busy > cap;
            let text = match over {
                true => format!("≈ {need}{at}: more than the {} memory cap", memory_label(self.cfg.max_memory_mb)),
                false => format!("≈ {need}{at}"),
            };
            hint(ui, text, if over { look.p.warn } else { t3 });
        });
        row(ui, look, "notes", 3.0, |ui| {
            if let Some(place) = place_picker(ui, look, self.cfg.note_position) {
                self.cfg.note_position = place;
            }
            hint(ui, format!("{} of the recorded monitor", place_label(self.cfg.note_position)), t3);
        });
        widgets::subheading(ui, look, "at startup");
        let text = if self.cfg.launch_at_startup { "starts in the tray" } else { "only when you open it" };
        widgets::toggle_row(ui, look, "with windows", &mut self.cfg.launch_at_startup, text);
        let text = if self.cfg.buffer { "right away" } else { "waits for resume in the tray" };
        widgets::toggle_row(ui, look, "buffering", &mut self.cfg.buffer, text);
    }

    /// The save hotkey as a one-line hotkey list; a click records a new combo in its place.
    fn hotkey_line(&mut self, ui: &mut Ui, look: &Look) {
        let keys = key_names(&self.cfg.save_hotkey);
        let held = held_names();
        let listening = self.keys.listening();
        let problem = self.keys.error().cloned();
        let state = match &problem {
            Some((keys, why)) => HotkeyState::Error { keys, why },
            None if listening => HotkeyState::Listening { held: &held },
            None => HotkeyState::Idle,
        };
        if widgets::hotkeys(ui, look, &[Hotkey { action: "save", keys: &keys, state }]).is_some() {
            if listening {
                self.keys.stop();
            } else if let Err(e) = self.keys.start() {
                self.error = Some(e);
            }
        }
    }

    fn video(&mut self, ui: &mut Ui, look: &Look) {
        let p = look.p;
        row(ui, look, "monitor", 7.0, |ui| {
            let current = self.screens.iter().find(|s| s.n == self.cfg.monitor).map_or_else(
                || format!("{} (not connected)", self.cfg.monitor),
                |s| s.label.clone(),
            );
            let items: Vec<String> = self.screens.iter().map(|s| s.label.clone()).collect();
            if let Some(i) = widgets::dropdown(ui, look, &current, &items, 260.0) {
                self.cfg.monitor = self.screens[i].n;
            }
        });
        let (size, hz) = (self.screen().size, self.screen().hz);
        let labels: Vec<String> = FPS_PRESETS.iter().map(|&f| if f == 0 { "native".into() } else { f.to_string() }).collect();
        let mut options: Vec<(Option<u32>, &str)> =
            FPS_PRESETS.iter().copied().zip(labels.iter().map(String::as_str)).map(|(f, label)| (Some(f), label)).collect();
        options.push((None, "custom"));
        let preset = FPS_PRESETS.contains(&self.cfg.fps);
        let mut pick = (!self.custom_fps && preset).then_some(self.cfg.fps);
        row(ui, look, "frame rate", 7.0, |ui| {
            if widgets::segmented(ui, look, &mut pick, &options, None).changed() {
                self.custom_fps = pick.is_none();
                if let Some(f) = pick {
                    self.cfg.fps = f;
                    self.fps_text = f.to_string();
                } else if self.cfg.fps == 0 {
                    // native is a preset; a custom field starts at the monitor's rate
                    let start = hz.round().clamp(1.0, MAX_FPS as f64) as u32;
                    self.cfg.fps = start;
                    self.fps_text = start.to_string();
                } else {
                    self.fps_text = self.cfg.fps.to_string();
                }
            }
            let custom = self.custom_fps;
            widgets::reveal(ui, Id::unique("custom-fps"), custom, |ui| {
                let typed = typed_fps(&self.fps_text).is_none();
                let field = widgets::text_field(ui, look, &mut self.fps_text, "120", typed);
                if field.changed() {
                    self.fps_text.retain(|c| c.is_ascii_digit());
                    if let Some(fps) = typed_fps(&self.fps_text) {
                        self.cfg.fps = fps;
                    }
                } else if !field.has_focus() {
                    self.fps_text = self.cfg.fps.to_string();
                }
                if typed_fps(&self.fps_text).is_none() {
                    hint(ui, format!("type a whole number of fps, 1-{MAX_FPS}"), p.warn);
                }
            });
            let hz = hz.round();
            match self.cfg.fps {
                0 => hint(ui, format!("{hz} fps, the monitor's refresh rate"), p.t3),
                f if f as f64 > hz => hint(ui, format!("{hz} fps at most: the monitor refreshes no faster"), p.t3),
                _ => {}
            }
        });
        row(ui, look, "fixed frame rate", 1.0, |ui| {
            let mut fixed = self.cfg.fixed_frame_rate;
            let label = if fixed { "on" } else { "off" };
            widgets::toggle(ui, look, &mut fixed, label);
            self.cfg.fixed_frame_rate = fixed;
            let text = if fixed {
                "every frame at the frame rate is encoded"
            } else {
                "still frames are removed; motion stays at the frame rate"
            };
            hint(ui, text, p.t3);
        });
        row(ui, look, "codec", 7.0, |ui| {
            let codecs = [(CodecName::H264, "h.264"), (CodecName::Hevc, "hevc"), (CodecName::Av1, "av1")];
            widgets::segmented(ui, look, &mut self.cfg.codec, &codecs, Some(224.0));
            let text = match self.cfg.codec {
                CodecName::H264 => "plays everywhere, discord included",
                CodecName::Hevc => "smaller files, newer players only",
                CodecName::Av1 => "smallest files, newest players only",
            };
            hint(ui, text, p.t3);
            let hevc_stuck = self.cfg.codec == CodecName::Hevc && !self.plays_hevc;
            widgets::reveal(ui, Id::unique("no-hevc-decoder"), hevc_stuck, |ui| {
                hint(ui, "this pc can't play hevc: get \"hevc video extensions\" from the microsoft store", p.warn);
            });
            let av1_stuck = self.cfg.codec == CodecName::Av1 && !self.plays_av1;
            widgets::reveal(ui, Id::unique("no-av1-decoder"), av1_stuck, |ui| {
                hint(ui, "this pc can't play av1: get \"av1 video extension\" from the microsoft store", p.warn);
            });
        });
        row(ui, look, "encoder", 7.0, |ui| {
            let modes = [(Encoder::Auto, "auto"), (Encoder::Hardware, "gpu"), (Encoder::Software, "cpu")];
            widgets::segmented(ui, look, &mut self.cfg.encoder, &modes, Some(224.0));
            let text = match self.cfg.encoder {
                Encoder::Auto => "the gpu's when it can, the cpu's when not",
                Encoder::Hardware => "the gpu's encoder only",
                Encoder::Software => "the cpu's; h.264 only, uses a lot of cpu",
            };
            hint(ui, text, p.t3);
            if self.cfg.encoder == Encoder::Software && self.cfg.codec != CodecName::H264 {
                hint(ui, "cpu encoding needs h.264", p.warn);
            } else if self.cfg.encoder == Encoder::Software && self.cfg.fps != 30 {
                hint(ui, "30 fps halves the cpu load", p.t3);
            }
        });
        let current = Preset::of(&self.cfg);
        let (average, _) = self.cfg.rate(size, hz);
        let minute = size_label(average * 60.0);
        let at = fps_note(&self.cfg, hz);
        let text = match self.cfg.bitrate {
            0 => format!("≈ {minute} a minute in busy games{at}"),
            _ => format!("≈ {minute} a minute"),
        };
        let text = match current {
            Some(_) => text,
            None => format!("quality {}, effort {} · {text}", self.cfg.quality, self.cfg.effort),
        };
        if let Some(p) = widgets::preset_row(ui, look, "quality", current, &Preset::ALL, &text, |ui| self.fine_tune(ui, look)) {
            if self.cfg.bitrate > 0 {
                self.last_bitrate = self.cfg.bitrate;
                self.cfg.bitrate = 0;
            }
            (self.cfg.quality, self.cfg.effort) = p.values();
        }
        self.memory_row(ui, look);
    }

    /// The cap on the buffer: presets, or a number of MB typed in.
    fn memory_row(&mut self, ui: &mut Ui, look: &Look) {
        let p = look.p;
        let (size, hz) = (self.screen().size, self.screen().hz);
        let (average, busy) = self.cfg.rate(size, hz);
        row(ui, look, "memory", 7.0, |ui| {
            let labels: Vec<String> = MEMORY_CAPS.iter().map(|&m| memory_label(m)).collect();
            let mut options: Vec<(Option<u32>, &str)> = MEMORY_CAPS
                .iter()
                .copied()
                .zip(labels.iter().map(String::as_str))
                .map(|(m, label)| (Some(m), label))
                .collect();
            options.push((None, "custom"));
            let preset = MEMORY_CAPS.contains(&self.cfg.max_memory_mb);
            let mut pick = (!self.custom_memory && preset).then_some(self.cfg.max_memory_mb);
            if widgets::segmented(ui, look, &mut pick, &options, None).changed() {
                self.custom_memory = pick.is_none();
                if let Some(mb) = pick {
                    self.cfg.max_memory_mb = mb;
                    self.memory_text = mb.to_string();
                } else {
                    self.memory_text = self.cfg.max_memory_mb.to_string();
                }
            }
            // the chosen preset stays chosen while a field of one's own is typed in
            let custom = self.custom_memory;
            widgets::reveal(ui, Id::unique("custom-memory"), custom, |ui| {
                let typed = typed_memory(&self.memory_text).is_none();
                let field = widgets::text_field(ui, look, &mut self.memory_text, "1024", typed);
                if field.changed() {
                    self.memory_text.retain(|c| c.is_ascii_digit());
                    if let Some(mb) = typed_memory(&self.memory_text) {
                        self.cfg.max_memory_mb = mb;
                    }
                } else if !field.has_focus() {
                    // a reset or a revert shows its own cap again
                    self.memory_text = self.cfg.max_memory_mb.to_string();
                }
                if typed_memory(&self.memory_text).is_none() {
                    hint(ui, format!("type a whole number of MB, at least {MIN_MEMORY_MB}"), p.warn);
                }
            });
            let cap = self.cfg.max_memory_mb as f64 * 1_048_576.0;
            let (least, most) = (cap / busy, cap / average);
            let holds = match human_duration(least) {
                least_text if least_text == human_duration(most) => least_text,
                least_text => format!("{least_text}–{}", human_duration(most)),
            };
            let at = fps_note(&self.cfg, hz);
            if least >= self.cfg.length as f64 {
                hint(ui, format!("holds ≈ {holds}{at}"), p.t3);
            } else {
                hint(ui, format!("holds ≈ {holds}{at}: saves come out shorter than {}", length_label(self.cfg.length)), p.warn);
            }
        });
    }

    /// The fine-tune panel under quality: constant quality or a fixed bitrate, and the encoder
    /// effort both are recorded with.
    fn fine_tune(&mut self, ui: &mut Ui, look: &Look) {
        let mut fixed = self.cfg.bitrate > 0;
        let modes = [(false, "constant quality"), (true, "fixed bitrate")];
        if widgets::segmented(ui, look, &mut fixed, &modes, None).changed() {
            if fixed {
                self.cfg.bitrate = self.last_bitrate;
            } else {
                self.last_bitrate = self.cfg.bitrate;
                self.cfg.bitrate = 0;
            }
        }
        widgets::reveal(ui, Id::unique("bitrate"), fixed, |ui| {
            // folding away under constant quality, it keeps showing the bitrate it comes back with
            let mut leaving = self.last_bitrate;
            let bitrate = if fixed { &mut self.cfg.bitrate } else { &mut leaving };
            widgets::tuned_slider(ui, look, "bitrate", bitrate, 4..=60, "Mbit/s, busy scenes soften", "4 ← smaller", "sharper → 60");
        });
        widgets::reveal(ui, Id::unique("quality"), !fixed, |ui| {
            let word = quality_word(self.cfg.quality);
            widgets::tuned_slider(ui, look, "quality", &mut self.cfg.quality, 12..=36, word, "12 ← sharper", "smaller → 36");
        });
        let word = effort_word(self.cfg.effort);
        widgets::tuned_slider(ui, look, "encoder effort", &mut self.cfg.effort, 0..=100, word, "0 ← faster", "smaller files → 100");
    }

    fn audio(&mut self, ui: &mut Ui, look: &Look) {
        self.audio.show(ui, look, &mut self.cfg.audio_sources, &mut self.cfg.audio_track_names);
    }

    fn output(&mut self, ui: &mut Ui, look: &Look) {
        row(ui, look, "folder", 7.0, |ui| {
            let placeholder = default_output_dir().display().to_string();
            widgets::text_field(ui, look, &mut self.cfg.output_dir, &placeholder, false);
            ui.add_space(2.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let window = unsafe { FindWindowW(None, &HSTRING::from(TITLE)).ok() };
                if widgets::button(ui, look, "browse…", Kind::Secondary, 28.0, true).clicked()
                    && let Some(dir) = explorer::pick_folder(&self.cfg.output_dir(), window)
                {
                    self.cfg.output_dir = dir.display().to_string();
                }
                if widgets::button(ui, look, "open folder", Kind::Secondary, 28.0, true).clicked() {
                    let dir = self.cfg.output_dir();
                    let _ = std::fs::create_dir_all(&dir);
                    open(&dir.display().to_string());
                }
            });
        });
        naming::rows(ui, look, &NAMES, &mut self.cfg.file_name);
    }

    fn about(&mut self, ui: &mut Ui, look: &Look) {
        let p = look.p;
        row(ui, look, "version", 0.0, |ui| {
            let version = concat!("v", env!("CARGO_PKG_VERSION"));
            ui.label(RichText::new(version).font(widgets::mono_medium(13.0)).color(p.t1));
        });
        row(ui, look, "source code", 0.0, |ui| {
            if widgets::link(ui, look, "github.com/nitreojs/glint ↗").clicked() {
                open(REPO_URL);
            }
        });
        row(ui, look, "licences", 0.0, |ui| {
            if widgets::link(ui, look, "open-source licences").clicked() {
                self.licences = true;
            }
        });
        row(ui, look, "all settings", 5.0, |ui| {
            let any = self.cfg != Config::default();
            if widgets::button(ui, look, "reset everything to defaults", Kind::Secondary, 28.0, any).clicked() {
                self.cfg = Config::default();
            }
        });
    }

    fn page_changes(page: Page, a: &Config, b: &Config) -> usize {
        let n = |same: bool| usize::from(!same);
        match page {
            Page::General => {
                n(a.buffer == b.buffer)
                    + n(a.length == b.length)
                    + n(a.save_hotkey == b.save_hotkey)
                    + n(a.launch_at_startup == b.launch_at_startup)
                    + n(a.note_position == b.note_position)
            }
            Page::Video => {
                n(a.monitor == b.monitor)
                    + n(a.fps == b.fps)
                    + n(a.fixed_frame_rate == b.fixed_frame_rate)
                    + n(a.codec == b.codec)
                    + n(a.encoder == b.encoder)
                    + n(a.bitrate == b.bitrate)
                    + n(a.quality == b.quality)
                    + n(a.effort == b.effort)
                    + n(a.max_memory_mb == b.max_memory_mb)
            }
            Page::Audio => n(a.audio_sources == b.audio_sources) + n(a.audio_track_names == b.audio_track_names),
            Page::Output => n(a.output_dir == b.output_dir) + n(a.file_name == b.file_name),
            Page::Updates => n(a.update_mode == b.update_mode) + n(a.update_beta == b.update_beta),
            Page::About => 0,
        }
    }
}

fn open(target: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(target), None, None, SW_SHOWNORMAL);
    }
}

impl Pages for Settings {
    type Page = Page;
    const APP: &'static str = APP;

    fn pages(&self) -> &'static [Page] {
        &PAGES
    }

    fn name(&self, page: Page) -> &'static str {
        match page {
            Page::General => "general",
            Page::Video => "video",
            Page::Audio => "audio",
            Page::Output => "output",
            Page::Updates => "updates",
            Page::About => "about",
        }
    }

    fn accent(&self) -> [u8; 3] {
        AMBER
    }

    fn changes(&self, page: Page) -> usize {
        Settings::page_changes(page, &self.cfg, &self.saved)
    }

    fn resettable(&self, page: Page) -> Option<bool> {
        (page != Page::About).then(|| Settings::page_changes(page, &self.cfg, &Config::default()) > 0)
    }

    fn reset(&mut self, page: Page) {
        let d = Config::default();
        let c = &mut self.cfg;
        match page {
            Page::General => {
                c.buffer = d.buffer;
                c.length = d.length;
                c.save_hotkey = d.save_hotkey;
                c.launch_at_startup = d.launch_at_startup;
                c.note_position = d.note_position;
            }
            Page::Video => {
                c.monitor = d.monitor;
                c.fps = d.fps;
                c.fixed_frame_rate = d.fixed_frame_rate;
                c.codec = d.codec;
                c.encoder = d.encoder;
                c.bitrate = d.bitrate;
                c.quality = d.quality;
                c.effort = d.effort;
                c.max_memory_mb = d.max_memory_mb;
            }
            Page::Audio => {
                c.audio_sources = d.audio_sources;
                c.audio_track_names = d.audio_track_names;
            }
            Page::Output => {
                c.output_dir = d.output_dir;
                c.file_name = d.file_name;
            }
            Page::Updates => {
                c.update_mode = d.update_mode;
                c.update_beta = d.update_beta;
            }
            Page::About => {}
        }
        if page == Page::Video {
            self.custom_memory = false;
            self.memory_text = d.max_memory_mb.to_string();
            self.custom_fps = !FPS_PRESETS.contains(&d.fps);
            self.fps_text = d.fps.to_string();
        }
    }

    fn show(&mut self, page: Page, ui: &mut Ui, look: &Look) {
        match page {
            Page::General => self.general(ui, look),
            Page::Video => self.video(ui, look),
            Page::Audio => self.audio(ui, look),
            Page::Output => self.output(ui, look),
            Page::Updates => {
                updates::section(ui, look, &mut self.updater, &mut self.cfg.update_mode, &mut self.cfg.update_beta)
            }
            Page::About => self.about(ui, look),
        }
    }

    fn error(&self) -> Option<String> {
        self.error.clone()
    }

    fn can_save(&self) -> bool {
        !self.keys.listening()
            && glint_core::naming::pattern_problem(&self.cfg.file_name).is_none()
            && (!self.custom_memory || typed_memory(&self.memory_text).is_some())
            && (!self.custom_fps || typed_fps(&self.fps_text).is_some())
            && !(self.cfg.encoder == Encoder::Software && self.cfg.codec != CodecName::H264)
    }

    fn save(&mut self) -> bool {
        match self.cfg.save() {
            Ok(()) => {
                window::post(MAIN_CLASS, WM_RELOAD, 0);
                self.saved = self.cfg.clone();
                self.error = None;
                true
            }
            Err(e) => {
                self.error = Some(e);
                false
            }
        }
    }

    fn revert(&mut self) {
        self.cfg = self.saved.clone();
        self.custom_memory = !MEMORY_CAPS.contains(&self.cfg.max_memory_mb);
        self.memory_text = self.cfg.max_memory_mb.to_string();
        self.custom_fps = !FPS_PRESETS.contains(&self.cfg.fps);
        self.fps_text = self.cfg.fps.to_string();
    }

    fn leave(&mut self) {
        self.keys.stop();
        self.audio.leave();
    }

    fn tick(&mut self) {
        if let Some(combo) = self.keys.poll(&[]) {
            self.cfg.save_hotkey = combo;
        }
    }

    fn busy(&self) -> bool {
        self.keys.listening() || self.audio.busy()
    }

    fn overlays(&mut self, ctx: &egui::Context, look: &Look) -> bool {
        const CRATES: &str = "egui, eframe, winit, windows-rs, serde, toml, minisign-verify";
        if self.licences {
            self.licences = frame::licences(ctx, look, CRATES);
        }
        self.licences
    }

    fn updater(&mut self) -> Option<&mut Updater> {
        Some(&mut self.updater)
    }
}

/// How long a hovered spot's sample note stays up before it's shown again, under its own hold.
const SAMPLE_AGAIN: f64 = 2.0;

/// A little screen with the six places a note can go; the one clicked, if one was. Hovering a
/// spot shows a sample note there on the recorded monitor, and leaving the screen takes it away.
/// Spots are dots that swell under the pointer; the chosen one stretches into a tiny note.
fn place_picker(ui: &mut Ui, look: &Look, current: Place) -> Option<Place> {
    let p = look.p;
    let amber = egui::Color32::from_rgb(AMBER[0], AMBER[1], AMBER[2]);
    let (screen, _) = ui.allocate_exact_size(egui::vec2(150.0, 84.0), egui::Sense::hover());
    ui.painter().rect(screen, 6.0, p.field, egui::Stroke::new(1.0, p.line2), egui::StrokeKind::Inside);
    let area = glint_core::geom::rect::Rect { x: 0, y: 0, w: screen.width() as i32, h: screen.height() as i32 };
    let margin = 10.0;
    let mut picked = None;
    let mut hovered = None;
    for place in Place::ALL {
        // where the spot sits: the middle of where a full-size note would go
        let full = place.at(area, (34, 9), margin as i32);
        let middle = screen.min + egui::vec2(full.x as f32 + 17.0, full.y as f32 + 4.5);
        let id = Id::unique(("note-place", place.name()));
        let hit = egui::Rect::from_center_size(middle, egui::vec2(48.0, 22.0));
        let r = ui.interact(hit, id, egui::Sense::click()).on_hover_cursor(egui::CursorIcon::PointingHand);
        let on = place == current;
        r.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, true, on, place_label(place)));
        let chosen = glide(ui, id.with("on"), if on { 1.0 } else { 0.0 }, 0.22);
        let hover = ease(anim(ui, id.with("hov"), r.hovered() && !on, 0.12));
        // a dot that swells toward a pill under the pointer and, chosen, stretches into a note
        // held to the edge it's at: corners grow inward, middles both ways
        let h = 7.0 + 2.0 * chosen + 2.0 * hover * (1.0 - chosen);
        let w = h + (34.0 - 9.0) * chosen + 8.0 * hover * (1.0 - chosen);
        let held = match place {
            Place::TopLeft | Place::BottomLeft => screen.left() + margin,
            Place::Top | Place::Bottom => middle.x - w / 2.0,
            Place::TopRight | Place::BottomRight => screen.right() - margin - w,
        };
        let x = egui::lerp((middle.x - w / 2.0)..=held, chosen);
        let spot = egui::Rect::from_min_size(egui::pos2(x, middle.y - h / 2.0), egui::vec2(w, h));
        let fill = mix(mix(p.line3, p.t3, hover), amber, chosen);
        ui.painter().rect_filled(spot, h / 2.0, fill);
        if r.hovered() {
            hovered = Some(place);
        }
        if r.clicked() {
            picked = Some(place);
        }
    }
    let inside = ui.rect_contains_pointer(screen);
    sample(ui, hovered, inside);
    picked
}

/// Asks the tray app for a sample note at the `hovered` spot, again every [`SAMPLE_AGAIN`] seconds
/// while it stays hovered, and to take it away once the pointer has left the little screen.
fn sample(ui: &Ui, hovered: Option<Place>, inside: bool) {
    let id = Id::unique("note-sample");
    let now = ui.input(|i| i.time);
    let last: Option<(Place, f64)> = ui.data(|d| d.get_temp(id)).flatten();
    match (hovered, last) {
        (Some(place), Some((was, at))) if place == was && now - at < SAMPLE_AGAIN => {}
        (Some(place), _) => {
            let at = Place::ALL.iter().position(|&p| p == place).unwrap_or(0);
            window::post(MAIN_CLASS, WM_PREVIEW_NOTE, at);
            ui.data_mut(|d| d.insert_temp(id, Some((place, now))));
        }
        (None, Some(_)) if !inside => {
            window::post(MAIN_CLASS, WM_PREVIEW_NOTE, Place::ALL.len());
            ui.data_mut(|d| d.insert_temp(id, None::<(Place, f64)>));
        }
        (None, _) => {}
    }
    if hovered.is_some() {
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(SAMPLE_AGAIN));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glint_core::config::audio::{AudioSource, SourceKind};
    use eframe::App;
    use eframe::egui::{Rect, pos2, vec2};
    use glint_ui::settings::Frame;
    use glint_ui::theme::fonts;
    use glint_ui::widgets::{CONTENT_X, ROWS, WINDOW};

    /// An updater whose status file is never there.
    fn no_updates() -> Updater {
        Updater::at(BUILD, MAIN_CLASS, std::env::temp_dir().join("afterglow-tests-no-update-status.json"))
    }

    fn frames(ctx: &egui::Context, app: &mut Frame<Settings>, width: f32, n: usize, time: &mut f64) {
        let mut frame = eframe::Frame::_new_kittest();
        for _ in 0..n {
            *time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, WINDOW[1]))),
                time: Some(*time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut frame));
            out.textures_delta.clear();
        }
    }

    /// The labels the settings show after `n` frames, for the estimates under the controls.
    fn labels(ctx: &egui::Context, app: &mut Frame<Settings>, width: f32, n: usize, time: &mut f64) -> Vec<String> {
        let mut frame = eframe::Frame::_new_kittest();
        let mut found = Vec::new();
        for _ in 0..n {
            *time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, WINDOW[1]))),
                time: Some(*time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut frame));
            if let Some(update) = out.platform_output.accesskit_update.take() {
                for (_, node) in update.nodes {
                    found.extend([node.label(), node.value()].into_iter().flatten().map(str::to_string));
                }
            }
            out.textures_delta.clear();
        }
        found
    }

    #[test]
    fn every_page_keeps_labels_clear_of_their_controls() {
        for width in [WINDOW[0], 1200.0] {
            let ctx = egui::Context::default();
            fonts(&ctx);
            let mut cfg = Config::default();
            cfg.audio_sources.push(AudioSource { app: "game.exe".into(), ..AudioSource::new(SourceKind::App, 1) });
            cfg.audio_sources.push(AudioSource::new(SourceKind::Mic, 2));
            let mut app = Frame::new(Settings::new(cfg.clone(), None, no_updates()), (WINDOW, WINDOW));
            let mut time = 0.0;
            for page in PAGES {
                app.go(page);
                frames(&ctx, &mut app, width, 30, &mut time);
                ROWS.with_borrow_mut(Vec::clear);
                frames(&ctx, &mut app, width, 1, &mut time);
                let rows = ROWS.take();
                assert!(!rows.is_empty());
                for (label, l, c) in rows {
                    let at = format!("{label} at {width}: label {l:?}, control {c:?}");
                    assert!(l.right() < c.left(), "{at}");
                    assert!(c.right() <= width - CONTENT_X + 0.5, "{at}");
                }
                assert_eq!(app.pages.cfg, cfg, "showing a page changes nothing");
            }
        }
    }

    #[test]
    fn each_page_counts_and_resets_only_its_own_settings() {
        let mut s = Settings::new(Config::default(), None, no_updates());
        s.cfg.length = 300;
        s.cfg.note_position = Place::Bottom;
        s.cfg.quality = 18;
        s.cfg.effort = 30;
        s.cfg.audio_sources.push(AudioSource::new(SourceKind::Mic, 1));
        s.cfg.output_dir = r"D:\clips".into();
        let counts: Vec<usize> = PAGES.iter().map(|&p| s.changes(p)).collect();
        assert_eq!(counts, [2, 2, 1, 1, 0, 0]);
        s.reset(Page::Video);
        assert_eq!((s.cfg.quality, s.cfg.effort, s.cfg.length), (23, 50, 300), "video's reset leaves the length alone");
        s.reset(Page::General);
        assert_eq!((s.cfg.note_position, s.cfg.output_dir.as_str()), (Place::TopRight, r"D:\clips"), "the note goes back, the folder stays");
        assert_eq!(s.resettable(Page::Output), Some(true));
        assert_eq!(s.resettable(Page::About), None);
    }

    #[test]
    fn the_quality_row_sets_quality_and_effort_together() {
        use egui::accesskit::Role;
        assert_eq!(Preset::of(&Config::default()), Some(Preset::Balanced));
        assert_eq!(Preset::Smaller.values(), (28, 50));
        assert_eq!(Preset::Sharper.values(), (20, 100));
        assert_eq!(Preset::of(&Config { effort: 30, ..Config::default() }), None, "an effort of one's own is custom");
        assert_eq!(Preset::of(&Config { bitrate: 15, ..Config::default() }), None, "a fixed bitrate is not a preset");

        let cfg = Config { effort: 30, ..Config::default() };
        let mut app = Frame::new(Settings::new(cfg, None, no_updates()), (WINDOW, WINDOW));
        app.go(Page::Video);
        let ctx = egui::Context::default();
        fonts(&ctx);
        ctx.enable_accesskit();
        // the sliders live in the quality row's fine-tune inset
        ctx.data_mut(|d| d.insert_temp(Id::unique(("fine-tune", "quality")), true));
        let mut time = 0.0;
        let mut frame = eframe::Frame::_new_kittest();
        let mut tree = Vec::new();
        for _ in 0..30 {
            time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(WINDOW[0], WINDOW[1]))),
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut frame));
            tree = out.platform_output.accesskit_update.take().map(|u| u.nodes).unwrap_or_default();
            out.textures_delta.clear();
        }
        let named = |role, text: &str| tree.iter().any(|(_, n)| n.role() == role && (n.label() == Some(text) || n.value() == Some(text)));
        let effort: Vec<_> = tree.iter().filter(|(_, n)| n.role() == Role::Slider && n.label() == Some("encoder effort")).collect();
        assert!(effort.len() == 1 && effort[0].1.numeric_value() == Some(30.0), "{effort:?}");
        assert!(named(Role::Slider, "quality"));
        assert!(named(Role::RadioButton, "custom"), "an effort of one's own is not a preset");

        // picking "sharper" sets the quality and the effort together
        let sharper = tree
            .iter()
            .find(|(_, n)| n.role() == Role::RadioButton && n.label() == Some("sharper"))
            .and_then(|(_, n)| n.bounds())
            .expect("the sharper preset");
        let at = pos2(((sharper.x0 + sharper.x1) / 2.0) as f32, ((sharper.y0 + sharper.y1) / 2.0) as f32);
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        for events in [vec![egui::Event::PointerMoved(at), button(true)], vec![button(false)]] {
            time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(WINDOW[0], WINDOW[1]))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut frame));
            out.textures_delta.clear();
        }
        assert_eq!((app.pages.cfg.quality, app.pages.cfg.effort), (20, 100), "sharper sets both");
    }

    #[test]
    fn the_length_estimate_follows_the_frame_rate() {
        let ctx = egui::Context::default();
        fonts(&ctx);
        ctx.enable_accesskit();
        let mut app = Frame::new(Settings::new(Config::default(), None, no_updates()), (WINDOW, WINDOW));
        app.go(Page::General);
        let mut time = 0.0;
        let text = labels(&ctx, &mut app, WINDOW[0], 30, &mut time);
        let fps: Vec<&String> = text.iter().filter(|t| t.contains("fps")).collect();
        assert!(fps.iter().any(|t| t.contains("60 fps")), "the length estimate says the frame rate: {fps:?}");

        app.pages.cfg.fps = 120;
        let text = labels(&ctx, &mut app, WINDOW[0], 2, &mut time);
        let fps: Vec<&String> = text.iter().filter(|t| t.contains("fps")).collect();
        assert!(fps.iter().any(|t| t.contains("120 fps")), "and follows it: {fps:?}");
    }

    #[test]
    fn the_frame_rate_offers_144_and_a_field_of_your_own() {
        assert_eq!(FPS_PRESETS, [0, 30, 60, 120, 144]);
        assert_eq!(typed_fps("120"), Some(120));
        assert_eq!(typed_fps("240"), Some(240));
        assert_eq!(typed_fps("1"), Some(1));
        assert_eq!(typed_fps("0"), None, "0 is the native preset");
        assert_eq!(typed_fps("241"), None);
        assert_eq!(typed_fps(""), None);

        // a rate typed into config.toml shows in its own field, not on a preset
        let custom = Config { fps: 165, ..Config::default() };
        let mut app = Frame::new(Settings::new(custom, None, no_updates()), (WINDOW, WINDOW));
        assert!(app.pages.custom_fps);
        assert_eq!(app.pages.fps_text, "165");
        app.go(Page::Video);
        let ctx = egui::Context::default();
        fonts(&ctx);
        ctx.enable_accesskit();
        let mut time = 0.0;
        let text = labels(&ctx, &mut app, WINDOW[0], 30, &mut time);
        for option in ["native", "30", "60", "120", "144", "custom"] {
            assert!(text.iter().any(|t| t == option), "{option}: {text:?}");
        }
        assert!(text.iter().any(|t| t == "165"), "the custom rate shows in its field: {text:?}");

        app.pages.fps_text = "0".into();
        assert!(!app.pages.can_save(), "a custom rate of 0 is refused");
        app.pages.fps_text = "200".into();
        assert!(app.pages.can_save());
        app.pages.reset(Page::Video);
        assert!(!app.pages.custom_fps);
        assert_eq!(app.pages.fps_text, "60");
    }

    #[test]
    fn the_memory_cap_offers_256_and_a_field_of_your_own() {
        use egui::accesskit::Role;
        assert!(MEMORY_CAPS.contains(&256));
        assert_eq!(typed_memory("256"), Some(256));
        assert_eq!(typed_memory("64"), Some(64));
        assert_eq!(typed_memory("63"), None, "less than a config may hold");
        assert_eq!(typed_memory("1 024"), None);
        assert_eq!(typed_memory(""), None);

        // a cap typed into config.toml shows in its own field, not on a preset
        let typed = Config { max_memory_mb: 300, ..Config::default() };
        let mut app = Frame::new(Settings::new(typed, None, no_updates()), (WINDOW, WINDOW));
        assert!(app.pages.custom_memory);
        assert_eq!(app.pages.memory_text, "300");
        app.go(Page::Video);
        let ctx = egui::Context::default();
        fonts(&ctx);
        ctx.enable_accesskit();
        let mut time = 0.0;
        let mut frame = eframe::Frame::_new_kittest();
        let mut tree = Vec::new();
        for _ in 0..30 {
            time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(WINDOW[0], WINDOW[1]))),
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut frame));
            tree = out.platform_output.accesskit_update.take().map(|u| u.nodes).unwrap_or_default();
            out.textures_delta.clear();
        }
        let named = |role, text: &str| tree.iter().any(|(_, n)| n.role() == role && (n.label() == Some(text) || n.value() == Some(text)));
        for option in ["256 MB", "512 MB", "1 GB", "2 GB", "4 GB", "custom"] {
            assert!(named(Role::RadioButton, option), "{option}");
        }
        assert!(tree.iter().any(|(_, n)| n.role() == Role::TextInput && n.value() == Some("300")), "the typed cap shows in its field");

        app.pages.memory_text = "3".into();
        assert!(!app.pages.can_save(), "a cap under the minimum can't be saved");
        app.pages.reset(Page::Video);
        assert!(!app.pages.custom_memory, "a reset goes back to a preset");
        assert_eq!(app.pages.memory_text, "1024");
    }

    #[test]
    fn cpu_encoding_needs_h264_to_save() {
        let mut s = Settings::new(Config::default(), None, no_updates());
        s.cfg.encoder = Encoder::Software;
        assert!(s.can_save(), "h.264 on the cpu is fine");
        s.cfg.codec = CodecName::Av1;
        assert!(!s.can_save(), "there is no software av1 encoder");
        s.cfg.codec = CodecName::H264;
        assert!(s.can_save());
    }

    #[test]
    fn the_updates_page_counts_resets_and_shows_the_status() {
        use glint_core::config::UpdateMode;
        use glint_core::update::status::{State, Status};
        let mut s = Settings::new(Config::default(), None, no_updates());
        s.cfg.update_mode = UpdateMode::Off;
        s.cfg.update_beta = true;
        assert_eq!((s.changes(Page::Updates), s.changes(Page::General)), (2, 0));
        assert_eq!(s.resettable(Page::Updates), Some(true));
        s.reset(Page::Updates);
        assert_eq!(s.cfg, Config::default());

        let ctx = egui::Context::default();
        fonts(&ctx);
        ctx.enable_accesskit();
        s.updater.status = Status { checked: Some("2026-10-26 12:00".into()), state: State::Downloading { version: "0.2.0".into(), percent: 42 } };
        let mut app = Frame::new(s, (WINDOW, WINDOW));
        app.go(Page::Updates);
        let mut time = 0.0;
        let mut frame = eframe::Frame::_new_kittest();
        let mut tree = Vec::new();
        for _ in 0..90 {
            time += 0.016;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(WINDOW[0], WINDOW[1]))),
                time: Some(time),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| app.ui(ui, &mut frame));
            tree = out.platform_output.accesskit_update.take().map(|u| u.nodes).unwrap_or_default();
            out.textures_delta.clear();
        }
        let named = |role, text: &str| tree.iter().any(|(_, n)| n.role() == role && (n.label() == Some(text) || n.value() == Some(text)));
        use egui::accesskit::Role;
        assert!(named(Role::Label, "downloading 0.2.0… 42%"));
        assert!(named(Role::Label, concat!("v", env!("CARGO_PKG_VERSION"), " · last checked 2026-10-26 12:00")));
        assert!(named(Role::Button, "downloading 42%"), "the sidebar's button follows the download");
    }
}
