use super::*;

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nailong-snap-{tag}-{}-{}",
        std::process::id(),
        now_millis()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write_world(game: &Path, name: &str, payload: &[u8]) {
    let dir = saves::saves_dir(game).join(name).join("region");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        saves::saves_dir(game).join(name).join("level.dat"),
        b"level",
    )
    .unwrap();
    fs::write(dir.join("r.0.0.mca"), payload).unwrap();
}

/// 区块内容：压缩方式 2（zlib）后跟可辨认的字节。
fn chunk(tag: u8, len: usize) -> Vec<u8> {
    let mut out = vec![2u8];
    out.extend(std::iter::repeat_n(tag, len));
    out
}

fn write_region(game: &Path, world: &str, kind: &str, name: &str, slots: &[region::Slot]) {
    let dir = saves::saves_dir(game).join(world).join(kind);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        saves::saves_dir(game).join(world).join("level.dat"),
        b"level",
    )
    .unwrap();
    fs::write(dir.join(name), region::build(slots).unwrap()).unwrap();
    // 同一毫秒里写两次，修改时间可能不变；让快照不能偷懒沿用上一份。
    bump_mtime(&dir.join(name));
}

fn bump_mtime(path: &Path) {
    let file = fs::OpenOptions::new().write(true).open(path).unwrap();
    let t = SystemTime::now() + std::time::Duration::from_secs(next_seq() + 1);
    file.set_modified(t).unwrap();
}

fn read_region(game: &Path, world: &str, kind: &str, name: &str) -> BTreeMap<u16, Vec<u8>> {
    let data = fs::read(saves::saves_dir(game).join(world).join(kind).join(name)).unwrap();
    region::parse(&data)
        .unwrap()
        .into_iter()
        .map(|s| (s.index, s.payload))
        .collect()
}

fn slot(index: u16, timestamp: u32, payload: Vec<u8>) -> region::Slot {
    region::Slot {
        index,
        timestamp,
        payload,
    }
}

#[test]
fn summary_counts_snapshots_from_file_names() {
    let game_dir = temp_dir("summary");
    let dir = snapshots_dir(&game_dir, "World");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("1700000000000-1.json"), b"{}").unwrap();
    fs::write(dir.join("1700000600999-2.json"), b"{}").unwrap();
    fs::write(dir.join("notes.txt"), b"x").unwrap();
    assert_eq!(
        summary(&game_dir, "World").unwrap(),
        (2, Some(1_700_000_600))
    );
    assert_eq!(summary(&game_dir, "Missing").unwrap(), (0, None));
    assert!(summary(&game_dir, "../escape").is_err());
    let _ = fs::remove_dir_all(&game_dir);
}

#[test]
fn chunks_are_content_defined_and_shared() {
    let mut first = vec![7u8; 900_000];
    let chunks_a = split_chunks(&first);
    assert!(chunks_a.len() > 1);
    let set_a: BTreeSet<Vec<u8>> = chunks_a.iter().map(|c| c.to_vec()).collect();
    // 中间改一小段，大部分块应该保持不变（内容定义分块）。
    first[400_000..400_100].fill(9);
    let chunks_b = split_chunks(&first);
    let shared = chunks_b
        .iter()
        .filter(|c| set_a.iter().any(|x| x.as_slice() == **c))
        .count();
    assert!(
        shared + 2 >= chunks_b.len(),
        "共享块太少: {shared}/{}",
        chunks_b.len()
    );
}

