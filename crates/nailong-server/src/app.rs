//! 应用的骨架：状态、每一帧的流程、侧栏、拖放和提示。

use crate::dialogs::{chunks::Chunks, confirm::Confirm, convert::Convert};
use crate::pages::{
    config::ConfigState, console::ConsoleState, mods::ModsState, overview::OverviewState,
    params::ParamsState, players::PlayersState, run::RunState, world::WorldState,
};
use crate::prefs::Prefs;
use crate::tasks::{Done, Task, channel};
use crate::ui::*;
use nailong_core::server::{
    Data, Runtime, Server, convert, daemon,
    daemon::{Command, State, Status},
    detect,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Overview,
    Console,
    Players,
    Mods,
    Params,
    Config,
    World,
    Run,
}

impl Page {
    pub const ALL: [Page; 8] = [
        Page::Overview,
        Page::Console,
        Page::Players,
        Page::Mods,
        Page::Params,
        Page::Config,
        Page::World,
        Page::Run,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "概览",
            Self::Console => "控制台",
            Self::Players => "玩家",
            Self::Mods => "Mod",
            Self::Params => "参数",
            Self::Config => "配置",
            Self::World => "世界",
            Self::Run => "运行",
        }
    }
}

pub struct App {
    pub data: Data,
    pub ctx: egui::Context,
    pub prefs: Prefs,
    pub servers: Vec<Server>,
    pub runtimes: HashMap<String, Option<Runtime>>,
    pub status: HashMap<String, Status>,
    /// 正在开的服务器：记录发起时刻与发起前旧状态的 `started_at`，
    /// 防止残留的旧 `Crashed` 状态欺骗前端过早清除 `launching`。
    pub launching: HashMap<String, (Instant, Option<u64>)>,
    pub selected: Option<String>,
    /// 全局单调自增选择代次：每次切换选中服务器递增，彻底防止 A → B → A 异步串服。
    pub selection_gen: u64,
    pub page: Page,
    pub tx: mpsc::Sender<Done>,
    pub rx: mpsc::Receiver<Done>,
    pub task: Option<Task>,
    pub error: Option<String>,
    pub notice: Option<String>,
    notice_seen: Option<(String, f64)>,
    last_poll: Option<Instant>,
    focused: bool,
    pending_theme: Option<t::Preference>,
    /// 要重启才生效的改动，连同改的时候那次开服的时间。
    pub pending: HashMap<String, (u64, Vec<String>)>,
    pub overview: OverviewState,
    pub console: ConsoleState,
    pub players: PlayersState,
    pub mods: ModsState,
    pub params: ParamsState,
    pub config: ConfigState,
    pub world: WorldState,
    pub run_page: RunState,
    pub convert: Option<Convert>,
    pub chunks: Option<Chunks>,
    pub confirm: Option<Confirm>,
    pub settings_open: bool,
    pub rename: Option<String>,
    drop_hint: Option<(Vec<PathBuf>, String)>,
}

pub fn run(data: Data) -> eframe::Result<()> {
    let prefs = Prefs::load(&data);
    let zoom = prefs.zoom;
    #[allow(unused_mut)]
    let mut size = prefs.window.unwrap_or([1160.0, 740.0]);
    #[cfg(debug_assertions)]
    if let Some((w, h)) = std::env::var("CAIRN_DEBUG_SIZE")
        .ok()
        .as_deref()
        .and_then(|v| v.split_once('x'))
    {
        size = [w.parse().unwrap_or(1160.0), h.parse().unwrap_or(740.0)];
    }
    let options = eframe::NativeOptions {
        centered: true,
        viewport: egui::ViewportBuilder::default()
            .with_inner_size(size)
            .with_min_inner_size([940.0, 620.0])
            .with_title("Cairn 服务器版")
            .with_app_id("cairn-server")
            .with_icon(nailong_kit::fonts::app_icon()),
        ..Default::default()
    };
    eframe::run_native(
        "cairn-server",
        options,
        Box::new(move |cc| {
            t::install(&cc.egui_ctx);
            nailong_kit::fonts::install_fonts(&cc.egui_ctx);
            cc.egui_ctx.set_zoom_factor(zoom);
            let app = App::new(data, prefs, &cc.egui_ctx);
            app.prefs.theme().apply(&cc.egui_ctx);
            Ok(Box::new(app))
        }),
    )
}

impl App {
    pub fn new(data: Data, prefs: Prefs, ctx: &egui::Context) -> Self {
        let (tx, rx) = channel();
        let mut app = Self {
            mods: ModsState::new(ctx),
            data,
            ctx: ctx.clone(),
            servers: Vec::new(),
            runtimes: HashMap::new(),
            status: HashMap::new(),
            launching: HashMap::new(),
            selected: prefs.selected.clone(),
            selection_gen: 0,
            prefs,
            page: Page::Overview,
            tx,
            rx,
            task: None,
            error: None,
            notice: None,
            notice_seen: None,
            last_poll: None,
            focused: true,
            pending_theme: None,
            pending: HashMap::new(),
            overview: Default::default(),
            console: Default::default(),
            players: Default::default(),
            params: Default::default(),
            config: Default::default(),
            world: Default::default(),
            run_page: Default::default(),
            convert: None,
            chunks: None,
            confirm: None,
            settings_open: false,
            rename: None,
            drop_hint: None,
        };
        app.reload_servers();
        #[cfg(debug_assertions)]
        app.debug_hooks();
        app
    }

