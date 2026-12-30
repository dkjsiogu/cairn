//! 存档：世界列表、快照时间线、恢复和自动备份。

use crate::prelude::*;

impl App {
    pub(crate) fn saves_game_dir(&self) -> Option<PathBuf> {
        let row = self.worlds.row.as_ref()?;
        Some(row.game_dir.clone())
    }

    pub(crate) fn open_saves(&mut self, row: Row) {
        if self.page_locked() {
            return;
        }
        self.selected = Some(row.id.clone());
        // 换了目录：上一个版本的世界不留着。
        if self.saves_game_dir().as_ref() != Some(&row.game_dir) {
            self.worlds.list.clear();
            self.worlds.snapshots.clear();
            self.worlds.repo = (0, 0);
        }
        self.worlds.row = Some(row);
        self.go(Page::Worlds);
        self.worlds.confirm = None;
        self.worlds.delete_failed = None;
        self.worlds.confirm_backup = None;
        self.worlds.notice = None;
        self.worlds.error = None;
        // 正在做的快照不打断：结果回来时照常处理。
        self.worlds.selected = None;
        self.reload_saves();
    }

    /// 重新读存档页的内容。世界大、快照多时要读一阵，放在后台。
    pub(crate) fn reload_saves(&mut self) {
        let Some(dir) = self.saves_game_dir() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.worlds.scan = Some(rx);
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(scan_saves(&dir));
            ctx.request_repaint();
        });
    }

    pub(crate) fn poll_saves(&mut self) {
        let Some(rx) = &self.worlds.scan else {
            return;
        };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return,
            Err(mpsc::TryRecvError::Disconnected) => Err("读取存档失败".into()),
        };
        self.worlds.scan = None;
        self.show_saves(result);
    }

    /// 调试画面要接着用读到的内容，原地等。
    #[cfg(debug_assertions)]
    pub(crate) fn wait_saves(&mut self) {
        if let Some(rx) = self.worlds.scan.take() {
            let result = rx.recv().unwrap_or_else(|_| Err("读取存档失败".into()));
            self.show_saves(result);
        }
    }

    fn show_saves(&mut self, result: std::result::Result<SaveScan, String>) {
        match result {
            Ok(scan) => {
                if self
                    .worlds
                    .selected
                    .as_ref()
                    .is_none_or(|name| !scan.list.iter().any(|world| &world.name == name))
                {
                    self.worlds.selected = scan.list.first().map(|world| world.name.clone());
                }
                self.worlds.list = scan.list;
                self.worlds.snapshots = scan.snapshots;
                self.worlds.repo = scan.repo;
            }
            Err(e) => self.worlds.error = Some(e),
        }
    }

    /// 删世界：默认进回收站；回收站用不了、玩家又确认过时直接删。
    fn start_delete_world(&mut self, world: String, permanent: bool) {
        if self.worlds.busy {
            return;
        }
        let Some(row) = self.worlds.row.clone() else {
            return;
        };
        if let Some(reason) = self.write_block(Some(&row.id)) {
            self.worlds.error = Some(reason.into());
            return;
        }
        let (profile, dir) = (row.profile, row.game_dir);
        let lease = match launch::acquire_row_write_leases(&self.root, &profile, &dir) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                self.worlds.error = Some("游戏正在使用这些世界，退出游戏后再删除".into());
                return;
            }
            Err(e) => {
                self.worlds.error = Some(format!("无法锁定版本目录：{e}"));
                return;
            }
        };
        self.worlds.confirm = None;
        self.worlds.delete_failed = None;
        self.run_saves_task(false, move || {
            let _lease = lease;
            let result = if permanent {
                saves::delete_world_permanently(&dir, &world)
            } else {
                saves::delete_world(&dir, &world)
            };
            Msg::WorldRemoved {
                name: world,
                permanent,
                result: result.map_err(|e| e.to_string()),
            }
        });
    }

    fn start_delete_snapshot(&mut self, world: String, id: String) {
        if self.worlds.busy {
            return;
        }
        let Some(row) = self.worlds.row.clone() else {
            return;
        };
        if let Some(reason) = self.write_block(Some(&row.id)) {
            self.worlds.error = Some(reason.into());
            return;
        }
        let (profile, dir) = (row.profile, row.game_dir);
        let lease = match launch::acquire_row_write_leases(&self.root, &profile, &dir) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                self.worlds.error = Some("游戏正在使用这些世界，退出游戏后再删除快照".into());
                return;
            }
            Err(e) => {
                self.worlds.error = Some(format!("无法锁定版本目录：{e}"));
                return;
            }
        };
        self.worlds.confirm_backup = None;
        self.run_saves_task(false, move || {
            let _lease = lease;
            Msg::SavesDone(
                snapshots::delete(&dir, &world, &id)
                    .map(|()| "已删除快照".to_string())
                    .map_err(|e| e.to_string()),
            )
        });
    }

    /// 在后台做一件改存档或快照仓库的事。
    fn run_saves_task(&mut self, automatic: bool, task: impl FnOnce() -> Msg + Send + 'static) {
        if self.worlds.busy {
            return;
        }
        self.worlds.busy = true;
        self.worlds.auto_backup_running = automatic;
        self.worlds.notice = None;
        self.worlds.error = None;
        let (tx, rx) = mpsc::channel();
        self.worlds.rx = Some(rx);
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(task());
            ctx.request_repaint();
        });
    }

    pub(crate) fn start_snapshot(&mut self, world: String) {
        if self.worlds.busy {
            return;
        }
        let Some(row) = self.worlds.row.clone() else {
            return;
        };
        let (profile, dir) = (row.profile, row.game_dir);
        let lease = match launch::acquire_row_write_leases(&self.root, &profile, &dir) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                self.worlds.error = Some("游戏正在使用这些世界，退出游戏后再备份".into());
                return;
            }
            Err(e) => {
                self.worlds.error = Some(format!("无法锁定版本目录：{e}"));
                return;
            }
        };
        let keep = self.worlds.backup.keep;
        self.worlds.busy = true;
        self.worlds.auto_backup_running = false;
        self.worlds.error = None;
        let (tx, rx) = mpsc::channel();
        self.worlds.rx = Some(rx);
        std::thread::spawn(move || {
            let _lease = lease;
            let result = snapshots::backup(&dir, &world)
                .map(|snapshot| {
                    let _ = snapshots::prune(&dir, keep);
                    format!(
                        "已创建快照 {}（{}）",
                        snapshot.id,
                        human_size(snapshot.bytes)
                    )
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::SavesDone(result));
        });
    }

    pub(crate) fn start_restore(&mut self, world: String, id: String) {
        if self.worlds.busy {
            return;
        }
        let Some(row) = self.worlds.row.clone() else {
            return;
        };
        let (profile, dir) = (row.profile, row.game_dir);
        let lease = match launch::acquire_row_write_leases(&self.root, &profile, &dir) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                self.worlds.error = Some("游戏正在使用这些世界，退出游戏后再恢复".into());
                return;
            }
            Err(e) => {
                self.worlds.error = Some(format!("无法锁定版本目录：{e}"));
                return;
            }
        };
        self.worlds.busy = true;
        self.worlds.auto_backup_running = false;
        self.worlds.error = None;
        let (tx, rx) = mpsc::channel();
        self.worlds.rx = Some(rx);
        std::thread::spawn(move || {
            let _lease = lease;
            let result = snapshots::restore(&dir, &world, &id)
                .map(|path| {
                    format!(
                        "已恢复到 {}",
                        path.file_name().unwrap_or_default().to_string_lossy()
                    )
                })
                .map_err(|e| e.to_string());
            let _ = tx.send(Msg::SavesDone(result));
        });
    }

    pub(crate) fn auto_dirs(&self) -> Vec<(String, PathBuf)> {
        let mut dirs = Vec::new();
        for row in &self.rows {
            let entry = (row.profile.clone(), row.game_dir.clone());
            if !dirs.iter().any(|(_, d)| d == &entry.1) {
                dirs.push(entry);
            }
        }
        dirs
    }

    /// 全局自动备份失败退避：前两次间隔 120s，连续失败 3 次后重置计数并冷却 1 小时，绝不死循环重试。
    pub(crate) fn record_global_backup_failure(&mut self, error: &str) {
        self.worlds.global_backup_failures = self.worlds.global_backup_failures.saturating_add(1);
        if self.worlds.global_backup_failures < 3 {
            self.worlds.global_backup_next_at = Some(Instant::now() + Duration::from_secs(120));
            if self.page != Page::Worlds {
                self.error = Some(error.to_string());
            }
            self.worlds.error = Some(error.to_string());
        } else {
            self.worlds.global_backup_failures = 0;
            self.worlds.global_backup_next_at = Some(Instant::now() + Duration::from_secs(3600));
            let msg = format!("全局自动备份连续失败 3 次，将在 1 小时后重试：{error}");
            if self.page != Page::Worlds {
                self.error = Some(msg.clone());
            }
            self.worlds.error = Some(msg);
        }
    }

    pub(crate) fn enqueue_row_backup(&mut self, row_id: &str) {
        if !self
            .worlds
            .pending_backup_rows
            .iter()
            .any(|id| id == row_id)
        {
            self.worlds
                .pending_backup_rows
                .push_back(row_id.to_string());
        }
        self.worlds.backup_retry_after = None;
    }

    pub(crate) fn pump_backup_queue(&mut self) {
        if !self.worlds.backup.enabled || self.worlds.busy || self.busy.is_some() {
            return;
        }
        if let Some(after) = self.worlds.backup_retry_after
            && Instant::now() < after
        {
            return;
        }
        self.worlds.backup_retry_after = None;
        while let Some(row_id) = self.worlds.pending_backup_rows.pop_front() {
            if self.is_running(&row_id) {
                continue;
            }
            let Some(row) = self.row(&row_id) else {
                continue;
            };
            if launch::has_active_row_lease_for(&self.root, &row.profile, &row.game_dir) {
                continue;
            }
            let (profile, dir) = (row.profile.clone(), row.game_dir.clone());
            let lease = match launch::acquire_row_write_leases(&self.root, &profile, &dir) {
                Ok(Some(guard)) => guard,
                Ok(None) => continue,
                Err(e) => {
                    self.worlds.error = Some(format!("无法锁定版本目录：{e}"));
                    continue;
                }
            };
            let keep = self.worlds.backup.keep;
            self.worlds.backup_in_flight_row = Some(row_id);
            self.run_saves_task(true, move || {
                let _lease = lease;
                Msg::SavesDone(backup_report(
                    "自动备份完成",
                    snapshots::backup_all(&dir, keep),
                ))
            });
            return;
        }
    }

    pub(crate) fn next_auto_backup_in(&self) -> Option<Duration> {
        if self.play.allow_close
            || !self.worlds.backup.enabled
            || self.worlds.busy
            || self.busy.is_some()
        {
            return None;
        }
        if let Some(after) = self.worlds.backup_retry_after {
            let secs = after.saturating_duration_since(Instant::now());
            return Some(secs.clamp(Duration::from_secs(1), Duration::from_secs(3600)));
        }
        if !self.worlds.pending_backup_rows.is_empty() {
            return Some(Duration::from_secs(1));
        }
        if self.any_game() || self.play.closing_after_sessions || self.play.pending_force_close {
            return None;
        }
        if let Some(after) = self.worlds.global_backup_next_at {
            let secs = after.saturating_duration_since(Instant::now());
            return Some(secs.clamp(Duration::from_secs(1), Duration::from_secs(3600)));
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let due = self.worlds.backup.interval_minutes.max(1) * 60;
        let elapsed = now.saturating_sub(self.worlds.backup.last_run);
        let remain = due.saturating_sub(elapsed).clamp(1, 3600);
        Some(Duration::from_secs(remain))
    }

    pub(crate) fn maybe_auto_backup(&mut self) {
        if self.play.allow_close
            || !self.worlds.backup.enabled
            || self.worlds.busy
            || self.busy.is_some()
        {
            return;
        }
        if !self.worlds.pending_backup_rows.is_empty() {
            self.pump_backup_queue();
            return;
        }
        // 托管退出或强退收尾期间不再触发新的周期性全局备份。
        if self.any_game() || self.play.closing_after_sessions || self.play.pending_force_close {
            return;
        }
        if let Some(after) = self.worlds.global_backup_next_at {
            if Instant::now() < after {
                return;
            }
            self.worlds.global_backup_next_at = None;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let due = self.worlds.backup.interval_minutes.max(1) * 60;
        if now.saturating_sub(self.worlds.backup.last_run) < due {
            return;
        }
        self.start_auto_backup();
    }

    pub(crate) fn start_auto_backup(&mut self) {
        let root = self.root.clone();
        let dirs = self.auto_dirs();
        let keep = self.worlds.backup.keep;
        self.worlds.backup_in_flight_row = None;
        self.run_saves_task(true, move || {
            let mut batch = snapshots::Batch::default();
            for (profile, dir) in dirs {
                match launch::acquire_row_write_leases(&root, &profile, &dir) {
                    Ok(Some(_lease)) => {
                        let one = snapshots::backup_all(&dir, keep);
                        batch.done += one.done;
                        batch.failed.extend(one.failed);
                    }
                    Ok(None) => {
                        // 目录正被游戏或其他进程占用，跳过以免损坏存档。
                    }
                    Err(e) => batch.failed.push(format!("{}: {e}", dir.display())),
                }
            }
            Msg::SavesDone(backup_report("自动备份完成", batch))
        });
    }

    /// 自动备份开关、间隔、保留份数与手动动作；窄窗口会放到标题下一行。
    pub(crate) fn saves_header_controls(
        &mut self,
        ui: &mut egui::Ui,
        backup_all: &mut bool,
        prune: &mut bool,
    ) {
        // 后台在做快照、恢复或清理时先不让点，免得同时跑两个、互相等仓库锁。
        let idle = !self.worlds.busy;
        let busy_tip = "正在处理快照，完成后再试";
        if motion::secondary_sized(ui, "清理旧快照", idle, 88.0, 30.0, 11.0)
            .on_disabled_hover_text(busy_tip)
            .clicked()
        {
            *prune = true;
        }
        ui.add_space(4.0);
        if motion::secondary_sized(ui, "备份全部", idle, 88.0, 30.0, 11.0)
            .on_disabled_hover_text(busy_tip)
            .clicked()
        {
            *backup_all = true;
        }
        ui.add_space(8.0);
        let mut keep = self.worlds.backup.keep;
        egui::ComboBox::from_id_salt("backup_keep")
            .selected_text(format!("保留 {keep} 份"))
            .width(92.0)
            .show_ui(ui, |ui| {
                for value in [5usize, 10, 20, 50] {
                    if ui
                        .selectable_label(keep == value, format!("保留 {value} 份"))
                        .clicked()
                    {
                        keep = value;
                    }
                }
            });
        if keep != self.worlds.backup.keep {
            self.worlds.backup.keep = keep;
            let _ = snapshots::save_config(&self.root, &self.worlds.backup);
        }
        let mut interval = self.worlds.backup.interval_minutes;
        egui::ComboBox::from_id_salt("backup_interval")
            .selected_text(format!("每 {interval} 分钟"))
            .width(96.0)
            .show_ui(ui, |ui| {
                for minutes in [15u64, 30, 60, 120] {
                    if ui
                        .selectable_label(interval == minutes, format!("每 {minutes} 分钟"))
                        .clicked()
                    {
                        interval = minutes;
                    }
                }
            });
        if interval != self.worlds.backup.interval_minutes {
            self.worlds.backup.interval_minutes = interval;
            let _ = snapshots::save_config(&self.root, &self.worlds.backup);
        }
        let mut enabled = self.worlds.backup.enabled;
        ui.horizontal(|ui| {
            if toggle_switch(ui, enabled).clicked() {
                enabled = !enabled;
            }
            ui.label(
                egui::RichText::new("自动备份")
                    .size(13.0)
                    .color(if enabled { t::ink() } else { t::sub() }),
            );
        });
        if enabled != self.worlds.backup.enabled {
            self.worlds.backup.enabled = enabled;
            if !enabled {
                self.worlds.pending_backup_rows.clear();
                self.worlds.backup_retry_after = None;
                self.worlds.backup_failures.clear();
                self.worlds.global_backup_next_at = None;
                self.worlds.global_backup_failures = 0;
            }
            let _ = snapshots::save_config(&self.root, &self.worlds.backup);
        }
    }

    pub(crate) fn saves_view(&mut self, ui: &mut egui::Ui) {
        let Some(row) = self.worlds.row.clone() else {
            return;
        };
        let game_dir = self
            .saves_game_dir()
            .unwrap_or_else(|| self.root.dir().to_path_buf());
        let mut reload = false;
        let mut open_dir: Option<PathBuf> = None;
        let mut backup_all = false;
        let mut prune = false;
        let mut chosen_world: Option<String> = None;
        let mut new_snapshot: Option<String> = None;
        let mut restore: Option<(String, String)> = None;
        let mut chunks: Option<(String, snapshots::Snapshot)> = None;
        let mut delete_world: Option<(String, bool)> = None;
        let mut delete_snapshot: Option<(String, String)> = None;
        let mut wanted_row: Option<Row> = None;
        let version_rows: Vec<Row> = self.rows.clone();

        egui::Panel::top("saves_header")
            .frame(
                egui::Frame::new()
                    .fill(t::bg())
                    .inner_margin(egui::Margin::symmetric(28, 14)),
            )
            .show(ui, |ui| {
                let wide = ui.available_width() >= 840.0;
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.horizontal_top(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new("存档")
                                        .size(24.0)
                                        .family(display_family())
                                        .color(t::ink()),
                                );
                            });
                            ui.add_space(14.0);
                            egui::ComboBox::from_id_salt("saves_target")
                                .selected_text(
                                    egui::RichText::new(short_text(&row.label, 28))
                                        .size(13.0)
                                        .color(t::sub()),
                                )
                                .width(236.0)
                                .show_ui(ui, |ui| {
                                    for item in &version_rows {
                                        if ui
                                            .selectable_label(item.id == row.id, &item.label)
                                            .clicked()
                                        {
                                            wanted_row = Some(item.clone());
                                        }
                                    }
                                });
                        });
                        ui.label(
                            egui::RichText::new(format!("{} 个世界", self.worlds.list.len()))
                                .size(13.0)
                                .color(t::sub()),
                        );
                    });
                    if wide {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            self.saves_header_controls(ui, &mut backup_all, &mut prune);
                        });
                    }
                });
                if !wide {
                    ui.add_space(4.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(ui.available_width(), 34.0),
                        egui::Layout::right_to_left(egui::Align::Center),
                        |ui| {
                            self.saves_header_controls(ui, &mut backup_all, &mut prune);
                        },
                    );
                }
                ui.add_space(6.0);
                // 路径太长时从末尾省略（悬停看全文），右边的「打开目录」「刷新」始终看得见。
                ui.horizontal(|ui| {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if action_link(ui, "刷新").clicked() {
                            reload = true;
                        }
                        if action_link(ui, "打开目录").clicked() {
                            open_dir = Some(game_dir.clone());
                        }
                        ui.add_space(8.0);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let path = game_dir.display().to_string();
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&path).size(13.0).color(t::sub()),
                                )
                                .truncate(),
                            )
                            .on_hover_text(path);
                        });
                    });
                });
                if self.worlds.busy {
                    ui.horizontal(|ui| {
                        busy_spinner(ui);
                        ui.label(
                            egui::RichText::new("正在处理快照…")
                                .size(13.0)
                                .color(t::sub()),
                        );
                    });
                }
                if let Some(note) = &self.worlds.notice {
                    ui.label(egui::RichText::new(note).size(13.0).color(t::ok()));
                }
                if let Some(err) = &self.worlds.error {
                    ui.label(egui::RichText::new(err).size(13.0).color(t::warn()));
                }
            });

        egui::Panel::left("saves_worlds")
            .resizable(false)
            .exact_size(288.0)
            .frame(
                egui::Frame::new()
                    .fill(t::bg())
                    .inner_margin(egui::Margin::symmetric(14, 18)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        egui::RichText::new("世界")
                            .size(15.0)
                            .family(display_family())
                            .color(t::ink()),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            egui::RichText::new(format!("{}", self.worlds.list.len()))
                                .size(13.0)
                                .color(t::sub()),
                        );
                    });
                });
                ui.add_space(10.0);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let world_bg_slot = ui.painter().add(egui::Shape::Noop);
                        let world_bar_slot = ui.painter().add(egui::Shape::Noop);
                        let mut active_world_rect = None;
                        let mut active_world_key = 0u64;
                        let worlds = self.worlds.list.clone();
                        for world in &worlds {
                            let active =
                                self.worlds.selected.as_deref() == Some(world.name.as_str());
                            let snapshots = self
                                .worlds
                                .snapshots
                                .get(&world.name)
                                .map(|items| items.len())
                                .unwrap_or(0);
                            let icon = world_icon_texture(ui.ctx(), &game_dir, &world.name);
                            let resp = save_world_row(ui, world, snapshots, active, icon.as_ref());
                            if active {
                                active_world_rect = Some(resp.rect);
                                active_world_key = transition::hash_u64(&world.name);
                            }
                            if resp.clicked() {
                                chosen_world = Some(world.name.clone());
                            }
                        }
                        if let Some(target) = active_world_rect {
                            let pill = motion::spring_rect_on_key(
                                ui.ctx(),
                                egui::Id::unique("cairn_worlds_active_pill"),
                                active_world_key,
                                target,
                            );
                            ui.painter().set(
                                world_bg_slot,
                                egui::epaint::RectShape::filled(pill, motion::R, t::wash()),
                            );
                            ui.painter()
                                .set(world_bar_slot, active_accent_bar_shape(pill));
                        }
                        if worlds.is_empty() {
                            ui.add_space(16.0);
                            let text = if self.worlds.scan.is_some() {
                                "读取中…"
                            } else {
                                "还没有存档"
                            };
                            ui.label(egui::RichText::new(text).size(13.0).color(t::sub()));
                        } else {
                            ui.add_space(8.0);
                            ui.label(
                                egui::RichText::new("拖世界文件夹或 zip 进来导入")
                                    .size(12.5)
                                    .color(t::dim()),
                            );
                        }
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

        let mut open_shots: Option<String> = None;
        let mut enter_world: Option<String> = None;
        let can_enter = self.quick_play_ok(&row);
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(egui::Color32::TRANSPARENT)
                    .inner_margin(egui::Margin::symmetric(24, 20)),
            )
            .show(ui, |ui| {
                let stage_rect = ui.available_rect_before_wrap();
                let world_idx = self
                    .worlds
                    .selected
                    .as_deref()
                    .and_then(|name| self.worlds.list.iter().position(|w| w.name == name))
                    .unwrap_or(0) as u64;
                let world_key = (world_idx << 32)
                    | (self
                        .worlds
                        .selected
                        .as_deref()
                        .map_or(0, |name| transition::hash_u64(&name))
                        & 0xFFFF_FFFF);
                transition::run_region(
                    ui,
                    egui::Id::unique("cairn_world_detail_stage"),
                    world_key,
                    stage_rect,
                    |from, to| {
                        let sign = if (to >> 32) >= (from >> 32) {
                            1.0
                        } else {
                            -1.0
                        };
                        (egui::vec2(0.0, sign), transition::Spec::SUB_PANE)
                    },
                    |ui| {
                        if self.worlds.list.is_empty() && self.worlds.scan.is_some() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(90.0);
                                busy_spinner(ui);
                            });
                            return;
                        }
                        if self.worlds.list.is_empty() {
                            ui.vertical_centered(|ui| {
                                ui.add_space(54.0);
                                egui::Frame::new()
                                    .fill(t::surface())
                                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                                    .corner_radius(motion::R)
                                    .inner_margin(egui::Margin::symmetric(30, 28))
                                    .show(ui, |ui| {
                                        ui.set_width(360.0);
                                        ui.label(
                                            egui::RichText::new("这个版本还没有存档")
                                                .size(15.0)
                                                .family(bold_family()),
                                        );
                                        ui.add_space(6.0);
                                        ui.label(
                                            egui::RichText::new(
                                                "进游戏建一个世界，或者把世界文件夹、zip 拖进来。",
                                            )
                                            .size(13.0)
                                            .color(t::sub()),
                                        );
                                        ui.add_space(16.0);
                                        if primary_wide(ui, "打开游戏目录", true, 180.0) {
                                            open_dir = Some(game_dir.clone());
                                        }
                                        ui.add_space(4.0);
                                        if action_link(ui, "刷新").clicked() {
                                            reload = true;
                                        }
                                    });
                            });
                            return;
                        }
                        let Some(world) = self.worlds.selected.clone() else {
                            ui.vertical_centered(|ui| {
                                ui.add_space(90.0);
                                ui.label(
                                    egui::RichText::new("选择左边的世界查看快照")
                                        .size(13.0)
                                        .color(t::sub()),
                                );
                            });
                            return;
                        };
                        let snapshots = self
                            .worlds
                            .snapshots
                            .get(&world)
                            .cloned()
                            .unwrap_or_default();
                        ui.horizontal(|ui| {
                            ui.add_space(12.0);
                            ui.vertical(|ui| {
                                ui.label(
                                    egui::RichText::new("快照")
                                        .size(24.0)
                                        .family(display_family())
                                        .color(t::ink()),
                                );
                            });
                            ui.add_space(4.0);
                            ui.label(
                                egui::RichText::new(format!("{} 份", snapshots.len()))
                                    .size(13.0)
                                    .color(t::dim()),
                            );
                            // 这个世界里截过的图：数字就是入口，点了去截图页看这一本相簿。
                            let shot_count = self.gallery.shots.as_ref().map_or(0, |shots| {
                                shots
                                    .list
                                    .iter()
                                    .filter(|shot| {
                                        shot.game_dir == game_dir
                                            && shot.meta.world.as_deref() == Some(world.as_str())
                                    })
                                    .count()
                            });
                            if shot_count > 0 {
                                ui.add_space(8.0);
                                if action_link(ui, &format!("{shot_count} 张截图 ›")).clicked()
                                {
                                    open_shots = Some(world.clone());
                                }
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    // 能直接进世界的版本（1.20 起）：仅在该具体世界被占用时禁用。
                                    if can_enter {
                                        let occupied_by = self.world_running_by(&game_dir, &world);
                                        let block = occupied_by
                                            .as_ref()
                                            .map(|who| {
                                                format!(
                                                    "「{who}」正在游玩「{world}」，如需联机请先启动到主菜单再进局域网"
                                                )
                                            })
                                            .or_else(|| self.launch_block(&row));
                                        let response = ui.add_enabled_ui(block.is_none(), |ui| {
                                            motion::primary_sized_glyph(
                                                ui,
                                                "进入",
                                                block.is_none(),
                                                84.0,
                                                32.0,
                                                13.0,
                                                motion::PrimaryGlyph::Play,
                                            )
                                        });
                                        match block {
                                            Some(reason) => {
                                                response.response.on_disabled_hover_text(reason);
                                            }
                                            None if response.inner => {
                                                enter_world = Some(world.clone())
                                            }
                                            None => {}
                                        }
                                    }
                                    if motion::secondary_sized(
                                        ui,
                                        "立即快照",
                                        !self.worlds.busy,
                                        92.0,
                                        32.0,
                                        13.0,
                                    )
                                    .clicked()
                                    {
                                        new_snapshot = Some(world.clone());
                                    }
                                    if self.worlds.confirm.as_deref() == Some(world.as_str()) {
                                        if motion::secondary_sized(
                                            ui, "取消", true, 64.0, 32.0, 12.5,
                                        )
                                        .clicked()
                                        {
                                            self.worlds.confirm = None;
                                        }
                                        if ui
                                            .add_enabled_ui(!self.worlds.busy, |ui| {
                                                danger_button(ui, "确认删除世界", 112.0, 32.0)
                                            })
                                            .inner
                                            .on_disabled_hover_text("正在处理快照，完成后再删除")
                                            .clicked()
                                        {
                                            delete_world = Some((world.clone(), false));
                                        }
                                    } else if self.worlds.delete_failed.as_deref()
                                        == Some(world.as_str())
                                    {
                                        if motion::secondary_sized(
                                            ui, "取消", true, 64.0, 32.0, 12.5,
                                        )
                                        .clicked()
                                        {
                                            self.worlds.delete_failed = None;
                                        }
                                        if ui
                                            .add_enabled_ui(!self.worlds.busy, |ui| {
                                                danger_button(ui, "直接删除", 92.0, 32.0)
                                            })
                                            .inner
                                            .on_hover_text("找不回来")
                                            .on_disabled_hover_text("正在处理快照，完成后再删除")
                                            .clicked()
                                        {
                                            delete_world = Some((world.clone(), true));
                                        }
                                    } else if ui
                                        .add_enabled_ui(!self.worlds.busy, |ui| {
                                            ghost_button(ui, "删除世界")
                                        })
                                        .inner
                                        .on_disabled_hover_text("正在处理快照，完成后再删除")
                                        .clicked()
                                    {
                                        self.worlds.confirm = Some(world.clone());
                                    }
                                },
                            );
                        });
                        ui.add_space(10.0);
                        egui::ScrollArea::vertical()
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                if snapshots.is_empty() {
                                    let (objects, bytes) = self.worlds.repo;
                                    if saves_empty_card(
                                        ui,
                                        objects,
                                        bytes,
                                        self.worlds.backup.enabled,
                                        self.worlds.backup.interval_minutes,
                                        self.worlds.backup.keep,
                                    ) {
                                        new_snapshot = Some(world.clone());
                                    }
                                }
                                if !snapshots.is_empty() {
                                    let snap_card = egui::Frame::new()
                                        .fill(t::surface())
                                        .stroke(egui::Stroke::new(1.0, t::hairline()))
                                        .corner_radius(motion::R_CARD)
                                        .inner_margin(egui::Margin::symmetric(8, 6))
                                        .show(ui, |ui| {
                                            ui.spacing_mut().item_spacing.y = 0.0;
                                            for (index, snapshot) in snapshots.iter().enumerate() {
                                                let confirming =
                                                    self.worlds.confirm_backup.as_deref()
                                                        == Some(snapshot.id.as_str());
                                                let action = snapshot_row(
                                                    ui,
                                                    snapshot,
                                                    confirming,
                                                    index == 0,
                                                    index + 1 == snapshots.len(),
                                                    self.worlds.busy,
                                                );
                                                if action.restore {
                                                    restore =
                                                        Some((world.clone(), snapshot.id.clone()));
                                                }
                                                if action.chunks {
                                                    chunks =
                                                        Some((world.clone(), snapshot.clone()));
                                                }
                                                if action.ask_delete {
                                                    self.worlds.confirm_backup =
                                                        Some(snapshot.id.clone());
                                                }
                                                if action.cancel_delete {
                                                    self.worlds.confirm_backup = None;
                                                }
                                                if action.delete {
                                                    delete_snapshot =
                                                        Some((world.clone(), snapshot.id.clone()));
                                                }
                                            }
                                        })
                                        .response;
                                    motion::rim_top(ui.painter(), snap_card.rect, motion::R_CARD);
                                }
                            });
                    },
                );
            });

        if let Some(dir) = open_dir {
            open_folder(&dir);
        }
        if let Some(world) = enter_world {
            self.launch_row(&row, Some(launch::QuickPlay::World(world)));
        }
        if reload {
            self.reload_saves();
        }
        if let Some(world) = chosen_world {
            self.worlds.selected = Some(world);
            self.worlds.confirm = None;
            self.worlds.confirm_backup = None;
            self.worlds.delete_failed = None;
        }
        if (new_snapshot.is_some() || restore.is_some() || delete_world.is_some() || backup_all)
            && let Some(reason) =
                self.write_block(self.worlds.row.as_ref().map(|row| row.id.as_str()))
        {
            self.worlds.notice = None;
            self.worlds.error = Some(if reason.starts_with("游戏") {
                "游戏正在使用这些世界，退出游戏后再备份或恢复".into()
            } else {
                reason.into()
            });
            new_snapshot = None;
            restore = None;
            delete_world = None;
            backup_all = false;
        }
        // 按钮在忙时已经点不了；确认删除那一步是在忙之前点开的，这里再拦一次。
        if self.worlds.busy {
            backup_all = false;
            delete_world = None;
            delete_snapshot = None;
        }
        if let Some(world) = new_snapshot {
            self.start_snapshot(world);
        }
        if let Some((world, id)) = restore {
            self.start_restore(world, id);
        }
        if let Some((world, snapshot)) = chunks {
            self.open_chunk_rollback(&world, &snapshot);
        }
        if let Some((world, permanent)) = delete_world {
            self.start_delete_world(world, permanent);
        }
        if let Some((world, id)) = delete_snapshot {
            self.start_delete_snapshot(world, id);
        }
        if backup_all {
            let dir = game_dir.clone();
            let keep = self.worlds.backup.keep;
            match launch::acquire_row_write_leases(&self.root, &row.profile, &dir) {
                Ok(Some(lease)) => {
                    self.run_saves_task(false, move || {
                        let _lease = lease;
                        Msg::SavesDone(backup_report("备份完成", snapshots::backup_all(&dir, keep)))
                    });
                }
                Ok(None) => {
                    self.worlds.error = Some("游戏正在使用这些世界，退出游戏后再备份".into());
                }
                Err(e) => {
                    self.worlds.error = Some(format!("无法锁定版本目录：{e}"));
                }
            }
        }
        if prune && self.worlds.busy {
            self.worlds.error = Some("正在做快照，完成后再清理".into());
        } else if prune {
            let dir = game_dir.clone();
            let lease = match launch::acquire_row_write_leases(&self.root, &row.profile, &dir) {
                Ok(Some(guard)) => guard,
                Ok(None) => {
                    self.worlds.error = Some("游戏正在使用这个版本，退出游戏后再清理".into());
                    return;
                }
                Err(e) => {
                    self.worlds.error = Some(format!("无法锁定版本目录：{e}"));
                    return;
                }
            };
            let keep = self.worlds.backup.keep;
            self.worlds.busy = true;
            self.worlds.auto_backup_running = false;
            self.worlds.notice = None;
            self.worlds.error = None;
            let (tx, rx) = mpsc::channel();
            self.worlds.rx = Some(rx);
            let ctx = ui.ctx().clone();
            std::thread::spawn(move || {
                let _lease = lease;
                let result = snapshots::prune(&dir, keep)
                    .map(|(removed, deleted)| {
                        format!("清理了 {removed} 份旧快照、{deleted} 个无用块")
                    })
                    .map_err(|e| e.to_string());
                let _ = tx.send(Msg::SavesDone(result));
                ctx.request_repaint();
            });
        }
        if let Some(row) = wanted_row {
            self.selected = Some(row.id.clone());
            self.open_saves(row);
        }
    }
}

