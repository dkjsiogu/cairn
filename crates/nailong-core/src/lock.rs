//! 独立持久化 `.lock` 文件锁、共享/排他读写租约与跨平台路径标识键。
//!
//! - 绝不直接锁 JSON 目标文件：Windows 下向已被锁定的文件 `rename` 会失败。
//! - 全部同步 `.lock` 文件均为持久化文件，释放时只 `unlock()` + `drop(file)`，绝不 `remove_file`，
//!   从根本上消除 Windows `FILE_SHARE_DELETE` 与 Unix 并发 unlink 导致的删锁竞态。
//! - 遇到不支持文件锁的网络盘或特殊文件系统（`ErrorKind::Unsupported`）时温和降级，
//!   绝不误报“已在运行”。

use crate::error::{Result, io};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// `Unsupported` 文件系统上的进程内互斥兜底，避免同进程并发线程互相覆盖。
fn fallback_mutex(key: &str) -> Arc<Mutex<()>> {
    static MAP: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = MAP.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

fn ensure_parent(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    Ok(())
}

fn open_lock_file(path: &Path) -> Result<File> {
    ensure_parent(path)?;
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .map_err(|e| io(path, e))
}

/// 在独立 `.lock` 文件的排他锁下执行 `f`；若底层文件系统不支持文件锁则退回进程内互斥。
pub fn with_file_lock<T>(lock_path: &Path, f: impl FnOnce() -> Result<T>) -> Result<T> {
    let file = open_lock_file(lock_path)?;
    match file.lock() {
        Ok(()) => {
            let result = f();
            let _ = file.unlock();
            drop(file);
            result
        }
        Err(e) if e.kind() == ErrorKind::Unsupported => {
            let mutex = fallback_mutex(&path_identity_key(lock_path));
            let _guard = mutex.lock().unwrap_or_else(|p| p.into_inner());
            f()
        }
        Err(e) => Err(io(lock_path, e)),
    }
}

/// 持久化锁租约句柄（共享或排他）；Drop 时只释放锁，不删除 `.lock` 文件。
pub struct LeaseGuard {
    file: Option<File>,
    path: PathBuf,
    locked: bool,
}

impl LeaseGuard {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            if self.locked {
                let _ = file.unlock();
            }
            drop(file);
        }
    }
}

/// 尝试非阻塞获取排他锁租约（等价于 [`try_acquire_exclusive_lease`]）。
pub fn try_acquire_lease(lock_path: &Path) -> Result<Option<LeaseGuard>> {
    try_acquire_exclusive_lease(lock_path)
}