    /// 无头截图用：直接打开某一页（仅调试构建）。
    #[cfg(debug_assertions)]
    fn debug_hooks(&mut self) {
        if let Ok(theme) = std::env::var("CAIRN_DEBUG_THEME") {
            self.prefs.theme = theme;
        }
        let Ok(screen) = std::env::var("CAIRN_DEBUG_SCREEN") else {
            return;
        };
        match screen.as_str() {
            "settings" => self.settings_open = true,
            "browse" => {
                self.page = Page::Mods;
                self.enter_page();
                self.mods.tab = crate::pages::mods::Tab::Browse;
                self.browse_mods(0);
            }
            "config-open" => {
                self.page = Page::Config;
                self.enter_page();
                self.config.want = std::env::var("CAIRN_DEBUG_FILE").ok();
            }
            "chunks" => {
                self.page = Page::World;
                self.enter_page();
                if let Some(server) = self.server().cloned()
                    && let Ok(list) = nailong_core::server::world::list(&self.data, &server)
                    && let Some(snapshot) = list.last()
                {
                    self.open_chunks(snapshot);
                }
            }
            name => {
                if let Some(page) = Page::ALL.into_iter().find(|p| p.label() == name) {
                    self.page = page;
                    self.enter_page();
                }
            }
        }
        if let Ok(path) = std::env::var("CAIRN_DEBUG_DROP") {
            self.handle_drop(vec![PathBuf::from(path)]);
        }
    }

    pub fn reload_servers(&mut self) {
        match self.data.load() {
            Ok(list) => self.servers = list,
            Err(e) => self.error = Some(e.to_string()),
        }
        for server in &self.servers {
            self.runtimes
                .entry(server.id.clone())
                .or_insert_with(|| detect::detect(&server.dir));
        }
        let prev_selected = self.selected.clone();
        if !self
            .servers
            .iter()
            .any(|s| Some(&s.id) == self.selected.as_ref())
        {
            self.selected = self.servers.first().map(|s| s.id.clone());
        }
        if self.selected != prev_selected {
            self.selection_gen = self.selection_gen.wrapping_add(1);
        }
        self.poll_status(true);
        self.enter_page();
    }

    pub fn server(&self) -> Option<&Server> {
        let id = self.selected.as_ref()?;
        self.servers.iter().find(|s| &s.id == id)
    }

    pub fn runtime(&self) -> Option<&Runtime> {
        self.runtimes.get(self.selected.as_ref()?)?.as_ref()
    }

    pub fn current_status(&self) -> Status {
        self.selected
            .as_ref()
            .and_then(|id| self.status.get(id))
            .cloned()
            .unwrap_or_default()
    }

    /// 守护进程在：改名单走命令，回档让它去做。
    pub fn is_up(&self) -> bool {
        self.selected
            .as_ref()
            .is_some_and(|id| daemon::is_up(&self.data, id))
    }

    pub fn select(&mut self, id: &str) {
        if self.selected.as_deref() == Some(id) {
            return;
        }
        if self.config.dirty() || self.params.dirty() {
            let id = id.to_string();
            self.ask(
                "有没保存的改动",
                "换服务器会丢掉这些改动。",
                "不保存",
                move |app| app.switch(&id),
            );
            return;
        }
        self.switch(id);
    }

    fn switch(&mut self, id: &str) {
        self.selected = Some(id.to_string());
        self.selection_gen = self.selection_gen.wrapping_add(1);
        self.prefs.selected = self.selected.clone();
        self.prefs.save(&self.data);
        self.reset_pages();
        self.enter_page();
    }

    pub fn reset_pages(&mut self) {
        self.overview = Default::default();
        self.console = Default::default();
        self.players = Default::default();
        self.params = Default::default();
        self.config = Default::default();
        self.world = Default::default();
        self.run_page = Default::default();
        self.mods.reset();
    }

    pub fn go(&mut self, page: Page) {
        if self.page != page {
            self.page = page;
            self.enter_page();
        }
    }

    /// 进一页时读它要的东西。
    pub fn enter_page(&mut self) {
        if self.server().is_none() {
            return;
        }
        match self.page {
            Page::Overview => self.load_overview(),
            Page::Console => self.console.follow = true,
            Page::Players => self.load_players(),
            Page::Mods => self.scan_mods(),
            Page::Params => self.load_params(false),
            Page::Config => self.load_config_list(),
            Page::World => self.load_world(),
            Page::Run => self.load_run(),
        }
    }

    pub fn notice(&mut self, text: impl Into<String>) {
        self.notice = Some(text.into());
        self.notice_seen = None;
    }

    pub fn ask(
        &mut self,
        title: &str,
        detail: &str,
        button: &str,
        action: impl FnOnce(&mut App) + 'static,
    ) {
        self.confirm = Some(Confirm::new(title, detail, button, action));
    }

    /// 给正在跑的服务器发命令。
    pub fn send(&mut self, command: Command) -> bool {
        let Some(id) = self.selected.clone() else {
            return false;
        };
        match daemon::send(&self.data, &id, &command) {
            Ok(()) => {
                self.ctx.request_repaint_after(Duration::from_millis(300));
                true
            }
            Err(e) => {
                self.error = Some(e.to_string());
                false
            }
        }
    }

