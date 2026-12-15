use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align, Color32, FontId, Layout, Margin, Pos2, Rect, RichText, Rounding, Sense, Shape,
    Stroke, TextStyle, Vec2,
};
use radio_core::config::{ControlsConfig, PlaybackMode, RadioConfig, StationConfig};
use radio_core::cover::{load_or_generate_cover, COVER_SIZE};
use radio_core::metadata::{is_supported_audio, read_track_meta};

use radio_manager::deploy::{
    detect_initial_target_dir, find_built_mod_dll, inspect_target_dir, install_or_update_mod,
    load_manager_prefs, save_manager_prefs, uninstall_mod, DeployMode, ManagerPrefs,
    TargetInstallStatus,
};
use radio_manager::fonts::install_chinese_fonts;

const NATIVE_SLOTS_PER_BANK: usize = 2;
const CONFIG_FILE_NAME: &str = "custom_radio.toml";
const LOG_LEVELS: [&str; 4] = ["info", "debug", "warn", "error"];
const MAX_CACHED_COVER_THUMBS: usize = 32;

// Vice Studio Dark palette — calm obsidian surfaces with restrained Leonida sunset accents.
const BG_CANVAS: Color32 = Color32::from_rgb(11, 13, 18); // #0B0D12
const BG_TOPBAR: Color32 = Color32::from_rgb(15, 18, 25); // #0F1219
const BG_CARD: Color32 = Color32::from_rgb(20, 23, 32); // #141720
const BG_ELEVATED: Color32 = Color32::from_rgb(28, 32, 45); // #1C202D
const BG_HOVER: Color32 = Color32::from_rgb(35, 40, 56); // #232838
const BG_INPUT: Color32 = Color32::from_rgb(13, 16, 23); // #0D1017
const BG_ROW_ALT: Color32 = Color32::from_rgb(24, 28, 39); // #181C27

const BORDER_HAIRLINE: Color32 = Color32::from_rgb(37, 42, 57); // #252A39
const BORDER_STRONG: Color32 = Color32::from_rgb(56, 64, 86); // #384056

const ACCENT_ROSE: Color32 = Color32::from_rgb(255, 78, 136); // #FF4E88
const ACCENT_AMBER: Color32 = Color32::from_rgb(255, 154, 68); // #FF9A44
const ACCENT_GOLD: Color32 = Color32::from_rgb(245, 193, 86); // #F5C156
const ACCENT_VIOLET: Color32 = Color32::from_rgb(155, 107, 255); // #9B6BFF
const ACCENT_CYAN: Color32 = Color32::from_rgb(76, 194, 255); // #4CC2FF

const TEXT_PRIMARY: Color32 = Color32::from_rgb(241, 243, 248); // #F1F3F8
const TEXT_SECONDARY: Color32 = Color32::from_rgb(162, 170, 190); // #A2AABE
const TEXT_MUTED: Color32 = Color32::from_rgb(108, 116, 138); // #6C748A

const STATUS_GREEN: Color32 = Color32::from_rgb(52, 211, 153); // #34D399
const STATUS_GREEN_BTN: Color32 = Color32::from_rgb(26, 132, 86); // #1A8456
const STATUS_RED: Color32 = Color32::from_rgb(248, 113, 113); // #F87171

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Stations,
    GlobalAndControls,
    Deploy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedTrack {
    pub file_name: String,
    pub title: String,
    pub artist: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CoverCacheKey {
    target_dir: PathBuf,
    id: String,
    name: String,
    folder: String,
    icon: String,
}

#[derive(Default)]
struct TrackCache {
    scanned_for: Option<Option<PathBuf>>,
    tracks: Vec<ScannedTrack>,
}

#[derive(Debug, Clone)]
struct StatusToast {
    is_error: bool,
    message: String,
}

#[derive(Debug, Clone)]
struct KeybindBuffers {
    next_track_key: String,
    prev_track_key: String,
    pause_key: String,
    cycle_mode_key: String,
    next_bank_key: String,
    prev_bank_key: String,
    hot_reload_key: String,
    toggle_master_key: String,
}

impl KeybindBuffers {
    fn from_controls(controls: &ControlsConfig) -> Self {
        Self {
            next_track_key: format_key_list(&controls.next_track_key),
            prev_track_key: format_key_list(&controls.prev_track_key),
            pause_key: format_key_list(&controls.pause_key),
            cycle_mode_key: format_key_list(&controls.cycle_mode_key),
            next_bank_key: format_key_list(&controls.next_bank_key),
            prev_bank_key: format_key_list(&controls.prev_bank_key),
            hot_reload_key: format_key_list(&controls.hot_reload_key),
            toggle_master_key: format_key_list(&controls.toggle_master_key),
        }
    }

    fn sync_to_controls(&self, controls: &mut ControlsConfig) {
        controls.next_track_key = parse_key_list(&self.next_track_key);
        controls.prev_track_key = parse_key_list(&self.prev_track_key);
        controls.pause_key = parse_key_list(&self.pause_key);
        controls.cycle_mode_key = parse_key_list(&self.cycle_mode_key);
        controls.next_bank_key = parse_key_list(&self.next_bank_key);
        controls.prev_bank_key = parse_key_list(&self.prev_bank_key);
        controls.hot_reload_key = parse_key_list(&self.hot_reload_key);
        controls.toggle_master_key = parse_key_list(&self.toggle_master_key);
    }
}

/// Applies the Vice Studio dark palette, crisp spacing, rounded geometry, and Chinese system fonts.
pub fn configure_context(ctx: &egui::Context) {
    install_chinese_fonts(ctx);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_CANVAS;
    visuals.panel_fill = BG_CANVAS;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.faint_bg_color = BG_ROW_ALT;
    visuals.code_bg_color = BG_INPUT;
    visuals.window_rounding = Rounding::same(10.0);
    visuals.menu_rounding = Rounding::same(8.0);
    visuals.selection.bg_fill = ACCENT_ROSE.linear_multiply(0.28);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_ROSE);

    let widget_round = Rounding::same(7.0);
    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_HAIRLINE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.rounding = widget_round;

    visuals.widgets.inactive.bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.weak_bg_fill = BG_ELEVATED;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_HAIRLINE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.rounding = widget_round;

    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, BORDER_STRONG);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.rounding = widget_round;

    visuals.widgets.active.bg_fill = Color32::from_rgb(44, 50, 68);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(44, 50, 68);
    visuals.widgets.active.bg_stroke = Stroke::new(1.25_f32, ACCENT_ROSE);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.rounding = widget_round;

    visuals.widgets.open.bg_fill = BG_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, ACCENT_GOLD);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.open.rounding = widget_round;

    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(10.0, 8.0);
    style.spacing.button_padding = Vec2::new(14.0, 6.5);
    style.spacing.interact_size = Vec2::new(40.0, 28.0);
    style.spacing.slider_width = 210.0;
    style.spacing.scroll = egui::style::ScrollStyle::floating();
    style
        .text_styles
        .insert(TextStyle::Heading, FontId::proportional(18.0));
    style
        .text_styles
        .insert(TextStyle::Body, FontId::proportional(13.5));
    style
        .text_styles
        .insert(TextStyle::Button, FontId::proportional(13.0));
    style
        .text_styles
        .insert(TextStyle::Monospace, FontId::monospace(12.5));
    style
        .text_styles
        .insert(TextStyle::Small, FontId::proportional(11.5));
    ctx.set_style(style);
}

/// Computes `(1-based bank, 1-based slot)` for enabled stations; disabled stations yield `None`.
pub fn compute_slot_badges(stations: &[StationConfig]) -> Vec<Option<(usize, usize)>> {
    let mut enabled_idx = 0usize;
    stations
        .iter()
        .map(|station| {
            if !station.enabled {
                return None;
            }
            let bank = (enabled_idx / NATIVE_SLOTS_PER_BANK) + 1;
            let slot = (enabled_idx % NATIVE_SLOTS_PER_BANK) + 1;
            enabled_idx += 1;
            Some((bank, slot))
        })
        .collect()
}

/// Parses comma-separated shortcut text into trimmed non-empty key chord tokens.
pub fn parse_key_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Formats key chord tokens as a comma-separated editable string.
pub fn format_key_list(keys: &[String]) -> String {
    keys.join(", ")
}

/// Extracts an uppercase display extension badge (e.g. `"FLAC"`, `"MP3"`) from a track file name.
pub fn audio_format_tag(file_name: &str) -> String {
    Path::new(file_name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::trim)
        .filter(|ext| !ext.is_empty())
        .map(str::to_ascii_uppercase)
        .unwrap_or_else(|| "AUDIO".to_owned())
}

/// Generates the next available `custom_<n>` ID not already present in `stations`.
pub fn next_unique_station_id(stations: &[StationConfig]) -> String {
    let mut index = 1usize;
    loop {
        let candidate = format!("custom_{index}");
        if !stations.iter().any(|s| s.id == candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// Scans `folder` (resolved against `target_dir` when relative) for supported audio tracks.
pub fn scan_station_tracks(folder: &str, target_dir: &Path) -> Vec<ScannedTrack> {
    let Some(resolved) = resolve_station_path(folder, target_dir) else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(&resolved) else {
        return Vec::new();
    };

    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if is_supported_audio(&path) && path.is_file() {
                Some(path)
            } else {
                None
            }
        })
        .collect();

    paths.sort();

    paths
        .into_iter()
        .map(|path| {
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_owned();
            let meta = read_track_meta(&path);
            ScannedTrack {
                file_name,
                title: meta.title,
                artist: meta.artist,
            }
        })
        .collect()
}

fn resolve_station_path(raw: &str, base_dir: &Path) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        Some(path.to_path_buf())
    } else {
        Some(base_dir.join(path))
    }
}

fn prefer_relative_to(picked: &Path, bases: &[&Path]) -> String {
    for base in bases {
        if let Ok(rel) = picked.strip_prefix(base) {
            return rel.to_string_lossy().replace('\\', "/");
        }
    }
    picked.to_string_lossy().into_owned()
}

fn playback_mode_label(mode: PlaybackMode) -> &'static str {
    match mode {
        PlaybackMode::Shuffle => "随机播放",
        PlaybackMode::Sequential => "顺序播放",
        PlaybackMode::RepeatOne => "单曲循环",
    }
}

fn playback_mode_short(mode: PlaybackMode) -> &'static str {
    match mode {
        PlaybackMode::Shuffle => "随机",
        PlaybackMode::Sequential => "顺序",
        PlaybackMode::RepeatOne => "单曲",
    }
}

