//! 快照的对象库：打包、索引、区块表和按内容分块读写。

use super::*;

// ───────────────────────── 对象库 ─────────────────────────

pub(super) type Hash = [u8; 20];
/// 包里的一个对象：哈希、偏移、长度。
pub(super) type PackRow = (Hash, u64, u32);

pub(super) fn sha1(data: &[u8]) -> Hash {
    Sha1::digest(data).into()
}

pub(super) fn hex(hash: &Hash) -> String {
    crate::http::hex(hash)
}

pub(super) fn unhex(text: &str) -> Option<Hash> {
    if text.len() != 40 {
        return None;
    }
    let mut out = [0u8; 20];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

pub(super) struct PackWriter {
    pub(super) name: String,
    pub(super) tmp: PathBuf,
    pub(super) file: BufWriter<fs::File>,
    pub(super) offset: u64,
    pub(super) rows: Vec<PackRow>,
}

impl Drop for PackWriter {
    fn drop(&mut self) {
        // 没走到 finish（出错、取消）：半个包不留下。finish 之后 tmp 已经改名，删不到。
        let _ = fs::remove_file(&self.tmp);
    }
}

/// 一个游戏目录下的快照对象库。
pub(super) struct Store {
    pub(super) packs_dir: PathBuf,
    pub(super) loose_dir: PathBuf,
    pub(super) index: HashMap<Hash, (String, u64, u32)>,
    pub(super) writer: Option<PackWriter>,
    pub(super) open: HashMap<String, fs::File>,
}

impl Store {
    pub(super) fn open(game_dir: &Path) -> Result<Self> {
        let packs_dir = packs_dir(game_dir);
        let mut index = HashMap::new();
        for (name, rows) in read_indexes(&packs_dir) {
            for (hash, offset, len) in rows {
                index.insert(hash, (name.clone(), offset, len));
            }
        }
        Ok(Self {
            packs_dir,
            loose_dir: objects_dir(game_dir),
            index,
            writer: None,
            open: HashMap::new(),
        })
    }

    pub(super) fn loose_path(&self, hash: &Hash) -> PathBuf {
        let text = hex(hash);
        self.loose_dir.join(&text[..2]).join(&text[2..])
    }

    pub(super) fn has(&self, hash: &Hash) -> bool {
        self.index.contains_key(hash) || self.loose_path(hash).is_file()
    }

    pub(super) fn put(&mut self, data: &[u8]) -> Result<Hash> {
        let hash = sha1(data);
        if self.has(&hash) {
            return Ok(hash);
        }
        if self.writer.is_none() {
            fs::create_dir_all(&self.packs_dir)
                .map_err(|e| crate::error::io(&self.packs_dir, e))?;
            let name = format!("{}-{}", now_millis(), next_seq());
            let tmp = self.packs_dir.join(format!("{name}.pack.tmp"));
            let file = fs::File::create(&tmp).map_err(|e| crate::error::io(&tmp, e))?;
            self.writer = Some(PackWriter {
                name,
                tmp,
                file: BufWriter::new(file),
                offset: 0,
                rows: Vec::new(),
            });
        }
        let writer = self.writer.as_mut().expect("刚建好");
        writer
            .file
            .write_all(data)
            .map_err(|e| crate::error::io(&writer.tmp, e))?;
        writer.rows.push((hash, writer.offset, data.len() as u32));
        self.index.insert(
            hash,
            (writer.name.clone(), writer.offset, data.len() as u32),
        );
        writer.offset += data.len() as u64;
        Ok(hash)
    }

    /// 把这次新写的对象落成一个包。不调用就什么都不留。
    pub(super) fn finish(&mut self) -> Result<()> {
        let Some(mut writer) = self.writer.take() else {
            return Ok(());
        };
        writer
            .file
            .flush()
            .map_err(|e| crate::error::io(&writer.tmp, e))?;
        writer
            .file
            .get_ref()
            .sync_all()
            .map_err(|e| crate::error::io(&writer.tmp, e))?;
        let pack = self.packs_dir.join(format!("{}.pack", writer.name));
        fs::rename(&writer.tmp, &pack).map_err(|e| crate::error::io(&pack, e))?;
        let idx = self.packs_dir.join(format!("{}.idx", writer.name));
        crate::paths::write_atomic(&idx, &encode_index(&writer.rows))
    }

    /// 取对象；库里没有时为 None。读到的内容会核对哈希。
    pub(super) fn get_opt(&mut self, hash: &Hash) -> Result<Option<Vec<u8>>> {
        let data = if let Some((name, offset, len)) = self.index.get(hash).cloned() {
            let path = self.packs_dir.join(format!("{name}.pack"));
            if !self.open.contains_key(&name) {
                let file = fs::File::open(&path).map_err(|e| crate::error::io(&path, e))?;
                self.open.insert(name.clone(), file);
            }
            let file = self.open.get_mut(&name).expect("刚打开");
            let mut data = vec![0u8; len as usize];
            file.seek(SeekFrom::Start(offset))
                .and_then(|_| file.read_exact(&mut data))
                .map_err(|e| crate::error::io(&path, e))?;
            data
        } else {
            let path = self.loose_path(hash);
            match fs::read(&path) {
                Ok(data) => data,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(crate::error::io(&path, e)),
            }
        };
        if sha1(&data) != *hash {
            return Err(Error::Plain(format!("快照数据损坏: {}", hex(hash))));
        }
        Ok(Some(data))
    }

    pub(super) fn get(&mut self, hash: &Hash) -> Result<Vec<u8>> {
        self.get_opt(hash)?
            .ok_or_else(|| Error::Plain(format!("快照缺少数据块: {}", hex(hash))))
    }

    pub(super) fn get_hex(&mut self, text: &str) -> Result<Vec<u8>> {
        let hash = unhex(text).ok_or_else(|| Error::Plain("快照里的块哈希无效".into()))?;
        self.get(&hash)
    }

    /// 这个文件记录引用的对象都还在（沿用上一份快照的记录前检查）。
    pub(super) fn has_entry(&self, entry: &FileEntry) -> bool {
        match &entry.region {
            Some(table) => unhex(table).is_some_and(|h| self.has(&h)),
            None => entry
                .chunks
                .iter()
                .all(|c| unhex(c).is_some_and(|h| self.has(&h))),
        }
    }
}

pub(super) fn encode_index(rows: &[PackRow]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + rows.len() * IDX_ROW);
    out.extend_from_slice(IDX_MAGIC);
    out.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    for (hash, offset, len) in rows {
        out.extend_from_slice(hash);
        out.extend_from_slice(&offset.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
    }
    out
}

pub(super) fn decode_index(data: &[u8]) -> Option<Vec<PackRow>> {
    if data.len() < 8 || &data[..4] != IDX_MAGIC {
        return None;
    }
    let count = u32::from_le_bytes(data[4..8].try_into().ok()?) as usize;
    if data.len() != 8 + count * IDX_ROW {
        return None;
    }
    Some(
        data[8..]
            .as_chunks::<IDX_ROW>()
            .0
            .iter()
            .map(|row| {
                let hash: Hash = row[..20].try_into().expect("20 字节");
                let offset = u64::from_le_bytes(row[20..28].try_into().expect("8 字节"));
                let len = u32::from_le_bytes(row[28..32].try_into().expect("4 字节"));
                (hash, offset, len)
            })
            .collect(),
    )
}

/// 每个包的名字和它里面的对象。坏掉的索引跳过。
pub(super) fn read_indexes(dir: &Path) -> Vec<(String, Vec<PackRow>)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("idx") {
            continue;
        }
        let Some(name) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if let Some(rows) = fs::read(&path).ok().and_then(|data| decode_index(&data)) {
            out.push((name, rows));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// 区块表的一行：序号、保存时间、数据的哈希。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Row {
    pub(super) index: u16,
    pub(super) timestamp: u32,
    pub(super) hash: Hash,
}

pub(super) fn encode_table(rows: &[Row]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + rows.len() * TABLE_ROW);
    out.extend_from_slice(TABLE_MAGIC);
    for row in rows {
        out.extend_from_slice(&row.index.to_le_bytes());
        out.extend_from_slice(&row.timestamp.to_le_bytes());
        out.extend_from_slice(&row.hash);
    }
    out
}