    pub fn start_server(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        if !server.eula() {
            self.go(Page::Overview);
            self.error = Some("先同意 EULA".into());
            return;
        }
        let prev_started_at = self.current_status().started_at;
        self.launching
            .insert(server.id.clone(), (Instant::now(), prev_started_at));
        self.console = Default::default();
        let data = self.data.clone();
        let id = server.id.clone();
        self.run(
            move || daemon::spawn(&data, &server),
            move |app, result| {
                if let Err(e) = result {
                    app.launching.remove(&id);
                    app.error = Some(e.to_string());
                }
                app.poll_status(true);
            },
        );
    }

    /// 记一笔：这项改动重启后才生效。没在跑就不用记。
    pub fn needs_restart(&mut self, what: impl Into<String>) {
        let Some(id) = self.selected.clone() else {
            return;
        };
        let status = self.current_status();
        if !status.state.alive() {
            return;
        }
        let started = status.started_at.unwrap_or(0);
        let entry = self.pending.entry(id).or_insert((started, Vec::new()));
        if entry.0 != started {
            *entry = (started, Vec::new());
        }
        let what = what.into();
        if !entry.1.contains(&what) {
            entry.1.push(what);
        }
    }

    pub fn poll_status(&mut self, now: bool) {
        if !now
            && self
                .last_poll
                .is_some_and(|at| at.elapsed() < Duration::from_millis(450))
        {
            return;
        }
        self.last_poll = Some(Instant::now());
        let mut finished: Option<(String, bool)> = None;
        for server in &self.servers {
            let next = daemon::status(&self.data, &server.id);
            if Some(&server.id) == self.selected.as_ref()
                && let Some(old) = self.status.get(&server.id)
            {
                // 后台说了新的一句话：在窗口里也说一遍。
                if next.message != old.message
                    && let Some(text) = &next.message
                {
                    finished = Some((text.clone(), next.failed));
                }
                if next.last_snapshot != old.last_snapshot {
                    self.world.stale = true;
                }
                if next.players != old.players {
                    self.players.stale = true;
                }
                if next.state != old.state {
                    self.overview.stale = true;
                    self.players.stale = true;
                    self.world.stale = true;
                }
            }
            if let Some((started, _)) = self.pending.get(&server.id)
                && (!next.state.alive() || next.started_at != Some(*started))
            {
                self.pending.remove(&server.id);
            }
            self.status.insert(server.id.clone(), next.clone());
            // 仅当观察到新的 `started_at != prev_started_at` 的非 `Stopped` 状态，或超过 15s 超时才清除 `launching`。
            if let Some((launched_at, prev_started_at)) = self.launching.get(&server.id).copied() {
                let saw_new_run = next.state != State::Stopped
                    && next.started_at.is_some()
                    && next.started_at != prev_started_at;
                if saw_new_run || launched_at.elapsed() >= Duration::from_secs(15) {
                    self.launching.remove(&server.id);
                }
            }
        }
        if let Some((text, failed)) = finished {
            if failed {
                self.error = Some(text);
            } else {
                self.notice(text);
            }
        }
        if let Some(id) = self.selected.clone() {
            let path = daemon::console_path(&self.data, &id);
            self.console.poll(&path);
        }
    }

    pub fn switch_theme(&mut self, pref: t::Preference) {
        self.prefs.theme = pref.key().into();
        self.prefs.save(&self.data);
        self.pending_theme = Some(pref);
    }

    fn modal_open(&self) -> bool {
        self.convert.is_some()
            || self.chunks.is_some()
            || self.confirm.is_some()
            || self.settings_open
            || self.rename.is_some()
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        if self.modal_open() {
            return;
        }
        let (digit, find, log, settings, refresh) = ctx.input(|i| {
            let ctrl = i.modifiers.command;
            let digit = [
                egui::Key::Num1,
                egui::Key::Num2,
                egui::Key::Num3,
                egui::Key::Num4,
                egui::Key::Num5,
                egui::Key::Num6,
                egui::Key::Num7,
                egui::Key::Num8,
            ]
            .iter()
            .position(|k| ctrl && i.key_pressed(*k));
            (
                digit,
                ctrl && i.key_pressed(egui::Key::F),
                ctrl && i.key_pressed(egui::Key::L),
                ctrl && i.key_pressed(egui::Key::Comma),
                i.key_pressed(egui::Key::F5),
            )
        });
        if let Some(index) = digit {
            self.go(Page::ALL[index]);
        }
        if log {
            self.go(Page::Console);
        }
        if find {
            match self.page {
                Page::Console => self.console.focus = true,
                Page::Players => self.players.focus = true,
                Page::Mods => self.mods.focus = true,
                Page::Params => self.params.focus = true,
                Page::Config => self.config.focus = true,
                _ => {}
            }
        }
        if settings {
            self.settings_open = true;
        }
        if refresh {
            self.enter_page();
        }
    }

    // ---- 拖放 ----

