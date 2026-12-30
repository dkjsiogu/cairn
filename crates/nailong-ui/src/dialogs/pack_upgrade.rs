//! 升级整合包：选新版本的包 → 后台装进临时文件夹、三方比较 → 这里列出要做什么、哪些要你选
//! → 确认后原地升级（先留恢复点和世界快照），或者另装一份。见 `core::upgrade` 和 docs/design/32。
//!
//! 拖进来的整合包和已经装过的是同一个时，先问一句：升级现有的，还是另装一份。

use crate::prelude::*;
use nailong_core::upgrade::{self, Case, Change, Compat, Plan, Report};

#[derive(Default)]
pub(crate) struct PackUpgradeState {
    /// 准备好的计划；有它时弹确认窗口。
    pub(crate) plan: Option<Box<Plan>>,
    /// 原地升级前给世界做快照。
    snapshot: bool,
    /// 这个版本里有几个世界。
    worlds: usize,
    /// 另装一份（MC 版本变了时默认）。
    beside: bool,
    beside_name: String,
    show_list: bool,
    /// 展开看对比的配置文件。
    opened: HashSet<String>,
    /// 拖进来的包是已有整合包的另一个版本。
    pub(crate) ask: Option<PackAsk>,
}

/// 拖进来的整合包和已有的是同一个：问升级还是另装一份。
pub(crate) struct PackAsk {
    pub(crate) archive: PathBuf,
    pub(crate) peek: modpack::Peek,
    /// （版本名，现在的整合包版本号）
    pub(crate) rows: Vec<(String, Option<String>)>,
    pub(crate) pick: usize,
}

/// 一组要你选的：标题、勾上是什么意思、整组的两个按钮。
struct Group {
    title: &'static str,
    cases: &'static [Case],
    /// true：勾上 = 照你现在的（keep_mine）；false：勾上 = 照新包。
    check_is_mine: bool,
    on: &'static str,
    off: &'static str,
}

const GROUPS: [Group; 5] = [
    Group {
        title: "你自己加的",
        cases: &[Case::YouAdded],
        check_is_mine: true,
        on: "全部留",
        off: "全部去掉",
    },
    Group {
        title: "新包里没有的",
        cases: &[Case::Unknown],
        check_is_mine: true,
        on: "全部留",
        off: "全部去掉",
    },
    Group {
        title: "整合包去掉的",
        cases: &[Case::PackRemoved],
        check_is_mine: true,
        on: "全部留",
        off: "全部去掉",
    },
    Group {
        title: "你删过、新包还有的",
        cases: &[Case::YouRemoved],
        check_is_mine: false,
        on: "全部装回",
        off: "都不装回",
    },
    Group {
        title: "你换过版本的",
        cases: &[Case::YouChanged, Case::BothAdded],
        check_is_mine: true,
        on: "都留我的",
        off: "都用整合包的",
    },
];

impl PackUpgradeState {
    /// 截图用：所有配置的对比都展开。
    #[cfg(debug_assertions)]
    pub(crate) fn debug_open_all(&mut self) {
        if let Some(plan) = &self.plan {
            self.opened = plan
                .files
                .iter()
                .filter(|f| f.ask())
                .map(|f| f.path.clone())
                .collect();
        }
    }
}

enum Edit {
    Toggle(usize),
    Group(usize, bool),
    File(usize, bool),
    Files(bool),
    Diff(String),
}

impl App {
    /// 版本页的「升级…」：选新版本的整合包。
    pub(crate) fn begin_pack_upgrade(&mut self, row: &Row) {
        if self.busy.is_some() {
            self.error = Some(self.busy_reason().into());
            return;
        }
        if let Some(path) = crate::pages::versions::pick_modpack() {
            self.start_pack_prepare(row.id.clone(), path, None);
        }
    }

