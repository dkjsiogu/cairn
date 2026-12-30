//! 从真实游戏里学这个版本需要多少内存。
//!
//! 每次启动都让 JVM 把回收记录写进游戏目录的 `logs/cairn-gc.log`（一局只有几百 KB）。
//! 游戏退出后读出清理过老年代的回收之后剩下多少——这就是这套 Mod、这个世界、
//! 这个视距下真正常驻的数据。下次启动「自动」内存按它算，比按 Mod 数量估准。
//!
//! 一局里没发生过老年代回收（玩得短、堆给得大）时不知道存活多少，不瞎猜；
//! 出现整堆回收或晋升失败说明堆偏小，下次至少加 1/4。

use crate::gclog;
use crate::java::JavaRuntime;
use crate::paths::Root;
use crate::tuning::{Collector, Learned};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 相对游戏目录。游戏以游戏目录为工作目录启动，相对路径里没有盘符的冒号，
/// 不会和 `-Xlog` 自己的分隔符冲突。
pub const GC_LOG: &str = "logs/cairn-gc.log";
const STORE: &str = "learned.json";
/// 每个版本只记最近几局。
const KEEP: usize = 5;
/// 超过 24 小时的陈旧会话 GC 日志在准备新会话时自动清理。
const STALE_GC_LOG_AGE: Duration = Duration::from_secs(24 * 3600);
/// 启动后这么久之内的回收不算存活数据：那时在加载 Mod 和资源，还没进世界，
/// 元数据触发的混合回收会量出一个偏小的数。
const SETTLE_SECS: f64 = 180.0;

/// 一局游戏学到的。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Session {
    /// Unix 秒。
    pub when: u64,
    pub heap_mb: u32,
    pub collector: Collector,
    /// 最后一条回收记录离启动多少分钟，大致等于这局玩了多久。
    pub minutes: f64,
    pub live_mb: Option<u32>,
    pub full: usize,
    pub evac_failures: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Record {
    /// Mod 列表的指纹；换了 Mod，存活数据就不再作数。
    fingerprint: String,
    sessions: Vec<Session>,
}

/// 会话级 GC 日志相对路径（不含盘符冒号，不会和 `-Xlog` 分隔符冲突）。
pub fn gc_log_rel(session_tag: Option<&str>) -> String {
    match session_tag {
        Some(tag) => format!("logs/cairn-gc-{}.log", crate::lock::safe_segment(tag)),
        None => GC_LOG.to_string(),
    }
}

/// `-Xlog` 从 Java 9 开始才有，而且是 HotSpot 的写法；Java 8 和 OpenJ9 只按公式算。
pub fn jvm_arg(java: &JavaRuntime) -> Option<String> {
    jvm_arg_for(java, None)
}

/// 按会话生成独立的 `-Xlog:gc` 参数；`session_tag` 为 `None` 时沿用默认单文件。
pub fn jvm_arg_for(java: &JavaRuntime, session_tag: Option<&str>) -> Option<String> {
    let openj9 = java.vendor.as_deref().is_some_and(|vendor| {
        let vendor = vendor.to_ascii_lowercase();
        vendor.contains("openj9") || vendor.contains("ibm") || vendor.contains("semeru")
    });
    let rel = gc_log_rel(session_tag);
    (java.major >= 9 && !openj9).then(|| format!("-Xlog:gc:file={rel}:uptime:filecount=0"))
}

/// 每个会话 GC 日志对应的独立侧边锁路径。
pub fn gc_lock_path(root: &Root, gc_abs_path: &Path) -> PathBuf {
    root.cache().join("locks").join("gc").join(format!(
        "{}.lock",
        crate::lock::path_identity_key(gc_abs_path)
    ))
}

/// 启动前：日志目录要先在，否则 JVM 打不开文件会直接拒绝启动。
pub fn prepare(game_dir: &Path) {
    prepare_for(game_dir, None);
}

/// 兼容旧签名：准备本会话的 GC 日志目录与文件，不跨会话清理（需清理请调 [`prepare_for_root`]）。
pub fn prepare_for(game_dir: &Path, session_tag: Option<&str>) {
    let path = game_dir.join(gc_log_rel(session_tag));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&path);
}

