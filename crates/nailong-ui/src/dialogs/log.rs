//! 日志窗口。支持多开实例切换、实时跟随、崩溃报告精准关联，以及缺前置一键跳发现页搜索。

use crate::prelude::*;
use crate::{motion, theme as t};
use eframe::egui;
use nailong_core::launch;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 一次最多读日志末尾这么多，几十 MB 的 debug 日志也不会卡住界面。
const TAIL_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Game,
    Crash,
    Launcher,
}

#[derive(Clone, Debug)]
pub enum Outcome {
    Running,
    Exited(i32),
    /// 游戏进程没起来，原因在启动器自己的记录里。
    Failed(String),
}

/// 一局启动记录：日志在哪、属于哪个会话与玩家、什么时候开始/结束、怎么结束的。
#[derive(Clone, Debug)]
pub struct LaunchRecord {
    pub session_id: Option<launch::SessionId>,
    pub row_id: String,
    pub label: String,
    pub player: crate::play::SessionPlayer,
    pub log: PathBuf,
    pub game_dir: PathBuf,
    pub started: SystemTime,
    pub ended: Option<SystemTime>,
    pub pid: Option<u32>,
    pub crash_report: Option<PathBuf>,
    pub missing_mod: Option<String>,
    pub outcome: Outcome,
}

pub(crate) fn is_hs_err_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.starts_with("hs_err_pid") && name.ends_with(".log"))
}

fn path_in_window(path: &Path, started: SystemTime, ended: Option<SystemTime>) -> bool {
    let since = started
        .checked_sub(std::time::Duration::from_secs(2))
        .unwrap_or(UNIX_EPOCH);
    let until = ended.map(|e| e + std::time::Duration::from_secs(2));
    path.metadata()
        .ok()
        .and_then(|m| m.modified().ok())
        .is_some_and(|modified| modified >= since && until.is_none_or(|limit| modified <= limit))
}

/// 查找属于本次启动时间窗 `[started - 2s, ended + 2s]` 内的 `hs_err_pid{pid}.log`，
/// 防止 PID 复用关联到数天前的陈旧崩溃报告。
pub(crate) fn find_valid_hs_err(
    game_dir: &Path,
    pid: u32,
    started: SystemTime,
    ended: Option<SystemTime>,
) -> Option<PathBuf> {
    let hs = game_dir.join(format!("hs_err_pid{pid}.log"));
    (hs.is_file() && path_in_window(&hs, started, ended)).then_some(hs)
}

impl LaunchRecord {
    /// 这次启动关联的崩溃报告：优先用游戏输出精准上报的路径（若为 `hs_err_pid*.log` 同样校验时间窗），
    /// 其次校验时间窗的 `hs_err_pid{pid}.log`，最后在本次启动时间窗内兜底扫描。
    pub fn crash_report(&self) -> Option<PathBuf> {
        if let Some(path) = &self.crash_report {
            let resolved = if path.is_absolute() {
                path.clone()
            } else {
                self.game_dir.join(path)
            };
            if resolved.is_file()
                && (!is_hs_err_path(&resolved)
                    || path_in_window(&resolved, self.started, self.ended))
            {
                return Some(resolved);
            }
        }
        if let Some(pid) = self.pid
            && let Some(hs) = find_valid_hs_err(&self.game_dir, pid, self.started, self.ended)
        {
            return Some(hs);
        }
        let mut found: Vec<PathBuf> = Vec::new();
        for (dir, prefix, ext) in [
            (self.game_dir.join("crash-reports"), "crash-", "txt"),
            (self.game_dir.clone(), "hs_err_pid", "log"),
        ] {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !name.starts_with(prefix) || !name.ends_with(ext) {
                    continue;
                }
                let path = entry.path();
                if path_in_window(&path, self.started, self.ended) {
                    found.push(path);
                }
            }
        }
        // 多候选冲突时不瞎猜，仅采用唯一候选。
        match found.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        }
    }
}

/// 读文件末尾，最多 `TAIL_BYTES`；截断时丢掉开头那半行。
fn read_tail(path: &Path) -> Option<(String, u64)> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if start > 0
        && let Some(cut) = text.find('\n')
    {
        text.drain(..=cut);
    }
    Some((text, len))
}