#[test]
fn snapshots_dedupe_and_restore() {
    let game = temp_dir("roundtrip");
    // 不是合法的区域文件：按普通文件分块存。
    let mut payload = vec![1u8; 700_000];
    write_world(&game, "World", &payload);
    fs::create_dir_all(saves::saves_dir(&game).join("World/datapacks")).unwrap();
    let first = backup(&game, "World").unwrap();
    assert_eq!(first.dirs, ["datapacks"]);
    let (objects_after_first, _) = repo_stats(&game);
    payload[300_000..300_050].fill(2);
    write_world(&game, "World", &payload);
    bump_mtime(&saves::saves_dir(&game).join("World/region/r.0.0.mca"));
    let second = backup(&game, "World").unwrap();
    let (objects_after_second, _) = repo_stats(&game);
    assert!(second.id != first.id);
    assert!(
        objects_after_second < objects_after_first * 2,
        "没有去重: {objects_after_first} -> {objects_after_second}"
    );
    assert_eq!(list(&game, "World").unwrap().len(), 2);

    fs::remove_dir_all(saves::saves_dir(&game).join("World")).unwrap();
    let target = restore(&game, "World", &second.id).unwrap();
    assert!(target.join("level.dat").is_file());
    assert!(target.join("datapacks").is_dir());
    let restored = fs::read(target.join("region/r.0.0.mca")).unwrap();
    assert_eq!(restored.len(), payload.len());
    assert_eq!(restored[300_000], 2);
    assert_eq!(restored[500_000], 1);
    let _ = fs::remove_dir_all(&game);
}

/// 改写前的分块实现，用来确认新的 Cutter 切出一样的块（旧快照能继续去重）。
fn old_split(data: &[u8]) -> Vec<&[u8]> {
    let gear = gear_table();
    let mut out = Vec::new();
    let (mut start, mut hash) = (0usize, 0u64);
    for index in 0..data.len() {
        hash = hash.rotate_left(1).wrapping_add(gear[data[index] as usize]);
        if index >= WINDOW {
            hash ^= gear[data[index - WINDOW] as usize].rotate_left(WINDOW as u32);
        }
        let len = index - start + 1;
        if len >= MAX_CHUNK || (len >= MIN_CHUNK && (hash & MASK) == 0) {
            out.push(&data[start..=index]);
            start = index + 1;
            hash = 0;
        }
    }
    if start < data.len() {
        out.push(&data[start..]);
    }
    out
}

fn noise(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect()
}

#[test]
fn cutter_matches_the_old_split() {
    for (len, seed) in [(0, 1), (100, 2), (3_000_000, 3), (9_000_000, 4)] {
        let data = noise(len, seed);
        assert_eq!(split_chunks(&data), old_split(&data), "len {len}");
    }
    let flat = vec![5u8; 9_000_000];
    assert_eq!(split_chunks(&flat), old_split(&flat));
}

