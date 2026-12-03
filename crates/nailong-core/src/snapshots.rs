//! 世界快照：像 git 一样按内容存，再细到区块。
//!
//! - 区域文件（`region/`、`entities/`、`poi/` 下的 `r.X.Z.mca`）按区块拆开，每个区块是一个对象，
//!   文件只记一张「区块表」（序号、保存时间、对象哈希）。没动过的区块两次快照共用一份，
//!   回档时也可以只把选中的几个区块换回去。
//! - 其他文件按内容分块（64 KiB–4 MiB）。
//! - 对象写进包文件（`repo/packs/*.pack` + `.idx`），不散成几十万个小文件。
//!   旧版本留下的散对象（`repo/objects/`）照样能读。

use crate::error::{Error, Result};
use crate::paths::Root;
use crate::region;
use crate::saves;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod store;
use store::*;
mod chunks;
pub use chunks::{
    Area, ChunkMap, ChunkRestore, ChunkState, Dimension, chunk_map, chunk_map_site, dimensions,
    restore_chunks, restore_chunks_site,
};

const MIN_CHUNK: usize = 64 * 1024;
const MAX_CHUNK: usize = 4 * 1024 * 1024;
const MASK: u64 = (1 << 18) - 1;
const WINDOW: usize = 32;
/// 比这大的普通文件边读边分块，不整个读进内存。
#[cfg(not(test))]
const STREAM_ABOVE: u64 = 64 * 1024 * 1024;
#[cfg(test)]
const STREAM_ABOVE: u64 = 256 * 1024;

/// 区域文件所在的三种目录。
const REGION_KINDS: [&str; 3] = ["region", "entities", "poi"];
const TABLE_MAGIC: &[u8; 4] = b"CRT1";
const TABLE_ROW: usize = 2 + 4 + 20;
const IDX_MAGIC: &[u8; 4] = b"CPK1";
const IDX_ROW: usize = 20 + 8 + 4;

/// 按仓库路径分桶的进程内锁，避免不同游戏目录的快照互相阻塞。
struct RepoLocks {
    held: Mutex<HashSet<PathBuf>>,
    ready: Condvar,
}

fn repo_locks() -> &'static RepoLocks {
    static LOCKS: OnceLock<RepoLocks> = OnceLock::new();
    LOCKS.get_or_init(|| RepoLocks {
        held: Mutex::new(HashSet::new()),
        ready: Condvar::new(),
    })
}

struct MemLock(PathBuf);

impl Drop for MemLock {
    fn drop(&mut self) {
        let locks = repo_locks();
        let mut held = locks
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        held.remove(&self.0);
        locks.ready.notify_all();
    }
}

/// 仓库锁：进程里按仓库一把，仓库的 `lock` 文件上再锁一把，挡住同时开着的另一个 Cairn。
struct RepoLock {
    _file: fs::File,
    _mem: MemLock,
}

fn lock(game_dir: &Path) -> Result<RepoLock> {
    let dir = repo_dir(game_dir);
    let key = std::path::absolute(&dir).unwrap_or_else(|_| dir.clone());
    let locks = repo_locks();
    let mem = {
        let mut held = locks
            .held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !held.insert(key.clone()) {
            crate::cancel::check()?;
            let (guard, _) = locks
                .ready
                .wait_timeout(held, Duration::from_millis(100))
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            held = guard;
        }
        MemLock(key)
    };
    fs::create_dir_all(&dir).map_err(|e| crate::error::io(&dir, e))?;
    let path = dir.join("lock");
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|e| crate::error::io(&path, e))?;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(fs::TryLockError::WouldBlock) => {
                crate::cancel::check()?;
                std::thread::sleep(Duration::from_millis(100));
            }
            // 有些网络盘不支持文件锁：只剩进程里那把。
            Err(fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => break,
            Err(fs::TryLockError::Error(e)) => return Err(crate::error::io(&path, e)),
        }
    }
    Ok(RepoLock {
        _file: file,
        _mem: mem,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub enabled: bool,
    pub interval_minutes: u64,
    /// 每个世界保留多少份快照。
    pub keep: usize,
    pub last_run: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            enabled: false,
            interval_minutes: 30,
            keep: 20,
            last_run: 0,
        }
    }
}