    /// 后台准备：装新包进临时文件夹、比较。整页显示进度，能取消。
    pub(crate) fn start_pack_prepare(
        &mut self,
        id: String,
        archive: PathBuf,
        old: Option<PathBuf>,
    ) {
        if let Some(reason) = self.write_block(Some(&id)) {
            self.error = Some(reason.into());
            return;
        }
        self.error = None;
        self.notice = None;
        let token = cancel::reset();
        self.cancel_requested = false;
        self.busy = Some(Task::Install);
        self.busy_row = Some(id.clone());
        self.activity = Some(
            Activity::new(id.clone(), "准备升级整合包")
                .expect(crate::activity::plan::MODPACK)
                .verb("正在准备升级"),
        );
        self.log
            .push(format!("准备升级「{id}」：{}", archive.display()));
        let root = self.root.clone();
        let source = self.prefs.source.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let progress = tx.clone();
        let sink: Sink = from_fn(move |p| {
            let _ = progress.send(Msg::Progress(p));
        });
        cancel::spawn(token, move || {
            let result = upgrade::prepare(&root, &id, &archive, old.as_deref(), &source, &sink)
                .map(Box::new)
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::PackPlanned(result));
        });
    }

    pub(crate) fn finish_pack_prepare(&mut self, result: Result<Box<Plan>, String>) {
        self.busy = None;
        self.busy_row = None;
        self.cancel_requested = false;
        self.activity = None;
        self.rx = None;
        self.page = Page::Versions;
        match result {
            Ok(plan) => self.open_pack_plan(plan),
            Err(e) if e.contains("取消") => self.notice = Some("已取消".into()),
            Err(e) => {
                self.log.push(format!("没能准备升级: {e}"));
                self.error = Some(format!("没能准备升级：{e}"));
            }
        }
    }

    pub(crate) fn open_pack_plan(&mut self, plan: Box<Plan>) {
        let worlds = saves::worlds(&plan.game_dir).map(|w| w.len()).unwrap_or(0);
        let beside = plan.mc_changed();
        let beside_name = match &plan.staged.version {
            Some(v) => format!("{} {v}", plan.staged.name),
            None => format!("{} {}", plan.staged.name, plan.staged.mc),
        };
        self.pack_upgrade = PackUpgradeState {
            plan: Some(plan),
            snapshot: true,
            worlds,
            beside,
            beside_name,
            show_list: false,
            opened: HashSet::new(),
            ask: None,
        };
    }

    fn start_pack_apply(&mut self) {
        let Some(plan) = self.pack_upgrade.plan.take() else {
            return;
        };
        if let Some(reason) = self.write_block(Some(&plan.id)) {
            self.error = Some(reason.into());
            plan.discard();
            return;
        }
        let beside = self
            .pack_upgrade
            .beside
            .then(|| self.pack_upgrade.beside_name.trim().to_string())
            .filter(|n| !n.is_empty());
        // 底层排他锁统一由 `upgrade::apply` / `upgrade::apply_beside` 在 core 内部强制持有，避免重复外层锁自阻塞。
        let options = upgrade::Options {
            snapshot_worlds: self.pack_upgrade.snapshot,
        };
        let token = cancel::reset();
        self.cancel_requested = false;
        self.busy = Some(Task::Install);
        self.busy_row = Some(plan.id.clone());
        self.activity = Some(
            Activity::new(plan.id.clone(), "升级整合包")
                .expect(crate::activity::plan::PACK_UPGRADE)
                .verb("正在升级"),
        );
        self.log.push(format!(
            "升级「{}」到 {}{}",
            plan.id,
            plan.new_lock.title(),
            if beside.is_some() {
                "（另装一份）"
            } else {
                ""
            }
        ));
        let root = self.root.clone();
        let source = self.prefs.source.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let progress = tx.clone();
        let sink: Sink = from_fn(move |p| {
            let _ = progress.send(Msg::Progress(p));
        });
        let from = plan.id.clone();
        cancel::spawn(token, move || {
            let result = match beside {
                Some(name) => upgrade::apply_beside(&root, *plan, &name, &source, &sink),
                None => upgrade::apply(&root, *plan, options, &source, &sink),
            };
            let _ = tx.send(Msg::PackUpgraded(from, result.map_err(|e| e.to_string())));
        });
    }

    pub(crate) fn finish_pack_apply(&mut self, from: String, result: Result<Report, String>) {
        self.busy = None;
        self.busy_row = None;
        self.cancel_requested = false;
        self.activity = None;
        self.rx = None;
        self.page = Page::Versions;
        self.refresh();
        match result {
            Ok(report) => {
                self.notice = Some(report_line(&from, &report));
                self.log.push(report_line(&from, &report));
                if self.rows.iter().any(|r| r.id == report.id) {
                    self.selected = Some(report.id.clone());
                }
                self.reload_rollback_points();
                self.refresh_installed_keys();
                self.start_mods_scan();
            }
            Err(e) => {
                self.log.push(format!("升级没完成: {e}"));
                self.error = Some(if e.contains("取消") {
                    "已取消，什么都没改".into()
                } else {
                    e
                });
            }
        }
    }

    /// 拖进来的整合包：和已有的是同一个包就先问，不是就照常导入。返回 true 表示已经接手。
    pub(crate) fn ask_pack_upgrade(&mut self, archive: &std::path::Path) -> bool {
        let Ok(peek) = modpack::peek(archive) else {
            return false;
        };
        let rows: Vec<(String, Option<String>)> = self
            .rows
            .iter()
            .filter(|r| r.pack.as_deref() == Some(peek.name.as_str()))
            .map(|r| (r.id.clone(), r.pack_version.clone()))
            .collect();
        if rows.is_empty() {
            return false;
        }
        // 默认选正在看的那个；不在里面就选第一个版本号不一样的。
        let pick = rows
            .iter()
            .position(|(id, _)| self.selected.as_deref() == Some(id.as_str()))
            .or_else(|| {
                rows.iter()
                    .position(|(_, v)| v.is_none() || *v != peek.version)
            })
            .unwrap_or(0);
        self.pack_upgrade.ask = Some(PackAsk {
            archive: archive.to_path_buf(),
            peek,
            rows,
            pick,
        });
        true
    }

    pub(crate) fn pack_ask_overlay(&mut self, ctx: &egui::Context) {
        let Some(ask) = &mut self.pack_upgrade.ask else {
            return;
        };
        let mut upgrade_it = false;
        let mut install_new = false;
        let mut cancel = false;
        let ((), dismissed) = dialog(ctx, "pack_ask", 440.0, |ui| {
            let sub = match &ask.peek.version {
                Some(v) => format!("「{}」· 要导入的是 {v}", ask.peek.name),
                None => format!("「{}」", ask.peek.name),
            };
            dialog_title(ui, "已经装过这个整合包", &sub);
            ui.add_space(12.0);
            if ask.rows.len() > 1 {
                ui.label(egui::RichText::new("升级哪一个").size(13.0).color(t::sub()));
                ui.add_space(4.0);
            }
            for (i, (id, version)) in ask.rows.iter().enumerate() {
                let text = match version {
                    Some(v) => format!("{id} · 现在是 {v}"),
                    None => id.clone(),
                };
                if ask.rows.len() > 1 {
                    if radio_row(ui, ask.pick == i, &text) {
                        ask.pick = i;
                    }
                } else {
                    ui.label(egui::RichText::new(text).size(13.0).color(t::ink()));
                }
            }
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new("升级会保留存档、设置和你加的 Mod，拿不准的先问你。")
                    .size(12.5)
                    .color(t::dim()),
            );
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                upgrade_it = motion::primary_sized(ui, "升级它", true, 86.0, 32.0, 12.0);
                ui.add_space(6.0);
                install_new =
                    motion::secondary_sized(ui, "另装一份", true, 86.0, 32.0, 12.0).clicked();
                ui.add_space(6.0);
                cancel = motion::secondary_sized(ui, "取消", true, 64.0, 32.0, 12.0).clicked();
            });
        });
        if dismissed || cancel {
            self.pack_upgrade.ask = None;
        } else if upgrade_it || install_new {
            let ask = self.pack_upgrade.ask.take().expect("上面有");
            if upgrade_it {
                let id = ask.rows[ask.pick.min(ask.rows.len() - 1)].0.clone();
                self.start_pack_prepare(id, ask.archive, None);
            } else {
                self.start_modpack_fresh(ask.archive);
            }
        }
    }

    pub(crate) fn pack_upgrade_overlay(&mut self, ctx: &egui::Context) {
        // 先拿出来，画完再放回去：画的时候还要改别的状态。
        let Some(mut plan) = self.pack_upgrade.plan.take() else {
            return;
        };
        let mut edits: Vec<Edit> = Vec::new();
        let mut close = false;
        let mut start = false;
        let mut pick_old = false;
        let state = &mut self.pack_upgrade;
        // 整个弹窗要放得下：标题、数字、底下的按钮占的高度先留出来，剩下的给清单和要你选的。
        let mut reserve = 380.0;
        if plan.old.is_none() {
            reserve += 80.0;
        }
        if plan.mc_changed() {
            reserve += 110.0;
        }
        if state.beside {
            reserve += 50.0;
        }
        let body_max = (ctx.content_rect().height() - reserve).clamp(120.0, 460.0);
        let ((), dismissed) = dialog(ctx, "pack_upgrade", 600.0, |ui| {
            let plan: &Plan = &plan;
            let same = plan.same_version();
            let name = &plan.staged.name;
            let mut sub = match (same, &plan.old_version, &plan.staged.version) {
                (true, _, Some(to)) => format!("{name} · {to}"),
                (false, Some(from), Some(to)) => format!("{name} · {from} → {to}"),
                (false, None, Some(to)) => format!("{name} · 换成 {to}"),
                (_, _, None) => name.clone(),
            };
            if plan.loader_changed() {
                let lv = |v: &Option<String>| v.clone().unwrap_or_default();
                sub.push_str(&format!(
                    " · {} {} → {} {}",
                    plan.old_loader.label(),
                    lv(&plan.old_loader_version),
                    plan.staged.loader.label(),
                    lv(&plan.staged.loader_version)
                ));
            }
            dialog_title(
                ui,
                if same {
                    "重装整合包"
                } else {
                    "升级整合包"
                },
                &sub,
            );
            ui.add_space(12.0);
            let s = plan.summary();
            metrics(ui, &s);
            ui.add_space(4.0);
            if action_link(
                ui,
                if state.show_list {
                    "收起清单"
                } else {
                    "看清单"
                },
            )
            .clicked()
            {
                state.show_list = !state.show_list;
            }
            if plan.old.is_none() {
                ui.add_space(10.0);
                note(
                    ui,
                    "这个版本没有整合包记录（0.50 以前装的），分不清是你加的还是整合包去掉的，都列出来了。",
                    t::warn(),
                    |ui| {
                        if action_link(ui, "选旧版本的整合包…").clicked() {
                            pick_old = true;
                        }
                    },
                );
            }
            if plan.mc_changed() {
                ui.add_space(10.0);
                note(
                    ui,
                    &format!(
                        "Minecraft {} → {}。世界被新版本打开后，就不能再用旧版本打开。",
                        plan.old_mc, plan.staged.mc
                    ),
                    t::warn(),
                    |_| {},
                );
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    segmented_bar(ui, "pack_mode", |ui| {
                        if content_tab(ui, "另装一份", 0, state.beside).clicked() {
                            state.beside = true;
                        }
                        if content_tab(ui, "原地升级", 0, !state.beside).clicked() {
                            state.beside = false;
                        }
                    });
                });
            }
            ui.add_space(12.0);
            egui::ScrollArea::vertical()
                .max_height(body_max)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    if state.show_list {
                        auto_list(ui, plan);
                    }
                    if s.asks == 0 {
                        ui.label(
                            egui::RichText::new("没有要你选的，都能自动处理。")
                                .size(13.0)
                                .color(t::sub()),
                        );
                    }
                    for (g, group) in GROUPS.iter().enumerate() {
                        content_group(ui, plan, g, group, &mut edits);
                    }
                    file_group(ui, plan, &state.opened, &mut edits);
                });
            ui.add_space(12.0);
            ui.separator();
            ui.add_space(8.0);
            if state.beside {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("新版本叫").size(13.0).color(t::sub()));
                    ui.add(
                        egui::TextEdit::singleline(&mut state.beside_name)
                            .desired_width(240.0)
                            .frame(field_frame()),
                    );
                    ui.label(egui::RichText::new("原来的不动").size(12.5).color(t::dim()));
                });
                ui.add_space(8.0);
            }
            ui.horizontal(|ui| {
                if !state.beside && state.worlds > 0 {
                    let text = format!("升级前给 {} 个世界做快照", state.worlds);
                    if check_label(ui, state.snapshot, &text)
                        .on_hover_text("整合包去掉的 Mod 如果加过方块，进世界后会消失；快照能退回")
                        .clicked()
                    {
                        state.snapshot = !state.snapshot;
                    }
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let label = if state.beside {
                        "另装一份"
                    } else if same {
                        "重装"
                    } else {
                        "升级"
                    };
                    let ok = !state.beside || !state.beside_name.trim().is_empty();
                    start = motion::primary_sized(ui, label, ok, 96.0, 32.0, 12.0);
                    ui.add_space(6.0);
                    close = motion::secondary_sized(ui, "取消", true, 64.0, 32.0, 12.0).clicked();
                });
            });
        });
        for edit in edits {
            apply_edit(&mut plan, &mut self.pack_upgrade.opened, edit);
        }
        if close || dismissed {
            plan.discard();
            return;
        }
        if pick_old && let Some(old) = crate::pages::versions::pick_modpack() {
            let (id, archive) = (plan.id.clone(), plan.archive.clone());
            plan.discard();
            self.start_pack_prepare(id, archive, Some(old));
            return;
        }
        self.pack_upgrade.plan = Some(plan);
        if start {
            self.start_pack_apply();
        }
    }
}

