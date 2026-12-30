//! 启动台：当前版本、多开启动与账户浮层、运行中会话条、启动参数、摘要与截图墙。

use crate::prelude::*;

impl App {
    /// 启动台下方的截图墙：游戏真正写截图的目录（和启动时的游戏目录一致）。
    pub(crate) fn screenshot_strip(&mut self, ui: &mut egui::Ui, row: &Row, width: f32) {
        let game_dir = row.game_dir.clone();
        if self.gallery.shots.is_none() {
            self.gallery.shots = Some(shots::Shots::new(ui.ctx(), self.root.clone()));
            self.gallery.stale = true;
        }
        let Some(shots) = &mut self.gallery.shots else {
            return;
        };
        let (open_dir, open_gallery) = shots.strip(ui, &game_dir, width);
        if open_dir {
            let dir = game_dir.join("screenshots");
            let _ = std::fs::create_dir_all(&dir);
            open_folder(&dir);
        }
        if open_gallery {
            let version = shots
                .list
                .iter()
                .find(|shot| shot.game_dir == game_dir)
                .map(|shot| shot.version.clone())
                .unwrap_or_else(|| row.label.clone());
            self.open_gallery(Some(crate::pages::gallery::Filter {
                version: Some(version),
                ..Default::default()
            }));
        }
    }

