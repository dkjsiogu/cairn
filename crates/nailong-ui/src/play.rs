//! 开始游戏：多开会话生命周期、身份解析与智能让位、世界/目录租约、日志与调参隔离。

use crate::prelude::*;
use nailong_core::lock;

const MAX_RECORDS: usize = 24;

/// 某局会话对应的玩家身份快照。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct SessionPlayer {
    pub(crate) account_id: Option<String>,
    pub(crate) account_key: launch::AccountKey,
    pub(crate) name: String,
    pub(crate) uuid: String,
    pub(crate) kind_short: String,
    pub(crate) skin: Option<String>,
}

impl SessionPlayer {
    pub(crate) fn from_account(account: &nailong_core::accounts::Account) -> Self {
        Self {
            account_id: Some(account.id.clone()),
            account_key: launch::AccountKey::from_account(account),
            name: account.name.clone(),
            uuid: account.uuid.clone(),
            kind_short: account.kind_short(),
            skin: account.skin.clone(),
        }
    }

    pub(crate) fn offline_fallback(name: &str) -> Self {
        let clean = if name.trim().is_empty() {
            "Player"
        } else {
            name.trim()
        };
        Self {
            account_id: None,
            account_key: launch::AccountKey::offline(clean),
            name: clean.to_string(),
            uuid: launch::offline_uuid(clean),
            kind_short: "离线".into(),
            skin: None,
        }
    }
}

/// 启动后直接进入的目标。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum LaunchTarget {
    World(String),
    Server(String),
}

impl LaunchTarget {
    pub(crate) fn from_quick_play(quick: Option<&launch::QuickPlay>) -> Option<Self> {
        match quick {
            Some(launch::QuickPlay::World(name)) => Some(Self::World(name.clone())),
            Some(launch::QuickPlay::Server(addr)) => Some(Self::Server(addr.clone())),
            None => None,
        }
    }

    pub(crate) fn label(&self) -> &str {
        match self {
            Self::World(name) | Self::Server(name) => name,
        }
    }

    pub(crate) fn world_folder(&self) -> Option<&str> {
        match self {
            Self::World(name) => Some(name),
            Self::Server(_) => None,
        }
    }
}

/// Java 下载完成后要原样续播的启动请求。
#[derive(Clone, Debug)]
pub(crate) struct PendingLaunch {
    pub(crate) row_id: String,
    pub(crate) account_override: Option<String>,
    pub(crate) quick: Option<launch::QuickPlay>,
    pub(crate) force_duplicate: bool,
}

/// 最小化租约：仅当由启动器触发且未被用户手动恢复时，才在最后一局退出后自动恢复窗口。
#[derive(Default, Clone, Debug)]
pub(crate) struct MinimizeLease {
    pub(crate) launcher_caused: bool,
    pub(crate) minimized_at: Option<Instant>,
}

impl MinimizeLease {
    pub(crate) fn mark_minimized(&mut self) {
        self.launcher_caused = true;
        self.minimized_at = Some(Instant::now());
    }

    pub(crate) fn clear(&mut self) {
        self.launcher_caused = false;
        self.minimized_at = None;
    }

    pub(crate) fn take_restore(&mut self) -> bool {
        let should = self.launcher_caused;
        self.clear();
        should
    }
}

/// 多开启动前的身份判定结果（纯函数，便于单测覆盖）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LaunchIdentityPolicy {
    Allow,
    /// 允许启动，但给温和的非阻塞提醒（跨版本同正版/外置号）。
    AllowWithCrossRowNotice,
    /// 同版本同身份默认阻断。
    BlockSameRowSameIdentity,
}

pub(crate) fn check_identity_policy(
    active: &[(String, launch::AccountKey)],
    row_id: &str,
    account_key: &launch::AccountKey,
    force_duplicate: bool,
) -> LaunchIdentityPolicy {
    let same_row = active.iter().any(|(r, k)| r == row_id && k == account_key);
    if same_row && !force_duplicate {
        return LaunchIdentityPolicy::BlockSameRowSameIdentity;
    }
    let other_row = active.iter().any(|(r, k)| r != row_id && k == account_key);
    if other_row && !matches!(account_key, launch::AccountKey::Offline { .. }) {
        LaunchIdentityPolicy::AllowWithCrossRowNotice
    } else {
        LaunchIdentityPolicy::Allow
    }
}

/// 根据绑定号、全局号与当前活跃列表执行账户解析与智能让位（纯函数，便于单测）。
pub(crate) fn resolve_account_pure(
    accounts: &nailong_core::accounts::Accounts,
    active_on_row: &[launch::AccountKey],
    bound_id: Option<&str>,
    account_override: Option<&str>,
    fallback_name: &str,
) -> SessionPlayer {
    let is_busy = |account: &nailong_core::accounts::Account| {
        let key = launch::AccountKey::from_account(account);
        active_on_row.iter().any(|k| k == &key)
    };
    if let Some(override_id) = account_override
        && let Some(account) = accounts.get(override_id)
    {
        return SessionPlayer::from_account(account);
    }
    if let Some(bound_id) = bound_id
        && let Some(bound) = accounts.get(bound_id)
    {
        if !is_busy(bound) {
            return SessionPlayer::from_account(bound);
        }
        // 关键让位规则：绑定号已在本版本运行，而全局当前号是另一个未在本版本运行的账户时，自动让位给全局号。
        if let Some(global) = accounts.current()
            && global.id != bound.id
            && !is_busy(global)
        {
            return SessionPlayer::from_account(global);
        }
        return SessionPlayer::from_account(bound);
    }
    match accounts.current() {
        Some(global) => SessionPlayer::from_account(global),
        None => SessionPlayer::offline_fallback(fallback_name),
    }
}

impl App {
    /// 这个版本单独的启动参数；没设置过时全部跟随全局。
    pub(crate) fn version_cfg(&self, row_id: &str) -> VersionLaunch {
        self.play.versions.get(row_id).cloned().unwrap_or_default()
    }

    /// 获取当前其他存活会话已预留的堆内存总量（MB），短缓存避免每帧加文件锁。
    pub(crate) fn reserved_memory_mb(&mut self) -> u32 {
        if let Some((mb, at)) = self.play.reserved_cache
            && at.elapsed() < Duration::from_secs(if self.any_game() { 2 } else { 5 })
        {
            return mb;
        }
        let mb = tuning::reserved_memory_mb(&self.root);
        self.play.reserved_cache = Some((mb, Instant::now()));
        mb
    }

