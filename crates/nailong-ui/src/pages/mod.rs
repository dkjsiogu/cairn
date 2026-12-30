//! 页面导航和侧边栏。五个一级页面：启动台、版本、内容、存档、截图。

use crate::prelude::*;

pub(crate) mod content;
pub(crate) mod gallery;
pub(crate) mod home;
pub(crate) mod progress;
pub(crate) mod shots;
pub(crate) mod versions;
pub(crate) mod worlds;

impl App {
    /// 当前侧边栏应该高亮哪一项。整页显示进度时跟着任务走，其余跟着页面走。
    pub(crate) fn nav_active(&self) -> Nav {
        if self.progress_showing() {
            match self.busy {
                Some(Task::Install) => return Nav::Versions,
                Some(Task::Mods) => return Nav::Content,
                _ => {}
            }
        }
        self.page.nav()
    }

    pub(crate) fn nav_go(&mut self, nav: Nav) {
        if self.page_locked() {
            return;
        }
        // 下载、安装时点侧栏：离开进度页，任务在后台继续。
        let was_progress = self.progress_showing();
        self.progress_open = false;
        if self.page.nav() == nav && !was_progress {
            // 再点一次当前入口：只做“回到这个入口的默认视图”，不重置数据。
            match nav {
                Nav::Versions if self.page == Page::Install && !self.rows.is_empty() => {
                    self.page = Page::Versions;
                    self.install.repair_target = None;
                }
                Nav::Content if !self.content.show_installed => self.open_content(true),
                // 再点一次「截图」回到总览。
                Nav::Shots => {
                    self.gallery.tab = gallery::GalleryTab::Overview;
                    self.gallery.filter = gallery::Filter::default();
                    self.gallery.query.clear();
                }
                _ => {}
            }
            return;
        }
        match nav {
            Nav::Home => {
                self.page = Page::Home;
                self.install.repair_target = None;
                // 首页只是切视图：版本列表已在安装/删除/内容变更后刷新过。
                // 不再在这里同步 scan 每个版本的 health，否则点击会卡一下。
                self.ensure_visible_selection();
            }
            Nav::Versions => self.open_versions(),
            Nav::Content => self.open_content(true),
            Nav::Saves => self.open_saves_page(),
            Nav::Shots => self.open_gallery(None),
        }
    }

    /// 进版本页；一个版本都没有时直接去安装。
    pub(crate) fn open_versions(&mut self) {
        if self.page_locked() {
            return;
        }
        if self.rows.is_empty() {
            self.open_install();
            return;
        }
        self.go(Page::Versions);
        self.install.repair_target = None;
        self.delete_confirm = None;
        self.ensure_visible_selection();
    }

    /// 内容只有一页：发现和已安装是同一页的两种模式。
    pub(crate) fn open_content(&mut self, installed: bool) {
        self.open_content_inner(installed, true);
    }

    /// 打开内容页但不自动触发推荐浏览请求（供直接搜索缺失前置等场景，避免被覆盖或泄漏加载态）。
    pub(crate) fn open_content_no_browse(&mut self, installed: bool) {
        self.open_content_inner(installed, false);
    }

    fn open_content_inner(&mut self, installed: bool, auto_browse: bool) {
        if self.page_locked() {
            return;
        }
        let Some(row) = self.selected_row().or_else(|| self.rows.first().cloned()) else {
            self.open_install();
            return;
        };
        self.selected = Some(row.id.clone());
        let was_content = self.page == Page::Content;
        self.go(Page::Content);
        let same_target = self
            .content
            .row
            .as_ref()
            .is_some_and(|current| current.id == row.id);
        if !was_content || !same_target {
            if auto_browse {
                self.enter_mods(Some(row));
            } else {
                self.enter_mods_no_browse(Some(row));
            }
        }
        self.clear_mods_selection();
        self.content.show_installed = installed;
        self.content.filter.clear();
        self.content.delete_confirm = None;
        self.content.error = None;
        self.content.notice = None;
        if installed {
            if self.content.game_dir.is_some() {
                self.start_mods_scan();
            }
        } else {
            self.content.searching = false;
            self.content.shelf = None;
            self.content.query.clear();
            if auto_browse && self.content.browse.is_empty() && !self.content.browse_loading {
                self.start_browse();
            }
        }
    }