    /// 拖进来的东西是什么、会怎么处理。
    fn describe_drop(&self, paths: &[PathBuf]) -> String {
        let jars = paths.iter().filter(|p| is_jar(p)).count();
        if jars > 0 && jars == paths.len() {
            return match self.server() {
                Some(server) => format!("把 {jars} 个 Mod 装进「{}」", server.name),
                None => "先添加一台服务器".into(),
            };
        }
        if let [one] = paths {
            if one.is_dir() && detect::detect(one).is_some() {
                return "接管这个服务端".into();
            }
            if nailong_core::saves::is_world(one) {
                return "导入这个世界".into();
            }
            if nailong_core::server::world::is_datapack(one) {
                return "装进世界的数据包".into();
            }
            return "转成服务端".into();
        }
        "Mod、世界、数据包、客户端、整合包、服务端都可以".into()
    }

    pub fn handle_drop(&mut self, paths: Vec<PathBuf>) {
        if self.convert.is_some() {
            return;
        }
        let (jars, rest): (Vec<_>, Vec<_>) = paths.into_iter().partition(|p| is_jar(p));
        if !jars.is_empty() {
            self.import_mods(jars);
        }
        if rest.is_empty() {
            return;
        }
        let mut other = Vec::new();
        for path in rest {
            let world = nailong_core::saves::is_world(&path);
            let pack = !world && nailong_core::server::world::is_datapack(&path);
            if world && self.server().is_some() && detect::detect(&path).is_none() {
                self.ask_import_world(path);
            } else if pack && self.server().is_some() {
                self.import_datapack(path);
            } else {
                other.push(path);
            }
        }
        match other.len() {
            0 => {}
            1 => self.add_source(other.remove(0)),
            n => self.error = Some(format!("一次拖一个，这里有 {n} 个")),
        }
    }

    /// 认一认拖进来的客户端、整合包或服务端。
    pub fn add_source(&mut self, path: PathBuf) {
        self.notice("正在看这是什么…");
        self.run(
            move || convert::identify(&path),
            |app, result| {
                app.notice = None;
                match result {
                    Ok(convert::Source::Server(dir)) => app.adopt(&dir),
                    Ok(convert::Source::Client(c)) | Ok(convert::Source::Pack(c)) => {
                        app.convert = Some(Convert::new(vec![c]));
                    }
                    Ok(convert::Source::Choose(list)) => app.convert = Some(Convert::new(list)),
                    Err(e) => app.error = Some(e.to_string()),
                }
            },
        );
    }