pub fn load_config(root: &Root) -> Config {
    let path = root.dir().join("backups.json");
    fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

pub fn save_config(root: &Root, config: &Config) -> Result<()> {
    let path = root.dir().join("backups.json");
    let bytes = serde_json::to_vec_pretty(config)
        .map_err(|e| Error::Plain(format!("备份配置序列化失败: {e}")))?;
    crate::paths::write_atomic(&path, &bytes)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub size: u64,
    /// 普通文件：按顺序拼起来就是原文件的那些块。区域文件为空。
    pub chunks: Vec<String>,
    /// 区域文件：区块表对象的哈希。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// 修改时间（毫秒）。大小和时间都没变的文件下次快照直接沿用，不再读。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub world: String,
    pub id: String,
    pub created_at: u64,
    pub bytes: u64,
    pub files: Vec<FileEntry>,
    /// 不是玩家点的快照时写明来由，比如「回档区块前」。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// 空文件夹（有些 Mod 只认文件夹在不在）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dirs: Vec<String>,
}

fn safe_name(name: &str) -> Result<&str> {
    let path = Path::new(name);
    let mut components = path.components();
    match (components.next(), components.next()) {
        (Some(Component::Normal(_)), None) => Ok(name),
        _ => Err(Error::Plain(format!("非法的存档名: {name}"))),
    }
}

fn repo_dir(game_dir: &Path) -> PathBuf {
    game_dir.join("backups").join("repo")
}

fn objects_dir(game_dir: &Path) -> PathBuf {
    repo_dir(game_dir).join("objects")
}

fn packs_dir(game_dir: &Path) -> PathBuf {
    repo_dir(game_dir).join("packs")
}

fn snapshots_root(game_dir: &Path) -> PathBuf {
    repo_dir(game_dir).join("snapshots")
}

fn snapshots_dir(game_dir: &Path, world: &str) -> PathBuf {
    snapshots_root(game_dir).join(world)
}

// ───────────────────────── 快照 ─────────────────────────

/// 一个世界和它的快照放在哪。启动器的世界在 `saves/` 下；服务端的世界在服务端文件夹里，
/// 快照放在别处。
#[derive(Debug, Clone)]
pub struct Site {
    /// 快照仓库在 `base/backups/repo`。
    pub base: PathBuf,
    /// 快照归在哪个名字下。
    pub world: String,
    /// 世界文件夹。
    pub dir: PathBuf,
}

impl Site {
    fn save(game_dir: &Path, world: &str) -> Result<Self> {
        let world = safe_name(world)?;
        Ok(Self {
            base: game_dir.to_path_buf(),
            world: world.to_string(),
            dir: saves::saves_dir(game_dir).join(world),
        })
    }
}

pub fn backup(game_dir: &Path, world: &str) -> Result<Snapshot> {
    backup_site(&Site::save(game_dir, world)?, None)
}

pub fn backup_site(site: &Site, note: Option<&str>) -> Result<Snapshot> {
    let _guard = lock(&site.base)?;
    backup_locked(site, note)
}

fn backup_locked(site: &Site, note: Option<&str>) -> Result<Snapshot> {
    let game_dir = site.base.as_path();
    let world = safe_name(&site.world)?;
    let source = site.dir.clone();
    if !source.join("level.dat").is_file() {
        return Err(Error::Plain(format!("找不到存档: {world}")));
    }
    let previous: HashMap<String, FileEntry> = list(game_dir, world)?
        .into_iter()
        .next()
        .map(|snapshot| {
            snapshot
                .files
                .into_iter()
                .map(|file| (file.path.clone(), file))
                .collect()
        })
        .unwrap_or_default();
    let mut store = Store::open(game_dir)?;
    let mut files = Vec::new();
    let mut bytes = 0u64;
    walk(&source, Path::new(""), &mut |relative, path| {
        let relative = relative.to_string_lossy().replace('\\', "/");
        // 游戏开着时 Windows 会锁住它；恢复出来的世界也用不着。
        if relative == "session.lock" {
            return Ok(());
        }
        let meta = fs::metadata(path).map_err(|e| crate::error::io(path, e))?;
        let modified = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64);
        if let Some(old) = previous.get(&relative)
            && modified.is_some()
            && old.modified == modified
            && old.size == meta.len()
            && store.has_entry(old)
        {
            bytes += old.size;
            files.push(old.clone());
            return Ok(());
        }
        if meta.len() > STREAM_ABOVE && !is_region_path(&relative) {
            let (size, chunks) = store_stream(&mut store, path)?;
            bytes += size;
            files.push(FileEntry {
                path: relative,
                size,
                chunks,
                region: None,
                modified,
            });
            return Ok(());
        }
        let mut data = Vec::new();
        fs::File::open(path)
            .and_then(|mut file| file.read_to_end(&mut data))
            .map_err(|e| crate::error::io(path, e))?;
        bytes += data.len() as u64;
        let slots = if is_region_path(&relative) {
            region::parse(&data)
        } else {
            None
        };
        let entry = if let Some(slots) = slots {
            let mut rows = Vec::with_capacity(slots.len());
            for slot in &slots {
                rows.push(Row {
                    index: slot.index,
                    timestamp: slot.timestamp,
                    hash: store.put(&slot.payload)?,
                });
            }
            let table = store.put(&encode_table(&rows))?;
            FileEntry {
                path: relative,
                size: data.len() as u64,
                chunks: Vec::new(),
                region: Some(hex(&table)),
                modified,
            }
        } else {
            let mut chunks = Vec::new();
            for chunk in split_chunks(&data) {
                chunks.push(hex(&store.put(chunk)?));
            }
            FileEntry {
                path: relative,
                size: data.len() as u64,
                chunks,
                region: None,
                modified,
            }
        };
        files.push(entry);
        Ok(())
    })?;
    store.finish()?;
    let snapshot = Snapshot {
        world: world.to_string(),
        id: format!("{}-{}", now_millis(), next_seq()),
        created_at: now(),
        bytes,
        files,
        note: note.map(str::to_string),
        dirs: empty_dirs(&source, Path::new("")),
    };
    let dir = snapshots_dir(game_dir, world);
    fs::create_dir_all(&dir).map_err(|e| crate::error::io(&dir, e))?;
    let path = dir.join(format!("{}.json", snapshot.id));
    let data =
        serde_json::to_vec(&snapshot).map_err(|e| Error::Plain(format!("快照序列化失败: {e}")))?;
    crate::paths::write_atomic(&path, &data)?;
    Ok(snapshot)
}