    pub(crate) fn open_saves_page(&mut self) {
        if self.page_locked() {
            return;
        }
        let Some(row) = self.selected_row().or_else(|| self.rows.first().cloned()) else {
            self.open_install();
            return;
        };
        self.selected = Some(row.id.clone());
        self.open_saves(row);
    }

    pub(crate) fn sidebar(&mut self, ui: &mut egui::Ui) {
        let wide = ui.ctx().content_rect().width() >= 1080.0;
        let width = if wide { 196.0 } else { 64.0 };
        let active = self.nav_active();
        let current = self.current_account().cloned();
        let face = self.face(ui.ctx(), current.as_ref().and_then(|a| a.skin.as_deref()));
        let mut account_rect = None;
        let login_busy = self.login.busy;
        let enabled = !self.page_locked();
        let mut go: Option<Nav> = None;
        let mut account_clicked = false;
        let mut update_clicked = false;
        let update_badge = self.update.badge(&self.prefs.update_skip);
        let mut settings_clicked = false;
        let mut open_progress = false;
        let mut open_palette = false;
        let mut open_game: Option<launch::SessionId> = None;
        let mut stop_game_id: Option<launch::SessionId> = None;
        let mut running_anchor: Option<egui::Rect> = None;
        let mut toggle_running_pop = false;
        let mut clear_running_pop = false;

        egui::Panel::left("shell_nav")
            .resizable(false)
            .exact_size(width)
            .frame(
                egui::Frame::new()
                    .fill(t::rail())
                    .inner_margin(egui::Margin {
                        left: if wide { 12 } else { 10 },
                        right: if wide { 12 } else { 10 },
                        top: 18,
                        bottom: 14,
                    }),
            )
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 3.0;
                if wide {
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
                    });
                } else {
                    ui.vertical_centered(|ui| {
                        cairn_mark(ui, 22.0);
                    });
                }
                ui.add_space(12.0);
                if sidebar_search(ui, wide, enabled).clicked() {
                    open_palette = true;
                }
                ui.add_space(10.0);

                let nav_bg_slot = ui.painter().add(egui::Shape::Noop);
                let nav_bar_slot = ui.painter().add(egui::Shape::Noop);
                let mut active_nav_rect = None;
                for nav in Nav::ALL {
                    let resp = sidebar_item(ui, nav, active == nav, wide, enabled);
                    if active == nav {
                        active_nav_rect = Some(resp.rect);
                    }
                    if resp.clicked() {
                        go = Some(nav);
                    }
                }
                if let Some(target) = active_nav_rect {
                    let pill = motion::spring_rect_on_key(
                        ui.ctx(),
                        egui::Id::unique("cairn_sidebar_pill"),
                        active as u64,
                        target,
                    );
                    ui.painter().set(
                        nav_bg_slot,
                        egui::epaint::RectShape::filled(pill, motion::R, t::wash()),
                    );
                    ui.painter()
                        .set(nav_bar_slot, active_accent_bar_shape(pill));
                }

                // 底部用显式留白定位：嵌套 bottom_up 在侧边栏里会缩成内容高度。
                let games: Vec<(launch::SessionId, String, SessionPlayer, String)> = self
                    .play
                    .sessions
                    .iter()
                    .map(|session| {
                        (
                            session.id,
                            session.row_id.clone(),
                            session.player.clone(),
                            session.short_status(),
                        )
                    })
                    .collect();
                let game_faces: Vec<Option<(egui::TextureHandle, f64)>> = games
                    .iter()
                    .map(|(_, _, p, _)| self.face(ui.ctx(), p.skin.as_deref()))
                    .collect();
                let task_card = self
                    .busy
                    .filter(|task| task.shows_progress() && *task != Task::Bench)
                    .filter(|_| !self.progress_open);
                let locked = login_busy || matches!(self.busy, Some(Task::Bench));
                let base_footer =
                    14.0 + if update_badge.is_some() && !locked {
                        38.0
                    } else {
                        0.0
                    } + if locked {
                        40.0
                    } else {
                        80.0 + if task_card.is_some() {
                            if wide { 64.0 } else { 44.0 }
                        } else {
                            0.0
                        }
                    };
                let avail_for_games = (ui.available_height() - base_footer - 22.0).max(0.0);
                let max_rows = (avail_for_games / 39.0).floor().clamp(1.0, 3.0) as usize;
                let collapse_games =
                    !games.is_empty() && (games.len() > max_rows || (!wide && games.len() > 1));
                let games_h = if locked || games.is_empty() {
                    0.0
                } else if collapse_games {
                    39.0 + 6.0
                } else {
                    games.len() as f32 * 39.0 + 6.0
                };
                ui.add_space((ui.available_height() - (base_footer + games_h)).max(10.0));
                let div_y = ui.cursor().top();
                ui.painter().line_segment(
                    [
                        egui::pos2(ui.min_rect().left() + 4.0, div_y),
                        egui::pos2(ui.min_rect().right() - 4.0, div_y),
                    ],
                    egui::Stroke::new(1.0, t::hairline()),
                );
                ui.add_space(10.0);
                if !locked && !games.is_empty() {
                    if collapse_games {
                        let resp = running_summary_row(ui, games.len(), wide);
                        running_anchor = Some(resp.rect);
                        if resp.clicked() {
                            toggle_running_pop = true;
                        }
                    } else {
                        clear_running_pop = true;
                        for ((sid, row_id, player, status), gface) in games.iter().zip(&game_faces)
                        {
                            ui.push_id(*sid, |ui| {
                                let resp =
                                    game_row(ui, row_id, player, gface.as_ref(), status, wide);
                                if resp.clicked() {
                                    open_game = Some(*sid);
                                }
                                resp.context_menu(|ui| {
                                    ui.set_min_width(140.0);
                                    if ui.button("查看输出").clicked() {
                                        open_game = Some(*sid);
                                        ui.close();
                                    }
                                    if ui
                                        .button(
                                            egui::RichText::new("结束此实例").color(t::danger()),
                                        )
                                        .clicked()
                                    {
                                        stop_game_id = Some(*sid);
                                        ui.close();
                                    }
                                });
                            });
                        }
                    }
                    ui.add_space(6.0);
                } else if games.is_empty() {
                    clear_running_pop = true;
                }
                if locked {
                    ui.horizontal(|ui| {
                        if wide {
                            ui.add_space(12.0);
                        }
                        busy_spinner(ui);
                        if wide {
                            ui.label(
                                egui::RichText::new(if login_busy {
                                    "正在登录…"
                                } else {
                                    "正在测试"
                                })
                                .size(13.0)
                                .color(t::sub()),
                            );
                        }
                    });
                } else {
                    if let Some(task) = task_card {
                        let verb = match task {
                            Task::Mods => "正在下载内容",
                            Task::Export => "正在导出",
                            Task::Java => "正在下载 Java",
                            _ => "正在安装",
                        };
                        let (fraction, detail, hover) = match &self.activity {
                            Some(activity) => (
                                activity.overall(),
                                activity
                                    .eta()
                                    .map(remaining)
                                    .or_else(|| activity.active().last().map(|s| s.to_string()))
                                    .unwrap_or_default(),
                                activity.title.clone(),
                            ),
                            None => (None, String::new(), String::new()),
                        };
                        let response = task_card_widget(ui, verb, fraction, &detail, wide);
                        let response = if hover.is_empty() {
                            response
                        } else {
                            response.on_hover_text(format!("{verb} · {hover}\n点开看详细进度"))
                        };
                        if response.clicked() {
                            open_progress = true;
                        }
                        ui.add_space(8.0);
                    }
                    if let Some((version, ready)) = &update_badge {
                        if update_pill(ui, version, *ready, wide) {
                            update_clicked = true;
                        }
                        ui.add_space(8.0);
                    }
                    let response = sidebar_account(ui, current.as_ref(), face.as_ref(), wide);
                    account_rect = Some(response.rect);
                    if response.clicked() {
                        account_clicked = true;
                    }
                    if sidebar_settings(ui, wide, true).clicked() {
                        settings_clicked = true;
                    }
                }
                let panel_rect = ui.clip_rect();
                ui.painter().line_segment(
                    [
                        egui::pos2(panel_rect.right() - 0.5, panel_rect.top()),
                        egui::pos2(panel_rect.right() - 0.5, panel_rect.bottom()),
                    ],
                    egui::Stroke::new(1.0, t::hairline()),
                );
            });

        if let Some(nav) = go {
            self.nav_go(nav);
        }
        if open_palette && !self.page_locked() {
            self.open_palette();
        }
        if open_progress {
            self.progress_open = true;
        }
        if clear_running_pop {
            self.sidebar_running_open = false;
        }
        if toggle_running_pop {
            self.sidebar_running_open = !self.sidebar_running_open;
        }
        if self.sidebar_running_open
            && let Some(anchor) = running_anchor
            && !self.play.sessions.is_empty()
        {
            let (log_pick, stop_pick, close_pop) = self.sidebar_running_popover(ui.ctx(), anchor);
            if log_pick.is_some() {
                open_game = log_pick;
            }
            if stop_pick.is_some() {
                self.sidebar_running_open = false;
                stop_game_id = stop_pick;
            }
            if close_pop {
                self.sidebar_running_open = false;
            }
        }
        if let Some(sid) = open_game {
            self.open_game_log(sid);
        }
        if let Some(sid) = stop_game_id {
            self.play.stop_modal = Some(sid);
        }
        if account_rect.is_some() {
            self.login.anchor = account_rect;
        }
        if account_clicked {
            self.login.open = !self.login.open;
        }
        if update_clicked {
            self.update.open = true;
        }
        if settings_clicked {
            self.open_settings();
        }
    }
}

