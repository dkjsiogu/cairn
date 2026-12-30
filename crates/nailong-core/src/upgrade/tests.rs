//! 用假的整合包（目录里放好文件）走一遍三方比较和原地升级、另装一份。

use super::*;
use crate::packlock::LockFile;

fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cairn-upgrade-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(dir: &Path, path: &str, text: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, text).unwrap();
}

/// 一个带 mod id 的假 jar。
fn jar(dir: &Path, path: &str, id: &str, version: &str) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    let file = std::fs::File::create(full).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    zip.start_file("fabric.mod.json", opts).unwrap();
    use std::io::Write;
    write!(
        zip,
        r#"{{"id":"{id}","name":"{id}","version":"{version}"}}"#
    )
    .unwrap();
    if id.starts_with("block") {
        zip.start_file(format!("assets/{id}/blockstates/a.json"), opts)
            .unwrap();
        zip.write_all(b"{}").unwrap();
    }
    zip.finish().unwrap();
}

fn staged(version: &str) -> Staged {
    Staged {
        name: "测试包".into(),
        version: Some(version.into()),
        format: "mrpack",
        profile: "1.21.1".into(),
        mc: "1.21.1".into(),
        loader: versions::Loader::Fabric,
        loader_version: Some("0.16.14".into()),
        projects: Default::default(),
    }
}

/// 在 `dir` 里放好旧包，记下来；返回记录。
fn record(dir: &Path, version: &str) -> Lock {
    let archive = dir.join("..").join(format!("pack-{version}.mrpack"));
    std::fs::write(&archive, version).unwrap();
    packlock::record(dir, &staged(version), &archive).unwrap()
}

const CFG: &str = "[a]\nx = 1\ny = 2\n";

fn old_pack(dir: &Path) {
    jar(dir, "mods/keep-1.0.jar", "keep", "1.0");
    jar(dir, "mods/update-1.0.jar", "update", "1.0");
    jar(dir, "mods/gone-1.0.jar", "blockgone", "1.0");
    jar(dir, "mods/mineupdated-1.0.jar", "mineupdated", "1.0");
    jar(dir, "mods/deleted-1.0.jar", "deleted", "1.0");
    jar(dir, "mods/toggled-1.0.jar", "toggled", "1.0");
    write(dir, "config/a.toml", CFG);
    write(dir, "config/both.toml", CFG);
    write(dir, "config/removed.toml", CFG);
    write(dir, "kubejs/server_scripts/a.js", "// v1\n");
    write(dir, "options.txt", "fov:0.0\nguiScale:2\n");
}

fn new_pack(dir: &Path) {
    jar(dir, "mods/keep-1.0.jar", "keep", "1.0");
    jar(dir, "mods/update-2.0.jar", "update", "2.0");
    jar(dir, "mods/mineupdated-2.0.jar", "mineupdated", "2.0");
    jar(dir, "mods/deleted-2.0.jar", "deleted", "2.0");
    jar(dir, "mods/toggled-2.0.jar", "toggled", "2.0");
    jar(dir, "mods/fresh-1.0.jar", "fresh", "1.0");
    jar(dir, "mods/useradd-3.0.jar", "useradd2", "3.0");
    write(dir, "config/a.toml", "[a]\nx = 1\ny = 5\n");
    write(dir, "config/both.toml", "[a]\nx = 9\ny = 2\n");
    write(dir, "kubejs/server_scripts/a.js", "// v2\n");
    write(dir, "options.txt", "fov:0.0\nguiScale:3\n");
    write(dir, "saves/教程/level.dat", "tutorial");
}

