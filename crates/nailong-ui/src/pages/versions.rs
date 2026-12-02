//! 版本：已安装列表和详情、安装新版本、修复缺失的文件、导入整合包。

use crate::prelude::*;

impl App {
    pub(crate) fn open_install(&mut self) {
        if self.page_locked() {
            return;
        }
        self.go(Page::Install);
        self.install.repair_target = None;
        if self.install.catalog.is_some() {
            self.pick_defaults();
        } else {
            self.load_catalog();
        }
    }

    /// 离开安装页：有版本回版本页，一个都没有回启动台（首次引导）。
    pub(crate) fn leave_install(&mut self) {
        if self.rows.is_empty() {
            self.page = Page::Home;
        } else {
            self.page = Page::Versions;
            self.ensure_visible_selection();
        }
    }

    pub(crate) fn load_catalog(&mut self) {
        if self.install.catalog.is_some()
            || self.install.catalog_loading
            || self.install.catalog_rx.is_some()
            || self.busy.is_some()
        {
            return;
        }
        self.install.catalog_loading = true;
        self.install.catalog_error = None;
        let (tx, rx) = mpsc::channel();
        self.install.catalog_rx = Some(rx);
        let root = self.root.clone();
        let source = self.prefs.source.clone();
        std::thread::spawn(move || {
            let result = catalog::load(&root, &source).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Catalog(result));
        });
    }

    pub(crate) fn pick_defaults(&mut self) {
        let Some(cat) = self.install.catalog.clone() else {
            return;
        };
        let mc = if cat.minecraft.iter().any(|v| v == "1.21.1") {
            "1.21.1".to_string()
        } else {
            cat.minecraft.first().cloned().unwrap_or_default()
        };
        self.install.mc = mc.clone();
        self.install.kind = preferred_kind(&cat, &mc);
        self.install.fabric = preferred_fabric(&cat);
        self.install.neoforge = preferred_neoforge(&cat, &mc);
        self.install.forge = preferred_forge(&cat, &mc);
    }

    /// 补全：对这个版本（同一个名字）再装一遍。游戏文件不动，只重写版本 JSON 和 jar。
    pub(crate) fn start_repair(&mut self, row: Row) {
        self.start_install_worker(
            row.mc,
            row.loader,
            row.loader_version.unwrap_or_default(),
            row.id,
        );
    }

    /// 导入整合包。已经装过同一个包时先问：升级现有的，还是另装一份。
    pub(crate) fn start_modpack(&mut self, path: PathBuf) {
        if self.busy.is_some() {
            return;
        }
        if path.is_file() && self.ask_pack_upgrade(&path) {
            return;
        }
        self.start_modpack_fresh(path);
    }

    /// 当成新的整合包导入，不问。
    pub(crate) fn start_modpack_fresh(&mut self, path: PathBuf) {
        if self.busy.is_some() {
            return;
        }
        if !path.is_file() {
            self.error = Some(format!("找不到整合包: {}", path.display()));
            return;
        }
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "整合包".to_string());
        self.error = None;
        self.notice = None;
        self.page = Page::Install;
        let token = cancel::reset();
        self.cancel_requested = false;
        self.busy = Some(Task::Install);
        self.activity = Some(
            Activity::new(name.clone(), "准备导入整合包").expect(crate::activity::plan::MODPACK),
        );
        self.install.repair_target = Some(RepairTarget::Modpack(path.clone()));
        self.log.push(format!("导入整合包 {name}"));

        let root = self.root.clone();
        let source = self.prefs.source.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let tx = Arc::new(Mutex::new(tx));
        let sink: Sink = {
            let tx = tx.clone();
            from_fn(move |p| {
                if let Ok(tx) = tx.lock() {
                    let _ = tx.send(Msg::Progress(p));
                }
            })
        };
        cancel::spawn(token, move || {
            let msg = match modpack::import_pack(&root, &path, &source, &sink) {
                Ok(pack) => Msg::InstallDone(pack.id),
                Err(Error::Cancelled) => Msg::InstallCancelled,
                Err(e) => Msg::InstallFailed(e.to_string()),
            };
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(msg);
            }
        });
    }

    /// 装一个版本到 `versions/<name>/`。名字已存在就是补全或换加载器版本。
    pub(crate) fn start_install_worker(
        &mut self,
        mc: String,
        loader: LoaderKind,
        version: String,
        name: String,
    ) {
        if self.busy.is_some() {
            return;
        }
        if loader != LoaderKind::Vanilla && version.is_empty() {
            self.error = Some(format!("这个版本没有可用的 {}", loader.name()));
            return;
        }
        // 补全正在玩的版本会改它的文件：等游戏退出。
        if self.is_running(&name) {
            self.error = Some("游戏正在使用这个版本，退出游戏后再修改".into());
            return;
        }
        let name = match versions::check_name(&name) {
            Ok(name) => name,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        let target_label = if loader == LoaderKind::Vanilla {
            mc.clone()
        } else {
            format!("{mc} · {} {version}", loader.name())
        };
        self.error = None;
        self.notice = None;
        self.page = Page::Install;
        let token = cancel::reset();
        self.cancel_requested = false;
        self.busy = Some(Task::Install);
        self.activity = Some(
            Activity::new(name.clone(), "准备安装").expect(match loader {
                LoaderKind::Forge | LoaderKind::NeoForge => crate::activity::plan::FORGE,
                LoaderKind::Vanilla | LoaderKind::Fabric => crate::activity::plan::VANILLA,
            }),
        );
        self.install.repair_target = Some(RepairTarget::Loader {
            mc: mc.clone(),
            loader,
            version: version.clone(),
            name: name.clone(),
        });
        self.install.mc = mc.clone();
        self.install.kind = loader;
        match loader {
            LoaderKind::Fabric => self.install.fabric = version.clone(),
            LoaderKind::NeoForge => self.install.neoforge = version.clone(),
            LoaderKind::Forge => self.install.forge = version.clone(),
            LoaderKind::Vanilla => {}
        }
        self.log.push(format!("安装 {name}（{target_label}）"));

        let root = self.root.clone();
        let source = self.prefs.source.clone();
        let point_dir = root.version_dir(&name);
        let point_files = vec![format!("{name}.json"), format!("{name}.jar")];
        let point_json = root.version_json(&name);
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        let tx = Arc::new(Mutex::new(tx));
        let sink: Sink = {
            let tx = tx.clone();
            from_fn(move |p| {
                if let Ok(tx) = tx.lock() {
                    let _ = tx.send(Msg::Progress(p));
                }
            })
        };
        cancel::spawn(token, move || {
            // 补全或换加载器版本前留一份，恢复点里会带上版本 JSON 与 jar。
            if point_json.is_file()
                && let Err(e) = rollback::backup_extra(&point_dir, "更新加载器前", &point_files)
            {
                if let Ok(tx) = tx.lock() {
                    let _ = tx.send(Msg::InstallFailed(format!("无法创建恢复点: {e}")));
                }
                return;
            }
            let version = (loader != LoaderKind::Vanilla).then_some(version);
            let result = versions::install(
                &root,
                &name,
                &mc,
                loader.core(),
                version.as_deref(),
                &source,
                &sink,
            );
            let msg = match result {
                Ok(name) => Msg::InstallDone(name),
                Err(Error::Cancelled) => Msg::InstallCancelled,
                Err(e) => Msg::InstallFailed(e.to_string()),
            };
            if let Ok(tx) = tx.lock() {
                let _ = tx.send(msg);
            }
        });
    }

    pub(crate) fn delete_row(&mut self, row: &Row, permanent: bool) {
        if let Some(reason) = self.write_block(Some(&row.id)) {
            self.error = Some(reason.into());
            self.delete_confirm = None;
            return;
        }
        let result = if permanent {
            versions::remove_permanently(&self.root, &row.id)
        } else {
            versions::remove(&self.root, &row.id)
        };
        match result {
            Ok(()) => {
                self.delete_failed = None;
                self.notice = Some(if permanent {
                    format!("已删除「{}」", row.id)
                } else {
                    format!("已把「{}」移到回收站", row.id)
                });
                self.error = None;
                self.delete_confirm = None;
                self.refresh();
                if self.rows.is_empty() {
                    self.open_install();
                }
            }
            Err(e) => {
                self.delete_confirm = None;
                if permanent {
                    self.error = Some(format!("没能删除：{e}"));
                } else {
                    // 回收站用不了（比如在 U 盘上）：问要不要直接删。
                    self.error = Some(e.to_string());
                    self.delete_failed = Some(row.id.clone());
                }
            }
        }
    }

    pub(crate) fn version_actions(
        &mut self,
        ui: &mut egui::Ui,
        row: &Row,
        open_dir: &mut Option<PathBuf>,
    ) {
        if self.is_running(&row.id) {
            if self.play.stop_confirm.as_deref() == Some(row.id.as_str()) {
                if danger_button(ui, "确认结束", 92.0, 34.0)
                    .on_hover_text("没存盘的进度会丢")
                    .clicked()
                {
                    self.stop_game(&row.id);
                }
            } else if motion::secondary_sized(ui, "结束游戏", true, 92.0, 34.0, 13.0)
                .on_hover_text("游戏卡住时用")
                .clicked()
            {
                self.play.stop_confirm = Some(row.id.clone());
            }
        } else {
            let block = self.launch_block(row);
            let response = ui.add_enabled_ui(block.is_none(), |ui| {
                motion::primary_sized_glyph(
                    ui,
                    "启动",
                    block.is_none(),
                    92.0,
                    34.0,
                    13.0,
                    motion::PrimaryGlyph::Play,
                )
            });
            if let Some(reason) = &block {
                response.response.on_disabled_hover_text(reason);
            } else if response.inner {
                self.launch_row(row, None);
            }
        }
        ui.add_space(6.0);
        if motion::secondary_sized(ui, "启动参数", true, 78.0, 34.0, 12.0)
            .on_hover_text("修改此版本的 Java、内存、回收器与窗口")
            .clicked()
        {
            self.open_launch_edit(row);
        }
        ui.add_space(6.0);
        if motion::secondary_sized(ui, "复制", self.busy.is_none(), 58.0, 34.0, 12.0)
            .on_hover_text("复制一份此版本")
            .clicked()
        {
            self.open_duplicate(row);
        }
        ui.add_space(6.0);
        if motion::secondary_sized(ui, "导出整合包", self.busy.is_none(), 92.0, 34.0, 12.0)
            .on_hover_text("导出为 .mrpack 整合包")
            .clicked()
        {
            self.open_export(row);
        }
        ui.add_space(6.0);
        if motion::secondary_sized(ui, "打开目录", true, 76.0, 34.0, 12.0).clicked() {
            *open_dir = Some(row.game_dir.clone());
        }
    }

    pub(crate) fn manage_view(&mut self, ui: &mut egui::Ui) {
        let rows: Vec<Row> = self.rows.clone();
        if self.selected.is_none()
            && let Some(first) = rows.first()
        {
            self.selected = Some(first.id.clone());
        }
        // ↑ ↓ 在版本之间切换；正在输入（改名之类）时不抢键。
        let step = ui.ctx().input(|i| {
            if i.key_pressed(egui::Key::ArrowDown) {
                1
            } else if i.key_pressed(egui::Key::ArrowUp) {
                -1
            } else {
                0
            }
        });
        if step != 0
            && !ui.ctx().egui_wants_keyboard_input()
            && let Some(index) = rows
                .iter()
                .position(|row| Some(&row.id) == self.selected.as_ref())
        {
            let next = (index as i32 + step).clamp(0, rows.len() as i32 - 1) as usize;
            if next != index {
                self.selected = Some(rows[next].id.clone());
                self.delete_confirm = None;
                self.delete_failed = None;
                self.renaming = None;
            }
        }
        let selected = self.selected_row();
        let mut chosen: Option<Row> = None;
        let mut go_install = false;
        let mut delete_target: Option<(Row, bool)> = None;
        let mut row_menu: Option<(Row, RowAction)> = None;
        let busy = self.busy.is_some();
        let query = self.version_query.trim().to_lowercase();
        let shown: Vec<&Row> = rows
            .iter()
            .filter(|row| {
                query.is_empty()
                    || row.id.to_lowercase().contains(&query)
                    || row_kind(row).to_lowercase().contains(&query)
            })
            .collect();
        let mut open_dir: Option<PathBuf> = None;

        egui::Panel::left("manage_versions")
            .resizable(false)
            .exact_size(292.0)
            .frame(
                egui::Frame::new()
                    .fill(t::bg())
                    .inner_margin(egui::Margin::symmetric(14, 18)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("版本")
                            .size(15.0)
                            .family(display_family())
                            .color(t::ink()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (plus_rect, plus_resp) =
                            ui.allocate_exact_size(egui::vec2(26.0, 24.0), egui::Sense::click());
                        let ph = motion::hover_amount(
                            ui,
                            plus_resp.id.with("plus_h"),
                            plus_resp.hovered(),
                        );
                        ui.painter().rect(
                            plus_rect,
                            motion::R,
                            motion::mix(t::surface(), t::wash(), ph),
                            egui::Stroke::new(1.0, motion::mix(t::hairline(), t::accent(), ph)),
                            egui::StrokeKind::Inside,
                        );
                        let c = plus_rect.center();
                        let s = egui::Stroke::new(1.5, motion::mix(t::sub(), t::accent(), ph));
                        ui.painter()
                            .line_segment([c + egui::vec2(-4.0, 0.0), c + egui::vec2(4.0, 0.0)], s);
                        ui.painter()
                            .line_segment([c + egui::vec2(0.0, -4.0), c + egui::vec2(0.0, 4.0)], s);
                        if plus_resp.on_hover_text("安装新版本").clicked() {
                            go_install = true;
                        }
                        ui.label(
                            egui::RichText::new(format!("{}", rows.len()))
                                .size(13.0)
                                .color(t::sub()),
                        );
                    });
                });
                ui.add_space(10.0);
                // 版本多了才要搜。
                if rows.len() > 6 || !self.version_query.is_empty() {
                    let search = search_field(
                        ui,
                        &mut self.version_query,
                        "搜索版本",
                        ui.available_width(),
                    );
                    if std::mem::take(&mut self.version_search_focus) {
                        search.request_focus();
                    }
                    if search.has_focus() && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        self.version_query.clear();
                    }
                    ui.add_space(8.0);
                }
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .max_height((ui.available_height() - 46.0).max(120.0))
                    .show(ui, |ui| {
                        if shown.is_empty() {
                            ui.add_space(12.0);
                            ui.label(
                                egui::RichText::new("没有符合的版本")
                                    .size(13.0)
                                    .color(t::dim()),
                            );
                        }
                        let ver_bg_slot = ui.painter().add(egui::Shape::Noop);
                        let ver_bar_slot = ui.painter().add(egui::Shape::Noop);
                        let mut active_ver_rect = None;
                        let mut active_ver_key = 0u64;
                        for &row in &shown {
                            let active = selected.as_ref().is_some_and(|item| item.id == row.id);
                            let note =
                                match self.session(&row.id) {
                                    Some(session) => Some((session.status(), true)),
                                    None => {
                                        self.play.stats.get(&row.id).filter(|s| s.last > 0).map(
                                            |s| {
                                                (
                                                    format!(
                                                        "{}玩过",
                                                        human_age(s.last).replace(" ", "")
                                                    ),
                                                    false,
                                                )
                                            },
                                        )
                                    }
                                };
                            let response = version_row(ui, row, active, note);
                            if active {
                                active_ver_rect = Some(response.rect);
                                active_ver_key = transition::hash_u64(&row.id);
                            }
                            if response.clicked() {
                                chosen = Some(row.clone());
                            }
                            // 右键：常用的几件事不用先选中再去右边找。
                            response.context_menu(|ui| {
                                ui.set_min_width(160.0);
                                let mut pick = |action| row_menu = Some((row.clone(), action));
                                if ui.add_enabled(!busy, egui::Button::new("启动")).clicked() {
                                    pick(RowAction::Launch);
                                }
                                if ui.button("打开文件夹").clicked() {
                                    pick(RowAction::OpenFolder);
                                }
                                if ui.add_enabled(!busy, egui::Button::new("改名")).clicked() {
                                    pick(RowAction::Rename);
                                }
                                if ui
                                    .add_enabled(!busy, egui::Button::new("复制一份"))
                                    .clicked()
                                {
                                    pick(RowAction::Duplicate);
                                }
                                if ui
                                    .add_enabled(!busy, egui::Button::new("导出整合包"))
                                    .clicked()
                                {
                                    pick(RowAction::Export);
                                }
                                if row.pack.is_some()
                                    && ui
                                        .add_enabled(!busy, egui::Button::new("升级整合包…"))
                                        .clicked()
                                {
                                    pick(RowAction::UpgradePack);
                                }
                                ui.separator();
                                if ui
                                    .add_enabled(
                                        !busy,
                                        egui::Button::new(
                                            egui::RichText::new("移到回收站").color(t::danger()),
                                        ),
                                    )
                                    .clicked()
                                {
                                    pick(RowAction::Delete);
                                }
                            });
                        }
                        if let Some(target) = active_ver_rect {
                            let pill = motion::spring_rect_on_key(
                                ui.ctx(),
                                egui::Id::unique("cairn_versions_active_pill"),
                                active_ver_key,
                                target,
                            );
                            ui.painter().set(
                                ver_bg_slot,
                                egui::epaint::RectShape::filled(pill, motion::R, t::wash()),
                            );
                            ui.painter()
                                .set(ver_bar_slot, active_accent_bar_shape(pill));
                        }
                    });
                ui.with_layout(egui::Layout::bottom_up(egui::Align::LEFT), |ui| {
                    ui.label(
                        egui::RichText::new("拖入 .mrpack / .zip 可直接导入整合包")
                            .size(13.0)
                            .color(t::dim()),
                    );
                    ui.add_space(4.0);
                });
                let panel_rect = ui.clip_rect();
                ui.painter().line_segment(
                    [
                        egui::pos2(panel_rect.right() - 0.5, panel_rect.top()),
                        egui::pos2(panel_rect.right() - 0.5, panel_rect.bottom()),
                    ],
                    egui::Stroke::new(1.0, t::hairline()),
                );
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::symmetric(30, 26)),
            )
            .show(ui, |ui| {
                let stage_rect = ui.available_rect_before_wrap();
                let row_idx = selected
                    .as_ref()
                    .and_then(|s| self.rows.iter().position(|r| r.id == s.id))
                    .unwrap_or(0) as u64;
                let detail_key = (row_idx << 32)
                    | (selected
                        .as_ref()
                        .map_or(0, |s| transition::hash_u64(&s.id))
                        & 0xFFFF_FFFF);
                transition::run_region(
                    ui,
                    egui::Id::unique("cairn_version_detail_stage"),
                    detail_key,
                    stage_rect,
                    |from, to| {
                        let sign = if (to >> 32) >= (from >> 32) { 1.0 } else { -1.0 };
                        (egui::vec2(0.0, sign), transition::Spec::SUB_PANE)
                    },
                    |ui| {
                let Some(row) = selected.clone() else {
                    ui.vertical_centered(|ui| {
                        ui.add_space(110.0);
                        ui.label(
                            egui::RichText::new("还没有安装任何版本")
                                .size(15.0)
                                .family(bold_family()),
                        );
                        ui.add_space(16.0);
                        if ui
                            .add(
                                egui::Button::new(
                                    egui::RichText::new("安装新版本")
                                        .size(13.0)
                                        .family(bold_family())
                                        .color(t::ink()),
                                )
                                .fill(t::accent())
                                .corner_radius(motion::R)
                                .min_size(egui::vec2(150.0, 38.0)),
                            )
                            .clicked()
                        {
                            go_install = true;
                        }
                    });
                    return;
                };

                let compact = ui.available_width() < 900.0;
                ui.horizontal(|ui| {
                    let title_w = if compact {
                        ui.available_width()
                    } else {
                        (ui.available_width() - 300.0).max(240.0)
                    };
                    ui.allocate_ui_with_layout(
                        egui::vec2(title_w, 64.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.horizontal_top(|ui| {
                                ui.vertical(|ui| {
                                    // 长名字换行完整显示，不截断。
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&row.id)
                                                .size(24.0)
                                                .family(display_family())
                                                .color(t::ink()),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                            ui.add_space(1.0);
                            ui.horizontal(|ui| {
                                status_dot(ui, row.health.missing == 0);
                                let ltone = t::loader_tone(row.loader.name());
                                tag_pill(ui, row.loader.name(), ltone, t::tint(ltone, 0.12));
                                let spec_line = match (&row.pack, &row.loader_version) {
                                    (Some(_), Some(v)) => format!("整合包 · {} · {v}", row.mc),
                                    (Some(_), None) => format!("整合包 · {}", row.mc),
                                    (None, Some(v)) => format!("{} · {v}", row.mc),
                                    (None, None) => row.mc.clone(),
                                };
                                ui.label(
                                    egui::RichText::new(spec_line)
                                        .size(13.0)
                                        .color(t::sub()),
                                );
                                ui.label(egui::RichText::new("·").size(13.0).color(t::sub()));
                                ui.label(
                                    egui::RichText::new(if row.health.missing == 0 {
                                        "安装完整".to_string()
                                    } else {
                                        format!("缺 {} 个文件", row.health.missing)
                                    })
                                    .size(13.0)
                                    .color(if row.health.missing == 0 { t::ok() } else { t::warn() }),
                                );
                                if row.health.missing > 0
                                    && ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("补全").size(13.0),
                                            )
                                            .fill(t::bg())
                                            .stroke(egui::Stroke::new(1.0, t::hairline()))
                                            .corner_radius(motion::R)
                                            .min_size(egui::vec2(40.0, 20.0)),
                                        )
                                        .clicked()
                                {
                                    self.selected = Some(row.id.clone());
                                    self.start_repair(row.clone());
                                }
                            });
                        },
                    );
                    if !compact {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            self.version_actions(ui, &row, &mut open_dir);
                        });
                    }
                });
                if compact {
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        self.version_actions(ui, &row, &mut open_dir);
                    });
                }

                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.add_space(16.0);
                        let (mods, packs, shaders, worlds) = self.version_summary(&row);
                        let stat = self.play.stats.get(&row.id).cloned().unwrap_or_default();
                        let memory = self.memory_label(&row);
                        let mut go_content: Option<mods::ContentKind> = None;
                        let mut go_worlds = false;
                        let stats_frame = egui::Frame::new()
                            .fill(t::surface())
                            .stroke(egui::Stroke::new(1.0, t::hairline()))
                            .corner_radius(motion::R_CARD)
                            .inner_margin(egui::Margin::symmetric(10, 10))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 0.0;
                                    // 数字就是入口：点 Mod 去内容页，点存档去存档页。
                                    for (idx, (value, label, kind)) in [
                                        (mods, "Mod", Some(mods::ContentKind::Mod)),
                                        (packs, "资源包", Some(mods::ContentKind::ResourcePack)),
                                        (shaders, "光影", Some(mods::ContentKind::Shader)),
                                        (worlds, "存档", None),
                                    ]
                                    .into_iter()
                                    .enumerate()
                                    {
                                        if stat_button(ui, value, label, idx > 0).clicked() {
                                            match kind {
                                                Some(kind) => go_content = Some(kind),
                                                None => go_worlds = true,
                                            }
                                        }
                                    }
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.add_space(8.0);
                                            ui.vertical(|ui| {
                                                ui.spacing_mut().item_spacing.y = 2.0;
                                                ui.label(
                                                    egui::RichText::new(if stat.launches > 0 {
                                                        format!(
                                                            "玩了 {} · {} 次",
                                                            nailong_core::played::human(stat.seconds),
                                                            stat.launches
                                                        )
                                                    } else {
                                                        "还没玩过".into()
                                                    })
                                                    .size(13.0)
                                                    .color(t::sub()),
                                                );
                                                ui.label(
                                                    egui::RichText::new(memory)
                                                        .size(13.0)
                                                        .color(t::dim()),
                                                );
                                            });
                                        },
                                    );
                                });
                            })
                            .response;
                        motion::rim_top(ui.painter(), stats_frame.rect, motion::R_CARD);
                        if let Some(kind) = go_content {
                            self.selected = Some(row.id.clone());
                            self.open_content(true);
                            self.content.kind = kind;
                        }
                        if go_worlds {
                            self.open_saves(row.clone());
                        }

                        ui.add_space(18.0);
                        ui.label(
                            egui::RichText::new("安装信息")
                                .size(15.0)
                                .family(bold_family())
                                .color(t::sub()),
                        );
                        ui.add_space(8.0);
                        let mut upgrade_pack = false;
                        let info_frame = egui::Frame::new()
                            .fill(t::surface())
                            .stroke(egui::Stroke::new(1.0, t::hairline()))
                            .corner_radius(motion::R_CARD)
                            .inner_margin(egui::Margin::symmetric(16, 14))
                            .show(ui, |ui| {
                                self.name_line(ui, &row);
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(6.0);
                                info_line(
                                    ui,
                                    "加载器",
                                    &match &row.loader_version {
                                        Some(version) => {
                                            format!("{} {}", row.loader.name(), version)
                                        }
                                        None => row.loader.name().to_string(),
                                    },
                                );
                                if let Some(pack) = &row.pack {
                                    ui.add_space(6.0);
                                    ui.separator();
                                    ui.add_space(6.0);
                                    let value = match &row.pack_version {
                                        Some(v) => format!("{pack} · {v}"),
                                        None => pack.clone(),
                                    };
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            egui::RichText::new("整合包")
                                                .size(13.0)
                                                .color(t::sub()),
                                        );
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if action_link(ui, "升级…")
                                                    .on_hover_text(
                                                        "换成这个整合包的新版本，存档和你的改动会留着",
                                                    )
                                                    .clicked()
                                                {
                                                    upgrade_pack = true;
                                                }
                                                ui.add_space(8.0);
                                                ui.label(egui::RichText::new(value).size(13.0));
                                            },
                                        );
                                    });
                                }
                                ui.add_space(6.0);
                                ui.separator();
                                ui.add_space(6.0);
                                let dir = row.game_dir.clone();
                                ui.horizontal(|ui| {
                                    if path_row(ui, "文件夹", &dir) {
                                        open_dir = Some(dir.clone());
                                    }
                                });
                                let own = row.game_dir == self.root.version_dir(&row.id);
                                if !own {
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(
                                            "未隔离：与 .minecraft 共用 Mod、存档和配置",
                                        )
                                        .size(13.0)
                                        .color(t::warn()),
                                    );
                                }
                            })
                            .response;
                        motion::rim_top(ui.painter(), info_frame.rect, motion::R_CARD);
                        if upgrade_pack {
                            self.begin_pack_upgrade(&row);
                        }

                        ui.add_space(16.0);
                        ui.horizontal(|ui| {
                            if self.delete_failed.as_deref() == Some(row.id.as_str()) {
                                ui.label(
                                    egui::RichText::new("回收站用不了。直接删除？删了找不回来。")
                                        .size(13.0)
                                        .color(t::warn()),
                                );
                                if ui.button("取消").clicked() {
                                    self.delete_failed = None;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("直接删除")
                                                .size(13.0)
                                                .color(t::danger()),
                                        )
                                        .fill(t::tint(t::danger(), 0.16))
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            t::tint(t::danger(), 0.71),
                                        )),
                                    )
                                    .clicked()
                                {
                                    delete_target = Some((row.clone(), true));
                                }
                            } else if self.delete_confirm.as_deref() == Some(row.id.as_str()) {
                                let worlds = self.version_summary(&row).3;
                                // 没开版本隔离的（别的启动器装的）：存档在 .minecraft 里，不跟着走。
                                let own = row.game_dir == self.root.version_dir(&row.id);
                                ui.label(
                                    egui::RichText::new(if !own {
                                        format!("把「{}」移到回收站？存档和 Mod 在 .minecraft 里，不会动", row.id)
                                    } else if worlds > 0 {
                                        format!("把「{}」连同 {worlds} 个世界移到回收站？", row.id)
                                    } else {
                                        format!("把「{}」移到回收站？", row.id)
                                    })
                                    .size(13.0)
                                    .color(t::warn()),
                                );
                                if ui.button("取消").clicked() {
                                    self.delete_confirm = None;
                                }
                                if ui
                                    .add(
                                        egui::Button::new(
                                            egui::RichText::new("移到回收站")
                                                .size(13.0)
                                                .color(t::danger()),
                                        )
                                        .fill(t::tint(t::danger(), 0.16))
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            t::tint(t::danger(), 0.71),
                                        )),
                                    )
                                    .clicked()
                                {
                                    delete_target = Some((row.clone(), false));
                                }
                            } else {
                                let (del_rect, del_resp) = ui.allocate_exact_size(
                                    egui::vec2(108.0, 32.0),
                                    egui::Sense::click(),
                                );
                                let dh = motion::hover_amount(
                                    ui,
                                    del_resp.id.with("del_h"),
                                    del_resp.hovered(),
                                );
                                ui.painter().rect(
                                    del_rect,
                                    motion::R,
                                    motion::mix(t::surface(), t::tint(t::danger(), 0.12), dh),
                                    egui::Stroke::new(
                                        1.0,
                                        motion::mix(t::hairline(), t::tint(t::danger(), 0.65), dh),
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                                ui.painter().text(
                                    del_rect.center(),
                                    egui::Align2::CENTER_CENTER,
                                    "删除这个版本",
                                    egui::FontId::proportional(13.0),
                                    t::danger(),
                                );
                                if del_resp.clicked() {
                                    self.delete_confirm = Some(row.id.clone());
                                }
                            }
                        });
                    });
                    },
                );
            });

        if let Some(row) = chosen {
            self.selected = Some(row.id.clone());
            self.delete_confirm = None;
            self.delete_failed = None;
            self.renaming = None;
        }
        if let Some((row, action)) = row_menu {
            self.selected = Some(row.id.clone());
            self.delete_failed = None;
            match action {
                RowAction::Launch => self.start_launch(),
                RowAction::OpenFolder => open_dir = Some(row.game_dir.clone()),
                RowAction::Export => self.open_export(&row),
                RowAction::UpgradePack => self.begin_pack_upgrade(&row),
                RowAction::Duplicate => self.open_duplicate(&row),
                RowAction::Rename => {
                    self.delete_confirm = None;
                    self.renaming = Some((row.id.clone(), row.id.clone()));
                }
                RowAction::Delete => {
                    self.renaming = None;
                    self.delete_confirm = Some(row.id.clone());
                }
            }
        }
        if let Some(dir) = open_dir {
            open_folder(&dir);
        }
        if let Some((row, permanent)) = delete_target {
            self.delete_row(&row, permanent);
            self.delete_confirm = None;
        }
        if go_install {
            self.open_install();
        }
    }

    /// 「名字」这一行：平时显示名字和「改名」，点了变成输入框。
    fn name_line(&mut self, ui: &mut egui::Ui, row: &Row) {
        let editing = self.renaming.as_ref().is_some_and(|(id, _)| id == &row.id);
        let mut start = false;
        let mut save: Option<String> = None;
        let mut cancel = false;
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("名字").size(13.0).color(t::sub()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !editing {
                    let blocked = self.write_block(Some(&row.id));
                    let link = ui.add_enabled_ui(blocked.is_none(), |ui| action_link(ui, "改名"));
                    if let Some(reason) = blocked {
                        link.response.on_disabled_hover_text(reason);
                    } else if link.inner.clicked() {
                        start = true;
                    }
                    ui.label(egui::RichText::new(&row.id).size(13.0));
                    return;
                }
                if action_link(ui, "取消").clicked() {
                    cancel = true;
                }
                if action_link(ui, "保存").clicked() {
                    save = self.renaming.as_ref().map(|(_, text)| text.clone());
                }
                if let Some((_, text)) = &mut self.renaming {
                    let response = ui.add(
                        egui::TextEdit::singleline(text)
                            .desired_width(220.0)
                            .frame(field_frame()),
                    );
                    if !response.has_focus() && !response.lost_focus() {
                        response.request_focus();
                    }
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        save = Some(text.clone());
                    }
                    if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        cancel = true;
                    }
                }
            });
        });
        if start {
            self.renaming = Some((row.id.clone(), row.id.clone()));
        }
        if cancel {
            self.renaming = None;
        }
        if let Some(text) = save {
            if let Some(reason) = self.write_block(Some(&row.id)) {
                self.error = Some(reason.into());
                return;
            }
            match versions::rename(&self.root, &row.id, &text) {
                Ok(name) => {
                    self.renaming = None;
                    self.error = None;
                    if name != row.id {
                        self.notice = Some(format!("已改名为「{name}」"));
                    }
                    self.refresh();
                    self.selected = Some(name);
                    self.gallery.stale = true;
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }
    }

    pub(crate) fn version_summary(&mut self, row: &Row) -> (usize, usize, usize, usize) {
        if let Some((id, summary)) = &self.version_cache
            && id == &row.id
        {
            return *summary;
        }
        let summary = self.row_summary(row);
        self.version_cache = Some((row.id.clone(), summary));
        summary
    }

    pub(crate) fn row_summary(&self, row: &Row) -> (usize, usize, usize, usize) {
        let dir = row.game_dir.clone();
        let index = installed::load(&dir);
        let count = |kind: mods::ContentKind| {
            index
                .entries
                .iter()
                .filter(|entry| entry.kind == kind)
                .count()
        };
        (
            count(mods::ContentKind::Mod),
            count(mods::ContentKind::ResourcePack),
            count(mods::ContentKind::Shader),
            saves::worlds(&dir).map(|worlds| worlds.len()).unwrap_or(0),
        )
    }

    pub(crate) fn install_view(&mut self, ui: &mut egui::Ui) {
        if let Some(target) = self.install.repair_target.clone() {
            self.repair_view(ui, target);
            return;
        }
        let width = (ui.available_width() - 48.0).clamp(320.0, 1000.0);
        let pad = ((ui.available_width() - width) / 2.0).max(0.0);
        let gap = 20.0;
        let left_w = if width >= 1000.0 {
            588.0
        } else {
            (width - gap - 330.0).max(460.0)
        };
        let right_w = width - left_w - gap;
        let catalog = self
            .install
            .catalog
            .clone()
            .unwrap_or_else(catalog::Catalog::fallback);
        let mut mc = self.install.mc.clone();
        let mut kind = self.install.kind;
        let mut fv = self.install.fabric.clone();
        let mut nv = self.install.neoforge.clone();
        let mut gv = self.install.forge.clone();
        let mut go = false;
        let mut back = false;
        let mut choose_pack = false;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(36.0);
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        let back_label = if self.rows.is_empty() {
                            "‹ 启动台"
                        } else {
                            "‹ 版本"
                        };
                        if ghost_button(ui, back_label).clicked() {
                            back = true;
                        }
                        ui.add_space(12.0);
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new("安装游戏")
                                        .size(24.0)
                                        .family(display_family())
                                        .color(t::ink()),
                                );
                            });
                        });
                        ui.add_space(16.0);

                        ui.horizontal_top(|ui| {
                            ui.allocate_ui_with_layout(
                                egui::vec2(left_w, 1.0),
                                egui::Layout::top_down(egui::Align::LEFT),
                                |ui| {
                                    ui.set_width(left_w);
                                    let left_card = egui::Frame::new()
                                        .fill(t::surface())
                                        .stroke(egui::Stroke::new(1.0, t::hairline()))
                                        .corner_radius(motion::R_CARD)
                                        .inner_margin(egui::Margin::symmetric(20, 18))
                                        .show(ui, |ui| {
                                            ui.set_width(left_w - 40.0);
                                            ui.label(
                                                egui::RichText::new("Minecraft 版本")
                                                    .size(13.0)
                                                    .color(t::sub()),
                                            );
                                            ui.add_space(6.0);
                                            egui::ComboBox::from_id_salt("install_mc")
                                                .selected_text(mc.clone())
                                                .width(ui.available_width())
                                                .show_ui(ui, |ui| {
                                                    for v in &catalog.minecraft {
                                                        ui.selectable_value(&mut mc, v.clone(), v);
                                                    }
                                                });
                                            if mc != self.install.mc {
                                                self.install.mc = mc.clone();
                                                fv = preferred_fabric(&catalog);
                                                nv = preferred_neoforge(&catalog, &mc);
                                                gv = preferred_forge(&catalog, &mc);
                                                if !available(&catalog, kind, &mc) {
                                                    kind = preferred_kind(&catalog, &mc);
                                                }
                                            }
                                            ui.add_space(16.0);
                                            ui.label(
                                                egui::RichText::new("加载器")
                                                    .size(13.0)
                                                    .color(t::sub()),
                                            );
                                            ui.add_space(6.0);
                                            let tile_w = ((ui.available_width() - 18.0) / 4.0)
                                                .clamp(96.0, 132.0);
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 6.0;
                                                let mut active_tile_rect = None;
                                                for candidate in [
                                                    LoaderKind::Vanilla,
                                                    LoaderKind::Fabric,
                                                    LoaderKind::NeoForge,
                                                    LoaderKind::Forge,
                                                ] {
                                                    let enabled =
                                                        available(&catalog, candidate, &mc);
                                                    let subtitle = match candidate {
                                                        LoaderKind::Vanilla => "无加载器",
                                                        LoaderKind::Fabric => &fv,
                                                        LoaderKind::NeoForge => &nv,
                                                        LoaderKind::Forge => &gv,
                                                    };
                                                    let resp = loader_tile(
                                                        ui,
                                                        candidate,
                                                        subtitle,
                                                        kind == candidate,
                                                        enabled,
                                                        tile_w,
                                                    );
                                                    if kind == candidate {
                                                        active_tile_rect = Some(resp.rect);
                                                    }
                                                    if resp.clicked() && enabled {
                                                        kind = candidate;
                                                    }
                                                }
                                                if let Some(target) = active_tile_rect {
                                                    let sel = motion::spring_rect_on_key(
                                                        ui.ctx(),
                                                        egui::Id::unique(
                                                            "cairn_install_loader_ring",
                                                        ),
                                                        kind as u64,
                                                        target,
                                                    );
                                                    ui.painter().rect_stroke(
                                                        sel,
                                                        motion::R,
                                                        egui::Stroke::new(1.5, t::accent()),
                                                        egui::StrokeKind::Inside,
                                                    );
                                                    ui.painter().circle_filled(
                                                        egui::pos2(
                                                            sel.right() - 10.0,
                                                            sel.top() + 10.0,
                                                        ),
                                                        3.2,
                                                        t::accent(),
                                                    );
                                                }
                                            });
                                            if kind != LoaderKind::Vanilla {
                                                ui.add_space(10.0);
                                                let version = match kind {
                                                    LoaderKind::Fabric => &mut fv,
                                                    LoaderKind::NeoForge => &mut nv,
                                                    _ => &mut gv,
                                                };
                                                let values: Vec<String> = match kind {
                                                    LoaderKind::Fabric => catalog.fabric.clone(),
                                                    LoaderKind::NeoForge => catalog
                                                        .neoforge
                                                        .get(&mc)
                                                        .cloned()
                                                        .unwrap_or_default(),
                                                    _ => catalog
                                                        .forge
                                                        .get(&mc)
                                                        .cloned()
                                                        .unwrap_or_default(),
                                                };
                                                egui::ComboBox::from_id_salt("loader_version")
                                                    .selected_text(version.clone())
                                                    .width(200.0)
                                                    .show_ui(ui, |ui| {
                                                        for item in &values {
                                                            ui.selectable_value(
                                                                version,
                                                                item.clone(),
                                                                item,
                                                            );
                                                        }
                                                    });
                                            }
                                            ui.add_space(12.0);
                                            ui.allocate_ui_with_layout(
                                                egui::vec2(ui.available_width(), 20.0),
                                                egui::Layout::left_to_right(egui::Align::Center),
                                                |ui| {
                                                    if self.install.catalog_loading {
                                                        busy_spinner(ui);
                                                        ui.label(
                                                            egui::RichText::new("获取版本…")
                                                                .size(13.0)
                                                                .color(t::sub()),
                                                        );
                                                    } else if let Some(err) =
                                                        &self.install.catalog_error
                                                    {
                                                        ui.label(
                                                            egui::RichText::new(err)
                                                                .size(13.0)
                                                                .color(t::sub()),
                                                        );
                                                    }
                                                },
                                            );
                                            ui.add_space(12.0);
                                            ui.separator();
                                            ui.add_space(8.0);
                                            ui.label(
                                                egui::RichText::new(format!(
                                                    "预计下载 200–300 MB · Java 21 {}",
                                                    if self.env.java_ok {
                                                        "已就绪"
                                                    } else {
                                                        "缺失（启动时自动下载）"
                                                    }
                                                ))
                                                .size(13.0)
                                                .color(t::sub()),
                                            );
                                        })
                                        .response;
                                    motion::rim_top(ui.painter(), left_card.rect, motion::R_CARD);
                                },
                            );
                            ui.add_space(gap);
                            ui.allocate_ui_with_layout(
                                egui::vec2(right_w, 1.0),
                                egui::Layout::top_down(egui::Align::LEFT),
                                |ui| {
                                    ui.set_width(right_w);
                                    let right_card = egui::Frame::new()
                                        .fill(t::surface())
                                        .stroke(egui::Stroke::new(1.0, t::hairline()))
                                        .corner_radius(motion::R_CARD)
                                        .inner_margin(egui::Margin::symmetric(18, 18))
                                        .show(ui, |ui| {
                                            ui.set_width(right_w - 36.0);
                                            ui.label(
                                                egui::RichText::new("将安装")
                                                    .size(13.0)
                                                    .color(t::sub()),
                                            );
                                            ui.add_space(10.0);
                                            let version = match kind {
                                                LoaderKind::Vanilla => String::new(),
                                                LoaderKind::Fabric => fv.clone(),
                                                LoaderKind::NeoForge => nv.clone(),
                                                LoaderKind::Forge => gv.clone(),
                                            };
                                            info_line(ui, "Minecraft", &mc);
                                            ui.add_space(8.0);
                                            info_line(
                                                ui,
                                                "加载器",
                                                &match kind {
                                                    LoaderKind::Vanilla => "原版".to_string(),
                                                    _ => format!("{} {}", kind.name(), version),
                                                },
                                            );
                                            ui.add_space(8.0);
                                            info_line(ui, "下载", "约 200–300 MB");
                                            ui.add_space(14.0);
                                            ui.label(
                                                egui::RichText::new("名字")
                                                    .size(13.0)
                                                    .color(t::sub()),
                                            );
                                            ui.add_space(4.0);
                                            let auto = versions::unique_name(
                                                &self.root,
                                                &versions::default_name(&mc, kind.core()),
                                            );
                                            if !self.install.name_edited {
                                                self.install.name = auto.clone();
                                            }
                                            let response = ui.add(
                                                egui::TextEdit::singleline(&mut self.install.name)
                                                    .hint_text(auto.as_str())
                                                    .desired_width(ui.available_width())
                                                    .frame(field_frame()),
                                            );
                                            if response.changed() {
                                                self.install.name_edited = true;
                                            }
                                            let name_problem =
                                                match versions::check_name(&self.install.name) {
                                                    Err(e) => Some(e.to_string()),
                                                    Ok(name)
                                                        if versions::unique_name(
                                                            &self.root, &name,
                                                        ) != name =>
                                                    {
                                                        Some("已经有叫这个名字的版本了".into())
                                                    }
                                                    Ok(_) => None,
                                                };
                                            if let Some(problem) = &name_problem {
                                                ui.add_space(4.0);
                                                ui.label(
                                                    egui::RichText::new(problem)
                                                        .size(13.0)
                                                        .color(t::warn()),
                                                );
                                            }
                                            ui.add_space(14.0);
                                            let can_install = self.busy.is_none()
                                                && !mc.is_empty()
                                                && name_problem.is_none()
                                                && available(&catalog, kind, &mc)
                                                && (kind == LoaderKind::Vanilla
                                                    || !version.is_empty());
                                            if motion::primary_sized_glyph(
                                                ui,
                                                "安装",
                                                can_install,
                                                ui.available_width(),
                                                40.0,
                                                14.0,
                                                motion::PrimaryGlyph::Download,
                                            ) {
                                                go = true;
                                            }
                                        })
                                        .response;
                                    motion::rim_top(ui.painter(), right_card.rect, motion::R_CARD);
                                },
                            );
                        });

                        ui.add_space(16.0);
                        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
                        let import_card = egui::Frame::new()
                            .fill(if hovering {
                                t::tint(t::accent(), 0.08)
                            } else {
                                t::surface()
                            })
                            .stroke(egui::Stroke::new(
                                if hovering { 1.5 } else { 1.0 },
                                if hovering { t::accent() } else { t::hairline() },
                            ))
                            .corner_radius(motion::R_CARD)
                            .inner_margin(egui::Margin::symmetric(18, 14))
                            .show(ui, |ui| {
                                ui.set_width(width - 36.0);
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.label(
                                            egui::RichText::new("导入整合包")
                                                .size(13.0)
                                                .family(bold_family()),
                                        );
                                        ui.label(
                                            egui::RichText::new("拖入或选择 .mrpack / .zip")
                                                .size(13.0)
                                                .color(t::sub()),
                                        );
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if motion::secondary_sized(
                                                ui,
                                                "选择文件",
                                                true,
                                                88.0,
                                                30.0,
                                                13.0,
                                            )
                                            .clicked()
                                            {
                                                choose_pack = true;
                                            }
                                        },
                                    );
                                });
                            })
                            .response;
                        motion::rim_top(ui.painter(), import_card.rect, motion::R_CARD);
                        ui.add_space(24.0);
                    });
                });
            });

        self.install.kind = kind;
        self.install.fabric = fv.clone();
        self.install.neoforge = nv.clone();
        self.install.forge = gv.clone();
        let version = match kind {
            LoaderKind::Vanilla => String::new(),
            LoaderKind::Fabric => fv.clone(),
            LoaderKind::NeoForge => nv.clone(),
            LoaderKind::Forge => gv.clone(),
        };
        if go {
            self.install.mc = mc.clone();
            let name = self.install.name.clone();
            self.install.name_edited = false;
            self.start_install_worker(mc, kind, version, name);
        }
        if back {
            self.install.repair_target = None;
            self.leave_install();
        }
        if choose_pack && let Some(path) = pick_modpack() {
            self.start_modpack(path);
        }
    }

    pub(crate) fn repair_view(&mut self, ui: &mut egui::Ui, target: RepairTarget) {
        let width = ui.available_width().min(760.0);
        let pad = ((ui.available_width() - width) / 2.0).max(24.0);
        ui.add_space(28.0);
        ui.horizontal(|ui| {
            ui.add_space(pad);
            ui.vertical(|ui| {
                ui.set_width(width);
                ui.label(
                    egui::RichText::new("安装未完成")
                        .size(24.0)
                        .family(bold_family()),
                );
                ui.add_space(4.0);
                ui.label(
                    egui::RichText::new(target.label())
                        .size(13.0)
                        .color(t::sub()),
                );
                ui.add_space(16.0);
                egui::Frame::new()
                    .fill(t::surface())
                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                    .corner_radius(motion::R)
                    .inner_margin(egui::Margin::symmetric(20, 18))
                    .show(ui, |ui| {
                        if let Some(note) = &self.notice {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(note).size(13.0).color(t::ok()),
                                )
                                .wrap(),
                            );
                            ui.add_space(12.0);
                        }
                        if let Some(err) = &self.error {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(err).size(13.0).color(t::warn()),
                                )
                                .wrap(),
                            );
                            ui.add_space(12.0);
                        }
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    self.busy.is_none(),
                                    egui::Button::new(
                                        egui::RichText::new("继续安装")
                                            .size(13.0)
                                            .family(bold_family())
                                            .color(t::ink()),
                                    )
                                    .fill(t::accent())
                                    .corner_radius(motion::R)
                                    .min_size(egui::vec2(120.0, 36.0)),
                                )
                                .clicked()
                            {
                                match target.clone() {
                                    RepairTarget::Loader {
                                        mc,
                                        loader,
                                        version,
                                        name,
                                    } => self.start_install_worker(mc, loader, version, name),
                                    RepairTarget::Modpack(path) => self.start_modpack_fresh(path),
                                }
                            }
                            ui.add_space(8.0);
                            if ui
                                .add(
                                    egui::Button::new(
                                        egui::RichText::new("返回").size(13.0).color(t::sub()),
                                    )
                                    .fill(egui::Color32::TRANSPARENT)
                                    .stroke(egui::Stroke::NONE),
                                )
                                .clicked()
                            {
                                self.install.repair_target = None;
                                self.error = None;
                                self.leave_install();
                            }
                        });
                    });
            });
        });
    }
}