    /// 首次启动：把 Java、目录和第一个版本排成三步，别一上来就甩表单。
    pub(crate) fn welcome_view(&mut self, ui: &mut egui::Ui) {
        let width = (ui.available_width() - 48.0).clamp(320.0, 720.0);
        let pad = ((ui.available_width() - width) / 2.0).max(0.0);
        let content_w = width - 48.0;
        let mut install = false;
        let mut import_pack = false;
        let mut recheck = false;
        let mut download_java = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.add_space(46.0);
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new("欢迎使用 Cairn")
                                        .size(36.0)
                                        .family(light_family())
                                        .color(t::ink()),
                                );
                            });
                        });
                        ui.add_space(18.0);
                        let welcome_card = egui::Frame::new()
                            .fill(t::surface())
                            .stroke(egui::Stroke::new(1.0, t::hairline()))
                            .corner_radius(motion::R_CARD)
                            .inner_margin(egui::Margin::symmetric(24, 20))
                            .show(ui, |ui| {
                                ui.set_width(content_w);
                                ui.label(
                                    egui::RichText::new("开始之前")
                                        .size(15.0)
                                        .family(display_family()),
                                );
                                ui.add_space(10.0);
                                ui.separator();
                                ui.add_space(12.0);

                                ui.horizontal_top(|ui| {
                                    onboarding_badge(ui, "1", self.env.java_ok);
                                    ui.add_space(10.0);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(content_w - 236.0, 1.0),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.set_width(content_w - 236.0);
                                            ui.label(
                                                egui::RichText::new("确认 Java")
                                                    .size(15.0)
                                                    .family(bold_family()),
                                            );
                                            if let Some(label) = &self.env.java_label {
                                                ui.add_space(2.0);
                                                ui.label(
                                                    egui::RichText::new(short_text(label, 46))
                                                        .size(13.0)
                                                        .color(t::ok()),
                                                )
                                                .on_hover_text(label);
                                            } else {
                                                ui.label(
                                                    egui::RichText::new(
                                                        "需要 Java 21+，启动时如缺失将自动下载",
                                                    )
                                                    .size(13.0)
                                                    .color(t::sub()),
                                                );
                                            }
                                        },
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.vertical(|ui| {
                                                if self.env.java_ok {
                                                    ui.horizontal(|ui| {
                                                        status_dot(ui, true);
                                                        ui.label(
                                                            egui::RichText::new("已就绪")
                                                                .size(13.0)
                                                                .color(t::ok()),
                                                        );
                                                    });
                                                } else {
                                                    ui.label(
                                                        egui::RichText::new("未找到合适的 Java")
                                                            .size(13.0)
                                                            .color(t::warn()),
                                                    );
                                                    ui.add_space(5.0);
                                                    if motion::secondary_sized(
                                                        ui,
                                                        "下载 Java 21",
                                                        true,
                                                        120.0,
                                                        30.0,
                                                        10.5,
                                                    )
                                                    .on_hover_text(
                                                        "下载 Mojang 官方 Java 运行时到数据目录",
                                                    )
                                                    .clicked()
                                                    {
                                                        download_java = true;
                                                    }
                                                    if action_link(ui, "重新检测").clicked() {
                                                        recheck = true;
                                                    }
                                                }
                                            });
                                        },
                                    );
                                });
                                ui.add_space(12.0);
                                ui.separator();
                                ui.add_space(12.0);

                                ui.horizontal_top(|ui| {
                                    onboarding_badge(ui, "2", true);
                                    ui.add_space(10.0);
                                    ui.allocate_ui_with_layout(
                                        egui::vec2(content_w - 236.0, 1.0),
                                        egui::Layout::top_down(egui::Align::LEFT),
                                        |ui| {
                                            ui.set_width(content_w - 236.0);
                                            ui.label(
                                                egui::RichText::new("游戏目录")
                                                    .size(15.0)
                                                    .family(bold_family()),
                                            );
                                            ui.label(
                                                egui::RichText::new("版本、Mod 和存档存放位置")
                                                    .size(13.0)
                                                    .color(t::sub()),
                                            );
                                        },
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.vertical(|ui| {
                                                let path = self.root.dir().display().to_string();
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(short_text(&path, 34))
                                                            .size(13.0)
                                                            .color(t::sub()),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(&path);
                                                if action_link(ui, "打开目录").clicked() {
                                                    open_folder(self.root.dir());
                                                }
                                            });
                                        },
                                    );
                                });
                                ui.add_space(12.0);
                                ui.separator();
                                ui.add_space(12.0);

                                ui.horizontal_top(|ui| {
                                    onboarding_badge(ui, "3", false);
                                    ui.add_space(10.0);
                                    ui.vertical(|ui| {
                                        ui.label(
                                            egui::RichText::new("安装游戏")
                                                .size(15.0)
                                                .family(bold_family()),
                                        );
                                        ui.label(
                                            egui::RichText::new("选择版本，或直接导入整合包")
                                                .size(13.0)
                                                .color(t::sub()),
                                        );
                                    });
                                });
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    if motion::primary_sized_glyph(
                                        ui,
                                        "安装第一个版本",
                                        true,
                                        198.0,
                                        40.0,
                                        13.0,
                                        motion::PrimaryGlyph::Download,
                                    ) {
                                        install = true;
                                    }
                                    if motion::secondary_sized(
                                        ui,
                                        "导入整合包",
                                        true,
                                        112.0,
                                        38.0,
                                        11.0,
                                    )
                                    .clicked()
                                    {
                                        import_pack = true;
                                    }
                                });
                            })
                            .response;
                        motion::rim_top(ui.painter(), welcome_card.rect, motion::R_CARD);
                        ui.add_space(24.0);
                    });
                });
            });
        if recheck {
            self.refresh_java();
        }
        if download_java {
            self.start_java_download(21, None, None);
        }
        if install {
            self.open_install();
        }
        if import_pack && let Some(path) = pick_modpack() {
            self.start_modpack(path);
        }
    }

    pub(crate) fn main_view(&mut self, ui: &mut egui::Ui) {
        let rows: Vec<Row> = self.rows.clone();
        let Some(row) = self.selected_row().or_else(|| rows.first().cloned()) else {
            self.welcome_view(ui);
            return;
        };
        let game_dir = row.game_dir.clone();
        let mut cache = self.home_cache_for(&row, &game_dir);
        if self.verify_home_content(ui.ctx(), &row) {
            cache = self.home_cache_for(&row, &game_dir);
        }
        let ring_data = self.ring_data(&row, &cache);
        let row_sessions: Vec<(launch::SessionId, SessionPlayer, String)> = self
            .sessions_for_row(&row.id)
            .into_iter()
            .map(|s| (s.id, s.player.clone(), s.status_with_target()))
            .collect();
        let running = !row_sessions.is_empty();
        let resolved_player = self.resolve_launch_account(&row.id, None);
        let resolved_busy =
            running && self.is_account_running_on_row(&row.id, &resolved_player.account_key);
        let first_session = row_sessions.first().map(|(id, _, s)| (*id, s.clone()));
        let stat = self.play.stats.get(&row.id).cloned().unwrap_or_default();
        let (title, named) = home_title(&row);
        let quick_ok = self.quick_play_ok(&row);
        let quick_world = cache
            .latest_world
            .as_ref()
            .filter(|_| quick_ok)
            .map(|world| world.name.clone());
        let quick_world_busy = quick_world
            .as_deref()
            .and_then(|world| self.world_running_by(&game_dir, world));
        let quick_server = if cache.latest_world.is_none() {
            cache.servers.first().cloned()
        } else {
            None
        };
        let compact_h = ui.ctx().content_rect().height() < 680.0;
        let hero_h: f32 = if compact_h { 230.0 } else { 290.0 };
        let width = (ui.available_width() - 72.0).clamp(320.0, 1000.0);
        let pad = ((ui.available_width() - width) / 2.0).max(0.0);

        let mut chosen: Option<String> = None;
        let mut primary_action: Option<HomePrimaryAction> = None;
        let mut multi_anchor: Option<egui::Rect> = None;
        let mut clicked_layer = None;
        let mut open_saves = false;
        let mut open_content = false;
        let mut open_manage = false;
        let mut stop_session: Option<launch::SessionId> = None;
        let mut log_session: Option<launch::SessionId> = None;
        let mut enter_world = false;
        let mut connect_server: Option<String> = None;

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let spare = ui.available_height() - hero_h - 150.0;
                ui.add_space((spare * 0.4).max(if compact_h { 16.0 } else { 34.0 }));
                ui.horizontal(|ui| {
                    ui.add_space(pad);
                    ui.vertical(|ui| {
                        ui.set_width(width);
                        let (hero, _) =
                            ui.allocate_exact_size(egui::vec2(width, hero_h), egui::Sense::hover());
                        let ring_w = hero_h * 300.0 / 260.0;
                        let ring_rect = egui::Rect::from_min_size(
                            egui::pos2(hero.right() - ring_w, hero.top()),
                            egui::vec2(ring_w, hero_h),
                        );
                        clicked_layer = rings::show(ui, ring_rect, &ring_data);

                        let left = egui::Rect::from_min_max(
                            hero.left_top(),
                            egui::pos2(ring_rect.left() - 12.0, hero.bottom()),
                        );
                        let mut child = ui.new_child(
                            egui::UiBuilder::new()
                                .max_rect(left)
                                .layout(egui::Layout::top_down(egui::Align::LEFT)),
                        );
                        child.add_space((hero_h - 206.0).max(0.0) / 2.0);
                        let status = if row_sessions.len() > 1 {
                            format!("{} 个实例运行中", row_sessions.len())
                        } else if let Some((_, s)) = &first_session {
                            s.clone()
                        } else if ring_data.state == rings::State::Missing {
                            format!("缺 {} 个文件", row.health.missing)
                        } else if stat.seconds >= 60 {
                            format!("玩了 {}", nailong_core::played::human(stat.seconds))
                        } else {
                            "安装完整".to_string()
                        };
                        let loader = match &row.loader_version {
                            Some(version) => format!("{} {version}", row.loader.name()),
                            None => row.loader.name().to_string(),
                        };
                        let kind = if named {
                            format!("{} · {loader}", row.mc)
                        } else {
                            loader
                        };
                        child.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let dot_color = if row.health.missing > 0 {
                                t::warn()
                            } else if running {
                                t::ok()
                            } else {
                                t::accent()
                            };
                            let (dot, _) =
                                ui.allocate_exact_size(egui::vec2(8.0, 14.0), egui::Sense::hover());
                            ui.painter().circle_filled(dot.center(), 3.2, dot_color);
                            ui.label(
                                egui::RichText::new(format!("{kind} · {status}"))
                                    .size(13.0)
                                    .color(if row.health.missing > 0 {
                                        t::warn()
                                    } else if running {
                                        t::ok()
                                    } else {
                                        t::sub()
                                    }),
                            );
                        });
                        let (size, wrap) = fit_title(&child, &title, left.width());
                        let label = egui::Label::new(
                            egui::RichText::new(&title)
                                .size(size)
                                .family(light_family())
                                .color(t::ink()),
                        );
                        child
                            .add(if wrap { label.wrap() } else { label.extend() })
                            .on_hover_text(format!("{}\n{}", row.id, row_kind(&row)));
                        child.add_space(14.0);
                        child.horizontal(|ui| {
                            if !running {
                                // 状态 0：当前版本无运行实例
                                let (label, glyph) = match ring_data.state {
                                    rings::State::Missing => {
                                        ("补全文件", motion::PrimaryGlyph::Download)
                                    }
                                    _ => ("开始游戏", motion::PrimaryGlyph::Play),
                                };
                                if motion::primary_sized_glyph(
                                    ui, label, true, 150.0, 40.0, 14.0, glyph,
                                ) {
                                    primary_action = Some(if row.health.missing > 0 {
                                        HomePrimaryAction::Repair
                                    } else {
                                        HomePrimaryAction::LaunchDefault
                                    });
                                }
                            } else if !resolved_busy {
                                // 状态 1：运行中，且解析账户未在当前版本运行 → 1 步直开
                                let btn_w = (left.width() - 112.0).clamp(136.0, 204.0);
                                let name_budget = (btn_w - 86.0).max(40.0);
                                let shown_name = elide_middle(
                                    ui,
                                    &resolved_player.name,
                                    &egui::FontId::new(14.0, bold_family()),
                                    name_budget,
                                );
                                let btn_label = format!("以 {shown_name} 启动");
                                if motion::primary_sized_glyph(
                                    ui,
                                    &btn_label,
                                    true,
                                    btn_w,
                                    40.0,
                                    14.0,
                                    motion::PrimaryGlyph::Play,
                                ) {
                                    primary_action = Some(HomePrimaryAction::LaunchResolved(
                                        resolved_player.account_id.clone(),
                                    ));
                                }
                            } else {
                                // 状态 2：运行中，且当前解析账户已在该版本运行 → 锚点多开浮层
                                let btn_w = (left.width() - 112.0).clamp(136.0, 204.0);
                                let btn_label = if btn_w < 176.0 {
                                    "多开 / 换号 ▾"
                                } else {
                                    "多开 / 换号启动 ▾"
                                };
                                let before = ui.cursor().min;
                                let clicked = motion::primary_sized_glyph(
                                    ui,
                                    btn_label,
                                    true,
                                    btn_w,
                                    40.0,
                                    14.0,
                                    motion::PrimaryGlyph::Play,
                                );
                                multi_anchor = Some(egui::Rect::from_min_size(
                                    before,
                                    egui::vec2(btn_w, 40.0),
                                ));
                                if clicked {
                                    self.home.multi_open = !self.home.multi_open;
                                    self.home.switch_open = false;
                                    if !self.home.multi_open {
                                        self.home.temp_offline_open = false;
                                    }
                                }
                            }
                            if rows.len() > 1
                                && let Some(id) = self.version_switcher(ui, &rows, &row)
                            {
                                chosen = Some(id);
                            }
                        });
                        child.add_space(12.0);
                        self.launch_pills(&mut child, &row);
                        let overflow = child.min_rect().bottom() - hero.bottom();
                        if overflow > 0.0 {
                            ui.add_space(overflow + 8.0);
                        }

                        // 运行中会话条：在 ScrollArea 文档流内，不挤占 hero_h。
                        if !row_sessions.is_empty() {
                            ui.add_space(if compact_h { 6.0 } else { 10.0 });
                            let (want_log, want_stop) =
                                self.home_sessions_strip(ui, width, &row_sessions);
                            if want_log.is_some() {
                                log_session = want_log;
                            }
                            if want_stop.is_some() {
                                stop_session = want_stop;
                            }
                        }

                        ui.add_space(if compact_h { 8.0 } else { 14.0 });

                        // 三栏摘要卡片：首卡支持本地世界或常用服务器直连，且窄窗下双行同步截断防撞车。
                        let card_gap = 12.0;
                        let cell_w = (width - card_gap * 2.0) / 3.0;
                        let (cells, _) =
                            ui.allocate_exact_size(egui::vec2(width, 86.0), egui::Sense::hover());
                        let (first_kicker, first_main, first_sub) = match (
                            &cache.latest_world,
                            &quick_server,
                        ) {
                            (Some(world), _) => (
                                "最近世界",
                                world.name.clone(),
                                if let Some(who) = &quick_world_busy {
                                    format!("{who} 正在游玩")
                                } else {
                                    human_age(world.modified)
                                },
                            ),
                            (None, Some(server)) => (
                                "常用服务器",
                                server.name.clone(),
                                server.address.clone(),
                            ),
                            (None, None) => (
                                "最近世界",
                                "还没有世界".to_string(),
                                "进游戏后显示".to_string(),
                            ),
                        };
                        let (content_main, content_sub) = if ring_data.update_names.is_empty() {
                            (
                                format!("{} 个 Mod", cache.mods),
                                format!("{} 个资源包", cache.packs),
                            )
                        } else {
                            (
                                format!("{} 个可更新", ring_data.update_names.len()),
                                format!("共 {} 个 Mod", cache.mods),
                            )
                        };
                        let (backup_main, backup_sub) = match &ring_data.latest_snapshot {
                            Some(age) => {
                                (format!("{} 个快照", cache.snapshots), format!("最近 {age}"))
                            }
                            None => ("还没有快照".to_string(), "打开存档页创建".to_string()),
                        };
                        let content_highlight = !ring_data.update_names.is_empty();
                        for (index, (glyph, kicker, main, sub, accent_val)) in [
                            (MiniGlyph::World, first_kicker, first_main, first_sub, false),
                            (
                                MiniGlyph::Blocks,
                                "内容",
                                content_main,
                                content_sub,
                                content_highlight,
                            ),
                            (MiniGlyph::Shield, "备份", backup_main, backup_sub, false),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let rect = egui::Rect::from_min_size(
                                cells.left_top()
                                    + egui::vec2((cell_w + card_gap) * index as f32, 0.0),
                                egui::vec2(cell_w, cells.height()),
                            );
                            let has_btn = index == 0
                                && (cell_w - 106.0) >= 72.0
                                && (quick_world.is_some() || quick_server.is_some());
                            let cell = summary_cell(
                                ui,
                                rect,
                                glyph,
                                kicker,
                                &main,
                                &sub,
                                accent_val,
                                !has_btn,
                            );
                            let mut on_button = false;
                            if has_btn {
                                let button = egui::Rect::from_center_size(
                                    egui::pos2(rect.right() - 48.0, rect.center().y + 6.0),
                                    egui::vec2(68.0, 28.0),
                                );
                                let mut child =
                                    ui.new_child(egui::UiBuilder::new().max_rect(button));
                                if let Some(world) = &quick_world {
                                    let disabled_tip = quick_world_busy.as_ref().map(|who| {
                                        format!(
                                            "「{who}」正在游玩「{world}」，如需联机请先启动到主菜单再进局域网"
                                        )
                                    });
                                    let resp = if let Some(tip) = disabled_tip {
                                        child
                                            .add_enabled_ui(false, |ui| small_accent_play(ui, "进入"))
                                            .response
                                            .on_disabled_hover_text(tip)
                                    } else {
                                        let r = small_accent_play(&mut child, "进入")
                                            .on_hover_text(format!("开始游戏，直接进「{world}」"));
                                        if r.clicked() {
                                            enter_world = true;
                                        }
                                        r
                                    };
                                    on_button = resp.hovered();
                                } else if let Some(server) = &quick_server {
                                    let r = small_accent_play(&mut child, "直连")
                                        .on_hover_text(format!(
                                            "开始游戏并直连服务器 {}",
                                            server.address
                                        ));
                                    on_button = r.hovered();
                                    if r.clicked() {
                                        connect_server = Some(server.address.clone());
                                    }
                                }
                            }
                            if cell.clicked() && !on_button {
                                match index {
                                    1 => open_content = true,
                                    _ => open_saves = true,
                                }
                            }
                        }

                        self.screenshot_strip(ui, &row, width);
                        ui.add_space(16.0);
                    });
                });
            });

        // 锚点多开浮层
        if self.home.multi_open {
            if let Some(anchor) = multi_anchor {
                self.multi_launch_popover(ui.ctx(), anchor, &row, &resolved_player);
            } else {
                self.home.multi_open = false;
                self.home.temp_offline_open = false;
            }
        }

        if let Some(id) = chosen {
            self.selected = Some(id);
            self.play.stop_confirm = None;
            self.home.multi_open = false;
            self.home.temp_offline_open = false;
        }
        if let Some(id) = log_session {
            self.open_game_log(id);
        }
        if let Some(id) = stop_session {
            self.stop_game(id);
        }
        if enter_world && let Some(world) = quick_world {
            self.launch_row(&row, Some(launch::QuickPlay::World(world)));
        }
        if let Some(addr) = connect_server {
            self.launch_row(&row, Some(launch::QuickPlay::Server(addr)));
        }
        match clicked_layer {
            Some(rings::Layer::Core) => {
                if running {
                    if let Some((id, _)) = first_session {
                        self.open_game_log(id);
                    }
                } else if row.health.missing > 0 {
                    primary_action = Some(HomePrimaryAction::Repair);
                } else {
                    primary_action = Some(HomePrimaryAction::LaunchDefault);
                }
            }
            Some(rings::Layer::Files) => open_manage = true,
            Some(rings::Layer::Mods) => open_content = true,
            Some(rings::Layer::Saves) => open_saves = true,
            None => {}
        }
        match primary_action {
            Some(HomePrimaryAction::Repair) => self.start_repair(row.clone()),
            Some(HomePrimaryAction::LaunchDefault) => self.start_launch(),
            Some(HomePrimaryAction::LaunchResolved(acc_id)) => {
                self.launch_row_with(&row, acc_id, None, false);
            }
            None => {}
        }
        if open_manage {
            self.nav_go(Nav::Versions);
        }
        if open_saves {
            self.open_saves(row.clone());
        }
        if open_content {
            self.open_content(true);
        }
    }

    fn home_sessions_strip(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        sessions: &[(launch::SessionId, SessionPlayer, String)],
    ) -> (Option<launch::SessionId>, Option<launch::SessionId>) {
        let mut open_log = None;
        let mut do_stop = None;
        let faces: Vec<Option<(egui::TextureHandle, f64)>> = sessions
            .iter()
            .map(|(_, p, _)| self.face(ui.ctx(), p.skin.as_deref()))
            .collect();
        let frame_resp = egui::Frame::new()
            .fill(t::surface())
            .stroke(egui::Stroke::new(1.0, t::hairline()))
            .corner_radius(motion::R_CARD)
            .inner_margin(egui::Margin::symmetric(12, 4))
            .show(ui, |ui| {
                ui.set_width((width - 24.0).max(200.0));
                ui.spacing_mut().item_spacing.y = 0.0;
                for (idx, ((sid, player, status), face)) in sessions.iter().zip(&faces).enumerate()
                {
                    let (rect, _) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), 42.0),
                        egui::Sense::hover(),
                    );
                    if idx + 1 < sessions.len() {
                        ui.painter().line_segment(
                            [
                                egui::pos2(rect.left() + 4.0, rect.bottom()),
                                egui::pos2(rect.right() - 4.0, rect.bottom()),
                            ],
                            egui::Stroke::new(1.0, t::hairline()),
                        );
                    }
                    let confirming = self.play.stop_confirm == Some(*sid);
                    let right_reserve = if confirming { 142.0 } else { 112.0 };
                    ui.painter().circle_filled(
                        egui::pos2(rect.left() + 8.0, rect.center().y),
                        3.5,
                        t::ok(),
                    );
                    let avatar = egui::Rect::from_center_size(
                        egui::pos2(rect.left() + 28.0, rect.center().y),
                        egui::vec2(20.0, 20.0),
                    );
                    draw_avatar_faded(
                        ui.ctx(),
                        ui.painter(),
                        avatar,
                        &player.name,
                        face.as_ref().map(|(tex, _)| tex),
                        face.as_ref().map(|(_, at)| *at),
                    );
                    let text_left = rect.left() + 46.0;
                    let text_w = (rect.width() - 46.0 - right_reserve - 8.0).max(60.0);
                    let label = format!("{} · {status}", player.name);
                    let font = egui::FontId::proportional(13.0);
                    ui.painter().text(
                        egui::pos2(text_left, rect.center().y),
                        egui::Align2::LEFT_CENTER,
                        elide_middle(ui, &label, &font, text_w),
                        font,
                        t::ink(),
                    );
                    let btn_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.right() - right_reserve, rect.top()),
                        rect.right_bottom(),
                    );
                    let mut right = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt(("hs_row", sid.0))
                            .max_rect(btn_rect)
                            .layout(egui::Layout::right_to_left(egui::Align::Center)),
                    );
                    right.spacing_mut().item_spacing.x = 6.0;
                    if confirming {
                        if tiny_button(&mut right, "取消").clicked() {
                            self.play.stop_confirm = None;
                        }
                        if danger_tiny(&mut right, "确认结束").clicked() {
                            do_stop = Some(*sid);
                        }
                    } else {
                        if tiny_button(&mut right, "结束").clicked() {
                            self.play.stop_confirm = Some(*sid);
                        }
                        if tiny_button(&mut right, "日志").clicked() {
                            open_log = Some(*sid);
                        }
                    }
                }
            })
            .response;
        motion::rim_top(ui.painter(), frame_resp.rect, motion::R_CARD);
        (open_log, do_stop)
    }

    fn multi_launch_popover(
        &mut self,
        ctx: &egui::Context,
        anchor: egui::Rect,
        row: &Row,
        current_player: &SessionPlayer,
    ) {
        let pop_w = 276.0;
        let other_accounts: Vec<nailong_core::accounts::Account> = self
            .accounts
            .list
            .iter()
            .filter(|a| {
                !self.is_account_running_on_row(&row.id, &launch::AccountKey::from_account(a))
            })
            .cloned()
            .collect();
        let faces: Vec<Option<(egui::TextureHandle, f64)>> = other_accounts
            .iter()
            .map(|a| self.face(ctx, a.skin.as_deref()))
            .collect();
        let screen = ctx.content_rect();
        let (pivot, pos, max_h) = place_anchored_popover(screen, anchor, pop_w, 340.0);
        let pop_id = egui::Id::unique("home_multi_launch_popover");
        let enter = transition::modal_enter(ctx, pop_id);
        let mut launch_acc: Option<String> = None;
        let mut launch_temp: Option<String> = None;
        let mut force_dup = false;

        let area = egui::Area::new(pop_id)
            .fade_in(false)
            .order(egui::Order::Foreground)
            .pivot(pivot)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(t::surface())
                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                    .corner_radius(motion::R_MODAL)
                    .shadow(t::modal_shadow())
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(pop_w - 16.0);
                        ui.spacing_mut().item_spacing.y = 2.0;
                        egui::ScrollArea::vertical()
                            .id_salt("multi_pop_scroll")
                            .max_height((max_h - 16.0).max(0.0))
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                if !other_accounts.is_empty() {
                                    ui.horizontal(|ui| {
                                        ui.add_space(6.0);
                                        ui.label(
                                            egui::RichText::new("用其他账户启动")
                                                .size(12.0)
                                                .color(t::dim()),
                                        );
                                    });
                                    ui.add_space(2.0);
                                    for (acc, face) in other_accounts.iter().zip(&faces) {
                                        let (rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(ui.available_width(), 38.0),
                                            egui::Sense::click(),
                                        );
                                        list_row_fill(ui, rect, false, &resp);
                                        let icon = egui::Rect::from_center_size(
                                            egui::pos2(rect.left() + 19.0, rect.center().y),
                                            egui::vec2(22.0, 22.0),
                                        );
                                        draw_avatar_faded(
                                            ctx,
                                            ui.painter(),
                                            icon,
                                            &acc.name,
                                            face.as_ref().map(|(t, _)| t),
                                            face.as_ref().map(|(_, at)| *at),
                                        );
                                        let name_font = egui::FontId::proportional(13.5);
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 38.0, rect.center().y - 7.0),
                                            egui::Align2::LEFT_CENTER,
                                            elide_middle(
                                                ui,
                                                &acc.name,
                                                &name_font,
                                                rect.width() - 48.0,
                                            ),
                                            name_font,
                                            t::ink(),
                                        );
                                        ui.painter().text(
                                            egui::pos2(rect.left() + 38.0, rect.center().y + 9.0),
                                            egui::Align2::LEFT_CENTER,
                                            acc.kind_short(),
                                            egui::FontId::proportional(11.5),
                                            t::dim(),
                                        );
                                        if resp.clicked() {
                                            launch_acc = Some(acc.id.clone());
                                        }
                                    }
                                    ui.add_space(4.0);
                                }

                                // 内联临时离线号
                                if !self.home.temp_offline_open {
                                    let (rect, resp) = ui.allocate_exact_size(
                                        egui::vec2(ui.available_width(), 34.0),
                                        egui::Sense::click(),
                                    );
                                    list_row_fill(ui, rect, false, &resp);
                                    ui.painter().text(
                                        egui::pos2(rect.left() + 10.0, rect.center().y),
                                        egui::Align2::LEFT_CENTER,
                                        "＋ 用临时离线号启动…",
                                        egui::FontId::proportional(13.0),
                                        t::accent(),
                                    );
                                    if resp.clicked() {
                                        self.home.temp_offline_open = true;
                                        self.home.temp_offline_fresh = true;
                                        self.home.temp_offline_name =
                                            suggest_offline_name(&current_player.name);
                                    }
                                } else {
                                    ui.add_space(2.0);
                                    ui.horizontal(|ui| {
                                        ui.add_space(4.0);
                                        let field = text_field(
                                            ui,
                                            &mut self.home.temp_offline_name,
                                            "离线玩家名",
                                            (pop_w - 92.0).max(120.0),
                                        );
                                        if self.home.temp_offline_fresh {
                                            field.request_focus();
                                            self.home.temp_offline_fresh = false;
                                        }
                                        let enter_key = field.lost_focus()
                                            && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                        let go_clicked = small_accent(ui, "启动").clicked();
                                        if (enter_key || go_clicked)
                                            && !self.home.temp_offline_name.trim().is_empty()
                                        {
                                            launch_temp = Some(
                                                self.home.temp_offline_name.trim().to_string(),
                                            );
                                        }
                                    });
                                    ui.add_space(2.0);
                                }

                                ui.add_space(4.0);
                                ui.separator();
                                ui.add_space(2.0);
                                let (rect, resp) = ui.allocate_exact_size(
                                    egui::vec2(ui.available_width(), 40.0),
                                    egui::Sense::click(),
                                );
                                list_row_fill(ui, rect, false, &resp);
                                let font = egui::FontId::proportional(12.5);
                                let label = format!("仍以「{}」再开一个", current_player.name);
                                ui.painter().text(
                                    egui::pos2(rect.left() + 10.0, rect.center().y - 7.0),
                                    egui::Align2::LEFT_CENTER,
                                    elide_middle(ui, &label, &font, rect.width() - 20.0),
                                    font,
                                    t::sub(),
                                );
                                ui.painter().text(
                                    egui::pos2(rect.left() + 10.0, rect.center().y + 9.0),
                                    egui::Align2::LEFT_CENTER,
                                    "可分别进不同单人世界",
                                    egui::FontId::proportional(11.0),
                                    t::dim(),
                                );
                                if resp
                                    .on_hover_text(
                                        "同 ID 不能同时进同一服务器或局域网，可分别进不同单人世界",
                                    )
                                    .clicked()
                                {
                                    force_dup = true;
                                }
                            });
                    })
                    .response;
                motion::rim_top(ui.painter(), frame.rect, motion::R_MODAL);
            });
        transition::finish_modal(ctx, pop_id, area.response.layer_id, enter, 0.0, false);

        let pointer_in_anchor = ctx
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|p| anchor.contains(p));
        if (area.response.clicked_elsewhere() && !pointer_in_anchor) || escape_pressed(ctx) {
            self.home.multi_open = false;
            self.home.temp_offline_open = false;
        }
        if let Some(acc_id) = launch_acc {
            self.home.multi_open = false;
            self.home.temp_offline_open = false;
            self.launch_row_with(row, Some(acc_id), None, false);
        } else if let Some(name) = launch_temp {
            self.home.multi_open = false;
            self.home.temp_offline_open = false;
            match self.ensure_offline_account_preserving_current(&name) {
                Ok(id) => self.launch_row_with(row, Some(id), None, false),
                Err(e) => self.error = Some(e),
            }
        } else if force_dup {
            self.home.multi_open = false;
            self.home.temp_offline_open = false;
            self.launch_row_with(row, current_player.account_id.clone(), None, true);
        }
    }

    /// 这个版本能不能启动后直接进世界/服务器。要读版本文件，结果按版本记着，列表刷新时清掉。
    pub(crate) fn quick_play_ok(&mut self, row: &Row) -> bool {
        if let Some(known) = self.home.quick_play.get(&row.id) {
            return *known;
        }
        let ok = launch::can_quick_play_world(&self.root, &row.profile);
        self.home.quick_play.insert(row.id.clone(), ok);
        ok
    }

    /// 启动台的「切换版本」：平滑锚点浮层 + 自动聚焦搜索 + 运行实例计数徽章。
    pub(crate) fn version_switcher(
        &mut self,
        ui: &mut egui::Ui,
        rows: &[Row],
        current: &Row,
    ) -> Option<String> {
        let mut chosen = None;
        let btn_resp = motion::secondary_sized(ui, "切换版本 ▾", true, 104.0, 40.0, 14.0);
        let anchor = btn_resp.rect;
        if btn_resp.clicked() {
            self.home.switch_open = !self.home.switch_open;
            self.home.switch_fresh = self.home.switch_open;
            self.home.multi_open = false;
            self.home.temp_offline_open = false;
            if !self.home.switch_open {
                self.home.switch_query.clear();
            }
        }
        if !self.home.switch_open {
            return None;
        }

        let mut counts: HashMap<&str, usize> = HashMap::new();
        for s in &self.play.sessions {
            *counts.entry(s.row_id.as_str()).or_insert(0) += 1;
        }
        let ctx = ui.ctx().clone();
        let screen = ctx.content_rect();
        let pop_w = 296.0;
        let (pivot, pos, max_h) = place_anchored_popover(screen, anchor, pop_w, 340.0);
        let pop_id = egui::Id::unique("home_version_switch_popover");
        let enter = transition::modal_enter(&ctx, pop_id);
        let query = self.home.switch_query.trim().to_lowercase();

        let area = egui::Area::new(pop_id)
            .fade_in(false)
            .order(egui::Order::Foreground)
            .pivot(pivot)
            .fixed_pos(pos)
            .show(&ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(t::surface())
                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                    .corner_radius(motion::R_MODAL)
                    .shadow(t::modal_shadow())
                    .inner_margin(egui::Margin::same(8))
                    .show(ui, |ui| {
                        ui.set_width(pop_w - 16.0);
                        let field =
                            search_field(ui, &mut self.home.switch_query, "搜索版本", pop_w - 16.0);
                        if self.home.switch_fresh {
                            field.request_focus();
                            self.home.switch_fresh = false;
                        }
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("home_switch_list")
                            .max_height((max_h - 56.0).max(0.0))
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                let mut shown = 0;
                                for item in rows {
                                    let kind = row_kind(item);
                                    if !query.is_empty()
                                        && !item.id.to_lowercase().contains(&query)
                                        && !kind.to_lowercase().contains(&query)
                                    {
                                        continue;
                                    }
                                    shown += 1;
                                    let running_count =
                                        counts.get(item.id.as_str()).copied().unwrap_or(0);
                                    if switch_row(
                                        ui,
                                        &item.id,
                                        &kind,
                                        item.id == current.id,
                                        running_count,
                                    )
                                    .clicked()
                                    {
                                        chosen = Some(item.id.clone());
                                    }
                                }
                                if shown == 0 {
                                    ui.add_space(8.0);
                                    ui.label(
                                        egui::RichText::new("没有符合的版本")
                                            .size(13.0)
                                            .color(t::dim()),
                                    );
                                    ui.add_space(8.0);
                                }
                            });
                    })
                    .response;
                motion::rim_top(ui.painter(), frame.rect, motion::R_MODAL);
            });
        transition::finish_modal(&ctx, pop_id, area.response.layer_id, enter, 0.0, false);

        let pointer_in_anchor = ctx
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|p| anchor.contains(p));
        if chosen.is_some()
            || (area.response.clicked_elsewhere() && !pointer_in_anchor)
            || escape_pressed(&ctx)
        {
            self.home.switch_open = false;
            self.home.switch_query.clear();
        }
        chosen.filter(|id| id != &current.id)
    }

    pub(crate) fn home_cache_for(&mut self, row: &Row, game_dir: &std::path::Path) -> HomeCache {
        if let Some(cache) = self.home.cache.as_ref()
            && cache.row_id == row.id
        {
            return cache.clone();
        }
        let dir = row.game_dir.clone();
        let index = installed::load(&dir);
        let count = |kind: mods::ContentKind| {
            index
                .entries
                .iter()
                .filter(|entry| entry.kind == kind)
                .count()
        };
        let mut worlds = saves::worlds(game_dir).unwrap_or_default();
        worlds.sort_by_key(|world| world.modified);
        let mut snapshot_count = 0;
        let mut latest_snapshot: Option<u64> = None;
        for world in &worlds {
            let (count, latest) = snapshots::summary(game_dir, &world.name).unwrap_or((0, None));
            snapshot_count += count;
            latest_snapshot = latest_snapshot.max(latest);
        }
        let latest_world = worlds.pop();
        let servers = nailong_core::shots::saved_servers(game_dir);
        let mod_entries = index
            .entries
            .iter()
            .filter(|entry| entry.kind == mods::ContentKind::Mod)
            .map(|entry| (entry.file.clone(), entry.name.clone(), entry.enabled))
            .collect();
        let cache = HomeCache {
            row_id: row.id.clone(),
            mods: count(mods::ContentKind::Mod),
            packs: count(mods::ContentKind::ResourcePack),
            latest_world,
            servers,
            mod_entries,
            snapshots: snapshot_count,
            latest_snapshot,
        };
        self.home.cache = Some(cache.clone());
        cache
    }

    /// 启动台先用索引里的数字，后台核对一遍内容目录，结果回来就更新。
    pub(crate) fn verify_home_content(&mut self, ctx: &egui::Context, row: &Row) -> bool {
        if let Some((id, rx)) = &self.home.scan {
            match rx.try_recv() {
                Ok(entries) => {
                    let id = id.clone();
                    self.home.scan = None;
                    if let Some(cache) = &mut self.home.cache
                        && cache.row_id == id
                    {
                        let count = |kind: mods::ContentKind| {
                            entries.iter().filter(|entry| entry.kind == kind).count()
                        };
                        cache.mods = count(mods::ContentKind::Mod);
                        cache.packs = count(mods::ContentKind::ResourcePack);
                        cache.mod_entries = entries
                            .iter()
                            .filter(|entry| entry.kind == mods::ContentKind::Mod)
                            .map(|entry| (entry.file.clone(), entry.name.clone(), entry.enabled))
                            .collect();
                        self.home.verified = Some(id);
                        return true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => self.home.scan = None,
            }
        }
        let fresh = self
            .home
            .cache
            .as_ref()
            .is_some_and(|cache| cache.row_id == row.id)
            && self.home.verified.as_deref() == Some(row.id.as_str());
        if fresh || self.busy.is_some() {
            return false;
        }
        let dir = row.game_dir.clone();
        let (tx, rx) = mpsc::channel();
        self.home.scan = Some((row.id.clone(), rx));
        self.home.verified = Some(row.id.clone());
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let entries = if dir.is_dir() {
                installed::scan_all(&dir)
                    .map(|index| index.entries)
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let _ = tx.send(entries);
            ctx.request_repaint();
        });
        false
    }

    pub(crate) fn ring_data(&self, row: &Row, cache: &HomeCache) -> rings::Data {
        let updates: Vec<&installed::UpdateCandidate> = if self
            .content
            .row
            .as_ref()
            .is_some_and(|target| target.id == row.id)
        {
            self.content.updates.iter().collect()
        } else {
            Vec::new()
        };
        let mods = cache
            .mod_entries
            .iter()
            .map(|(file, _, enabled)| rings::ModDot {
                enabled: *enabled,
                update: updates.iter().any(|update| update.entry.file == *file),
            })
            .collect();
        let update_names = updates
            .iter()
            .map(|update| update.entry.name.clone())
            .collect();
        let missing = row.health.missing;
        let session = self.session(&row.id);
        let state = if session.is_some() {
            rings::State::Running
        } else if missing > 0 {
            rings::State::Missing
        } else {
            rings::State::Ready
        };
        rings::Data {
            version_key: transition::hash_u64(&row.id),
            state,
            fraction: 1.0 - missing as f32 / (missing as f32 + 60.0),
            missing: missing as usize,
            progress_detail: String::new(),
            mods,
            update_names,
            snapshots: cache.snapshots,
            latest_snapshot: cache.latest_snapshot.map(human_age),
            running_minutes: session
                .map(|session| session.started.elapsed().as_secs() / 60)
                .unwrap_or(0),
        }
    }
}