/// 尝试非阻塞获取共享读锁租约（多个游戏会话或 Native Generation 读取可并行持有）。
pub fn try_acquire_shared_lease(lock_path: &Path) -> Result<Option<LeaseGuard>> {
    let file = open_lock_file(lock_path)?;
    match file.try_lock_shared() {
        Ok(()) => Ok(Some(LeaseGuard {
            file: Some(file),
            path: lock_path.to_path_buf(),
            locked: true,
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) if e.kind() == ErrorKind::Unsupported => Ok(Some(LeaseGuard {
            file: Some(file),
            path: lock_path.to_path_buf(),
            locked: false,
        })),
        Err(TryLockError::Error(e)) => Err(io(lock_path, e)),
    }
}

/// 尝试非阻塞获取排他写锁租约（破坏性写操作或清理旧 Native Generation 独占持有）。
/// 遇 `ErrorKind::Unsupported` 时按温和降级返回 `Ok(Some(guard))`；若破坏性写操作需要严格保证互斥，请用 [`try_acquire_exclusive_strict`]。
pub fn try_acquire_exclusive_lease(lock_path: &Path) -> Result<Option<LeaseGuard>> {
    let file = open_lock_file(lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(LeaseGuard {
            file: Some(file),
            path: lock_path.to_path_buf(),
            locked: true,
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) if e.kind() == ErrorKind::Unsupported => Ok(Some(LeaseGuard {
            file: Some(file),
            path: lock_path.to_path_buf(),
            locked: false,
        })),
        Err(TryLockError::Error(e)) => Err(io(lock_path, e)),
    }
}

/// 严格排他写锁租约：遇 `ErrorKind::Unsupported` 时直接返回错误，绝不在无法互斥的文件系统上悄悄放行破坏性写操作。
pub fn try_acquire_exclusive_strict(lock_path: &Path) -> Result<Option<LeaseGuard>> {
    let file = open_lock_file(lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(LeaseGuard {
            file: Some(file),
            path: lock_path.to_path_buf(),
            locked: true,
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) if e.kind() == ErrorKind::Unsupported => {
            Err(crate::error::Error::Plain(format!(
                "当前文件系统不支持文件锁，无法安全执行写入：{}",
                lock_path.display()
            )))
        }
        Err(TryLockError::Error(e)) => Err(io(lock_path, e)),
    }
}

/// 探测是否存在任何共享读锁或排他写锁持有者（尝试排他 `try_lock`，仅 `WouldBlock` 返回 `true`）。
pub fn is_exclusively_blocked(lock_path: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).write(true).open(lock_path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// 探测是否存在排他写锁持有者（尝试共享 `try_lock_shared`，仅 `WouldBlock` 返回 `true`）。
pub fn is_shared_blocked(lock_path: &Path) -> bool {
    let Ok(file) = OpenOptions::new().read(true).write(true).open(lock_path) else {
        return false;
    };
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(TryLockError::WouldBlock) => true,
        Err(TryLockError::Error(_)) => false,
    }
}

/// 探测 `.lock` 文件是否正被其他进程或线程持有（仅 `WouldBlock` 视为被锁）。
pub fn is_locked(lock_path: &Path) -> bool {
    is_exclusively_blocked(lock_path)
}

fn lexical_clean(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push(comp.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// 规范化可能尚未创建的路径：先尝试整体 `canonical`，若不存在则向上找到最深的已存在祖先做
/// `canonical` 再拼回剩余段，确保 Windows 8.3 短路径（如 `RUNNER~1`）或符号链接祖先在目录/文件
/// 创建前后算出完全一致的规范路径。
fn canonicalize_deepest(path: &Path) -> PathBuf {
    let abs = crate::paths::absolute(path);
    if let Ok(real) = crate::paths::canonical(&abs) {
        return real;
    }
    let clean = lexical_clean(&abs);
    if let Ok(real) = crate::paths::canonical(&clean) {
        return real;
    }
    let mut tail = Vec::new();
    let mut cur = clean.as_path();
    while let Some(parent) = cur.parent() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        } else {
            break;
        }
        if let Ok(real_parent) = crate::paths::canonical(parent) {
            let mut out = real_parent;
            for seg in tail.into_iter().rev() {
                out.push(seg);
            }
            return out;
        }
        cur = parent;
    }
    clean
}

/// 规范化路径并生成无特殊字符的短文件名哈希键（Windows 下做大小写折叠）。
pub fn path_identity_key(path: &Path) -> String {
    let normalized = canonicalize_deepest(path);
    let mut text = normalized.to_string_lossy().into_owned();
    if cfg!(windows) {
        text = text.replace('/', "\\").to_lowercase();
        while text.len() > 3 && text.ends_with('\\') {
            text.pop();
        }
    } else {
        while text.len() > 1 && text.ends_with('/') {
            text.pop();
        }
    }
    let digest = Sha1::digest(text.as_bytes());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// 清洗单个路径片段：仅保留安全 ASCII 字符，阻断 `..`、斜杠、冒号等危险字符。
pub(crate) fn safe_segment(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "default".into();
    }
    let mut safe: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while safe.contains("..") {
        safe = safe.replace("..", "__");
    }
    if safe.is_empty() || safe.chars().all(|c| c == '.' || c == '_') {
        return "default".into();
    }
    safe
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cairn-lock-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn with_file_lock_serializes_concurrent_threads() {
        let dir = temp_dir("mutex");
        let lock_path = dir.join("nested/state.lock");
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let count = Arc::new(AtomicUsize::new(0));

        std::thread::scope(|scope| {
            for _ in 0..8 {
                let lock_path = lock_path.clone();
                let active = active.clone();
                let max_active = max_active.clone();
                let count = count.clone();
                scope.spawn(move || {
                    for _ in 0..10 {
                        with_file_lock(&lock_path, || {
                            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                            max_active.fetch_max(cur, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(2));
                            count.fetch_add(1, Ordering::SeqCst);
                            active.fetch_sub(1, Ordering::SeqCst);
                            Ok(())
                        })
                        .unwrap();
                    }
                });
            }
        });

        assert_eq!(count.load(Ordering::SeqCst), 80);
        assert_eq!(max_active.load(Ordering::SeqCst), 1);
        assert!(!is_locked(&lock_path));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn persistent_rw_leases_enforce_shared_vs_exclusive() {
        let dir = temp_dir("rw-lease");
        let lock_path = dir.join("leases/row.lock");
        assert!(!is_exclusively_blocked(&lock_path));
        assert!(!is_shared_blocked(&lock_path));

        // 多个共享锁可并行持有，排他写锁被阻断。
        let r1 = try_acquire_shared_lease(&lock_path)
            .unwrap()
            .expect("应拿到共享锁 1");
        let r2 = try_acquire_shared_lease(&lock_path)
            .unwrap()
            .expect("应拿到共享锁 2");
        assert!(is_exclusively_blocked(&lock_path));
        assert!(!is_shared_blocked(&lock_path));
        assert!(try_acquire_exclusive_lease(&lock_path).unwrap().is_none());

        drop(r1);
        assert!(is_exclusively_blocked(&lock_path));
        drop(r2);
        assert!(!is_exclusively_blocked(&lock_path));
        // 持久化锁文件释放后不删除，消除 Windows/Unix unlink 竞态。
        assert!(lock_path.exists());

        // 排他写锁阻断共享读锁与另一个排他写锁。
        let w = try_acquire_exclusive_lease(&lock_path)
            .unwrap()
            .expect("应拿到排他锁");
        assert!(is_exclusively_blocked(&lock_path));
        assert!(is_shared_blocked(&lock_path));
        assert!(try_acquire_shared_lease(&lock_path).unwrap().is_none());
        assert!(try_acquire_exclusive_lease(&lock_path).unwrap().is_none());
        drop(w);
        assert!(!is_exclusively_blocked(&lock_path));
        assert!(!is_shared_blocked(&lock_path));

        // 释放后可立即重获。
        let _again = try_acquire_exclusive_lease(&lock_path)
            .unwrap()
            .expect("释放后应可重获");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lease_stress_has_single_winner_at_a_time() {
        let dir = temp_dir("stress");
        let lock_path = dir.join("shared.lock");
        let deadline = Instant::now() + Duration::from_millis(300);
        let active = Arc::new(AtomicUsize::new(0));
        let overlap = Arc::new(AtomicUsize::new(0));
        std::thread::scope(|scope| {
            for _ in 0..6 {
                let lock_path = lock_path.clone();
                let active = active.clone();
                let overlap = overlap.clone();
                scope.spawn(move || {
                    while Instant::now() < deadline {
                        if let Ok(Some(guard)) = try_acquire_lease(&lock_path) {
                            let cur = active.fetch_add(1, Ordering::SeqCst) + 1;
                            if cur > 1 {
                                overlap.fetch_add(1, Ordering::SeqCst);
                            }
                            std::thread::sleep(Duration::from_millis(1));
                            active.fetch_sub(1, Ordering::SeqCst);
                            drop(guard);
                        }
                    }
                });
            }
        });
        assert_eq!(overlap.load(Ordering::SeqCst), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn path_identity_key_is_stable_and_safe() {
        let dir = temp_dir("key");
        let a = dir.join("saves/world");
        let b = dir.join("saves/../saves/world");
        std::fs::create_dir_all(&a).unwrap();
        let ka = path_identity_key(&a);
        let kb = path_identity_key(&b);
        assert_eq!(ka, kb);
        assert_eq!(ka.len(), 40);
        assert!(ka.chars().all(|c| c.is_ascii_hexdigit()));

        // 目标尚未创建时，必须与创建后算出完全相同的键（覆盖 Windows 8.3 短路径与符号链接祖先）。
        let future = dir.join("missing/nested/cairn-gc-same.log");
        let before = path_identity_key(&future);
        std::fs::create_dir_all(future.parent().unwrap()).unwrap();
        std::fs::write(&future, b"ok").unwrap();
        let after = path_identity_key(&future);
        assert_eq!(before, after);

        #[cfg(unix)]
        {
            let real_dir = dir.join("real-target");
            let link_dir = dir.join("link-alias");
            std::fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
            let via_link = link_dir.join("sub/gc.log");
            let via_real = real_dir.join("sub/gc.log");
            let before_link = path_identity_key(&via_link);
            let before_real = path_identity_key(&via_real);
            assert_eq!(before_link, before_real);
            std::fs::create_dir_all(via_real.parent().unwrap()).unwrap();
            std::fs::write(&via_real, b"gc").unwrap();
            assert_eq!(before_link, path_identity_key(&via_link));
            assert_eq!(before_link, path_identity_key(&via_real));
        }

        assert_eq!(safe_segment("../1.21.1:alpha/s 1"), "___1.21.1_alpha_s_1");
        assert_eq!(safe_segment("   "), "default");
        assert_eq!(safe_segment(".."), "default");
        assert_eq!(safe_segment("___"), "default");
        let _ = std::fs::remove_dir_all(dir);
    }
}