/// 版本详情里一格能点的数字：轻字重大数字，下面是标签，悬停微亮雾蓝与轻量右箭头。
fn stat_button(ui: &mut egui::Ui, value: usize, label: &str, divider: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(88.0, 56.0), egui::Sense::click());
    let hover = motion::hover_amount(ui, response.id.with("stat_hover"), response.hovered());
    if divider {
        ui.painter().vline(
            rect.left(),
            rect.y_range().shrink(11.0),
            egui::Stroke::new(1.0, t::hairline()),
        );
    }
    list_row_fill(ui, rect.shrink2(egui::vec2(3.0, 1.0)), false, &response);
    ui.painter().text(
        rect.left_top() + egui::vec2(12.0, 6.0),
        egui::Align2::LEFT_TOP,
        value.to_string(),
        egui::FontId::new(22.0, light_family()),
        motion::mix(t::ink(), t::accent(), hover),
    );
    ui.painter().text(
        rect.left_top() + egui::vec2(12.0, 34.0),
        egui::Align2::LEFT_TOP,
        label,
        egui::FontId::proportional(12.5),
        motion::mix(t::sub(), t::ink(), 0.45 * hover),
    );
    if hover > 0.02 {
        ui.painter().text(
            egui::pos2(rect.right() - 10.0 + hover * 2.0, rect.top() + 12.0),
            egui::Align2::RIGHT_TOP,
            "›",
            egui::FontId::proportional(13.0),
            t::tint(t::accent(), hover),
        );
    }
    response
}