enum HomePrimaryAction {
    Repair,
    LaunchDefault,
    LaunchResolved(Option<String>),
}

fn suggest_offline_name(base: &str) -> String {
    let trimmed = base.trim();
    if trimmed.is_empty() {
        return "Player2".into();
    }
    if trimmed.len() <= 14 {
        format!("{trimmed}_2")
    } else {
        "Player2".into()
    }
}

/// 启动台的大标题，以及它是不是玩家起的名字。
pub(crate) fn home_title(row: &Row) -> (String, bool) {
    if let Some(pack) = &row.pack {
        return (pack.clone(), true);
    }
    let id = row.id.as_str();
    let lower = id.to_lowercase();
    let loader_word = match row.loader {
        LoaderKind::Vanilla => "",
        LoaderKind::Fabric => "fabric",
        LoaderKind::NeoForge => "neoforge",
        LoaderKind::Forge => "forge",
    };
    let only_versions = |text: &str| {
        text.chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '_' | ' '))
    };
    let default_like = id == row.mc
        || id == versions::default_name(&row.mc, row.loader.core())
        || (!loader_word.is_empty()
            && lower.contains(loader_word)
            && only_versions(&lower.replace(loader_word, "").replace("loader", "")));
    if default_like || row.mc.is_empty() {
        let title = if row.mc.is_empty() { id } else { &row.mc };
        (title.to_string(), false)
    } else {
        (id.to_string(), true)
    }
}