/// 一批快照的结果。
#[derive(Debug, Default)]
pub struct Batch {
    pub done: usize,
    /// 没做成的：哪个世界、为什么。
    pub failed: Vec<String>,
}

/// 给游戏目录下的每个世界做一份快照，再清掉旧的。有没做成的就先不清理。
pub fn backup_all(game_dir: &Path, keep: usize) -> Batch {
    let mut batch = Batch::default();
    let worlds = match saves::worlds(game_dir) {
        Ok(worlds) => worlds,
        Err(e) => {
            batch.failed.push(format!("{}：{e}", game_dir.display()));
            return batch;
        }
    };
    for world in worlds {
        match backup(game_dir, &world.name) {
            Ok(_) => batch.done += 1,
            Err(e) => batch.failed.push(format!("「{}」{e}", world.name)),
        }
    }
    if batch.failed.is_empty()
        && let Err(e) = prune(game_dir, keep)
    {
        batch.failed.push(format!("清理旧快照：{e}"));
    }
    batch
}

pub fn list(game_dir: &Path, world: &str) -> Result<Vec<Snapshot>> {
    let world = safe_name(world)?;
    let dir = snapshots_dir(game_dir, world);
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(&dir) else {
        return Ok(out);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(data) = fs::read(&path) else {
            continue;
        };
        if let Ok(snapshot) = serde_json::from_slice::<Snapshot>(&data) {
            out.push(snapshot);
        }
    }
    // created_at 只到秒；同一秒内的多次备份用 id（毫秒-序号）兜底，
    // 否则 read_dir 的顺序会让“最新快照”不稳定，prune 可能删错。
    // id 按数字比：按字符串比时同一毫秒里的 `-11` 会排在 `-8` 前面。
    out.sort_by(|a, b| {
        (b.created_at, id_order(&b.id), &b.id).cmp(&(a.created_at, id_order(&a.id), &a.id))
    });
    Ok(out)
}