fn file_sig(path: &Path) -> (u64, u128) {
    std::fs::metadata(path)
        .ok()
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            (m.len(), mtime)
        })
        .unwrap_or((0, 0))
}

fn is_warn_line(line: &str) -> bool {
    line.contains("/WARN]") || line.contains("[WARN]") || line.contains(" WARN ")
}

pub enum LogAction {
    None,
    Close,
    SearchMissing { row_id: String, mod_id: String },
}

pub struct LogView {
    pub tab: Tab,
    pub selected_session: Option<launch::SessionId>,
    errors_only: bool,
    query: String,
    /// 现在显示的文件与 `(selected_session, len, mtime_nanos)`；启动器标签为 None。
    source: Option<PathBuf>,
    source_session: Option<launch::SessionId>,
    len: u64,
    mtime_nanos: u128,
    lines: Vec<String>,
    errors: usize,
    diagnosis: Option<String>,
    missing_mod: Option<String>,
    last_error: Option<String>,
    /// 筛选后显示哪些行，和算它用的条件。
    shown: Vec<usize>,
    shown_key: Option<(bool, String, usize, Option<launch::SessionId>)>,
    checked_at: f64,
    was_running: bool,
}

impl LogView {
    pub fn new(tab: Tab, selected_session: Option<launch::SessionId>) -> Self {
        Self {
            tab,
            selected_session,
            errors_only: false,
            query: String::new(),
            source: None,
            source_session: None,
            len: 0,
            mtime_nanos: 0,
            lines: Vec::new(),
            errors: 0,
            diagnosis: None,
            missing_mod: None,
            last_error: None,
            shown: Vec::new(),
            shown_key: None,
            checked_at: f64::NEG_INFINITY,
            was_running: false,
        }
    }

    fn load_text(&mut self, text: &str, len: u64, mtime_nanos: u128) {
        self.lines = text
            .lines()
            .map(|line| line.replace('\t', "    "))
            .collect();
        self.len = len;
        self.mtime_nanos = mtime_nanos;
        self.errors = self
            .lines
            .iter()
            .filter(|line| launch::is_error_line(line))
            .count();
        self.diagnosis = launch::diagnose(text);
        self.missing_mod = launch::diagnose_missing_mod(text);
        self.last_error = launch::error_lines(text, 1).pop();
        self.shown_key = None;
    }

    /// 切换标签、会话或文件 `(len, mtime_nanos)` 变化时重新读；从运行态转入终态时忽略 1s 节流立刻强刷。
    fn sync(
        &mut self,
        path: Option<PathBuf>,
        session: Option<launch::SessionId>,
        launcher: &[String],
        now: f64,
        live: bool,
        force: bool,
    ) {
        match path {
            None => {
                if self.source.is_some()
                    || self.source_session.is_some()
                    || self.lines.len() != launcher.len()
                {
                    self.source = None;
                    self.source_session = None;
                    let text = launcher.join("\n");
                    self.load_text(&text, text.len() as u64, 0);
                }
            }
            Some(path) => {
                let switched = self.source_session != session
                    || self.source.as_deref() != Some(path.as_path());
                let due = live && now - self.checked_at > 1.0;
                if switched || force || due {
                    self.checked_at = now;
                    let (len, mtime_nanos) = file_sig(&path);
                    if switched || force || (len, mtime_nanos) != (self.len, self.mtime_nanos) {
                        match read_tail(&path) {
                            Some((text, actual_len)) => {
                                self.load_text(&text, actual_len, mtime_nanos)
                            }
                            None => self.load_text("", 0, mtime_nanos),
                        }
                    }
                    self.source = Some(path);
                    self.source_session = session;
                }
            }
        }
        let query = self.query.trim().to_lowercase();
        let key = (self.errors_only, query.clone(), self.lines.len(), session);
        if self.shown_key.as_ref() != Some(&key) {
            self.shown = self
                .lines
                .iter()
                .enumerate()
                .filter(|(_, line)| !self.errors_only || launch::is_error_line(line))
                .filter(|(_, line)| query.is_empty() || line.to_lowercase().contains(&query))
                .map(|(index, _)| index)
                .collect();
            self.shown_key = Some(key);
        }
    }