/// 侧栏顶部的全局搜索入口（打开 `Ctrl+K` 命令面板）。
fn sidebar_search(ui: &mut egui::Ui, wide: bool, enabled: bool) -> egui::Response {
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 32.0), sense);
    let hover = motion::hover_amount(
        ui,
        response.id.with("ssearch"),
        enabled && response.hovered(),
    );
    ui.painter().rect(
        rect,
        motion::R,
        motion::mix(t::bg(), t::surface(), hover),
        egui::Stroke::new(1.0, motion::mix(t::hairline(), t::control(), hover)),
        egui::StrokeKind::Inside,
    );
    let icon_color = motion::mix(t::dim(), t::ink(), hover);
    let c = if wide {
        egui::pos2(rect.left() + 14.0, rect.center().y - 1.0)
    } else {
        egui::pos2(rect.center().x - 1.0, rect.center().y - 1.0)
    };
    ui.painter()
        .circle_stroke(c, 4.2, egui::Stroke::new(1.3, icon_color));
    ui.painter().line_segment(
        [c + egui::vec2(3.1, 3.1), c + egui::vec2(6.0, 6.0)],
        egui::Stroke::new(1.4, icon_color),
    );
    if wide {
        ui.painter().text(
            egui::pos2(rect.left() + 26.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "快速搜索",
            egui::FontId::proportional(12.5),
            motion::mix(t::dim(), t::sub(), hover),
        );
        let badge = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 25.0, rect.center().y),
            egui::vec2(38.0, 18.0),
        );
        ui.painter().rect(
            badge,
            4,
            t::rail(),
            egui::Stroke::new(1.0, t::hairline()),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            "Ctrl+K",
            egui::FontId::proportional(10.5),
            t::dim(),
        );
    }
    response.on_hover_text("快速搜索版本、世界、页面与操作（Ctrl+K）")
}