    pub fn adopt(&mut self, dir: &Path) {
        match self.data.adopt(dir, None) {
            Ok(server) => {
                self.reload_servers();
                self.select(&server.id);
                self.go(Page::Overview);
                self.notice(format!("已接管「{}」", server.name));
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn drop_overlay(&mut self, ui: &mut egui::Ui) {
        let (hovered, dragging) = ui.ctx().input(|i| {
            let paths: Vec<PathBuf> = i
                .raw
                .hovered_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect();
            (paths, !i.raw.hovered_files.is_empty())
        });
        let alpha = motion::animate_eased(
            ui.ctx(),
            egui::Id::unique("cairn_server_drop_overlay"),
            dragging,
            0.14,
        );
        if dragging
            && self
                .drop_hint
                .as_ref()
                .is_none_or(|(paths, _)| *paths != hovered)
        {
            let text = self.describe_drop(&hovered);
            self.drop_hint = Some((hovered, text));
        }
        if alpha <= 0.01 {
            if !dragging {
                self.drop_hint = None;
            }
            return;
        }
        let Some((_, text)) = &self.drop_hint else {
            return;
        };
        let rect = ui.max_rect();
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, t::tint(t::bg(), 0.88 * alpha));
        let zone = rect.shrink(24.0);
        painter.rect_stroke(
            zone,
            motion::R,
            egui::Stroke::new(1.5, t::tint(t::accent(), 0.7 * alpha)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            zone.center() - egui::vec2(0.0, 14.0),
            egui::Align2::CENTER_CENTER,
            "松开导入",
            egui::FontId::new(22.0, display_family()),
            t::tint(t::ink(), alpha),
        );
        painter.text(
            zone.center() + egui::vec2(0.0, 18.0),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(14.0),
            t::tint(t::accent(), alpha),
        );
    }

    // ---- 侧栏 ----

    fn sidebar(&mut self, ui: &mut egui::Ui) {
        let mut go = None;
        let mut pick = None;
        let mut add = false;
        let mut settings = false;
        let mut cancel = false;
        egui::Panel::left("server_nav")
            .resizable(false)
            .exact_size(196.0)
            .frame(
                egui::Frame::new()
                    .fill(t::rail())
                    .inner_margin(egui::Margin {
                        left: 12,
                        right: 12,
                        top: 18,
                        bottom: 14,
                    }),
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.horizontal(|ui| {
                    ui.add_space(10.0);
                    cairn_mark(ui, 18.0);
                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new("Cairn")
                            .size(20.0)
                            .family(light_family())
                            .color(t::ink()),
                    );
                    ui.label(egui::RichText::new("服务器版").size(12.0).color(t::dim()));
                });
                ui.add_space(12.0);
                self.switcher(ui, &mut pick, &mut add);
                ui.add_space(10.0);

                let bg_slot = ui.painter().add(egui::Shape::Noop);
                let bar_slot = ui.painter().add(egui::Shape::Noop);
                let enabled = self.server().is_some();
                let mut active = None;
                for page in Page::ALL {
                    let on = enabled && self.page == page;
                    let (rect, response, color) = nav_row_styled(ui, 36.0, on, enabled, false);
                    glyph(
                        ui.painter(),
                        egui::pos2(rect.left() + 22.0, rect.center().y),
                        page,
                        if on { t::accent() } else { color },
                    );
                    let badge = self.badge(page);
                    ui.painter().text(
                        egui::pos2(rect.left() + 41.0, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        page.label(),
                        egui::FontId::new(
                            14.0,
                            if on {
                                bold_family()
                            } else {
                                egui::FontFamily::Proportional
                            },
                        ),
                        color,
                    );
                    if let Some((text, color)) = badge {
                        ui.painter().text(
                            egui::pos2(rect.right() - 12.0, rect.center().y),
                            egui::Align2::RIGHT_CENTER,
                            text,
                            egui::FontId::proportional(12.5),
                            color,
                        );
                    }
                    if on {
                        active = Some(rect);
                    }
                    if response
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .clicked()
                    {
                        go = Some(page);
                    }
                }
                if let Some(target) = active {
                    let pill = motion::spring_rect_on_key(
                        ui.ctx(),
                        egui::Id::unique("cairn_server_pill"),
                        self.page as u64,
                        target,
                    );
                    ui.painter().set(
                        bg_slot,
                        egui::epaint::RectShape::filled(pill, motion::R, t::wash()),
                    );
                    ui.painter().set(bar_slot, active_accent_bar_shape(pill));
                }

                let footer = 60.0 + if self.task.is_some() { 64.0 } else { 0.0 };
                ui.add_space((ui.available_height() - footer).max(10.0));
                let y = ui.cursor().top();
                ui.painter().line_segment(
                    [
                        egui::pos2(ui.min_rect().left() + 4.0, y),
                        egui::pos2(ui.min_rect().right() - 4.0, y),
                    ],
                    egui::Stroke::new(1.0, t::hairline()),
                );
                ui.add_space(10.0);
                if let Some(task) = &self.task {
                    let p = task.progress.lock().map(|p| p.clone()).unwrap_or_default();
                    let known = p.bytes_total > 0 || p.files_total > 0;
                    let detail = match progress_detail(&p) {
                        text if text.is_empty() => p.stage.clone(),
                        text => format!("{} · {text}", p.stage),
                    };
                    if task_card_widget(ui, &task.title, known.then(|| p.fraction()), &detail, true)
                        .on_hover_text("点一下取消")
                        .clicked()
                    {
                        cancel = true;
                    }
                    ui.add_space(8.0);
                }
                let (rect, response, color) = nav_row(ui, 36.0, false, true);
                let c = egui::pos2(rect.left() + 21.0, rect.center().y);
                let stroke = egui::Stroke::new(1.4, color);
                for (y, x) in [(-4.0, -2.5), (0.0, 3.0), (4.0, -0.5)] {
                    ui.painter()
                        .line_segment([c + egui::vec2(-7.5, y), c + egui::vec2(7.5, y)], stroke);
                    ui.painter()
                        .circle(c + egui::vec2(x, y), 2.0, t::rail(), stroke);
                }
                ui.painter().text(
                    egui::pos2(rect.left() + 40.0, rect.center().y),
                    egui::Align2::LEFT_CENTER,
                    "设置",
                    egui::FontId::proportional(14.0),
                    color,
                );
                if response
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("外观、下载源、目录（Ctrl+,）")
                    .clicked()
                {
                    settings = true;
                }
                let panel = ui.clip_rect();
                ui.painter().line_segment(
                    [
                        egui::pos2(panel.right() - 0.5, panel.top()),
                        egui::pos2(panel.right() - 0.5, panel.bottom()),
                    ],
                    egui::Stroke::new(1.0, t::hairline()),
                );
            });
        if let Some(page) = go {
            self.go(page);
        }
        if let Some(id) = pick {
            self.select(&id);
        }
        if add {
            self.pick_source();
        }
        if settings {
            self.settings_open = true;
        }
        if cancel && let Some(task) = &self.task {
            task.token.cancel();
            let title = task.title.clone();
            self.notice(format!("正在取消：{title}"));
        }
    }

    pub fn pick_source(&mut self) {
        if let Some(dir) = rfd::FileDialog::new()
            .set_title("选服务端、客户端版本文件夹")
            .pick_folder()
        {
            self.add_source(dir);
        }
    }

    pub fn pick_pack(&mut self) {
        if let Some(file) = rfd::FileDialog::new()
            .set_title("选整合包")
            .add_filter("整合包", &["mrpack", "zip"])
            .pick_file()
        {
            self.add_source(file);
        }
    }

    fn badge(&self, page: Page) -> Option<(String, egui::Color32)> {
        let status = self.current_status();
        match page {
            Page::Players if !status.players.is_empty() => {
                Some((status.players.len().to_string(), t::ok()))
            }
            Page::Params if self.params.dirty() => Some(("未保存".into(), t::warn())),
            Page::Config if self.config.dirty() => Some(("未保存".into(), t::warn())),
            Page::Overview if status.state == State::Crashed => Some(("崩溃".into(), t::danger())),
            Page::World if status.snapshotting => Some(("快照中".into(), t::accent())),
            _ => None,
        }
    }

    fn switcher(&self, ui: &mut egui::Ui, pick: &mut Option<String>, add: &mut bool) {
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 46.0), egui::Sense::click());
        let hover = motion::hover_amount(ui, response.id.with("switch"), response.hovered());
        ui.painter().rect(
            rect,
            motion::R,
            motion::mix(t::bg(), t::surface(), hover),
            egui::Stroke::new(1.0, motion::mix(t::hairline(), t::control(), hover)),
            egui::StrokeKind::Inside,
        );
        let (name, line, tone) = match self.server() {
            Some(server) => (
                server.name.clone(),
                self.state_text(&server.id),
                self.state_color(&server.id),
            ),
            None => (
                "添加服务器".to_string(),
                "拖进来或点这里".to_string(),
                t::dot(),
            ),
        };
        let font = egui::FontId::new(13.5, bold_family());
        ui.painter()
            .circle_filled(egui::pos2(rect.left() + 14.0, rect.center().y), 4.0, tone);
        let width = rect.width() - 52.0;
        let shown = elide_middle(ui, &name, &font, width);
        ui.painter().text(
            egui::pos2(rect.left() + 28.0, rect.center().y - 9.0),
            egui::Align2::LEFT_CENTER,
            shown,
            font,
            t::ink(),
        );
        ui.painter().text(
            egui::pos2(rect.left() + 28.0, rect.center().y + 9.0),
            egui::Align2::LEFT_CENTER,
            line,
            egui::FontId::proportional(12.0),
            t::sub(),
        );
        let c = egui::pos2(rect.right() - 14.0, rect.center().y);
        let stroke = egui::Stroke::new(1.3, t::sub());
        for dy in [-3.0_f32, 3.0] {
            ui.painter().add(egui::Shape::line(
                vec![
                    c + egui::vec2(-3.5, dy),
                    c + egui::vec2(0.0, dy + dy.signum() * 3.5),
                    c + egui::vec2(3.5, dy),
                ],
                stroke,
            ));
        }
        let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
        if self.servers.is_empty() {
            *add |= response.clicked();
            return;
        }
        egui::Popup::menu(&response).width(rect.width()).show(|ui| {
            for server in &self.servers {
                let on = Some(&server.id) == self.selected.as_ref();
                let text = format!("{}  ·  {}", server.name, self.state_text(&server.id));
                if ui.selectable_label(on, short_text(&text, 26)).clicked() {
                    *pick = Some(server.id.clone());
                    ui.close();
                }
            }
            ui.separator();
            if ui.button("＋ 添加服务器").clicked() {
                *add = true;
                ui.close();
            }
        });
    }