/// 快照 id「毫秒-序号」按数字排序用的键；不是这个格式的排在前面（当成最旧）。
fn id_order(id: &str) -> (u128, u64) {
    id.split_once('-')
        .and_then(|(millis, seq)| Some((millis.parse().ok()?, seq.parse().ok()?)))
        .unwrap_or((0, 0))
}

fn load(game_dir: &Path, world: &str, id: &str) -> Result<Snapshot> {
    let world = safe_name(world)?;
    let id = safe_name(id)?;
    let path = snapshots_dir(game_dir, world).join(format!("{id}.json"));
    let data = fs::read(&path).map_err(|e| crate::error::io(&path, e))?;
    serde_json::from_slice(&data).map_err(|e| Error::Plain(format!("快照损坏: {e}")))
}

/// 只看文件名统计快照：份数和最新一份的时间（秒）。
///
/// 快照 id 是“毫秒-序号”，不用解析整份清单，启动台可以随时调用。
pub fn summary(game_dir: &Path, world: &str) -> Result<(usize, Option<u64>)> {
    let world = safe_name(world)?;
    let Ok(entries) = fs::read_dir(snapshots_dir(game_dir, world)) else {
        return Ok((0, None));
    };
    let mut count = 0;
    let mut latest: Option<u64> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        count += 1;
        let millis = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .and_then(|stem| stem.split('-').next())
            .and_then(|millis| millis.parse::<u64>().ok());
        if let Some(secs) = millis.map(|millis| millis / 1000) {
            latest = Some(latest.map_or(secs, |current| current.max(secs)));
        }
    }
    Ok((count, latest))
}

/// 整个世界恢复到 `saves/<world>`；目录已存在时改名为 `<world>-restored-<时间>`。
pub fn restore(game_dir: &Path, world: &str, id: &str) -> Result<PathBuf> {
    let _guard = lock(game_dir)?;
    let snapshot = load(game_dir, world, id)?;
    let world_name = safe_name(&snapshot.world)?;
    let saves = saves::saves_dir(game_dir);
    fs::create_dir_all(&saves).map_err(|e| crate::error::io(&saves, e))?;
    let mut target = saves.join(world_name);
    if target.exists() {
        let base = format!("{world_name}-restored-{}", now());
        target = saves.join(&base);
        let mut suffix = 2u32;
        while target.exists() {
            target = saves.join(format!("{base}-{suffix}"));
            suffix += 1;
        }
    }
    extract_whole(game_dir, &snapshot, &target)?;
    Ok(target)
}

/// 把快照整份写进一个新文件夹。
pub fn restore_to(site: &Site, id: &str, target: &Path) -> Result<()> {
    let _guard = lock(&site.base)?;
    if target.exists() {
        return Err(Error::Plain(format!("已经有了：{}", target.display())));
    }
    extract_whole(&site.base, &load(&site.base, &site.world, id)?, target)
}

/// 快照里一个文件的内容；没有这个文件时为 None。
pub fn read_file(site: &Site, id: &str, path: &str) -> Result<Option<Vec<u8>>> {
    let _guard = lock(&site.base)?;
    let snapshot = load(&site.base, &site.world, id)?;
    let Some(entry) = snapshot.files.iter().find(|f| f.path == path) else {
        return Ok(None);
    };
    let mut store = Store::open(&site.base)?;
    file_bytes(&mut store, entry).map(Some)
}

/// 先整份写进旁边的临时文件夹，全部写好再改名：中途失败不留半个世界。
fn extract_whole(game_dir: &Path, snapshot: &Snapshot, target: &Path) -> Result<()> {
    let parent = target.parent().unwrap_or(Path::new("."));
    let part = parent.join(format!(
        "{}{}-{}",
        saves::PART_PREFIX,
        now_millis(),
        next_seq()
    ));
    let done = fs::create_dir_all(&part)
        .map_err(|e| crate::error::io(&part, e))
        .and_then(|()| extract(game_dir, snapshot, &part))
        .and_then(|()| fs::rename(&part, target).map_err(|e| crate::error::io(target, e)));
    if done.is_err() {
        let _ = fs::remove_dir_all(&part);
    }
    done
}

