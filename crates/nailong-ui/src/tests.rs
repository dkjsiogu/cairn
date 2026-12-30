//! 界面层的单元测试。

use crate::play::Recovery;
use crate::prelude::*;

fn temp_root(tag: &str) -> Root {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    Root::new(std::env::temp_dir().join(format!("nailong-ui-{tag}-{}-{nanos}", std::process::id())))
}

#[test]
fn windows_browser_arg_keeps_full_oauth_query() {
    let url = "https://login.microsoftonline.com/consumers/oauth2/v2.0/authorize?client_id=x&scope=XboxLive.signin%20offline_access&state=abc";
    let args = browser_launch_args(url);
    assert_eq!(args[1], url);
    assert!(args[1].contains("&scope=XboxLive.signin"));
}

#[test]
fn login_errors_are_actionable_not_raw_aadsts() {
    let scope =
        friendly_login_error("微软登录失败：invalid_request（AADSTS900144: scope is missing）");
    assert!(scope.contains("更新"));
    assert!(!scope.contains("AADSTS"));
    assert_eq!(
        friendly_login_error("微软登录失败：invalid_client"),
        "启动器的微软登录配置暂时不可用，请稍后重试"
    );
    assert_eq!(friendly_login_error("已取消登录"), "已取消登录");
}