    /// 画日志窗口。
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        records: &VecDeque<LaunchRecord>,
        launcher: &[String],
    ) -> LogAction {
        let active = match self.selected_session {
            Some(id) => records
                .iter()
                .find(|r| r.session_id == Some(id))
                .or_else(|| records.front()),
            None => records.front(),
        };
        if let Some(rec) = active {
            self.selected_session = rec.session_id;
        }
        let crash = active.and_then(LaunchRecord::crash_report);
        if self.tab == Tab::Crash && crash.is_none() {
            self.tab = Tab::Game;
        }
        if self.tab == Tab::Game && active.is_none() {
            self.tab = Tab::Launcher;
        }
        let path = match self.tab {
            Tab::Game => active.map(|r| r.log.clone()),
            Tab::Crash => crash.clone(),
            Tab::Launcher => None,
        };
        let running = active.is_some_and(|r| matches!(r.outcome, Outcome::Running));
        let just_finished = self.was_running && !running;
        self.was_running = running;
        let live = running && self.tab == Tab::Game;
        let now = ctx.input(|i| i.time);
        self.sync(
            path.clone(),
            self.selected_session,
            launcher,
            now,
            live,
            just_finished && self.tab == Tab::Game,
        );
        if live {
            ctx.request_repaint_after(std::time::Duration::from_secs(1));
        }
        let missing_mod = self
            .missing_mod
            .clone()
            .or_else(|| active.and_then(|r| r.missing_mod.clone()));

        let mut close = false;
        let mut wanted_tab = None;
        let mut wanted_session: Option<launch::SessionId> = None;
        let mut search_missing: Option<(String, String)> = None;
        let screen = ctx.content_rect();
        let width = (screen.width() - 96.0).clamp(520.0, 860.0);
        let extra_bar = if records.len() > 1 && self.tab != Tab::Launcher {
            34.0
        } else {
            0.0
        };
        let body_h = (screen.height() - 330.0 - extra_bar).clamp(160.0, 460.0);
        let modal_id = egui::Id::unique("log_modal");
        let enter = transition::modal_enter(ctx, modal_id);
        let modal = egui::Modal::new(modal_id)
            .area(egui::Modal::default_area(modal_id).fade_in(false))
            .backdrop_color(t::veil(enter))
            .frame(elevated_modal_frame())
            .show(ctx, |ui| {
                ui.set_width(width);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new("日志")
                                .size(24.0)
                                .family(display_family()),
                        );
                        let subtitle = match (self.tab, active) {
                            (Tab::Launcher, _) | (_, None) => "启动器日志".to_string(),
                            (_, Some(rec)) => {
                                let outcome = match &rec.outcome {
                                    Outcome::Running => "运行中".to_string(),
                                    Outcome::Exited(0) => "正常退出".to_string(),
                                    Outcome::Exited(code) => format!("异常退出（代码 {code}）"),
                                    Outcome::Failed(reason) => {
                                        format!("没能启动：{}", short_text(reason, 30))
                                    }
                                };
                                let when = rec
                                    .started
                                    .duration_since(UNIX_EPOCH)
                                    .map(|d| human_age(d.as_secs()))
                                    .unwrap_or_default();
                                format!(
                                    "{} · {} · {outcome} · {when}",
                                    rec.player.name,
                                    short_text(&rec.label, 24)
                                )
                            }
                        };
                        ui.label(egui::RichText::new(subtitle).size(13.0).color(t::sub()));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        if ui
                            .add(
                                egui::Button::new(egui::RichText::new("×").size(18.0)).frame(false),
                            )
                            .on_hover_text("关闭（Esc）")
                            .clicked()
                        {
                            close = true;
                        }
                    });
                });

                // 多开会话切换条：仅在存在多个启动记录且查看游戏输出/崩溃报告时显示。
                if records.len() > 1 && self.tab != Tab::Launcher {
                    ui.add_space(10.0);
                    egui::ScrollArea::horizontal()
                        .id_salt("log_session_pills")
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                for rec in records {
                                    let is_selected = active.is_some_and(|a| {
                                        match (a.session_id, rec.session_id) {
                                            (Some(x), Some(y)) => x == y,
                                            _ => a.log == rec.log,
                                        }
                                    });
                                    let dot_color = match &rec.outcome {
                                        Outcome::Running => t::ok(),
                                        Outcome::Exited(0) => t::dim(),
                                        Outcome::Exited(_) | Outcome::Failed(_) => t::danger(),
                                    };
                                    let text = format!(
                                        "{} · {}",
                                        rec.player.name,
                                        short_text(&rec.label, 14)
                                    );
                                    if session_pill(ui, &text, dot_color, is_selected).clicked()
                                        && !is_selected
                                        && let Some(id) = rec.session_id
                                    {
                                        wanted_session = Some(id);
                                    }
                                }
                            });
                        });
                }

                // 认得出的原因放最上面；认不出时给最后一个错误。
                let failed =
                    active.is_some_and(|r| matches!(r.outcome, Outcome::Exited(code) if code != 0));
                let headline = match (&self.diagnosis, &self.last_error) {
                    (Some(reason), _) => Some(("可能的原因", reason.clone())),
                    (None, Some(line)) if failed || self.tab == Tab::Crash => {
                        Some(("最后一个错误", line.clone()))
                    }
                    _ => None,
                };
                if let Some((label, text)) = headline
                    && self.tab != Tab::Launcher
                {
                    ui.add_space(10.0);
                    egui::Frame::new()
                        .fill(t::tint(t::warn(), 0.12))
                        .stroke(egui::Stroke::new(1.0, t::tint(t::warn(), 0.45)))
                        .corner_radius(motion::R)
                        .inner_margin(egui::Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if let (Some(mod_id), Some(rec)) = (&missing_mod, active)
                                            && small_accent(ui, &format!("去搜「{mod_id}」"))
                                                .on_hover_text("关闭日志并到发现页搜索这个前置 Mod")
                                                .clicked()
                                        {
                                            search_missing =
                                                Some((rec.row_id.clone(), mod_id.clone()));
                                        }
                                        ui.with_layout(
                                            egui::Layout::left_to_right(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(label)
                                                        .size(13.0)
                                                        .family(bold_family())
                                                        .color(t::warn()),
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(text).size(13.0),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        );
                                    },
                                );
                            });
                        });
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let mut tabs = vec![(Tab::Game, "游戏输出")];
                    if crash.is_some() {
                        tabs.push((Tab::Crash, "崩溃报告"));
                    }
                    tabs.push((Tab::Launcher, "启动器"));
                    for (tab, label) in tabs {
                        if chip(ui, label, self.tab == tab).clicked() && self.tab != tab {
                            wanted_tab = Some(tab);
                        }
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let label = format!("只看错误 {}", self.errors);
                        if chip(ui, &label, self.errors_only).clicked() {
                            self.errors_only = !self.errors_only;
                        }
                        let search = search_field(ui, &mut self.query, "搜索日志", 180.0);
                        if search.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                            self.query.clear();
                        }
                    });
                });

                ui.add_space(8.0);
                let body_frame = egui::Frame::new()
                    .fill(t::bg())
                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                    .corner_radius(motion::R)
                    .inner_margin(egui::Margin::symmetric(10, 8));
                body_frame.show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_height(body_h);
                    let stage_rect = ui.available_rect_before_wrap();
                    let body_key = transition::hash_u64(&(self.tab as u8, self.selected_session));
                    transition::run_region(
                        ui,
                        egui::Id::unique("cairn_log_body_stage"),
                        body_key,
                        stage_rect,
                        |_, _| (egui::vec2(1.0, 0.0), transition::Spec::SUB_PANE),
                        |ui| {
                            if self.shown.is_empty() {
                                ui.centered_and_justified(|ui| {
                                    let empty = if self.lines.is_empty() {
                                        match self.tab {
                                            Tab::Game if running => "游戏还没有输出",
                                            Tab::Game => "这次启动没有留下输出",
                                            _ => "还没有记录",
                                        }
                                    } else {
                                        "没有符合筛选的行"
                                    };
                                    ui.label(egui::RichText::new(empty).size(13.0).color(t::dim()));
                                });
                                return;
                            }
                            let font = egui::FontId::monospace(12.5);
                            let row_h = ui.fonts_mut(|f| f.row_height(&font));
                            ui.spacing_mut().item_spacing.y = 2.0;
                            egui::ScrollArea::both()
                                .id_salt((
                                    "log_lines",
                                    self.tab as u8,
                                    self.selected_session.map(|s| s.0).unwrap_or(0),
                                ))
                                .auto_shrink([false, false])
                                .stick_to_bottom(true)
                                .show_rows(ui, row_h, self.shown.len(), |ui, range| {
                                    for &index in &self.shown[range] {
                                        let line = &self.lines[index];
                                        let color = if launch::is_error_line(line) {
                                            t::danger()
                                        } else if is_warn_line(line) {
                                            t::warn()
                                        } else {
                                            t::sub()
                                        };
                                        ui.add(
                                            egui::Label::new(
                                                egui::RichText::new(line)
                                                    .font(font.clone())
                                                    .color(color),
                                            )
                                            .selectable(true)
                                            .wrap_mode(egui::TextWrapMode::Extend),
                                        );
                                    }
                                });
                        },
                    );
                });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    let info = match &path {
                        Some(path) => format!(
                            "{} · {}",
                            path.file_name()
                                .map(|n| n.to_string_lossy().to_string())
                                .unwrap_or_default(),
                            human_size(self.len)
                        ),
                        None => format!("{} 条", self.lines.len()),
                    };
                    ui.label(egui::RichText::new(info).size(13.0).color(t::dim()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(path) = &path {
                            if action_link(ui, "在文件夹中显示").clicked() {
                                reveal_file(path);
                            }
                            if action_link(ui, "用编辑器打开").clicked() {
                                open_folder(path);
                            }
                        }
                        let copy_label = if self.errors_only || !self.query.trim().is_empty() {
                            "复制显示的行"
                        } else {
                            "复制全部"
                        };
                        if action_link(ui, copy_label)
                            .on_hover_text("贴给别人帮忙看时用")
                            .clicked()
                        {
                            let text = self
                                .shown
                                .iter()
                                .map(|&index| self.lines[index].as_str())
                                .collect::<Vec<_>>()
                                .join("\n");
                            ui.ctx().copy_text(text);
                        }
                    });
                });
            });
        transition::finish_modal(ctx, modal_id, modal.response.layer_id, enter, 1.0, true);
        if let Some(tab) = wanted_tab {
            self.tab = tab;
            self.errors_only = false;
        }
        if let Some(id) = wanted_session {
            self.selected_session = Some(id);
            self.errors_only = false;
            self.source_session = None;
            self.checked_at = f64::NEG_INFINITY;
        }
        if let Some((row_id, mod_id)) = search_missing {
            return LogAction::SearchMissing { row_id, mod_id };
        }
        if modal.backdrop_response.clicked() || escape_pressed(ctx) {
            close = true;
        }
        if close {
            LogAction::Close
        } else {
            LogAction::None
        }
    }
}

