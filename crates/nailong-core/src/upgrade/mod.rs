//! 升级整合包（设计见 docs/design/32）。
//!
//! 新版本先装进临时文件夹，一个现有文件都不动；再和旧包（`.cairn-pack.json`）、
//! 现在的文件三方比较：谁改了听谁的，两边都改了才问。确认后原地改（先留恢复点，
//! 出错自动退回），或者另装一份，把存档、设置和你加的东西带过去。

pub mod merge;

use crate::error::{Error, Result};
use crate::http::{FileSpec, Http};
use crate::install::modpack::{self, Staged};
use crate::mods::ContentKind;
use crate::packlock::{self, Lock, content_kind, slash};
use crate::paths::Root;
use crate::progress::{Progress, Sink};
use crate::{installed, rollback, versions};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// 一个内容文件在某一边的样子。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    /// 相对游戏目录，停用的带 `.disabled`。
    pub path: String,
    pub sha1: String,
    pub enabled: bool,
}

/// Mod、资源包、光影在三边的情况。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Case {
    /// 整合包换了新版本，你没动过：换成新的。
    Update,
    /// 新包新加的。
    Added,
    /// 你换过版本，新包也换了。
    YouChanged,
    /// 你删了，新包还有。
    YouRemoved,
    /// 整合包去掉了。
    PackRemoved,
    /// 你自己加的，新包里没有。
    YouAdded,
    /// 你加的，新包也带了（版本不一样）。
    BothAdded,
    /// 没有旧包的记录：新包里没有，分不清是你加的还是整合包去掉的。
    Unknown,
}

impl Case {
    /// 要不要你选。
    pub fn ask(self) -> bool {
        !matches!(self, Case::Update | Case::Added)
    }

    /// 默认：true 照你现在的，false 照新包。
    fn default_mine(self) -> bool {
        matches!(self, Case::YouRemoved | Case::YouAdded | Case::Unknown)
    }
}

/// 你留下的 Mod 在新版本上能不能用（MC 版本或加载器变了才查）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Compat {
    /// MC 版本和加载器都没变，不用查。
    Same,
    /// 这个文件就能用。
    Fits,
    /// Modrinth 上有适配新版本的：一起换。
    Update(Replacement),
    /// 没有适配新版本的：停用，不删。
    Missing,
    /// 查不到（不在 Modrinth 上，或者没联网）：停用，不删。
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Replacement {
    pub file_name: String,
    pub url: String,
    pub sha1: String,
    pub size: Option<u64>,
    pub version: String,
}

#[derive(Debug, Clone)]
pub struct Content {
    pub kind: ContentKind,
    pub name: String,
    pub base: Option<Side>,
    pub mine: Option<Side>,
    pub new: Option<Side>,
    pub case: Case,
    /// 选择：true 照你现在的（留着 / 不装回 / 用你的版本），false 照新包。
    pub keep_mine: bool,
    /// jar 里有方块：去掉后，世界里的这些方块会消失。
    pub blocks: bool,
    pub compat: Compat,
}

/// 升级后这一项是什么样。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Final {
    New {
        enabled: bool,
    },
    Mine {
        enabled: bool,
        replace: Option<Replacement>,
    },
    Absent,
}

impl Content {
    fn result(&self) -> Final {
        let new = || Final::New {
            enabled: self.new_enabled(),
        };
        let mine = || {
            let side = self.mine.as_ref().expect("留你的就一定有你的文件");
            match &self.compat {
                Compat::Update(r) => Final::Mine {
                    enabled: side.enabled,
                    replace: Some(r.clone()),
                },
                Compat::Missing | Compat::Unknown => Final::Mine {
                    enabled: false,
                    replace: None,
                },
                Compat::Same | Compat::Fits => Final::Mine {
                    enabled: side.enabled,
                    replace: None,
                },
            }
        };
        match (self.case, self.keep_mine) {
            (Case::Update | Case::Added, _) => new(),
            (Case::YouChanged | Case::BothAdded, false) => new(),
            (Case::YouChanged | Case::BothAdded, true) => mine(),
            (Case::YouRemoved, true) => Final::Absent,
            (Case::YouRemoved, false) => new(),
            (Case::PackRemoved | Case::YouAdded | Case::Unknown, true) => mine(),
            (Case::PackRemoved | Case::YouAdded | Case::Unknown, false) => Final::Absent,
        }
    }

    /// 换成新包的文件时启用不启用：你停用过整合包的 Mod，升级后还是停用。
    fn new_enabled(&self) -> bool {
        let new = self.new.as_ref().is_none_or(|n| n.enabled);
        match (&self.base, &self.mine) {
            (Some(b), Some(m)) if b.enabled != m.enabled => m.enabled,
            (None, Some(m)) => m.enabled && new,
            _ => new,
        }
    }