fn format_badge_color(ext: &str) -> (Color32, Color32) {
    match ext {
        "FLAC" | "WAV" => (Color32::from_rgb(52, 42, 22), ACCENT_GOLD),
        "MP3" | "AAC" | "M4A" => (Color32::from_rgb(20, 42, 56), ACCENT_CYAN),
        "OGG" | "OPUS" => (Color32::from_rgb(38, 28, 58), ACCENT_VIOLET),
        _ => (BG_ELEVATED, TEXT_SECONDARY),
    }
}

fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
        .rounding(Rounding::same(11.0))
        .inner_margin(Margin::same(16.0))
}

fn paint_sunset_gradient_bar(painter: &egui::Painter, rect: Rect) {
    let mid_x = (rect.left() + rect.right()) * 0.5;
    let mut mesh = egui::epaint::Mesh::default();
    let uv = egui::epaint::WHITE_UV;
    mesh.vertices.extend_from_slice(&[
        egui::epaint::Vertex {
            pos: Pos2::new(rect.left(), rect.top()),
            uv,
            color: ACCENT_ROSE,
        },
        egui::epaint::Vertex {
            pos: Pos2::new(mid_x, rect.top()),
            uv,
            color: ACCENT_AMBER,
        },
        egui::epaint::Vertex {
            pos: Pos2::new(rect.right(), rect.top()),
            uv,
            color: ACCENT_VIOLET,
        },
        egui::epaint::Vertex {
            pos: Pos2::new(rect.left(), rect.bottom()),
            uv,
            color: ACCENT_ROSE,
        },
        egui::epaint::Vertex {
            pos: Pos2::new(mid_x, rect.bottom()),
            uv,
            color: ACCENT_AMBER,
        },
        egui::epaint::Vertex {
            pos: Pos2::new(rect.right(), rect.bottom()),
            uv,
            color: ACCENT_VIOLET,
        },
    ]);
    mesh.indices
        .extend_from_slice(&[0, 1, 3, 1, 4, 3, 1, 2, 4, 2, 5, 4]);
    painter.add(Shape::mesh(mesh));
}

fn paint_brand_emblem(ui: &mut egui::Ui) {
    let size = Vec2::splat(30.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, Rounding::same(8.0), ACCENT_ROSE);
    let inner = rect.shrink(1.5);
    painter.rect_filled(inner, Rounding::same(6.5), Color32::from_rgb(24, 20, 34));
    let center = rect.center();
    painter.circle_stroke(
        center,
        9.5,
        Stroke::new(1.4_f32, ACCENT_AMBER.linear_multiply(0.85)),
    );
    painter.circle_stroke(
        center,
        6.2,
        Stroke::new(1.0_f32, ACCENT_VIOLET.linear_multiply(0.75)),
    );
    painter.circle_filled(center, 2.8, ACCENT_ROSE);
    painter.circle_filled(center, 1.1, BG_TOPBAR);
}

fn render_pill_badge(ui: &mut egui::Ui, text: &str, bg: Color32, fg: Color32) {
    egui::Frame::none()
        .fill(bg)
        .rounding(Rounding::same(10.0))
        .inner_margin(Margin::symmetric(8.0, 2.5))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.0).strong().color(fg));
        });
}

fn render_toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let desired_size = Vec2::new(36.0, 20.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }

    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_with_time(response.id, *on, 0.14);
        let radius = rect.height() * 0.5;
        let bg = egui::lerp(
            egui::Rgba::from(Color32::from_rgb(42, 47, 62))
                ..=egui::Rgba::from(Color32::from_rgb(214, 68, 118)),
            how_on,
        );
        let border = if response.hovered() {
            BORDER_STRONG
        } else if *on {
            ACCENT_ROSE
        } else {
            BORDER_HAIRLINE
        };
        ui.painter().rect(
            rect,
            Rounding::same(radius),
            bg,
            Stroke::new(1.0_f32, border),
        );
        let knob_x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), how_on);
        ui.painter().circle_filled(
            Pos2::new(knob_x, rect.center().y),
            radius - 3.0,
            if *on { Color32::WHITE } else { TEXT_SECONDARY },
        );
    }

    response
}

fn render_mode_segmented(ui: &mut egui::Ui, mode: &mut PlaybackMode) -> bool {
    let mut changed = false;
    egui::Frame::none()
        .fill(BG_INPUT)
        .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
        .rounding(Rounding::same(8.0))
        .inner_margin(Margin::same(3.0))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 3.0;
                for candidate in [
                    PlaybackMode::Shuffle,
                    PlaybackMode::Sequential,
                    PlaybackMode::RepeatOne,
                ] {
                    let active = *mode == candidate;
                    let btn = egui::Button::new(
                        RichText::new(playback_mode_label(candidate))
                            .size(12.5)
                            .strong()
                            .color(if active {
                                Color32::WHITE
                            } else {
                                TEXT_SECONDARY
                            }),
                    )
                    .fill(if active {
                        Color32::from_rgb(45, 51, 70)
                    } else {
                        Color32::TRANSPARENT
                    })
                    .stroke(if active {
                        Stroke::new(1.0_f32, ACCENT_GOLD.linear_multiply(0.65))
                    } else {
                        Stroke::NONE
                    })
                    .rounding(Rounding::same(6.0));
                    if ui.add(btn).clicked() && !active {
                        *mode = candidate;
                        changed = true;
                    }
                }
            });
        });
    changed
}

fn render_field_label(ui: &mut egui::Ui, label: &str) {
    ui.label(RichText::new(label).size(12.0).color(TEXT_SECONDARY));
}

pub struct RadioManagerApp {
    deploy_mode: DeployMode,
    target_dir_input: String,
    config: RadioConfig,
    keybind_buffers: KeybindBuffers,
    selected_station: Option<usize>,
    active_tab: ActiveTab,
    track_search: String,
    dirty: bool,
    install_status: TargetInstallStatus,
    uninstall_remove_config: bool,
    confirm_uninstall: bool,
    status_toast: Option<StatusToast>,
    detected_mod_dll: Option<PathBuf>,
    cover_textures: HashMap<CoverCacheKey, egui::TextureHandle>,
    track_cache: TrackCache,
}