pub(crate) fn loader_tile(
    ui: &mut egui::Ui,
    kind: LoaderKind,
    subtitle: &str,
    selected: bool,
    enabled: bool,
    width: f32,
) -> egui::Response {
    // 不可用的不响应点击，也不会变成手形光标。
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 68.0), sense);
    let hover = motion::hover_amount(ui, response.id.with("hover"), enabled && response.hovered());
    let fill = if selected {
        t::tint(t::accent(), 0.11)
    } else if hover > 0.0 {
        t::tint(t::wash(), hover)
    } else {
        t::bg()
    };
    let border = if selected {
        egui::Stroke::new(1.0, t::tint(t::accent(), 0.28))
    } else {
        egui::Stroke::new(1.0, motion::mix(t::hairline(), t::control(), hover))
    };
    ui.painter()
        .rect(rect, motion::R, fill, border, egui::StrokeKind::Inside);
    let glyph_color = if !enabled {
        t::dim()
    } else if selected {
        t::accent()
    } else {
        motion::mix(t::sub(), t::ink(), hover)
    };
    loader_glyph(
        ui.painter(),
        rect.left_top() + egui::vec2(19.0, 21.0),
        kind.core(),
        glyph_color,
    );
    let sub = if enabled && !subtitle.is_empty() {
        subtitle.to_string()
    } else if enabled {
        "内置".to_string()
    } else {
        "不可用".to_string()
    };
    ui.painter().text(
        rect.left_top() + egui::vec2(31.0, 14.0),
        egui::Align2::LEFT_TOP,
        kind.name(),
        egui::FontId::new(
            14.0,
            if selected {
                bold_family()
            } else {
                egui::FontFamily::Proportional
            },
        ),
        if enabled { t::ink() } else { t::dim() },
    );
    ui.painter().text(
        rect.left_top() + egui::vec2(12.0, 41.0),
        egui::Align2::LEFT_TOP,
        sub,
        egui::FontId::proportional(12.5),
        if selected { t::accent() } else { t::sub() },
    );
    response
}