fn apply_edit(plan: &mut Plan, opened: &mut HashSet<String>, edit: Edit) {
    match edit {
        Edit::Toggle(i) => {
            if let Some(c) = plan.content.get_mut(i) {
                c.keep_mine = !c.keep_mine;
            }
        }
        Edit::Group(g, checked) => {
            let group = &GROUPS[g];
            for c in plan
                .content
                .iter_mut()
                .filter(|c| group.cases.contains(&c.case))
            {
                c.keep_mine = checked == group.check_is_mine;
            }
        }
        Edit::File(i, mine) => {
            if let Some(f) = plan.files.get_mut(i) {
                f.keep_mine = mine;
            }
        }
        Edit::Files(mine) => {
            for f in plan.files.iter_mut().filter(|f| f.ask()) {
                f.keep_mine = mine;
            }
        }
        Edit::Diff(path) => {
            if !opened.remove(&path) {
                opened.insert(path);
            }
        }
    }
}

/// 一行结果：「已升级到 6.5.0：更新 24、新加 1、留下你的 1」。
pub(crate) fn report_line(from: &str, r: &Report) -> String {
    let mut parts = Vec::new();
    for (n, what) in [
        (r.updated, "更新"),
        (r.added, "新加"),
        (r.removed, "去掉"),
        (r.kept, "留下你的"),
        (r.replaced, "换成新版本"),
        (r.disabled, "停用"),
    ] {
        if n > 0 {
            parts.push(format!("{what} {n}"));
        }
    }
    let detail = if parts.is_empty() {
        "没有要改的".into()
    } else {
        parts.join("、")
    };
    if r.id == from {
        format!("「{from}」已升级：{detail}")
    } else {
        format!("已另装一份「{}」：{detail}。「{from}」没动", r.id)
    }
}