/// 启动台大标题的字号：64 号放得下就用 64，放不下按宽度缩小，最小 30；
/// 30 号还放不下就换行（返回 true）。
pub(crate) fn fit_title(ui: &egui::Ui, text: &str, max_width: f32) -> (f32, bool) {
    const MAX: f32 = 64.0;
    const MIN: f32 = 30.0;
    let measured = ui.fonts_mut(|f| {
        f.layout_no_wrap(
            text.to_string(),
            egui::FontId::new(MAX, light_family()),
            egui::Color32::WHITE,
        )
        .size()
        .x
    });
    if measured <= max_width {
        return (MAX, false);
    }
    let size = (MAX * max_width / measured * 0.98).floor();
    if size >= MIN {
        (size, false)
    } else {
        (
            (MAX * 2.0 * max_width / measured * 0.9)
                .floor()
                .clamp(24.0, MIN),
            true,
        )
    }
}

/// 「切换版本」里的一行：运行中的版本显示绿点与实例数徽章。
fn switch_row(
    ui: &mut egui::Ui,
    name: &str,
    kind: &str,
    active: bool,
    running_count: usize,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 44.0), egui::Sense::click());
    list_row_fill(ui, rect, active, &response);
    let left = rect.left() + 12.0;
    let badge_reserve = if running_count > 1 {
        36.0
    } else if running_count == 1 {
        18.0
    } else {
        0.0
    };
    let text_w = (rect.width() - 24.0 - badge_reserve).max(60.0);
    let name_font = egui::FontId::proportional(14.0);
    let kind_font = egui::FontId::proportional(12.0);
    ui.painter().text(
        egui::pos2(left, rect.top() + 14.0),
        egui::Align2::LEFT_CENTER,
        elide_middle(ui, name, &name_font, text_w),
        name_font,
        t::ink(),
    );
    ui.painter().text(
        egui::pos2(left, rect.top() + 31.0),
        egui::Align2::LEFT_CENTER,
        elide_middle(ui, kind, &kind_font, text_w),
        kind_font,
        t::dim(),
    );
    if running_count > 0 {
        let dot_x = if running_count > 1 {
            rect.right() - 32.0
        } else {
            rect.right() - 14.0
        };
        ui.painter()
            .circle_filled(egui::pos2(dot_x, rect.center().y), 3.8, t::ok());
        if running_count > 1 {
            let badge = egui::Rect::from_center_size(
                egui::pos2(rect.right() - 16.0, rect.center().y),
                egui::vec2(20.0, 17.0),
            );
            ui.painter().rect_filled(badge, 8, t::tint(t::ok(), 0.16));
            ui.painter().text(
                badge.center(),
                egui::Align2::CENTER_CENTER,
                running_count.to_string(),
                egui::FontId::proportional(11.0),
                t::ok(),
            );
        }
    }
    if running_count > 0 {
        response.on_hover_text(format!("{running_count} 个实例运行中"))
    } else {
        response
    }
}

