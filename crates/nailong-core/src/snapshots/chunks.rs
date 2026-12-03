//! 按区块回档：维度、区块地图和只换回选中的区块。

use super::*;

// ───────────────────────── 按区块回档 ─────────────────────────

/// 快照里的一个维度：`dir` 是相对世界目录的路径（主世界为空）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dimension {
    pub dir: String,
    pub label: String,
}

pub(super) fn dimension_label(dir: &str) -> String {
    match dir {
        "" | "dimensions/minecraft/overworld" => "主世界".into(),
        "DIM-1" | "dimensions/minecraft/the_nether" => "下界".into(),
        "DIM1" | "dimensions/minecraft/the_end" => "末地".into(),
        other => match other.strip_prefix("dimensions/") {
            Some(rest) => rest.replacen('/', ":", 1),
            None => other.to_string(),
        },
    }
}

/// 快照里有地形的维度，主世界、下界、末地在前。
pub fn dimensions(snapshot: &Snapshot) -> Vec<Dimension> {
    let mut dirs = BTreeSet::new();
    for file in &snapshot.files {
        let Some(head) = file
            .path
            .strip_suffix(file.path.rsplit('/').next().unwrap_or(""))
        else {
            continue;
        };
        if !is_region_path(&file.path) {
            continue;
        }
        let Some(dir) = head.strip_suffix("region/") else {
            continue;
        };
        dirs.insert(dir.trim_end_matches('/').to_string());
    }
    let rank = |dir: &str| match dimension_label(dir).as_str() {
        "主世界" => 0,
        "下界" => 1,
        "末地" => 2,
        _ => 3,
    };
    let mut out: Vec<Dimension> = dirs
        .into_iter()
        .map(|dir| Dimension {
            label: dimension_label(&dir),
            dir,
        })
        .collect();
    out.sort_by(|a, b| (rank(&a.dir), &a.dir).cmp(&(rank(&b.dir), &b.dir)));
    out
}

/// 区块和快照比起来怎么样了。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChunkState {
    /// 快照之后没再保存过。
    Same,
    /// 快照之后保存过。
    Changed,
    /// 快照之后才生成。回档会把它删掉，下次进游戏重新生成。
    Added,
    /// 快照里有、现在没有。
    Removed,
}

impl ChunkState {
    pub fn differs(self) -> bool {
        self != ChunkState::Same
    }
}

/// 一个维度里每个区块的状态，按保存时间比，只读文件头，很快。
#[derive(Debug, Clone, Default)]
pub struct ChunkMap {
    pub chunks: HashMap<(i32, i32), ChunkState>,
    /// 有变化的区块数。
    pub changed: usize,
    /// 变化最集中的地方（区块坐标），地图一打开先看这里。
    pub focus: (i32, i32),
}

pub(super) fn join_dir(dim: &str, kind: &str) -> String {
    if dim.is_empty() {
        kind.to_string()
    } else {
        format!("{dim}/{kind}")
    }
}

pub(super) fn check_dim(dim: &str) -> Result<()> {
    if !dim.is_empty() {
        safe_relative(dim)?;
    }
    Ok(())
}

pub fn chunk_map(game_dir: &Path, world: &str, id: &str, dim: &str) -> Result<ChunkMap> {
    chunk_map_site(&Site::save(game_dir, world)?, id, dim)
}

