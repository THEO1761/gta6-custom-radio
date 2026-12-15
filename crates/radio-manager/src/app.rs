use std::fs;
use std::path::{Path, PathBuf};

use eframe::egui::{self, Color32, Margin, RichText, Rounding, Stroke, Vec2};
use radio_core::config::{ControlsConfig, PlaybackMode, RadioConfig, StationConfig};
use radio_core::cover::{load_or_generate_cover, COVER_SIZE};
use radio_core::metadata::{is_supported_audio, read_track_meta};

use radio_manager::deploy::{
    deploy_mod_dll, detect_default_mods_or_game_dir, find_built_mod_dll, DeployMode,
};
use radio_manager::fonts::install_chinese_fonts;

const NATIVE_SLOTS_PER_BANK: usize = 2;
const CONFIG_FILE_NAME: &str = "custom_radio.toml";
const LOG_LEVELS: [&str; 4] = ["info", "debug", "warn", "error"];

const BG_DARK: Color32 = Color32::from_rgb(18, 19, 22); // #121316
const BG_SURFACE: Color32 = Color32::from_rgb(26, 28, 34); // #1a1c22
const BG_INPUT: Color32 = Color32::from_rgb(14, 15, 18);
const BORDER_SUBTLE: Color32 = Color32::from_rgb(46, 50, 62);
const ACCENT_GOLD: Color32 = Color32::from_rgb(240, 185, 11); // #f0b90b
const TEXT_PRIMARY: Color32 = Color32::from_rgb(236, 238, 242);
const TEXT_MUTED: Color32 = Color32::from_rgb(154, 160, 172);
const STATUS_GREEN: Color32 = Color32::from_rgb(76, 195, 120);
const STATUS_RED: Color32 = Color32::from_rgb(235, 87, 87);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    Stations,
    GlobalAndControls,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScannedTrack {
    pub file_name: String,
    pub title: String,
    pub artist: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CoverCacheKey {
    target_dir: PathBuf,
    id: String,
    name: String,
    folder: String,
    icon: String,
}

#[derive(Default)]
struct CoverCache {
    key: Option<CoverCacheKey>,
    texture: Option<egui::TextureHandle>,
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

/// Applies the dark Rockstar-inspired palette and Chinese system fonts.
pub fn configure_context(ctx: &egui::Context) {
    install_chinese_fonts(ctx);

    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_DARK;
    visuals.panel_fill = BG_DARK;
    visuals.extreme_bg_color = BG_INPUT;
    visuals.faint_bg_color = BG_SURFACE;
    visuals.selection.bg_fill = ACCENT_GOLD.linear_multiply(0.28);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_GOLD);
    visuals.widgets.noninteractive.bg_fill = BG_SURFACE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(34, 37, 46);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(46, 50, 62);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_GOLD);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.bg_fill = Color32::from_rgb(56, 60, 74);
    visuals.widgets.active.bg_stroke = Stroke::new(1.5_f32, ACCENT_GOLD);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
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

fn render_playback_mode_combo(ui: &mut egui::Ui, id: &str, mode: &mut PlaybackMode) -> bool {
    let mut changed = false;
    egui::ComboBox::from_id_salt(id)
        .selected_text(playback_mode_label(*mode))
        .show_ui(ui, |ui| {
            for candidate in [
                PlaybackMode::Shuffle,
                PlaybackMode::Sequential,
                PlaybackMode::RepeatOne,
            ] {
                if ui
                    .selectable_value(mode, candidate, playback_mode_label(candidate))
                    .changed()
                {
                    changed = true;
                }
            }
        });
    changed
}

fn card_frame() -> egui::Frame {
    egui::Frame::none()
        .fill(BG_SURFACE)
        .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
        .rounding(Rounding::same(6.0))
        .inner_margin(Margin::same(12.0))
}

pub struct RadioManagerApp {
    deploy_mode: DeployMode,
    target_dir_input: String,
    config: RadioConfig,
    keybind_buffers: KeybindBuffers,
    selected_station: Option<usize>,
    active_tab: ActiveTab,
    dirty: bool,
    config_exists: bool,
    game_exe_detected: bool,
    status_toast: Option<StatusToast>,
    detected_mod_dll: Option<PathBuf>,
    cover_cache: CoverCache,
    track_cache: TrackCache,
}

impl RadioManagerApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        configure_context(&cc.egui_ctx);

        let default_dir = detect_default_mods_or_game_dir();
        let target_dir_input = default_dir.to_string_lossy().into_owned();
        let detected_mod_dll = find_built_mod_dll();

        let mut app = Self {
            deploy_mode: DeployMode::NativeModsFolder,
            target_dir_input,
            config: RadioConfig::default(),
            keybind_buffers: KeybindBuffers::from_controls(&ControlsConfig::default()),
            selected_station: None,
            active_tab: ActiveTab::Stations,
            dirty: false,
            config_exists: false,
            game_exe_detected: false,
            status_toast: None,
            detected_mod_dll,
            cover_cache: CoverCache::default(),
            track_cache: TrackCache::default(),
        };

        app.reload_config_from_target(false);
        app
    }

    fn target_dir(&self) -> PathBuf {
        let trimmed = self.target_dir_input.trim();
        if trimmed.is_empty() {
            PathBuf::from(".")
        } else {
            PathBuf::from(trimmed)
        }
    }

    fn config_path(&self) -> PathBuf {
        self.target_dir().join(CONFIG_FILE_NAME)
    }

    fn refresh_target_flags(&mut self) {
        let dir = self.target_dir();
        self.config_exists = dir.join(CONFIG_FILE_NAME).is_file();
        self.game_exe_detected = dir.join("game_scarlett_master.exe").is_file();
    }

    fn reload_config_from_target(&mut self, notify_user: bool) {
        self.refresh_target_flags();
        self.detected_mod_dll = find_built_mod_dll();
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
                self.invalidate_previews();
                if notify_user {
                    let msg = if self.config_exists {
                        format!("已加载配置: {}", path.display())
                    } else {
                        format!("目录暂无 {CONFIG_FILE_NAME}，已初始化默认配置")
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
                    message: format!("读取配置失败 ({})，暂以默认配置显示: {err}", path.display()),
                });
            }
        }
    }

    fn save_config(&mut self) {
        self.keybind_buffers
            .sync_to_controls(&mut self.config.controls);
        let path = self.config_path();
        match self.config.save(&path) {
            Ok(()) => {
                self.dirty = false;
                self.refresh_target_flags();
                self.status_toast = Some(StatusToast {
                    is_error: false,
                    message: format!("配置已保存至 {}（游戏内约 1 秒自动热重载）", path.display()),
                });
            }
            Err(err) => {
                self.status_toast = Some(StatusToast {
                    is_error: true,
                    message: format!("保存配置失败: {err}"),
                });
            }
        }
    }

    fn deploy_mod(&mut self) {
        self.detected_mod_dll = find_built_mod_dll();
        let source_dll = match self.detected_mod_dll.clone() {
            Some(path) => path,
            None => match rfd::FileDialog::new()
                .set_title("选择编译好的 Mod DLL (proxy_libhttpclient.dll / gta6_custom_radio.dll)")
                .add_filter("DLL 动态库", &["dll"])
                .pick_file()
            {
                Some(path) => path,
                None => {
                    self.status_toast = Some(StatusToast {
                        is_error: true,
                        message: "已取消部署：未找到或未选择源 DLL 文件".to_owned(),
                    });
                    return;
                }
            },
        };

        let target_dir = self.target_dir();
        match deploy_mod_dll(&source_dll, &target_dir, self.deploy_mode) {
            Ok(dest) => {
                self.refresh_target_flags();
                self.status_toast = Some(StatusToast {
                    is_error: false,
                    message: format!(
                        "Mod 部署成功: {} <- {}",
                        dest.display(),
                        source_dll.display()
                    ),
                });
            }
            Err(err) => {
                self.status_toast = Some(StatusToast {
                    is_error: true,
                    message: format!("Mod 部署失败: {err}"),
                });
            }
        }
    }

    fn invalidate_previews(&mut self) {
        self.cover_cache.key = None;
        self.track_cache.scanned_for = None;
    }

    fn ensure_cover_texture(&mut self, ctx: &egui::Context, station_idx: usize) {
        let target_dir = self.target_dir();
        let Some(station) = self.config.stations.get(station_idx) else {
            return;
        };
        let key = CoverCacheKey {
            target_dir: target_dir.clone(),
            id: station.id.clone(),
            name: station.name.clone(),
            folder: station.folder.clone(),
            icon: station.icon.clone(),
        };

        if self.cover_cache.key.as_ref() == Some(&key) {
            return;
        }

        let cover = load_or_generate_cover(station, &target_dir);
        let color_image = egui::ColorImage::from_rgba_unmultiplied(
            [cover.width as usize, cover.height as usize],
            &cover.rgba,
        );
        let texture = ctx.load_texture(
            "station_cover_preview",
            color_image,
            egui::TextureOptions::LINEAR,
        );
        self.cover_cache.key = Some(key);
        self.cover_cache.texture = Some(texture);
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

    fn render_header(&mut self, ui: &mut egui::Ui) {
        card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("GTA 6 自定义电台管理器")
                        .size(19.0)
                        .strong()
                        .color(ACCENT_GOLD),
                );
                ui.label(
                    RichText::new("独立桌面配置与一键部署客户端")
                        .size(12.0)
                        .color(TEXT_MUTED),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if self.dirty {
                        ui.label(
                            RichText::new("● 有未保存修改")
                                .size(12.0)
                                .strong()
                                .color(ACCENT_GOLD),
                        );
                    }
                });
            });

            ui.add_space(6.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("部署模式:").color(TEXT_MUTED));
                if ui
                    .selectable_label(
                        self.deploy_mode == DeployMode::NativeModsFolder,
                        "启动器 mods 文件夹 (推荐)",
                    )
                    .clicked()
                {
                    self.deploy_mode = DeployMode::NativeModsFolder;
                }
                if ui
                    .selectable_label(
                        self.deploy_mode == DeployMode::GameRootProxy,
                        "游戏根目录代理",
                    )
                    .clicked()
                {
                    self.deploy_mode = DeployMode::GameRootProxy;
                }

                ui.separator();
                ui.label(RichText::new("目标目录:").color(TEXT_MUTED));
                let dir_edit = egui::TextEdit::singleline(&mut self.target_dir_input)
                    .desired_width(340.0)
                    .hint_text("选择 Vodka mods 文件夹或 GTA 6 游戏根目录");
                if ui.add(dir_edit).changed() {
                    self.refresh_target_flags();
                    self.invalidate_previews();
                }

                if ui.button("选择目录...").clicked() {
                    if let Some(folder) = rfd::FileDialog::new()
                        .set_title("选择 Vodka mods 文件夹或游戏根目录")
                        .pick_folder()
                    {
                        self.target_dir_input = folder.to_string_lossy().into_owned();
                        self.reload_config_from_target(true);
                    }
                }

                if ui.button("加载配置").clicked() {
                    self.reload_config_from_target(true);
                }
            });

            ui.add_space(4.0);

            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal_wrapped(|ui| {
                        let config_path = self.config_path();
                        ui.label(RichText::new("配置文件:").color(TEXT_MUTED));
                        ui.monospace(config_path.display().to_string());

                        if !self.config_exists {
                            ui.label(
                                RichText::new("（首次保存将自动生成）")
                                    .size(12.0)
                                    .color(ACCENT_GOLD),
                            );
                        } else {
                            ui.label(RichText::new("（已存在）").size(12.0).color(STATUS_GREEN));
                        }
                    });

                    if self.deploy_mode == DeployMode::GameRootProxy {
                        if self.game_exe_detected {
                            ui.label(
                                RichText::new("✓ 已检测到 game_scarlett_master.exe")
                                    .size(12.0)
                                    .color(STATUS_GREEN),
                            );
                        } else {
                            ui.label(
                                RichText::new("⚠ 未检测到 game_scarlett_master.exe")
                                    .size(12.0)
                                    .color(STATUS_RED),
                            );
                        }
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let deploy_btn = egui::Button::new(
                        RichText::new("部署 / 更新 Mod")
                            .strong()
                            .color(Color32::from_rgb(18, 19, 22)),
                    )
                    .fill(ACCENT_GOLD);
                    let mut deploy_resp = ui.add(deploy_btn);
                    if let Some(found) = &self.detected_mod_dll {
                        deploy_resp =
                            deploy_resp.on_hover_text(format!("将自动部署: {}", found.display()));
                    } else {
                        deploy_resp = deploy_resp
                            .on_hover_text("未自动检测到本地 DLL，点击后可手动选择 .dll 文件");
                    }
                    if deploy_resp.clicked() {
                        self.deploy_mod();
                    }

                    let save_btn = egui::Button::new(
                        RichText::new("保存配置 (热重载)")
                            .strong()
                            .color(Color32::WHITE),
                    )
                    .fill(Color32::from_rgb(44, 118, 72));
                    if ui.add(save_btn).clicked() {
                        self.save_config();
                    }
                });
            });
        });

        if let Some(toast) = self.status_toast.clone() {
            ui.add_space(6.0);
            let (bg, border, text_color) = if toast.is_error {
                (
                    Color32::from_rgb(48, 22, 24),
                    STATUS_RED,
                    Color32::from_rgb(255, 195, 195),
                )
            } else {
                (
                    Color32::from_rgb(20, 44, 30),
                    STATUS_GREEN,
                    Color32::from_rgb(198, 245, 214),
                )
            };
            egui::Frame::none()
                .fill(bg)
                .stroke(Stroke::new(1.0_f32, border))
                .rounding(Rounding::same(5.0))
                .inner_margin(Margin::symmetric(10.0, 6.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&toast.message).color(text_color));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("关闭").clicked() {
                                self.status_toast = None;
                            }
                        });
                    });
                });
        }
    }

    fn render_tabs(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let tab_btn = |ui: &mut egui::Ui, active: bool, label: &str| {
                let text = RichText::new(label).size(14.0).strong().color(if active {
                    Color32::from_rgb(18, 19, 22)
                } else {
                    TEXT_PRIMARY
                });
                let fill = if active { ACCENT_GOLD } else { BG_SURFACE };
                ui.add(egui::Button::new(text).fill(fill))
            };

            if tab_btn(ui, self.active_tab == ActiveTab::Stations, "电台频道管理").clicked() {
                self.active_tab = ActiveTab::Stations;
            }
            if tab_btn(
                ui,
                self.active_tab == ActiveTab::GlobalAndControls,
                "全局设置与快捷键",
            )
            .clicked()
            {
                self.active_tab = ActiveTab::GlobalAndControls;
            }
        });
    }

    fn render_stations_tab(&mut self, ctx: &egui::Context, ui: &mut egui::Ui) {
        egui::SidePanel::left("stations_sidebar")
            .resizable(false)
            .exact_width(290.0)
            .frame(egui::Frame::none().fill(BG_DARK))
            .show_inside(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("+ 新建电台").clicked() {
                            self.add_station();
                        }

                        let has_sel = self.selected_station.is_some();
                        if ui
                            .add_enabled(has_sel, egui::Button::new("删除选中"))
                            .clicked()
                        {
                            self.remove_selected_station();
                        }

                        let can_up = matches!(self.selected_station, Some(i) if i > 0);
                        if ui.add_enabled(can_up, egui::Button::new("上移")).clicked() {
                            self.move_selected_station(-1);
                        }

                        let can_down = matches!(
                            self.selected_station,
                            Some(i) if i + 1 < self.config.stations.len()
                        );
                        if ui
                            .add_enabled(can_down, egui::Button::new("下移"))
                            .clicked()
                        {
                            self.move_selected_station(1);
                        }
                    });

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    let badges = compute_slot_badges(&self.config.stations);
                    let mut next_selected = self.selected_station;
                    let mut toggled = false;

                    egui::ScrollArea::vertical()
                        .id_salt("stations_scroll_list")
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            if self.config.stations.is_empty() {
                                ui.add_space(16.0);
                                ui.label(
                                    RichText::new("暂无电台频道\n点击上方「+ 新建电台」添加")
                                        .color(TEXT_MUTED),
                                );
                                return;
                            }

                            for (idx, station) in self.config.stations.iter_mut().enumerate() {
                                let is_selected = self.selected_station == Some(idx);
                                let bg = if is_selected {
                                    Color32::from_rgb(42, 45, 56)
                                } else {
                                    BG_INPUT
                                };
                                let stroke = if is_selected {
                                    Stroke::new(1.5_f32, ACCENT_GOLD)
                                } else {
                                    Stroke::new(1.0_f32, BORDER_SUBTLE)
                                };

                                let resp = egui::Frame::none()
                                    .fill(bg)
                                    .stroke(stroke)
                                    .rounding(Rounding::same(5.0))
                                    .inner_margin(Margin::symmetric(8.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            if ui.checkbox(&mut station.enabled, "").changed() {
                                                toggled = true;
                                            }
                                            let display_name = if station.name.trim().is_empty() {
                                                "未命名电台"
                                            } else {
                                                station.name.as_str()
                                            };
                                            let name_btn = ui.selectable_label(
                                                is_selected,
                                                RichText::new(display_name).strong().color(
                                                    if station.enabled {
                                                        TEXT_PRIMARY
                                                    } else {
                                                        TEXT_MUTED
                                                    },
                                                ),
                                            );
                                            if name_btn.clicked() {
                                                next_selected = Some(idx);
                                            }
                                        });

                                        ui.horizontal(|ui| {
                                            let badge_text =
                                                match badges.get(idx).copied().flatten() {
                                                    Some((bank, slot)) => {
                                                        format!("Bank {bank} · 槽位 {slot}")
                                                    }
                                                    None => "已禁用".to_owned(),
                                                };
                                            let badge_color =
                                                if badges.get(idx).copied().flatten().is_some() {
                                                    ACCENT_GOLD
                                                } else {
                                                    TEXT_MUTED
                                                };
                                            ui.label(
                                                RichText::new(badge_text)
                                                    .size(11.5)
                                                    .color(badge_color),
                                            );
                                            if !station.id.trim().is_empty() {
                                                ui.label(
                                                    RichText::new(format!("({})", station.id))
                                                        .size(11.0)
                                                        .color(TEXT_MUTED),
                                                );
                                            }
                                        });
                                    });

                                if resp.response.interact(egui::Sense::click()).clicked() {
                                    next_selected = Some(idx);
                                }
                                ui.add_space(4.0);
                            }
                        });

                    if toggled {
                        self.dirty = true;
                    }
                    if next_selected != self.selected_station {
                        self.selected_station = next_selected;
                        self.invalidate_previews();
                    }
                });
            });

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG_DARK).inner_margin(Margin {
                left: 8.0,
                right: 0.0,
                top: 0.0,
                bottom: 0.0,
            }))
            .show_inside(ui, |ui| {
                let Some(idx) = self.selected_station else {
                    card_frame().show(ui, |ui| {
                        ui.centered_and_justified(|ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(40.0);
                                ui.label(
                                    RichText::new("尚未选择电台频道")
                                        .size(16.0)
                                        .color(TEXT_MUTED),
                                );
                                ui.add_space(8.0);
                                if ui.button("+ 新建电台").clicked() {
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

                self.ensure_cover_texture(ctx, idx);
                self.ensure_track_scan(idx);

                let target_dir = self.target_dir();
                let mut edited = false;
                let mut force_refresh = false;

                card_frame().show(ui, |ui| {
                    let station = &mut self.config.stations[idx];
                    ui.horizontal(|ui| {
                        // Cover preview column
                        ui.vertical(|ui| {
                            ui.set_max_width(188.0);
                            let preview_size = Vec2::splat(176.0);
                            egui::Frame::none()
                                .fill(BG_INPUT)
                                .stroke(Stroke::new(1.0_f32, BORDER_SUBTLE))
                                .rounding(Rounding::same(6.0))
                                .inner_margin(Margin::same(4.0))
                                .show(ui, |ui| {
                                    if let Some(tex) = &self.cover_cache.texture {
                                        ui.image((tex.id(), preview_size));
                                    } else {
                                        ui.allocate_space(preview_size);
                                    }
                                });
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!("{}x{} RGBA 预览", COVER_SIZE, COVER_SIZE))
                                    .size(11.0)
                                    .color(TEXT_MUTED),
                            );
                            if ui
                                .add_sized([184.0, 26.0], egui::Button::new("选择封面图..."))
                                .clicked()
                            {
                                if let Some(img_path) = rfd::FileDialog::new()
                                    .set_title("选择电台封面图片")
                                    .add_filter("图片文件", &["png", "jpg", "jpeg", "bmp", "webp"])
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
                            if ui
                                .add_sized([184.0, 26.0], egui::Button::new("恢复默认黑白封面"))
                                .clicked()
                            {
                                station.icon.clear();
                                edited = true;
                                force_refresh = true;
                            }
                        });

                        ui.add_space(12.0);

                        // Station metadata form
                        ui.vertical(|ui| {
                            egui::Grid::new("station_editor_grid")
                                .num_columns(2)
                                .spacing([12.0, 8.0])
                                .show(ui, |ui| {
                                    ui.label("电台名称:");
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut station.name)
                                                .desired_width(300.0)
                                                .hint_text("例如: Night Drive FM"),
                                        )
                                        .changed()
                                    {
                                        edited = true;
                                    }
                                    ui.end_row();

                                    ui.label("内部 ID:");
                                    if ui
                                        .add(
                                            egui::TextEdit::singleline(&mut station.id)
                                                .desired_width(300.0)
                                                .hint_text("唯一英文/数字标识，如 night_drive"),
                                        )
                                        .changed()
                                    {
                                        edited = true;
                                    }
                                    ui.end_row();

                                    ui.label("音乐文件夹:");
                                    ui.horizontal(|ui| {
                                        if ui
                                            .add(
                                                egui::TextEdit::singleline(&mut station.folder)
                                                    .desired_width(240.0)
                                                    .hint_text("相对目录或绝对路径"),
                                            )
                                            .changed()
                                        {
                                            edited = true;
                                        }
                                        if ui.button("选择文件夹...").clicked() {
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
                                        if ui.button("刷新曲目").clicked() {
                                            force_refresh = true;
                                        }
                                    });
                                    ui.end_row();

                                    ui.label("播放模式:");
                                    if render_playback_mode_combo(
                                        ui,
                                        "station_playback_mode",
                                        &mut station.mode,
                                    ) {
                                        edited = true;
                                    }
                                    ui.end_row();

                                    ui.label("频道音量:");
                                    let slider = egui::Slider::new(&mut station.volume, 0.0..=2.0)
                                        .custom_formatter(|v, _| format!("{:.0}%", v * 100.0));
                                    if ui.add(slider).changed() {
                                        edited = true;
                                    }
                                    ui.end_row();

                                    ui.label("封面配置:");
                                    let icon_display = if station.icon.trim().is_empty() {
                                        "自动检测文件夹 icon.* 或生成黑白几何封面"
                                    } else {
                                        station.icon.as_str()
                                    };
                                    ui.label(RichText::new(icon_display).size(12.0).color(TEXT_MUTED));
                                    ui.end_row();
                                });
                        });
                    });
                });

                if edited {
                    self.dirty = true;
                }
                if force_refresh {
                    self.invalidate_previews();
                }

                ui.add_space(8.0);

                // Track list preview card
                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "曲目列表预览 ({} 首)",
                                self.track_cache.tracks.len()
                            ))
                            .strong()
                            .color(ACCENT_GOLD),
                        );
                        ui.label(
                            RichText::new("支持 MP3 / FLAC / WAV / OGG / M4A / AAC / OPUS")
                                .size(11.5)
                                .color(TEXT_MUTED),
                        );
                    });

                    ui.add_space(6.0);
                    ui.separator();
                    ui.add_space(4.0);

                    if self.track_cache.tracks.is_empty() {
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new("未扫描到受支持的音频文件。请设置有效音乐文件夹或点击「刷新曲目」。")
                                .color(TEXT_MUTED),
                        );
                    } else {
                        egui::ScrollArea::vertical()
                            .id_salt("track_list_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                egui::Grid::new("track_list_table")
                                    .num_columns(4)
                                    .striped(true)
                                    .spacing([14.0, 5.0])
                                    .show(ui, |ui| {
                                        ui.label(RichText::new("#").strong().color(TEXT_MUTED));
                                        ui.label(RichText::new("标题").strong().color(TEXT_MUTED));
                                        ui.label(RichText::new("艺术家").strong().color(TEXT_MUTED));
                                        ui.label(RichText::new("文件名").strong().color(TEXT_MUTED));
                                        ui.end_row();

                                        for (idx, track) in self.track_cache.tracks.iter().enumerate() {
                                            ui.label(
                                                RichText::new(format!("{}", idx + 1))
                                                    .color(TEXT_MUTED),
                                            );
                                            ui.label(if track.title.is_empty() {
                                                "-"
                                            } else {
                                                &track.title
                                            });
                                            ui.label(
                                                RichText::new(if track.artist.is_empty() {
                                                    "-"
                                                } else {
                                                    &track.artist
                                                })
                                                .color(TEXT_MUTED),
                                            );
                                            ui.label(
                                                RichText::new(&track.file_name)
                                                    .size(12.0)
                                                    .color(TEXT_MUTED),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                });
            });
    }

    fn render_global_tab(&mut self, ui: &mut egui::Ui) {
        let mut edited = false;

        egui::ScrollArea::vertical()
            .id_salt("global_settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                card_frame().show(ui, |ui| {
                    ui.label(
                        RichText::new("全局运行与音频设置")
                            .size(15.0)
                            .strong()
                            .color(ACCENT_GOLD),
                    );
                    ui.add_space(6.0);

                    egui::Grid::new("global_settings_grid")
                        .num_columns(2)
                        .spacing([16.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("总开关:");
                            if ui
                                .checkbox(&mut self.config.enabled, "启用自定义电台系统")
                                .changed()
                            {
                                edited = true;
                            }
                            ui.end_row();

                            ui.label("全局主音量:");
                            let slider =
                                egui::Slider::new(&mut self.config.master_volume, 0.0..=2.0)
                                    .custom_formatter(|v, _| format!("{:.0}%", v * 100.0));
                            if ui.add(slider).changed() {
                                edited = true;
                            }
                            ui.end_row();

                            ui.label("默认播放模式:");
                            if render_playback_mode_combo(
                                ui,
                                "global_default_mode",
                                &mut self.config.default_mode,
                            ) {
                                edited = true;
                            }
                            ui.end_row();

                            ui.label("日志级别:");
                            egui::ComboBox::from_id_salt("global_log_level")
                                .selected_text(&self.config.log_level)
                                .show_ui(ui, |ui| {
                                    for level in LOG_LEVELS {
                                        if ui
                                            .selectable_value(
                                                &mut self.config.log_level,
                                                level.to_owned(),
                                                level,
                                            )
                                            .changed()
                                        {
                                            edited = true;
                                        }
                                    }
                                });
                            ui.end_row();

                            ui.label("全局媒体键:");
                            if ui
                                .checkbox(
                                    &mut self.config.controls.global_media_keys,
                                    "允许游戏窗口失焦时仍响应 MediaNext / MediaPrev / MediaPlayPause",
                                )
                                .changed()
                            {
                                edited = true;
                            }
                            ui.end_row();
                        });
                });

                ui.add_space(10.0);

                card_frame().show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("手柄组合键与键盘快捷键")
                                .size(15.0)
                                .strong()
                                .color(ACCENT_GOLD),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("恢复默认快捷键").clicked() {
                                self.config.controls = ControlsConfig::default();
                                self.keybind_buffers =
                                    KeybindBuffers::from_controls(&self.config.controls);
                                edited = true;
                            }
                        });
                    });
                    ui.label(
                        RichText::new("手柄组合键用 + 连接（如 DpadLeft+B、DpadLeft+B+Y）；键盘多个快捷键用英文逗号分隔（如 Ctrl+], MediaNext）")
                            .size(12.0)
                            .color(TEXT_MUTED),
                    );
                    ui.add_space(8.0);

                    let c = &mut self.config.controls;
                    let k = &mut self.keybind_buffers;
                    let mut rows: [(&str, &mut String, &mut String); 8] = [
                        ("下一首", &mut c.next_track_pad, &mut k.next_track_key),
                        ("上一首", &mut c.prev_track_pad, &mut k.prev_track_key),
                        ("暂停 / 继续", &mut c.pause_pad, &mut k.pause_key),
                        ("切换播放模式", &mut c.cycle_mode_pad, &mut k.cycle_mode_key),
                        ("下一个 Bank", &mut c.next_bank_pad, &mut k.next_bank_key),
                        ("上一个 Bank", &mut c.prev_bank_pad, &mut k.prev_bank_key),
                        ("热重载配置", &mut c.hot_reload_pad, &mut k.hot_reload_key),
                        ("切换电台总开关", &mut c.toggle_master_pad, &mut k.toggle_master_key),
                    ];

                    egui::Grid::new("controls_bindings_grid")
                        .num_columns(3)
                        .striped(true)
                        .spacing([14.0, 7.0])
                        .show(ui, |ui| {
                            ui.label(RichText::new("功能操作").strong().color(TEXT_MUTED));
                            ui.label(RichText::new("手柄组合键").strong().color(TEXT_MUTED));
                            ui.label(RichText::new("键盘快捷键 (逗号分隔)").strong().color(TEXT_MUTED));
                            ui.end_row();

                            for (label, pad_field, key_buf) in &mut rows {
                                ui.label(*label);
                                if ui
                                    .add_sized(
                                        [220.0, 24.0],
                                        egui::TextEdit::singleline(*pad_field).desired_width(220.0),
                                    )
                                    .changed()
                                {
                                    edited = true;
                                }
                                if ui
                                    .add_sized(
                                        [320.0, 24.0],
                                        egui::TextEdit::singleline(*key_buf).desired_width(320.0),
                                    )
                                    .changed()
                                {
                                    edited = true;
                                }
                                ui.end_row();
                            }
                        });
                });
            });

        if edited {
            self.keybind_buffers
                .sync_to_controls(&mut self.config.controls);
            self.dirty = true;
        }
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
        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG_DARK)
                    .inner_margin(Margin::same(12.0)),
            )
            .show(ctx, |ui| {
                self.render_header(ui);
                ui.add_space(8.0);
                self.render_tabs(ui);
                ui.add_space(8.0);

                match self.active_tab {
                    ActiveTab::Stations => self.render_stations_tab(ctx, ui),
                    ActiveTab::GlobalAndControls => self.render_global_tab(ui),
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
        let base = Path::new(r"D:\GTA6\mods");
        let inside = Path::new(r"D:\GTA6\mods\Radio\cover.png");
        let outside = Path::new(r"C:\Music\cover.png");

        assert_eq!(prefer_relative_to(inside, &[base]), "Radio/cover.png");
        assert_eq!(prefer_relative_to(outside, &[base]), r"C:\Music\cover.png");
    }
}