/// 按会话准备 GC 日志目录并安全清理超 24 小时的陈旧 `cairn-gc-*.log`：
/// 逐个文件尝试获取其自身 GC 侧边排他锁，拿到才删，绝不影响其他活跃会话。
pub fn prepare_for_root(root: &Root, game_dir: &Path, session_tag: Option<&str>) {
    let path = game_dir.join(gc_log_rel(session_tag));
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&path);
    if session_tag.is_some()
        && let Some(logs_dir) = path.parent()
    {
        prune_stale_gc_logs(root, logs_dir, &path);
    }
}

fn prune_stale_gc_logs(root: &Root, logs_dir: &Path, current: &Path) {
    let Ok(entries) = std::fs::read_dir(logs_dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if path == current {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with("cairn-gc-") || !name.ends_with(".log") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let old = meta
            .modified()
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > STALE_GC_LOG_AGE);
        if old
            && let Ok(Some(_guard)) =
                crate::lock::try_acquire_exclusive_lease(&gc_lock_path(root, &path))
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 启动时用绝对路径，界面预览时可能是相对路径，统一成绝对路径才能对上。
fn key(profile: &str, game_dir: &Path) -> String {
    let dir = std::path::absolute(game_dir).unwrap_or_else(|_| game_dir.to_path_buf());
    format!("{profile}|{}", dir.display())
}

fn store_path(root: &Root) -> PathBuf {
    root.dir().join(STORE)
}

fn lock_path(root: &Root) -> PathBuf {
    root.dir().join("learned.lock")
}

fn load_all(root: &Root) -> BTreeMap<String, Record> {
    std::fs::read(store_path(root))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// 只看 `mods` 里启用的 jar：名字、大小和纳秒修改时间，防止同秒内同名同大小替换误复用旧数据。
pub fn fingerprint(game_dir: &Path) -> String {
    let mut mods: Vec<(String, u64, u128)> = std::fs::read_dir(game_dir.join("mods"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.to_ascii_lowercase().ends_with(".jar") {
                return None;
            }
            let meta = entry.metadata().ok();
            let size = meta.as_ref().map_or(0, |m| m.len());
            let mtime_nanos = meta
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            Some((name, size, mtime_nanos))
        })
        .collect();
    mods.sort();
    let mut hash = Sha1::new();
    for (name, size, mtime_nanos) in mods {
        hash.update(format!("{name}:{size}:{mtime_nanos}\n"));
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// 从一局的 GC 日志里读出这一局。
pub fn session_from_log(text: &str, heap_mb: u32, collector: Collector) -> Option<Session> {
    let events = gclog::parse(text);
    let last = events.last()?;
    let summary = gclog::summarize(&events, 0.0, f64::MAX);
    Some(Session {
        when: now(),
        heap_mb,
        collector,
        minutes: last.at / 60.0,
        live_mb: gclog::live_set(
            &events
                .iter()
                .filter(|e| e.at >= SETTLE_SECS)
                .cloned()
                .collect::<Vec<_>>(),
        ),
        full: summary.full,
        evac_failures: summary.evac_failures,
    })
}

/// 游戏退出后调用：读日志、记下这一局。读不到日志（Java 8、启动失败）时什么都不做。
pub fn record(
    root: &Root,
    profile: &str,
    game_dir: &Path,
    heap_mb: u32,
    collector: Collector,
) -> Option<Session> {
    record_for(root, profile, game_dir, None, heap_mb, collector, false)
}

/// 按会话读取并记录 GC 日志；在 `learned.lock` 下执行 reload-merge-atomic-save。
/// 正常退出（`keep_file == false`）读完顺手删除该会话的临时 GC 日志；崩溃时保留以备排查。
pub fn record_for(
    root: &Root,
    profile: &str,
    game_dir: &Path,
    session_tag: Option<&str>,
    heap_mb: u32,
    collector: Collector,
    keep_file: bool,
) -> Option<Session> {
    let log_file = game_dir.join(gc_log_rel(session_tag));
    let text = std::fs::read_to_string(&log_file).ok()?;
    if !keep_file {
        let _ = std::fs::remove_file(&log_file);
    }
    let session = session_from_log(&text, heap_mb, collector)?;
    let print = fingerprint(game_dir);
    let entry_key = key(profile, game_dir);
    let _ = crate::lock::with_file_lock(&lock_path(root), || {
        let mut all = load_all(root);
        let record = all.entry(entry_key).or_default();
        if record.fingerprint != print {
            record.fingerprint = print;
            record.sessions.clear();
        }
        record.sessions.push(session.clone());
        let excess = record.sessions.len().saturating_sub(KEEP);
        record.sessions.drain(..excess);
        let path = store_path(root);
        if let Ok(bytes) = serde_json::to_vec_pretty(&all) {
            crate::paths::write_atomic(&path, &bytes)?;
        }
        Ok(())
    });
    Some(session)
}

/// 这个版本学到的；换了 Mod 或从没玩过时为 None。
pub fn load(root: &Root, profile: &str, game_dir: &Path) -> Option<Learned> {
    let record = load_all(root).remove(&key(profile, game_dir))?;
    if record.fingerprint != fingerprint(game_dir) {
        return None;
    }
    summarize(&record.sessions)
}

fn summarize(sessions: &[Session]) -> Option<Learned> {
    let latest = sessions.iter().map(|s| s.when).max()?;
    let measured: Vec<u32> = sessions.iter().filter_map(|s| s.live_mb).collect();
    let floor = sessions
        .iter()
        .filter(|s| s.full > 0 || s.evac_failures > 0)
        .map(|s| (s.heap_mb + s.heap_mb / 4).div_ceil(512) * 512)
        .max();
    if measured.is_empty() && floor.is_none() {
        return None;
    }
    Some(Learned {
        live_mb: measured.iter().copied().max(),
        floor_mb: floor,
        sessions: measured.len(),
        age: crate::bench::age(latest),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(live: Option<u32>, heap: u32, full: usize) -> Session {
        Session {
            when: now(),
            heap_mb: heap,
            collector: Collector::G1,
            minutes: 20.0,
            live_mb: live,
            full,
            evac_failures: 0,
        }
    }

    #[test]
    fn reads_a_session_from_a_game_log() {
        let log = "\
[0.010s] Using G1
[2.647s] GC(3) Pause Young (Mixed) (Metadata GC Threshold) 110M->69M(4096M) 10.690ms
[5.000s] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 900M->300M(4096M) 12.000ms
[600.000s] GC(40) Pause Young (Mixed) (G1 Evacuation Pause) 3000M->1800M(4096M) 20.000ms
[1200.000s] GC(80) Pause Young (Mixed) (G1 Evacuation Pause) 3100M->1700M(4096M) 18.000ms";
        let s = session_from_log(log, 4096, Collector::G1).unwrap();
        assert_eq!(s.live_mb, Some(1800));
        assert!((s.minutes - 20.0).abs() < 1e-9);
        assert_eq!(s.full, 0);
        // 只停在加载阶段，或者只做过新生代回收：不知道存活多少。
        let short = session_from_log(
            "[5.000s] GC(0) Pause Young (Normal) (G1 Evacuation Pause) 900M->300M(4096M) 12.000ms",
            4096,
            Collector::G1,
        )
        .unwrap();
        assert_eq!(short.live_mb, None);
        // 实测：NeoForge 加载时元数据触发的混合回收，只停在主菜单的一局不算。
        let loading = session_from_log(
            "[2.647s] GC(3) Pause Young (Mixed) (Metadata GC Threshold) 110M->69M(3584M) 10.690ms\n\
             [6.193s] GC(9) Pause Young (Prepare Mixed) (G1 Evacuation Pause) 782M->188M(3584M) 23.672ms",
            3584,
            Collector::G1,
        )
        .unwrap();
        assert_eq!(loading.live_mb, None);
        assert!(session_from_log("[0.010s] Using G1", 4096, Collector::G1).is_none());
    }

    #[test]
    fn keeps_the_largest_live_set_and_a_floor_after_pressure() {
        assert!(summarize(&[]).is_none());
        assert!(summarize(&[session(None, 4096, 0)]).is_none());
        let learned = summarize(&[
            session(Some(1800), 4096, 0),
            session(Some(2300), 4096, 0),
            session(None, 3072, 1),
        ])
        .unwrap();
        assert_eq!(learned.live_mb, Some(2300));
        assert_eq!(learned.sessions, 2);
        // 3 GB 下出过整堆回收：至少 3.75 GB，向上取到 4 GB。
        assert_eq!(learned.floor_mb, Some(4096));
    }

    #[test]
    fn records_per_version_and_forgets_after_mod_changes() {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("nailong-learned-{}-{n}", std::process::id()));
        let root = Root::new(base.join("data"));
        std::fs::create_dir_all(root.dir()).unwrap();
        let game = base.join("game");
        std::fs::create_dir_all(game.join("mods")).unwrap();
        std::fs::write(game.join("mods/a.jar"), b"a").unwrap();
        prepare(&game);
        assert!(game.join("logs").is_dir());
        std::fs::write(
            game.join(GC_LOG),
            "[900.000s] GC(9) Pause Young (Mixed) (G1 Evacuation Pause) 2500M->1500M(4096M) 9.000ms",
        )
        .unwrap();
        record(&root, "pack", &game, 4096, Collector::G1).unwrap();
        assert_eq!(load(&root, "pack", &game).unwrap().live_mb, Some(1500));
        assert!(load(&root, "other", &game).is_none());
        std::fs::write(game.join("mods/b.jar"), b"b").unwrap();
        assert!(load(&root, "pack", &game).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn session_gc_log_has_no_colon_and_preserves_other_sessions() {
        let rel = gc_log_rel(Some("s1:2026/01"));
        assert!(!rel.contains(':'), "{rel}");
        assert!(rel.starts_with("logs/cairn-gc-"));
        assert!(rel.ends_with(".log"));
        assert_eq!(gc_log_rel(None), GC_LOG);

        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("nailong-learned-gc-{n}"));
        let root = Root::new(base.join("data"));
        let game = base.join("game");
        std::fs::create_dir_all(game.join("logs")).unwrap();
        let other = game.join(gc_log_rel(Some("other")));
        let stale = game.join("logs/cairn-gc-old.log");
        let stale_held = game.join("logs/cairn-gc-active-old.log");
        std::fs::write(&other, "alive").unwrap();
        std::fs::write(&stale, "old").unwrap();
        std::fs::write(&stale_held, "old-but-active").unwrap();
        let old_time = SystemTime::now() - Duration::from_secs(26 * 3600);
        for p in [&stale, &stale_held] {
            std::fs::File::options()
                .write(true)
                .open(p)
                .unwrap()
                .set_modified(old_time)
                .unwrap();
        }
        // 即使有另一会话持有 GC 侧边共享锁，也不得删它；但无锁陈旧 GC 日志必须被正常清理。
        let _active_gc_lease =
            crate::lock::try_acquire_shared_lease(&gc_lock_path(&root, &stale_held))
                .unwrap()
                .unwrap();
        prepare_for_root(&root, &game, Some("mine"));
        assert!(other.is_file(), "不能删其他活跃会话的 GC 日志");
        assert!(stale_held.is_file(), "持有侧边锁的陈旧 GC 日志绝不能删");
        assert!(!stale.exists(), "无锁超 24 小时的陈旧 GC 日志应被清理");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn concurrent_record_for_preserves_all_entries_and_mtime_invalidates_fingerprint() {
        let n = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = std::env::temp_dir().join(format!("nailong-learned-conc-{n}"));
        let root = Root::new(base.join("data"));
        std::fs::create_dir_all(root.dir()).unwrap();
        let game = base.join("game");
        std::fs::create_dir_all(game.join("mods")).unwrap();
        let jar = game.join("mods/same.jar");
        std::fs::write(&jar, b"1234").unwrap();
        let fp1 = fingerprint(&game);
        let later = SystemTime::now() + Duration::from_secs(10);
        std::fs::File::options()
            .write(true)
            .open(&jar)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let fp2 = fingerprint(&game);
        assert_ne!(fp1, fp2, "同名同大小但修改时间变了应使指纹失效");

        let log_text = "[900.000s] GC(9) Pause Young (Mixed) (G1 Evacuation Pause) 2500M->1500M(4096M) 9.000ms";
        std::thread::scope(|scope| {
            for i in 0..8 {
                let root = root.clone();
                let game = game.clone();
                scope.spawn(move || {
                    let tag = format!("s{i}");
                    let profile = format!("pack-{i}");
                    prepare_for(&game, Some(&tag));
                    let path = game.join(gc_log_rel(Some(&tag)));
                    std::fs::write(&path, log_text).unwrap();
                    let keep = i == 0;
                    record_for(
                        &root,
                        &profile,
                        &game,
                        Some(&tag),
                        4096,
                        Collector::G1,
                        keep,
                    )
                    .unwrap();
                    assert_eq!(path.exists(), keep, "keep_file={keep}");
                });
            }
        });
        for i in 0..8 {
            let loaded = load(&root, &format!("pack-{i}"), &game).unwrap();
            assert_eq!(loaded.live_mb, Some(1500), "pack-{i} 丢失记录");
        }
        let _ = std::fs::remove_dir_all(&base);
    }
}