/// 懒加载并按路径缓存世界的 `icon.png`（游戏真实资源，只在首次读取磁盘，零重复 IO）。
fn world_icon_texture(
    ctx: &egui::Context,
    game_dir: &std::path::Path,
    world_name: &str,
) -> Option<egui::TextureHandle> {
    let path = game_dir.join("saves").join(world_name).join("icon.png");
    let cache_id = egui::Id::unique(("cairn_world_icon", &path));
    if let Some(cached) = ctx.data(|d| d.get_temp::<Option<egui::TextureHandle>>(cache_id)) {
        return cached;
    }
    let loaded = std::fs::read(&path)
        .ok()
        .and_then(|bytes| image::load_from_memory(&bytes).ok())
        .map(|img| {
            let rgba = img.to_rgba8();
            let size = [rgba.width() as usize, rgba.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
            ctx.load_texture(
                format!("world-icon:{}", path.display()),
                color,
                egui::TextureOptions::LINEAR,
            )
        });
    ctx.data_mut(|d| d.insert_temp(cache_id, loaded.clone()));
    loaded
}

pub(crate) fn save_world_row(
    ui: &mut egui::Ui,
    world: &saves::World,
    snapshots: usize,
    active: bool,
    icon: Option<&egui::TextureHandle>,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 58.0), egui::Sense::click());
    if !active {
        list_row_fill(ui, rect, false, &response);
    }
    let icon_rect = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        egui::vec2(32.0, 32.0),
    );
    if let Some(tex) = icon {
        ui.painter().add(
            egui::epaint::RectShape::filled(icon_rect, 6, egui::Color32::WHITE).with_texture(
                tex.id(),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
            ),
        );
        ui.painter().rect_stroke(
            icon_rect,
            6,
            egui::Stroke::new(1.0, t::hairline()),
            egui::StrokeKind::Inside,
        );
    } else {
        ui.painter().rect(
            icon_rect,
            6,
            if active { t::surface() } else { t::elevated() },
            egui::Stroke::new(1.0, t::hairline()),
            egui::StrokeKind::Inside,
        );
        mini_glyph(
            ui.painter(),
            icon_rect.center(),
            MiniGlyph::World,
            if active { t::accent() } else { t::dim() },
        );
    }
    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 54.0, rect.top() + 8.0),
        egui::pos2(rect.right() - 10.0, rect.bottom() - 8.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.add(
            egui::Label::new(
                egui::RichText::new(&world.name)
                    .size(14.0)
                    .family(if active {
                        bold_family()
                    } else {
                        egui::FontFamily::Proportional
                    }),
            )
            .truncate(),
        );
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!(
                    "{} · {} · {} 份快照",
                    human_size(world.size),
                    human_age(world.modified),
                    snapshots
                ))
                .size(12.5)
                .color(t::sub()),
            )
            .truncate(),
        );
    });
    response
}