    /// 全局设置叠上这个版本自己的设置（包含当前多开预留内存）。
    pub(crate) fn tuning_settings(
        &self,
        cfg: &VersionLaunch,
        reserved_mb: u32,
    ) -> tuning::Settings {
        tuning::Settings {
            memory_mb: cfg.memory.map_or(self.prefs.memory, MemoryPick::memory_mb),
            min_memory_mb: None,
            gc: cfg.gc.unwrap_or(self.prefs.gc),
            extra: tuning::split_args(cfg.jvm_args.as_deref().unwrap_or(&self.prefs.jvm_args)),
            reserved_mb,
            ..Default::default()
        }
    }

    /// 指定路径的 Java：先在检测到的里找，找不到再读一次它的版本。
    pub(crate) fn java_at(&mut self, path: &std::path::Path) -> Option<java::JavaRuntime> {
        let same = |runtime: &java::JavaRuntime| {
            runtime.path == path
                || nailong_core::paths::canonical(&runtime.path).ok()
                    == nailong_core::paths::canonical(path).ok()
        };
        if let Some(found) = self
            .env
            .javas
            .iter()
            .chain(&self.env.extra_javas)
            .find(|r| same(r))
        {
            return Some(found.clone());
        }
        let runtime = java::probe(path).ok()?;
        self.env.extra_javas.push(runtime.clone());
        Some(runtime)
    }

    /// 这个版本启动时会用的堆和 GC 参数，和 `launch` 的算法相同；只在缓存失效时读盘。
    pub(crate) fn tuning_for(&mut self, row: &Row) -> Option<tuning::Plan> {
        let cfg = self.version_cfg(&row.id);
        self.plan_for(row, &cfg).map(|(plan, _)| plan)
    }

    /// 缓存按「版本 + 指定的 Java + 已预留内存」区分：多开或换 Java 时参数栏实时更新。
    pub(crate) fn tuning_key(row_id: &str, cfg: &VersionLaunch, reserved_mb: u32) -> String {
        format!("{row_id}\u{1f}{:?}\u{1f}{reserved_mb}", cfg.java)
    }

    /// 按给定的启动参数（可以是还没保存的草稿）算出会用的 JVM 参数和 Java。
    pub(crate) fn plan_for(
        &mut self,
        row: &Row,
        cfg: &VersionLaunch,
    ) -> Option<(tuning::Plan, java::JavaRuntime)> {
        let reserved_mb = self.reserved_memory_mb();
        let key = Self::tuning_key(&row.id, cfg, reserved_mb);
        if !self.play.tuning_cache.contains_key(&key) {
            let game_dir = row.game_dir.clone();
            let chosen = cfg.java.as_deref().and_then(|path| self.java_at(path));
            let entry = if cfg.java.is_some() && chosen.is_none() {
                None
            } else {
                tuning::workload(
                    &self.root,
                    &row.profile,
                    &game_dir,
                    &self.env.javas,
                    chosen.as_ref(),
                )
                .ok()
                .map(|(work, java)| {
                    let learned = learned::load(&self.root, &row.profile, &game_dir);
                    (work, java, learned)
                })
            };
            self.env.machine = tuning::Machine::detect();
            self.play.tuning_cache.insert(key.clone(), entry);
        }
        let (work, java, learned) = self.play.tuning_cache.get(&key)?.as_ref()?;
        let settings = tuning::Settings {
            bench: self
                .env
                .bench
                .as_ref()
                .and_then(|store| store.verdict(java)),
            learned: learned.clone(),
            ..self.tuning_settings(cfg, reserved_mb)
        };
        Some((
            tuning::plan(&self.env.machine, work, &settings),
            java.clone(),
        ))
    }

    /// 缓存里这个版本当前设置对应的那一条。
    pub(crate) fn tuning_entry(&self, row_id: &str) -> Option<&TuningEntry> {
        let cfg = self.version_cfg(row_id);
        let reserved_mb = self.play.reserved_cache.map_or(0, |(mb, _)| mb);
        let exact = Self::tuning_key(row_id, &cfg, reserved_mb);
        if let Some(entry) = self.play.tuning_cache.get(&exact) {
            return entry.as_ref();
        }
        let prefix = format!("{row_id}\u{1f}{:?}\u{1f}", cfg.java);
        self.play
            .tuning_cache
            .iter()
            .find(|(k, _)| k.starts_with(&prefix))
            .and_then(|(_, v)| v.as_ref())
    }

    /// 例如「内存 5 GB（自动）」。
    pub(crate) fn memory_label(&mut self, row: &Row) -> String {
        match self.tuning_for(row) {
            Some(plan) if plan.auto_memory => format!("内存 {}（自动）", tuning::gb(plan.heap_mb)),
            Some(plan) => format!("内存 {}", tuning::gb(plan.heap_mb)),
            None => match self.prefs.memory {
                Some(mb) => format!("内存 {}", tuning::gb(mb)),
                None => "内存自动".into(),
            },
        }
    }

    /// 这个版本的游戏在不在运行。
    pub(crate) fn is_running(&self, row_id: &str) -> bool {
        self.play.sessions.iter().any(|s| s.row_id == row_id)
    }

    /// 有没有游戏在运行（哪个版本都算）。
    pub(crate) fn any_game(&self) -> bool {
        !self.play.sessions.is_empty()
    }

    pub(crate) fn session(&self, row_id: &str) -> Option<&Session> {
        self.play.sessions.iter().find(|s| s.row_id == row_id)
    }

    pub(crate) fn session_by_id(&self, id: launch::SessionId) -> Option<&Session> {
        self.play.sessions.iter().find(|s| s.id == id)
    }

    pub(crate) fn sessions_for_row(&self, row_id: &str) -> Vec<&Session> {
        self.play
            .sessions
            .iter()
            .filter(|s| s.row_id == row_id)
            .collect()
    }

    pub(crate) fn is_account_running_on_row(&self, row_id: &str, key: &launch::AccountKey) -> bool {
        self.play
            .sessions
            .iter()
            .any(|s| s.row_id == row_id && &s.player.account_key == key)
    }

    /// 若有本进程活跃会话正在游玩指定单人世界，返回玩家名。
    pub(crate) fn world_running_by(
        &self,
        game_dir: &std::path::Path,
        world: &str,
    ) -> Option<String> {
        let wanted_key = lock::path_identity_key(game_dir);
        self.play.sessions.iter().find_map(|s| {
            let matches_world = matches!(&s.target, Some(LaunchTarget::World(w)) if w == world);
            if matches_world && lock::path_identity_key(&s.game_dir) == wanted_key {
                Some(s.player.name.clone())
            } else {
                None
            }
        })
    }

    /// 解析某个版本本次启动要使用的账户（遵守单版本绑定与智能让位规则）。
    pub(crate) fn resolve_launch_account(
        &self,
        row_id: &str,
        account_override: Option<&str>,
    ) -> SessionPlayer {
        let active_on_row: Vec<launch::AccountKey> = self
            .play
            .sessions
            .iter()
            .filter(|s| s.row_id == row_id)
            .map(|s| s.player.account_key.clone())
            .collect();
        let bound = self
            .play
            .versions
            .get(row_id)
            .and_then(|cfg| cfg.account.as_deref());
        resolve_account_pure(
            &self.accounts,
            &active_on_row,
            bound,
            account_override,
            &self.prefs.username,
        )
    }