    /// 升级后会被停用（你留下、但新版本上用不了的）。
    pub fn will_disable(&self) -> bool {
        matches!(self.result(), Final::Mine { enabled: false, .. })
            && self.mine.as_ref().is_some_and(|m| m.enabled)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// 用新包的：新加的、整合包改了你没动的、你删了但整合包改了的。
    Take,
    /// 整合包删了，你没动。
    Delete,
    /// 留你的：整合包没动这个文件，或者整合包删了、你改过。
    Keep,
    /// 按键合并好了，没有冲突。`kept` 是留了你几个键。
    Merged { text: String, kept: usize },
    /// 按键合并，有键两边都改了。
    Conflict(merge::Merged),
    /// 两边都改了，又没法按键合（脚本、任务文件等）：整份二选一。
    Whole,
}

#[derive(Debug, Clone)]
pub struct FileItem {
    pub path: String,
    pub change: Change,
    /// 只对 `Conflict`、`Whole` 有意义：true 留你的。
    pub keep_mine: bool,
}

impl FileItem {
    pub fn ask(&self) -> bool {
        matches!(self.change, Change::Conflict(_) | Change::Whole)
    }
}

#[derive(Debug)]
pub struct Plan {
    /// 要升级的版本（版本文件夹名）。
    pub id: String,
    pub game_dir: PathBuf,
    pub archive: PathBuf,
    staging: PathBuf,
    pub staged: Staged,
    pub new_lock: Lock,
    /// 旧包。0.50 以前装的没有记录。
    pub old: Option<Lock>,
    pub old_mc: String,
    pub old_loader: versions::Loader,
    pub old_loader_version: Option<String>,
    /// 现在的整合包版本号：旧包记录里的，没有记录就用版本信息里记的。
    pub old_version: Option<String>,
    pub content: Vec<Content>,
    pub files: Vec<FileItem>,
    /// 新包带的世界，现在没有、旧包也没带过的：加进来。
    pub new_worlds: Vec<String>,
}

/// 升级确认窗口顶上那排数字。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Summary {
    pub updated: usize,
    pub added: usize,
    pub removed: usize,
    pub configs: usize,
    pub kept: usize,
    pub asks: usize,
}

impl Plan {
    pub fn mc_changed(&self) -> bool {
        self.old_mc != self.staged.mc
    }

    pub fn loader_changed(&self) -> bool {
        self.old_loader != self.staged.loader
            || self.old_loader_version != self.staged.loader_version
    }

    /// 拖进来的就是现在这个版本：是重装（修复），不是升级。
    /// 没有旧包记录时只能看版本号。
    pub fn same_version(&self) -> bool {
        match &self.old {
            Some(old) => {
                old.name == self.new_lock.name
                    && old.version == self.new_lock.version
                    && old.source_sha1.is_some()
                    && old.source_sha1 == self.new_lock.source_sha1
            }
            None => self.old_version.is_some() && self.old_version == self.new_lock.version,
        }
    }

    pub fn summary(&self) -> Summary {
        let mut s = Summary::default();
        for item in &self.content {
            if item.case.ask() {
                s.asks += 1;
            }
            match (item.case, item.result()) {
                (Case::Update, _) => s.updated += 1,
                (Case::Added, _) => s.added += 1,
                (_, Final::Absent) if item.mine.is_some() => s.removed += 1,
                (_, Final::Mine { .. }) if item.case != Case::PackRemoved => s.kept += 1,
                _ => {}
            }
        }
        for file in &self.files {
            if file.ask() {
                s.asks += 1;
            }
            match &file.change {
                Change::Take | Change::Delete => s.configs += 1,
                Change::Merged { kept, .. } => {
                    s.configs += 1;
                    if *kept > 0 {
                        s.kept += 1;
                    }
                }
                Change::Keep => s.kept += 1,
                Change::Conflict(_) | Change::Whole => {}
            }
        }
        s
    }

    /// 不升了：删掉临时文件夹。
    pub fn discard(self) {
        let _ = std::fs::remove_dir_all(&self.staging);
    }
}

/// 升完的结果，一行显示。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// 另装一份时是新版本的名字；原地升级就是原来的。
    pub id: String,
    pub updated: usize,
    pub added: usize,
    pub removed: usize,
    pub kept: usize,
    pub disabled: usize,
    pub replaced: usize,
    pub worlds: usize,
}