impl App {
    fn sidebar_running_popover(
        &mut self,
        ctx: &egui::Context,
        anchor: egui::Rect,
    ) -> (Option<launch::SessionId>, Option<launch::SessionId>, bool) {
        let items: Vec<(launch::SessionId, String, SessionPlayer, String)> = self
            .play
            .sessions
            .iter()
            .map(|s| {
                (
                    s.id,
                    s.row_id.clone(),
                    s.player.clone(),
                    s.status_with_target(),
                )
            })
            .collect();
        let faces: Vec<Option<(egui::TextureHandle, f64)>> = items
            .iter()
            .map(|(_, _, p, _)| self.face(ctx, p.skin.as_deref()))
            .collect();
        let pop_w = 276.0;
        let screen = ctx.content_rect();
        let pos = egui::pos2(
            (anchor.right() + 8.0).min(screen.right() - pop_w - 8.0),
            anchor.bottom().min(screen.bottom() - 8.0),
        );
        let pop_id = egui::Id::unique("cairn_sidebar_running_center");
        let enter = transition::modal_enter(ctx, pop_id);
        let mut open_log = None;
        let mut stop_id = None;
        let mut close = false;
        let area = egui::Area::new(pop_id)
            .fade_in(false)
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::LEFT_BOTTOM)
            .fixed_pos(pos)
            .show(ctx, |ui| {
                let frame = egui::Frame::new()
                    .fill(t::surface())
                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                    .corner_radius(motion::R_MODAL)
                    .shadow(t::modal_shadow())
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.set_width(pop_w - 20.0);
                        ui.spacing_mut().item_spacing.y = 4.0;
                        ui.label(
                            egui::RichText::new(format!("{} 个游戏运行中", items.len()))
                                .size(12.5)
                                .family(bold_family())
                                .color(t::sub()),
                        );
                        ui.add_space(2.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sidebar_run_list")
                            .max_height((screen.height() - 120.0).clamp(160.0, 360.0))
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for ((sid, row_id, player, status), face) in
                                    items.iter().zip(&faces)
                                {
                                    let confirming = self.play.stop_confirm == Some(*sid);
                                    ui.horizontal(|ui| {
                                        let avatar_rect = ui
                                            .allocate_exact_size(
                                                egui::vec2(20.0, 20.0),
                                                egui::Sense::hover(),
                                            )
                                            .0;
                                        draw_avatar_faded(
                                            ctx,
                                            ui.painter(),
                                            avatar_rect,
                                            &player.name,
                                            face.as_ref().map(|(t, _)| t),
                                            face.as_ref().map(|(_, at)| *at),
                                        );
                                        ui.vertical(|ui| {
                                            ui.spacing_mut().item_spacing.y = 1.0;
                                            let title = format!("{} · {row_id}", player.name);
                                            let font = egui::FontId::proportional(12.5);
                                            ui.label(
                                                egui::RichText::new(elide_middle(
                                                    ui, &title, &font, 130.0,
                                                ))
                                                .font(font)
                                                .color(t::ink()),
                                            );
                                            ui.label(
                                                egui::RichText::new(short_text(status, 22))
                                                    .size(11.0)
                                                    .color(t::dim()),
                                            );
                                        });
                                    });
                                    ui.horizontal(|ui| {
                                        ui.add_space(24.0);
                                        if confirming {
                                            if danger_tiny(ui, "确认结束").clicked() {
                                                stop_id = Some(*sid);
                                            }
                                            if tiny_button(ui, "取消").clicked() {
                                                self.play.stop_confirm = None;
                                            }
                                        } else {
                                            if tiny_button(ui, "日志").clicked() {
                                                open_log = Some(*sid);
                                                close = true;
                                            }
                                            if tiny_button(ui, "结束").clicked() {
                                                self.play.stop_confirm = Some(*sid);
                                            }
                                        }
                                    });
                                    ui.add_space(2.0);
                                }
                            });
                    })
                    .response;
                motion::rim_top(ui.painter(), frame.rect, motion::R_MODAL);
            });
        transition::finish_modal(ctx, pop_id, area.response.layer_id, enter, 0.0, false);
        let in_anchor = ctx
            .input(|i| i.pointer.interact_pos())
            .is_some_and(|p| anchor.contains(p));
        if (area.response.clicked_elsewhere() && !in_anchor) || escape_pressed(ctx) {
            close = true;
        }
        (open_log, stop_id, close)
    }
}