fn session_pill(
    ui: &mut egui::Ui,
    text: &str,
    dot_color: egui::Color32,
    selected: bool,
) -> egui::Response {
    let font = egui::FontId::new(
        12.5,
        if selected {
            bold_family()
        } else {
            egui::FontFamily::Proportional
        },
    );
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, t::ink());
    let w = (galley.size().x + 34.0).max(64.0);
    let (rect, response) = ui.allocate_exact_size(egui::vec2(w, 26.0), egui::Sense::click());
    let hover = motion::hover_amount(ui, response.id.with("sp_hover"), response.hovered());
    let press = motion::press_amount_clicked(
        ui,
        response.id.with("sp_press"),
        response.is_pointer_button_down_on(),
        response.clicked(),
    );
    let paint_rect = rect.shrink2(egui::vec2(0.4 * press, 0.25 * press));
    let (fill, border, color) = if selected {
        (
            t::tint(t::accent(), 0.14 + 0.06 * press),
            t::tint(t::accent(), 0.56),
            t::ink(),
        )
    } else {
        (
            motion::mix(t::bg(), t::wash(), hover.max(press)),
            motion::mix(t::hairline(), t::control(), hover.max(press)),
            motion::mix(t::sub(), t::ink(), hover.max(press)),
        )
    };
    ui.painter().rect(
        paint_rect,
        motion::R,
        fill,
        egui::Stroke::new(1.0, border),
        egui::StrokeKind::Inside,
    );
    ui.painter().circle_filled(
        egui::pos2(paint_rect.left() + 11.0, paint_rect.center().y),
        3.0,
        dot_color,
    );
    ui.painter().galley(
        egui::pos2(
            paint_rect.left() + 20.0,
            paint_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
    response
}

impl App {
    /// 打开日志窗口。异常退出或启动失败时优先定位 `error_session`。
    pub(crate) fn open_log(&mut self) {
        let latest = self.play.records.front();
        let is_game_error = self
            .error
            .as_deref()
            .is_some_and(|e| e.starts_with("游戏异常退出") || e.starts_with("启动失败"));
        let preferred = if is_game_error && let Some(sid) = self.play.error_session {
            self.play
                .records
                .iter()
                .find(|r| r.session_id == Some(sid))
                .or(latest)
        } else {
            latest
        };
        let game = match (preferred, &self.error) {
            (Some(_), Some(error)) => error.starts_with("游戏异常退出"),
            (Some(rec), None) => !matches!(rec.outcome, Outcome::Failed(_)),
            (None, _) => false,
        };
        let selected = preferred.and_then(|r| r.session_id);
        self.show_settings = false;
        self.login.open = false;
        self.log_view = Some(log::LogView::new(
            if game {
                log::Tab::Game
            } else {
                log::Tab::Launcher
            },
            selected,
        ));
    }

    /// 打开指定会话的日志。
    pub(crate) fn open_game_log(&mut self, session_id: launch::SessionId) {
        if !self
            .play
            .records
            .iter()
            .any(|r| r.session_id == Some(session_id))
            && let Some(session) = self.session_by_id(session_id)
        {
            let record = log::LaunchRecord {
                session_id: Some(session.id),
                row_id: session.row_id.clone(),
                label: session.row_id.clone(),
                player: session.player.clone(),
                log: session.log.clone(),
                game_dir: session.game_dir.clone(),
                started: SystemTime::now() - session.started.elapsed(),
                ended: None,
                pid: session.handle.as_ref().map(|h| h.pid()),
                crash_report: None,
                missing_mod: None,
                outcome: log::Outcome::Running,
            };
            self.play.push_record(record);
        }
        self.show_settings = false;
        self.login.open = false;
        self.log_view = Some(log::LogView::new(log::Tab::Game, Some(session_id)));
    }

    /// 跳到内容 › 发现，锁定指定版本并直接搜索缺失的前置 Mod（不触发多余的 `start_browse`）。
    pub(crate) fn search_missing_mod(&mut self, row_id: &str, mod_id: &str) {
        if let Some(row) = self.row(row_id) {
            self.selected = Some(row.id.clone());
            self.enter_mods_no_browse(Some(row));
        } else {
            self.open_content_no_browse(false);
        }
        self.content.show_installed = false;
        self.content.kind = mods::ContentKind::Mod;
        self.content.query = mod_id.to_string();
        self.start_mods_search();
    }

    pub(crate) fn log_overlay(&mut self, ctx: &egui::Context) {
        let Some(view) = &mut self.log_view else {
            return;
        };
        match view.show(ctx, &self.play.records, &self.log) {
            LogAction::None => {}
            LogAction::Close => self.log_view = None,
            LogAction::SearchMissing { row_id, mod_id } => {
                self.log_view = None;
                self.search_missing_mod(&row_id, &mod_id);
            }
        }
    }
}