#[test]
fn big_files_are_streamed_not_skipped() {
    let game = temp_dir("big-file");
    write_world(&game, "World", b"not a region");
    let big = noise(STREAM_ABOVE as usize * 12 + 12_345, 9);
    let big_path = saves::saves_dir(&game).join("World/data/big.dat");
    fs::create_dir_all(big_path.parent().unwrap()).unwrap();
    fs::write(&big_path, &big).unwrap();

    let snap = backup(&game, "World").unwrap();
    let entry = snap
        .files
        .iter()
        .find(|f| f.path == "data/big.dat")
        .unwrap();
    assert_eq!(entry.size, big.len() as u64);
    let whole: Vec<String> = split_chunks(&big).iter().map(|c| hex(&sha1(c))).collect();
    assert_eq!(entry.chunks, whole, "边读边切要和整块切一样");

    fs::remove_dir_all(saves::saves_dir(&game).join("World")).unwrap();
    let target = restore(&game, "World", &snap.id).unwrap();
    assert_eq!(fs::read(target.join("data/big.dat")).unwrap(), big);
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn region_files_are_stored_per_chunk() {
    let game = temp_dir("per-chunk");
    let mut slots: Vec<region::Slot> = (0..40)
        .map(|i| slot(i, 100, chunk(i as u8, 3000)))
        .collect();
    write_region(&game, "World", "region", "r.0.0.mca", &slots);
    backup(&game, "World").unwrap();
    let (objects_first, _) = repo_stats(&game);
    // 改一个区块：只多出这个区块和一张新表。
    slots[7] = slot(7, 200, chunk(200, 3000));
    write_region(&game, "World", "region", "r.0.0.mca", &slots);
    let second = backup(&game, "World").unwrap();
    let (objects_second, _) = repo_stats(&game);
    assert_eq!(objects_second, objects_first + 2);
    assert!(second.files.iter().any(|f| f.region.is_some()));

    fs::remove_dir_all(saves::saves_dir(&game).join("World")).unwrap();
    restore(&game, "World", &second.id).unwrap();
    let back = read_region(&game, "World", "region", "r.0.0.mca");
    assert_eq!(back.len(), 40);
    assert_eq!(back[&7], chunk(200, 3000));
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn unchanged_files_are_reused_without_reading() {
    let game = temp_dir("reuse");
    let slots: Vec<region::Slot> = (0..4).map(|i| slot(i, 1, chunk(i as u8, 100))).collect();
    write_region(&game, "World", "region", "r.0.0.mca", &slots);
    let first = backup(&game, "World").unwrap();
    let second = backup(&game, "World").unwrap();
    let region_of = |s: &Snapshot| {
        s.files
            .iter()
            .find(|f| f.path == "region/r.0.0.mca")
            .unwrap()
            .region
            .clone()
    };
    assert_eq!(region_of(&first), region_of(&second));
    assert!(first.files.iter().all(|f| f.modified.is_some()));
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn restore_chunks_replaces_only_the_area() {
    let game = temp_dir("area");
    // 区块 (0..4, 0) 在主世界，实体文件里也有同样的区块。
    let base: Vec<region::Slot> = (0..4).map(|i| slot(i, 10, chunk(i as u8, 500))).collect();
    write_region(&game, "World", "region", "r.0.0.mca", &base);
    write_region(&game, "World", "entities", "r.0.0.mca", &base);
    let snap = backup(&game, "World").unwrap();

    // 玩家炸掉了 1、2 号区块，又新走到 9 号区块。
    let mut later = base.clone();
    later[1] = slot(1, 20, chunk(101, 500));
    later[2] = slot(2, 20, chunk(102, 500));
    later.push(slot(9, 20, chunk(109, 500)));
    write_region(&game, "World", "region", "r.0.0.mca", &later);
    write_region(&game, "World", "entities", "r.0.0.mca", &later);

    let map = chunk_map(&game, "World", &snap.id, "").unwrap();
    assert_eq!(map.chunks[&(0, 0)], ChunkState::Same);
    assert_eq!(map.chunks[&(1, 0)], ChunkState::Changed);
    assert_eq!(map.chunks[&(9, 0)], ChunkState::Added);
    assert_eq!(map.changed, 3);

    // 只回档 (1,0)：(2,0) 和 (9,0) 保持现在的样子。
    let done = restore_chunks(&game, "World", &snap.id, &Area::new("", (1, 0), (1, 0))).unwrap();
    assert_eq!(done.chunks, 1);
    assert!(done.before.is_some());
    for kind in ["region", "entities"] {
        let now = read_region(&game, "World", kind, "r.0.0.mca");
        assert_eq!(now[&1], chunk(1, 500));
        assert_eq!(now[&2], chunk(102, 500));
        assert_eq!(now[&9], chunk(109, 500));
    }

    // 再回档 (2..9, 0)：2 号换回去，9 号快照里没有，删掉。
    let done = restore_chunks(&game, "World", &snap.id, &Area::new("", (9, 0), (2, 0))).unwrap();
    assert_eq!(done.chunks, 2);
    let now = read_region(&game, "World", "region", "r.0.0.mca");
    assert_eq!(now.len(), 4);
    assert_eq!(now[&2], chunk(2, 500));

    // 什么都没变时不动文件，也不多做快照。
    let before = list(&game, "World").unwrap().len();
    let done = restore_chunks(&game, "World", &snap.id, &Area::new("", (0, 0), (3, 0))).unwrap();
    assert_eq!(done.chunks, 0);
    assert_eq!(list(&game, "World").unwrap().len(), before);

    // 回档前的那份快照能把炸掉的样子找回来。
    let undo = list(&game, "World")
        .unwrap()
        .into_iter()
        .rfind(|s| s.note.as_deref() == Some("回档区块前"))
        .unwrap();
    restore_chunks(&game, "World", &undo.id, &Area::new("", (0, 0), (31, 31))).unwrap();
    let now = read_region(&game, "World", "region", "r.0.0.mca");
    assert_eq!(now[&1], chunk(101, 500));
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn restore_chunks_from_old_whole_file_snapshot() {
    let game = temp_dir("legacy");
    let base: Vec<region::Slot> = (0..3).map(|i| slot(i, 10, chunk(i as u8, 500))).collect();
    write_region(&game, "World", "region", "r.0.0.mca", &base);
    // 旧版本的快照：区域文件当普通文件分块存，对象散放在 objects/ 下。
    let data = region::build(&base).unwrap();
    let mut chunks = Vec::new();
    for piece in split_chunks(&data) {
        let hash = sha1(piece);
        let text = hex(&hash);
        let path = objects_dir(&game).join(&text[..2]).join(&text[2..]);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, piece).unwrap();
        chunks.push(text);
    }
    let old = Snapshot {
        world: "World".into(),
        id: "1-0".into(),
        created_at: 1,
        bytes: data.len() as u64,
        files: vec![FileEntry {
            path: "region/r.0.0.mca".into(),
            size: data.len() as u64,
            chunks,
            region: None,
            modified: None,
        }],
        note: None,
        dirs: Vec::new(),
    };
    let dir = snapshots_dir(&game, "World");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("1-0.json"), serde_json::to_vec(&old).unwrap()).unwrap();

    let mut later = base.clone();
    later[0] = slot(0, 20, chunk(50, 500));
    write_region(&game, "World", "region", "r.0.0.mca", &later);
    let done = restore_chunks(&game, "World", "1-0", &Area::new("", (0, 0), (0, 0))).unwrap();
    assert_eq!(done.chunks, 1);
    assert_eq!(
        read_region(&game, "World", "region", "r.0.0.mca")[&0],
        chunk(0, 500)
    );
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn snapshots_in_the_same_millisecond_sort_by_number() {
    assert!(id_order("1795583368258-11") > id_order("1795583368258-8"));
    assert!(id_order("1795583368259-0") > id_order("1795583368258-99"));
    assert_eq!(id_order("1-0"), (1, 0));
    assert_eq!(id_order("old"), (0, 0));
}

#[test]
fn prune_keeps_latest_and_collects_garbage() {
    let game = temp_dir("prune");
    let mut slots: Vec<region::Slot> = (0..8).map(|i| slot(i, 1, chunk(i as u8, 2000))).collect();
    let mut ids = Vec::new();
    for round in 0..4u8 {
        slots[0] = slot(0, round as u32 + 2, chunk(100 + round, 2000));
        write_region(&game, "World", "region", "r.0.0.mca", &slots);
        ids.push(backup(&game, "World").unwrap().id);
    }
    assert_eq!(list(&game, "World").unwrap().len(), 4);
    let (removed, deleted) = prune(&game, 2).unwrap();
    assert_eq!(removed, 2);
    // 第二份快照的包里全是没用的对象，整个删掉；第一份的包大部分还有用，留着。
    assert!(deleted >= 2, "{deleted}");
    let remaining = list(&game, "World").unwrap();
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].id, ids[3]);
    // 留下的两份都还能完整恢复。
    for snapshot in &remaining {
        fs::remove_dir_all(saves::saves_dir(&game).join("World")).ok();
        restore(&game, "World", &snapshot.id).unwrap();
    }
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn prune_keeps_snapshots_of_deleted_worlds() {
    let game = temp_dir("deleted-world");
    let slots: Vec<region::Slot> = (0..3).map(|i| slot(i, 1, chunk(i as u8, 2000))).collect();
    write_region(&game, "Gone", "region", "r.0.0.mca", &slots);
    let snap = backup(&game, "Gone").unwrap();
    // 世界删了，接着清理（自动备份结束时也会清理）。
    fs::remove_dir_all(saves::saves_dir(&game).join("Gone")).unwrap();
    let (_, deleted) = prune(&game, 5).unwrap();
    assert_eq!(deleted, 0);
    let target = restore(&game, "Gone", &snap.id).unwrap();
    assert_eq!(read_region(&game, "Gone", "region", "r.0.0.mca").len(), 3);
    assert!(target.ends_with("Gone"));
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn dimensions_are_found_and_named() {
    let snapshot = Snapshot {
        world: "W".into(),
        id: "1-0".into(),
        created_at: 0,
        bytes: 0,
        note: None,
        dirs: Vec::new(),
        files: [
            "region/r.0.0.mca",
            "DIM-1/region/r.0.0.mca",
            "DIM1/entities/r.0.0.mca",
            "dimensions/mod/sky/region/r.1.1.mca",
            "level.dat",
        ]
        .iter()
        .map(|p| FileEntry {
            path: p.to_string(),
            size: 0,
            chunks: vec![],
            region: None,
            modified: None,
        })
        .collect(),
    };
    let dims = dimensions(&snapshot);
    let labels: Vec<&str> = dims.iter().map(|d| d.label.as_str()).collect();
    assert_eq!(labels, ["主世界", "下界", "mod:sky"]);
    assert_eq!(dims[2].dir, "dimensions/mod/sky");
}

#[test]
fn restore_chunk_map_and_prune_can_run_concurrently() {
    let game = temp_dir("concurrent");
    let mut slots: Vec<region::Slot> = (0..6).map(|i| slot(i, 1, chunk(i as u8, 1500))).collect();
    write_region(&game, "World", "region", "r.0.0.mca", &slots);
    let kept = backup(&game, "World").unwrap();
    for round in 0..4u8 {
        slots[0] = slot(0, round as u32 + 2, chunk(100 + round, 1500));
        write_region(&game, "World", "region", "r.0.0.mca", &slots);
        backup(&game, "World").unwrap();
    }
    let latest = list(&game, "World").unwrap().remove(0);
    // 并发做清理、读区块图和整份恢复：共享仓库锁不会读到正在被 repack 删除的包。
    std::thread::scope(|scope| {
        let g1 = game.clone();
        let h1 = scope.spawn(move || {
            for _ in 0..5 {
                prune(&g1, 2).unwrap();
            }
        });
        let g2 = game.clone();
        let id = latest.id.clone();
        let h2 = scope.spawn(move || {
            for _ in 0..5 {
                let map = chunk_map(&g2, "World", &id, "").unwrap();
                assert!(!map.chunks.is_empty());
            }
        });
        h1.join().unwrap();
        h2.join().unwrap();
    });
    assert!(kept.id != latest.id);
    // 报错不再带误导性的“安装失败:”前缀。
    let err = backup(&game, "../bad").unwrap_err().to_string();
    assert!(!err.contains("安装失败"), "{err}");
    let _ = fs::remove_dir_all(&game);
}

/// 另一个进程拿着仓库锁时，快照等它放开。
#[test]
fn waits_for_another_process_holding_the_repository() {
    let game = temp_dir("lockfile");
    write_world(&game, "World", b"data");
    backup(&game, "World").unwrap();
    let other = fs::OpenOptions::new()
        .write(true)
        .open(repo_dir(&game).join("lock"))
        .unwrap();
    other.lock().unwrap();
    let dir = game.clone();
    let waiting = std::thread::spawn(move || backup(&dir, "World").map(|_| ()));
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert!(!waiting.is_finished());
    other.unlock().unwrap();
    waiting.join().unwrap().unwrap();
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn a_failed_restore_leaves_no_half_world() {
    let game = temp_dir("halfworld");
    write_world(&game, "World", b"data");
    let snapshot = backup(&game, "World").unwrap();
    fs::remove_dir_all(saves::saves_dir(&game).join("World")).unwrap();
    // 把对象包删掉，恢复到一半必然失败。
    for entry in fs::read_dir(packs_dir(&game)).unwrap().flatten() {
        if entry.path().extension().is_some_and(|e| e == "pack") {
            fs::remove_file(entry.path()).unwrap();
        }
    }
    assert!(restore(&game, "World", &snapshot.id).is_err());
    assert_eq!(fs::read_dir(saves::saves_dir(&game)).unwrap().count(), 0);
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn a_world_that_fails_is_reported_and_nothing_is_pruned() {
    let game = temp_dir("batch");
    write_world(&game, "Good", b"one");
    backup(&game, "Good").unwrap();
    backup(&game, "Good").unwrap();
    write_world(&game, "Bad", b"two");
    // 清单目录的位置放一个文件，这个世界的快照就写不进去。
    fs::write(snapshots_root(&game).join("Bad"), b"").unwrap();
    let batch = backup_all(&game, 1);
    assert_eq!(batch.done, 1);
    assert_eq!(batch.failed.len(), 1, "{:?}", batch.failed);
    assert!(batch.failed[0].contains("Bad"));
    assert_eq!(list(&game, "Good").unwrap().len(), 3);
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn a_locked_repository_does_not_block_another_directory() {
    let game_a = temp_dir("lock-a");
    let game_b = temp_dir("lock-b");
    write_world(&game_a, "WorldA", b"a");
    write_world(&game_b, "WorldB", b"b");
    backup(&game_a, "WorldA").unwrap();
    let other = fs::OpenOptions::new()
        .write(true)
        .open(repo_dir(&game_a).join("lock"))
        .unwrap();
    other.lock().unwrap();
    let dir_a = game_a.clone();
    let waiting = std::thread::spawn(move || backup(&dir_a, "WorldA").map(|_| ()));
    std::thread::sleep(std::time::Duration::from_millis(150));
    // 另一个仓库不被锁住的 game_a 连累。
    backup(&game_b, "WorldB").unwrap();
    assert!(!waiting.is_finished());
    other.unlock().unwrap();
    waiting.join().unwrap().unwrap();
    let _ = fs::remove_dir_all(&game_a);
    let _ = fs::remove_dir_all(&game_b);
}

#[test]
fn restoring_twice_in_the_same_second_picks_distinct_names() {
    let game = temp_dir("restore-twice");
    write_world(&game, "World", b"data");
    let snapshot = backup(&game, "World").unwrap();
    let first = restore(&game, "World", &snapshot.id).unwrap();
    let second = restore(&game, "World", &snapshot.id).unwrap();
    assert_ne!(first, second);
    assert!(first.join("level.dat").is_file());
    assert!(second.join("level.dat").is_file());
    let _ = fs::remove_dir_all(&game);
}

#[test]
fn empty_snapshot_restores_cleanly_and_prune_clears_stale_parts() {
    let game = temp_dir("empty-and-stale");
    let empty = Snapshot {
        world: "Empty".into(),
        id: "1-0".into(),
        created_at: 1,
        bytes: 0,
        files: Vec::new(),
        note: None,
        dirs: Vec::new(),
    };
    let dir = snapshots_dir(&game, "Empty");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("1-0.json"), serde_json::to_vec(&empty).unwrap()).unwrap();
    let target = restore(&game, "Empty", "1-0").unwrap();
    assert!(target.is_dir());

    let stale = saves::saves_dir(&game).join(format!("{}12345-0", saves::PART_PREFIX));
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("level.dat"), b"partial").unwrap();
    prune(&game, 5).unwrap();
    assert!(!stale.exists());
    let _ = fs::remove_dir_all(&game);
}