/// 侧栏里一个正在运行的游戏：18×18 头像 + 6px 绿点（rail 描边切割）。
fn game_row(
    ui: &mut egui::Ui,
    row_id: &str,
    player: &SessionPlayer,
    face: Option<&(egui::TextureHandle, f64)>,
    status: &str,
    wide: bool,
) -> egui::Response {
    let (rect, response, color) = nav_row(ui, 38.0, false, true);
    let center = if wide {
        egui::pos2(rect.left() + 21.0, rect.center().y)
    } else {
        rect.center()
    };
    let avatar = egui::Rect::from_center_size(center, egui::vec2(18.0, 18.0));
    draw_avatar_faded(
        ui.ctx(),
        ui.painter(),
        avatar,
        &player.name,
        face.map(|(t, _)| t),
        face.map(|(_, at)| *at),
    );
    ui.painter().circle(
        avatar.right_bottom() - egui::vec2(1.0, 1.0),
        3.0,
        t::ok(),
        egui::Stroke::new(1.5, t::rail()),
    );
    if wide {
        let font = egui::FontId::proportional(12.5);
        let sub_font = egui::FontId::proportional(11.0);
        let width = (rect.right() - 10.0 - (rect.left() + 38.0)).max(40.0);
        let sub = format!("{} · {status}", player.name);
        ui.painter().text(
            egui::pos2(rect.left() + 38.0, rect.center().y - 8.0),
            egui::Align2::LEFT_CENTER,
            elide_middle(ui, row_id, &font, width),
            font,
            color,
        );
        ui.painter().text(
            egui::pos2(rect.left() + 38.0, rect.center().y + 8.0),
            egui::Align2::LEFT_CENTER,
            elide_middle(ui, &sub, &sub_font, width),
            sub_font,
            t::dim(),
        );
    }
    response.on_hover_text(format!(
        "{} · {row_id}\n{status}\n左键看日志，右键可结束",
        player.name
    ))
}