fn extract(game_dir: &Path, snapshot: &Snapshot, target: &Path) -> Result<()> {
    let mut store = Store::open(game_dir)?;
    for file in &snapshot.files {
        let relative = safe_relative(&file.path)?;
        let dest = target.join(&relative);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| crate::error::io(parent, e))?;
        }
        if file.region.is_none() {
            write_chunks(&mut store, file, &dest)?;
        } else {
            let bytes = file_bytes(&mut store, file)?;
            fs::write(&dest, &bytes).map_err(|e| crate::error::io(&dest, e))?;
        }
    }
    for dir in &snapshot.dirs {
        let dest = target.join(safe_relative(dir)?);
        fs::create_dir_all(&dest).map_err(|e| crate::error::io(&dest, e))?;
    }
    Ok(())
}

/// 对象库的对象数和占用字节数（用于界面展示“仓库”规模）。
pub fn repo_stats(game_dir: &Path) -> (usize, u64) {
    let mut count = 0usize;
    let mut bytes = 0u64;
    if let Ok(prefixes) = fs::read_dir(objects_dir(game_dir)) {
        for prefix in prefixes.flatten() {
            if let Ok(entries) = fs::read_dir(prefix.path()) {
                for entry in entries.flatten() {
                    if let Ok(meta) = entry.metadata()
                        && meta.is_file()
                    {
                        count += 1;
                        bytes += meta.len();
                    }
                }
            }
        }
    }
    let packs = packs_dir(game_dir);
    for (name, rows) in read_indexes(&packs) {
        count += rows.len();
        bytes += fs::metadata(packs.join(format!("{name}.pack"))).map_or(0, |m| m.len());
    }
    (count, bytes)
}

pub fn delete(game_dir: &Path, world: &str, id: &str) -> Result<()> {
    let _guard = lock(game_dir)?;
    let world = safe_name(world)?;
    let id = safe_name(id)?;
    let path = snapshots_dir(game_dir, world).join(format!("{id}.json"));
    fs::remove_file(&path).map_err(|e| crate::error::io(&path, e))
}

/// 每个世界只保留最新 N 份快照，并清掉没有任何快照引用的对象。
///
/// 按快照仓库里的目录走，不看现在 `saves/` 里还有哪些世界：
/// 删掉的世界留下的快照照样保留、照样算引用，之后还能整份恢复。
pub fn prune(game_dir: &Path, keep: usize) -> Result<(usize, usize)> {
    if !repo_dir(game_dir).is_dir() {
        return Ok((0, 0));
    }
    let _guard = lock(game_dir)?;
    // 此时拿着仓库锁，不会和正在进行的整份恢复冲突；顺带清掉上次被强杀留下的临时目录。
    cleanup_stale_parts(game_dir);
    let mut removed = 0usize;
    let mut kept = Vec::new();
    if let Ok(entries) = fs::read_dir(snapshots_root(game_dir)) {
        for entry in entries.flatten() {
            if !entry.path().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            let Ok(items) = list(game_dir, &name) else {
                continue;
            };
            for (index, snapshot) in items.into_iter().enumerate() {
                if index >= keep.max(1) {
                    let path = snapshots_dir(game_dir, &name).join(format!("{}.json", snapshot.id));
                    if fs::remove_file(path).is_ok() {
                        removed += 1;
                    }
                } else {
                    kept.push(snapshot);
                }
            }
        }
    }
    // 读不了的清单（不是 JSON、正在写）不会出现在 kept 里；它引用的对象一旦被删就再也恢复不了。
    // 发现这种清单就只删旧快照、不回收对象。
    if has_unreadable_manifest(game_dir) {
        return Ok((removed, 0));
    }

    let mut store = Store::open(game_dir)?;
    let mut referenced: HashSet<Hash> = HashSet::new();
    for snapshot in &kept {
        for file in &snapshot.files {
            for chunk in &file.chunks {
                if let Some(hash) = unhex(chunk) {
                    referenced.insert(hash);
                }
            }
            if let Some(table) = file.region.as_deref().and_then(unhex) {
                referenced.insert(table);
                // 区块表丢了的快照本来就坏了；表在但读不出来时不敢回收，整个停下。
                if let Some(data) = store.get_opt(&table)? {
                    for row in decode_table(&data)? {
                        referenced.insert(row.hash);
                    }
                }
            }
        }
    }
    drop(store);

    let mut deleted = 0usize;
    let objects = objects_dir(game_dir);
    if let Ok(prefixes) = fs::read_dir(&objects) {
        for prefix in prefixes.flatten() {
            let dir = prefix.path();
            if !dir.is_dir() {
                continue;
            }
            if let Ok(entries) = fs::read_dir(&dir) {
                for entry in entries.flatten() {
                    let full = format!(
                        "{}{}",
                        prefix.file_name().to_string_lossy(),
                        entry.file_name().to_string_lossy()
                    );
                    if unhex(&full).is_none_or(|hash| !referenced.contains(&hash))
                        && fs::remove_file(entry.path()).is_ok()
                    {
                        deleted += 1;
                    }
                }
            }
        }
    }
    deleted += repack(game_dir, &referenced)?;
    Ok((removed, deleted))
}