    pub fn state_text(&self, id: &str) -> String {
        if self.launching.contains_key(id) {
            return "启动中".into();
        }
        let status = self.status.get(id).cloned().unwrap_or_default();
        match status.state {
            State::Running if !status.players.is_empty() => {
                format!("运行中 · {} 人", status.players.len())
            }
            state => state.label().into(),
        }
    }

    pub fn state_color(&self, id: &str) -> egui::Color32 {
        if self.launching.contains_key(id) {
            return t::warn();
        }
        match self.status.get(id).map(|s| s.state).unwrap_or_default() {
            State::Running => t::ok(),
            State::Starting | State::Stopping | State::Working | State::Waiting => t::warn(),
            State::Crashed => t::danger(),
            State::Stopped => t::dot(),
        }
    }

    /// 「3 项改动，重启后生效」。
    fn restart_banner(&mut self, ui: &mut egui::Ui) {
        let Some((_, items)) = self
            .selected
            .as_ref()
            .and_then(|id| self.pending.get(id))
            .filter(|(_, items)| !items.is_empty())
        else {
            return;
        };
        let text = format!("{} 项改动，重启后生效", items.len());
        let detail = items.join("\n");
        let mut restart = false;
        egui::Panel::top("restart_banner")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::new()
                    .fill(t::tint(t::warn(), 0.12))
                    .inner_margin(egui::Margin::symmetric(24, 8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(&text).size(13.0).color(t::warn()))
                        .on_hover_text(detail);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        restart = small_accent(ui, "重启").clicked();
                    });
                });
            });
        if restart {
            self.ask_restart();
        }
    }

    pub fn ask_restart(&mut self) {
        let online = self.current_status().players.len();
        if online == 0 {
            self.send(Command::Restart);
            return;
        }
        self.ask(
            "重启服务器？",
            &format!("{online} 人在线，会断开。"),
            "重启",
            |app| {
                app.send(Command::Restart);
            },
        );
    }

    pub fn ask_stop(&mut self) {
        let online = self.current_status().players.len();
        if online == 0 {
            self.send(Command::Stop);
            return;
        }
        self.ask(
            "停服？",
            &format!("{online} 人在线，会断开。"),
            "停服",
            |app| {
                app.send(Command::Stop);
            },
        );
    }

    /// 还没有服务器时的首页。
    fn welcome(&mut self, ui: &mut egui::Ui) {
        ui.add_space((ui.available_height() * 0.26).max(40.0));
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new("把客户端或服务端拖进来")
                    .size(26.0)
                    .family(display_family())
                    .color(t::ink()),
            );
            ui.add_space(6.0);
            for line in [
                "服务端文件夹：原地接管，不搬文件",
                "客户端版本文件夹、.minecraft、Prism 实例：转成服务端",
                "整合包（.mrpack、CurseForge zip）：转成服务端",
            ] {
                ui.label(egui::RichText::new(line).size(13.5).color(t::sub()));
            }
            ui.add_space(18.0);
            let mut folder = false;
            let mut pack = false;
            ui.horizontal(|ui| {
                ui.add_space((ui.available_width() - 292.0).max(0.0) / 2.0);
                folder = motion::primary_sized(ui, "选文件夹", true, 140.0, 38.0, 14.0);
                ui.add_space(4.0);
                pack = motion::secondary_sized(ui, "选整合包", true, 140.0, 38.0, 14.0).clicked();
            });
            if folder {
                self.pick_source();
            }
            if pack {
                self.pick_pack();
            }
        });
    }

    fn toast(&mut self, ctx: &egui::Context, stage: egui::Rect) {
        const SECONDS: f64 = 6.0;
        let now = ctx.input(|i| i.time);
        let (text, color, is_error) = match (&self.error, &self.notice) {
            (Some(e), _) => (e.clone(), t::danger(), true),
            (None, Some(n)) => (n.clone(), t::ok(), false),
            (None, None) => {
                self.notice_seen = None;
                return;
            }
        };
        if !is_error
            && self
                .notice_seen
                .as_ref()
                .is_none_or(|(seen, _)| seen != &text)
        {
            self.notice_seen = Some((text.clone(), now));
        }
        let mut close = false;
        let mut log = false;
        let mut copy = false;
        let width = (stage.width() - 48.0).clamp(300.0, 640.0);
        let id = egui::Id::unique("cairn_server_toast");
        let enter = transition::modal_enter(ctx, id);
        let has_server = self.server().is_some();
        let area = egui::Area::new(id)
            .fade_in(false)
            .order(egui::Order::Middle)
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(egui::pos2(stage.center().x, stage.bottom() - 12.0))
            .show(ctx, |ui| {
                let response = egui::Frame::new()
                    .fill(t::surface())
                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                    .corner_radius(motion::R_CARD)
                    .shadow(t::modal_shadow())
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.set_width(width - 28.0);
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    let x = egui::RichText::new("×").size(15.0).color(t::dim());
                                    close = ui
                                        .add(egui::Button::new(x).frame(false))
                                        .on_hover_text("关闭提示")
                                        .clicked();
                                    if is_error {
                                        log = has_server
                                            && action_link(ui, "看控制台")
                                                .on_hover_text("Ctrl+L")
                                                .clicked();
                                        copy = action_link(ui, "复制").clicked();
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let (dot, _) = ui.allocate_exact_size(
                                                egui::vec2(8.0, 14.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().circle_filled(dot.center(), 3.5, color);
                                            let ink = if is_error { color } else { t::ink() };
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(&text)
                                                        .size(13.0)
                                                        .color(ink),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(&text);
                                        },
                                    );
                                },
                            );
                        });
                    })
                    .response;
                motion::rim_top(ui.painter(), response.rect, motion::R_CARD);
                response
            });
        transition::finish_modal(ctx, id, area.response.layer_id, enter, 0.0, false);
        if !is_error && let Some((_, since)) = &self.notice_seen {
            let left = SECONDS - (now - since);
            if area.inner.contains_pointer() {
                self.notice_seen = Some((text.clone(), now));
            } else if left <= 0.0 {
                close = true;
            } else {
                ctx.request_repaint_after(Duration::from_secs_f64(left.max(0.05)));
            }
        }
        if copy {
            ctx.copy_text(text);
        }
        if close {
            self.error = None;
            self.notice = None;
            self.notice_seen = None;
        }
        if log {
            self.go(Page::Console);
        }
    }
}