/// 启动台的一张摘要卡片：轻表面 + 单色微图标 + 微按压反馈 + 窄窗双行安全截断。
#[allow(clippy::too_many_arguments)]
pub(crate) fn summary_cell(
    ui: &mut egui::Ui,
    rect: egui::Rect,
    glyph: MiniGlyph,
    kicker: &str,
    main: &str,
    sub: &str,
    accent_main: bool,
    show_chevron: bool,
) -> egui::Response {
    let response = ui.interact(
        rect,
        egui::Id::unique("summary_cell").with(kicker),
        egui::Sense::click(),
    );
    let hover = motion::hover_amount(ui, response.id.with("hover"), response.hovered());
    let press = motion::press_amount_clicked(
        ui,
        response.id.with("press"),
        response.is_pointer_button_down_on(),
        response.clicked(),
    );
    let paint_rect = rect.shrink2(egui::vec2(0.55 * press, 0.35 * press));
    let base_fill = motion::mix(t::surface(), t::wash(), 0.7 * hover);
    let fill = motion::mix(base_fill, motion::mix(t::wash(), t::control(), 0.25), press);
    ui.painter().rect(
        paint_rect,
        motion::R_CARD,
        fill,
        egui::Stroke::new(
            1.0,
            motion::mix(t::hairline(), t::control(), hover.max(press)),
        ),
        egui::StrokeKind::Inside,
    );
    motion::rim_top(ui.painter(), paint_rect, motion::R_CARD);
    let left = paint_rect.left() + 16.0;
    let kicker_color = motion::mix(t::dim(), t::sub(), hover);
    mini_glyph(
        ui.painter(),
        egui::pos2(left + 5.5, paint_rect.top() + 19.0),
        glyph,
        if accent_main {
            t::accent()
        } else {
            kicker_color
        },
    );
    ui.painter().text(
        egui::pos2(left + 17.0, paint_rect.top() + 13.0),
        egui::Align2::LEFT_TOP,
        kicker,
        egui::FontId::proportional(12.0),
        kicker_color,
    );
    if show_chevron {
        ui.painter().text(
            egui::pos2(
                paint_rect.right() - 14.0 + hover * 2.5,
                paint_rect.top() + 12.0,
            ),
            egui::Align2::RIGHT_TOP,
            "›",
            egui::FontId::proportional(15.0),
            motion::mix(t::dim(), t::ink(), hover),
        );
    }
    let main_color = if accent_main { t::accent() } else { t::ink() };
    let main_font = egui::FontId::new(15.0, bold_family());
    let sub_font = egui::FontId::proportional(12.5);
    let max_text_w = if show_chevron {
        (paint_rect.width() - 32.0).max(72.0)
    } else {
        (paint_rect.width() - 106.0).max(72.0)
    };
    ui.painter().text(
        egui::pos2(left, paint_rect.top() + 34.0),
        egui::Align2::LEFT_TOP,
        elide_middle(ui, main, &main_font, max_text_w),
        main_font,
        main_color,
    );
    ui.painter().text(
        egui::pos2(left, paint_rect.top() + 58.0),
        egui::Align2::LEFT_TOP,
        elide_middle(ui, sub, &sub_font, max_text_w),
        sub_font,
        t::sub(),
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// 启动台：摘要缓存、后台核对、多开与切版本浮层。
#[derive(Default)]
pub(crate) struct HomeState {
    pub(crate) cache: Option<HomeCache>,
    pub(crate) scan: Option<(String, mpsc::Receiver<Vec<installed::InstalledEntry>>)>,
    pub(crate) verified: Option<String>,
    pub(crate) quick_play: HashMap<String, bool>,
    pub(crate) switch_query: String,
    pub(crate) switch_open: bool,
    pub(crate) switch_fresh: bool,
    pub(crate) multi_open: bool,
    pub(crate) temp_offline_open: bool,
    pub(crate) temp_offline_fresh: bool,
    pub(crate) temp_offline_name: String,
}
