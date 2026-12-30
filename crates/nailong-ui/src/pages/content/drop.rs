//! 拖放导入：按内容识别拖进来的文件（Mod、资源包、光影、整合包、世界），整批一个恢复点。

use crate::prelude::*;

/// 拖进来的一个文件和它的类别。
type DropItem = (PathBuf, mods::ContentKind);

impl App {
    /// 拖进来的内容装到哪：在内容页就是上面选的目标，其他页面是当前版本。
    pub(crate) fn drop_target(&self) -> Option<(Row, PathBuf)> {
        if self.page == Page::Content {
            return self.content.row.clone().zip(self.content.game_dir.clone());
        }
        let row = self.selected_row()?;
        let dir = row.game_dir.clone();
        Some((row, dir))
    }

    /// 拖进来的世界放进哪个版本：在存档页是上面选的版本，其他页面是当前版本。
    pub(crate) fn world_target(&self) -> Option<Row> {
        if self.page == Page::Worlds
            && let Some(row) = &self.worlds.row
        {
            return Some(row.clone());
        }
        self.selected_row()
    }

    /// 收到拖进来的文件：世界进存档，其余按内容或整合包处理。
    pub(crate) fn handle_drop(&mut self, paths: &[PathBuf]) {
        let mut plan = self.plan_drop(paths);
        let worlds = std::mem::take(&mut plan.worlds);
        let rest = !plan.items.is_empty() || !plan.packs.is_empty() || !plan.unknown.is_empty();
        if !worlds.is_empty() {
            self.import_worlds(worlds);
        }
        if rest || paths.is_empty() {
            self.import_dropped(plan);
        }
    }