pub(super) fn decode_table(data: &[u8]) -> Result<Vec<Row>> {
    if data.len() < 4 || &data[..4] != TABLE_MAGIC || !(data.len() - 4).is_multiple_of(TABLE_ROW) {
        return Err(Error::Plain("快照里的区块表损坏".into()));
    }
    Ok(data[4..]
        .as_chunks::<TABLE_ROW>()
        .0
        .iter()
        .map(|row| Row {
            index: u16::from_le_bytes([row[0], row[1]]),
            timestamp: u32::from_le_bytes([row[2], row[3], row[4], row[5]]),
            hash: row[6..26].try_into().expect("20 字节"),
        })
        .collect())
}

/// 快照里一个区块的数据：在对象库里，或者（旧快照整文件存的）已经拆出来了。
pub(super) enum Saved {
    Object(Hash),
    Inline(Vec<u8>),
}

pub(super) struct SavedSlot {
    pub(super) timestamp: u32,
    pub(super) data: Saved,
}

impl SavedSlot {
    pub(super) fn same_as(&self, payload: &[u8]) -> bool {
        match &self.data {
            Saved::Object(hash) => sha1(payload) == *hash,
            Saved::Inline(bytes) => bytes == payload,
        }
    }

    pub(super) fn bytes(&self, store: &mut Store) -> Result<Vec<u8>> {
        match &self.data {
            Saved::Object(hash) => store.get(hash),
            Saved::Inline(bytes) => Ok(bytes.clone()),
        }
    }
}