fn cleanup_stale_parts(game_dir: &Path) {
    let Ok(entries) = fs::read_dir(saves::saves_dir(game_dir)) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(saves::PART_PREFIX))
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn has_unreadable_manifest(game_dir: &Path) -> bool {
    let Ok(worlds) = fs::read_dir(snapshots_root(game_dir)) else {
        return false;
    };
    worlds.flatten().any(|world| {
        fs::read_dir(world.path()).is_ok_and(|entries| {
            entries.flatten().any(|entry| {
                let path = entry.path();
                path.extension().and_then(|e| e.to_str()) == Some("json")
                    && fs::read(&path)
                        .ok()
                        .and_then(|data| serde_json::from_slice::<Snapshot>(&data).ok())
                        .is_none()
            })
        })
    })
}

/// 包里全是没用的对象就删掉；没用的占到四分之一以上就把有用的挪进新包。返回扔掉的对象数。
fn repack(game_dir: &Path, referenced: &HashSet<Hash>) -> Result<usize> {
    let dir = packs_dir(game_dir);
    let indexes = read_indexes(&dir);
    let named: HashSet<&str> = indexes.iter().map(|(name, _)| name.as_str()).collect();
    // 没有索引的包、没写完的临时文件：都是中途出错留下的。
    if let Ok(entries) = fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().to_string();
            let orphan = file
                .strip_suffix(".pack")
                .is_some_and(|name| !named.contains(name));
            if orphan || file.ends_with(".tmp") || file.contains(".tmp-") {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let mut dropped = 0usize;
    let mut store = Store::open(game_dir)?;
    for (name, rows) in &indexes {
        let live: Vec<&PackRow> = rows.iter().filter(|r| referenced.contains(&r.0)).collect();
        let dead = rows.len() - live.len();
        if dead == 0 {
            continue;
        }
        let total: u64 = rows.iter().map(|r| r.2 as u64).sum();
        let waste: u64 = rows
            .iter()
            .filter(|r| !referenced.contains(&r.0))
            .map(|r| r.2 as u64)
            .sum();
        if !live.is_empty() && waste * 4 < total {
            continue;
        }
        if !live.is_empty() {
            // 先把有用的写进新包；新包落盘之后才删旧包。
            let pack = dir.join(format!("{name}.pack"));
            let mut file = fs::File::open(&pack).map_err(|e| crate::error::io(&pack, e))?;
            for (hash, offset, len) in live {
                let mut data = vec![0u8; *len as usize];
                file.seek(SeekFrom::Start(*offset))
                    .and_then(|_| file.read_exact(&mut data))
                    .map_err(|e| crate::error::io(&pack, e))?;
                if sha1(&data) != *hash {
                    return Err(Error::Plain(format!("快照数据损坏: {}", hex(hash))));
                }
                // 旧包还在索引里，put 会以为已经有了；先从索引里拿掉。
                store.index.remove(hash);
                store.put(&data)?;
            }
            store.finish()?;
        }
        let _ = fs::remove_file(dir.join(format!("{name}.idx")));
        let _ = fs::remove_file(dir.join(format!("{name}.pack")));
        store.open.remove(name);
        dropped += dead;
    }
    Ok(dropped)
}

/// 游戏打开世界时会锁住 `session.lock`。Windows 上锁是强制的，能直接看出来；
/// Linux 上 Java 用的是 POSIX 锁，和标准库的锁互不相认，看 `/proc/locks`。
pub fn world_in_use(world_dir: &Path) -> bool {
    let path = world_dir.join("session.lock");
    #[cfg(target_os = "linux")]
    if posix_locked(&path) {
        return true;
    }
    let Ok(file) = fs::OpenOptions::new().read(true).write(true).open(&path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(fs::TryLockError::WouldBlock) => true,
        Err(fs::TryLockError::Error(_)) => false,
    }
}

/// 有没有进程用 POSIX 锁锁着这个文件：按 inode 在 `/proc/locks` 里找。
#[cfg(target_os = "linux")]
fn posix_locked(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(locks) = fs::read_to_string("/proc/locks") else {
        return false;
    };
    // 设备号在容器、btrfs 上对不上，只比 inode；同号的误认只会让人多等一下，不会弄坏东西。
    let inode = meta.ino().to_string();
    locks.lines().any(|line| {
        line.split_whitespace().any(|w| w == "POSIX")
            && line
                .split_whitespace()
                .any(|w| w.matches(':').count() == 2 && w.rsplit(':').next() == Some(&inode))
    })
}

// ───────────────────────── 工具 ─────────────────────────

fn safe_relative(path: &str) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => out.push(part),
            _ => return Err(Error::Plain(format!("快照里有越界路径: {path}"))),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(Error::Plain("快照里有空路径".into()));
    }
    Ok(out)
}