    /// 把拖进来的文件（或文件夹里的文件）分成内容、整合包、世界和认不出的。
    pub(crate) fn plan_drop(&self, paths: &[PathBuf]) -> DropPlan {
        let mut files = Vec::new();
        let mut worlds = Vec::new();
        for path in paths {
            if path.is_dir() {
                // 世界文件夹，或者装着几个世界的 saves 文件夹。
                if saves::is_world(path) {
                    worlds.push(path.clone());
                    continue;
                }
                let mut inner_worlds: Vec<PathBuf> = std::fs::read_dir(path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|p| p.is_dir() && p.join("level.dat").is_file())
                    .collect();
                if !inner_worlds.is_empty() {
                    inner_worlds.sort();
                    worlds.extend(inner_worlds);
                    continue;
                }
                let mut inside: Vec<PathBuf> = std::fs::read_dir(path)
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|entry| entry.path())
                    .filter(|p| {
                        p.is_file() && installed::classify(p) != installed::Dropped::Unknown
                    })
                    .collect();
                inside.sort();
                files.extend(inside);
            } else {
                files.push(path.clone());
            }
        }
        // 在资源包、光影页拖进不认识的 zip，就按当前页的类别装。
        let page_kind = (self.page == Page::Content && self.content.kind != mods::ContentKind::Mod)
            .then_some(self.content.kind);
        let mut plan = DropPlan {
            target: self.drop_target(),
            worlds,
            ..Default::default()
        };
        for file in files {
            match installed::classify(&file) {
                installed::Dropped::Content(kind) => plan.items.push((file, kind)),
                installed::Dropped::Modpack => plan.packs.push(file),
                // 认不出的 zip：里面有 level.dat 就是世界；在资源包、光影页按当前页处理。
                installed::Dropped::Archive if saves::is_world(&file) => plan.worlds.push(file),
                installed::Dropped::Archive => match page_kind {
                    Some(kind) => plan.items.push((file, kind)),
                    None => plan.unknown.push(file),
                },
                installed::Dropped::Unknown => plan.unknown.push(file),
            }
        }
        plan
    }

    /// 悬停时的一句话：会装进哪、装几个；不能装时说为什么。
    pub(crate) fn describe_drop(&self, plan: &DropPlan) -> (String, bool) {
        if !plan.worlds.is_empty() && plan.items.is_empty() && plan.packs.is_empty() {
            let Some(row) = self.world_target() else {
                return ("先装一个版本：世界要放进某个版本里".into(), false);
            };
            if self.is_running(&row.id)
                || launch::has_active_row_lease_for(&self.root, &row.profile, &row.game_dir)
            {
                return ("游戏正在使用这个版本，退出游戏后再导入".into(), false);
            }
            if self.worlds.busy {
                return ("正在处理存档，完成后再试".into(), false);
            }
            return (
                format!(
                    "松开导入 {} 个世界 → {}",
                    plan.worlds.len(),
                    short_text(&row.id, 24)
                ),
                true,
            );
        }
        if plan.items.is_empty() {
            return match (plan.packs.len(), plan.unknown.len()) {
                (1, 0) => ("松开导入整合包，自动装好加载器".into(), self.busy.is_none()),
                (0, _) => (
                    "认不出这些文件：支持 Mod .jar、资源包和光影 .zip、整合包 .mrpack、世界".into(),
                    false,
                ),
                _ => ("整合包一次拖一个".into(), false),
            };
        }
        let Some((row, _)) = &plan.target else {
            return ("先选一个版本：内容只会装进当前版本".into(), false);
        };
        if let Some(reason) = self.write_block(Some(&row.id)) {
            return (reason.into(), false);
        }
        if plan
            .items
            .iter()
            .any(|(_, kind)| *kind == mods::ContentKind::Mod)
            && mod_loader(row.loader).is_none()
        {
            return (
                format!("「{}」是原版，不能装 Mod", short_text(&row.label, 20)),
                false,
            );
        }
        let mut extra = String::new();
        if !plan.packs.is_empty() || !plan.unknown.is_empty() {
            extra = format!(
                "（另有 {} 个不是内容，会跳过）",
                plan.packs.len() + plan.unknown.len()
            );
        }
        (
            format!(
                "松开导入 {} → {}{extra}",
                count_kinds(plan.items.iter().map(|(_, kind)| *kind)),
                short_text(&row.label, 24)
            ),
            true,
        )
    }

    /// 导入一批拖进来或选中的文件：整批只留一个恢复点，已经装过的跳过。
    /// 建恢复点要读整个 mods/config，可能要几秒，放到后台做，界面不卡。
    pub(crate) fn import_dropped(&mut self, plan: DropPlan) {
        let on_content = self.page == Page::Content;
        let mut skipped: Vec<String> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        // 要真正导入的：版本、游戏目录、还没装过的文件。
        let mut work: Option<(Row, PathBuf, Vec<DropItem>)> = None;
        if !plan.items.is_empty() {
            let (reason, ok) = self.describe_drop(&DropPlan {
                target: plan.target.clone(),
                items: plan.items.clone(),
                ..Default::default()
            });
            match (&plan.target, ok) {
                (Some((row, game_dir)), true) => {
                    let fresh: Vec<DropItem> = plan
                        .items
                        .iter()
                        .filter(|(path, kind)| {
                            let file = path
                                .file_name()
                                .map(|f| f.to_string_lossy().to_string())
                                .unwrap_or_default();
                            let known = installed::contains(game_dir, *kind, &file);
                            if known {
                                skipped.push(file);
                            }
                            !known
                        })
                        .cloned()
                        .collect();
                    if !fresh.is_empty() {
                        work = Some((row.clone(), game_dir.clone(), fresh));
                    }
                }
                _ => problems.push(reason),
            }
        }
        let lone_pack = plan.items.is_empty() && plan.unknown.is_empty() && plan.packs.len() == 1;
        if !plan.unknown.is_empty() {
            let shown = plan
                .unknown
                .iter()
                .take(2)
                .filter_map(|p| p.file_name().map(|f| f.to_string_lossy().to_string()))
                .collect::<Vec<_>>()
                .join("、");
            problems.push(format!(
                "认不出 {shown}{}：支持 Mod .jar、资源包和光影 .zip、整合包 .mrpack",
                if plan.unknown.len() > 2 { " 等" } else { "" }
            ));
        }
        if !plan.packs.is_empty() && !lone_pack {
            problems.push("整合包要单独拖进来，一次一个".into());
        }
        if lone_pack {
            if self.busy.is_none() {
                self.start_modpack(plan.packs[0].clone());
            } else {
                self.error = Some(self.busy_reason().into());
            }
            return;
        }
        let Some((row, game_dir, fresh)) = work else {
            // 没有要真正导入的：直接告诉玩家跳过了什么、哪里不对。
            self.finish_content(ContentDone {
                on_content,
                skipped,
                problems,
                ..Default::default()
            });
            return;
        };
        if self.busy.is_some() {
            let reason = self.busy_reason().to_string();
            self.finish_content(ContentDone {
                on_content,
                problems: vec![reason],
                ..Default::default()
            });
            return;
        }
        let lease = match launch::acquire_row_write_leases(&self.root, &row.profile, &game_dir) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                self.finish_content(ContentDone {
                    on_content,
                    problems: vec!["游戏正在使用这个版本，退出游戏后再导入".into()],
                    ..Default::default()
                });
                return;
            }
            Err(e) => {
                self.finish_content(ContentDone {
                    on_content,
                    problems: vec![format!("无法锁定版本目录：{e}")],
                    ..Default::default()
                });
                return;
            }
        };
        let loader = loader_state_files(&self.root, &row, &game_dir);
        let count = fresh.len();
        let token = cancel::reset();
        self.cancel_requested = false;
        self.busy = Some(Task::Files);
        self.busy_row = Some(row.id.clone());
        self.activity = Some(Activity::new(format!("导入 {count} 个文件"), "创建恢复点"));
        let working = format!("正在导入 {count} 个文件…");
        if on_content {
            self.content.notice = Some(working);
            self.content.error = None;
        } else {
            self.notice = Some(working);
            self.error = None;
        }
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        cancel::spawn(token, move || {
            let _lease = lease;
            let mut done = ContentDone {
                on_content,
                skipped,
                problems,
                ..Default::default()
            };
            match rollback::backup_extra(&game_dir, "导入内容前", &loader) {
                Err(e) => done.problems.push(format!("无法创建恢复点: {e}")),
                Ok(_) => {
                    for (index, (path, kind)) in fresh.iter().enumerate() {
                        let _ = tx.send(Msg::Progress(Progress {
                            stage: "复制文件".into(),
                            files_done: index as u64,
                            files_total: count as u64,
                            bytes_done: index as u64,
                            bytes_total: count as u64,
                            indeterminate: false,
                            current: path.file_name().map(|f| f.to_string_lossy().to_string()),
                            source: None,
                        }));
                        match installed::import_local(&game_dir, *kind, path) {
                            Ok(entry) => {
                                done.recent.push(entry.file.clone());
                                done.names.push(entry.name);
                                done.kinds.push(*kind);
                            }
                            Err(e) => done.problems.push(e.to_string()),
                        }
                    }
                }
            }
            let _ = tx.send(Msg::ContentDone(done));
        });
    }

    /// 把世界（文件夹或 zip）导入存档，不覆盖已有的。大世界要复制一阵，放到后台做；
    /// 做完跳到存档页，选中刚导入的那个。
    pub(crate) fn import_worlds(&mut self, sources: Vec<PathBuf>) {
        let Some(row) = self.world_target() else {
            self.error = Some("先装一个版本：世界要放进某个版本里".into());
            return;
        };
        if let Some(reason) = self.write_block(Some(&row.id)) {
            self.error = Some(reason.into());
            return;
        }
        if self.worlds.busy {
            self.error = Some("正在处理存档，完成后再试".into());
            return;
        }
        let lease = match launch::acquire_row_write_leases(&self.root, &row.profile, &row.game_dir)
        {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                self.error = Some("游戏正在使用这个版本，退出游戏后再导入".into());
                return;
            }
            Err(e) => {
                self.error = Some(format!("无法锁定版本目录：{e}"));
                return;
            }
        };
        self.worlds.busy = true;
        self.worlds.auto_backup_running = false;
        self.notice = Some(format!("正在导入 {} 个世界…", sources.len()));
        self.error = None;
        let game_dir = row.game_dir.clone();
        let row_id = row.id.clone();
        let (tx, rx) = mpsc::channel();
        self.worlds.rx = Some(rx);
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let _lease = lease;
            let mut names = Vec::new();
            let mut problems = Vec::new();
            for source in &sources {
                match saves::import_world(&game_dir, source) {
                    Ok(name) => names.push(name),
                    Err(e) => problems.push(e.to_string()),
                }
            }
            let _ = tx.send(Msg::WorldsImported {
                row_id,
                names,
                problems,
            });
            ctx.request_repaint();
        });
    }

    /// 后台导入或删除做完以后：写提示，刷新列表；导入的东西要看得见。
    pub(crate) fn finish_content(&mut self, done: ContentDone) {
        let mut notice = None;
        if !done.kinds.is_empty() {
            let mut text = format!(
                "已导入 {}：{}",
                count_kinds(done.kinds.iter().copied()),
                short_text(&done.names.join("、"), 60)
            );
            if !done.skipped.is_empty() {
                text.push_str(&format!("；{} 个已经装过，跳过", done.skipped.len()));
            }
            notice = Some(text);
        } else if let Some(removed) = &done.removed {
            notice = Some(removed.clone());
        } else if !done.skipped.is_empty() {
            notice = Some(format!(
                "{} 个文件已经装过，没有重复导入",
                done.skipped.len()
            ));
        }
        let error = (!done.problems.is_empty()).then(|| done.problems.join("；"));
        self.content.recent.extend(done.recent.iter().cloned());
        if done.on_content {
            self.content.notice = notice;
            self.content.error = error;
            if !done.kinds.is_empty() {
                // 新导入的要看得见：清掉筛选；全是另一类时切到那一类。
                self.content.status = StatusFilter::All;
                self.content.filter.clear();
                if let Some(&kind) = done.kinds.first()
                    && done.kinds.iter().all(|k| *k == kind)
                    && kind != self.content.kind
                {
                    self.content.kind = kind;
                }
            }
            if !done.kinds.is_empty() || done.removed.is_some() {
                self.content.delete_confirm = None;
                self.start_mods_scan();
            }
        } else {
            self.notice = notice;
            self.error = error;
        }
        if !done.kinds.is_empty() || done.removed.is_some() {
            self.home.cache = None;
            self.home.verified = None;
            self.play.tuning_cache.clear();
            self.version_cache = None;
        }
    }

    /// 文件管理器里改过内容目录、回到窗口时自动重扫。
    pub(crate) fn rescan_if_changed(&mut self) {
        if !(self.page == Page::Content && self.content.show_installed)
            || self.content.scan_rx.is_some()
        {
            return;
        }
        let Some(game_dir) = &self.content.game_dir else {
            return;
        };
        if content_signature(game_dir) != self.content.dir_sig {
            self.content.notice = None;
            self.start_mods_scan();
        }
    }

    /// 拖着文件经过窗口时，盖一层说明会装到哪。安装页有自己的拖放区，不盖。
    pub(crate) fn drop_overlay(&mut self, ui: &mut egui::Ui) {
        let hovered: Vec<PathBuf> = ui.ctx().input(|i| {
            i.raw
                .hovered_files
                .iter()
                .filter_map(|file| file.path.clone())
                .collect()
        });
        let dragging = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let active = dragging && self.page != Page::Install;
        let alpha = motion::animate_eased(
            ui.ctx(),
            egui::Id::unique("cairn_client_drop_overlay"),
            active,
            0.14,
        );
        if active {
            let stale = self
                .content
                .drop_preview
                .as_ref()
                .is_none_or(|(paths, _, _)| *paths != hovered);
            if stale {
                let (text, ok) = if hovered.is_empty() {
                    ("松开导入".to_string(), true)
                } else {
                    self.describe_drop(&self.plan_drop(&hovered))
                };
                self.content.drop_preview = Some((hovered, text, ok));
            }
        }
        if alpha <= 0.01 {
            if !active {
                self.content.drop_preview = None;
            }
            return;
        }
        let Some((_, text, ok)) = &self.content.drop_preview else {
            return;
        };
        let rect = ui.max_rect();
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, t::tint(t::bg(), 0.88 * alpha));
        let zone = rect.shrink(24.0);
        let color = if *ok { t::accent() } else { t::warn() };
        painter.rect_stroke(
            zone,
            motion::R,
            egui::Stroke::new(1.5, t::tint(color, 0.7 * alpha)),
            egui::StrokeKind::Inside,
        );
        painter.text(
            zone.center() - egui::vec2(0.0, 14.0),
            egui::Align2::CENTER_CENTER,
            if *ok {
                "松开导入"
            } else {
                "这里不能导入"
            },
            egui::FontId::new(22.0, display_family()),
            t::tint(t::ink(), alpha),
        );
        painter.text(
            zone.center() + egui::vec2(0.0, 18.0),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(14.0),
            t::tint(color, alpha),
        );
    }
}