/// 快照里一个区域文件的全部区块。旧快照把它当普通文件存，这里拼回来再拆。
pub(super) fn saved_slots(
    store: &mut Store,
    entry: &FileEntry,
) -> Result<BTreeMap<u16, SavedSlot>> {
    let mut out = BTreeMap::new();
    if let Some(table) = &entry.region {
        for row in decode_table(&store.get_hex(table)?)? {
            out.insert(
                row.index,
                SavedSlot {
                    timestamp: row.timestamp,
                    data: Saved::Object(row.hash),
                },
            );
        }
        return Ok(out);
    }
    let bytes = assemble(store, entry)?;
    let slots = region::parse(&bytes)
        .ok_or_else(|| Error::Plain(format!("快照里的 {} 不是完整的区域文件", entry.path)))?;
    for slot in slots {
        out.insert(
            slot.index,
            SavedSlot {
                timestamp: slot.timestamp,
                data: Saved::Inline(slot.payload),
            },
        );
    }
    Ok(out)
}

/// 普通文件：按顺序拼块。
pub(super) fn assemble(store: &mut Store, entry: &FileEntry) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(entry.size as usize);
    for hash in &entry.chunks {
        bytes.extend_from_slice(&store.get_hex(hash)?);
    }
    if bytes.len() as u64 != entry.size {
        return Err(Error::Plain(format!("快照文件大小不符: {}", entry.path)));
    }
    Ok(bytes)
}

/// 普通文件按块直接写到磁盘，大文件也不用整个放进内存。
pub(super) fn write_chunks(store: &mut Store, entry: &FileEntry, dest: &Path) -> Result<()> {
    let file = fs::File::create(dest).map_err(|e| crate::error::io(dest, e))?;
    let mut out = BufWriter::new(file);
    let mut written = 0u64;
    for hash in &entry.chunks {
        let data = store.get_hex(hash)?;
        out.write_all(&data)
            .map_err(|e| crate::error::io(dest, e))?;
        written += data.len() as u64;
    }
    out.flush().map_err(|e| crate::error::io(dest, e))?;
    if written != entry.size {
        return Err(Error::Plain(format!("快照文件大小不符: {}", entry.path)));
    }
    Ok(())
}

/// 边读边分块存一个大文件，返回实际读到的字节数和块列表。
pub(super) fn store_stream(store: &mut Store, path: &Path) -> Result<(u64, Vec<String>)> {
    let mut file = fs::File::open(path).map_err(|e| crate::error::io(path, e))?;
    let mut cutter = Cutter::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut current = Vec::with_capacity(MAX_CHUNK);
    let mut chunks = Vec::new();
    let mut size = 0u64;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(crate::error::io(path, e)),
        };
        size += n as u64;
        let mut start = 0;
        for (i, &byte) in buf[..n].iter().enumerate() {
            if cutter.push(byte) {
                current.extend_from_slice(&buf[start..=i]);
                chunks.push(hex(&store.put(&current)?));
                current.clear();
                start = i + 1;
            }
        }
        current.extend_from_slice(&buf[start..n]);
    }
    if !current.is_empty() {
        chunks.push(hex(&store.put(&current)?));
    }
    Ok((size, chunks))
}

/// 还原一个文件的完整内容。区域文件按区块重新排布，和原文件逐字节不同但内容一样。
pub(super) fn file_bytes(store: &mut Store, entry: &FileEntry) -> Result<Vec<u8>> {
    if entry.region.is_none() {
        return assemble(store, entry);
    }
    let mut slots = Vec::new();
    for (index, saved) in saved_slots(store, entry)? {
        slots.push(region::Slot {
            index,
            timestamp: saved.timestamp,
            payload: saved.bytes(store)?,
        });
    }
    region::build(&slots)
}

/// 路径是不是某个维度下 `region/`、`entities/`、`poi/` 里的区域文件。
pub(super) fn is_region_path(relative: &str) -> bool {
    let mut parts = relative.rsplit('/');
    let (Some(name), Some(kind)) = (parts.next(), parts.next()) else {
        return false;
    };
    REGION_KINDS.contains(&kind) && region::parse_name(name).is_some()
}