/// 一个装过旧包、玩过一阵的版本。
fn played(game: &Path) -> Lock {
    old_pack(game);
    let lock = record(game, "1.0");
    // 你做的事：
    jar(game, "mods/mineupdated-1.5.jar", "mineupdated", "1.5");
    std::fs::remove_file(game.join("mods/mineupdated-1.0.jar")).unwrap();
    std::fs::remove_file(game.join("mods/deleted-1.0.jar")).unwrap();
    std::fs::rename(
        game.join("mods/toggled-1.0.jar"),
        game.join("mods/toggled-1.0.jar.disabled"),
    )
    .unwrap();
    jar(game, "mods/useradd-1.0.jar", "useradd", "1.0");
    write(game, "config/a.toml", "[a]\nx = 7\ny = 2\n");
    write(game, "config/both.toml", "[a]\nx = 8\ny = 2\n");
    write(game, "config/removed.toml", "[a]\nx = 1\ny = 2\n");
    write(game, "kubejs/server_scripts/a.js", "// mine\n");
    write(game, "options.txt", "fov:0.5\nguiScale:2\n");
    write(game, "saves/我的世界/level.dat", "world");
    write(game, "screenshots/a.png", "png");
    lock
}

fn plan_for(game: &Path, staging: &Path, old: Option<Lock>) -> Plan {
    let new_lock = record(staging, "2.0");
    let base_text = |sha1: &str| packlock::base_text(game, sha1);
    Plan {
        id: "测试".into(),
        game_dir: game.to_path_buf(),
        archive: staging.join("../pack-2.0.mrpack"),
        staging: staging.to_path_buf(),
        staged: staged("2.0"),
        content: compare_content(game, staging, old.as_ref(), &new_lock).unwrap(),
        files: compare_files(game, staging, old.as_ref(), &new_lock, &base_text).unwrap(),
        new_worlds: new_worlds(game, old.as_ref(), &new_lock),
        new_lock,
        old,
        old_mc: "1.21.1".into(),
        old_loader: versions::Loader::Fabric,
        old_loader_version: Some("0.16.14".into()),
        old_version: Some("1.0".into()),
    }
}

fn case_of(plan: &Plan, name: &str) -> Case {
    plan.content
        .iter()
        .find(|c| c.name == name)
        .unwrap_or_else(|| panic!("没有 {name}: {:#?}", plan.content))
        .case
}