fn metrics(ui: &mut egui::Ui, s: &upgrade::Summary) {
    ui.columns(4, |cols| {
        for (col, (label, n)) in cols.iter_mut().zip([
            ("更新", s.updated),
            ("新加", s.added),
            ("配置更新", s.configs),
            ("留你的改动", s.kept),
        ]) {
            egui::Frame::new()
                .fill(t::wash())
                .corner_radius(motion::R)
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(col, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(egui::RichText::new(label).size(12.0).color(t::sub()));
                    ui.label(
                        egui::RichText::new(n.to_string())
                            .size(20.0)
                            .family(display_family())
                            .color(t::ink()),
                    );
                });
        }
    });
}

fn note(ui: &mut egui::Ui, text: &str, color: egui::Color32, extra: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(t::tint(color, 0.10))
        .stroke(egui::Stroke::new(1.0, t::tint(color, 0.35)))
        .corner_radius(motion::R)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.add(egui::Label::new(egui::RichText::new(text).size(13.0).color(t::ink())).wrap());
            extra(ui);
        });
}

/// 「看清单」：自动处理的那些，一行一个。
fn auto_list(ui: &mut egui::Ui, plan: &Plan) {
    let mut lines: Vec<(&str, &str)> = Vec::new();
    for c in plan.content.iter().filter(|c| !c.case.ask()) {
        let what = match c.case {
            Case::Added => "新加",
            Case::PackRemoved => "去掉",
            _ => "更新",
        };
        lines.push((what, &c.name));
    }
    for f in plan.files.iter().filter(|f| !f.ask()) {
        let what = match &f.change {
            Change::Take => "用新包的",
            Change::Delete => "删掉",
            Change::Keep => "留你的",
            Change::Merged { kept, .. } if *kept > 0 => "合并",
            Change::Merged { .. } => "用新包的",
            _ => continue,
        };
        lines.push((what, &f.path));
    }
    for w in &plan.new_worlds {
        lines.push(("新世界", w));
    }
    egui::Frame::new()
        .fill(t::bg())
        .stroke(egui::Stroke::new(1.0, t::hairline()))
        .corner_radius(motion::R)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            let font = egui::FontId::proportional(12.5);
            for (what, text) in lines {
                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 21.0),
                    egui::Sense::hover(),
                );
                let painter = ui.painter();
                painter.text(
                    rect.left_center(),
                    egui::Align2::LEFT_CENTER,
                    what,
                    font.clone(),
                    t::dim(),
                );
                let shown = elide_middle(ui, text, &font, rect.width() - 70.0);
                painter.text(
                    rect.left_center() + egui::vec2(66.0, 0.0),
                    egui::Align2::LEFT_CENTER,
                    shown,
                    font.clone(),
                    t::ink(),
                );
            }
        });
    ui.add_space(4.0);
}