#[derive(Default)]
pub(crate) struct SnapshotAction {
    pub(crate) restore: bool,
    pub(crate) chunks: bool,
    pub(crate) ask_delete: bool,
    pub(crate) cancel_delete: bool,
    pub(crate) delete: bool,
}

pub(crate) fn snapshot_row(
    ui: &mut egui::Ui,
    snapshot: &snapshots::Snapshot,
    confirming: bool,
    newest: bool,
    last: bool,
    busy: bool,
) -> SnapshotAction {
    let mut action = SnapshotAction::default();
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), 56.0), egui::Sense::hover());
    let hover = motion::hover_amount(ui, response.id.with("snap_row_h"), response.hovered());
    if hover > 0.0 {
        ui.painter()
            .rect_filled(rect, motion::R, t::tint(t::wash(), 0.78 * hover));
    }
    // 时间线轨道 + 节点圆点
    let node_x = rect.left() + 18.0;
    let node_y = rect.center().y;
    let line_stroke = egui::Stroke::new(1.0, t::hairline());
    if !newest {
        ui.painter().line_segment(
            [
                egui::pos2(node_x, rect.top()),
                egui::pos2(node_x, node_y - 6.0),
            ],
            line_stroke,
        );
    }
    if !last {
        ui.painter().line_segment(
            [
                egui::pos2(node_x, node_y + 6.0),
                egui::pos2(node_x, rect.bottom()),
            ],
            line_stroke,
        );
    }
    if newest {
        ui.painter()
            .circle_filled(egui::pos2(node_x, node_y), 7.0, t::tint(t::accent(), 0.18));
        ui.painter()
            .circle_filled(egui::pos2(node_x, node_y), 3.8, t::accent());
    } else {
        ui.painter().circle(
            egui::pos2(node_x, node_y),
            3.5,
            t::surface(),
            egui::Stroke::new(1.5, t::control()),
        );
    }
    let inner = egui::Rect::from_min_max(
        egui::pos2(rect.left() + 34.0, rect.top() + 7.0),
        egui::pos2(rect.right() - 12.0, rect.bottom() - 7.0),
    );
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    child.vertical(|ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(
                egui::RichText::new(human_age(snapshot.created_at))
                    .size(13.5)
                    .family(bold_family()),
            );
            if newest {
                tag_pill(ui, "最新", t::accent(), t::tint(t::accent(), 0.14));
            }
        });
        ui.label(
            egui::RichText::new(match &snapshot.note {
                Some(note) => format!("{note} · {}", human_size(snapshot.bytes)),
                None => format!(
                    "{} 个文件 · {}",
                    snapshot.files.len(),
                    human_size(snapshot.bytes)
                ),
            })
            .size(12.5)
            .color(t::sub()),
        );
    });
    child.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        // 快照、恢复、清理在后台跑时，删除和回档要等仓库锁：先不让点，免得界面卡住。
        if busy {
            ui.disable();
        }
        if confirming {
            if danger_tiny(ui, "确认删除").clicked() {
                action.delete = true;
            }
            if tiny_button(ui, "取消").clicked() {
                action.cancel_delete = true;
            }
        } else {
            if tiny_button(ui, "删除").clicked() {
                action.ask_delete = true;
            }
            if small_accent(ui, "恢复").clicked() {
                action.restore = true;
            }
            if tiny_button(ui, "回档区块").clicked() {
                action.chunks = true;
            }
        }
    });
    if !last {
        ui.painter().line_segment(
            [
                egui::pos2(rect.left() + 34.0, rect.bottom()),
                egui::pos2(rect.right() - 12.0, rect.bottom()),
            ],
            egui::Stroke::new(1.0, t::hairline()),
        );
    }
    action
}