/// 例如「3 个 Mod」「2 个 Mod、1 个资源包」。
pub(crate) fn count_kinds(kinds: impl Iterator<Item = mods::ContentKind>) -> String {
    let mut counts: Vec<(mods::ContentKind, usize)> = Vec::new();
    for kind in kinds {
        match counts.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, n)) => *n += 1,
            None => counts.push((kind, 1)),
        }
    }
    counts
        .iter()
        .map(|(kind, n)| {
            let label = kind.label();
            if label.is_ascii() {
                format!("{n} 个 {label}")
            } else {
                format!("{n} 个{label}")
            }
        })
        .collect::<Vec<_>>()
        .join("、")
}

/// 三个内容目录的文件名、大小和修改时间合成一个数，用来发现外面的改动。
pub(crate) fn content_signature(game_dir: &std::path::Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for kind in [
        mods::ContentKind::Mod,
        mods::ContentKind::ResourcePack,
        mods::ContentKind::Shader,
    ] {
        let mut items: Vec<(String, u64, u64)> = std::fs::read_dir(game_dir.join(kind.folder()))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs());
                Some((
                    entry.file_name().to_string_lossy().to_string(),
                    meta.len(),
                    modified,
                ))
            })
            .collect();
        items.sort();
        items.hash(&mut hasher);
    }
    hasher.finish()
}