#[test]
fn three_way_compare_sorts_everything_out() {
    let root = temp("plan");
    let game = root.join("game");
    let staging = root.join("staging");
    let lock = played(&game);
    new_pack(&staging);
    let plan = plan_for(&game, &staging, Some(lock));

    assert_eq!(case_of(&plan, "update"), Case::Update);
    assert_eq!(case_of(&plan, "toggled"), Case::Update);
    assert_eq!(case_of(&plan, "fresh"), Case::Added);
    assert_eq!(case_of(&plan, "useradd2"), Case::Added);
    assert_eq!(case_of(&plan, "blockgone"), Case::PackRemoved);
    assert_eq!(case_of(&plan, "mineupdated"), Case::YouChanged);
    assert_eq!(case_of(&plan, "deleted"), Case::YouRemoved);
    assert_eq!(case_of(&plan, "useradd"), Case::YouAdded);
    assert!(plan.content.iter().all(|c| c.name != "keep"), "没变的不列");
    let gone = plan.content.iter().find(|c| c.name == "blockgone").unwrap();
    assert!(gone.blocks, "加了方块的要标出来");

    let file = |p: &str| plan.files.iter().find(|f| f.path == p);
    // 你改了 x，整合包改了 y：合并，不问。
    match &file("config/a.toml").unwrap().change {
        Change::Merged { text, kept } => {
            assert_eq!(text, "[a]\nx = 7\ny = 5\n");
            assert_eq!(*kept, 1);
        }
        other => panic!("{other:?}"),
    }
    // 两边都改了 x：问，默认留你的。
    let both = file("config/both.toml").unwrap();
    assert!(matches!(both.change, Change::Conflict(_)) && both.keep_mine);
    // 脚本两边都改了：整份选，默认用新包的。
    let js = file("kubejs/server_scripts/a.js").unwrap();
    assert!(js.change == Change::Whole && !js.keep_mine);
    // 整合包删了、你没动：删。
    assert_eq!(file("config/removed.toml").unwrap().change, Change::Delete);
    // 游戏设置：你改了 fov，整合包改了 guiScale。
    match &file("options.txt").unwrap().change {
        Change::Merged { text, .. } => assert_eq!(text, "fov:0.5\nguiScale:3\n"),
        other => panic!("{other:?}"),
    }
    assert_eq!(plan.new_worlds, ["教程"]);
    let s = plan.summary();
    assert_eq!((s.updated, s.added), (2, 2));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn apply_in_place_then_roll_back() {
    let root = temp("apply");
    let game = root.join("game");
    let staging = root.join("staging");
    let lock = played(&game);
    new_pack(&staging);
    let mut plan = plan_for(&game, &staging, Some(lock));
    // 选：留下整合包去掉的那个。
    for c in &mut plan.content {
        if c.case == Case::PackRemoved {
            c.keep_mine = true;
        }
    }
    let (roots, extra) = touched(&plan);
    assert!(roots.contains(&"kubejs".to_string()));
    let point = rollback::backup_with(&game, "升级前", &roots, &extra).unwrap();
    let mut report = Report::default();
    // 不写版本 JSON（测试里没有 profile），只走文件部分。
    for item in &plan.content {
        count(&mut report, item, &item.result());
    }
    let fake = Plan {
        content: plan.content.clone(),
        files: plan.files.clone(),
        new_worlds: plan.new_worlds.clone(),
        ..plan_clone(&plan)
    };
    change_files_only(&fake).unwrap();

    let has = |p: &str| game.join(p).is_file();
    assert!(has("mods/update-2.0.jar") && !has("mods/update-1.0.jar"));
    assert!(has("mods/toggled-2.0.jar.disabled"), "你停用的还是停用");
    assert!(has("mods/fresh-1.0.jar"));
    assert!(has("mods/gone-1.0.jar"), "选了留下");
    // 你换过版本、新包也换了：默认用整合包的。
    assert!(has("mods/mineupdated-2.0.jar") && !has("mods/mineupdated-1.5.jar"));
    assert!(!has("mods/deleted-2.0.jar"), "你删的不装回");
    assert!(has("mods/useradd-1.0.jar"), "你加的留着");
    assert_eq!(
        std::fs::read_to_string(game.join("config/both.toml")).unwrap(),
        "[a]\nx = 8\ny = 2\n"
    );
    assert!(!has("config/removed.toml"));
    assert_eq!(
        std::fs::read_to_string(game.join("kubejs/server_scripts/a.js")).unwrap(),
        "// v2\n"
    );
    assert!(has("saves/教程/level.dat") && has("saves/我的世界/level.dat"));

    // 退回：kubejs 也要回去。
    rollback::restore(&game, &point.id).unwrap();
    assert_eq!(
        std::fs::read_to_string(game.join("kubejs/server_scripts/a.js")).unwrap(),
        "// mine\n"
    );
    assert!(has("mods/update-1.0.jar") && !has("mods/update-2.0.jar"));
    let _ = std::fs::remove_dir_all(root);
}

/// 测试用：不写版本 JSON 的原地升级。
fn change_files_only(plan: &Plan) -> Result<()> {
    let game = &plan.game_dir;
    let staging = &plan.staging;
    for item in &plan.content {
        match item.result() {
            Final::New { enabled } => {
                let new = item.new.as_ref().unwrap();
                if let Some(mine) = &item.mine {
                    remove_file(&game.join(&mine.path))?;
                }
                place(
                    &staging.join(&new.path),
                    &game.join(with_enabled(&new.path, enabled)),
                )?;
            }
            Final::Mine { .. } => {}
            Final::Absent => {
                if let Some(mine) = &item.mine {
                    remove_file(&game.join(&mine.path))?;
                }
            }
        }
    }
    for file in &plan.files {
        let to = game.join(&file.path);
        match (&file.change, merged_text(file)) {
            (_, Some(text)) => write_text(&to, text)?,
            (Change::Take, _) => place(&staging.join(&file.path), &to)?,
            (Change::Whole, _) if !file.keep_mine => place(&staging.join(&file.path), &to)?,
            (Change::Delete, _) => remove_file(&to)?,
            _ => {}
        }
    }
    for world in &plan.new_worlds {
        copy_tree(
            &staging.join("saves").join(world),
            &game.join("saves").join(world),
        )?;
    }
    Ok(())
}

fn plan_clone(plan: &Plan) -> Plan {
    Plan {
        id: plan.id.clone(),
        game_dir: plan.game_dir.clone(),
        archive: plan.archive.clone(),
        staging: plan.staging.clone(),
        staged: plan.staged.clone(),
        new_lock: plan.new_lock.clone(),
        old: plan.old.clone(),
        old_mc: plan.old_mc.clone(),
        old_loader: plan.old_loader,
        old_loader_version: plan.old_loader_version.clone(),
        old_version: plan.old_version.clone(),
        content: Vec::new(),
        files: Vec::new(),
        new_worlds: Vec::new(),
    }
}

#[test]
fn without_a_record_everything_extra_is_asked() {
    let root = temp("legacy");
    let game = root.join("game");
    let staging = root.join("staging");
    played(&game);
    std::fs::remove_file(game.join(packlock::FILE)).unwrap();
    new_pack(&staging);
    let plan = plan_for(&game, &staging, None);
    // 两边都有的当整合包的，直接换新；新包里没有的都问，默认留着。
    assert_eq!(case_of(&plan, "update"), Case::Update);
    assert_eq!(case_of(&plan, "mineupdated"), Case::Update);
    assert_eq!(case_of(&plan, "useradd"), Case::Unknown);
    assert_eq!(case_of(&plan, "blockgone"), Case::Unknown);
    assert!(
        plan.content
            .iter()
            .filter(|c| c.case == Case::Unknown)
            .all(|c| c.keep_mine)
    );
    let toggled = plan.content.iter().find(|c| c.name == "toggled").unwrap();
    assert!(!toggled.new_enabled(), "停用的还是停用");
    // 配置没有旧包：两边不一样就按键合，冲突默认用新包的（游戏设置除外）。
    let both = plan
        .files
        .iter()
        .find(|f| f.path == "config/both.toml")
        .unwrap();
    assert!(matches!(both.change, Change::Conflict(_)) && !both.keep_mine);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn loose_names_drop_versions_and_loaders() {
    assert_eq!(loose_name("jei-1.20.1-forge-15.2.0.27.jar"), "jei");
    assert_eq!(
        loose_name("Xaeros_Minimap_24.5.0_Forge_1.20.jar"),
        "xaeros-minimap"
    );
    assert_eq!(loose_name("BetterF3-7.0.2-Forge-1.20.1.jar"), "betterf3");
    assert_eq!(
        loose_name("Complementary Reimagined_r5.2.2.zip"),
        "complementary-reimagined"
    );
    assert_eq!(loose_name("3dskinlayers-fabric-1.6.2.jar"), "3dskinlayers");
    assert_eq!(loose_name("1.20.1.zip"), "1.20.1");
}

#[test]
fn compat_decides_what_stays_enabled() {
    let item = |compat| Content {
        kind: ContentKind::Mod,
        name: "x".into(),
        base: None,
        mine: Some(Side {
            path: "mods/x.jar".into(),
            sha1: "a".into(),
            enabled: true,
        }),
        new: None,
        case: Case::YouAdded,
        keep_mine: true,
        blocks: false,
        compat,
    };
    assert!(!item(Compat::Same).will_disable());
    assert!(!item(Compat::Fits).will_disable());
    assert!(item(Compat::Missing).will_disable());
    assert!(item(Compat::Unknown).will_disable());
    let r = Replacement {
        file_name: "x-2.jar".into(),
        url: "https://cdn.modrinth.com/x-2.jar".into(),
        sha1: "b".into(),
        size: None,
        version: "2".into(),
    };
    assert!(matches!(
        item(Compat::Update(r)).result(),
        Final::Mine {
            enabled: true,
            replace: Some(_)
        }
    ));
    let _ = LockFile {
        path: String::new(),
        sha1: String::new(),
        size: 0,
        mod_id: None,
        project: None,
    };
}

#[test]
fn modrinth_update_response_becomes_a_replacement() {
    let v = serde_json::json!({
        "version_number": "2.0",
        "files": [
            {"filename": "a-sources.jar", "url": "https://x/a-sources.jar", "hashes": {"sha1": "s"}, "primary": false},
            {"filename": "a-2.0.jar", "url": "https://x/a-2.0.jar", "hashes": {"sha1": "p"}, "primary": true, "size": 10}
        ]
    });
    let r = replacement(&v).unwrap();
    assert_eq!(
        (r.file_name.as_str(), r.sha1.as_str(), r.size),
        ("a-2.0.jar", "p", Some(10))
    );
    let bad = serde_json::json!({"files": [{"filename": "../a.jar", "url": "u", "hashes": {"sha1": "p"}}]});
    assert!(replacement(&bad).is_none());
}

#[test]
fn beside_leaves_logs_and_records_behind() {
    for (path, left) in [
        ("logs/latest.log", true),
        ("crash-reports/a.txt", true),
        ("backups/x", true),
        ("测试.json", true),
        ("hs_err_pid1.log", true),
        ("测试.jar.tmp-1234", true),
        ("saves/w/level.dat", false),
        ("screenshots/a.png", false),
        ("servers.dat", false),
        ("journeymap/data/x", false),
    ] {
        assert_eq!(left_behind(path, "测试"), left, "{path}");
    }
}

#[test]
fn same_project_is_matched_even_when_the_mod_id_changes() {
    let root = temp("project");
    let game = root.join("game");
    let staging = root.join("staging");
    // 旧包：e4mc 的 id 是 e4mc_minecraft；你删了它。
    jar(
        &game,
        "mods/e4mc_minecraft-5.3.0.jar",
        "e4mc_minecraft",
        "5.3.0",
    );
    let archive = root.join("old.mrpack");
    std::fs::write(&archive, "old").unwrap();
    let mut old = staged("1.0");
    old.projects.insert(
        "mods/e4mc_minecraft-5.3.0.jar".into(),
        "modrinth:qANg5Jrr".into(),
    );
    let lock = packlock::record(&game, &old, &archive).unwrap();
    std::fs::remove_file(game.join("mods/e4mc_minecraft-5.3.0.jar")).unwrap();
    // 新包：改名、改 id，还是同一个项目。
    jar(&staging, "mods/e4mc-fabric-6.1.1.jar", "e4mc", "6.1.1");
    let archive = root.join("new.mrpack");
    std::fs::write(&archive, "new").unwrap();
    let mut new = staged("2.0");
    new.projects.insert(
        "mods/e4mc-fabric-6.1.1.jar".into(),
        "modrinth:qANg5Jrr".into(),
    );
    let new_lock = packlock::record(&staging, &new, &archive).unwrap();
    let content = compare_content(&game, &staging, Some(&lock), &new_lock).unwrap();
    assert_eq!(content.len(), 1, "{content:#?}");
    assert_eq!(content[0].case, Case::YouRemoved);
    assert!(content[0].keep_mine, "你删的默认不装回");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn two_copies_of_one_mod_do_not_swallow_each_other() {
    let root = temp("dupes");
    let game = root.join("game");
    let staging = root.join("staging");
    jar(&game, "mods/a-1.0.jar", "a", "1.0");
    jar(&game, "mods/a-1.1.jar", "a", "1.1");
    std::fs::create_dir_all(&staging).unwrap();
    let archive = root.join("new.mrpack");
    std::fs::write(&archive, "new").unwrap();
    let new_lock = packlock::record(&staging, &staged("2.0"), &archive).unwrap();
    let content = compare_content(&game, &staging, None, &new_lock).unwrap();
    assert_eq!(content.len(), 2);
    assert!(content.iter().all(|c| c.case == Case::Unknown));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn apply_and_apply_beside_never_overwrite_locked_target() {
    let base = temp("locked-apply");
    let root = Root::new(base.join("root"));
    let game = root.version_dir("pack");
    let staging = base.join("staging");
    played(&game);
    new_pack(&staging);
    let plan = plan_for(&game, &staging, None);

    // 1) 原地升级：目标持活跃共享读锁时必须拒绝且不改原目录。
    let running = crate::launch::acquire_row_shared_leases(&root, "pack", &game)
        .unwrap()
        .expect("应拿到模拟运行中的共享读锁");
    let err = apply(
        &root,
        plan,
        Options {
            snapshot_worlds: false,
        },
        "",
        &crate::progress::noop(),
    )
    .unwrap_err();
    assert!(
        err.to_string().contains("正在运行") || err.to_string().contains("修改中"),
        "意外错误: {err}"
    );
    assert!(game.join("mods/update-1.0.jar").is_file());
    drop(running);

    // 2) 并排升级：若目标名正被共享读锁占用，绝不能覆盖或写入该目标目录。
    let staging2 = base.join("staging-2");
    new_pack(&staging2);
    let plan2 = plan_for(&game, &staging2, None);
    let locked_dir = root.version_dir("dest");
    let locked_guard = crate::launch::acquire_row_shared_leases(&root, "dest", &locked_dir)
        .unwrap()
        .expect("应拿到目标名共享读锁");
    // 没写版本 JSON 到 store，finish() 会失败并清理自身选中的 `dest 2`，但被锁定的 `dest` 绝不得被创建或覆盖。
    let res = apply_beside(&root, plan2, "dest", "", &crate::progress::noop());
    assert!(res.is_err());
    assert!(
        !locked_dir.exists(),
        "被共享读锁占用的目标名 `dest` 绝不能被 apply_beside 写入"
    );
    assert!(
        !root.version_dir("dest 2").exists(),
        "失败清理应清除自身独占锁定的临时目标目录"
    );
    drop(locked_guard);
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn apply_beside_truncates_max_length_name_without_looping() {
    let base = temp("max-len-beside");
    let root = Root::new(base.join("root"));
    let store = root.store();
    write(
        &store.version_dir("1.21.1"),
        "1.21.1.json",
        r#"{"id":"1.21.1","mainClass":"net.minecraft.client.main.Main","libraries":[]}"#,
    );
    write(&store.version_dir("1.21.1"), "1.21.1.jar", "jar");
    let game = root.version_dir("pack");
    let staging = base.join("staging");
    played(&game);
    new_pack(&staging);
    let plan = plan_for(&game, &staging, None);

    let full_name = "a".repeat(64);
    let locked_full =
        crate::launch::acquire_row_shared_leases(&root, &full_name, &root.version_dir(&full_name))
            .unwrap()
            .expect("应锁定 64 字符原名");
    let locked_fallback = crate::launch::acquire_row_shared_leases(
        &root,
        "Minecraft",
        &root.version_dir("Minecraft"),
    )
    .unwrap()
    .expect("应锁定回落名 Minecraft");

    let report = apply_beside(&root, plan, &full_name, "", &crate::progress::noop()).unwrap();
    assert!(report.id.chars().count() <= 64, "{}", report.id);
    assert!(report.id.ends_with(" 2"), "{}", report.id);
    assert_ne!(report.id, full_name);
    assert_ne!(report.id, "Minecraft");
    assert!(root.version_dir(&report.id).is_dir());
    assert!(!root.version_dir(&full_name).exists());
    assert!(!root.version_dir("Minecraft").exists());

    drop(locked_fallback);
    drop(locked_full);
    let _ = std::fs::remove_dir_all(base);
}