/// 准备升级：装新包进临时文件夹，三方比较。现有的文件一个都不动。
///
/// `old_archive` 是旧版本的整合包文件：老版本 Cairn 装的没有记录时，给了它就和新装的一样准。
pub fn prepare(
    root: &Root,
    id: &str,
    archive: &Path,
    old_archive: Option<&Path>,
    mirror: &str,
    sink: &Sink,
) -> Result<Plan> {
    clean_stale(root);
    let game_dir = versions::game_dir(root, id);
    if !game_dir.is_dir() {
        return Err(Error::Plain(format!("找不到版本「{id}」")));
    }
    let staging = staging_dir(root)?;
    let mut old_dir: Option<PathBuf> = None;
    let result = (|| -> Result<Plan> {
        let staged = modpack::stage(root, archive, &staging, mirror, sink)?;
        (sink)(Progress::stage("记录整合包文件"));
        let new_lock = packlock::record(&staging, &staged, archive)?;
        let old = match old_archive {
            Some(path) => {
                let dir = staging_dir(root)?;
                old_dir = Some(dir.clone());
                (sink)(Progress::stage("读旧版本的整合包"));
                let s = modpack::stage(root, path, &dir, mirror, sink)?;
                Some(packlock::record(&dir, &s, path)?)
            }
            None => packlock::load(&game_dir),
        };
        let meta = versions::meta(root, id);
        let (old_mc, old_loader, old_loader_version) = match (&meta, &old) {
            (Some(m), _) => (m.mc.clone(), m.loader, m.loader_version.clone()),
            (None, Some(l)) => (l.mc.clone(), l.loader, l.loader_version.clone()),
            (None, None) => (String::new(), versions::Loader::Vanilla, None),
        };
        let old_version = match &old {
            Some(l) => l.version.clone(),
            None => meta.as_ref().and_then(|m| m.pack.as_ref()?.version.clone()),
        };
        (sink)(Progress::stage("比较文件"));
        let base_text = |sha1: &str| {
            packlock::base_text(&game_dir, sha1)
                .or_else(|| old_dir.as_ref().and_then(|d| packlock::base_text(d, sha1)))
        };
        let content = compare_content(&game_dir, &staging, old.as_ref(), &new_lock)?;
        let files = compare_files(&game_dir, &staging, old.as_ref(), &new_lock, &base_text)?;
        let new_worlds = new_worlds(&game_dir, old.as_ref(), &new_lock);
        let mut plan = Plan {
            id: id.to_string(),
            game_dir: game_dir.clone(),
            archive: archive.to_path_buf(),
            staging: staging.clone(),
            staged,
            new_lock,
            old,
            old_mc,
            old_loader,
            old_loader_version,
            old_version,
            content,
            files,
            new_worlds,
        };
        if plan.mc_changed() || plan.old_loader != plan.staged.loader {
            (sink)(Progress::stage("查你留下的 Mod 能不能用"));
            check_compat(&mut plan);
        }
        Ok(plan)
    })();
    if let Some(dir) = old_dir {
        let _ = std::fs::remove_dir_all(dir);
    }
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

fn staging_root(root: &Root) -> PathBuf {
    root.cache().join("pack-staging")
}

fn staging_dir(root: &Root) -> Result<PathBuf> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let millis = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dir = staging_root(root).join(format!(
        "{millis}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).map_err(|e| crate::error::io(&dir, e))?;
    Ok(dir)
}

/// 上次没走完留下的临时文件夹（超过一天的）。
fn clean_stale(root: &Root) {
    let Ok(entries) = std::fs::read_dir(staging_root(root)) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age.as_secs() > 24 * 3600);
        if old {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

// ---------- 比较：内容文件 ----------

#[derive(Debug, Clone)]
struct Item {
    kind: ContentKind,
    side: Side,
    mod_id: Option<String>,
    project: Option<String>,
}

fn lock_items(lock: &Lock) -> Vec<Item> {
    lock.files
        .iter()
        .filter_map(|f| {
            Some(Item {
                kind: content_kind(&f.path)?,
                side: Side {
                    path: f.path.clone(),
                    sha1: f.sha1.clone(),
                    enabled: !f.path.ends_with(".disabled"),
                },
                mod_id: f.mod_id.clone(),
                project: f.project.clone(),
            })
        })
        .collect()
}

/// 现在 `mods/`、`resourcepacks/`、`shaderpacks/` 第一层的文件。
fn mine_items(game_dir: &Path) -> Result<Vec<Item>> {
    let mut paths = Vec::new();
    for dir in ["mods", "resourcepacks", "shaderpacks"] {
        let Ok(entries) = std::fs::read_dir(game_dir.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let path = format!("{dir}/{}", entry.file_name().to_string_lossy());
            if content_kind(&path).is_some() {
                paths.push(path);
            }
        }
    }
    paths
        .par_iter()
        .map(|path| {
            let kind = content_kind(path).expect("上面筛过");
            let full = game_dir.join(path);
            let (sha1, _) = rollback::hash_file(&full)?;
            let mod_id = (kind == ContentKind::Mod)
                .then(|| installed::archive_info(&full, kind).1)
                .flatten();
            Ok(Item {
                kind,
                side: Side {
                    path: path.clone(),
                    sha1,
                    enabled: !path.ends_with(".disabled"),
                },
                mod_id,
                project: None,
            })
        })
        .collect()
}

fn file_name(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.strip_suffix(".disabled").unwrap_or(name)
}

/// 去掉版本号、加载器名之后的文件名：`jei-1.20.1-forge-15.2.0.jar` → `jei`。
fn loose_name(name: &str) -> String {
    let lower = name.to_lowercase();
    let stem = lower
        .strip_suffix(".jar")
        .or_else(|| lower.strip_suffix(".zip"))
        .unwrap_or(&lower);
    let versionish = |t: &str| {
        let t = t
            .strip_prefix("mc")
            .or_else(|| t.strip_prefix('v'))
            .or_else(|| t.strip_prefix('r'))
            .unwrap_or(t);
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        // 「32x」「4k」是贴图分辨率，不是版本号。
        digits > 0 && t.chars().count() - digits <= 2 && !t.ends_with(['x', 'k'])
    };
    let loaders = ["fabric", "forge", "neoforge", "quilt", "minecraft", "mc"];
    let kept: Vec<&str> = stem
        .split(['-', '_', '+', ' ', '.', '(', ')', '[', ']'])
        .filter(|t| !t.is_empty() && !versionish(t) && !loaders.contains(t))
        .collect();
    if kept.is_empty() {
        stem.to_string()
    } else {
        kept.join("-")
    }
}

/// 认「是同一个」用的几把钥匙：哈希、平台项目、mod id；没有 mod id 的用去掉版本号的文件名。
/// 任意一把对上就算同一个（新版本常常改文件名，有时连 mod id 都改）。
fn keys(item: &Item) -> Vec<String> {
    let kind = item.kind.folder();
    let mut out = vec![format!("sha:{}", item.side.sha1)];
    if let Some(p) = &item.project {
        out.push(format!("project:{p}"));
    }
    match &item.mod_id {
        Some(id) if item.kind == ContentKind::Mod => out.push(format!("mod:{id}")),
        _ => out.push(format!(
            "name:{kind}:{}",
            loose_name(file_name(&item.side.path))
        )),
    }
    out
}

/// 把三边的文件按钥匙分组。返回每组里三边各一个（旧包、现在、新包）。
/// 同一边一组里有好几个时（比如同一个 Mod 装了两份），多出来的各自成组。
fn group(sides: [&[Item]; 3]) -> Vec<[Option<&Item>; 3]> {
    let nodes: Vec<(usize, &Item)> = sides
        .iter()
        .enumerate()
        .flat_map(|(s, items)| items.iter().map(move |i| (s, i)))
        .collect();
    let mut parent: Vec<usize> = (0..nodes.len()).collect();
    fn find(parent: &mut [usize], mut x: usize) -> usize {
        while parent[x] != x {
            parent[x] = parent[parent[x]];
            x = parent[x];
        }
        x
    }
    let mut owner: HashMap<String, usize> = HashMap::new();
    for (n, (_, item)) in nodes.iter().enumerate() {
        for key in keys(item) {
            match owner.get(&key) {
                Some(&other) => {
                    let (a, b) = (find(&mut parent, n), find(&mut parent, other));
                    parent[a] = b;
                }
                None => {
                    owner.insert(key, n);
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for n in 0..nodes.len() {
        let r = find(&mut parent, n);
        groups.entry(r).or_default().push(n);
    }
    let mut out = Vec::new();
    for members in groups.into_values() {
        let mut row: [Vec<&Item>; 3] = Default::default();
        for n in members {
            row[nodes[n].0].push(nodes[n].1);
        }
        // 一边有好几个：和别的边哈希一样的那个留在组里，其余的单独成组。
        let shas: Vec<&str> = row.iter().flatten().map(|i| i.side.sha1.as_str()).collect();
        let mut main: [Option<&Item>; 3] = [None; 3];
        for (s, items) in row.iter_mut().enumerate() {
            if items.is_empty() {
                continue;
            }
            let pick = items
                .iter()
                .position(|i| shas.iter().filter(|h| **h == i.side.sha1).count() > 1)
                .unwrap_or(0);
            main[s] = Some(items.remove(pick));
            for extra in items.drain(..) {
                let mut alone: [Option<&Item>; 3] = [None; 3];
                alone[s] = Some(extra);
                out.push(alone);
            }
        }
        out.push(main);
    }
    out
}

fn compare_content(
    game_dir: &Path,
    staging: &Path,
    old: Option<&Lock>,
    new: &Lock,
) -> Result<Vec<Content>> {
    let base = old.map(lock_items).unwrap_or_default();
    let fresh = lock_items(new);
    let mine = mine_items(game_dir)?;
    let groups = group([&base, &mine, &fresh]);

    let has_base = old.is_some();
    let mut out = Vec::new();
    for [b, m, n] in groups {
        let side = |i: Option<&Item>| i.map(|i| i.side.clone());
        let (bs, ms, ns) = (side(b), side(m), side(n));
        let same = |a: &Option<Side>, c: &Option<Side>| match (a, c) {
            (Some(a), Some(c)) => a.sha1 == c.sha1,
            _ => false,
        };
        let case = match (&bs, &ms, &ns) {
            (Some(_), Some(m), Some(n)) => {
                if same(&bs, &ms) {
                    if same(&bs, &ns) && bs.as_ref().map(|b| &b.path) == Some(&n.path) {
                        continue;
                    }
                    Case::Update
                } else if m.sha1 == n.sha1 {
                    continue;
                } else {
                    Case::YouChanged
                }
            }
            (Some(_), None, Some(_)) => Case::YouRemoved,
            (Some(_), Some(_), None) => Case::PackRemoved,
            (Some(_), None, None) | (None, None, None) => continue,
            (None, Some(_), None) if has_base => Case::YouAdded,
            (None, Some(_), None) => Case::Unknown,
            (None, Some(m), Some(n)) => {
                if m.sha1 == n.sha1 {
                    continue;
                }
                // 没有旧包记录时，两边都有的当作整合包的，直接换新。
                if has_base {
                    Case::BothAdded
                } else {
                    Case::Update
                }
            }
            (None, None, Some(_)) => Case::Added,
        };
        let kind = m.or(n).or(b).map(|i| i.kind).unwrap_or(ContentKind::Mod);
        let shown = ms.as_ref().map(|s| game_dir.join(&s.path));
        let name = shown
            .clone()
            .or_else(|| ns.as_ref().map(|s| staging.join(&s.path)))
            .map(|p| installed::archive_info(&p, kind).0)
            .unwrap_or_else(|| {
                let path = &bs.as_ref().expect("至少一边有").path;
                file_name(path).to_string()
            });
        let blocks = matches!(case, Case::PackRemoved | Case::YouAdded | Case::Unknown)
            && kind == ContentKind::Mod
            && shown.as_ref().is_some_and(|p| has_blocks(p));
        out.push(Content {
            kind,
            name,
            base: bs,
            mine: ms,
            new: ns,
            case,
            keep_mine: case.default_mine(),
            blocks,
            compat: Compat::Same,
        });
    }
    out.sort_by(|a, b| {
        (a.case.ask(), a.kind.folder(), a.name.to_lowercase()).cmp(&(
            b.case.ask(),
            b.kind.folder(),
            b.name.to_lowercase(),
        ))
    });
    Ok(out)
}

/// jar 里有方块定义（`assets/*/blockstates/`）。
fn has_blocks(path: &Path) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(zip) = zip::ZipArchive::new(file) else {
        return false;
    };
    zip.file_names()
        .flatten()
        .any(|n| n.starts_with("assets/") && n.contains("/blockstates/") && n.ends_with(".json"))
}

// ---------- 比较：别的文件 ----------

/// 不按普通文件比的：内容文件、世界、Cairn 自己的记录。
fn special(path: &str) -> bool {
    content_kind(path).is_some()
        || path.starts_with("saves/")
        || path == packlock::FILE
        || path == ".nailong-content.json"
        || path.starts_with(".cairn-pack/")
}

fn compare_files(
    game_dir: &Path,
    staging: &Path,
    old: Option<&Lock>,
    new: &Lock,
    base_text: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<FileItem>> {
    let mut paths: BTreeSet<&str> = BTreeSet::new();
    for f in old.iter().flat_map(|l| &l.files).chain(&new.files) {
        if !special(&f.path) {
            paths.insert(&f.path);
        }
    }
    let paths: Vec<&str> = paths.into_iter().collect();
    let mine: Vec<Option<String>> = paths
        .par_iter()
        .map(|path| {
            let full = game_dir.join(path);
            if full.is_file() {
                rollback::hash_file(&full).map(|(h, _)| Some(h))
            } else {
                Ok(None)
            }
        })
        .collect::<Result<_>>()?;
    let mut out = Vec::new();
    for (path, m) in paths.into_iter().zip(mine) {
        let b = old.and_then(|l| l.file(path)).map(|f| f.sha1.clone());
        let n = new.file(path).map(|f| f.sha1.clone());
        let change = if m == n {
            continue;
        } else if m == b {
            if n.is_some() {
                Change::Take
            } else {
                Change::Delete
            }
        } else if n == b {
            Change::Keep
        } else if m.is_none() {
            // 你删了，整合包又改了：用新的。
            Change::Take
        } else if n.is_none() {
            // 整合包删了，你改过：留着，无害。
            Change::Keep
        } else {
            // 两边都改了：能按键合就按键合。
            let mine_text = std::fs::read(game_dir.join(path))
                .ok()
                .and_then(|b| String::from_utf8(b).ok());
            let new_text = std::fs::read(staging.join(path))
                .ok()
                .and_then(|b| String::from_utf8(b).ok());
            let base = b.as_deref().and_then(base_text);
            match (mine_text, new_text) {
                (Some(mt), Some(nt)) => match merge::merge(path, base.as_deref(), &mt, &nt) {
                    Some(merged) if merged.conflicts.is_empty() => {
                        if merged.pack == mt {
                            continue;
                        }
                        Change::Merged {
                            kept: merged.kept,
                            text: merged.pack,
                        }
                    }
                    Some(merged) => Change::Conflict(merged),
                    None => Change::Whole,
                },
                _ => Change::Whole,
            }
        };
        let keep_mine = match &change {
            Change::Conflict(merged) => merged.default_mine(path),
            // 脚本、任务这类整份的：默认用新包的（整合包更新的多半就是它们），游戏设置除外。
            Change::Whole => merge::personal(path),
            _ => false,
        };
        out.push(FileItem {
            path: path.to_string(),
            change,
            keep_mine,
        });
    }
    Ok(out)
}

fn world_of(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("saves/")?;
    let (world, inner) = rest.split_once('/')?;
    (!world.is_empty() && !inner.is_empty()).then_some(world)
}

fn new_worlds(game_dir: &Path, old: Option<&Lock>, new: &Lock) -> Vec<String> {
    let had: BTreeSet<&str> = old
        .iter()
        .flat_map(|l| &l.files)
        .filter_map(|f| world_of(&f.path))
        .collect();
    let fresh: BTreeSet<&str> = new.files.iter().filter_map(|f| world_of(&f.path)).collect();
    fresh
        .into_iter()
        .filter(|w| !had.contains(w) && !game_dir.join("saves").join(w).exists())
        .map(str::to_string)
        .collect()
}

// ---------- 留下的 Mod 能不能用 ----------

fn modrinth_loader(loader: versions::Loader) -> Option<&'static str> {
    match loader {
        versions::Loader::Fabric => Some("fabric"),
        versions::Loader::Forge => Some("forge"),
        versions::Loader::NeoForge => Some("neoforge"),
        versions::Loader::Vanilla => None,
    }
}

/// 问 Modrinth：你留下的 Mod 有没有适配新 MC 版本和加载器的。只发文件哈希。
fn check_compat(plan: &mut Plan) {
    let maybe_kept = |c: &Content| {
        c.kind == ContentKind::Mod
            && c.mine.is_some()
            && matches!(
                c.case,
                Case::YouAdded
                    | Case::Unknown
                    | Case::YouChanged
                    | Case::BothAdded
                    | Case::PackRemoved
            )
    };
    let hashes: Vec<String> = plan
        .content
        .iter()
        .filter(|c| maybe_kept(c))
        .filter_map(|c| c.mine.as_ref().map(|m| m.sha1.clone()))
        .collect();
    if hashes.is_empty() {
        return;
    }
    let found = modrinth_loader(plan.staged.loader)
        .and_then(|loader| lookup_updates(&hashes, &plan.staged.mc, loader).ok());
    for item in plan.content.iter_mut().filter(|c| maybe_kept(c)) {
        let sha1 = &item.mine.as_ref().expect("筛过").sha1;
        item.compat = match &found {
            None => Compat::Unknown,
            Some((known, updates)) => match updates.get(sha1) {
                Some(r) if &r.sha1 == sha1 => Compat::Fits,
                Some(r) => Compat::Update(r.clone()),
                None if known.contains(sha1) => Compat::Missing,
                None => Compat::Unknown,
            },
        };
    }
}

type Lookup = (BTreeSet<String>, HashMap<String, Replacement>);

fn lookup_updates(hashes: &[String], mc: &str, loader: &str) -> Result<Lookup> {
    let http = Http::new("official")?;
    let mut known = BTreeSet::new();
    let mut updates = HashMap::new();
    for batch in hashes.chunks(300) {
        let (status, value) = http.post_json(
            "https://api.modrinth.com/v2/version_files",
            &json!({"hashes": batch, "algorithm": "sha1"}),
            &[],
        )?;
        if status != 200 {
            return Err(Error::Plain(format!("Modrinth 返回 {status}")));
        }
        let hits: Vec<String> = value
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        known.extend(hits.iter().cloned());
        if hits.is_empty() {
            continue;
        }
        let (status, value) = http.post_json(
            "https://api.modrinth.com/v2/version_files/update",
            &json!({"hashes": hits, "algorithm": "sha1", "loaders": [loader], "game_versions": [mc]}),
            &[],
        )?;
        if status != 200 {
            return Err(Error::Plain(format!("Modrinth 返回 {status}")));
        }
        for (sha1, version) in value.as_object().into_iter().flatten() {
            if let Some(r) = replacement(version) {
                updates.insert(sha1.clone(), r);
            }
        }
    }
    Ok((known, updates))
}

fn replacement(version: &Value) -> Option<Replacement> {
    let files = version.get("files")?.as_array()?;
    let file = files
        .iter()
        .find(|f| f.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| files.first())?;
    let file_name = file.get("filename")?.as_str()?.to_string();
    if file_name.contains('/') || file_name.contains('\\') || !file_name.ends_with(".jar") {
        return None;
    }
    Some(Replacement {
        file_name,
        url: file.get("url")?.as_str()?.to_string(),
        sha1: file.pointer("/hashes/sha1")?.as_str()?.to_string(),
        size: file.get("size").and_then(Value::as_u64),
        version: version
            .get("version_number")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    })
}

// ---------- 动手 ----------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// 动手前给每个世界做一次快照。
    pub snapshot_worlds: bool,
}

/// 原地升级。先在核心内部强制获取目标目录排他写锁，再检查占用、下替换 Mod、做快照、留恢复点，出错自动退回。
pub fn apply(
    root: &Root,
    plan: Plan,
    options: Options,
    mirror: &str,
    sink: &Sink,
) -> Result<Report> {
    let result = apply_in_place(root, &plan, options, mirror, sink);
    plan.discard();
    result
}

fn apply_in_place(
    root: &Root,
    plan: &Plan,
    options: Options,
    mirror: &str,
    sink: &Sink,
) -> Result<Report> {
    let game = &plan.game_dir;
    let _row_lease = crate::launch::acquire_row_write_leases(root, &plan.id, game)?
        .ok_or_else(|| Error::Plain("这个版本正在运行或修改中，完成后再升级".into()))?;
    let open = crate::saves::worlds(game)
        .unwrap_or_default()
        .iter()
        .any(|w| crate::snapshots::world_in_use(&game.join("saves").join(&w.name)));
    if open {
        return Err(Error::Plain("游戏还开着，退出游戏再升级".into()));
    }
    download_replacements(root, plan, mirror, sink)?;
    if options.snapshot_worlds {
        snapshot_worlds(game, sink)?;
    }
    crate::cancel::check()?;
    (sink)(Progress::stage("留恢复点"));
    let (roots, extra) = touched(plan);
    let point = rollback::backup_with(
        game,
        &format!("升级到 {} 前", plan.new_lock.title()),
        &roots,
        &extra,
    )?;
    (sink)(Progress::stage("升级整合包"));
    match change_in_place(root, plan) {
        Ok(mut report) => {
            report.id = plan.id.clone();
            let _ = installed::scan_all(game);
            Ok(report)
        }
        Err(e) => match rollback::restore(game, &point.id) {
            Ok(_) => Err(Error::Plain(format!("升级没完成，已经退回原样：{e}"))),
            Err(back) => Err(Error::Plain(format!(
                "升级没完成，退回也失败了：{e}；{back}。恢复点还在，可以在恢复点里手动退回"
            ))),
        },
    }
}

/// 这次会动到的第一层文件夹和文件：恢复点要管它们。
fn touched(plan: &Plan) -> (Vec<String>, Vec<String>) {
    let mut roots = BTreeSet::new();
    let mut files = BTreeSet::new();
    let changed = plan
        .files
        .iter()
        .filter(|f| f.change != Change::Keep)
        .map(|f| f.path.as_str());
    for path in changed {
        match path.split_once('/') {
            Some((top, _)) if top != "saves" => {
                roots.insert(top.to_string());
            }
            Some(_) => {}
            None => {
                files.insert(path.to_string());
            }
        }
    }
    files.insert(format!("{}.json", plan.id));
    files.insert(format!("{}.jar", plan.id));
    files.insert(packlock::FILE.to_string());
    (roots.into_iter().collect(), files.into_iter().collect())
}

fn snapshot_worlds(game: &Path, sink: &Sink) -> Result<usize> {
    let worlds = crate::saves::worlds(game).unwrap_or_default();
    for (i, world) in worlds.iter().enumerate() {
        crate::cancel::check()?;
        (sink)(Progress {
            stage: format!("给世界做快照：{}", world.name),
            files_done: i as u64,
            files_total: worlds.len() as u64,
            ..Default::default()
        });
        crate::snapshots::backup(game, &world.name)
            .map_err(|e| Error::Plain(format!("给「{}」做快照失败：{e}", world.name)))?;
    }
    Ok(worlds.len())
}

const REPLACE_DIR: &str = ".cairn-replace";

/// 适配新版本的 Mod 先下到临时文件夹里。
fn download_replacements(root: &Root, plan: &Plan, mirror: &str, sink: &Sink) -> Result<()> {
    let specs: Vec<FileSpec> = plan
        .content
        .iter()
        .filter_map(|c| match c.result() {
            Final::Mine {
                replace: Some(r), ..
            } => Some(FileSpec {
                url: r.url.clone(),
                dest: plan.staging.join(REPLACE_DIR).join(&r.file_name),
                sha1: Some(r.sha1.clone()),
                size: r.size,
                verify_existing: true,
                label: None,
            }),
            _ => None,
        })
        .collect();
    if specs.is_empty() {
        return Ok(());
    }
    let http = Http::new(mirror)?;
    crate::blob::download_specs(root, &http, specs, "下载适配新版本的 Mod", sink)?;
    Ok(())
}

fn with_enabled(path: &str, enabled: bool) -> String {
    let bare = path.strip_suffix(".disabled").unwrap_or(path);
    if enabled {
        bare.to_string()
    } else {
        format!("{bare}.disabled")
    }
}

fn io<T>(path: &Path, r: std::io::Result<T>) -> Result<T> {
    r.map_err(|e| crate::error::io(path, e))
}

/// 搬过去：同一个盘直接改名，不行就复制。
fn place(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        io(parent, std::fs::create_dir_all(parent))?;
    }
    if to.is_file() {
        io(to, std::fs::remove_file(to))?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    io(to, std::fs::copy(from, to)).map(|_| ())
}

fn copy_file(from: &Path, to: &Path) -> Result<()> {
    if let Some(parent) = to.parent() {
        io(parent, std::fs::create_dir_all(parent))?;
    }
    io(to, std::fs::copy(from, to)).map(|_| ())
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(crate::error::io(path, e)),
        _ => Ok(()),
    }
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        io(parent, std::fs::create_dir_all(parent))?;
    }
    crate::paths::write_atomic(path, text.as_bytes())
}

/// 文本：冲突按你的选择。
fn merged_text(file: &FileItem) -> Option<&str> {
    match &file.change {
        Change::Merged { text, .. } => Some(text),
        Change::Conflict(m) if file.keep_mine => Some(&m.mine),
        Change::Conflict(m) => Some(&m.pack),
        _ => None,
    }
}

fn change_in_place(root: &Root, plan: &Plan) -> Result<Report> {
    let game = &plan.game_dir;
    let staging = &plan.staging;
    let mut report = Report::default();
    for item in &plan.content {
        let result = item.result();
        match &result {
            Final::New { enabled } => {
                let new = item.new.as_ref().expect("用新包的就一定有新包的文件");
                if let Some(mine) = &item.mine {
                    remove_file(&game.join(&mine.path))?;
                }
                place(
                    &staging.join(&new.path),
                    &game.join(with_enabled(&new.path, *enabled)),
                )?;
            }
            Final::Mine { enabled, replace } => {
                let mine = item.mine.as_ref().expect("留你的就一定有你的文件");
                let from = game.join(&mine.path);
                if let Some(r) = replace {
                    remove_file(&from)?;
                    let to = format!("mods/{}", r.file_name);
                    place(
                        &staging.join(REPLACE_DIR).join(&r.file_name),
                        &game.join(with_enabled(&to, *enabled)),
                    )?;
                    report.replaced += 1;
                } else if *enabled != mine.enabled {
                    let to = game.join(with_enabled(&mine.path, *enabled));
                    io(&to, std::fs::rename(&from, &to))?;
                }
            }
            Final::Absent => {
                if let Some(mine) = &item.mine {
                    remove_file(&game.join(&mine.path))?;
                }
            }
        }
        count(&mut report, item, &result);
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
        report.worlds += 1;
    }
    finish(root, plan, &plan.id, game)?;
    Ok(report)
}

fn count(report: &mut Report, item: &Content, result: &Final) {
    match (item.case, result) {
        (Case::Update, _) => report.updated += 1,
        (Case::Added, _) => report.added += 1,
        (_, Final::Absent) if item.mine.is_some() => report.removed += 1,
        (_, Final::Mine { .. }) if item.case != Case::PackRemoved => report.kept += 1,
        _ => {}
    }
    if item.will_disable() {
        report.disabled += 1;
    }
}

/// 写版本 JSON、整合包记录和旧包副本。
fn finish(root: &Root, plan: &Plan, id: &str, game: &Path) -> Result<()> {
    let staged = &plan.staged;
    let meta = versions::Meta {
        mc: staged.mc.clone(),
        loader: staged.loader,
        loader_version: staged.loader_version.clone(),
        profile: staged.profile.clone(),
        pack: Some(versions::Pack {
            name: staged.name.clone(),
            format: staged.format.to_string(),
            source: plan.new_lock.source.clone(),
            version: staged.version.clone(),
        }),
    };
    versions::create_locked(root, id, &staged.profile, meta)?;
    if game != plan.staging {
        for file in &plan.new_lock.files {
            if let (Some(from), Some(_)) = (
                packlock::base_path(&plan.staging, &file.sha1),
                packlock::base_path(game, &file.sha1),
            ) && from.is_file()
            {
                packlock::keep_base(game, &from, &file.sha1)?;
            }
        }
    }
    packlock::save(game, &plan.new_lock)?;
    packlock::prune_base(game, &plan.new_lock);
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Result<u64> {
    let mut bytes = 0;
    io(to, std::fs::create_dir_all(to))?;
    for entry in io(from, std::fs::read_dir(from))?.flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let kind = io(&src, entry.file_type())?;
        if kind.is_dir() {
            bytes += copy_tree(&src, &dst)?;
        } else if kind.is_file() {
            bytes += io(&dst, std::fs::copy(&src, &dst))?;
        }
    }
    Ok(bytes)
}

// ---------- 另装一份 ----------

/// 不带去新版本的：日志、缓存、备份、旧版本文件、记录文件。
fn left_behind(relative: &str, old_id: &str) -> bool {
    let top = relative.split('/').next().unwrap_or(relative);
    matches!(
        top,
        "logs"
            | "crash-reports"
            | "backups"
            | ".cache"
            | "natives"
            | "debug"
            | ".mixin.out"
            | ".fabric"
            | ".cairn-pack"
    ) || relative == packlock::FILE
        || relative == ".nailong-content.json"
        || relative == format!("{old_id}.json")
        || relative == format!("{old_id}.jar")
        || (!relative.contains('/')
            && (top.starts_with("hs_err_pid") || top.ends_with(".log") || top.contains(".tmp-")))
}

/// 新包装成一个新版本，再把存档、设置、你加的 Mod 带过去。原来的版本一点不动。
/// 核心内部按最多 8 次重试选定目标名并强制获取目标目录严格排他写锁，绝不覆盖已存在或运行中的目录。
pub fn apply_beside(
    root: &Root,
    plan: Plan,
    name: &str,
    mirror: &str,
    sink: &Sink,
) -> Result<Report> {
    let result = (|| -> Result<Report> {
        download_replacements(root, &plan, mirror, sink)?;
        let base = versions::safe_name(name);
        let mut tried = BTreeSet::new();
        let (new_id, target, _row_lease) = 'pick: {
            for seq in 0..8 {
                let candidate = if seq == 0 {
                    versions::unique_name(root, &base)
                } else {
                    let mut picked = None;
                    for offset in 0..64 {
                        let raw = versions::suffixed_name(&base, seq + 1 + offset);
                        let next = versions::unique_name(root, &raw);
                        if !tried.contains(&next) {
                            picked = Some(next);
                            break;
                        }
                    }
                    let Some(candidate) = picked else {
                        return Err(Error::Plain(
                            "未能生成可用的新版本名，请换一个更短的名字".into(),
                        ));
                    };
                    candidate
                };
                tried.insert(candidate.clone());
                let dir = root.version_dir(&candidate);
                let Some(lease) = crate::launch::acquire_row_write_leases(root, &candidate, &dir)?
                else {
                    continue;
                };
                if versions::name_taken(root, &candidate) {
                    continue;
                }
                break 'pick (candidate, dir, lease);
            }
            return Err(Error::Plain(
                "未能申请到可用的新版本目录写锁，请稍后重试".into(),
            ));
        };
        (sink)(Progress::stage("装成新版本"));
        if std::fs::rename(&plan.staging, &target).is_err() {
            if versions::name_taken(root, &new_id) {
                return Err(Error::Plain(format!("已经有叫「{new_id}」的版本了")));
            }
            if let Err(e) = copy_tree(&plan.staging, &target) {
                let _ = std::fs::remove_dir_all(&target);
                return Err(e);
            }
        }
        match change_beside(root, &plan, &new_id, &target, sink) {
            Ok(mut report) => {
                report.id = new_id;
                let _ = installed::scan_all(&target);
                Ok(report)
            }
            Err(e) => {
                let _ = std::fs::remove_dir_all(&target);
                Err(e)
            }
        }
    })();
    plan.discard();
    result
}

fn change_beside(
    root: &Root,
    plan: &Plan,
    new_id: &str,
    target: &Path,
    sink: &Sink,
) -> Result<Report> {
    let old = &plan.game_dir;
    let mut report = Report::default();
    for item in &plan.content {
        let result = item.result();
        let new_file = item.new.as_ref().map(|n| target.join(&n.path));
        match &result {
            Final::New { enabled } => {
                let new = item.new.as_ref().expect("用新包的就一定有新包的文件");
                if *enabled != new.enabled {
                    let to = target.join(with_enabled(&new.path, *enabled));
                    io(&to, std::fs::rename(target.join(&new.path), &to))?;
                }
            }
            Final::Mine { enabled, replace } => {
                if let Some(path) = &new_file {
                    remove_file(path)?;
                }
                let mine = item.mine.as_ref().expect("留你的就一定有你的文件");
                if let Some(r) = replace {
                    let to = format!("mods/{}", r.file_name);
                    place(
                        &target.join(REPLACE_DIR).join(&r.file_name),
                        &target.join(with_enabled(&to, *enabled)),
                    )?;
                    report.replaced += 1;
                } else {
                    copy_file(
                        &old.join(&mine.path),
                        &target.join(with_enabled(&mine.path, *enabled)),
                    )?;
                }
            }
            Final::Absent => {
                if let Some(path) = &new_file {
                    remove_file(path)?;
                }
            }
        }
        count(&mut report, item, &result);
    }
    let _ = std::fs::remove_dir_all(target.join(REPLACE_DIR));
    for file in &plan.files {
        let to = target.join(&file.path);
        let mine = old.join(&file.path);
        match (&file.change, merged_text(file)) {
            (_, Some(text)) => write_text(&to, text)?,
            (Change::Keep, _) | (Change::Whole, _)
                if file.keep_mine || file.change == Change::Keep =>
            {
                if mine.is_file() {
                    copy_file(&mine, &to)?;
                } else {
                    remove_file(&to)?;
                }
            }
            _ => {}
        }
    }
    // 整合包从来没带过的：存档、截图、服务器列表、小地图数据、你自己放的文件。
    let mut known: BTreeSet<&str> = plan
        .new_lock
        .files
        .iter()
        .map(|f| f.path.as_str())
        .collect();
    known.extend(
        plan.old
            .iter()
            .flat_map(|l| &l.files)
            .map(|f| f.path.as_str()),
    );
    let mut rest = Vec::new();
    collect_files(old, Path::new(""), &mut rest)?;
    let rest: Vec<String> = rest
        .into_iter()
        .map(|p| slash(&p))
        .filter(|p| {
            !known.contains(p.as_str())
                && content_kind(p).is_none()
                && !left_behind(p, &plan.id)
                && !target.join(p).exists()
        })
        .collect();
    let total = rest.len() as u64;
    for (i, path) in rest.iter().enumerate() {
        if i % 64 == 0 {
            (sink)(Progress {
                stage: "带上存档和设置".into(),
                files_done: i as u64,
                files_total: total,
                ..Default::default()
            });
        }
        copy_file(&old.join(path), &target.join(path))?;
    }
    report.worlds = crate::saves::worlds(target).map(|w| w.len()).unwrap_or(0);
    // 内容索引里有从哪下的记录（查更新要用）。
    let index = old.join(".nailong-content.json");
    if index.is_file() {
        copy_file(&index, &target.join(".nailong-content.json"))?;
    }
    finish(root, plan, new_id, target)?;
    if let Some(settings) = crate::launchcfg::load_all(root).get(&plan.id) {
        let _ = crate::launchcfg::save(root, new_id, settings);
    }
    Ok(report)
}

fn collect_files(dir: &Path, relative: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let here = dir.join(relative);
    for entry in io(&here, std::fs::read_dir(&here))?.flatten() {
        let inner = relative.join(entry.file_name());
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            // 整个不带的文件夹不用往下走。
            if left_behind(&slash(&inner), "") {
                continue;
            }
            collect_files(dir, &inner, out)?;
        } else if kind.is_file() {
            out.push(inner);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