    /// 添加或复用同名离线账户（走 `Accounts::update_locked` 事务），绝不篡改 `accounts.current` 或 `VersionLaunch.account`。
    pub(crate) fn ensure_offline_account_preserving_current(
        &mut self,
        name: &str,
    ) -> Result<String, String> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err("请输入玩家名".into());
        }
        if trimmed.chars().count() > 16 || trimmed.chars().any(char::is_control) {
            return Err("玩家名需为 1–16 个字符，且不能包含控制字符".into());
        }
        let key = launch::AccountKey::offline(trimmed);
        let outcome = nailong_core::accounts::Accounts::update_locked(&self.root, |fresh| {
            let id = if let Some(existing) = fresh
                .list
                .iter()
                .find(|a| launch::AccountKey::from_account(a) == key)
            {
                existing.id.clone()
            } else {
                let prev = fresh.current.clone();
                let id = fresh.add(nailong_core::accounts::Account::offline(trimmed));
                fresh.current = prev;
                id
            };
            (id, fresh.clone())
        })
        .map_err(|e| format!("账户没能保存：{e}"))?;
        self.accounts = outcome.1;
        Ok(outcome.0)
    }

    /// 缓存式检查目录是否存在跨进程活跃会话锁（2.5s TTL，避免渲染帧每帧打磁盘 syscall）。
    pub(crate) fn has_active_row_lease_cached(
        &self,
        profile: &str,
        game_dir: &std::path::Path,
    ) -> bool {
        const TTL: Duration = Duration::from_millis(2500);
        let key = (profile.to_string(), game_dir.to_path_buf());
        if let Some((active, checked_at)) = self.play.row_lease_cache.borrow().get(&key)
            && checked_at.elapsed() < TTL
        {
            return *active;
        }
        let active = launch::has_active_row_lease_for(&self.root, profile, game_dir);
        self.play
            .row_lease_cache
            .borrow_mut()
            .insert(key, (active, Instant::now()));
        active
    }

    pub(crate) fn invalidate_row_lease_cache(&self) {
        self.play.row_lease_cache.borrow_mut().clear();
    }

    /// 现在不能启动这个版本的原因；`None` 表示可以。允许多开，仅拦截后台写盘冲突。
    pub(crate) fn launch_block(&self, row: &Row) -> Option<String> {
        let touching = match self.busy {
            Some(Task::Bench) | Some(Task::Files) => true,
            Some(Task::Install) => self.busy_row.as_deref() == Some(row.id.as_str()),
            Some(Task::Mods) => self
                .busy_row
                .as_deref()
                .or_else(|| self.content.row.as_ref().map(|t| t.id.as_str()))
                .is_some_and(|id| id == row.id),
            Some(Task::Java) | Some(Task::Export) | None => false,
        };
        touching.then(|| self.busy_reason().to_string())
    }

    /// 启动当前选中的版本，停在主菜单。
    pub(crate) fn start_launch(&mut self) {
        if let Some(row) = self.selected_row() {
            self.launch_row(&row, None);
        }
    }

    /// 启动一个版本；`quick` 不为空时直接进那个世界或服务器。
    pub(crate) fn launch_row(&mut self, row: &Row, quick: Option<launch::QuickPlay>) {
        self.launch_row_with(row, None, quick, false);
    }

    /// 完整的多开启动入口：支持指定临时账户覆写、QuickPlay 目标与显式强制同号双开。
    pub(crate) fn launch_row_with(
        &mut self,
        row: &Row,
        account_override: Option<String>,
        quick: Option<launch::QuickPlay>,
        force_duplicate: bool,
    ) {
        if let Some(reason) = self.launch_block(row) {
            self.error = Some(reason);
            return;
        }
        if row.health.missing > 0 {
            self.error = Some("这个版本缺少文件，先补全再启动".into());
            return;
        }
        let cfg = self.version_cfg(&row.id);
        let required = launch::required_java_for(&self.root, &row.profile).unwrap_or(8);
        match &cfg.java {
            Some(path) => match self.java_at(path) {
                Some(java) if java.major < required => {
                    self.error = Some(format!(
                        "这个版本需要 Java {required}，启动参数里指定的是 Java {}；在启动参数里换一个",
                        java.major
                    ));
                    return;
                }
                Some(_) => {}
                None => {
                    self.error = Some(format!(
                        "启动参数里指定的 Java 不见了：{}；在启动参数里换一个",
                        path.display()
                    ));
                    return;
                }
            },
            None => {
                if !self.env.javas.iter().any(|java| java.major >= required) {
                    self.refresh_java();
                }
                if !self.env.javas.iter().any(|java| java.major >= required) {
                    if self.busy.is_some() {
                        self.error = Some(format!(
                            "这个版本需要 Java {required}，现在没有；{}",
                            self.busy_reason()
                        ));
                        return;
                    }
                    let component = launch::java_requirement(&self.root, &row.profile)
                        .ok()
                        .and_then(|(_, component)| component);
                    self.start_java_download(
                        required,
                        component,
                        Some(PendingLaunch {
                            row_id: row.id.clone(),
                            account_override,
                            quick,
                            force_duplicate,
                        }),
                    );
                    return;
                }
            }
        }

        let player = self.resolve_launch_account(&row.id, account_override.as_deref());
        let active_identities: Vec<(String, launch::AccountKey)> = self
            .play
            .sessions
            .iter()
            .map(|s| (s.row_id.clone(), s.player.account_key.clone()))
            .collect();
        let policy = check_identity_policy(
            &active_identities,
            &row.id,
            &player.account_key,
            force_duplicate,
        );
        if policy == LaunchIdentityPolicy::BlockSameRowSameIdentity {
            self.notice = Some(format!(
                "「{}」已经在这个版本运行了，请换个账户或用「多开 / 换号启动」",
                player.name
            ));
            return;
        }

        // QuickPlay 单人世界防撞：先查本进程会话，再申请独立世界租约。
        let world_lease = if let Some(launch::QuickPlay::World(world)) = &quick {
            if let Some(who) = self.world_running_by(&row.game_dir, world) {
                self.error = Some(format!(
                    "「{who}」正在游玩「{world}」，如需联机请先启动到主菜单再进局域网"
                ));
                return;
            }
            match launch::acquire_world_lease(&row.game_dir, world) {
                Ok(Some(guard)) => Some(guard),
                Ok(None) => {
                    self.error = Some(format!(
                        "世界「{world}」正被其他游戏进程占用，如需联机请先启动到主菜单再进局域网"
                    ));
                    return;
                }
                Err(e) => {
                    self.error = Some(format!("无法锁定世界「{world}」：{e}"));
                    return;
                }
            }
        } else {
            None
        };

        let session_id = self.play.alloc_session_id();
        let session_tag = format!("{}-s{}", self.play.launcher_nonce, session_id.0);
        let row_lease =
            match launch::acquire_row_shared_leases(&self.root, &row.profile, &row.game_dir) {
                Ok(Some(guard)) => Some(guard),
                Ok(None) => {
                    self.error = Some("这个版本正在被修改或整理，完成后再启动".into());
                    return;
                }
                Err(e) => {
                    self.error = Some(format!("无法锁定版本目录：{e}"));
                    return;
                }
            };
        self.invalidate_row_lease_cache();
        let log_path = launch::log_path_for_session(&self.root, &row.profile, &session_tag);
        let mut active_logs: Vec<PathBuf> =
            self.play.sessions.iter().map(|s| s.log.clone()).collect();
        active_logs.push(log_path.clone());
        launch::prune_old_logs(&self.root, &active_logs);

        self.error = None;
        self.play.missing_mod = None;
        self.notice = if policy == LaunchIdentityPolicy::AllowWithCrossRowNotice {
            Some("已启动；同一账号同时连同一服务器可能会被顶号".into())
        } else {
            None
        };
        self.play.recovery = None;
        self.selected = Some(row.id.clone());
        self.remember_selection();
        let target = LaunchTarget::from_quick_play(quick.as_ref());
        let world_hint = target
            .as_ref()
            .and_then(|t| t.world_folder().map(str::to_string));
        self.log.push(match &target {
            Some(target) => format!("启动 {}（{}）→ {}", row.id, player.name, target.label()),
            None => format!("启动 {}（{}）", row.id, player.name),
        });
        self.play.push_record(log::LaunchRecord {
            session_id: Some(session_id),
            row_id: row.id.clone(),
            label: row.id.clone(),
            player: player.clone(),
            log: log_path.clone(),
            game_dir: row.game_dir.clone(),
            started: std::time::SystemTime::now(),
            ended: None,
            pid: None,
            crash_report: None,
            missing_mod: None,
            outcome: log::Outcome::Running,
        });
        let reserved_memory_mb = self.reserved_memory_mb();
        self.play.reserved_cache = None;
        self.play
            .tuning_cache
            .retain(|key, _| !key.starts_with(&format!("{}\u{1f}", row.id)));
        if let Some(plan) = self.tuning_for(row) {
            self.log
                .push(format!("JVM {}，{}", plan.headline(), plan.basis));
            self.log
                .extend(plan.warnings.iter().map(|w| format!("注意：{w}")));
        }

        let root = self.root.clone();
        let tuning = self.tuning_settings(&cfg, reserved_memory_mb);
        let [width, height] = cfg.window();
        let java_path = cfg.java.clone();
        let account_id = player.account_id.clone();
        let fallback_name = player.name.clone();
        let version_label = row.id.clone();
        let embed_shots = self.prefs.embed_shots;
        let (tx, rx) = mpsc::channel();
        self.play.sessions.push(Session {
            id: session_id,
            row_id: row.id.clone(),
            player,
            started: Instant::now(),
            started_at: unix_now(),
            handle: None,
            rx,
            target,
            log: log_path.clone(),
            game_dir: row.game_dir.clone(),
            window_seen: false,
            _world_lease: world_lease,
            _row_lease: row_lease,
        });
        let row = row.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            use nailong_core::accounts::{self, Ready};
            let send = |msg: SessionMsg| {
                let _ = tx.send(msg);
                ctx.request_repaint();
            };
            let identity = match &account_id {
                Some(id) => match accounts::ready(&root, id) {
                    Ok(Ready::Go(identity)) => identity,
                    Ok(Ready::Relogin { id, reason }) => {
                        send(SessionMsg::NeedRelogin {
                            id: session_id,
                            account_id: id,
                            reason,
                        });
                        return;
                    }
                    Err(e) => {
                        send(SessionMsg::Failed {
                            id: session_id,
                            error: e.to_string(),
                        });
                        return;
                    }
                },
                None => accounts::Identity {
                    uuid: launch::offline_uuid(&fallback_name),
                    name: fallback_name,
                    access_token: None,
                    xuid: None,
                    client_id: None,
                    user_type: "legacy",
                    external: None,
                    kind: "离线".into(),
                },
            };
            let injector = match &identity.external {
                Some(external) => match nailong_core::yggdrasil::injector_jar(&root) {
                    Ok(jar) => Some(launch::Injector {
                        jar,
                        api: external.api.clone(),
                        metadata: external.metadata.clone(),
                    }),
                    Err(e) => {
                        send(SessionMsg::Failed {
                            id: session_id,
                            error: format!("authlib-injector 下载失败：{e}"),
                        });
                        return;
                    }
                },
                None => None,
            };
            let opts = LaunchOptions {
                username: identity.name.clone(),
                uuid: Some(identity.uuid.clone()),
                access_token: identity.access_token.clone(),
                xuid: identity.xuid.clone(),
                client_id: identity.client_id.clone(),
                user_type: Some(identity.user_type.to_string()),
                injector,
                shots: Some(nailong_core::shots::Tag {
                    version: version_label,
                    player: identity.name.clone(),
                    player_uuid: identity.uuid.clone(),
                    account: identity.kind.clone(),
                    embed: embed_shots,
                    session_id: Some(session_id.0),
                    world_hint: world_hint.clone(),
                }),
                memory_mb: tuning.memory_mb,
                gc: tuning.gc,
                jvm_args: tuning.extra,
                game_dir: Some(row.game_dir.clone()),
                java: java_path,
                width,
                height,
                quick_play: quick,
                log_path: Some(log_path.clone()),
                session_tag: Some(session_tag),
                session_id: Some(session_id),
                world_hint,
                reserved_memory_mb,
                ..Default::default()
            };
            let game = match launch::start(&root, &row.profile, &opts) {
                Ok(game) => game,
                Err(e) => {
                    send(SessionMsg::Failed {
                        id: session_id,
                        error: e.to_string(),
                    });
                    return;
                }
            };
            let actual_log = game.log.clone();
            let handle = game.handle();
            let pid = handle.pid();
            send(SessionMsg::Started {
                id: session_id,
                handle: handle.clone(),
                log_path: actual_log.clone(),
            });
            // 窗口出来或进程退出时立刻结束探测线程。
            {
                let (handle, ctx) = (handle.clone(), ctx.clone());
                std::thread::spawn(move || {
                    for _ in 0..600 {
                        if handle.window_shown() || handle.stopping() || handle.exited() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(500));
                    }
                    ctx.request_repaint();
                });
            }
            let started_wall = std::time::SystemTime::now();
            let msg = match game.wait() {
                Ok(0) => SessionMsg::Exited {
                    id: session_id,
                    code: 0,
                    reason: None,
                    missing_mod: None,
                    crash_report: None,
                },
                Ok(code) if handle.stopping() => SessionMsg::Exited {
                    id: session_id,
                    code,
                    reason: None,
                    missing_mod: None,
                    crash_report: None,
                },
                Ok(code) => {
                    let (reason, missing_mod) = read_log_tail_2mb(&actual_log)
                        .map(|text| (launch::diagnose(&text), launch::diagnose_missing_mod(&text)))
                        .unwrap_or((None, None));
                    let crash_report = handle
                        .crash_report()
                        .map(|p| {
                            if p.is_absolute() {
                                p
                            } else {
                                row.game_dir.join(p)
                            }
                        })
                        .filter(|p| p.is_file())
                        .or_else(|| find_crash_fallback(&row.game_dir, pid, started_wall));
                    SessionMsg::Exited {
                        id: session_id,
                        code,
                        reason,
                        missing_mod,
                        crash_report,
                    }
                }
                Err(e) => SessionMsg::Failed {
                    id: session_id,
                    error: e.to_string(),
                },
            };
            send(msg);
        });
    }

    /// 精确结束单个运行中的会话。
    pub(crate) fn stop_game(&mut self, id: launch::SessionId) {
        if let Some(session) = self.play.sessions.iter().find(|s| s.id == id) {
            match &session.handle {
                Some(handle) => {
                    handle.stop();
                    self.log.push(format!(
                        "结束 {}（{}）",
                        session.row_id, session.player.name
                    ));
                }
                None => {
                    self.play.stop_pending.insert(id);
                }
            }
        }
        if self.play.stop_confirm == Some(id) {
            self.play.stop_confirm = None;
        }
    }

    /// 每帧收游戏那边的消息，严格按 `SessionId` 定位会话。
    pub(crate) fn poll_sessions(&mut self, ctx: &egui::Context) {
        if self.play.sessions.is_empty() {
            return;
        }
        let mut events: Vec<SessionMsg> = Vec::new();
        let mut window_shown = false;
        let mut starting = false;
        for session in &mut self.play.sessions {
            let sid = session.id;
            let mut saw_final = false;
            loop {
                match session.rx.try_recv() {
                    Ok(msg) => {
                        if msg.is_final() {
                            saw_final = true;
                        }
                        events.push(msg);
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        if !saw_final {
                            events.push(SessionMsg::Failed {
                                id: sid,
                                error: "启动中断了".into(),
                            });
                        }
                        break;
                    }
                }
            }
            if let Some(handle) = &session.handle {
                if handle.window_shown() && !session.window_seen {
                    session.window_seen = true;
                    window_shown = true;
                }
                if !session.window_seen && session.started.elapsed().as_secs() <= 120 {
                    starting = true;
                }
            } else if session.started.elapsed().as_secs() <= 120 {
                starting = true;
            }
        }
        if window_shown
            && self.prefs.minimize_on_launch
            && !self.play.minimize.launcher_caused
            && ctx.input(|i| i.viewport().minimized) != Some(true)
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            self.play.minimize.mark_minimized();
        }
        let mut finished: BTreeSet<launch::SessionId> = BTreeSet::new();
        let mut finished_rows: Vec<String> = Vec::new();
        for msg in events {
            let sid = msg.id();
            let Some(pos) = self.play.sessions.iter().position(|s| s.id == sid) else {
                continue;
            };
            let (row_id, player_name, started, started_at, game_dir, stopping) = {
                let s = &self.play.sessions[pos];
                (
                    s.row_id.clone(),
                    s.player.name.clone(),
                    s.started,
                    s.started_at,
                    s.game_dir.clone(),
                    s.handle.as_ref().is_some_and(|h| h.stopping()),
                )
            };
            match msg {
                SessionMsg::Started {
                    handle, log_path, ..
                } => {
                    if self.play.stop_pending.remove(&sid) {
                        handle.stop();
                    }
                    let pid = handle.pid();
                    if let Some(s) = self.play.sessions.iter_mut().find(|s| s.id == sid) {
                        s.log = log_path.clone();
                        s.handle = Some(handle);
                    }
                    if let Some(rec) = self.play.record_mut(sid) {
                        rec.log = log_path;
                        rec.pid = Some(pid);
                    }
                    self.play.reserved_cache = None;
                }
                SessionMsg::Exited {
                    code,
                    reason,
                    missing_mod,
                    crash_report,
                    ..
                } => {
                    finished.insert(sid);
                    finished_rows.push(row_id.clone());
                    let ended = std::time::SystemTime::now();
                    if let Some(rec) = self.play.record_mut(sid) {
                        rec.outcome = log::Outcome::Exited(code);
                        rec.ended = Some(ended);
                        rec.missing_mod = missing_mod.clone();
                        if crash_report.is_some() {
                            rec.crash_report = crash_report;
                        }
                    }
                    let seconds = started.elapsed().as_secs();
                    let recorded = if stopping && code != 0 { 1 } else { code };
                    let stat = nailong_core::played::record(
                        &self.root, &row_id, started_at, seconds, recorded,
                    )
                    .ok();
                    if let Some(stat) = &stat {
                        self.play.stats.insert(row_id.clone(), stat.clone());
                    }
                    self.accounts = nailong_core::accounts::Accounts::load(&self.root);
                    self.gallery.stale = true;
                    self.home.cache = None;
                    self.home.verified = None;
                    self.play.tuning_cache.clear();
                    self.play.reserved_cache = None;
                    if stopping {
                        self.notice = Some(format!("已结束「{row_id} · {player_name}」"));
                    } else if code == 0 {
                        self.notice = Some(format!(
                            "「{row_id} · {player_name}」已退出 · 玩了 {}",
                            nailong_core::played::human(seconds)
                        ));
                    } else {
                        self.log
                            .push(format!("{row_id}（{player_name}）异常退出（代码 {code}）"));
                        self.play.error_session = Some(sid);
                        self.play.missing_mod = missing_mod.map(|m| (row_id.clone(), m));
                        self.error = Some(match reason {
                            Some(reason) => format!("游戏异常退出（代码 {code}）：{reason}"),
                            None => {
                                format!("游戏异常退出（代码 {code}），日志里标红的是出错的地方")
                            }
                        });
                        self.play.recovery = stat
                            .as_ref()
                            .and_then(|stat| Recovery::find(&row_id, &game_dir, stat.last_good));
                    }
                }
                SessionMsg::Failed { error, .. } => {
                    finished.insert(sid);
                    if let Some(rec) = self.play.record_mut(sid) {
                        rec.outcome = log::Outcome::Failed(error.clone());
                        rec.ended = Some(std::time::SystemTime::now());
                    }
                    self.accounts = nailong_core::accounts::Accounts::load(&self.root);
                    self.play.reserved_cache = None;
                    self.play.error_session = Some(sid);
                    self.error = Some(format!("启动失败：{error}"));
                    self.log.push(format!("启动失败: {error}"));
                }
                SessionMsg::NeedRelogin {
                    account_id, reason, ..
                } => {
                    finished.insert(sid);
                    if let Some(rec) = self.play.record_mut(sid) {
                        rec.outcome = log::Outcome::Failed(reason.clone());
                        rec.ended = Some(std::time::SystemTime::now());
                    }
                    self.accounts = nailong_core::accounts::Accounts::load(&self.root);
                    self.play.reserved_cache = None;
                    self.log.push(format!("账户要重新登录：{reason}"));
                    self.relogin(&account_id, Some(reason));
                }
            }
        }
        if !finished.is_empty() {
            self.play.sessions.retain(|s| !finished.contains(&s.id));
            self.invalidate_row_lease_cache();
            for id in &finished {
                self.play.stop_pending.remove(id);
                if self.play.stop_confirm == Some(*id) {
                    self.play.stop_confirm = None;
                }
                if self.play.stop_modal == Some(*id) {
                    self.play.stop_modal = None;
                }
            }
            self.sort_rows();
            // 按版本独立自动备份：该版本的最后一局退出且无跨进程占锁时入队备份。
            if self.worlds.backup.enabled {
                finished_rows.sort();
                finished_rows.dedup();
                for row_id in finished_rows {
                    if !self.is_running(&row_id)
                        && self.row(&row_id).is_some_and(|r| {
                            !launch::has_active_row_lease_for(&self.root, &r.profile, &r.game_dir)
                        })
                    {
                        self.enqueue_row_backup(&row_id);
                    }
                }
                self.pump_backup_queue();
            }
            if self.play.sessions.is_empty() {
                self.play.stop_pending.clear();
                if !self.play.closing_after_sessions
                    && !self.play.pending_force_close
                    && self.play.minimize.take_restore()
                {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                }
            }
            self.notify_if_away(ctx);
        }
        if starting {
            ctx.request_repaint_after(Duration::from_millis(500));
        } else if !self.play.sessions.is_empty() && self.window_focused {
            ctx.request_repaint_after(Duration::from_secs(20));
        }
    }

    /// 集中判断当前是否有任何会写盘/破坏数据的后台任务在运行。
    pub(crate) fn has_active_destructive_work(&self) -> bool {
        self.busy.is_some()
            || self.worlds.busy
            || self.rollback.busy
            || self.chunks.as_ref().is_some_and(|c| c.is_busy())
            || self.duplicate.as_ref().is_some_and(|d| d.is_busy())
    }

    pub(crate) fn should_prompt_close(&self) -> bool {
        self.any_game() || self.has_active_destructive_work()
    }

    /// 托管退出与强制退出收尾：
    /// - `pending_force_close`：等待全部破坏性写盘任务安全结束后立刻放行关闭；
    /// - `closing_after_sessions`：等待所有游戏退出、无写盘任务且备份队列排空后自动退出。
    pub(crate) fn maybe_finish_deferred_close(&mut self, ctx: &egui::Context) {
        if self.play.pending_force_close && !self.has_active_destructive_work() {
            self.play.pending_force_close = false;
            self.play.closing_after_sessions = false;
            self.play.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.play.closing_after_sessions
            && self.play.sessions.is_empty()
            && !self.has_active_destructive_work()
            && self.worlds.pending_backup_rows.is_empty()
        {
            self.play.closing_after_sessions = false;
            self.play.allow_close = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }

    /// 侧栏右键或 `Ctrl+K` 发起结束单个实例时的轻量确认弹窗。
    pub(crate) fn stop_confirm_overlay(&mut self, ctx: &egui::Context) {
        let Some(sid) = self.play.stop_modal else {
            return;
        };
        let Some((row_id, player_name, target)) = self.session_by_id(sid).map(|s| {
            (
                s.row_id.clone(),
                s.player.name.clone(),
                s.target.as_ref().map(|t| t.label().to_string()),
            )
        }) else {
            self.play.stop_modal = None;
            return;
        };
        let mut confirm = false;
        let mut cancel = false;
        let ((), dismissed) = dialog(ctx, "stop_session_confirm", 396.0, |ui| {
            let subtitle = match &target {
                Some(t) => format!("版本「{row_id}」· 玩家「{player_name}」· {t}"),
                None => format!("版本「{row_id}」· 玩家「{player_name}」"),
            };
            dialog_title(ui, "结束这个游戏实例？", &subtitle);
            ui.add_space(10.0);
            ui.label(
                egui::RichText::new("强制结束进程可能丢失未保存的进度，正常退出请在游戏内操作。")
                    .size(13.0)
                    .color(t::sub()),
            );
            ui.add_space(18.0);
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if danger_button(ui, "确认结束", 96.0, 34.0).clicked() {
                        confirm = true;
                    }
                    ui.add_space(6.0);
                    if motion::secondary_sized(ui, "取消", true, 72.0, 34.0, 13.0).clicked() {
                        cancel = true;
                    }
                });
            });
        });
        if dismissed || cancel {
            self.play.stop_modal = None;
        } else if confirm {
            self.play.stop_modal = None;
            self.stop_game(sid);
        }
    }
}