pub(crate) fn saves_empty_card(
    ui: &mut egui::Ui,
    objects: usize,
    bytes: u64,
    auto: bool,
    interval: u64,
    keep: usize,
) -> bool {
    let mut create = false;
    ui.add_space(56.0);
    egui::Frame::new()
        .fill(t::surface())
        .stroke(egui::Stroke::new(1.0, t::hairline()))
        .corner_radius(motion::R)
        .inner_margin(egui::Margin::symmetric(22, 20))
        .show(ui, |ui| {
            let width = (ui.available_width() - 4.0).max(280.0);
            ui.set_width(width);
            let left = |ui: &mut egui::Ui| -> bool {
                ui.label(
                    egui::RichText::new("还没有快照")
                        .size(15.0)
                        .family(bold_family()),
                );
                ui.add_space(4.0);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new("按区块增量保存，占用空间小")
                            .size(13.0)
                            .color(t::sub()),
                    )
                    .wrap(),
                );
                ui.add_space(12.0);
                primary_wide(ui, "立即快照", true, 132.0)
            };
            let repo = |ui: &mut egui::Ui| {
                ui.label(egui::RichText::new("仓库").size(13.0).color(t::sub()));
                ui.add_space(3.0);
                ui.label(egui::RichText::new(human_size(bytes)).size(13.0));
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new(format!("{objects} 个数据块 · backups/"))
                        .size(13.0)
                        .color(t::sub()),
                );
            };
            let policy = |ui: &mut egui::Ui| {
                ui.label(egui::RichText::new("备份策略").size(13.0).color(t::sub()));
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new(if auto {
                        "自动备份已开启"
                    } else {
                        "自动备份已关闭"
                    })
                    .size(13.0),
                );
                ui.add_space(3.0);
                ui.label(
                    egui::RichText::new(format!("每 {interval} 分钟 · 保留 {keep} 份"))
                        .size(13.0)
                        .color(t::sub()),
                );
            };
            if width >= 700.0 {
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(320.0, 1.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.set_width(320.0);
                            create = left(ui);
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(200.0, 1.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_width(200.0);
                                policy(ui);
                            },
                        );
                        ui.add_space(22.0);
                        ui.allocate_ui_with_layout(
                            egui::vec2(160.0, 1.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_width(160.0);
                                repo(ui);
                            },
                        );
                    });
                });
            } else {
                create = left(ui);
                ui.add_space(12.0);
                ui.separator();
                ui.add_space(10.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        egui::vec2(160.0, 1.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.set_width(160.0);
                            repo(ui);
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                        ui.allocate_ui_with_layout(
                            egui::vec2(220.0, 1.0),
                            egui::Layout::top_down(egui::Align::LEFT),
                            |ui| {
                                ui.set_width(220.0);
                                policy(ui);
                            },
                        );
                    });
                });
            }
        });
    create
}