fn is_jar(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("jar"))
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll_tasks();
        self.poll_status(false);
        self.refresh_stale();
        let focused = ctx.input(|i| i.focused);
        if focused && !self.focused && !self.modal_open() {
            // 回到窗口：别的程序改的东西直接反映出来。
            self.enter_page();
        }
        self.focused = focused;
        let busy = self.status.values().any(|s| {
            matches!(
                s.state,
                State::Starting
                    | State::Running
                    | State::Stopping
                    | State::Working
                    | State::Waiting
            )
        }) || !self.launching.is_empty();
        if self.task.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else if busy {
            ctx.request_repaint_after(Duration::from_millis(500));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        t::sync(&ctx);
        motion::set_reduced(self.prefs.reduce_motion);
        self.drain_icons(&ctx);
        self.shortcuts(&ctx);
        let dropped: Vec<PathBuf> = ctx
            .input_mut(|i| std::mem::take(&mut i.raw.dropped_files))
            .into_iter()
            .map(|f| f.path().to_path_buf())
            .filter(|p| !p.as_os_str().is_empty())
            .collect();
        if !dropped.is_empty() {
            self.drop_hint = None;
            self.handle_drop(dropped);
        }

        self.sidebar(ui);
        let mut stage = ctx.content_rect();
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::new().fill(t::bg()))
            .show(ui, |ui| {
                self.restart_banner(ui);
                stage = ui.available_rect_before_wrap();
                // 报错会一直留着，给它让出位置，不压住按钮。
                let reserve = if self.error.is_some() { 52 } else { 0 };
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: 24,
                        right: 24,
                        top: 20,
                        bottom: 10 + reserve,
                    })
                    .show(ui, |ui| {
                        if self.server().is_none() {
                            self.welcome(ui);
                            return;
                        }
                        let rect = ui.available_rect_before_wrap();
                        transition::run_region(
                            ui,
                            egui::Id::unique("cairn_server_stage"),
                            self.page as u64,
                            rect,
                            |from, to| {
                                let dir = if to > from { 1.0 } else { -1.0 };
                                (egui::vec2(0.0, dir), transition::Spec::PAGE_VERTICAL)
                            },
                            |ui| match self.page {
                                Page::Overview => self.overview_page(ui),
                                Page::Console => self.console_page(ui),
                                Page::Players => self.players_page(ui),
                                Page::Mods => self.mods_page(ui),
                                Page::Params => self.params_page(ui),
                                Page::Config => self.config_page(ui),
                                Page::World => self.world_page(ui),
                                Page::Run => self.run_page(ui),
                            },
                        );
                    });
                self.drop_overlay(ui);
            });
        self.toast(&ctx, stage);
        self.convert_dialog(&ctx);
        self.chunks_dialog(&ctx);
        self.settings_dialog(&ctx);
        self.rename_dialog(&ctx);
        self.confirm_dialog(&ctx);
        transition::paint_closing_modals(&ctx);
        transition::paint_theme_dissolve(&ctx);
        if let Some(pref) = self.pending_theme.take() {
            let (old_light, old_bg) = (t::is_light(), t::bg());
            pref.apply(&ctx);
            if t::is_light() != old_light {
                transition::begin_theme_dissolve(&ctx, old_bg);
            }
            ctx.request_repaint();
        }
        let zoom = ctx.zoom_factor();
        self.prefs.zoom = zoom;
        let (size, maximized) = ctx.input(|i| {
            let v = i.viewport();
            (v.inner_rect.map(|r| r.size()), v.maximized.unwrap_or(false))
        });
        if !maximized
            && let Some(size) = size
            && size.x > 100.0
        {
            self.prefs.window = Some([(size.x * zoom).round(), (size.y * zoom).round()]);
        }
        motion::focus_ring(&ctx);
        motion::pointer_on_clickables(&ctx);
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.prefs.save(&self.data);
        // 没转换完的临时文件不留。
        if let Some(convert) = &self.convert {
            convert.discard();
        }
    }
}