#[test]
fn version_rows_read_the_cairn_record_or_guess() {
    let root = temp_root("info");
    let made = root.version_dir("生存");
    std::fs::create_dir_all(&made).unwrap();
    std::fs::write(
        made.join("生存.json"),
        r#"{"id":"生存","cairn":{"mc":"1.21.1","loader":"neoforge","loaderVersion":"21.1.209",
            "profile":"neoforge-21.1.209","pack":{"name":"城市","format":"mrpack"}}}"#,
    )
    .unwrap();
    let (mc, loader, version, pack) = version_info(&root, "生存");
    assert_eq!(
        (mc, loader, version, pack.map(|p| p.name)),
        (
            "1.21.1".to_string(),
            LoaderKind::NeoForge,
            Some("21.1.209".to_string()),
            Some("城市".to_string())
        )
    );
    // 别的启动器装的：没有记录，按 id 猜。
    let other = root.version_dir("fabric-loader-0.16.10-1.21.1");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join("fabric-loader-0.16.10-1.21.1.json"),
        r#"{"id":"fabric-loader-0.16.10-1.21.1"}"#,
    )
    .unwrap();
    let (mc, loader, version, pack) = version_info(&root, "fabric-loader-0.16.10-1.21.1");
    assert_eq!(
        (mc.as_str(), loader, version.as_deref(), pack),
        ("1.21.1", LoaderKind::Fabric, Some("0.16.10"), None)
    );
    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn removal_is_direct_child_only() {
    let root = temp_root("remove");
    std::fs::create_dir_all(root.versions().join("old")).unwrap();
    std::fs::write(root.versions().join("old").join("x"), b"x").unwrap();
    root.remove_version("old").unwrap();
    assert!(!root.versions().join("old").exists());
    assert!(root.remove_version("../outside").is_err());
    assert!(root.remove_version(".").is_err());
    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn prefs_keep_unknown_keys_and_reject_broken_values() {
    let root = temp_root("prefs");
    std::fs::create_dir_all(root.dir()).unwrap();
    std::fs::write(
        root.dir().join("ui.json"),
        r#"{"theme":"light","zoom":1.13,"window":[-5,99999],"future_key":42,"gc":"zgc"}"#,
    )
    .unwrap();
    let mut prefs = UiPrefs::load(&root);
    assert_eq!(prefs.theme, t::Preference::Light);
    // 落在最近的一档；坏掉的窗口大小不用。
    assert_eq!(prefs.zoom, 1.1);
    assert_eq!(prefs.window, None);
    prefs.selected = Some("生存".into());
    prefs.window = Some([1280.0, 800.0]);
    prefs.save(&root);
    let text = std::fs::read_to_string(root.dir().join("ui.json")).unwrap();
    // 新版本写的键旧版本不认识，旧版本写回去时也不能丢。
    assert!(text.contains("future_key"), "{text}");
    let again = UiPrefs::load(&root);
    assert_eq!(again.selected.as_deref(), Some("生存"));
    assert_eq!(again.window, Some([1280.0, 800.0]));
    assert_eq!(again.gc, tuning::GcChoice::Zgc);
    let _ = std::fs::remove_dir_all(root.dir());
}

fn row(id: &str, mc: &str, loader: LoaderKind, version: Option<&str>, pack: Option<&str>) -> Row {
    Row {
        id: id.into(),
        profile: id.into(),
        label: String::new(),
        mc: mc.into(),
        loader,
        loader_version: version.map(str::to_string),
        game_dir: PathBuf::new(),
        pack: pack.map(str::to_string),
        pack_version: None,
        health: Default::default(),
    }
}

#[test]
fn home_titles_show_names_people_chose() {
    use crate::pages::home::home_title;
    let neo = Some("21.1.209");
    // 默认名字和别的启动器的写法：只写游戏版本。
    for id in [
        "1.21.1",
        "1.21.1 NeoForge",
        "neoforge-21.1.209",
        "1.21.1-neoforge-21.1.209",
    ] {
        assert_eq!(
            home_title(&row(id, "1.21.1", LoaderKind::NeoForge, neo, None)),
            ("1.21.1".to_string(), false),
            "{id}"
        );
    }
    assert_eq!(
        home_title(&row(
            "fabric-loader-0.16.10-1.21.1",
            "1.21.1",
            LoaderKind::Fabric,
            Some("0.16.10"),
            None
        )),
        ("1.21.1".to_string(), false)
    );
    // 起过名字的、整合包：原样显示。
    assert_eq!(
        home_title(&row(
            "生存 带朋友",
            "1.21.1",
            LoaderKind::NeoForge,
            neo,
            None
        )),
        ("生存 带朋友".to_string(), true)
    );
    assert_eq!(
        home_title(&row(
            "x",
            "1.20.1",
            LoaderKind::Forge,
            None,
            Some("模拟大都市")
        )),
        ("模拟大都市".to_string(), true)
    );
}

#[test]
fn recovery_points_at_the_first_change_after_the_last_good_game() {
    let root = temp_root("recovery");
    let dir = root.dir().join("game");
    std::fs::create_dir_all(dir.join("mods")).unwrap();
    std::fs::write(dir.join("mods/a.jar"), b"a").unwrap();
    let first = rollback::backup(&dir, "安装 A 前").unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(dir.join("mods/b.jar"), b"b").unwrap();
    rollback::backup(&dir, "安装 B 前").unwrap();
    // 正常玩过的那一局在两次改动之前：退回到第一次改动之前。
    let found = Recovery::find("v", &dir, first.created_at - 1).unwrap();
    assert_eq!(found.point.id, first.id);
    assert_eq!(found.changes, 2);
    // 改动都在那局之前：没什么可退的。
    assert!(Recovery::find("v", &dir, u64::MAX / 2).is_none());
    // 从没正常玩过：不知道退到哪，不给。
    assert!(Recovery::find("v", &dir, 0).is_none());
    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn multi_instance_identity_policy_rules() {
    use crate::play::{LaunchIdentityPolicy, check_identity_policy};
    let alice = launch::AccountKey::Microsoft {
        uuid: "11111111111111111111111111111111".into(),
    };
    let bob = launch::AccountKey::offline("Bob");
    let active = vec![("1.21.1".to_string(), alice.clone())];

    // 同版本不同 ID 无障碍放行。
    assert_eq!(
        check_identity_policy(&active, "1.21.1", &bob, false),
        LaunchIdentityPolicy::Allow
    );
    // 同版本同 ID 默认阻断。
    assert_eq!(
        check_identity_policy(&active, "1.21.1", &alice, false),
        LaunchIdentityPolicy::BlockSameRowSameIdentity
    );
    // 显式 force_duplicate 放行。
    assert_eq!(
        check_identity_policy(&active, "1.21.1", &alice, true),
        LaunchIdentityPolicy::Allow
    );
    // 不同版本同正版号放行并给温和提醒。
    assert_eq!(
        check_identity_policy(&active, "1.20.1", &alice, false),
        LaunchIdentityPolicy::AllowWithCrossRowNotice
    );
    // 不同版本同离线号直接放行。
    let active_offline = vec![("1.21.1".to_string(), bob.clone())];
    assert_eq!(
        check_identity_policy(&active_offline, "1.20.1", &bob, false),
        LaunchIdentityPolicy::Allow
    );
}

#[test]
fn bound_account_yields_to_unrunning_global_account() {
    use crate::play::resolve_account_pure;
    use nailong_core::accounts::{Account, Accounts};

    let mut accounts = Accounts::default();
    let id_a = accounts.add(Account::offline("Alice"));
    let id_b = accounts.add(Account::offline("Bob"));
    // 全局当前是 Bob，版本绑定 Alice。
    accounts.select(&id_b);

    // 1) Alice 未在该版本运行 -> 使用绑定账户 Alice。
    let picked = resolve_account_pure(&accounts, &[], Some(&id_a), None, "Fallback");
    assert_eq!(picked.account_id.as_deref(), Some(id_a.as_str()));
    assert_eq!(picked.name, "Alice");

    // 2) Alice 已在该版本运行，全局 Bob 未运行 -> 智能让位给 Bob。
    let alice_key = launch::AccountKey::offline("Alice");
    let picked = resolve_account_pure(
        &accounts,
        std::slice::from_ref(&alice_key),
        Some(&id_a),
        None,
        "Fallback",
    );
    assert_eq!(picked.account_id.as_deref(), Some(id_b.as_str()));
    assert_eq!(picked.name, "Bob");

    // 3) Alice 和 Bob 都在该版本运行 -> 回退返回绑定号 Alice（触发多开/换号浮层）。
    let bob_key = launch::AccountKey::offline("Bob");
    let picked = resolve_account_pure(
        &accounts,
        &[alice_key, bob_key],
        Some(&id_a),
        None,
        "Fallback",
    );
    assert_eq!(picked.account_id.as_deref(), Some(id_a.as_str()));

    // 4) 显式 override 优先级最高，且不改变 accounts.current。
    let picked = resolve_account_pure(&accounts, &[], Some(&id_b), Some(&id_a), "Fallback");
    assert_eq!(picked.name, "Alice");
    assert_eq!(accounts.current.as_deref(), Some(id_b.as_str()));
}

#[test]
fn world_occupancy_only_blocks_exact_world() {
    let root = temp_root("world-occ");
    let dir_a = root.dir().join("versions/a");
    let dir_b = root.dir().join("versions/b");
    std::fs::create_dir_all(&dir_a).unwrap();
    std::fs::create_dir_all(&dir_b).unwrap();

    let ctx = egui::Context::default();
    let mut app = App::new(root.clone(), &ctx);
    let r_a = row("a", "1.21.1", LoaderKind::Fabric, None, None);
    let mut r_a = r_a;
    r_a.game_dir = dir_a.clone();
    let mut session = crate::play::Session::debug(
        launch::SessionId(1),
        &r_a,
        crate::play::SessionPlayer::offline_fallback("Alice"),
    );
    session.target = Some(crate::play::LaunchTarget::World("Survival".into()));
    app.play.sessions.push(session);

    // 同一游戏目录、同一世界 -> 被占用。
    assert_eq!(
        app.world_running_by(&dir_a, "Survival").as_deref(),
        Some("Alice")
    );
    // 同一游戏目录、不同世界 -> 不拦。
    assert_eq!(app.world_running_by(&dir_a, "Creative"), None);
    // 不同游戏目录、同名世界 -> 不拦。
    assert_eq!(app.world_running_by(&dir_b, "Survival"), None);

    // 服务器直连与主菜单会话不拦单人世界。
    app.play.sessions[0].target = Some(crate::play::LaunchTarget::Server("mc.example.com".into()));
    assert_eq!(app.world_running_by(&dir_a, "Survival"), None);
    app.play.sessions[0].target = None;
    assert_eq!(app.world_running_by(&dir_a, "Survival"), None);

    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn close_protection_and_minimize_lease_behavior() {
    let root = temp_root("close-guard");
    let ctx = egui::Context::default();
    let mut app = App::new(root.clone(), &ctx);

    // 空闲时秒关，不弹窗。
    assert!(!app.should_prompt_close());

    // 有后台任务或运行中游戏时触发关闭确认弹窗。
    app.worlds.busy = true;
    assert!(app.should_prompt_close());
    app.worlds.busy = false;
    assert!(!app.should_prompt_close());

    let r_a = row("a", "1.21.1", LoaderKind::Fabric, None, None);
    app.play.sessions.push(crate::play::Session::debug(
        launch::SessionId(1),
        &r_a,
        crate::play::SessionPlayer::offline_fallback("Alice"),
    ));
    assert!(app.should_prompt_close());

    // MinimizeLease 语义：仅在 launcher_caused 为真且未手动清除时允许自动恢复。
    let mut lease = crate::play::MinimizeLease::default();
    assert!(!lease.take_restore());
    lease.mark_minimized();
    assert!(lease.take_restore());
    assert!(!lease.take_restore());
    lease.mark_minimized();
    lease.clear();
    assert!(!lease.take_restore());

    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn server_address_validation_accepts_hosts_and_rejects_junk() {
    use crate::dialogs::palette::is_valid_server_address;
    for ok in [
        "localhost",
        "localhost:25565",
        "127.0.0.1",
        "127.0.0.1:25565",
        "[::1]",
        "[::1]:25565",
        "play.example.com",
        "mc-1.sub.example.cn:1",
        "example.org:65535",
    ] {
        assert!(is_valid_server_address(ok), "should accept {ok}");
    }
    for bad in [
        "",
        "   ",
        "survival",
        "我的世界.测试",
        "bad host.com",
        "example.com:0",
        "example.com:65536",
        "example.com:abc",
        "foo:bar:baz",
        "-bad.com",
        "bad-.com",
        "a..b.com",
        "123.456",
        "[::1",
        "[::1]foo",
        "a:b",
        "hello.",
    ] {
        assert!(!is_valid_server_address(bad), "should reject {bad}");
    }
}

#[test]
fn has_active_destructive_work_covers_all_background_flags() {
    let root = temp_root("destructive-work");
    let ctx = egui::Context::default();
    let mut app = App::new(root.clone(), &ctx);

    assert!(!app.has_active_destructive_work());
    assert!(!app.should_prompt_close());

    app.busy = Some(Task::Mods);
    assert!(app.has_active_destructive_work());
    assert!(app.should_prompt_close());
    app.busy = None;

    app.worlds.busy = true;
    assert!(app.has_active_destructive_work());
    app.worlds.busy = false;

    app.rollback.busy = true;
    assert!(app.has_active_destructive_work());
    app.rollback.busy = false;

    assert!(!app.has_active_destructive_work());
    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn pending_launch_preserves_override_and_flags() {
    let pending = crate::play::PendingLaunch {
        row_id: "1.21.1".into(),
        account_override: Some("acc-bob".into()),
        quick: Some(launch::QuickPlay::Server("play.example.com".into())),
        force_duplicate: true,
    };
    assert_eq!(pending.row_id, "1.21.1");
    assert_eq!(pending.account_override.as_deref(), Some("acc-bob"));
    assert_eq!(
        pending.quick,
        Some(launch::QuickPlay::Server("play.example.com".into()))
    );
    assert!(pending.force_duplicate);
}

#[test]
fn palette_skips_default_resolved_account_in_launch_as_items() {
    use nailong_core::accounts::Account;

    let root = temp_root("palette-nodup");
    let ctx = egui::Context::default();
    let mut app = App::new(root.clone(), &ctx);
    let r = row("1.21.1", "1.21.1", LoaderKind::Fabric, None, None);
    app.rows = vec![r];
    app.selected = Some("1.21.1".into());
    let id_alice = app.accounts.add(Account::offline("Alice"));
    let _id_bob = app.accounts.add(Account::offline("Bob"));
    app.accounts.select(&id_alice);

    let titles = app.palette_item_titles();
    assert!(titles.iter().any(|t| t == "开始游戏"));
    assert!(
        !titles.iter().any(|t| t == "以 Alice 启动 1.21.1"),
        "default resolved account Alice should not be duplicated: {titles:?}"
    );
    assert!(
        titles.iter().any(|t| t == "以 Bob 启动 1.21.1"),
        "non-default account Bob should appear: {titles:?}"
    );

    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn launch_records_evict_finished_and_keep_running_sessions() {
    use crate::dialogs::log::{LaunchRecord, Outcome};

    let root = temp_root("records-evict");
    let mut state = crate::play::PlayState::new(&root);
    let make_record = |id: u64, outcome: Outcome| LaunchRecord {
        session_id: Some(launch::SessionId(id)),
        row_id: "1.21.1".into(),
        label: "1.21.1".into(),
        player: crate::play::SessionPlayer::offline_fallback("P"),
        log: PathBuf::new(),
        game_dir: PathBuf::new(),
        started: std::time::SystemTime::now(),
        ended: None,
        pid: None,
        crash_report: None,
        missing_mod: None,
        outcome,
    };
    state.push_record(make_record(1, Outcome::Running));
    for i in 2..=30 {
        state.push_record(make_record(i, Outcome::Exited(0)));
    }
    assert!(
        state.records.len() <= 24,
        "records capped at 24, got {}",
        state.records.len()
    );
    assert!(
        state.records.iter().any(|r| {
            r.session_id == Some(launch::SessionId(1)) && matches!(r.outcome, Outcome::Running)
        }),
        "running session record must never be evicted"
    );
    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn pending_force_close_waits_for_destructive_work_before_allowing_close() {
    let root = temp_root("pending-force-close");
    let ctx = egui::Context::default();
    let mut app = App::new(root.clone(), &ctx);

    // 破坏性写盘任务进行中：request_force_close 不得立刻放行 allow_close。
    app.worlds.busy = true;
    app.request_force_close(&ctx);
    assert!(app.play.pending_force_close);
    assert!(!app.play.allow_close);

    // 写盘尚未结束：maybe_finish_deferred_close 仍不得放行。
    app.maybe_finish_deferred_close(&ctx);
    assert!(app.play.pending_force_close);
    assert!(!app.play.allow_close);

    // 写盘任务安全结束后：自动清除 pending_force_close 并放行关闭。
    app.worlds.busy = false;
    app.maybe_finish_deferred_close(&ctx);
    assert!(!app.play.pending_force_close);
    assert!(app.play.allow_close);

    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn global_auto_backup_cools_down_one_hour_after_three_failures() {
    let root = temp_root("backup-cooldown");
    let ctx = egui::Context::default();
    let mut app = App::new(root.clone(), &ctx);
    app.worlds.backup.enabled = true;
    app.worlds.backup.last_run = 0;

    app.record_global_backup_failure("err1");
    assert_eq!(app.worlds.global_backup_failures, 1);
    let first = app
        .worlds
        .global_backup_next_at
        .expect("first retry scheduled")
        .saturating_duration_since(Instant::now());
    assert!(first > Duration::from_secs(60) && first <= Duration::from_secs(121));

    app.record_global_backup_failure("err2");
    assert_eq!(app.worlds.global_backup_failures, 2);

    // 第 3 次连续失败：重置计数并进入 1 小时冷却，绝不置 None 导致死循环。
    app.record_global_backup_failure("err3");
    assert_eq!(app.worlds.global_backup_failures, 0);
    let cooldown = app
        .worlds
        .global_backup_next_at
        .expect("1h cooldown must be set")
        .saturating_duration_since(Instant::now());
    assert!(cooldown > Duration::from_secs(3500) && cooldown <= Duration::from_secs(3601));
    assert!(
        app.next_auto_backup_in()
            .is_some_and(|wait| wait > Duration::from_secs(3500))
    );

    let _ = std::fs::remove_dir_all(root.dir());
}

#[test]
fn launch_record_rejects_stale_hs_err_from_reused_pid() {
    use crate::dialogs::log::{LaunchRecord, Outcome};

    let root = temp_root("stale-hs-err");
    let game_dir = root.dir().join("game");
    std::fs::create_dir_all(&game_dir).unwrap();
    let stale_log = game_dir.join("hs_err_pid4242.log");
    std::fs::write(&stale_log, b"old crash").unwrap();
    // 文件 mtime 设为当前，而会话 started 设为未来 60 秒以确定文件早于 started - 2s。
    let started = std::time::SystemTime::now() + Duration::from_secs(60);
    let record = LaunchRecord {
        session_id: Some(launch::SessionId(7)),
        row_id: "1.21.1".into(),
        label: "1.21.1".into(),
        player: crate::play::SessionPlayer::offline_fallback("Alice"),
        log: game_dir.join("latest.log"),
        game_dir: game_dir.clone(),
        started,
        ended: Some(started + Duration::from_secs(10)),
        pid: Some(4242),
        crash_report: None,
        missing_mod: None,
        outcome: Outcome::Exited(1),
    };
    assert_eq!(
        record.crash_report(),
        None,
        "stale hs_err_pid*.log older than started must be rejected"
    );

    // 即使预填充到 crash_report 字段，陈旧 hs_err_pid*.log 也必须被拒绝。
    let mut prefilled = record;
    prefilled.crash_report = Some(stale_log);
    assert_eq!(
        prefilled.crash_report(),
        None,
        "prefilled stale hs_err_pid*.log older than started must be rejected"
    );

    let _ = std::fs::remove_dir_all(root.dir());
}