/// 里面什么都没有的文件夹，相对世界目录。
fn empty_dirs(root: &Path, relative: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(root) else {
        return out;
    };
    let mut any = false;
    for entry in entries.flatten() {
        any = true;
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            out.extend(empty_dirs(&entry.path(), &relative.join(entry.file_name())));
        }
    }
    if !any && !relative.as_os_str().is_empty() {
        out.push(relative.to_string_lossy().replace('\\', "/"));
    }
    out.sort();
    out
}

fn walk(
    root: &Path,
    relative: &Path,
    handle: &mut impl FnMut(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let entries = fs::read_dir(root).map_err(|e| crate::error::io(root, e))?;
    let mut items: Vec<_> = entries.flatten().collect();
    items.sort_by_key(|entry| entry.file_name());
    for entry in items {
        let path = entry.path();
        let inner = relative.join(entry.file_name());
        let meta = entry.metadata().map_err(|e| crate::error::io(&path, e))?;
        if meta.is_dir() {
            walk(&path, &inner, handle)?;
        } else if meta.is_file() {
            handle(&inner, &path)?;
        }
    }
    Ok(())
}

fn split_chunks(data: &[u8]) -> Vec<&[u8]> {
    let mut cutter = Cutter::new();
    let mut out = Vec::new();
    let mut start = 0usize;
    for (index, &byte) in data.iter().enumerate() {
        if cutter.push(byte) {
            out.push(&data[start..=index]);
            start = index + 1;
        }
    }
    if start < data.len() {
        out.push(&data[start..]);
    }
    out
}

/// 内容定义分块的切点判断，一次喂一个字节；整块和边读边切得到同样的块。
struct Cutter {
    gear: &'static [u64; 256],
    hash: u64,
    window: [u8; WINDOW],
    index: usize,
    len: usize,
}

impl Cutter {
    fn new() -> Self {
        Self {
            gear: gear_table(),
            hash: 0,
            window: [0; WINDOW],
            index: 0,
            len: 0,
        }
    }

    /// 喂一个字节；返回 true 表示这个字节是当前块的最后一个。
    fn push(&mut self, byte: u8) -> bool {
        self.hash = self
            .hash
            .rotate_left(1)
            .wrapping_add(self.gear[byte as usize]);
        let slot = self.index % WINDOW;
        if self.index >= WINDOW {
            self.hash ^= self.gear[self.window[slot] as usize].rotate_left(WINDOW as u32);
        }
        self.window[slot] = byte;
        self.index += 1;
        self.len += 1;
        if self.len >= MAX_CHUNK || (self.len >= MIN_CHUNK && (self.hash & MASK) == 0) {
            self.hash = 0;
            self.len = 0;
            return true;
        }
        false
    }
}

fn gear_table() -> &'static [u64; 256] {
    use std::sync::OnceLock;
    static TABLE: OnceLock<[u64; 256]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut table = [0u64; 256];
        for slot in &mut table {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *slot = state;
        }
        table
    })
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

fn next_seq() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests;