/// 版本行的右键菜单。
#[derive(Clone, Copy)]
enum RowAction {
    Launch,
    OpenFolder,
    Rename,
    Export,
    UpgradePack,
    Duplicate,
    Delete,
}

/// 版本列表的一行：名字、游戏版本和加载器；第一行右侧留给「运行中」或上次游玩时间，
/// 第二行占满整行宽度避免过早截断加载器版本号。选中底板与雾蓝竖条由外层弹簧滑行槽位统一绘制。
pub(crate) fn version_row(
    ui: &mut egui::Ui,
    row: &Row,
    active: bool,
    note: Option<(String, bool)>,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), egui::Sense::click());
    if !active {
        list_row_fill(ui, rect, false, &response);
    }
    let dot_pos = egui::pos2(rect.left() + 18.0, rect.top() + 20.0);
    match &note {
        Some((_, true)) => {
            ui.painter()
                .circle_filled(dot_pos, 6.0, t::tint(t::ok(), 0.22));
            ui.painter().circle_filled(dot_pos, 3.2, t::ok());
        }
        _ => {
            ui.painter().circle_filled(
                dot_pos,
                3.2,
                if row.health.missing == 0 {
                    t::ok()
                } else {
                    t::warn()
                },
            );
        }
    }
    let text_left = rect.left() + 30.0;
    let right_edge = rect.right() - 12.0;
    let note_w = if let Some((text, running)) = &note {
        let font = egui::FontId::proportional(11.5);
        let color = if *running { t::ok() } else { t::dim() };
        let galley = ui.painter().layout_no_wrap(text.clone(), font, color);
        let w = galley.size().x;
        ui.painter()
            .galley(egui::pos2(right_edge - w, rect.top() + 12.0), galley, color);
        w + 8.0
    } else {
        0.0
    };
    let name_font = egui::FontId::new(
        14.0,
        if active {
            bold_family()
        } else {
            egui::FontFamily::Proportional
        },
    );
    let name_w = (right_edge - text_left - note_w).max(60.0);
    let name_shown = elide_middle(ui, &row.id, &name_font, name_w);
    ui.painter().text(
        egui::pos2(text_left, rect.top() + 19.0),
        egui::Align2::LEFT_CENTER,
        name_shown,
        name_font,
        t::ink(),
    );
    let kind_font = egui::FontId::proportional(12.5);
    let kind_text = row_kind(row);
    let kind_w = (right_edge - text_left).max(80.0);
    let kind_shown = elide_middle(ui, &kind_text, &kind_font, kind_w);
    ui.painter().text(
        egui::pos2(text_left, rect.top() + 39.0),
        egui::Align2::LEFT_CENTER,
        kind_shown,
        kind_font,
        t::sub(),
    );
    response.on_hover_text(format!("{}\n{}", row.id, kind_text))
}