fn group_header(
    ui: &mut egui::Ui,
    title: &str,
    count: usize,
    on: &str,
    off: &str,
    all_on: bool,
    all_off: bool,
) -> Option<bool> {
    let mut pick = None;
    ui.add_space(10.0);
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new(format!("{title} · {count}"))
                .size(13.0)
                .family(bold_family())
                .color(t::ink()),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            segmented_bar(ui, title, |ui| {
                // 外面是从右往左排的：先放的在右边。
                if content_tab(ui, off, 0, all_off).clicked() {
                    pick = Some(false);
                }
                if content_tab(ui, on, 0, all_on).clicked() {
                    pick = Some(true);
                }
            });
        });
    });
    ui.add_space(2.0);
    pick
}

fn content_group(ui: &mut egui::Ui, plan: &Plan, g: usize, group: &Group, edits: &mut Vec<Edit>) {
    let items: Vec<(usize, &upgrade::Content)> = plan
        .content
        .iter()
        .enumerate()
        .filter(|(_, c)| group.cases.contains(&c.case))
        .collect();
    if items.is_empty() {
        return;
    }
    let checked = |c: &upgrade::Content| c.keep_mine == group.check_is_mine;
    let all_on = items.iter().all(|(_, c)| checked(c));
    let all_off = items.iter().all(|(_, c)| !checked(c));
    if let Some(on) = group_header(
        ui,
        group.title,
        items.len(),
        group.on,
        group.off,
        all_on,
        all_off,
    ) {
        edits.push(Edit::Group(g, on));
    }
    for (i, c) in items {
        if check_row(ui, checked(c), &c.name, |ui| content_tags(ui, c)) {
            edits.push(Edit::Toggle(i));
        }
    }
}