impl App {
    fn refresh_stale(&mut self) {
        match self.page {
            Page::Overview if std::mem::take(&mut self.overview.stale) => self.load_overview(),
            Page::Players if std::mem::take(&mut self.players.stale) => self.load_players(),
            Page::World if std::mem::take(&mut self.world.stale) => self.load_world(),
            _ => {}
        }
    }
}

fn glyph(painter: &egui::Painter, c: egui::Pos2, page: Page, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4, color);
    let p = |x: f32, y: f32| c + egui::vec2(x, y);
    let line = |points: Vec<egui::Pos2>| {
        painter.add(egui::Shape::line(points, stroke));
    };
    match page {
        Page::Overview => {
            for (x, y, w, h) in [
                (-7.0, -7.0, 6.0, 8.0),
                (1.0, -7.0, 6.0, 5.0),
                (-7.0, 3.0, 6.0, 4.0),
                (1.0, 0.0, 6.0, 7.0),
            ] {
                painter.rect_stroke(
                    egui::Rect::from_min_size(p(x, y), egui::vec2(w, h)),
                    1.0,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
        }
        Page::Console => {
            line(vec![p(-6.5, -5.0), p(-1.5, 0.0), p(-6.5, 5.0)]);
            line(vec![p(1.0, 5.0), p(7.0, 5.0)]);
        }
        Page::Players => {
            painter.circle_stroke(p(0.0, -3.5), 3.2, stroke);
            line(vec![
                p(-6.5, 7.0),
                p(-5.0, 3.5),
                p(-2.5, 2.2),
                p(2.5, 2.2),
                p(5.0, 3.5),
                p(6.5, 7.0),
            ]);
        }
        Page::Mods => {
            for (x, y) in [(-7.0, -7.0), (1.0, -7.0), (-7.0, 1.0), (1.0, 1.0)] {
                painter.rect_stroke(
                    egui::Rect::from_min_size(p(x, y), egui::vec2(6.0, 6.0)),
                    1.0,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
        }
        Page::Params => {
            for (y, x) in [(-5.0, 2.5), (0.0, -3.0), (5.0, 1.0)] {
                line(vec![p(-7.0, y), p(7.0, y)]);
                painter.circle_filled(p(x, y), 2.2, color);
            }
        }
        Page::Config => {
            painter.add(egui::Shape::closed_line(
                vec![
                    p(-5.5, -7.0),
                    p(2.0, -7.0),
                    p(5.5, -3.5),
                    p(5.5, 7.0),
                    p(-5.5, 7.0),
                ],
                stroke,
            ));
            line(vec![p(-2.5, 0.0), p(2.5, 0.0)]);
            line(vec![p(-2.5, 3.5), p(2.5, 3.5)]);
        }
        Page::World => {
            painter.circle_stroke(c, 7.2, stroke);
            line(vec![p(-7.2, 0.0), p(7.2, 0.0)]);
            painter.add(egui::Shape::ellipse_stroke(c, egui::vec2(3.2, 7.2), stroke));
        }
        Page::Run => {
            painter.add(egui::Shape::closed_line(
                vec![p(-4.5, -6.5), p(6.5, 0.0), p(-4.5, 6.5)],
                stroke,
            ));
        }
    }
}