/// 版本名下面那一行：`1.21.1 · NeoForge 21.1.209`，整合包前面加上「整合包」。
pub(crate) fn row_kind(row: &Row) -> String {
    let loader = match &row.loader_version {
        Some(version) => format!("{} {version}", row.loader.name()),
        None => row.loader.name().to_string(),
    };
    match &row.pack {
        Some(_) => format!("整合包 · {} · {loader}", row.mc),
        None => format!("{} · {loader}", row.mc),
    }
}

/// 首次启动的步骤编号：完成的一步用绿色，未完成用暖色。
pub(crate) fn onboarding_badge(ui: &mut egui::Ui, number: &str, done: bool) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(26.0, 26.0), egui::Sense::hover());
    let color = if done { t::ok() } else { t::sub() };
    ui.painter()
        .circle_stroke(rect.center(), 11.0, egui::Stroke::new(1.0, color));
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        if done { "✓" } else { number },
        egui::FontId::proportional(13.0),
        color,
    );
}

pub(crate) fn pick_modpack() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("选择整合包")
        .add_filter("整合包", &["mrpack", "zip"])
        .pick_file()
}

/// 安装新版本的表单和版本目录。
pub(crate) struct InstallForm {
    pub(crate) catalog: Option<catalog::Catalog>,
    pub(crate) catalog_loading: bool,
    pub(crate) catalog_error: Option<String>,
    pub(crate) catalog_rx: Option<mpsc::Receiver<Msg>>,
    pub(crate) mc: String,
    pub(crate) kind: LoaderKind,
    pub(crate) fabric: String,
    pub(crate) neoforge: String,
    pub(crate) forge: String,
    /// 新版本的名字（文件夹名）。没改过时跟着 MC 版本和加载器自动换。
    pub(crate) name: String,
    pub(crate) name_edited: bool,
    pub(crate) repair_target: Option<RepairTarget>,
}