/// 右边的标签：能不能用、加了方块、是什么。
fn content_tags(ui: &mut egui::Ui, c: &upgrade::Content) {
    match &c.compat {
        Compat::Same => {}
        Compat::Fits => tag(ui, "能用", t::ok()),
        Compat::Update(r) => tag(
            ui,
            &format!("换成 {}", short_text(&r.version, 18)),
            t::accent(),
        ),
        Compat::Missing => tag(ui, "没有适配的版本，会停用", t::warn()),
        Compat::Unknown => tag(ui, "查不到能不能用，会停用", t::warn()),
    }
    if c.blocks {
        ui.add(egui::Label::new(
            egui::RichText::new("加了方块").size(13.0).color(t::warn()),
        ))
        .on_hover_text("去掉后，世界里这个 Mod 的方块和物品会消失");
    }
    if c.case == Case::BothAdded {
        tag(ui, "新包也带了", t::sub());
    }
    if c.kind != mods::ContentKind::Mod {
        tag(ui, c.kind.label(), t::sub());
    }
}

/// 一行带勾的。点哪都能勾。返回点了没有。
fn check_row(ui: &mut egui::Ui, on: bool, name: &str, tags: impl FnOnce(&mut egui::Ui)) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
    list_row_fill(ui, rect, false, &response);
    let painter = ui.painter();
    paint_check(painter, egui::pos2(rect.left() + 14.0, rect.center().y), on);
    painter.text(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        short_text(name, 34),
        egui::FontId::proportional(13.0),
        if on { t::ink() } else { t::sub() },
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(egui::vec2(8.0, 4.0)))
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    tags(&mut child);
    response.clicked()
}