/// 存档页：世界、快照和自动备份。
/// 存档页要显示的东西。
pub(crate) struct SaveScan {
    list: Vec<saves::World>,
    snapshots: HashMap<String, Vec<snapshots::Snapshot>>,
    /// 快照仓库的对象数和占用。
    repo: (usize, u64),
}

fn scan_saves(dir: &std::path::Path) -> std::result::Result<SaveScan, String> {
    let list = saves::worlds(dir).map_err(|e| e.to_string())?;
    let snapshots = list
        .iter()
        .map(|world| {
            let items = snapshots::list(dir, &world.name).unwrap_or_default();
            (world.name.clone(), items)
        })
        .collect();
    Ok(SaveScan {
        list,
        snapshots,
        repo: snapshots::repo_stats(dir),
    })
}

/// 一批快照做完给玩家看的话。有没做成的算出错。
fn backup_report(title: &str, batch: snapshots::Batch) -> std::result::Result<String, String> {
    if batch.failed.is_empty() {
        return Ok(match batch.done {
            0 => "没有可备份的世界".to_string(),
            done => format!("{title}：{done} 个世界"),
        });
    }
    let mut shown = batch.failed.iter().take(3).cloned().collect::<Vec<_>>();
    if batch.failed.len() > shown.len() {
        shown.push("…".into());
    }
    Err(format!(
        "快照成功 {} 个，失败 {} 项：{}",
        batch.done,
        batch.failed.len(),
        shown.join("；")
    ))
}

pub(crate) struct WorldsState {
    pub(crate) row: Option<Row>,
    pub(crate) selected: Option<String>,
    pub(crate) list: Vec<saves::World>,
    pub(crate) confirm: Option<String>,
    pub(crate) confirm_backup: Option<String>,
    pub(crate) snapshots: HashMap<String, Vec<snapshots::Snapshot>>,
    pub(crate) repo: (usize, u64),
    /// 正在后台读存档。
    pub(crate) scan: Option<mpsc::Receiver<std::result::Result<SaveScan, String>>>,
    /// 这个世界没能进回收站，正在问要不要直接删。
    pub(crate) delete_failed: Option<String>,
    pub(crate) rx: Option<mpsc::Receiver<Msg>>,
    pub(crate) busy: bool,
    pub(crate) notice: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) backup: snapshots::Config,
    pub(crate) auto_backup_running: bool,
    pub(crate) pending_backup_rows: VecDeque<String>,
    pub(crate) backup_retry_after: Option<Instant>,
    pub(crate) backup_in_flight_row: Option<String>,
    pub(crate) backup_failures: HashMap<String, u8>,
    pub(crate) global_backup_next_at: Option<Instant>,
    pub(crate) global_backup_failures: u8,
}