/// 侧栏运行区空间不足时折叠为紧凑汇总行。
fn running_summary_row(ui: &mut egui::Ui, count: usize, wide: bool) -> egui::Response {
    let (rect, response, color) = nav_row(ui, 36.0, false, true);
    if wide {
        ui.painter().circle_filled(
            egui::pos2(rect.left() + 18.0, rect.center().y),
            3.5,
            t::ok(),
        );
        ui.painter().text(
            egui::pos2(rect.left() + 30.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            format!("{count} 个游戏运行中"),
            egui::FontId::proportional(13.0),
            color,
        );
        ui.painter().text(
            egui::pos2(rect.right() - 12.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            "▾",
            egui::FontId::proportional(12.0),
            t::dim(),
        );
    } else {
        ui.painter().circle_filled(
            egui::pos2(rect.center().x - 5.0, rect.center().y),
            3.5,
            t::ok(),
        );
        let badge = egui::Rect::from_center_size(
            egui::pos2(rect.center().x + 8.0, rect.center().y),
            egui::vec2(17.0, 17.0),
        );
        ui.painter().rect_filled(badge, 8, t::tint(t::ok(), 0.16));
        ui.painter().text(
            badge.center(),
            egui::Align2::CENTER_CENTER,
            count.to_string(),
            egui::FontId::proportional(11.0),
            t::ok(),
        );
    }
    response.on_hover_text(format!("{count} 个游戏运行中，点开管理所有实例"))
}

/// 侧边栏的一级入口：宽窗口带文字，窄窗口只有图标。
pub(crate) fn sidebar_item(
    ui: &mut egui::Ui,
    nav: Nav,
    active: bool,
    wide: bool,
    enabled: bool,
) -> egui::Response {
    let (rect, response, color) = nav_row_styled(ui, 36.0, active, enabled, false);
    let icon = if wide {
        egui::pos2(rect.left() + 22.0, rect.center().y)
    } else {
        rect.center()
    };
    let icon_color = if active && enabled {
        t::accent()
    } else {
        color
    };
    nav_glyph(ui.painter(), icon, nav, icon_color);
    if wide {
        ui.painter().text(
            egui::pos2(rect.left() + 41.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            nav.label(),
            egui::FontId::new(
                14.0,
                if active {
                    bold_family()
                } else {
                    egui::FontFamily::Proportional
                },
            ),
            color,
        );
    }
    if enabled {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response.on_hover_text("任务进行中，完成后再切换")
    }
    .on_hover_text(if wide { nav.hint() } else { nav.label() })
}

pub(crate) fn nav_glyph(painter: &egui::Painter, c: egui::Pos2, nav: Nav, color: egui::Color32) {
    let stroke = egui::Stroke::new(1.4, color);
    let p = |x: f32, y: f32| c + egui::vec2(x, y);
    match nav {
        Nav::Home => {
            painter.add(egui::Shape::closed_line(
                vec![p(-4.5, -7.0), p(7.0, 0.0), p(-4.5, 7.0)],
                stroke,
            ));
        }
        Nav::Versions => {
            for y in [-4.0, 0.0, 4.0] {
                painter.add(egui::Shape::closed_line(
                    vec![p(0.0, y - 3.5), p(7.5, y), p(0.0, y + 3.5), p(-7.5, y)],
                    stroke,
                ));
            }
        }
        Nav::Content => {
            for (x, y) in [(-7.0, -7.0), (1.0, -7.0), (-7.0, 1.0), (1.0, 1.0)] {
                painter.rect_stroke(
                    egui::Rect::from_min_size(p(x, y), egui::vec2(6.0, 6.0)),
                    1.0,
                    stroke,
                    egui::StrokeKind::Inside,
                );
            }
        }
        Nav::Shots => {
            painter.rect_stroke(
                egui::Rect::from_center_size(c, egui::vec2(15.0, 12.0)),
                1.5,
                stroke,
                egui::StrokeKind::Middle,
            );
            painter.add(egui::Shape::line(
                vec![
                    p(-5.5, 4.0),
                    p(-2.0, 0.0),
                    p(0.8, 2.6),
                    p(2.6, 1.0),
                    p(5.5, 4.0),
                ],
                stroke,
            ));
            painter.circle_filled(p(3.6, -2.4), 1.1, color);
        }
        Nav::Saves => {
            painter.circle_stroke(c, 7.5, stroke);
            painter.line_segment([p(-7.5, 0.0), p(7.5, 0.0)], stroke);
            painter.add(egui::Shape::ellipse_stroke(c, egui::vec2(3.2, 7.5), stroke));
        }
    }
}

pub(crate) fn sidebar_account(
    ui: &mut egui::Ui,
    account: Option<&nailong_core::accounts::Account>,
    face: Option<&(egui::TextureHandle, f64)>,
    wide: bool,
) -> egui::Response {
    let (rect, response, color) = nav_row(ui, 36.0, false, true);
    let name = account.map(|a| a.name.as_str()).unwrap_or("添加账户");
    let center = if wide {
        egui::pos2(rect.left() + 21.0, rect.center().y)
    } else {
        rect.center()
    };
    let icon = egui::Rect::from_center_size(center, egui::vec2(22.0, 22.0));
    draw_avatar_faded(
        ui.ctx(),
        ui.painter(),
        icon,
        name,
        face.map(|(t, _)| t),
        face.map(|(_, at)| *at),
    );
    if account.is_some_and(|a| a.stale) {
        ui.painter().circle(
            icon.right_top(),
            3.5,
            t::warn(),
            egui::Stroke::new(1.5, t::bg()),
        );
    }
    if wide {
        ui.painter().text(
            egui::pos2(rect.left() + 40.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            short_text(name, 14),
            egui::FontId::proportional(14.0),
            color,
        );
    }
    let hint = match account {
        Some(a) if a.stale => format!("{} · 需要重新登录", a.name),
        Some(a) => format!("{} · {}", a.name, a.kind_label()),
        None => "添加账户".into(),
    };
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(hint)
}

/// 侧边栏底部的工具入口：设置不是一级页面，做成安静的滑杆图标。
pub(crate) fn sidebar_settings(ui: &mut egui::Ui, wide: bool, enabled: bool) -> egui::Response {
    let (rect, response, color) = nav_row(ui, 36.0, false, enabled);
    let center = if wide {
        egui::pos2(rect.left() + 21.0, rect.center().y)
    } else {
        rect.center()
    };
    let stroke = egui::Stroke::new(1.4, color);
    for (y, x) in [(-4.0, -2.5), (0.0, 3.0), (4.0, -0.5)] {
        ui.painter().line_segment(
            [center + egui::vec2(-7.5, y), center + egui::vec2(7.5, y)],
            stroke,
        );
        ui.painter()
            .circle(center + egui::vec2(x, y), 2.0, t::bg(), stroke);
    }
    if wide {
        ui.painter().text(
            egui::pos2(rect.left() + 40.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            "设置",
            egui::FontId::proportional(14.0),
            color,
        );
    }
    if enabled {
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("设置：外观、内存、Java、目录与日志（Ctrl+,）")
    } else {
        response.on_hover_text("任务进行中")
    }
}