impl RadioManagerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_context(&cc.egui_ctx);

        let cli_dir = std::env::args_os().nth(1).map(PathBuf::from);
        let saved_prefs = load_manager_prefs();
        let initial_dir = detect_initial_target_dir(cli_dir.as_deref(), saved_prefs.as_ref());
        let has_initial_dir = initial_dir.is_some();

        let deploy_mode = match (&initial_dir, &saved_prefs) {
            (Some(dir), _)
                if dir.join("game_scarlett_master.exe").is_file()
                    && !dir.join("gta6_custom_radio.dll").is_file() =>
            {
                DeployMode::GameRootProxy
            }
            (_, Some(prefs)) => prefs.deploy_mode,
            _ => DeployMode::NativeModsFolder,
        };

        let target_dir_input = initial_dir
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let detected_mod_dll = find_built_mod_dll();

        let mut app = Self {
            deploy_mode,
            target_dir_input,
            config: RadioConfig::default(),
            keybind_buffers: KeybindBuffers::from_controls(&ControlsConfig::default()),
            selected_station: None,
            active_tab: if has_initial_dir {
                ActiveTab::Stations
            } else {
                ActiveTab::Deploy
            },
            track_search: String::new(),
            dirty: false,
            install_status: TargetInstallStatus::default(),
            uninstall_remove_config: false,
            confirm_uninstall: false,
            status_toast: None,
            detected_mod_dll,
            cover_textures: HashMap::new(),
            track_cache: TrackCache::default(),
        };

        if has_initial_dir {
            app.reload_config_from_target(false);
        } else {
            app.refresh_target_flags();
        }
        app
    }

    fn has_target_dir(&self) -> bool {
        !self.target_dir_input.trim().is_empty()
    }

    fn target_dir(&self) -> PathBuf {
        let trimmed = self.target_dir_input.trim();
        if trimmed.is_empty() {
            PathBuf::new()
        } else {
            PathBuf::from(trimmed)
        }
    }

    fn config_path(&self) -> PathBuf {
        let dir = self.target_dir();
        if dir.as_os_str().is_empty() {
            PathBuf::from(CONFIG_FILE_NAME)
        } else {
            dir.join(CONFIG_FILE_NAME)
        }
    }

    fn persist_prefs(&self) {
        if !self.has_target_dir() {
            return;
        }
        let prefs = ManagerPrefs {
            last_target_dir: self.target_dir_input.trim().to_owned(),
            deploy_mode: self.deploy_mode,
        };
        let _ = save_manager_prefs(&prefs);
    }

    fn refresh_target_flags(&mut self) {
        let dir = self.target_dir();
        self.install_status = inspect_target_dir(&dir, self.deploy_mode);
        self.detected_mod_dll = find_built_mod_dll();
    }

    fn reload_config_from_target(&mut self, notify_user: bool) {
        self.confirm_uninstall = false;
        self.refresh_target_flags();
        if !self.has_target_dir() {
            if notify_user {
                self.status_toast = Some(StatusToast {
                    is_error: true,
                    message: "请先在「安装与卸载」页选择安装目录".to_owned(),
                });
            }
            return;
        }
        self.persist_prefs();
        let path = self.config_path();
        match RadioConfig::load_or_default(&path) {
            Ok(cfg) => {
                self.selected_station = if cfg.stations.is_empty() {
                    None
                } else {
                    Some(0)
                };
                self.keybind_buffers = KeybindBuffers::from_controls(&cfg.controls);
                self.config = cfg;
                self.dirty = false;
                self.track_search.clear();
                self.invalidate_previews();
                if notify_user {
                    let msg = if self.install_status.config_exists {
                        format!("已加载配置：{}", path.display())
                    } else {
                        format!("目录暂无 {CONFIG_FILE_NAME}，已载入默认模板")
                    };
                    self.status_toast = Some(StatusToast {
                        is_error: false,
                        message: msg,
                    });
                }
            }
            Err(err) => {
                self.status_toast = Some(StatusToast {
                    is_error: true,
                    message: format!(
                        "读取配置失败（{}），暂以默认模板显示：{err}",
                        path.display()
                    ),
                });
            }
        }
    }

    fn save_config(&mut self) {
        if !self.has_target_dir() {
            self.active_tab = ActiveTab::Deploy;
            self.status_toast = Some(StatusToast {
                is_error: true,
                message: "请先在「安装与卸载」页选择目标目录，再保存配置".to_owned(),
            });
            return;
        }
        self.keybind_buffers
            .sync_to_controls(&mut self.config.controls);
        let path = self.config_path();
        match self.config.save(&path) {
            Ok(()) => {
                self.dirty = false;
                self.persist_prefs();
                self.refresh_target_flags();
                self.status_toast = Some(StatusToast {
                    is_error: false,
                    message: format!("已保存至 {} — 游戏运行中约 1 秒自动热重载", path.display()),
                });
            }
            Err(err) => {
                self.status_toast = Some(StatusToast {
                    is_error: true,
                    message: format!("保存配置失败：{err}"),
                });
            }
        }
    }

    fn deploy_mod(&mut self) {
        self.confirm_uninstall = false;
        if !self.has_target_dir() {
            self.status_toast = Some(StatusToast {
                is_error: true,
                message: "请先点击「选择目录...」指定启动器 mods 文件夹或游戏根目录".to_owned(),
            });
            return;
        }
        self.detected_mod_dll = find_built_mod_dll();
        let source_dll = match self.detected_mod_dll.clone() {
            Some(path) => path,
            None => match rfd::FileDialog::new()
                .set_title("选择编译好的 Mod DLL (gta6_custom_radio.dll / proxy_libhttpclient.dll)")
                .add_filter("DLL 动态库", &["dll"])
                .pick_file()
            {
                Some(path) => path,
                None => {
                    self.status_toast = Some(StatusToast {
                        is_error: true,
                        message: "已取消安装：未找到或未选择源 DLL 文件".to_owned(),
                    });
                    return;
                }
            },
        };

        let target_dir = self.target_dir();
        match install_or_update_mod(&source_dll, &target_dir, self.deploy_mode) {
            Ok(report) => {
                self.persist_prefs();
                if report.config_seeded {
                    self.reload_config_from_target(false);
                } else {
                    self.refresh_target_flags();
                }

                let mut notes = Vec::new();
                if report.created_orig_backup {
                    if let Some(sha) = &report.orig_backup_sha256 {
                        notes.push(format!(
                            "已备份原版 DLL (SHA-256: {}…)",
                            &sha[..12.min(sha.len())]
                        ));
                    } else {
                        notes.push("已备份原版 DLL".to_owned());
                    }
                }
                if report.config_seeded {
                    notes.push("已初始化 custom_radio.toml".to_owned());
                }
                let suffix = if notes.is_empty() {
                    String::new()
                } else {
                    format!("（{}）", notes.join("，"))
                };

                self.status_toast = Some(StatusToast {
                    is_error: false,
                    message: format!(
                        "Mod 安装 / 更新成功：{}{}",
                        report.deployed_dll.display(),
                        suffix
                    ),
                });
            }
            Err(err) => {
                self.status_toast = Some(StatusToast {
                    is_error: true,
                    message: format!("安装失败（若游戏正在运行请先关闭游戏）：{err}"),
                });
            }
        }
    }

    fn run_uninstall(&mut self) {
        self.confirm_uninstall = false;
        if !self.has_target_dir() {
            self.status_toast = Some(StatusToast {
                is_error: true,
                message: "请先选择要卸载的目标目录".to_owned(),
            });
            return;
        }

        let target_dir = self.target_dir();
        match uninstall_mod(&target_dir, self.deploy_mode, self.uninstall_remove_config) {
            Ok(report) => {
                self.refresh_target_flags();
                if report.removed_config_and_data {
                    self.config = RadioConfig::default();
                    self.keybind_buffers = KeybindBuffers::from_controls(&self.config.controls);
                    self.selected_station = if self.config.stations.is_empty() {
                        None
                    } else {
                        Some(0)
                    };
                    self.dirty = false;
                    self.invalidate_previews();
                }
                let detail = if report.restored_stock_dll {
                    let sha = report
                        .restored_sha256
                        .as_deref()
                        .map(|s| format!("SHA-256: {}…", &s[..12.min(s.len())]))
                        .unwrap_or_default();
                    format!("已校验并还原原版 libHttpClient.GDK.dll（{sha}）")
                } else if report.removed_mod_dll {
                    "已移除 gta6_custom_radio.dll".to_owned()
                } else {
                    "目标目录中未发现已安装的 Mod DLL（已清理残留凭证）".to_owned()
                };
                let cfg_note = if report.removed_config_and_data {
                    "，已同时删除配置与 CustomRadio 目录"
                } else {
                    "，已保留你的歌单与配置文件"
                };
                self.status_toast = Some(StatusToast {
                    is_error: false,
                    message: format!("安全卸载完成：{detail}{cfg_note}"),
                });
            }
            Err(err) => {
                self.status_toast = Some(StatusToast {
                    is_error: true,
                    message: format!("卸载失败（若游戏正在运行请先关闭游戏）：{err}"),
                });
            }
        }
    }

    fn open_target_dir_in_explorer(&mut self) {
        let dir = self.target_dir();
        if dir.as_os_str().is_empty() || !dir.is_dir() {
            self.status_toast = Some(StatusToast {
                is_error: true,
                message: "当前目录不存在，请先选择有效的目标目录".to_owned(),
            });
            return;
        }
        if let Err(err) = std::process::Command::new("explorer.exe").arg(&dir).spawn() {
            self.status_toast = Some(StatusToast {
                is_error: true,
                message: format!("无法打开资源管理器：{err}"),
            });
        }
    }

    fn invalidate_previews(&mut self) {
        self.track_cache.scanned_for = None;
    }

    fn cover_key_for(&self, station: &StationConfig) -> CoverCacheKey {
        CoverCacheKey {
            target_dir: self.target_dir(),
            id: station.id.clone(),
            name: station.name.clone(),
            folder: station.folder.clone(),
            icon: station.icon.clone(),
        }
    }

    fn get_or_load_cover_texture(
        &mut self,
        ctx: &egui::Context,
        station: &StationConfig,
    ) -> egui::TextureId {
        let key = self.cover_key_for(station);
        if let Some(tex) = self.cover_textures.get(&key) {
            return tex.id();
        }
        if self.cover_textures.len() >= MAX_CACHED_COVER_THUMBS {
            self.cover_textures.clear();
        }
        let target_dir = self.target_dir();
        let cover = load_or_generate_cover(station, &target_dir);
        let color_image = egui::ColorImage::from_rgba_unmultiplied(
            [cover.width as usize, cover.height as usize],
            &cover.rgba,
        );
        let tex_name = format!("station_cover_{}_{}", station.id, self.cover_textures.len());
        let handle = ctx.load_texture(tex_name, color_image, egui::TextureOptions::LINEAR);
        let id = handle.id();
        self.cover_textures.insert(key, handle);
        id
    }

    fn ensure_track_scan(&mut self, station_idx: usize) {
        let target_dir = self.target_dir();
        let Some(station) = self.config.stations.get(station_idx) else {
            return;
        };
        let resolved = resolve_station_path(&station.folder, &target_dir);
        if self.track_cache.scanned_for.as_ref() == Some(&resolved) {
            return;
        }
        self.track_cache.tracks = scan_station_tracks(&station.folder, &target_dir);
        self.track_cache.scanned_for = Some(resolved);
    }

    fn render_top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("app_top_bar")
            .exact_height(62.0)
            .frame(
                egui::Frame::none()
                    .fill(BG_TOPBAR)
                    .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
                    .inner_margin(Margin {
                        left: 18.0,
                        right: 18.0,
                        top: 10.0,
                        bottom: 8.0,
                    }),
            )
            .show(ctx, |ui| {
                // Full-bleed Vice Sunset accent ribbon along the top edge of the window
                let full_rect = ctx.screen_rect();
                let ribbon = Rect::from_min_max(
                    full_rect.min,
                    Pos2::new(full_rect.max.x, full_rect.min.y + 3.0),
                );
                paint_sunset_gradient_bar(ui.painter(), ribbon);

                ui.horizontal_centered(|ui| {
                    // Left: Brand identity
                    paint_brand_emblem(ui);
                    ui.add_space(2.0);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(
                                RichText::new("GTA VI RADIO")
                                    .size(16.0)
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            render_pill_badge(
                                ui,
                                "CUSTOM",
                                ACCENT_ROSE.linear_multiply(0.18),
                                ACCENT_ROSE,
                            );
                        });
                        ui.label(
                            RichText::new("自定义电台与切歌控制台")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });

                    ui.add_space(22.0);

                    // Center: Segmented capsule tabs
                    egui::Frame::none()
                        .fill(BG_INPUT)
                        .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
                        .rounding(Rounding::same(9.0))
                        .inner_margin(Margin::same(3.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 3.0;
                                for (tab, label) in [
                                    (ActiveTab::Stations, "电台频道"),
                                    (ActiveTab::GlobalAndControls, "快捷键与设置"),
                                    (ActiveTab::Deploy, "安装与卸载"),
                                ] {
                                    let active = self.active_tab == tab;
                                    let btn = egui::Button::new(
                                        RichText::new(label).size(13.0).strong().color(if active {
                                            Color32::WHITE
                                        } else {
                                            TEXT_SECONDARY
                                        }),
                                    )
                                    .fill(if active {
                                        BG_HOVER
                                    } else {
                                        Color32::TRANSPARENT
                                    })
                                    .stroke(if active {
                                        Stroke::new(1.0_f32, ACCENT_ROSE.linear_multiply(0.75))
                                    } else {
                                        Stroke::NONE
                                    })
                                    .rounding(Rounding::same(7.0));
                                    if ui.add(btn).clicked() {
                                        self.active_tab = tab;
                                    }
                                }
                            });
                        });

                    // Right: Single unmistakable Save + Hot-Reload CTA
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let save_btn = egui::Button::new(
                            RichText::new("保存并热重载")
                                .size(13.5)
                                .strong()
                                .color(Color32::WHITE),
                        )
                        .fill(STATUS_GREEN_BTN)
                        .stroke(Stroke::new(1.0_f32, STATUS_GREEN.linear_multiply(0.6)))
                        .rounding(Rounding::same(8.0));
                        let save_resp = ui
                            .add_sized([124.0, 34.0], save_btn)
                            .on_hover_text("写入 custom_radio.toml，游戏运行中约 1 秒自动热重载");
                        if save_resp.clicked() {
                            self.save_config();
                        }

                        let reload_btn = egui::Button::new(
                            RichText::new("重载").size(12.5).color(TEXT_SECONDARY),
                        )
                        .fill(BG_ELEVATED)
                        .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
                        .rounding(Rounding::same(8.0));
                        if ui
                            .add_sized([62.0, 34.0], reload_btn)
                            .on_hover_text("从磁盘重新读取 custom_radio.toml")
                            .clicked()
                        {
                            self.reload_config_from_target(true);
                        }

                        if !self.has_target_dir() {
                            render_pill_badge(
                                ui,
                                "● 未选目录",
                                ACCENT_VIOLET.linear_multiply(0.18),
                                ACCENT_VIOLET,
                            );
                        } else if self.dirty {
                            render_pill_badge(
                                ui,
                                "● 未保存",
                                ACCENT_AMBER.linear_multiply(0.18),
                                ACCENT_AMBER,
                            );
                        } else if self.install_status.config_exists {
                            render_pill_badge(
                                ui,
                                "● 已同步",
                                STATUS_GREEN.linear_multiply(0.14),
                                STATUS_GREEN,
                            );
                        }
                    });
                });
            });
    }

    fn render_toast(&mut self, ui: &mut egui::Ui) {
        let Some(toast) = self.status_toast.clone() else {
            return;
        };
        let (bg, accent, text_color) = if toast.is_error {
            (
                Color32::from_rgb(42, 20, 24),
                STATUS_RED,
                Color32::from_rgb(255, 204, 204),
            )
        } else {
            (
                Color32::from_rgb(16, 38, 30),
                STATUS_GREEN,
                Color32::from_rgb(194, 247, 224),
            )
        };

        let resp = egui::Frame::none()
            .fill(bg)
            .stroke(Stroke::new(1.0_f32, accent.linear_multiply(0.55)))
            .rounding(Rounding::same(8.0))
            .inner_margin(Margin::symmetric(14.0, 8.0))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(if toast.is_error { "!" } else { "✓" })
                            .strong()
                            .color(accent),
                    );
                    ui.label(RichText::new(&toast.message).size(12.5).color(text_color));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let close_btn = egui::Button::new(
                            RichText::new("关闭").size(11.5).color(TEXT_SECONDARY),
                        )
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE);
                        if ui.add(close_btn).clicked() {
                            self.status_toast = None;
                        }
                    });
                });
            })
            .response;

        // Crisp left accent bar inside the toast
        let bar = Rect::from_min_max(
            resp.rect.min + Vec2::new(1.0, 4.0),
            Pos2::new(resp.rect.min.x + 4.0, resp.rect.max.y - 4.0),
        );
        ui.painter().rect_filled(bar, Rounding::same(2.0), accent);
        ui.add_space(10.0);
    }

    fn render_stations_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        // Pre-warm cover thumbnails for every configured station so sidebar cards show real art.
        let thumb_ids: Vec<egui::TextureId> = {
            let stations_snapshot = self.config.stations.clone();
            stations_snapshot
                .iter()
                .map(|st| self.get_or_load_cover_texture(ctx, st))
                .collect()
        };

        let enabled_count = self.config.stations.iter().filter(|s| s.enabled).count();
        let badges = compute_slot_badges(&self.config.stations);

        egui::SidePanel::left("stations_sidebar")
            .resizable(false)
            .exact_width(322.0)
            .frame(egui::Frame::none().fill(BG_CANVAS))
            .show_inside(ui, |ui| {
                card_frame().show(ui, |ui| {
                    // Sidebar header
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("电台频道")
                                .size(15.5)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        render_pill_badge(
                            ui,
                            &format!("{enabled_count} 个已启用"),
                            ACCENT_GOLD.linear_multiply(0.16),
                            ACCENT_GOLD,
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let add_btn = egui::Button::new(
                                RichText::new("+ 新建")
                                    .size(12.5)
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(ACCENT_ROSE)
                            .stroke(Stroke::NONE)
                            .rounding(Rounding::same(7.0));
                            if ui.add_sized([72.0, 28.0], add_btn).clicked() {
                                self.add_station();
                            }
                        });
                    });

                    ui.add_space(6.0);

                    // Compact reorder / remove bar
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        let has_sel = self.selected_station.is_some();
                        let can_up = matches!(self.selected_station, Some(i) if i > 0);
                        let can_down = matches!(
                            self.selected_station,
                            Some(i) if i + 1 < self.config.stations.len()
                        );

                        if ui
                            .add_enabled(
                                can_up,
                                egui::Button::new(RichText::new("上移").size(12.0))
                                    .min_size(Vec2::new(56.0, 24.0)),
                            )
                            .clicked()
                        {
                            self.move_selected_station(-1);
                        }
                        if ui
                            .add_enabled(
                                can_down,
                                egui::Button::new(RichText::new("下移").size(12.0))
                                    .min_size(Vec2::new(56.0, 24.0)),
                            )
                            .clicked()
                        {
                            self.move_selected_station(1);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let del_btn = egui::Button::new(
                                RichText::new("删除选中").size(12.0).color(if has_sel {
                                    STATUS_RED
                                } else {
                                    TEXT_MUTED
                                }),
                            )
                            .fill(if has_sel {
                                STATUS_RED.linear_multiply(0.12)
                            } else {
                                BG_ELEVATED
                            })
                            .stroke(Stroke::new(
                                1.0_f32,
                                if has_sel {
                                    STATUS_RED.linear_multiply(0.4)
                                } else {
                                    BORDER_HAIRLINE
                                },
                            ))
                            .min_size(Vec2::new(76.0, 24.0));
                            if ui.add_enabled(has_sel, del_btn).clicked() {
                                self.remove_selected_station();
                            }
                        });
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    let mut next_selected = self.selected_station;
                    let mut toggled = false;

                    egui::ScrollArea::vertical()
                        .id_salt("stations_scroll_list")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.config.stations.is_empty() {
                                ui.add_space(36.0);
                                ui.vertical_centered(|ui| {
                                    ui.label(
                                        RichText::new("还没有自定义电台")
                                            .size(14.0)
                                            .strong()
                                            .color(TEXT_SECONDARY),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new("点击右上角「+ 新建」创建你的第一个歌单频道")
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                });
                                return;
                            }

                            for (idx, station) in self.config.stations.iter_mut().enumerate() {
                                let is_selected = self.selected_station == Some(idx);
                                let bg = if is_selected {
                                    Color32::from_rgb(31, 35, 50)
                                } else {
                                    BG_INPUT
                                };
                                let border = if is_selected {
                                    Stroke::new(1.25_f32, ACCENT_ROSE.linear_multiply(0.85))
                                } else {
                                    Stroke::new(1.0_f32, BORDER_HAIRLINE)
                                };

                                let frame_resp = egui::Frame::none()
                                    .fill(bg)
                                    .stroke(border)
                                    .rounding(Rounding::same(9.0))
                                    .inner_margin(Margin::symmetric(10.0, 9.0))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().item_spacing.x = 10.0;
                                            if let Some(&tex_id) = thumb_ids.get(idx) {
                                                let img =
                                                    egui::Image::new((tex_id, Vec2::splat(46.0)))
                                                        .rounding(Rounding::same(6.0));
                                                let img_resp = ui.add(img);
                                                if img_resp.interact(Sense::click()).clicked() {
                                                    next_selected = Some(idx);
                                                }
                                            }

                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 4.0;
                                                let display_name = if station.name.trim().is_empty()
                                                {
                                                    "未命名电台"
                                                } else {
                                                    station.name.as_str()
                                                };
                                                let name_resp = ui.add(
                                                    egui::Label::new(
                                                        RichText::new(display_name)
                                                            .size(14.0)
                                                            .strong()
                                                            .color(if station.enabled {
                                                                TEXT_PRIMARY
                                                            } else {
                                                                TEXT_MUTED
                                                            }),
                                                    )
                                                    .truncate()
                                                    .sense(Sense::click()),
                                                );
                                                if name_resp.clicked() {
                                                    next_selected = Some(idx);
                                                }

                                                ui.horizontal(|ui| {
                                                    ui.spacing_mut().item_spacing.x = 6.0;
                                                    match badges.get(idx).copied().flatten() {
                                                        Some((1, slot)) => render_pill_badge(
                                                            ui,
                                                            &format!("槽位 {slot}"),
                                                            ACCENT_GOLD.linear_multiply(0.18),
                                                            ACCENT_GOLD,
                                                        ),
                                                        Some((bank, slot)) => render_pill_badge(
                                                            ui,
                                                            &format!("Bank {bank} · 槽位 {slot}"),
                                                            ACCENT_VIOLET.linear_multiply(0.18),
                                                            ACCENT_VIOLET,
                                                        ),
                                                        None => render_pill_badge(
                                                            ui,
                                                            "已停用",
                                                            BG_ELEVATED,
                                                            TEXT_MUTED,
                                                        ),
                                                    }
                                                    ui.label(
                                                        RichText::new(playback_mode_short(
                                                            station.mode,
                                                        ))
                                                        .size(11.0)
                                                        .color(TEXT_MUTED),
                                                    );
                                                });
                                            });

                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    if render_toggle_switch(
                                                        ui,
                                                        &mut station.enabled,
                                                    )
                                                    .changed()
                                                    {
                                                        toggled = true;
                                                    }
                                                },
                                            );
                                        });
                                    });

                                if is_selected {
                                    let stripe = Rect::from_min_max(
                                        frame_resp.response.rect.min + Vec2::new(1.5, 10.0),
                                        Pos2::new(
                                            frame_resp.response.rect.min.x + 4.5,
                                            frame_resp.response.rect.max.y - 10.0,
                                        ),
                                    );
                                    ui.painter().rect_filled(
                                        stripe,
                                        Rounding::same(2.0),
                                        ACCENT_ROSE,
                                    );
                                }

                                if frame_resp.response.interact(Sense::click()).clicked() {
                                    next_selected = Some(idx);
                                }
                                ui.add_space(6.0);
                            }
                        });

                    if toggled {
                        self.dirty = true;
                    }
                    if next_selected != self.selected_station {
                        self.selected_station = next_selected;
                        self.track_search.clear();
                        self.invalidate_previews();
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_CANVAS).inner_margin(Margin {
                left: 12.0,
                right: 0.0,
                top: 0.0,
                bottom: 0.0,
            }))
            .show_inside(ui, |ui| {
                let Some(idx) = self.selected_station else {
                    card_frame().show(ui, |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(48.0);
                                ui.label(
                                    RichText::new("尚未选择电台频道")
                                        .size(17.0)
                                        .strong()
                                        .color(TEXT_SECONDARY),
                                );
                                ui.add_space(8.0);
                                ui.label(
                                    RichText::new("从左侧选择一个电台，或新建一个自定义歌单频道")
                                        .size(13.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(14.0);
                                let add_btn = egui::Button::new(
                                    RichText::new("+ 新建电台").strong().color(Color32::WHITE),
                                )
                                .fill(ACCENT_ROSE)
                                .rounding(Rounding::same(8.0));
                                if ui.add_sized([128.0, 34.0], add_btn).clicked() {
                                    self.add_station();
                                }
                            });
                        });
                    });
                    return;
                };

                if idx >= self.config.stations.len() {
                    self.selected_station = None;
                    return;
                }

                self.ensure_track_scan(idx);
                let hero_tex_id = thumb_ids.get(idx).copied();
                let target_dir = self.target_dir();
                let mut edited = false;
                let mut force_refresh = false;

                // Card A: Hero Station Editor
                card_frame().show(ui, |ui| {
                    let station = &mut self.config.stations[idx];
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 18.0;

                        // Hero Cover Art Column
                        ui.vertical(|ui| {
                            ui.set_max_width(178.0);
                            let cover_size = Vec2::splat(166.0);
                            egui::Frame::none()
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.5_f32, BORDER_STRONG))
                                .rounding(Rounding::same(10.0))
                                .inner_margin(Margin::same(5.0))
                                .show(ui, |ui| {
                                    if let Some(tex_id) = hero_tex_id {
                                        ui.add(
                                            egui::Image::new((tex_id, cover_size))
                                                .rounding(Rounding::same(7.0)),
                                        );
                                    } else {
                                        ui.allocate_space(cover_size);
                                    }
                                });

                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                let pick_btn = egui::Button::new(
                                    RichText::new("更换封面")
                                        .size(12.0)
                                        .strong()
                                        .color(TEXT_PRIMARY),
                                )
                                .fill(BG_ELEVATED)
                                .stroke(Stroke::new(1.0_f32, ACCENT_ROSE.linear_multiply(0.6)))
                                .rounding(Rounding::same(7.0));
                                if ui.add_sized([96.0, 28.0], pick_btn).clicked() {
                                    if let Some(img_path) = rfd::FileDialog::new()
                                        .set_title("选择电台封面图片")
                                        .add_filter(
                                            "图片文件",
                                            &["png", "jpg", "jpeg", "bmp", "webp"],
                                        )
                                        .pick_file()
                                    {
                                        let folder_abs =
                                            resolve_station_path(&station.folder, &target_dir);
                                        let new_icon = match folder_abs.as_deref() {
                                            Some(folder) => prefer_relative_to(
                                                &img_path,
                                                &[folder, target_dir.as_path()],
                                            ),
                                            None => prefer_relative_to(
                                                &img_path,
                                                &[target_dir.as_path()],
                                            ),
                                        };
                                        station.icon = new_icon;
                                        edited = true;
                                        force_refresh = true;
                                    }
                                }

                                let reset_btn = egui::Button::new(
                                    RichText::new("默认").size(12.0).color(TEXT_SECONDARY),
                                )
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
                                .rounding(Rounding::same(7.0));
                                if ui
                                    .add_sized([74.0, 28.0], reset_btn)
                                    .on_hover_text("清除自定义图片，恢复自动生成封面")
                                    .clicked()
                                {
                                    station.icon.clear();
                                    edited = true;
                                    force_refresh = true;
                                }
                            });
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(format!(
                                    "{}×{} 原生电台轮盘封面",
                                    COVER_SIZE, COVER_SIZE
                                ))
                                .size(11.0)
                                .color(TEXT_MUTED),
                            );
                        });

                        // Station Metadata Form Column
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 10.0;
                            let avail_w = ui.available_width();

                            // Row 1: Name + Internal ID
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                let id_w = 156.0_f32;
                                let name_w = (avail_w - id_w - 14.0).max(180.0);

                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    render_field_label(ui, "电台名称（游戏内大字体显示）");
                                    if ui
                                        .add_sized(
                                            [name_w, 30.0],
                                            egui::TextEdit::singleline(&mut station.name)
                                                .margin(Margin::symmetric(10.0, 6.0))
                                                .hint_text("例如：自定义电台 1 / Vice Synth FM"),
                                        )
                                        .changed()
                                    {
                                        edited = true;
                                    }
                                });

                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    render_field_label(ui, "内部 ID");
                                    if ui
                                        .add_sized(
                                            [id_w, 30.0],
                                            egui::TextEdit::singleline(&mut station.id)
                                                .margin(Margin::symmetric(10.0, 6.0))
                                                .hint_text("custom_1"),
                                        )
                                        .changed()
                                    {
                                        edited = true;
                                    }
                                });
                            });

                            // Row 2: Music Folder
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                render_field_label(ui, "音乐文件夹路径");
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 8.0;
                                    let btn_area = 166.0_f32;
                                    let folder_w = (avail_w - btn_area).max(180.0);
                                    if ui
                                        .add_sized(
                                            [folder_w, 30.0],
                                            egui::TextEdit::singleline(&mut station.folder)
                                                .margin(Margin::symmetric(10.0, 6.0))
                                                .hint_text("选择本地音乐文件夹或相对路径"),
                                        )
                                        .changed()
                                    {
                                        edited = true;
                                    }
                                    if ui
                                        .add_sized([86.0, 30.0], egui::Button::new("选择目录..."))
                                        .clicked()
                                    {
                                        if let Some(folder) = rfd::FileDialog::new()
                                            .set_title("选择电台音乐文件夹")
                                            .pick_folder()
                                        {
                                            station.folder = prefer_relative_to(
                                                &folder,
                                                &[target_dir.as_path()],
                                            );
                                            edited = true;
                                            force_refresh = true;
                                        }
                                    }
                                    if ui
                                        .add_sized([64.0, 30.0], egui::Button::new("刷新"))
                                        .clicked()
                                    {
                                        force_refresh = true;
                                    }
                                });
                            });

                            // Row 3: Playback Mode + Channel Volume
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 20.0;

                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    render_field_label(ui, "播放模式");
                                    if render_mode_segmented(ui, &mut station.mode) {
                                        edited = true;
                                    }
                                });

                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    ui.horizontal(|ui| {
                                        render_field_label(ui, "频道音量");
                                        render_pill_badge(
                                            ui,
                                            &format!("{:.0}%", station.volume * 100.0),
                                            BG_ELEVATED,
                                            ACCENT_GOLD,
                                        );
                                    });
                                    let slider = egui::Slider::new(&mut station.volume, 0.0..=2.0)
                                        .show_value(false);
                                    if ui.add(slider).changed() {
                                        edited = true;
                                    }
                                });
                            });

                            // Row 4: Active cover file path hint
                            let icon_display = if station.icon.trim().is_empty() {
                                "封面来源：自动检测文件夹 icon.* 或生成默认几何封面".to_owned()
                            } else {
                                format!("封面图片：{}", station.icon)
                            };
                            ui.add(
                                egui::Label::new(
                                    RichText::new(icon_display).size(11.5).color(TEXT_MUTED),
                                )
                                .truncate(),
                            );
                        });
                    });
                });

                if edited {
                    self.dirty = true;
                }
                if force_refresh {
                    self.invalidate_previews();
                }

                ui.add_space(12.0);

                // Card B: Curated Track List
                card_frame().show(ui, |ui| {
                    let total_tracks = self.track_cache.tracks.len();
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("曲目列表")
                                .size(15.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        render_pill_badge(
                            ui,
                            &format!("{total_tracks} 首"),
                            ACCENT_ROSE.linear_multiply(0.18),
                            ACCENT_ROSE,
                        );
                        ui.label(
                            RichText::new("MP3 · FLAC · WAV · OGG · M4A · AAC · OPUS")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.add_sized(
                                [210.0, 26.0],
                                egui::TextEdit::singleline(&mut self.track_search)
                                    .margin(Margin::symmetric(8.0, 4.0))
                                    .hint_text("搜索歌名 / 歌手 / 文件名..."),
                            );
                        });
                    });

                    ui.add_space(8.0);
                    ui.separator();
                    ui.add_space(6.0);

                    if total_tracks == 0 {
                        ui.add_space(32.0);
                        ui.vertical_centered(|ui| {
                            ui.label(
                                RichText::new("未扫描到受支持的音频文件")
                                    .size(14.0)
                                    .strong()
                                    .color(TEXT_SECONDARY),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("请先选择有效的本地音乐文件夹，然后点击「刷新」")
                                    .size(12.0)
                                    .color(TEXT_MUTED),
                            );
                        });
                        return;
                    }

                    let query = self.track_search.trim().to_lowercase();
                    let filtered: Vec<(usize, &ScannedTrack)> = self
                        .track_cache
                        .tracks
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| {
                            query.is_empty()
                                || t.title.to_lowercase().contains(&query)
                                || t.artist.to_lowercase().contains(&query)
                                || t.file_name.to_lowercase().contains(&query)
                        })
                        .collect();

                    egui::ScrollArea::vertical()
                        .id_salt("track_list_scroll")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let avail_w = ui.available_width();
                            let num_w = 34.0_f32;
                            let fmt_w = 56.0_f32;
                            let remain = (avail_w - num_w - fmt_w - 42.0).max(240.0);
                            let title_w = remain * 0.44;
                            let artist_w = remain * 0.30;
                            let file_w = remain * 0.26;

                            // Column headers
                            ui.horizontal(|ui| {
                                ui.add_space(6.0);
                                ui.add_sized(
                                    [num_w, 20.0],
                                    egui::Label::new(
                                        RichText::new("#").size(11.5).strong().color(TEXT_MUTED),
                                    ),
                                );
                                ui.add_sized(
                                    [title_w, 20.0],
                                    egui::Label::new(
                                        RichText::new("歌曲标题")
                                            .size(11.5)
                                            .strong()
                                            .color(TEXT_MUTED),
                                    ),
                                );
                                ui.add_sized(
                                    [artist_w, 20.0],
                                    egui::Label::new(
                                        RichText::new("艺术家")
                                            .size(11.5)
                                            .strong()
                                            .color(TEXT_MUTED),
                                    ),
                                );
                                ui.add_sized(
                                    [file_w, 20.0],
                                    egui::Label::new(
                                        RichText::new("文件名")
                                            .size(11.5)
                                            .strong()
                                            .color(TEXT_MUTED),
                                    ),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.add_space(8.0);
                                    ui.label(
                                        RichText::new("格式").size(11.5).strong().color(TEXT_MUTED),
                                    );
                                });
                            });
                            ui.add_space(4.0);

                            for (row_idx, (orig_idx, track)) in filtered.into_iter().enumerate() {
                                let row_bg = if row_idx % 2 == 1 {
                                    BG_ROW_ALT
                                } else {
                                    Color32::TRANSPARENT
                                };
                                egui::Frame::none()
                                    .fill(row_bg)
                                    .rounding(Rounding::same(6.0))
                                    .inner_margin(Margin::symmetric(6.0, 5.0))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.add_sized(
                                                [num_w, 20.0],
                                                egui::Label::new(
                                                    RichText::new(format!("{:02}", orig_idx + 1))
                                                        .monospace()
                                                        .size(12.0)
                                                        .color(TEXT_MUTED),
                                                ),
                                            );
                                            let title_str = if track.title.is_empty() {
                                                "-"
                                            } else {
                                                track.title.as_str()
                                            };
                                            ui.add_sized(
                                                [title_w, 20.0],
                                                egui::Label::new(
                                                    RichText::new(title_str)
                                                        .size(13.0)
                                                        .color(TEXT_PRIMARY),
                                                )
                                                .truncate(),
                                            );
                                            let artist_str = if track.artist.is_empty() {
                                                "-"
                                            } else {
                                                track.artist.as_str()
                                            };
                                            ui.add_sized(
                                                [artist_w, 20.0],
                                                egui::Label::new(
                                                    RichText::new(artist_str)
                                                        .size(12.5)
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .truncate(),
                                            );
                                            ui.add_sized(
                                                [file_w, 20.0],
                                                egui::Label::new(
                                                    RichText::new(&track.file_name)
                                                        .size(11.5)
                                                        .color(TEXT_MUTED),
                                                )
                                                .truncate(),
                                            );
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    let ext = audio_format_tag(&track.file_name);
                                                    let (badge_bg, badge_fg) =
                                                        format_badge_color(&ext);
                                                    render_pill_badge(ui, &ext, badge_bg, badge_fg);
                                                },
                                            );
                                        });
                                    });
                            }
                        });
                });
            });
    }

    fn render_global_tab(&mut self, ui: &mut egui::Ui) {
        let mut edited = false;

        egui::ScrollArea::vertical()
            .id_salt("global_settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Card 1: Controls & Shortcuts
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("手柄组合键与键盘快捷键")
                                .size(16.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        render_pill_badge(
                            ui,
                            "原版 & 自定义电台通用",
                            ACCENT_VIOLET.linear_multiply(0.18),
                            ACCENT_VIOLET,
                        );
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui.button("恢复默认快捷键").clicked() {
                                self.config.controls = ControlsConfig::default();
                                self.keybind_buffers =
                                    KeybindBuffers::from_controls(&self.config.controls);
                                edited = true;
                            }
                        });
                    });

                    ui.add_space(6.0);
                    egui::Frame::none()
                        .fill(Color32::from_rgb(24, 22, 36))
                        .stroke(Stroke::new(1.0_f32, ACCENT_VIOLET.linear_multiply(0.35)))
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(12.0, 8.0))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("提示：按住手柄「方向键左 (DpadLeft)」呼出电台轮盘时，组合按 B / X / Y / RT / LT 即可切歌与热重载，零键位冲突。手柄多键用 + 连接（如 DpadLeft+B、DpadLeft+B+Y）；键盘多键用英文逗号分隔（如 Ctrl+], MediaNext）。")
                                    .size(12.0)
                                    .color(TEXT_SECONDARY),
                            );
                        });
                    ui.add_space(12.0);

                    let c = &mut self.config.controls;
                    let k = &mut self.keybind_buffers;
                    let mut rows: [(&str, &str, &mut String, &mut String); 8] = [
                        (
                            "下一首",
                            "自定义与原版 20 个音乐台通用",
                            &mut c.next_track_pad,
                            &mut k.next_track_key,
                        ),
                        (
                            "上一首",
                            "回到历史上一首 / 重播当前曲目",
                            &mut c.prev_track_pad,
                            &mut k.prev_track_key,
                        ),
                        (
                            "暂停 / 继续",
                            "仅作用于自定义电台播放流",
                            &mut c.pause_pad,
                            &mut k.pause_key,
                        ),
                        (
                            "切换播放模式",
                            "随机 → 顺序 → 单曲循环",
                            &mut c.cycle_mode_pad,
                            &mut k.cycle_mode_key,
                        ),
                        (
                            "下一个 Bank",
                            "自定义频道超过 2 个时翻组",
                            &mut c.next_bank_pad,
                            &mut k.next_bank_key,
                        ),
                        (
                            "上一个 Bank",
                            "切回上一组自定义电台频道",
                            &mut c.prev_bank_pad,
                            &mut k.prev_bank_key,
                        ),
                        (
                            "热重载配置",
                            "立即重新读取配置、歌单与封面",
                            &mut c.hot_reload_pad,
                            &mut k.hot_reload_key,
                        ),
                        (
                            "电台总开关",
                            "临时关闭 / 恢复自定义音频注入",
                            &mut c.toggle_master_pad,
                            &mut k.toggle_master_key,
                        ),
                    ];

                    let col_op_w = 220.0_f32;
                    let col_pad_w = 240.0_f32;
                    let col_key_w = (ui.available_width() - col_op_w - col_pad_w - 44.0).max(280.0);

                    // Table header
                    ui.horizontal(|ui| {
                        ui.add_space(8.0);
                        ui.add_sized(
                            [col_op_w, 20.0],
                            egui::Label::new(
                                RichText::new("功能操作")
                                    .size(12.0)
                                    .strong()
                                    .color(TEXT_MUTED),
                            ),
                        );
                        ui.add_space(10.0);
                        ui.add_sized(
                            [col_pad_w, 20.0],
                            egui::Label::new(
                                RichText::new("手柄组合键")
                                    .size(12.0)
                                    .strong()
                                    .color(TEXT_MUTED),
                            ),
                        );
                        ui.add_space(10.0);
                        ui.add_sized(
                            [col_key_w, 20.0],
                            egui::Label::new(
                                RichText::new("键盘快捷键（英文逗号分隔）")
                                    .size(12.0)
                                    .strong()
                                    .color(TEXT_MUTED),
                            ),
                        );
                    });
                    ui.add_space(4.0);

                    for (row_idx, (label, desc, pad_field, key_buf)) in
                        rows.iter_mut().enumerate()
                    {
                        let bg = if row_idx % 2 == 1 {
                            BG_ROW_ALT
                        } else {
                            Color32::TRANSPARENT
                        };
                        egui::Frame::none()
                            .fill(bg)
                            .rounding(Rounding::same(7.0))
                            .inner_margin(Margin::symmetric(8.0, 7.0))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(col_op_w, 34.0),
                                        Layout::top_down(Align::LEFT),
                                        |ui| {
                                            ui.spacing_mut().item_spacing.y = 1.0;
                                            ui.label(
                                                RichText::new(*label)
                                                    .size(13.5)
                                                    .strong()
                                                    .color(TEXT_PRIMARY),
                                            );
                                            ui.label(
                                                RichText::new(*desc)
                                                    .size(11.0)
                                                    .color(TEXT_MUTED),
                                            );
                                        },
                                    );
                                    ui.add_space(10.0);
                                    if ui
                                        .add_sized(
                                            [col_pad_w, 30.0],
                                            egui::TextEdit::singleline(*pad_field)
                                                .margin(Margin::symmetric(10.0, 6.0))
                                                .hint_text("留空表示不绑定手柄"),
                                        )
                                        .changed()
                                    {
                                        edited = true;
                                    }
                                    ui.add_space(10.0);
                                    if ui
                                        .add_sized(
                                            [col_key_w, 30.0],
                                            egui::TextEdit::singleline(*key_buf)
                                                .margin(Margin::symmetric(10.0, 6.0))
                                                .hint_text("例如：Ctrl+], MediaNext"),
                                        )
                                        .changed()
                                    {
                                        edited = true;
                                    }
                                });
                            });
                    }
                });

                ui.add_space(12.0);

                // Card 2: Global Audio & System Settings
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("全局运行与音频设置")
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(10.0);

                    // Setting Row 1: Master Enabled
                    egui::Frame::none()
                        .fill(BG_ROW_ALT)
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.label(
                                        RichText::new("启用自定义电台系统")
                                            .size(13.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new("关闭后 Mod 保持静默直通，完全使用原版电台音频")
                                            .size(11.5)
                                            .color(TEXT_MUTED),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if render_toggle_switch(ui, &mut self.config.enabled).changed()
                                    {
                                        edited = true;
                                    }
                                });
                            });
                        });

                    ui.add_space(8.0);

                    // Setting Row 2: Global Media Keys
                    egui::Frame::none()
                        .fill(BG_ROW_ALT)
                        .rounding(Rounding::same(8.0))
                        .inner_margin(Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    ui.label(
                                        RichText::new("全局媒体键响应")
                                            .size(13.5)
                                            .strong()
                                            .color(TEXT_PRIMARY),
                                    );
                                    ui.label(
                                        RichText::new(
                                            "允许游戏窗口失焦时仍响应键盘 MediaNext / MediaPrev / MediaPlayPause",
                                        )
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                    );
                                });
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if render_toggle_switch(
                                        ui,
                                        &mut self.config.controls.global_media_keys,
                                    )
                                    .changed()
                                    {
                                        edited = true;
                                    }
                                });
                            });
                        });

                    ui.add_space(12.0);

                    // Setting Row 3: Master Volume + Default Playback Mode + Log Level
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(28.0, 12.0);

                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 5.0;
                            ui.horizontal(|ui| {
                                render_field_label(ui, "全局主音量");
                                render_pill_badge(
                                    ui,
                                    &format!("{:.0}%", self.config.master_volume * 100.0),
                                    BG_ELEVATED,
                                    ACCENT_GOLD,
                                );
                            });
                            let slider =
                                egui::Slider::new(&mut self.config.master_volume, 0.0..=2.0)
                                    .show_value(false);
                            if ui.add(slider).changed() {
                                edited = true;
                            }
                        });

                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 5.0;
                            render_field_label(ui, "默认播放模式");
                            if render_mode_segmented(ui, &mut self.config.default_mode) {
                                edited = true;
                            }
                        });

                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 5.0;
                            render_field_label(ui, "日志级别");
                            egui::Frame::none()
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.0_f32, BORDER_HAIRLINE))
                                .rounding(Rounding::same(8.0))
                                .inner_margin(Margin::same(3.0))
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 3.0;
                                        for level in LOG_LEVELS {
                                            let active = self.config.log_level == level;
                                            let btn = egui::Button::new(
                                                RichText::new(level).size(12.0).color(if active {
                                                    Color32::WHITE
                                                } else {
                                                    TEXT_SECONDARY
                                                }),
                                            )
                                            .fill(if active {
                                                BG_HOVER
                                            } else {
                                                Color32::TRANSPARENT
                                            })
                                            .stroke(if active {
                                                Stroke::new(1.0_f32, BORDER_STRONG)
                                            } else {
                                                Stroke::NONE
                                            })
                                            .rounding(Rounding::same(6.0));
                                            if ui.add(btn).clicked() && !active {
                                                self.config.log_level = level.to_owned();
                                                edited = true;
                                            }
                                        }
                                    });
                                });
                        });
                    });
                });
            });

        if edited {
            self.keybind_buffers
                .sync_to_controls(&mut self.config.controls);
            self.dirty = true;
        }
    }

    fn render_deploy_tab(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("deploy_settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if !self.has_target_dir() {
                    egui::Frame::none()
                        .fill(Color32::from_rgb(24, 22, 42))
                        .stroke(Stroke::new(1.0_f32, ACCENT_VIOLET.linear_multiply(0.55)))
                        .rounding(Rounding::same(10.0))
                        .inner_margin(Margin::symmetric(14.0, 10.0))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                render_pill_badge(
                                    ui,
                                    "首次设置",
                                    ACCENT_VIOLET.linear_multiply(0.24),
                                    ACCENT_VIOLET,
                                );
                                ui.label(
                                    RichText::new(
                                        "请选择您的启动器 mods 文件夹（推荐）或 GTA VI 游戏根目录，然后点击「一键安装 / 更新 Mod」。所选目录会自动记住。",
                                    )
                                    .size(12.5)
                                    .color(TEXT_PRIMARY),
                                );
                            });
                        });
                    ui.add_space(12.0);
                }

                // Card 1: Deployment mode cards
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("1. 选择 Mod 安装模式")
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(8.0);

                    let half_w = ((ui.available_width() - 14.0) * 0.5).max(260.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 14.0;
                        for (mode, title, badge, desc) in [
                            (
                                DeployMode::NativeModsFolder,
                                "启动器 mods 文件夹",
                                Some("推荐"),
                                "直接部署 gta6_custom_radio.dll 至启动器的 mods 目录（如 Vodka / Larp 等），完全不修改游戏本体文件。",
                            ),
                            (
                                DeployMode::GameRootProxy,
                                "游戏根目录代理模式",
                                None,
                                "以 libHttpClient.GDK.dll 代理模式部署至游戏根目录，首次安装自动单次备份原版为 libHttpClient.GDK.orig.dll 并校验 SHA-256。",
                            ),
                        ] {
                            let active = self.deploy_mode == mode;
                            let resp = egui::Frame::none()
                                .fill(if active {
                                    Color32::from_rgb(28, 32, 46)
                                } else {
                                    BG_INPUT
                                })
                                .stroke(Stroke::new(
                                    if active { 1.5_f32 } else { 1.0_f32 },
                                    if active { ACCENT_ROSE } else { BORDER_HAIRLINE },
                                ))
                                .rounding(Rounding::same(10.0))
                                .inner_margin(Margin::same(14.0))
                                .show(ui, |ui| {
                                    ui.set_width(half_w - 30.0);
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            RichText::new(title)
                                                .size(14.5)
                                                .strong()
                                                .color(TEXT_PRIMARY),
                                        );
                                        if let Some(tag) = badge {
                                            render_pill_badge(
                                                ui,
                                                tag,
                                                STATUS_GREEN.linear_multiply(0.16),
                                                STATUS_GREEN,
                                            );
                                        }
                                        ui.with_layout(
                                            Layout::right_to_left(Align::Center),
                                            |ui| {
                                                let dot_color = if active {
                                                    ACCENT_ROSE
                                                } else {
                                                    BORDER_STRONG
                                                };
                                                let (dot_rect, _) = ui.allocate_exact_size(
                                                    Vec2::splat(16.0),
                                                    Sense::hover(),
                                                );
                                                ui.painter().circle_stroke(
                                                    dot_rect.center(),
                                                    7.0,
                                                    Stroke::new(1.5_f32, dot_color),
                                                );
                                                if active {
                                                    ui.painter().circle_filled(
                                                        dot_rect.center(),
                                                        4.0,
                                                        ACCENT_ROSE,
                                                    );
                                                }
                                            },
                                        );
                                    });
                                    ui.add_space(6.0);
                                    ui.label(
                                        RichText::new(desc).size(12.0).color(TEXT_SECONDARY),
                                    );
                                })
                                .response;

                            if resp.interact(Sense::click()).clicked() && self.deploy_mode != mode {
                                self.deploy_mode = mode;
                                self.confirm_uninstall = false;
                                self.persist_prefs();
                                self.refresh_target_flags();
                            }
                        }
                    });
                });

                ui.add_space(12.0);

                // Card 2: Target directory + live status dashboard
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("2. 安装目录与状态检测")
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(10.0);

                    render_field_label(ui, "目标目录（启动器 mods 文件夹或 GTA VI 游戏根目录）");
                    ui.add_space(4.0);
                    let avail_w = ui.available_width();
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let input_w = (avail_w - 318.0).max(220.0);
                        if ui
                            .add_sized(
                                [input_w, 32.0],
                                egui::TextEdit::singleline(&mut self.target_dir_input)
                                    .margin(Margin::symmetric(10.0, 6.0))
                                    .hint_text("例如：C:\\Games\\Launcher\\mods 或 C:\\Games\\GTA6"),
                            )
                            .changed()
                        {
                            self.confirm_uninstall = false;
                            self.refresh_target_flags();
                            self.invalidate_previews();
                        }

                        if ui
                            .add_sized([102.0, 32.0], egui::Button::new("选择目录..."))
                            .clicked()
                        {
                            if let Some(folder) = rfd::FileDialog::new()
                                .set_title("选择启动器 mods 文件夹或 GTA VI 游戏根目录")
                                .pick_folder()
                            {
                                self.target_dir_input = folder.to_string_lossy().into_owned();
                                if folder.join("game_scarlett_master.exe").is_file()
                                    && !folder.join("gta6_custom_radio.dll").is_file()
                                {
                                    self.deploy_mode = DeployMode::GameRootProxy;
                                }
                                self.reload_config_from_target(true);
                            }
                        }

                        if ui
                            .add_sized([96.0, 32.0], egui::Button::new("打开目录"))
                            .on_hover_text("在 Windows 资源管理器中打开当前目录")
                            .clicked()
                        {
                            self.open_target_dir_in_explorer();
                        }

                        if ui
                            .add_sized([96.0, 32.0], egui::Button::new("加载配置"))
                            .clicked()
                        {
                            self.reload_config_from_target(true);
                        }
                    });

                    ui.add_space(14.0);

                    // Live status dashboard
                    let is_installed = match self.deploy_mode {
                        DeployMode::NativeModsFolder => self.install_status.native_mod_dll_exists,
                        DeployMode::GameRootProxy => {
                            self.install_status.proxy_dll_exists
                                && self.install_status.orig_backup_exists
                        }
                    };

                    egui::Frame::none()
                        .fill(BG_ROW_ALT)
                        .rounding(Rounding::same(9.0))
                        .inner_margin(Margin::same(14.0))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 8.0;

                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("当前安装状态：")
                                        .size(12.5)
                                        .color(TEXT_SECONDARY),
                                );
                                if !self.has_target_dir() {
                                    render_pill_badge(
                                        ui,
                                        "尚未选择目标目录",
                                        ACCENT_VIOLET.linear_multiply(0.18),
                                        ACCENT_VIOLET,
                                    );
                                } else if is_installed {
                                    let badge_text = match self.deploy_mode {
                                        DeployMode::NativeModsFolder => {
                                            "✓ 已安装（启动器 mods 模式）"
                                        }
                                        DeployMode::GameRootProxy => "✓ 已安装（游戏根目录代理模式）",
                                    };
                                    render_pill_badge(
                                        ui,
                                        badge_text,
                                        STATUS_GREEN.linear_multiply(0.16),
                                        STATUS_GREEN,
                                    );
                                } else {
                                    render_pill_badge(
                                        ui,
                                        "未安装",
                                        ACCENT_AMBER.linear_multiply(0.18),
                                        ACCENT_AMBER,
                                    );
                                }
                            });

                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("配置文件路径：")
                                        .size(12.5)
                                        .color(TEXT_SECONDARY),
                                );
                                let cfg_display = if self.has_target_dir() {
                                    self.config_path().display().to_string()
                                } else {
                                    "请先选择目标目录".to_owned()
                                };
                                ui.label(
                                    RichText::new(cfg_display)
                                        .monospace()
                                        .size(12.5)
                                        .color(if self.has_target_dir() {
                                            TEXT_PRIMARY
                                        } else {
                                            TEXT_MUTED
                                        }),
                                );
                                if self.has_target_dir() {
                                    if self.install_status.config_exists {
                                        render_pill_badge(
                                            ui,
                                            "已存在",
                                            STATUS_GREEN.linear_multiply(0.16),
                                            STATUS_GREEN,
                                        );
                                    } else {
                                        render_pill_badge(
                                            ui,
                                            "首次安装或保存将自动生成",
                                            ACCENT_AMBER.linear_multiply(0.18),
                                            ACCENT_AMBER,
                                        );
                                    }
                                }
                            });

                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new("源 Mod DLL：")
                                        .size(12.5)
                                        .color(TEXT_SECONDARY),
                                );
                                if let Some(found) = &self.detected_mod_dll {
                                    ui.label(
                                        RichText::new(found.display().to_string())
                                            .monospace()
                                            .size(12.0)
                                            .color(TEXT_PRIMARY),
                                    );
                                    render_pill_badge(
                                        ui,
                                        "已自动定位",
                                        STATUS_GREEN.linear_multiply(0.16),
                                        STATUS_GREEN,
                                    );
                                } else {
                                    ui.label(
                                        RichText::new("未在软件同目录检测到，点击下方安装按钮时可手动选择 .dll")
                                            .size(12.0)
                                            .color(TEXT_MUTED),
                                    );
                                }
                            });

                            if self.deploy_mode == DeployMode::GameRootProxy {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("游戏主程序检测：")
                                            .size(12.5)
                                            .color(TEXT_SECONDARY),
                                    );
                                    if self.install_status.game_exe_exists {
                                        render_pill_badge(
                                            ui,
                                            "✓ 已检测到 game_scarlett_master.exe",
                                            STATUS_GREEN.linear_multiply(0.16),
                                            STATUS_GREEN,
                                        );
                                    } else {
                                        render_pill_badge(
                                            ui,
                                            "⚠ 未检测到 game_scarlett_master.exe",
                                            STATUS_RED.linear_multiply(0.16),
                                            STATUS_RED,
                                        );
                                    }
                                });

                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("原版备份校验：")
                                            .size(12.5)
                                            .color(TEXT_SECONDARY),
                                    );
                                    if self.install_status.orig_backup_exists {
                                        match self.install_status.backup_sha256_verified {
                                            Some(true) => render_pill_badge(
                                                ui,
                                                "✓ libHttpClient.GDK.orig.dll SHA-256 校验通过",
                                                STATUS_GREEN.linear_multiply(0.16),
                                                STATUS_GREEN,
                                            ),
                                            Some(false) => render_pill_badge(
                                                ui,
                                                "⚠ 原版备份 SHA-256 与凭证不一致",
                                                STATUS_RED.linear_multiply(0.18),
                                                STATUS_RED,
                                            ),
                                            None => render_pill_badge(
                                                ui,
                                                "● 已检测到 libHttpClient.GDK.orig.dll",
                                                ACCENT_AMBER.linear_multiply(0.18),
                                                ACCENT_AMBER,
                                            ),
                                        }
                                    } else {
                                        render_pill_badge(
                                            ui,
                                            "首次安装将自动单次备份原版 DLL",
                                            BG_ELEVATED,
                                            TEXT_SECONDARY,
                                        );
                                    }
                                });
                            }
                        });
                });

                ui.add_space(12.0);

                // Card 3: Install / Update & Safe Uninstall actions
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("3. 一键安装 / 更新 与 安全卸载")
                            .size(16.0)
                            .strong()
                            .color(TEXT_PRIMARY),
                    );
                    ui.add_space(10.0);

                    ui.horizontal_wrapped(|ui| {
                        let deploy_btn = egui::Button::new(
                            RichText::new("一键安装 / 更新 Mod")
                                .size(13.5)
                                .strong()
                                .color(Color32::from_rgb(16, 17, 22)),
                        )
                        .fill(ACCENT_GOLD)
                        .rounding(Rounding::same(8.0));
                        if ui.add_sized([186.0, 38.0], deploy_btn).clicked() {
                            self.deploy_mod();
                        }
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("首次安装或升级 Mod DLL 时点击（请先关闭游戏）；日常修改歌单、封面或快捷键只需点右上角「保存并热重载」。")
                                .size(12.0)
                                .color(TEXT_MUTED),
                        );
                    });

                    ui.add_space(12.0);
                    ui.separator();
                    ui.add_space(10.0);

                    ui.horizontal(|ui| {
                        render_toggle_switch(ui, &mut self.uninstall_remove_config);
                        ui.label(
                            RichText::new("卸载时一并删除 custom_radio.toml 与 CustomRadio 目录（默认关闭，保留你的歌单与配置）")
                                .size(12.5)
                                .color(if self.uninstall_remove_config {
                                    ACCENT_AMBER
                                } else {
                                    TEXT_SECONDARY
                                }),
                        );
                    });

                    ui.add_space(10.0);

                    ui.horizontal_wrapped(|ui| {
                        if !self.confirm_uninstall {
                            let uninstall_btn = egui::Button::new(
                                RichText::new("安全卸载 Mod")
                                    .size(13.0)
                                    .strong()
                                    .color(STATUS_RED),
                            )
                            .fill(Color32::from_rgb(38, 20, 24))
                            .stroke(Stroke::new(1.0_f32, STATUS_RED.linear_multiply(0.55)))
                            .rounding(Rounding::same(8.0));
                            if ui.add_sized([138.0, 34.0], uninstall_btn).clicked() {
                                if !self.has_target_dir() {
                                    self.status_toast = Some(StatusToast {
                                        is_error: true,
                                        message: "请先选择要卸载的目标目录".to_owned(),
                                    });
                                } else {
                                    self.confirm_uninstall = true;
                                }
                            }
                            ui.add_space(8.0);
                            let safe_note = match self.deploy_mode {
                                DeployMode::NativeModsFolder => {
                                    "将移除 gta6_custom_radio.dll，绝不修改游戏根目录。"
                                }
                                DeployMode::GameRootProxy => {
                                    "将校验原版备份 SHA-256 并逐字节还原 libHttpClient.GDK.dll 后再清理备份。"
                                }
                            };
                            ui.label(RichText::new(safe_note).size(12.0).color(TEXT_MUTED));
                        } else {
                            let confirm_btn = egui::Button::new(
                                RichText::new("确认立即卸载")
                                    .size(13.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            )
                            .fill(Color32::from_rgb(190, 44, 56))
                            .stroke(Stroke::new(1.0_f32, STATUS_RED))
                            .rounding(Rounding::same(8.0));
                            if ui.add_sized([132.0, 34.0], confirm_btn).clicked() {
                                self.run_uninstall();
                            }
                            let cancel_btn = egui::Button::new(
                                RichText::new("取消").size(12.5).color(TEXT_SECONDARY),
                            )
                            .fill(BG_ELEVATED)
                            .rounding(Rounding::same(8.0));
                            if ui.add_sized([68.0, 34.0], cancel_btn).clicked() {
                                self.confirm_uninstall = false;
                            }
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new(if self.uninstall_remove_config {
                                    "⚠ 将卸载 Mod 并删除配置文件与 CustomRadio 目录，请先确保游戏已关闭！"
                                } else {
                                    "请先确保游戏已关闭（你的歌单和配置将被安全保留）。"
                                })
                                .size(12.0)
                                .color(ACCENT_AMBER),
                            );
                        }
                    });
                });
            });
    }

    fn add_station(&mut self) {
        let id = next_unique_station_id(&self.config.stations);
        let ordinal = self.config.stations.len() + 1;
        self.config.stations.push(StationConfig {
            id,
            name: format!("自定义电台 {ordinal}"),
            folder: String::new(),
            icon: String::new(),
            mode: self.config.default_mode,
            volume: 1.0,
            enabled: true,
        });
        self.selected_station = Some(self.config.stations.len() - 1);
        self.track_search.clear();
        self.dirty = true;
        self.invalidate_previews();
    }

    fn remove_selected_station(&mut self) {
        let Some(idx) = self.selected_station else {
            return;
        };
        if idx >= self.config.stations.len() {
            return;
        }
        self.config.stations.remove(idx);
        self.selected_station = if self.config.stations.is_empty() {
            None
        } else {
            Some(idx.min(self.config.stations.len() - 1))
        };
        self.track_search.clear();
        self.dirty = true;
        self.invalidate_previews();
    }

    fn move_selected_station(&mut self, delta: isize) {
        let Some(idx) = self.selected_station else {
            return;
        };
        let Some(target) = idx.checked_add_signed(delta) else {
            return;
        };
        if target >= self.config.stations.len() {
            return;
        }
        self.config.stations.swap(idx, target);
        self.selected_station = Some(target);
        self.dirty = true;
    }
}

