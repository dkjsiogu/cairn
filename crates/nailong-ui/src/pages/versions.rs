//! 版本：已安装列表和详情、安装新版本、修复缺失的文件、导入整合包。

use crate::prelude::*;

mod install;
pub(crate) use install::*;

impl App {
    pub(crate) fn delete_row(&mut self, row: &Row, permanent: bool) {
        if let Some(reason) = self.write_block(Some(&row.id)) {
            self.error = Some(reason.into());
            self.delete_confirm = None;
            return;
        }
        // Core 内部强制获取排他目录锁并校验世界占用与游离 JVM，避免外层重复加锁自阻塞。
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
        compact: bool,
        open_dir: &mut Option<PathBuf>,
    ) {
        let row_sessions: Vec<(launch::SessionId, String)> = self
            .sessions_for_row(&row.id)
            .into_iter()
            .map(|s| (s.id, s.player.name.clone()))
            .collect();
        let resolved_player = self.resolve_launch_account(&row.id, None);
        let resolved_busy = !row_sessions.is_empty()
            && self.is_account_running_on_row(&row.id, &resolved_player.account_key);
        let block = self.launch_block(row);
        let draw_primary = |app: &mut App, ui: &mut egui::Ui| {
            if !row_sessions.is_empty() {
                if resolved_busy {
                    let btn = motion::primary_sized_glyph(
                        ui,
                        "多开",
                        block.is_none(),
                        76.0,
                        34.0,
                        13.0,
                        motion::PrimaryGlyph::Play,
                    );
                    if btn {
                        // 优先用未在本版本运行的账户启动；没有则回退到启动台浮层选号。
                        let alt = app
                            .accounts
                            .list
                            .iter()
                            .find(|a| {
                                !app.is_account_running_on_row(
                                    &row.id,
                                    &launch::AccountKey::from_account(a),
                                )
                            })
                            .map(|a| a.id.clone());
                        if let Some(alt_id) = alt {
                            app.launch_row_with(row, Some(alt_id), None, false);
                        } else {
                            app.selected = Some(row.id.clone());
                            app.page = Page::Home;
                            app.home.multi_open = true;
                        }
                    }
                } else {
                    let response = ui.add_enabled_ui(block.is_none(), |ui| {
                        motion::primary_sized_glyph(
                            ui,
                            "多开",
                            block.is_none(),
                            76.0,
                            34.0,
                            13.0,
                            motion::PrimaryGlyph::Play,
                        )
                    });
                    if let Some(reason) = &block {
                        response.response.on_disabled_hover_text(reason);
                    } else if response.inner {
                        app.launch_row_with(row, resolved_player.account_id.clone(), None, false);
                    }
                }
            } else {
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
                    app.launch_row(row, None);
                }
            }
        };
        let draw_session_btns = |app: &mut App, ui: &mut egui::Ui| {
            let Some(first_sid) = row_sessions.first().map(|(id, _)| *id) else {
                return;
            };
            if app.play.stop_confirm == Some(first_sid) {
                if compact {
                    if danger_button(ui, "确认结束", 92.0, 34.0)
                        .on_hover_text("没存盘的进度会丢")
                        .clicked()
                    {
                        app.stop_game(first_sid);
                    }
                    ui.add_space(6.0);
                    if motion::secondary_sized(ui, "取消", true, 64.0, 34.0, 12.0).clicked() {
                        app.play.stop_confirm = None;
                    }
                } else {
                    if motion::secondary_sized(ui, "取消", true, 64.0, 34.0, 12.0).clicked() {
                        app.play.stop_confirm = None;
                    }
                    ui.add_space(6.0);
                    if danger_button(ui, "确认结束", 92.0, 34.0)
                        .on_hover_text("没存盘的进度会丢")
                        .clicked()
                    {
                        app.stop_game(first_sid);
                    }
                }
            } else if compact {
                if motion::secondary_sized(ui, "日志", true, 58.0, 34.0, 12.5)
                    .on_hover_text("查看游戏输出")
                    .clicked()
                {
                    app.open_game_log(first_sid);
                }
                ui.add_space(6.0);
                if motion::secondary_sized(ui, "结束", true, 58.0, 34.0, 12.5)
                    .on_hover_text(if row_sessions.len() > 1 {
                        "结束首个运行中实例"
                    } else {
                        "游戏卡住时用"
                    })
                    .clicked()
                {
                    app.play.stop_confirm = Some(first_sid);
                }
            } else {
                if motion::secondary_sized(ui, "结束", true, 58.0, 34.0, 12.5)
                    .on_hover_text(if row_sessions.len() > 1 {
                        "结束首个运行中实例"
                    } else {
                        "游戏卡住时用"
                    })
                    .clicked()
                {
                    app.play.stop_confirm = Some(first_sid);
                }
                ui.add_space(6.0);
                if motion::secondary_sized(ui, "日志", true, 58.0, 34.0, 12.5)
                    .on_hover_text("查看游戏输出")
                    .clicked()
                {
                    app.open_game_log(first_sid);
                }
            }
        };
        if compact {
            // 紧凑模式从左到右：主按钮最左，紧接日志/结束与次要操作。
            draw_primary(self, ui);
            if !row_sessions.is_empty() {
                ui.add_space(6.0);
                draw_session_btns(self, ui);
            }
        } else {
            draw_session_btns(self, ui);
            if !row_sessions.is_empty() {
                ui.add_space(6.0);
            }
            draw_primary(self, ui);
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
                            let row_sessions = self.sessions_for_row(&row.id);
                            let note =
                                match row_sessions.as_slice() {
                                    [] => self.play.stats.get(&row.id).filter(|s| s.last > 0).map(
                                        |s| {
                                            (
                                                format!(
                                                    "{}玩过",
                                                    human_age(s.last).replace(" ", "")
                                                ),
                                                false,
                                            )
                                        },
                                    ),
                                    [only] => Some((only.status(), true)),
                                    many => Some((format!("{} 个运行中", many.len()), true)),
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
                        if motion::primary_sized(ui, "安装新版本", true, 150.0, 38.0, 13.0) {
                            go_install = true;
                        }
                    });
                    return;
                };

                let compact = ui.available_width() < 960.0;
                ui.horizontal(|ui| {
                    let title_w = if compact {
                        ui.available_width()
                    } else {
                        (ui.available_width() - 600.0).max(240.0)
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
                            self.version_actions(ui, &row, false, &mut open_dir);
                        });
                    }
                });
                if compact {
                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        self.version_actions(ui, &row, true, &mut open_dir);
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
                    paint_input_focus_ring(ui, &response, motion::R);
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
            // Core 内部强制获取排他目录锁，避免外层重复加锁自阻塞。
            let res = versions::rename(&self.root, &row.id, &text);
            match res {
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