/// 勾选框本身：勾上是实心的强调色，没勾是细边。
fn paint_check(painter: &egui::Painter, center: egui::Pos2, on: bool) {
    let r = egui::Rect::from_center_size(center, egui::vec2(14.0, 14.0));
    if on {
        painter.rect_filled(r, 3.0, t::accent());
        painter.line(
            vec![
                r.left_center() + egui::vec2(3.0, 0.0),
                r.center_bottom() + egui::vec2(-1.0, -3.5),
                r.right_top() + egui::vec2(-3.0, 3.5),
            ],
            egui::Stroke::new(1.6, t::on_accent()),
        );
    } else {
        painter.rect_stroke(
            r,
            3.0,
            egui::Stroke::new(1.0, t::control()),
            egui::StrokeKind::Inside,
        );
    }
}

/// 单选的一行，点哪都算。
fn radio_row(ui: &mut egui::Ui, on: bool, text: &str) -> bool {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
    list_row_fill(ui, rect, false, &response);
    let painter = ui.painter();
    let c = egui::pos2(rect.left() + 14.0, rect.center().y);
    if on {
        painter.circle_filled(c, 7.0, t::accent());
        painter.circle_filled(c, 2.6, t::on_accent());
    } else {
        painter.circle_stroke(c, 6.5, egui::Stroke::new(1.0, t::control()));
    }
    painter.text(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(13.0),
        if on { t::ink() } else { t::sub() },
    );
    response.clicked()
}

