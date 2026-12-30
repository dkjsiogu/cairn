//! 装新版本和补全：选版本和加载器、导入整合包、进度。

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
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let result = catalog::load(&root, &source).map_err(|e| e.to_string());
            let _ = tx.send(Msg::Catalog(result));
            ctx.request_repaint();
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
        let name = match versions::check_name(name.trim()) {
            Ok(name) => name,
            Err(e) => {
                self.error = Some(e.to_string());
                return;
            }
        };
        // 补全正在玩的版本会改它的文件：先拿排他写锁并传给 `versions::install_with_lease`，覆盖恢复点与安装全程。
        if let Some(reason) = self.write_block(Some(&name)) {
            self.error = Some(reason.into());
            return;
        }
        let target_game_dir = versions::game_dir(&self.root, &name);
        let row_lease = match launch::acquire_row_write_leases(&self.root, &name, &target_game_dir)
        {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                self.error = Some("游戏正在使用这个版本，退出游戏后再修改".into());
                return;
            }
            Err(e) => {
                self.error = Some(format!("无法锁定版本目录：{e}"));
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
        self.busy_row = Some(name.clone());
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
            let result = versions::install_with_lease(
                &root,
                &name,
                &mc,
                loader.core(),
                version.as_deref(),
                &source,
                &sink,
                &row_lease,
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
                                            paint_input_focus_ring(ui, &response, motion::R);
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
                            if motion::primary_sized(
                                ui,
                                "继续安装",
                                self.busy.is_none(),
                                120.0,
                                36.0,
                                13.0,
                            ) {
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
    let press = motion::press_amount_clicked(
        ui,
        response.id.with("press"),
        enabled && response.is_pointer_button_down_on(),
        enabled && response.clicked(),
    );
    let paint_rect = if enabled {
        rect.shrink2(egui::vec2(0.5 * press, 0.35 * press))
    } else {
        rect
    };
    let fill = if selected {
        t::tint(t::accent(), 0.11 + 0.06 * press)
    } else if hover > 0.0 || press > 0.0 {
        motion::mix(
            t::tint(t::wash(), hover),
            motion::mix(t::wash(), t::control(), 0.22),
            press,
        )
    } else {
        t::bg()
    };
    let border = if selected {
        egui::Stroke::new(1.0, t::tint(t::accent(), 0.28 + 0.18 * press))
    } else {
        egui::Stroke::new(
            1.0,
            motion::mix(t::hairline(), t::control(), hover.max(press)),
        )
    };
    ui.painter().rect(
        paint_rect,
        motion::R,
        fill,
        border,
        egui::StrokeKind::Inside,
    );
    let glyph_color = if !enabled {
        t::dim()
    } else if selected {
        t::accent()
    } else {
        motion::mix(t::sub(), t::ink(), hover)
    };
    loader_glyph(
        ui.painter(),
        paint_rect.left_top() + egui::vec2(19.0, 21.0),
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
