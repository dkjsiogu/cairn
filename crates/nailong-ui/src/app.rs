//! 应用的骨架：全部状态、启动时的初始化，以及每一帧的流程（收消息 → 快捷键 → 侧栏 → 页面 → 弹窗）。

use crate::prelude::*;

impl App {
    pub(crate) fn new(root: Root, ctx: &egui::Context) -> Self {
        let javas = java::find_all(&root);
        let java_ok = javas.iter().any(|j| j.major >= 21);
        let java_label = javas.iter().find(|j| j.major >= 21).map(|j| j.label());
        let backup_cfg = snapshots::load_config(&root);
        let prefs = UiPrefs::load(&root);
        let accounts = load_accounts(&root, &prefs.username);
        let (icon_jobs, icon_job_rx) = mpsc::channel::<(String, String)>();
        let (icon_done, icon_rx) = mpsc::channel::<(String, Option<Vec<u8>>)>();
        // 几个线程一起拉：一个慢的图标不挡住整页。失败也要回一声，不然它一直算“正在拉”，界面停不下重画。
        let icon_job_rx = std::sync::Arc::new(std::sync::Mutex::new(icon_job_rx));
        for _ in 0..6 {
            let jobs = icon_job_rx.clone();
            let done = icon_done.clone();
            let repaint = ctx.clone();
            std::thread::spawn(move || {
                loop {
                    let job = jobs.lock().map(|rx| rx.recv());
                    let Ok(Ok((key, url))) = job else {
                        break;
                    };
                    let bytes = mods::fetch_icon(&url).ok();
                    if done.send((key, bytes)).is_err() {
                        break;
                    }
                    repaint.request_repaint();
                }
            });
        }
        drop(icon_done);
        let mut app = Self {
            play: PlayState::new(&root),
            env: Env {
                javas,
                extra_javas: Vec::new(),
                java_ok,
                java_label,
                machine: tuning::Machine::detect(),
                bench: None,
            },
            home: HomeState::default(),
            selected: prefs.selected.clone(),
            prefs,
            ctx: ctx.clone(),
            install: InstallForm {
                catalog: None,
                catalog_loading: false,
                catalog_error: None,
                catalog_rx: None,
                mc: "1.21.1".into(),
                kind: LoaderKind::Fabric,
                fabric: "0.19.5".into(),
                neoforge: "21.1.209".into(),
                forge: "52.1.20".into(),
                name: String::new(),
                name_edited: false,
                repair_target: None,
            },
            export: Default::default(),
            pack_upgrade: Default::default(),
            data_dir: Default::default(),
            rollback: RollbackState {
                open: false,
                points: Vec::new(),
                busy: false,
                confirm: None,
                notice: None,
                error: None,
                rx: None,
            },
            login: LoginState::default(),
            worlds: WorldsState {
                row: None,
                selected: None,
                list: Vec::new(),
                confirm: None,
                confirm_backup: None,
                snapshots: HashMap::new(),
                repo: (0, 0),
                scan: None,
                delete_failed: None,
                rx: None,
                busy: false,
                notice: None,
                error: None,
                backup: backup_cfg,
                auto_backup_running: false,
                pending_backup_rows: VecDeque::new(),
                backup_retry_after: None,
                backup_in_flight_row: None,
                backup_failures: HashMap::new(),
                global_backup_next_at: None,
                global_backup_failures: 0,
            },
            content: ContentState {
                row: None,
                game_dir: None,
                query: String::new(),
                filter: String::new(),
                status: StatusFilter::All,
                recent: HashSet::new(),
                installed_dir: None,
                dir_sig: 0,
                delete_confirm: None,
                kind: mods::ContentKind::Mod,
                browse: Vec::new(),
                browse_loading: false,
                category: None,
                source_filter: None,
                mc: None,
                loader: None,
                chips_expanded: false,
                shelf: None,
                searching: false,
                quick: None,
                installed_keys: HashSet::new(),
                show_installed: false,
                installed_loading: false,
                installed: Vec::new(),
                updates_loading: false,
                updates: Vec::new(),
                results: Vec::new(),
                total: 0,
                offset: 0,
                warnings: Vec::new(),
                loading: false,
                selected: None,
                versions: Vec::new(),
                versions_loading: false,
                version: None,
                choices: Vec::new(),
                optional: BTreeSet::new(),
                deps_loading: false,
                notice: None,
                error: None,
                rx: None,
                scan_rx: None,
                icons: HashMap::new(),
                icons_pending: HashSet::new(),
                cf_categories: HashMap::new(),
                cf_loading: HashSet::new(),
                cf_rx: None,
                icon_jobs,
                icon_rx,
                focus_search: false,
                drop_preview: None,
                pending_update_check: false,
            },
            root,
            rows: Vec::new(),
            show_tuning: false,
            bench_confirm: false,
            launch_edit: None,
            page: Page::Home,
            palette: None,
            duplicate: None,
            chunks: None,
            notice_seen: None,
            delete_confirm: None,
            renaming: None,
            delete_failed: None,
            progress_open: false,
            progress_seen: None,
            cleanup: Default::default(),
            window_focused: true,
            sidebar_running_open: false,
            busy: None,
            busy_row: None,
            cancel_requested: false,
            activity: None,
            update: UpdateState::default(),
            error: None,
            notice: None,
            log: vec!["启动器已就绪".into()],
            log_view: None,
            gallery: Default::default(),
            accounts,
            show_settings: false,
            pending_install: None,
            version_cache: None,
            page_key: 255,
            version_query: String::new(),
            version_search_focus: false,
            settings_tab: Default::default(),
            pending_theme: None,
            rx: None,
        };
        app.play.versions = launchcfg::load_all(&app.root);
        app.refresh();
        app.env.bench = bench::load(&app.root);
        {
            // 0.35 给每个版本复制过一份测试实例，现在用不到了。
            let root = app.root.clone();
            std::thread::spawn(move || bench::cleanup_legacy(&root));
        }
        #[cfg(debug_assertions)]
        if let Ok(theme) = std::env::var("NAILONG_DEBUG_THEME") {
            app.prefs.theme = t::Preference::from_key(&theme);
        }
        // 调试钩子：跳过点击直接进下载中心，方便无头冒烟测试（仅 debug 构建）。
        #[cfg(debug_assertions)]
        if let Ok(id) = std::env::var("NAILONG_DEBUG_SELECT")
            && let Some(row) = app.rows.iter().find(|row| row.id.contains(&id))
        {
            app.selected = Some(row.id.clone());
        }
        #[cfg(debug_assertions)]
        if let Some(screen) = std::env::var_os("NAILONG_DEBUG_SCREEN") {
            let screen = screen.to_string_lossy().to_string();
            let row = app.selected_row().or_else(|| app.rows.first().cloned());
            match screen.as_str() {
                "install" => app.open_install(),
                "manage" => app.page = Page::Versions,
                "export" | "export-done" => {
                    if let Some(row) = &row {
                        app.open_export(row);
                        if screen == "export-done" {
                            app.export.result = Some(Ok(nailong_core::export::Report {
                                path: PathBuf::from(
                                    "/home/player/下载/新：模拟大都市-1.0.0.mrpack",
                                ),
                                online: 150,
                                packed: 6254,
                                bytes: 322_000_000,
                                not_found: vec![
                                    "mods/aegis-1.4.0.jar".into(),
                                    "mods/waimailaile-1.0.8.jar".into(),
                                    "resourcepacks/新模拟大都市音频.zip".into(),
                                ],
                                warnings: Vec::new(),
                            }));
                        }
                    }
                }
                "datadir" => app.open_data_dir(),
                "rename" | "delete" => {
                    app.page = Page::Versions;
                    if let Some(row) = &row {
                        app.selected = Some(row.id.clone());
                        if screen == "rename" {
                            app.renaming = Some((row.id.clone(), format!("{} 生存", row.id)));
                        } else {
                            app.delete_confirm = Some(row.id.clone());
                        }
                    }
                }
                "mods" => {
                    if row.is_some() {
                        app.content.row = row.clone();
                        app.open_mods();
                        // Preload the installed index so the tab count and
                        // "已装" badges match what the player sees after
                        // visiting the installed tab once.
                        app.start_mods_scan();
                    }
                }
                "saves" => {
                    if let Some(row) = row {
                        app.open_saves(row);
                    }
                }
                "gallery" | "gallery-time" | "gallery-places" | "gallery-people" => {
                    use crate::pages::gallery::GalleryTab;
                    app.open_gallery(None);
                    app.gallery.tab = match screen.as_str() {
                        "gallery-time" => GalleryTab::Time,
                        "gallery-places" => GalleryTab::Places,
                        "gallery-people" => GalleryTab::People,
                        _ => GalleryTab::Overview,
                    };
                }
                "installed" => {
                    if let Some(row) = row {
                        app.content.row = Some(row);
                        app.open_mods();
                        app.content.show_installed = true;
                        app.start_mods_scan();
                    }
                }
                "account" | "accounts" | "add-account" | "add-external" | "add-offline" => {
                    use nailong_core::accounts::{Account, Accounts, Login};
                    let mut accounts = Accounts::default();
                    let mut steve = Account::from_microsoft(auth::Account {
                        name: "Steve".into(),
                        uuid: "069a79f444e94726a5befca90e38aaf5".into(),
                        access_token: "debug".into(),
                        refresh_token: "debug".into(),
                        expires_at: u64::MAX / 2,
                        xuid: None,
                        client_id: String::new(),
                        skin: None,
                    });
                    steve.skin = std::env::var("NAILONG_DEBUG_SKIN").ok();
                    let steve_id = accounts.add(steve);
                    let mut external = Account::offline("dk_skin");
                    external.login = Login::External {
                        api: "https://littleskin.cn/api/yggdrasil/".into(),
                        server_name: "LittleSkin".into(),
                        login: "dk@example.com".into(),
                        access_token: "debug".into(),
                        client_token: "debug".into(),
                    };
                    accounts.add(external);
                    let mut stale = Account::offline("BuilderZ");
                    stale.login = Login::External {
                        api: "https://skin.example.com/api/yggdrasil/".into(),
                        server_name: "朋友的皮肤站".into(),
                        login: "builder".into(),
                        access_token: "debug".into(),
                        client_token: "debug".into(),
                    };
                    stale.stale = true;
                    accounts.add(stale);
                    accounts.add(Account::offline("dkjsiogu"));
                    accounts.select(&steve_id);
                    app.accounts = accounts;
                    match screen.as_str() {
                        "add-account" => app.open_add_account(AddTab::Microsoft),
                        "add-external" => {
                            app.open_add_account(AddTab::External);
                            if let (Some(form), Ok(server)) =
                                (&mut app.login.add, std::env::var("NAILONG_DEBUG_SERVER"))
                            {
                                form.server_input = server;
                                form.check_now = true;
                            }
                        }
                        "add-offline" => app.open_add_account(AddTab::Offline),
                        _ => app.login.open = true,
                    }
                }
                "login" => {
                    app.login.url = Some(
                        "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize".into(),
                    );
                    app.login.busy = true;
                }
                "login_error" => {
                    app.login.open = true;
                    app.login.error = Some("登录参数不完整，请更新到最新版本后重试".into());
                }
                "settings" => {
                    app.show_settings = true;
                }
                "log" => {
                    if let Some(row) = row {
                        let sid = app.play.alloc_session_id();
                        app.play.push_record(log::LaunchRecord {
                            session_id: Some(sid),
                            row_id: row.id.clone(),
                            label: row.label.clone(),
                            player: crate::play::SessionPlayer::offline_fallback(
                                &app.prefs.username,
                            ),
                            log: launch::log_path(&app.root, &row.profile),
                            game_dir: row.game_dir.clone(),
                            started: std::time::SystemTime::now() - Duration::from_secs(180),
                            ended: Some(std::time::SystemTime::now() - Duration::from_secs(5)),
                            pid: None,
                            crash_report: None,
                            missing_mod: None,
                            outcome: log::Outcome::Exited(1),
                        });
                        app.error =
                            Some("游戏异常退出（代码 1）：缺少前置 Mod：日志里写了缺哪个".into());
                        app.open_log();
                    }
                }
                "java" => app.start_java_download(17, None, None),
                screen if screen.starts_with("update") => {
                    app.update.debug(screen);
                    app.show_settings = screen.starts_with("update-settings");
                    // 别让启动时的自动检查把这个假版本冲掉。
                    app.prefs.update_checked = u64::MAX / 2;
                }
                "running" | "running-versions" | "stop" => {
                    if let Some(row) = &row {
                        app.selected = Some(row.id.clone());
                        let sid = app.play.alloc_session_id();
                        let p1 = crate::play::SessionPlayer::offline_fallback(&app.prefs.username);
                        app.play
                            .sessions
                            .push(crate::play::Session::debug(sid, row, p1));
                        if let Some(other) = app.rows.iter().find(|other| other.id != row.id) {
                            let sid2 = app.play.alloc_session_id();
                            let p2 = crate::play::SessionPlayer::offline_fallback("Alex");
                            app.play
                                .sessions
                                .push(crate::play::Session::debug(sid2, other, p2));
                        }
                        if screen == "running-versions" {
                            app.page = Page::Versions;
                        }
                        if screen == "stop" {
                            app.play.stop_confirm = Some(sid);
                        }
                    }
                }
                "palette" => app.open_palette(),
                "recovery" | "recovery-open" => {
                    if let Some(row) = &row {
                        let now = crate::play::unix_now();
                        let point = |age: u64, reason: &str| rollback::Snapshot {
                            id: format!("debug-{age}"),
                            created_at: now - age,
                            reason: reason.into(),
                            bytes: 48_000_000,
                            files: Vec::new(),
                            extra_files: Vec::new(),
                            extra_roots: Vec::new(),
                        };
                        app.play.recovery = Some(crate::play::Recovery {
                            row_id: row.id.clone(),
                            game_dir: row.game_dir.clone(),
                            point: point(7200, "安装 Sodium 前"),
                            changes: 3,
                            last_good: now - 86400 * 2,
                        });
                        app.error = Some(
                            "游戏异常退出（代码 1）：有 Mod 注入失败，通常是 Mod 和游戏版本或其他 Mod 冲突"
                                .into(),
                        );
                        app.play.recovery_open = screen == "recovery-open";
                    }
                }
                "chunks" | "chunks-picked" => {
                    if let Some(row) = &row {
                        app.open_saves(row.clone());
                        app.wait_saves();
                        let world = app.worlds.selected.clone().unwrap_or_default();
                        let newest = app
                            .worlds
                            .snapshots
                            .get(&world)
                            .and_then(|items| items.last().cloned());
                        if let Some(snapshot) = newest {
                            app.open_chunk_rollback(&world, &snapshot);
                            if screen == "chunks-picked" {
                                app.debug_pick_chunks();
                            }
                        }
                    }
                }
                "duplicate" => {
                    app.page = Page::Versions;
                    if let Some(row) = &row {
                        app.selected = Some(row.id.clone());
                        app.open_duplicate(row);
                    }
                }
                "notice" => app.notice = Some("已把「1.20.1 Fabric」移到回收站".into()),
                // 用真的整合包：NAILONG_DEBUG_PACK 是新版本的包，NAILONG_DEBUG_OLD_PACK 可选。
                "pack-upgrade" | "pack-upgrade-open" => {
                    app.page = Page::Versions;
                    if let (Some(row), Some(pack)) = (&row, std::env::var_os("NAILONG_DEBUG_PACK"))
                    {
                        let old = std::env::var_os("NAILONG_DEBUG_OLD_PACK").map(PathBuf::from);
                        match nailong_core::upgrade::prepare(
                            &app.root,
                            &row.id,
                            std::path::Path::new(&pack),
                            old.as_deref(),
                            &app.prefs.source,
                            &nailong_core::progress::noop(),
                        ) {
                            Ok(plan) => {
                                app.open_pack_plan(Box::new(plan));
                                if screen == "pack-upgrade-open" {
                                    app.pack_upgrade.debug_open_all();
                                }
                            }
                            Err(e) => app.error = Some(e.to_string()),
                        }
                    }
                }
                "pack-ask" => {
                    app.page = Page::Versions;
                    if let Some(pack) = std::env::var_os("NAILONG_DEBUG_PACK") {
                        app.ask_pack_upgrade(std::path::Path::new(&pack));
                    }
                }
                "progress" | "progress-bg" => {
                    app.busy = Some(Task::Install);
                    let mut activity = Activity::new("1.21.1 · NeoForge 21.1.264", "读取版本信息")
                        .expect(crate::activity::plan::FORGE);
                    // 资源和 processor 同时进行，两边交替报。
                    activity.update(Progress {
                        stage: "下载运行库".into(),
                        files_done: 64,
                        files_total: 64,
                        bytes_done: 48_000_000,
                        bytes_total: 48_000_000,
                        ..Default::default()
                    });
                    for (i, name) in [
                        "minecraft/sounds/block/stone/step3.ogg",
                        "minecraft/textures/block/deepslate_bricks.png",
                        "minecraft/lang/zh_cn.json",
                        "minecraft/sounds/ambient/cave/cave13.ogg",
                        "icons/minecraft.icns",
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        activity.update(Progress {
                            stage: "下载游戏资源".into(),
                            files_done: 2808 + i as u64,
                            files_total: 3911,
                            bytes_done: 180_000_000 + i as u64 * 1_000_000,
                            bytes_total: 320_000_000,
                            current: Some(name.into()),
                            source: Some("resources.download.minecraft.net".into()),
                            ..Default::default()
                        });
                        activity.update(Progress {
                            stage: "运行 NeoForge 处理器".into(),
                            files_done: 3,
                            files_total: 9,
                            ..Default::default()
                        });
                    }
                    app.activity = Some(activity);
                    if screen == "progress-bg" {
                        // 已经点侧栏离开了进度页：任务在后台继续。
                        app.progress_seen = app.busy;
                        app.progress_open = false;
                    }
                }
                _ => {}
            }
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("NAILONG_DEBUG_OPEN_MODS").is_some()
            && let Some(row) = app.selected_row().or_else(|| app.rows.first().cloned())
        {
            app.content.row = Some(row);
            app.open_mods();
        }
        #[cfg(debug_assertions)]
        if let Ok(term) = std::env::var("NAILONG_DEBUG_PROJECT")
            && app.page == Page::Content
            && app.content.selected.is_none()
            && let Ok(page) = mods::search(
                &term,
                None,
                app.content.mc.as_deref(),
                app.content.loader,
                app.content.kind,
                0,
                8,
            )
            && let Some(project) = page.hits.into_iter().next()
        {
            app.request_icons(std::iter::once(project.clone()));
            app.select_mods_project(project);
        }
        #[cfg(debug_assertions)]
        if let Ok(term) = std::env::var("NAILONG_DEBUG_SEARCH")
            && app.page == Page::Content
        {
            app.content.query = term;
            app.start_mods_search();
        }
        #[cfg(debug_assertions)]
        if std::env::var("NAILONG_DEBUG_REVIEW").as_deref() == Ok("quick")
            && app.page == Page::Content
            && let Some(project) = app.content.selected.clone()
        {
            app.review_quick_install(project);
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("NAILONG_DEBUG_OPEN_SAVES").is_some()
            && let Some(row) = app.selected_row().or_else(|| app.rows.first().cloned())
        {
            app.open_saves(row);
        }
        #[cfg(debug_assertions)]
        if let Some(count) = std::env::var("NAILONG_DEBUG_UPDATES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            && let Some(row) = app.selected_row().or_else(|| app.rows.first().cloned())
        {
            let dir = row.game_dir.clone();
            app.content.updates = installed::load(&dir)
                .entries
                .into_iter()
                .filter(|entry| entry.kind == mods::ContentKind::Mod)
                .take(count)
                .map(|entry| installed::UpdateCandidate {
                    latest: mods::Version {
                        source: mods::Source::Modrinth,
                        kind: mods::ContentKind::Mod,
                        project_id: String::new(),
                        id: String::new(),
                        name: entry.name.clone(),
                        version_number: "debug".into(),
                        game_versions: Vec::new(),
                        loaders: Vec::new(),
                        file_name: entry.file.clone(),
                        download_url: None,
                        sha1: None,
                        size: None,
                        published: None,
                        dependencies: Vec::new(),
                    },
                    entry,
                })
                .collect();
            app.content.row = Some(row);
        }
        #[cfg(debug_assertions)]
        if std::env::var("NAILONG_DEBUG_SCREEN").as_deref() == Ok("welcome") {
            app.page = Page::Home;
        }
        app
    }

    /// 整个界面锁住、只能等的时候：登录中、测这台电脑时。下载和安装不锁，可以照常浏览。
    pub(crate) fn page_locked(&self) -> bool {
        self.login.busy || matches!(self.busy, Some(Task::Bench))
    }

    /// 换到一个页面。只换视图，不动数据；各页面的 `open_*` 负责准备自己的状态。
    pub(crate) fn go(&mut self, page: Page) {
        self.page = page;
        self.progress_open = false;
        self.home.multi_open = false;
        self.home.switch_open = false;
        self.home.temp_offline_open = false;
        self.sidebar_running_open = false;
    }

    /// 现在不能改这个版本的原因；`None` 表示可以改。`row_id` 为 `None` 是问「能不能动整个数据目录」。
    pub(crate) fn write_block(&self, row_id: Option<&str>) -> Option<&'static str> {
        match self.busy {
            Some(Task::Install) | Some(Task::Mods) => return Some("正在安装，完成后再试"),
            Some(Task::Files) => return Some("正在整理内容，完成后再试"),
            Some(Task::Export) => return Some("正在导出整合包，完成后再试"),
            Some(Task::Bench) => return Some("正在测试这台电脑，完成后再试"),
            Some(Task::Java) => return Some("正在下载 Java，完成后再试"),
            None => {}
        }
        match row_id {
            Some(id)
                if self.is_running(id)
                    || self.row(id).is_some_and(|r| {
                        self.has_active_row_lease_cached(&r.profile, &r.game_dir)
                    }) =>
            {
                Some("游戏正在使用这个版本，退出游戏后再修改")
            }
            None if self.any_game()
                || self
                    .rows
                    .iter()
                    .any(|r| self.has_active_row_lease_cached(&r.profile, &r.game_dir)) =>
            {
                Some("游戏运行中，退出游戏后再试")
            }
            _ => None,
        }
    }

    /// 按钮不可用时给出的说明。
    pub(crate) fn busy_reason(&self) -> &'static str {
        match self.busy {
            Some(Task::Bench) => "正在测试这台电脑，完成后再试",
            Some(Task::Java) => "正在下载 Java，完成后再试",
            Some(Task::Export) => "正在导出整合包，完成后再试",
            Some(Task::Files) => "正在整理内容，完成后再试",
            _ => "正在安装，完成后再试",
        }
    }

    /// 有弹窗盖在页面上。快捷键、拖放提示这些只在没有弹窗时生效；新弹窗记得加进来。
    pub(crate) fn modal_open(&self) -> bool {
        self.show_settings
            || self.login.open
            || self.login.busy
            || self.login.url.is_some()
            || self.login.error.is_some()
            || self.login.add.is_some()
            || self.pending_install.is_some()
            || self.rollback.open
            || self.log_view.is_some()
            || self.launch_edit.is_some()
            || self.bench_confirm
            || self.update.open
            || self.export.open
            || self.pack_upgrade.plan.is_some()
            || self.pack_upgrade.ask.is_some()
            || self.data_dir.open
            || self.palette.is_some()
            || self.duplicate.is_some()
            || self.chunks.is_some()
            || self.play.recovery_open
            || self.play.close_prompt
            || self.play.stop_modal.is_some()
            || self.home.multi_open
            || self.home.switch_open
            || self.sidebar_running_open
            || self
                .gallery
                .shots
                .as_ref()
                .is_some_and(|shots| shots.viewing())
    }

    /// 进度页是不是正在整页显示。
    pub(crate) fn progress_showing(&self) -> bool {
        self.busy.is_some_and(Task::shows_progress) && (self.progress_open || self.page_locked())
    }

    /// 当前视图的编号，变了就放一次切页动效。
    pub(crate) fn view_key(&self) -> u8 {
        if self.progress_showing() {
            return 10;
        }
        match self.page {
            Page::Home => 0,
            Page::Install => 1,
            Page::Versions => 2,
            Page::Content if self.content.show_installed => 6,
            Page::Content if self.content.selected.is_some() => 5,
            Page::Content if self.content.searching => 4,
            Page::Content => 3,
            Page::Worlds => 8,
            Page::Shots => 9,
        }
    }

    /// 全局快捷键：只在不输入文字、没有弹窗时生效。`Ctrl+K` 例外，它自己就是开关。
    pub(crate) fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|input| input.consume_key(egui::Modifiers::CTRL, egui::Key::K)) {
            if self.palette.is_some() {
                self.palette = None;
            } else if !self.modal_open() && !self.page_locked() {
                self.open_palette();
            }
            return;
        }
        if ctx.egui_wants_keyboard_input() || self.modal_open() {
            return;
        }
        let mut nav = None;
        let mut settings = false;
        let mut refresh = false;
        let mut search = false;
        let mut logs = false;
        ctx.input_mut(|input| {
            for (key, target) in [
                (egui::Key::Num1, Nav::Home),
                (egui::Key::Num2, Nav::Versions),
                (egui::Key::Num3, Nav::Content),
                (egui::Key::Num4, Nav::Saves),
                (egui::Key::Num5, Nav::Shots),
            ] {
                if input.consume_key(egui::Modifiers::CTRL, key) {
                    nav = Some(target);
                }
            }
            settings = input.consume_key(egui::Modifiers::CTRL, egui::Key::Comma);
            refresh = input.consume_key(egui::Modifiers::NONE, egui::Key::F5);
            search = input.consume_key(egui::Modifiers::CTRL, egui::Key::F);
            logs = input.consume_key(egui::Modifiers::CTRL, egui::Key::L);
        });
        if logs {
            self.open_log();
            return;
        }
        if search {
            match self.page {
                Page::Content => self.content.focus_search = true,
                Page::Versions => self.version_search_focus = true,
                Page::Shots => self.gallery.focus_search = true,
                _ => {}
            }
        }
        if settings {
            self.open_settings();
        }
        if refresh {
            self.refresh();
        }
        if let Some(nav) = nav {
            self.nav_go(nav);
        }
    }

    pub(crate) fn open_settings(&mut self) {
        self.login.open = false;
        self.show_settings = true;
    }

    pub(crate) fn refresh_java(&mut self) {
        let runtimes = java::find_all(&self.root);
        self.env.java_ok = runtimes.iter().any(|runtime| runtime.major >= 21);
        self.env.java_label = runtimes
            .iter()
            .find(|runtime| runtime.major >= 21)
            .map(|runtime| runtime.label());
        self.env.javas = runtimes;
        self.play.tuning_cache.clear();
    }

    pub(crate) fn refresh(&mut self) {
        self.home.cache = None;
        self.home.verified = None;
        self.home.quick_play.clear();
        self.play.tuning_cache.clear();
        self.version_cache = None;
        let mut rows = Vec::new();
        for name in versions::names(&self.root) {
            let (mc, loader, loader_version, pack) = version_info(&self.root, &name);
            let pack_version = pack.as_ref().and_then(|p| p.version.clone());
            let pack = pack.map(|p| p.name);
            let label = match (&pack, &loader_version) {
                (Some(pack), _) => format!("{pack} · 整合包"),
                (None, Some(version)) => format!("{mc} · {} {version}", loader.name()),
                (None, None) => mc.clone(),
            };
            rows.push(Row {
                id: name.clone(),
                profile: name.clone(),
                label,
                mc,
                loader,
                loader_version,
                game_dir: versions::game_dir(&self.root, &name),
                pack,
                pack_version,
                health: health::inspect(&self.root, &name),
            });
        }
        self.rows = rows;
        self.sort_rows();
        self.ensure_visible_selection();
    }

    /// 最近玩过的排在前面；没玩过的按整合包、游戏版本、加载器排。
    pub(crate) fn sort_rows(&mut self) {
        let stats = &self.play.stats;
        let last = |row: &Row| stats.get(&row.id).map_or(0, |stat| stat.last);
        self.rows.sort_by(|a, b| {
            last(b)
                .cmp(&last(a))
                .then_with(|| b.pack.is_some().cmp(&a.pack.is_some()))
                .then_with(|| mc_key(&b.mc).cmp(&mc_key(&a.mc)))
                .then_with(|| a.loader.rank().cmp(&b.loader.rank()))
                .then_with(|| a.id.cmp(&b.id))
        });
    }

    pub(crate) fn selected_row(&self) -> Option<Row> {
        self.selected
            .as_ref()
            .and_then(|id| self.rows.iter().find(|r| &r.id == id))
            .cloned()
    }

    pub(crate) fn row(&self, id: &str) -> Option<Row> {
        self.rows.iter().find(|row| row.id == id).cloned()
    }

    pub(crate) fn ensure_visible_selection(&mut self) {
        let valid = self
            .selected
            .as_ref()
            .is_some_and(|id| self.rows.iter().any(|r| &r.id == id));
        if !valid {
            // 没有记住的选择时：最近玩过的那个（排在最前）；都没玩过就挑「看起来像常用版本」的：
            // 整合包、有内容、安装完整。
            let played = self
                .rows
                .first()
                .filter(|row| self.play.stats.get(&row.id).is_some_and(|s| s.last > 0));
            self.selected = played
                .or_else(|| {
                    self.rows.iter().max_by_key(|row| {
                        let content = installed::load(&row.game_dir).entries.len();
                        (row.pack.is_some(), content, row.health.missing == 0)
                    })
                })
                .map(|row| row.id.clone());
        }
    }

    /// 窗口不在前台时，在任务栏上提醒一下：装完了、游戏退出了。
    pub(crate) fn notify_if_away(&self, ctx: &egui::Context) {
        if !self.window_focused {
            ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(
                egui::UserAttentionType::Informational,
            ));
        }
    }

    /// 页面最底下一条细边，右边是版本号。单独占一条，不会压住列表、卡片和按钮。
    pub(crate) fn version_line(&mut self, ui: &mut egui::Ui) {
        let mut open = false;
        egui::Panel::bottom("version_line")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(20.0)
            .frame(egui::Frame::new().fill(t::bg()).inner_margin(egui::Margin {
                left: 16,
                right: 16,
                top: 0,
                bottom: 5,
            }))
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let version = env!("CARGO_PKG_VERSION");
                    let response = ui
                        .add(
                            egui::Label::new(
                                egui::RichText::new(format!("v{version}"))
                                    .size(11.0)
                                    .color(t::dim()),
                            )
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_text(format!("Cairn {version} · 设置与更新"));
                    if response.clicked() {
                        open = true;
                    }
                });
            });
        if open {
            self.open_settings();
        }
    }

    /// 切换深浅外观：延迟到本帧末整屏原子切换，避免同帧内上下卡片一明一暗撕裂，并触发 220ms 哑光亮度交融。
    pub(crate) fn switch_theme(&mut self, ctx: &egui::Context, pref: t::Preference) {
        self.prefs.theme = pref;
        self.save_ui_config();
        self.pending_theme = Some(pref);
        ctx.request_repaint();
    }

    /// 安装没完成的那一页自己把原因写在正中间，不用再说一遍。
    fn toast_hidden(&self) -> bool {
        self.page == Page::Install && self.install.repair_target.is_some()
    }

    /// 报错会一直留着，给它在页面底下让出位置，不压住列表和按钮；完成提示几秒就走，浮在上面。
    fn toast_reserves_space(&self) -> bool {
        self.error.is_some() && !self.toast_hidden()
    }

    /// 底部提示胶囊：出现时上浮淡入，关闭或自动消失时回落淡出。
    /// 放在 `Order::Middle`：盖在页面上，但在弹窗和它的遮罩下面。
    pub(crate) fn message_toast(&mut self, ctx: &egui::Context, stage_rect: egui::Rect) {
        const NOTICE_SECONDS: f64 = 6.0;
        if self.toast_hidden() {
            return;
        }
        let now = ctx.input(|i| i.time);
        let (text, color, is_error) = match (&self.error, &self.notice) {
            (Some(error), _) => (error.clone(), t::danger(), true),
            (None, Some(notice)) => (notice.clone(), t::ok(), false),
            (None, None) => {
                self.notice_seen = None;
                return;
            }
        };
        if !is_error {
            let fresh = self
                .notice_seen
                .as_ref()
                .is_none_or(|(seen, _)| seen != &text);
            if fresh {
                self.notice_seen = Some((text.clone(), now));
            }
        }
        let mut close = false;
        let mut show_log = false;
        let mut copy = false;
        let mut recover = false;
        let mut search_missing: Option<(String, String)> = None;
        let has_recovery = is_error && self.play.recovery.is_some();
        let missing_mod = if is_error && text.starts_with("游戏异常退出") {
            self.play.missing_mod.clone()
        } else {
            None
        };
        let search_btn_label = missing_mod
            .as_ref()
            .map(|(_, mod_id)| format!("去搜「{mod_id}」"));
        let font = egui::FontId::proportional(13.0);
        let text_w = ctx.fonts_mut(|f| f.layout_no_wrap(text.clone(), font, color).size().x);
        let mut chrome_w = 72.0; // 左圆点 + 内边距 + 右侧 ×
        if is_error {
            chrome_w += 116.0; // 查看日志 + 复制
        }
        if has_recovery {
            chrome_w += 78.0; // 退回改动
        }
        if let Some(label) = &search_btn_label {
            let bw = ctx.fonts_mut(|f| {
                f.layout_no_wrap(label.clone(), egui::FontId::new(12.5, bold_family()), color)
                    .size()
                    .x
            });
            chrome_w += (bw + 24.0).max(52.0) + 6.0;
        }
        let max_toast_w = (stage_rect.width() - 48.0).clamp(220.0, 620.0);
        let ideal_w = (text_w + chrome_w).clamp(220.0, max_toast_w);
        let toast_w = motion::spring(ctx, egui::Id::unique("cairn_toast_w"), ideal_w, 380.0, 39.0)
            .clamp(220.0, max_toast_w);
        let text_state_id = egui::Id::unique("cairn_toast_text_state");
        let text_ready_at = match ctx.data(|d| d.get_temp::<(String, f64)>(text_state_id)) {
            Some((prev, at)) if prev == text => at,
            _ => {
                ctx.data_mut(|d| d.insert_temp(text_state_id, (text.clone(), now)));
                now
            }
        };
        let text_alpha = motion::fade_in_since(ctx, text_ready_at, 0.12);
        let toast_id = egui::Id::unique("cairn_message_toast");
        let enter = transition::modal_enter(ctx, toast_id);
        let area = egui::Area::new(toast_id)
            .fade_in(false)
            .order(egui::Order::Middle)
            .pivot(egui::Align2::CENTER_BOTTOM)
            .fixed_pos(egui::pos2(
                stage_rect.center().x,
                stage_rect.bottom() - 10.0,
            ))
            .show(ctx, |ui| {
                let frame_resp = egui::Frame::new()
                    .fill(t::surface())
                    .stroke(egui::Stroke::new(1.0, t::hairline()))
                    .corner_radius(motion::R_CARD)
                    .shadow(t::modal_shadow())
                    .inner_margin(egui::Margin::symmetric(14, 8))
                    .show(ui, |ui| {
                        ui.set_width((toast_w - 28.0).max(160.0));
                        ui.horizontal(|ui| {
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("×").size(15.0).color(t::dim()),
                                            )
                                            .frame(false),
                                        )
                                        .on_hover_text("关闭提示")
                                        .clicked()
                                    {
                                        close = true;
                                    }
                                    if is_error {
                                        if action_link(ui, "查看日志")
                                            .on_hover_text("Ctrl+L")
                                            .clicked()
                                        {
                                            show_log = true;
                                        }
                                        if action_link(ui, "复制").clicked() {
                                            copy = true;
                                        }
                                    }
                                    if let (Some(label), Some((row_id, mod_id))) =
                                        (&search_btn_label, &missing_mod)
                                        && small_accent(ui, label)
                                            .on_hover_text("跳转到发现页搜索这个前置 Mod")
                                            .clicked()
                                    {
                                        search_missing = Some((row_id.clone(), mod_id.clone()));
                                    }
                                    if has_recovery && small_accent(ui, "退回改动").clicked() {
                                        recover = true;
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let (dot, _) = ui.allocate_exact_size(
                                                egui::vec2(8.0, 14.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().circle_filled(
                                                dot.center(),
                                                3.5,
                                                t::tint(color, text_alpha),
                                            );
                                            let text_color =
                                                if is_error { t::danger() } else { t::ink() };
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(&text)
                                                        .size(13.0)
                                                        .color(t::tint(text_color, text_alpha)),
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
                motion::rim_top(ui.painter(), frame_resp.rect, motion::R_CARD);
                let bar = egui::Rect::from_center_size(
                    egui::pos2(frame_resp.rect.left() + 3.5, frame_resp.rect.center().y),
                    egui::vec2(2.5, (frame_resp.rect.height() - 14.0).max(12.0)),
                );
                ui.painter().rect_filled(bar, 2.0, color);
                frame_resp
            });
        transition::finish_modal(ctx, toast_id, area.response.layer_id, enter, 0.0, false);
        let response = area.inner;
        if !is_error && let Some((_, since)) = &self.notice_seen {
            let left = NOTICE_SECONDS - (now - since);
            if response.contains_pointer() {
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
            self.play.missing_mod = None;
        }
        if show_log {
            self.open_log();
        }
        if let Some((row_id, mod_id)) = search_missing {
            self.error = None;
            self.play.missing_mod = None;
            self.search_missing_mod(&row_id, &mod_id);
        }
        if recover {
            self.play.recovery_open = true;
        }
    }
}

pub(crate) struct App {
    // ---- 数据和选择 ----
    /// 数据目录。
    pub(crate) root: Root,
    /// 界面的上下文：后台线程做完事用它叫醒界面。
    pub(crate) ctx: egui::Context,
    /// 版本列表（原版、加载器和整合包），最近玩过的在前。
    pub(crate) rows: Vec<Row>,
    /// 当前选中的版本行；会记进 `ui.json`，下次打开还是它。
    pub(crate) selected: Option<String>,
    /// 全部账户和正在用的那个，存在数据目录的 `accounts.json`。
    pub(crate) accounts: nailong_core::accounts::Accounts,
    /// 全局启动参数、外观、窗口大小这些，存在数据目录的 `ui.json`。
    pub(crate) prefs: UiPrefs,
    // ---- 导航：哪个页面在前面 ----
    pub(crate) page: Page,
    /// 截图页的状态和全部截图（启动台那一排也用它）。
    pub(crate) gallery: crate::pages::gallery::GalleryState,
    /// 等待确认删除的版本。
    pub(crate) delete_confirm: Option<String>,
    /// 正在改名的版本和输入框里的新名字。
    pub(crate) renaming: Option<(String, String)>,
    /// 移不到回收站的版本：问玩家要不要直接删。
    pub(crate) delete_failed: Option<String>,
    /// 版本页的搜索框，和「下一帧把焦点给它」。
    pub(crate) version_query: String,
    pub(crate) version_search_focus: bool,
    /// 有任务时是否整页显示进度。离开（点侧栏）后任务在后台继续，点侧栏的进度卡回来。
    pub(crate) progress_open: bool,
    /// 上一帧的任务，用来发现「刚开始了一个任务」和「任务刚做完」。
    pub(crate) progress_seen: Option<Task>,
    /// 设置里的「清理不用的文件」。
    pub(crate) cleanup: crate::dialogs::settings::CleanupState,
    /// 当前视图的编号，变了就同步刷新启动台缓存。
    pub(crate) page_key: u8,
    /// 窗口上一帧是否在前台：回到窗口时重新核对内容目录。
    pub(crate) window_focused: bool,
    /// 侧栏运行中心浮层开关。
    pub(crate) sidebar_running_open: bool,
    // ---- 各页面和弹窗自己的状态 ----
    /// 启动台：摘要缓存、后台核对和截图墙。
    pub(crate) home: HomeState,
    /// 安装新版本的表单和版本目录。
    pub(crate) install: InstallForm,
    /// 内容页：发现和已安装两种视图共用的状态。
    pub(crate) content: ContentState,
    /// 存档页：世界、快照和自动备份。
    pub(crate) worlds: WorldsState,
    /// 账户弹窗和正在进行的微软登录。
    pub(crate) login: LoginState,
    /// 恢复点弹窗。
    pub(crate) rollback: RollbackState,
    /// 导出整合包的弹窗。
    pub(crate) export: crate::dialogs::export::ExportState,
    /// 升级整合包：确认窗口，和拖进同一个包时的那一问。
    pub(crate) pack_upgrade: PackUpgradeState,
    /// 换数据目录的弹窗。
    pub(crate) data_dir: crate::dialogs::datadir::DataDirState,
    /// 启动器自己的更新：检查结果、更新弹窗和下载进度。
    pub(crate) update: UpdateState,
    /// 等待确认的安装。
    pub(crate) pending_install: Option<PendingInstall>,
    /// 版本页摘要（Mod、资源包、光影、存档数）的缓存。
    pub(crate) version_cache: Option<(String, (usize, usize, usize, usize))>,
    /// 设置弹窗。
    pub(crate) show_settings: bool,
    /// 设置弹窗现在看的是哪一栏。
    pub(crate) settings_tab: crate::dialogs::settings::SettingsTab,
    /// 等待本帧末原子生效的外观偏好（杜绝同帧半深半浅卡片撕裂）。
    pub(crate) pending_theme: Option<t::Preference>,
    /// 设置里的「查看计算」展开了没有。
    pub(crate) show_tuning: bool,
    /// 实测调参的确认弹窗。
    pub(crate) bench_confirm: bool,
    /// 启动参数窗口。
    pub(crate) launch_edit: Option<LaunchEdit>,
    /// 日志窗口；None 时关着。
    pub(crate) log_view: Option<log::LogView>,
    /// `Ctrl+K` 的命令面板；None 时关着。
    pub(crate) palette: Option<crate::dialogs::palette::Palette>,
    /// 「复制版本」的弹窗。
    pub(crate) duplicate: Option<crate::dialogs::duplicate::Duplicate>,
    pub(crate) chunks: Option<crate::dialogs::chunks::ChunkRollback>,
    // ---- 开始游戏和这台电脑 ----
    /// 开始游戏：每个版本的启动参数、算好的调参、游玩记录，以及正在运行的游戏。
    pub(crate) play: PlayState,
    /// 这台电脑：找到的 Java、配置，以及「测一下这台电脑」的结论。
    pub(crate) env: Env,
    // ---- 后台任务和提示 ----
    /// 正在跑的后台任务；同一时间只有一个。游戏运行不算（见 `play.sessions`）。
    pub(crate) busy: Option<Task>,
    /// 正在被后台任务写盘的目标版本行 id（独立于切页可清空的表单字段）。
    pub(crate) busy_row: Option<String>,
    /// 任务的「取消」已经按过。
    pub(crate) cancel_requested: bool,
    /// 正在跑的任务给人看的样子：步骤、进度、刚下载的文件、速度。
    pub(crate) activity: Option<Activity>,
    /// 后台任务的结果和进度从这里回来。
    pub(crate) rx: Option<mpsc::Receiver<Msg>>,
    /// 页面底部的错误，留到玩家关掉。
    pub(crate) error: Option<String>,
    /// 页面底部的提示，过几秒自己消失。
    pub(crate) notice: Option<String>,
    /// 正在显示的提示和它第一次出现的时间。
    pub(crate) notice_seen: Option<(String, f64)>,
    /// 启动器自己的记录，日志窗口的「启动器」标签显示它。
    pub(crate) log: Vec<String>,
}

impl eframe::App for App {
    /// 非绘制生命周期：`eframe 0.37` 在最小化/遮挡时仍会调用 `logic()`，
    /// 确保后台会话退出、自动备份、托管退出与最小化恢复绝不挂死。
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        self.poll_sessions(ctx);
        self.poll_accounts(ctx);
        self.tick_shots(ctx);
        self.poll_update(ctx);
        self.poll_duplicate();
        self.poll_chunk_rollback();
        self.track_window(ctx);
        // 先处理窗口聚焦/手动取消最小化，确保玩家切回窗口取消 `closing_after_sessions` 后同帧绝不误关。
        let (focused, minimized) = ctx.input(|i| (i.focused, i.viewport().minimized));
        if focused && !self.window_focused {
            self.rescan_if_changed();
            self.gallery.stale = true;
            self.play.reserved_cache = None;
            self.invalidate_row_lease_cache();
            if self.page == Page::Worlds {
                self.reload_saves();
            }
            self.play.closing_after_sessions = false;
            if self.play.minimize.launcher_caused && minimized != Some(true) {
                self.play.minimize.clear();
            }
        } else if focused
            && minimized == Some(false)
            && self
                .play
                .minimize
                .minimized_at
                .is_some_and(|at| at.elapsed() > Duration::from_secs(1))
        {
            self.play.minimize.clear();
            self.play.closing_after_sessions = false;
        }
        self.window_focused = focused;
        let close_requested = ctx.input(|i| i.viewport().close_requested());
        if close_requested && !self.play.allow_close {
            if self.play.pending_force_close {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            } else if self.should_prompt_close() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.play.close_prompt = true;
            }
        }
        if self.worlds.backup.enabled {
            self.maybe_auto_backup();
            if let Some(wait) = self.next_auto_backup_in() {
                ctx.request_repaint_after(wait);
            }
        }
        self.maybe_finish_deferred_close(ctx);
        if self.busy.is_some()
            || self.login.busy
            || self.worlds.rx.is_some()
            || self.worlds.scan.is_some()
            || self.content.rx.is_some()
            || self.content.scan_rx.is_some()
            || self.rollback.rx.is_some()
            || self.content.browse_loading
            || (self.page == Page::Content
                && minimized != Some(true)
                && !self.content.icons_pending.is_empty())
        {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        // 刚开始一个任务：安装、下载 Java 先整页显示进度；内容页装 Mod 留在原页，只在侧栏显示。
        if self.busy != self.progress_seen {
            match self.busy {
                Some(task) if task.shows_progress() => self.progress_open = task != Task::Mods,
                Some(_) => {}
                None => self.notify_if_away(ctx),
            }
            self.progress_seen = self.busy;
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        t::sync(&ctx);
        motion::set_reduced(self.prefs.reduce_motion);
        self.handle_shortcuts(&ctx);
        self.drain_icons(&ctx);
        let dropped: Vec<PathBuf> = ctx
            .input_mut(|i| std::mem::take(&mut i.raw.dropped_files))
            .into_iter()
            .map(|file| file.path().to_path_buf())
            .collect();
        if !dropped.is_empty() {
            self.content.drop_preview = None;
            self.handle_drop(&dropped);
        }
        #[cfg(debug_assertions)]
        if std::env::var_os("NAILONG_DEBUG_HOVER_CYCLE").is_some() {
            ctx.request_repaint_after(Duration::from_millis(33));
        }
        self.sidebar(ui);
        let view = self.view_key();
        if view != self.page_key {
            self.page_key = view;
            // 别的页面可能改了内容或快照，回到启动台时重新读取。
            self.home.cache = None;
            self.home.verified = None;
            self.play.tuning_cache.clear();
        }
        let stage_key = self.stage_key();
        let mut toast_stage = ctx.content_rect();
        egui::CentralPanel::no_frame()
            .frame(egui::Frame::new().fill(t::bg()))
            .show(ui, |ui| {
                self.version_line(ui);
                toast_stage = ui.available_rect_before_wrap();
                if self.toast_reserves_space() {
                    egui::Panel::bottom("toast_space")
                        .resizable(false)
                        .show_separator_line(false)
                        .exact_size(TOAST_SPACE)
                        .frame(egui::Frame::new())
                        .show(ui, |_| {});
                }
                let stage_rect = ui.available_rect_before_wrap();
                transition::run_region(
                    ui,
                    egui::Id::unique("cairn_main_stage"),
                    stage_key as u64,
                    stage_rect,
                    page_direction,
                    |ui| {
                        if self.progress_showing() {
                            self.progress_view(ui);
                        } else {
                            match self.page {
                                Page::Home => self.main_view(ui),
                                Page::Versions => self.manage_view(ui),
                                Page::Install => self.install_view(ui),
                                Page::Content => self.mods_view(ui),
                                Page::Worlds => self.saves_view(ui),
                                Page::Shots => self.gallery_page(ui),
                            }
                        }
                    },
                );
                self.drop_overlay(ui);
            });
        self.message_toast(&ctx, toast_stage);
        self.account_overlay(&ctx);
        self.settings_overlay(&ctx);
        self.bench_overlay(&ctx);
        self.rollback_overlay(&ctx);
        self.install_review_overlay(&ctx);
        self.log_overlay(&ctx);
        self.launch_overlay(&ctx);
        self.update_overlay(&ctx);
        self.export_overlay(&ctx);
        self.pack_ask_overlay(&ctx);
        self.pack_upgrade_overlay(&ctx);
        self.data_dir_overlay(&ctx);
        self.duplicate_overlay(&ctx);
        self.chunk_rollback_overlay(&ctx);
        self.recovery_overlay(&ctx);
        self.stop_confirm_overlay(&ctx);
        self.close_prompt_overlay(&ctx);
        if self.gallery.shots.as_ref().is_some_and(|s| s.viewing()) {
            let faces = self.player_faces(&ctx);
            if let Some(shots) = &mut self.gallery.shots {
                shots.viewer(&ctx, &faces);
            }
        }
        self.palette_overlay(&ctx);
        transition::paint_closing_modals(&ctx);
        transition::paint_theme_dissolve(&ctx);
        if let Some(pref) = self.pending_theme.take() {
            let old_light = t::is_light();
            let old_bg = t::bg();
            pref.apply(&ctx);
            if t::is_light() != old_light {
                transition::begin_theme_dissolve(&ctx, old_bg);
            }
            ctx.request_repaint();
        }
        self.remember_selection();
        motion::focus_ring(&ctx);
        motion::pointer_on_clickables(&ctx);
    }

    /// 关掉 Cairn 时：记下窗口大小；把下载好的新版本换上（Windows），下次打开就是新版本。
    /// 还在运行的游戏不受影响，照常玩。
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.save_ui_config();
        // 升级整合包的确认窗口还开着：装好的新包是临时的，删掉。
        if let Some(plan) = self.pack_upgrade.plan.take() {
            plan.discard();
        }
        let _ = nailong_core::update::apply_staged(&self.root.cache(), false);
    }
}

/// 报错提示在页面底下占的高度：胶囊约 36 加上下留白。
const TOAST_SPACE: f32 = 52.0;

impl App {
    fn close_prompt_overlay(&mut self, ctx: &egui::Context) {
        if !self.play.close_prompt {
            return;
        }
        if !self.should_prompt_close() {
            self.play.close_prompt = false;
            return;
        }
        let has_games = self.any_game();
        let has_work = self.has_active_destructive_work();
        let game_count = self.play.sessions.len();
        let task_desc = if self.worlds.busy {
            "备份或恢复存档"
        } else if self.rollback.busy {
            "恢复或创建恢复点"
        } else if self.chunks.as_ref().is_some_and(|c| c.is_busy()) {
            "回档区块"
        } else if self.duplicate.as_ref().is_some_and(|d| d.is_busy()) {
            "复制版本"
        } else {
            match self.busy {
                Some(Task::Install) => "安装游戏",
                Some(Task::Mods) => "下载内容",
                Some(Task::Export) => "导出整合包",
                Some(Task::Java) => "下载 Java",
                Some(Task::Files) => "整理内容",
                Some(Task::Bench) => "测试这台电脑",
                None => "处理任务",
            }
        };
        let mut minimize = false;
        let mut close_now = false;
        let mut cancel = false;
        let ((), dismissed) = dialog(ctx, "close_prompt", 396.0, |ui| {
            match (has_games, has_work) {
                (true, true) => {
                    dialog_title(
                        ui,
                        &format!("还有 {game_count} 个游戏运行中，且正在{task_desc}"),
                        "最小化到后台可等待游戏与后台操作完成；直接关闭会中断当前任务",
                    );
                }
                (true, false) => {
                    dialog_title(
                        ui,
                        &format!("还有 {game_count} 个游戏正在运行"),
                        "保持后台运行可记录截图信息，并在退出后自动备份存档",
                    );
                }
                _ => {
                    dialog_title(
                        ui,
                        &format!("正在{task_desc}，现在退出会中断操作"),
                        "可以继续等待完成，或立即停止并退出",
                    );
                }
            }
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if has_games {
                        if motion::primary_sized(ui, "最小化到后台", true, 118.0, 34.0, 13.0)
                        {
                            minimize = true;
                        }
                        ui.add_space(6.0);
                        if motion::secondary_sized(
                            ui,
                            if has_work {
                                "停止并退出"
                            } else {
                                "直接关闭"
                            },
                            true,
                            84.0,
                            34.0,
                            13.0,
                        )
                        .clicked()
                        {
                            close_now = true;
                        }
                        ui.add_space(6.0);
                        if ghost_button(ui, "取消").clicked() {
                            cancel = true;
                        }
                    } else {
                        if motion::primary_sized(ui, "继续等待", true, 96.0, 34.0, 13.0) {
                            cancel = true;
                        }
                        ui.add_space(6.0);
                        if danger_button(ui, "停止并退出", 96.0, 34.0).clicked() {
                            close_now = true;
                        }
                    }
                });
            });
        });
        if dismissed || cancel {
            self.play.close_prompt = false;
        } else if minimize {
            self.play.close_prompt = false;
            self.play.closing_after_sessions = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
        } else if close_now {
            self.play.close_prompt = false;
            self.request_force_close(ctx);
        }
    }

    /// 处理关闭确认弹窗的「停止并退出 / 直接关闭」：
    /// 若存在破坏性写盘任务，先请求取消并进入 `pending_force_close` 等待安全收尾，绝不强杀写盘。
    pub(crate) fn request_force_close(&mut self, ctx: &egui::Context) {
        if self.busy.is_some() {
            self.cancel_requested = true;
            cancel::cancel();
        }
        if self.has_active_destructive_work() {
            self.play.pending_force_close = true;
            self.notice = Some("正在安全收尾当前写入操作，完成后自动退出…".into());
        } else {
            self.play.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// 主舞台级联切页键：内容页内部的「已安装/发现/搜索/详情」共用顶部栏，交由内容区自己的子转场处理，
    /// 避免顶栏跟着重影晃动；其余一级页面和「版本↔安装」走主舞台双页合成转场。
    fn stage_key(&self) -> u8 {
        if self.progress_showing() {
            7
        } else {
            match self.page {
                Page::Home => 0,
                Page::Install => 1,
                Page::Versions => 2,
                Page::Content => 3,
                Page::Worlds => 8,
                Page::Shots => 9,
            }
        }
    }

    /// 记下窗口大小和缩放（关掉时写进 `ui.json`）。最大化时不记大小，还原后还是原来那么大。
    fn track_window(&mut self, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        let (size, maximized) = ctx.input(|input| {
            let viewport = input.viewport();
            (
                viewport.inner_rect.map(|rect| rect.size()),
                viewport.maximized.unwrap_or(false),
            )
        });
        self.prefs.maximized = maximized;
        self.prefs.zoom = zoom;
        if !maximized
            && let Some(size) = size
            && size.x > 100.0
            && size.y > 100.0
        {
            // 存没缩放时的大小：下次打开先按它建窗口，再套上缩放。
            self.prefs.window = Some([(size.x * zoom).round(), (size.y * zoom).round()]);
        }
    }
}

/// 根据源/目标视图编号计算双页转场的语义方向：
/// 一级侧栏上下切页沿纵向耦合滑行；同一模块内钻取/切模式（版本↔安装、已安装↔发现↔详情）沿横向推拉。
fn page_direction(from: u64, to: u64) -> (egui::Vec2, transition::Spec) {
    let nav_rank = |key: u64| -> i8 {
        match key {
            0 => 0,     // 启动台
            1 | 2 => 1, // 版本 / 安装
            3..=6 => 2, // 内容（发现 / 搜索 / 详情 / 已安装）
            8 => 3,     // 存档
            9 => 4,     // 截图
            _ => 5,     // 进度页
        }
    };
    let r_from = nav_rank(from);
    let r_to = nav_rank(to);
    if r_from != r_to {
        let sign = if r_to > r_from { 1.0 } else { -1.0 };
        (egui::vec2(0.0, sign), transition::Spec::PAGE_VERTICAL)
    } else {
        // 同模块内切换：版本(2)→安装(1) 向左钻入，反之向右退回；已安装(6)→发现(3)→搜索(4)→详情(5) 横向推进
        let sub_rank = |key: u64| -> i8 {
            match key {
                2 => 0, // 版本列表
                1 => 1, // 安装新版本
                6 => 0, // 已安装
                3 => 1, // 发现
                4 => 2, // 搜索结果
                5 => 3, // 项目详情
                _ => 0,
            }
        };
        let sign = if sub_rank(to) >= sub_rank(from) {
            1.0
        } else {
            -1.0
        };
        (egui::vec2(sign, 0.0), transition::Spec::PAGE_HORIZONTAL)
    }
}