impl eframe::App for RadioManagerApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.render_top_bar(ctx);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG_CANVAS)
                    .inner_margin(Margin::symmetric(16.0, 14.0)),
            )
            .show(ctx, |ui| {
                self.render_toast(ui);

                match self.active_tab {
                    ActiveTab::Stations => self.render_stations_tab(ctx, ui),
                    ActiveTab::GlobalAndControls => self.render_global_tab(ui),
                    ActiveTab::Deploy => self.render_deploy_tab(ui),
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_station(id: &str, enabled: bool) -> StationConfig {
        StationConfig {
            id: id.to_owned(),
            name: id.to_owned(),
            folder: String::new(),
            icon: String::new(),
            mode: PlaybackMode::Shuffle,
            volume: 1.0,
            enabled,
        }
    }

    #[test]
    fn test_compute_slot_badges_skips_disabled_and_maps_banks_of_two() {
        let stations = vec![
            make_station("s1", true),
            make_station("s2", false),
            make_station("s3", true),
            make_station("s4", true),
            make_station("s5", true),
        ];

        assert_eq!(
            compute_slot_badges(&stations),
            vec![Some((1, 1)), None, Some((1, 2)), Some((2, 1)), Some((2, 2)),]
        );
    }

    #[test]
    fn test_parse_and_format_key_list_trims_and_ignores_empty_entries() {
        let parsed = parse_key_list(" Ctrl+] , , MediaNext ,  ");
        assert_eq!(parsed, vec!["Ctrl+]", "MediaNext"]);
        assert_eq!(format_key_list(&parsed), "Ctrl+], MediaNext");
    }

    #[test]
    fn test_audio_format_tag_extracts_uppercase_extension_or_fallback() {
        assert_eq!(audio_format_tag("01 - Song.flac"), "FLAC");
        assert_eq!(audio_format_tag("track.MP3"), "MP3");
        assert_eq!(audio_format_tag("README"), "AUDIO");
    }

    #[test]
    fn test_next_unique_station_id_avoids_collisions() {
        let stations = vec![
            make_station("custom_1", true),
            make_station("custom_3", true),
        ];
        assert_eq!(next_unique_station_id(&stations), "custom_2");
    }

    #[test]
    fn test_scan_station_tracks_filters_supported_audio_and_sorts_deterministically() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("gta6_scan_tracks_{}_{}", std::process::id(), nanos));
        let music_dir = root.join("MyStation");
        fs::create_dir_all(&music_dir).expect("mkdir music");

        fs::write(music_dir.join("02 - Artist B - Song Two.mp3"), b"not_audio").expect("write mp3");
        fs::write(music_dir.join("01 - Song One.flac"), b"not_audio").expect("write flac");
        fs::write(music_dir.join("cover.png"), b"png").expect("write png");
        fs::write(music_dir.join("notes.txt"), b"txt").expect("write txt");

        let tracks = scan_station_tracks("MyStation", &root);
        assert_eq!(tracks.len(), 2);
        assert_eq!(tracks[0].file_name, "01 - Song One.flac");
        assert_eq!(tracks[0].artist, "01");
        assert_eq!(tracks[0].title, "Song One");
        assert_eq!(tracks[1].file_name, "02 - Artist B - Song Two.mp3");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn test_prefer_relative_to_uses_forward_slashes_or_falls_back_to_absolute() {
        let base = Path::new(r"C:\Games\Launcher\mods");
        let inside = Path::new(r"C:\Games\Launcher\mods\Radio\cover.png");
        let outside = Path::new(r"C:\Music\cover.png");

        assert_eq!(prefer_relative_to(inside, &[base]), "Radio/cover.png");
        assert_eq!(prefer_relative_to(outside, &[base]), r"C:\Music\cover.png");
    }
}