pub fn chunk_map_site(site: &Site, id: &str, dim: &str) -> Result<ChunkMap> {
    let (game_dir, world) = (site.base.as_path(), site.world.as_str());
    check_dim(dim)?;
    let _guard = lock(&site.base)?;
    let snapshot = load(game_dir, world, id)?;
    let world_dir = site.dir.clone();
    let prefix = format!("{}/", join_dir(dim, "region"));
    let mut saved: HashMap<(i32, i32), u32> = HashMap::new();
    let mut store = Store::open(game_dir)?;
    for file in &snapshot.files {
        let Some(name) = file.path.strip_prefix(&prefix) else {
            continue;
        };
        let Some((rx, rz)) = region::parse_name(name) else {
            continue;
        };
        for (index, slot) in saved_slots(&mut store, file)? {
            saved.insert(region::chunk_at(rx, rz, index), slot.timestamp);
        }
    }
    let mut now: HashMap<(i32, i32), u32> = HashMap::new();
    if let Ok(entries) = fs::read_dir(world_dir.join(join_dir(dim, "region"))) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some((rx, rz)) = region::parse_name(&name) else {
                continue;
            };
            for (index, timestamp) in region::header(&entry.path()) {
                now.insert(region::chunk_at(rx, rz, index), timestamp);
            }
        }
    }
    let mut map = ChunkMap::default();
    for (&pos, &then) in &saved {
        let state = match now.get(&pos) {
            Some(&current) if current == then => ChunkState::Same,
            Some(_) => ChunkState::Changed,
            None => ChunkState::Removed,
        };
        map.chunks.insert(pos, state);
    }
    for &pos in now.keys() {
        map.chunks.entry(pos).or_insert(ChunkState::Added);
    }
    // 落在哪个 8×8 的格子里的改动最多，就先看那里。
    let mut buckets: HashMap<(i32, i32), usize> = HashMap::new();
    for (&(x, z), state) in &map.chunks {
        if state.differs() {
            map.changed += 1;
            *buckets.entry((x >> 3, z >> 3)).or_default() += 1;
        }
    }
    map.focus = buckets
        .into_iter()
        .max_by_key(|&(pos, count)| (count, std::cmp::Reverse(pos)))
        .map(|((x, z), _)| (x * 8 + 4, z * 8 + 4))
        .or_else(|| {
            let n = map.chunks.len().max(1) as i64;
            let (sx, sz) = map
                .chunks
                .keys()
                .fold((0i64, 0i64), |(a, b), &(x, z)| (a + x as i64, b + z as i64));
            (!map.chunks.is_empty()).then(|| ((sx / n) as i32, (sz / n) as i32))
        })
        .unwrap_or((0, 0));
    Ok(map)
}

/// 要回档的一片区块：维度目录和两个角（区块坐标，含两端）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Area {
    pub dim: String,
    pub min: (i32, i32),
    pub max: (i32, i32),
}

impl Area {
    pub fn new(dim: &str, a: (i32, i32), b: (i32, i32)) -> Self {
        Self {
            dim: dim.to_string(),
            min: (a.0.min(b.0), a.1.min(b.1)),
            max: (a.0.max(b.0), a.1.max(b.1)),
        }
    }

    pub fn contains(&self, (x, z): (i32, i32)) -> bool {
        x >= self.min.0 && x <= self.max.0 && z >= self.min.1 && z <= self.max.1
    }

    pub fn count(&self) -> u64 {
        (self.max.0 - self.min.0 + 1) as u64 * (self.max.1 - self.min.1 + 1) as u64
    }
}

#[derive(Debug, Clone)]
pub struct ChunkRestore {
    /// 实际换回去的区块数（地形、实体、兴趣点任何一样不同都算）。
    pub chunks: usize,
    /// 动手之前自动做的那份快照，想撤销就恢复它。
    pub before: Option<String>,
}

/// 把世界里 `area` 这片区块换回快照里的样子：地形、实体和兴趣点一起换。
/// 快照里没有的区块会被删掉，下次进游戏重新生成。动手之前先自动快照一份当前的世界。
pub fn restore_chunks(game_dir: &Path, world: &str, id: &str, area: &Area) -> Result<ChunkRestore> {
    restore_chunks_site(&Site::save(game_dir, world)?, id, area)
}