/// 仅从文件末尾读取最多 2 MiB，避免超大日志把内存撑爆。
fn read_log_tail_2mb(path: &std::path::Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    const MAX: u64 = 2 << 20;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > MAX {
        file.seek(SeekFrom::End(-(MAX as i64))).ok()?;
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn find_crash_fallback(
    game_dir: &std::path::Path,
    pid: u32,
    since: std::time::SystemTime,
) -> Option<PathBuf> {
    let now = std::time::SystemTime::now();
    if let Some(hs) = log::find_valid_hs_err(game_dir, pid, since, Some(now)) {
        return Some(hs);
    }
    let cutoff = since
        .checked_sub(Duration::from_secs(2))
        .unwrap_or(std::time::UNIX_EPOCH);
    let upper = now + Duration::from_secs(2);
    let mut matches: Vec<PathBuf> = Vec::new();
    for (dir, prefix, ext) in [
        (game_dir.join("crash-reports"), "crash-", "txt"),
        (game_dir.to_path_buf(), "hs_err_pid", "log"),
    ] {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with(prefix) || !name.ends_with(ext) {
                continue;
            }
            if let Some(modified) = entry.metadata().ok().and_then(|m| m.modified().ok())
                && modified >= cutoff
                && modified <= upper
            {
                matches.push(entry.path());
            }
        }
    }
    // 时间窗内仅存在唯一候选时才采用，避免多开互串。
    match matches.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

pub(crate) fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// 一局正在进行的游戏。
pub(crate) struct Session {
    pub(crate) id: launch::SessionId,
    /// 版本行的 id（版本名）。
    pub(crate) row_id: String,
    pub(crate) player: SessionPlayer,
    pub(crate) started: Instant,
    /// 开始的时刻（Unix 秒），记游玩时长用。
    pub(crate) started_at: u64,
    /// 进程起来以后才有；之前在准备（刷新凭证、解压文件）。
    pub(crate) handle: Option<launch::Handle>,
    rx: mpsc::Receiver<SessionMsg>,
    /// 直接进的世界或服务器。
    pub(crate) target: Option<LaunchTarget>,
    /// 这一局的游戏输出。
    pub(crate) log: PathBuf,
    pub(crate) game_dir: PathBuf,
    /// 已经看到过窗口出来。
    window_seen: bool,
    /// 世界级与版本级租约，随会话 Drop 自动释放。
    _world_lease: Option<lock::LeaseGuard>,
    _row_lease: Option<launch::RowLease>,
}

/// 一局游戏走到哪了。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Phase {
    /// 刷新凭证、解压文件，进程还没起来。
    Preparing,
    /// 进程起来了，窗口还没出来。
    Starting,
    /// 窗口出来了。
    Running,
    /// 按过结束，等它退出。
    Stopping,
}

impl Session {
    /// 截图和冒烟测试用的假会话：看起来在运行，没有真的进程。
    #[cfg(any(test, debug_assertions))]
    pub(crate) fn debug(id: launch::SessionId, row: &Row, player: SessionPlayer) -> Self {
        let (tx, rx) = mpsc::channel();
        std::mem::forget(tx);
        Self {
            id,
            row_id: row.id.clone(),
            player,
            started: Instant::now() - Duration::from_secs(13 * 60),
            started_at: unix_now() - 13 * 60,
            handle: None,
            rx,
            target: None,
            log: PathBuf::new(),
            game_dir: row.game_dir.clone(),
            window_seen: true,
            _world_lease: None,
            _row_lease: None,
        }
    }

    pub(crate) fn phase(&self) -> Phase {
        match &self.handle {
            #[cfg(any(test, debug_assertions))]
            None if self.window_seen => Phase::Running,
            None => Phase::Preparing,
            Some(handle) if handle.stopping() => Phase::Stopping,
            Some(handle) if handle.window_shown() || self.started.elapsed().as_secs() > 120 => {
                Phase::Running
            }
            Some(_) => Phase::Starting,
        }
    }

    /// 「正在启动」「运行中 · 12 分钟」这样的一句。
    pub(crate) fn status(&self) -> String {
        match self.phase() {
            Phase::Preparing => "正在准备".into(),
            Phase::Starting => "正在启动".into(),
            Phase::Stopping => "正在结束".into(),
            Phase::Running => {
                let minutes = self.started.elapsed().as_secs() / 60;
                if minutes == 0 {
                    "运行中".into()
                } else {
                    format!("运行中 · {}", nailong_core::played::human(minutes * 60))
                }
            }
        }
    }

    /// 侧栏窄宽副行用的精简状态：运行满 1 分钟后直接显示时长，避免「Player · 运行中 · 13 分钟」被截断。
    pub(crate) fn short_status(&self) -> String {
        match self.phase() {
            Phase::Running => {
                let minutes = self.started.elapsed().as_secs() / 60;
                if minutes == 0 {
                    "运行中".into()
                } else {
                    nailong_core::played::human(minutes * 60)
                }
            }
            _ => self.status(),
        }
    }

    pub(crate) fn status_with_target(&self) -> String {
        match &self.target {
            Some(target) => format!("{} · {}", self.status(), target.label()),
            None => self.status(),
        }
    }
}

enum SessionMsg {
    Started {
        id: launch::SessionId,
        handle: launch::Handle,
        log_path: PathBuf,
    },
    Exited {
        id: launch::SessionId,
        code: i32,
        reason: Option<String>,
        missing_mod: Option<String>,
        crash_report: Option<PathBuf>,
    },
    Failed {
        id: launch::SessionId,
        error: String,
    },
    NeedRelogin {
        id: launch::SessionId,
        account_id: String,
        reason: String,
    },
}

impl SessionMsg {
    fn id(&self) -> launch::SessionId {
        match self {
            Self::Started { id, .. }
            | Self::Exited { id, .. }
            | Self::Failed { id, .. }
            | Self::NeedRelogin { id, .. } => *id,
        }
    }

    fn is_final(&self) -> bool {
        !matches!(self, Self::Started { .. })
    }
}

/// 游戏异常退出后的一条退路：上次正常游戏之后改过内容，可以退回到改之前。
#[derive(Clone)]
pub(crate) struct Recovery {
    pub(crate) row_id: String,
    pub(crate) game_dir: PathBuf,
    /// 要退回到的恢复点：上次正常游戏之后最早的那个。
    pub(crate) point: rollback::Snapshot,
    /// 那之后一共改过几次。
    pub(crate) changes: usize,
    /// 上次正常游戏是什么时候（Unix 秒）。
    pub(crate) last_good: u64,
}

impl Recovery {
    pub(crate) fn find(row_id: &str, game_dir: &std::path::Path, last_good: u64) -> Option<Self> {
        if last_good == 0 {
            return None;
        }
        let after: Vec<rollback::Snapshot> = rollback::list(game_dir)
            .ok()?
            .into_iter()
            .filter(|point| point.created_at > last_good && !is_safety_point(&point.reason))
            .collect();
        let point = after.iter().min_by_key(|point| point.created_at)?.clone();
        Some(Self {
            row_id: row_id.to_string(),
            game_dir: game_dir.to_path_buf(),
            point,
            changes: after.len(),
            last_good,
        })
    }
}

fn is_safety_point(reason: &str) -> bool {
    reason.contains("恢复前")
}

/// 开始游戏：每个版本的启动参数、算好的调参、多开会话与最近记录。
pub(crate) struct PlayState {
    pub(crate) launcher_nonce: String,
    pub(crate) next_session_id: u64,
    /// 每个版本的负载（Java、加载器、Mod 数）和实测记录，进页面和内容变化时重算。
    pub(crate) tuning_cache: HashMap<String, Option<TuningEntry>>,
    /// 已预留内存短缓存，避免每帧加文件锁读盘。
    pub(crate) reserved_cache: Option<(u32, Instant)>,
    /// 跨进程外部规范目录锁短缓存（2.5s TTL，键为 `(profile, game_dir)`）。
    pub(crate) row_lease_cache: std::cell::RefCell<HashMap<(String, PathBuf), (bool, Instant)>>,
    /// 每个版本单独的启动参数，键是版本行的 id。
    pub(crate) versions: BTreeMap<String, VersionLaunch>,
    /// 最近 24 条已结束记录 + 所有运行中会话，队首最新。
    pub(crate) records: VecDeque<log::LaunchRecord>,
    /// 正在运行的游戏。支持同版本异号与跨版本多开。
    pub(crate) sessions: Vec<Session>,
    /// 进程还没起来就按了结束的会话：起来以后马上结束。
    pub(crate) stop_pending: BTreeSet<launch::SessionId>,
    /// 等待确认「结束游戏」的具体会话（行内确认）。
    pub(crate) stop_confirm: Option<launch::SessionId>,
    /// 侧栏右键 / Ctrl+K 发起的结束实例确认弹窗。
    pub(crate) stop_modal: Option<launch::SessionId>,
    /// 最近一次异常退出/启动失败的会话 ID（报错 Toast「查看日志」优先定位它）。
    pub(crate) error_session: Option<launch::SessionId>,
    /// 崩溃识别出的缺失前置 `(row_id, mod_id)`。
    pub(crate) missing_mod: Option<(String, String)>,
    /// 每个版本玩了多久、上次什么时候玩的。
    pub(crate) stats: nailong_core::played::Played,
    /// 游戏异常退出后可以退回的恢复点。
    pub(crate) recovery: Option<Recovery>,
    /// 「退回改动」的确认窗口开着。
    pub(crate) recovery_open: bool,
    /// 启动器触发的最小化租约。
    pub(crate) minimize: MinimizeLease,
    /// 用户选择「最小化到后台」托管退出，全部游戏与备份完成后自动退出。
    pub(crate) closing_after_sessions: bool,
    /// 关闭确认弹窗开关。
    pub(crate) close_prompt: bool,
    /// 用户确认了强退但仍有破坏性写盘任务：等待其安全收尾后自动退出。
    pub(crate) pending_force_close: bool,
    /// 本帧已确认允许直接退出。
    pub(crate) allow_close: bool,
    /// Java 下完后接着启动的完整请求。
    pub(crate) launch_after_java: Option<PendingLaunch>,
}

impl PlayState {
    pub(crate) fn new(root: &Root) -> Self {
        Self {
            launcher_nonce: format!("{:x}-{:x}", std::process::id(), unix_now()),
            next_session_id: 1,
            tuning_cache: HashMap::new(),
            reserved_cache: None,
            row_lease_cache: std::cell::RefCell::new(HashMap::new()),
            versions: BTreeMap::new(),
            records: VecDeque::new(),
            sessions: Vec::new(),
            stop_pending: BTreeSet::new(),
            stop_confirm: None,
            stop_modal: None,
            error_session: None,
            missing_mod: None,
            stats: nailong_core::played::load(root),
            recovery: None,
            recovery_open: false,
            minimize: MinimizeLease::default(),
            closing_after_sessions: false,
            close_prompt: false,
            pending_force_close: false,
            allow_close: false,
            launch_after_java: None,
        }
    }

    pub(crate) fn alloc_session_id(&mut self) -> launch::SessionId {
        let id = launch::SessionId(self.next_session_id);
        self.next_session_id = self.next_session_id.saturating_add(1);
        id
    }

    /// 推入新记录；超过 24 条时仅淘汰尾部已结束记录，绝不挤掉运行中会话。
    pub(crate) fn push_record(&mut self, record: log::LaunchRecord) {
        self.records.push_front(record);
        while self.records.len() > MAX_RECORDS {
            let evict_idx = self
                .records
                .iter()
                .rposition(|r| !matches!(r.outcome, log::Outcome::Running));
            match evict_idx {
                Some(idx) => {
                    self.records.remove(idx);
                }
                None => break,
            }
        }
    }

    pub(crate) fn record_mut(&mut self, id: launch::SessionId) -> Option<&mut log::LaunchRecord> {
        self.records.iter_mut().find(|r| r.session_id == Some(id))
    }
}

impl App {
    /// 下载官方的 Java 运行时。`then_launch` 是下完后要原样续播的完整启动请求。
    pub(crate) fn start_java_download(
        &mut self,
        required: u32,
        component: Option<String>,
        then_launch: Option<PendingLaunch>,
    ) {
        if self.busy.is_some() {
            return;
        }
        self.error = None;
        self.notice = None;
        self.busy = Some(Task::Java);
        self.busy_row = None;
        self.cancel_requested = false;
        let token = cancel::reset();
        self.play.launch_after_java = then_launch;
        self.activity = Some(
            Activity::new(format!("Java {required} · 官方运行时"), "查找官方的 Java")
                .expect(crate::activity::plan::JAVA),
        );
        self.log.push(format!("下载 Java {required}"));
        let root = self.root.clone();
        let source = self.prefs.source.clone();
        let (tx, rx) = mpsc::channel();
        self.rx = Some(rx);
        cancel::spawn(token, move || {
            let progress = tx.clone();
            let sink = from_fn(move |p| {
                let _ = progress.send(Msg::Progress(p));
            });
            let result = nailong_core::http::Http::new(&source).and_then(|http| {
                let offer = nailong_core::runtime::find(&http, required, component.as_deref())?;
                nailong_core::runtime::install(&root, &http, &offer, &sink)
                    .map(|_| format!("Java {}（官方运行时 {}）", offer.major, offer.version))
            });
            let msg = match result {
                Ok(label) => Msg::JavaDone(Ok(label)),
                Err(Error::Cancelled) => Msg::JavaCancelled,
                Err(e) => Msg::JavaDone(Err(e.to_string())),
            };
            let _ = tx.send(msg);
        });
    }

    pub(crate) fn finish_java_download(&mut self, result: Result<String, String>) {
        self.busy = None;
        self.busy_row = None;
        self.rx = None;
        self.activity = None;
        self.cancel_requested = false;
        let then = self.play.launch_after_java.take();
        match result {
            Ok(label) => {
                self.refresh_java();
                self.play.tuning_cache.clear();
                self.log.push(format!("已装好 {label}"));
                self.notice = Some(format!("已装好 {label}"));
                if let Some(pending) = then {
                    if let Some(ref ov) = pending.account_override
                        && self.accounts.get(ov).is_none()
                    {
                        self.error = Some("之前选择的启动账户已不存在，请重新启动".into());
                        return;
                    }
                    if let Some(row) = self.rows.iter().find(|r| r.id == pending.row_id).cloned() {
                        self.launch_row_with(
                            &row,
                            pending.account_override,
                            pending.quick,
                            pending.force_duplicate,
                        );
                    }
                }
            }
            Err(e) if e.is_empty() => {
                self.notice = Some("已停止下载 Java；下载好的部分会留着，下次接着下".into());
            }
            Err(e) => {
                self.log.push(format!("Java 下载失败: {e}"));
                self.error = Some(format!("Java 没下载下来：{e}"));
            }
        }
    }
}