/// 勾选框加一句话，点字也算。
fn check_label(ui: &mut egui::Ui, on: bool, text: &str) -> egui::Response {
    let font = egui::FontId::proportional(13.0);
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), font, t::ink());
    let size = egui::vec2(22.0 + galley.size().x, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let painter = ui.painter();
    paint_check(painter, egui::pos2(rect.left() + 7.0, rect.center().y), on);
    painter.galley(
        egui::pos2(rect.left() + 22.0, rect.center().y - galley.size().y / 2.0),
        galley,
        t::ink(),
    );
    response
}

fn file_group(ui: &mut egui::Ui, plan: &Plan, opened: &HashSet<String>, edits: &mut Vec<Edit>) {
    let items: Vec<(usize, &upgrade::FileItem)> = plan
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.ask())
        .collect();
    if items.is_empty() {
        return;
    }
    let all_mine = items.iter().all(|(_, f)| f.keep_mine);
    let all_pack = items.iter().all(|(_, f)| !f.keep_mine);
    if let Some(mine) = group_header(
        ui,
        "两边都改了的配置",
        items.len(),
        "都留我的",
        "都用新包的",
        all_mine,
        all_pack,
    ) {
        edits.push(Edit::Files(mine));
    }
    for (i, f) in items {
        let (rect, _) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 36.0), egui::Sense::hover());
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(rect.shrink2(egui::vec2(8.0, 3.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        let shown = elide_middle(&child, &f.path, &egui::FontId::monospace(12.0), 300.0);
        child
            .label(
                egui::RichText::new(shown)
                    .size(12.0)
                    .monospace()
                    .color(t::ink()),
            )
            .on_hover_text(&f.path);
        child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if action_link(ui, "对比").clicked() {
                edits.push(Edit::Diff(f.path.clone()));
            }
            ui.add_space(6.0);
            segmented_bar(ui, &format!("pack_file_{i}"), |ui| {
                if content_tab(ui, "新包", 0, !f.keep_mine).clicked() {
                    edits.push(Edit::File(i, false));
                }
                if content_tab(ui, "我的", 0, f.keep_mine).clicked() {
                    edits.push(Edit::File(i, true));
                }
            });
            ui.add_space(6.0);
            let what = match &f.change {
                Change::Conflict(m) => format!("{} 项", m.conflicts.len()),
                _ => "整个文件".into(),
            };
            ui.label(egui::RichText::new(what).size(12.5).color(t::sub()));
        });
        if opened.contains(&f.path) {
            diff_box(ui, f);
        }
    }
}

fn diff_box(ui: &mut egui::Ui, f: &upgrade::FileItem) {
    egui::Frame::new()
        .fill(t::bg())
        .stroke(egui::Stroke::new(1.0, t::hairline()))
        .corner_radius(motion::R)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            match &f.change {
                Change::Conflict(m) => {
                    for c in &m.conflicts {
                        ui.label(
                            egui::RichText::new(&c.key)
                                .size(12.0)
                                .monospace()
                                .color(t::sub()),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.label(egui::RichText::new("我的").size(12.0).color(t::dim()));
                            ui.label(egui::RichText::new(&c.mine).size(12.0).monospace());
                            ui.add_space(10.0);
                            ui.label(egui::RichText::new("新包").size(12.0).color(t::dim()));
                            ui.label(egui::RichText::new(&c.pack).size(12.0).monospace());
                        });
                    }
                    if m.kept > 0 {
                        ui.label(
                            egui::RichText::new(format!("另有 {} 项只有你改过，会留着", m.kept))
                                .size(12.0)
                                .color(t::dim()),
                        );
                    }
                }
                _ => {
                    ui.label(
                        egui::RichText::new("这种文件不能按项合并，只能整份选一边。")
                            .size(12.5)
                            .color(t::sub()),
                    );
                }
            }
        });
}