pub fn restore_chunks_site(site: &Site, id: &str, area: &Area) -> Result<ChunkRestore> {
    let (game_dir, world) = (site.base.as_path(), site.world.as_str());
    check_dim(&area.dim)?;
    let _guard = lock(game_dir)?;
    let snapshot = load(game_dir, world, id)?;
    let world_dir = site.dir.clone();
    if !world_dir.join("level.dat").is_file() {
        return Err(Error::Plain(
            "这个世界已经不在了，先整份恢复再回档区块".into(),
        ));
    }
    if world_in_use(&world_dir) {
        return Err(Error::Plain(
            "游戏正在用这个世界，退出到标题画面再回档".into(),
        ));
    }
    let by_path: HashMap<&str, &FileEntry> = snapshot
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    let mut store = Store::open(game_dir)?;
    let mut writes: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    let mut changed: BTreeSet<(i32, i32)> = BTreeSet::new();
    let (rx0, rz0) = region::region_of(area.min.0, area.min.1);
    let (rx1, rz1) = region::region_of(area.max.0, area.max.1);
    for kind in REGION_KINDS {
        let dir_rel = join_dir(&area.dim, kind);
        for rx in rx0..=rx1 {
            for rz in rz0..=rz1 {
                let name = region::file_name(rx, rz);
                let rel = format!("{dir_rel}/{name}");
                let saved = match by_path.get(rel.as_str()) {
                    Some(entry) => saved_slots(&mut store, entry)?,
                    None => BTreeMap::new(),
                };
                let path = world_dir.join(&dir_rel).join(&name);
                let mut current: BTreeMap<u16, region::Slot> = BTreeMap::new();
                if path.is_file() {
                    let data = fs::read(&path).map_err(|e| crate::error::io(&path, e))?;
                    let slots = region::parse(&data)
                        .ok_or_else(|| Error::Plain(format!("{rel} 读不懂，没有改动任何文件")))?;
                    current = slots.into_iter().map(|s| (s.index, s)).collect();
                }
                let mut touched = false;
                for cz in (rz * 32).max(area.min.1)..=(rz * 32 + 31).min(area.max.1) {
                    for cx in (rx * 32).max(area.min.0)..=(rx * 32 + 31).min(area.max.0) {
                        let index = region::index_of(cx, cz);
                        let want = saved.get(&index);
                        let have = current.get(&index);
                        let same = match (want, have) {
                            (None, None) => true,
                            (Some(w), Some(h)) => w.same_as(&h.payload),
                            _ => false,
                        };
                        if same {
                            continue;
                        }
                        touched = true;
                        changed.insert((cx, cz));
                        let external = world_dir.join(&dir_rel).join(region::external_name(cx, cz));
                        if have.is_some_and(|h| region::is_external(&h.payload)) {
                            writes.push((external.clone(), None));
                        }
                        match want {
                            Some(w) => {
                                let payload = w.bytes(&mut store)?;
                                if region::is_external(&payload) {
                                    let mcc =
                                        format!("{dir_rel}/{}", region::external_name(cx, cz));
                                    let entry = by_path
                                        .get(mcc.as_str())
                                        .ok_or_else(|| Error::Plain(format!("快照里缺少 {mcc}")))?;
                                    writes.push((external, Some(file_bytes(&mut store, entry)?)));
                                }
                                current.insert(
                                    index,
                                    region::Slot {
                                        index,
                                        timestamp: w.timestamp,
                                        payload,
                                    },
                                );
                            }
                            None => {
                                current.remove(&index);
                            }
                        }
                    }
                }
                if touched {
                    let slots: Vec<region::Slot> = current.into_values().collect();
                    writes.push((path, Some(region::build(&slots)?)));
                }
            }
        }
    }
    if changed.is_empty() {
        return Ok(ChunkRestore {
            chunks: 0,
            before: None,
        });
    }
    let before = backup_locked(site, Some("回档区块前"))?;
    for (path, data) in writes {
        match data {
            Some(bytes) => crate::paths::write_atomic(&path, &bytes)?,
            None => match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(crate::error::io(&path, e)),
            },
        }
    }
    Ok(ChunkRestore {
        chunks: changed.len(),
        before: Some(before.id),
    })
}
