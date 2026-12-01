//! 服务端世界的快照和回档。

use super::{Data, Server};
use crate::error::{Error, Result};
use crate::snapshots::{self, Area, Site, Snapshot};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// 停着服才能做的操作。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Operation {
    /// 回档一片区块。
    Chunks {
        id: String,
        dim: String,
        min: (i32, i32),
        max: (i32, i32),
    },
    /// 整个世界换回快照。
    Whole { id: String },
    /// 只换回一个玩家的数据（背包、位置、经验）。
    Player { id: String, uuid: String },
}

pub fn site(data: &Data, server: &Server) -> Site {
    let world = server.level_name();
    Site {
        base: data.state(&server.id),
        dir: server.dir.join(&world),
        world,
    }
}

pub fn list(data: &Data, server: &Server) -> Result<Vec<Snapshot>> {
    let site = site(data, server);
    snapshots::list(&site.base, &site.world)
}

/// 世界没在用，或者调用的人已经让服务器停了自动保存并写完盘。
pub fn backup(data: &Data, server: &Server, note: Option<&str>) -> Result<Snapshot> {
    let snapshot = snapshots::backup_site(&site(data, server), note)?;
    // 清理要重新打包，攒几份再清一次。
    let base = data.state(&server.id);
    let keep = server.settings.snapshot_keep.max(1);
    if snapshots::summary(&base, &snapshot.world)?.0 > keep + 6 {
        snapshots::prune(&base, keep)?;
    }
    Ok(snapshot)
}

/// 做一项回档，返回给人看的一句话。世界在用就拒绝；动手前自动留一份。
pub fn perform(data: &Data, server: &Server, op: &Operation) -> Result<String> {
    let site = site(data, server);
    if snapshots::world_in_use(&site.dir) {
        return Err(Error::Plain("服务器正在用这个世界，停服后再回档".into()));
    }
    match op {
        Operation::Chunks { id, dim, min, max } => {
            let done = snapshots::restore_chunks_site(&site, id, &Area::new(dim, *min, *max))?;
            Ok(if done.chunks == 0 {
                "选中的区块和快照一样，没有改动".into()
            } else {
                format!("已回档 {} 个区块", done.chunks)
            })
        }
        Operation::Whole { id } => {
            snapshots::backup_site(&site, Some("整份恢复前"))?;
            restore_whole(&site, id)?;
            Ok("世界已恢复".into())
        }
        Operation::Player { id, uuid } => {
            let uuid = super::players::dashed(uuid);
            if uuid.len() != 36 || !uuid.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
                return Err(Error::Plain("玩家 UUID 无效".into()));
            }
            let path = format!("playerdata/{uuid}.dat");
            let bytes = snapshots::read_file(&site, id, &path)?
                .ok_or_else(|| Error::Plain("那份快照里没有这个玩家".into()))?;
            snapshots::backup_site(&site, Some("回档玩家前"))?;
            crate::paths::write_atomic(&site.dir.join(&path), &bytes)?;
            // 留着的 `_old` 会在读主文件失败时被用上，换成同一份才不会回到新数据。
            let old = site.dir.join(format!("playerdata/{uuid}.dat_old"));
            if old.is_file() {
                crate::paths::write_atomic(&old, &bytes)?;
            }
            Ok("玩家数据已回档".into())
        }
    }
}

/// 先在旁边写好新的，再换上；旧的移到回收站，移不动就留在旁边。
fn restore_whole(site: &Site, id: &str) -> Result<()> {
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    let name = &site.world;
    let parent = site.dir.parent().unwrap_or(Path::new("."));
    let fresh = parent.join(format!("{name}.cairn-new-{stamp}"));
    let old = parent.join(format!("{name}.cairn-old-{stamp}"));
    if let Err(e) = snapshots::restore_to(site, id, &fresh) {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(e);
    }
    if site.dir.exists() {
        std::fs::rename(&site.dir, &old).map_err(|e| crate::error::io(&site.dir, e))?;
    }
    if let Err(e) = std::fs::rename(&fresh, &site.dir) {
        let _ = std::fs::rename(&old, &site.dir);
        return Err(crate::error::io(&site.dir, e));
    }
    if old.exists() {
        // 测试不往真的回收站里放东西。
        if cfg!(test) {
            let _ = std::fs::remove_dir_all(&old);
        } else {
            let _ = crate::paths::to_trash(&old);
        }
    }
    Ok(())
}

/// 把一个世界（文件夹或压缩包）放进服务端文件夹，返回新文件夹的名字。不动现在的世界。
pub fn import(server: &Server, source: &Path) -> Result<String> {
    let tmp = server
        .dir
        .join(format!(".cairn-import-{}", uuid::Uuid::new_v4().simple()));
    let result = crate::saves::import_world(&tmp, source).and_then(|name| {
        let base = crate::paths::sanitize(&name);
        let base = match base.trim() {
            "" => "world".to_string(),
            text => text.to_string(),
        };
        let mut free = base.clone();
        let mut n = 2;
        while server.dir.join(&free).exists() {
            free = format!("{base}-{n}");
            n += 1;
        }
        let from = crate::saves::saves_dir(&tmp).join(&name);
        let to = server.dir.join(&free);
        std::fs::rename(&from, &to).map_err(|e| crate::error::io(&to, e))?;
        Ok(free)
    });
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

/// 是不是数据包：有 `pack.mcmeta` 和 `data/`。
pub fn is_datapack(path: &Path) -> bool {
    if path.is_dir() {
        return path.join("pack.mcmeta").is_file() && path.join("data").is_dir();
    }
    let Some(zip) = std::fs::File::open(path)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok())
    else {
        return false;
    };
    let mut meta = false;
    let mut data = false;
    for name in zip.file_names().flatten() {
        meta |= name == "pack.mcmeta";
        data |= name.starts_with("data/");
    }
    meta && data
}

/// 把数据包放进现在的世界。同名的不覆盖。
pub fn add_datapack(server: &Server, source: &Path) -> Result<String> {
    let name = source
        .file_name()
        .ok_or_else(|| Error::Plain("文件名无效".into()))?;
    let dir = server.world_dir().join("datapacks");
    std::fs::create_dir_all(&dir).map_err(|e| crate::error::io(&dir, e))?;
    let dest = dir.join(name);
    if dest.exists() {
        return Err(Error::Plain(format!(
            "已经有「{}」",
            name.to_string_lossy()
        )));
    }
    if source.is_dir() {
        copy_dir(source, &dest)?;
    } else {
        std::fs::copy(source, &dest).map_err(|e| crate::error::io(source, e))?;
    }
    Ok(name.to_string_lossy().to_string())
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).map_err(|e| crate::error::io(to, e))?;
    for entry in std::fs::read_dir(from).map_err(|e| crate::error::io(from, e))? {
        let entry = entry.map_err(|e| crate::error::io(from, e))?;
        let kind = entry.file_type().map_err(|e| crate::error::io(from, e))?;
        let dest = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &dest)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &dest).map_err(|e| crate::error::io(entry.path(), e))?;
        }
    }
    Ok(())
}

/// 服务端文件夹里的世界。
pub fn worlds(server: &Server) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(&server.dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().join("level.dat").is_file())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{Settings, test_dir};

    fn setup() -> (std::path::PathBuf, Data, Server) {
        let base = test_dir("world");
        let dir = base.join("srv");
        std::fs::create_dir_all(dir.join("world/playerdata")).unwrap();
        std::fs::write(dir.join("world/level.dat"), "one").unwrap();
        let server = Server {
            id: "s".into(),
            name: "s".into(),
            dir,
            settings: Settings::default(),
            hidden: false,
        };
        (base.clone(), Data::new(base.join("data")), server)
    }

    #[test]
    fn one_player_can_be_rolled_back_alone() {
        let (base, data, server) = setup();
        let uuid = "b50ad385-829d-3141-a216-7e7d7539ba7f";
        let file = server.world_dir().join(format!("playerdata/{uuid}.dat"));
        std::fs::write(&file, "diamonds").unwrap();
        let snap = backup(&data, &server, None).unwrap();
        std::fs::write(&file, "empty").unwrap();
        std::fs::write(server.world_dir().join("level.dat"), "two").unwrap();
        let op = Operation::Player {
            id: snap.id.clone(),
            uuid: uuid.into(),
        };
        perform(&data, &server, &op).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "diamonds");
        assert_eq!(
            std::fs::read_to_string(server.world_dir().join("level.dat")).unwrap(),
            "two",
            "别的不动"
        );
        assert_eq!(list(&data, &server).unwrap().len(), 2, "动手前留了一份");
        let evil = Operation::Player {
            id: snap.id,
            uuid: "../../x".into(),
        };
        assert!(perform(&data, &server, &evil).is_err());
        assert!(
            !server.dir.join("backups").exists(),
            "快照不放进服务端文件夹"
        );
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn whole_restore_swaps_the_folder() {
        let (base, data, server) = setup();
        let snap = backup(&data, &server, None).unwrap();
        std::fs::write(server.world_dir().join("level.dat"), "two").unwrap();
        std::fs::write(server.world_dir().join("extra"), "x").unwrap();
        let s = site(&data, &server);
        snapshots::backup_site(&s, Some("前")).unwrap();
        restore_whole(&s, &snap.id).unwrap();
        assert_eq!(
            std::fs::read_to_string(server.world_dir().join("level.dat")).unwrap(),
            "one"
        );
        assert!(!server.world_dir().join("extra").exists());
        assert!(restore_whole(&s, "没有").is_err());
        assert!(server.world_dir().join("level.dat").is_file(), "失败时原样");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn imports_worlds_and_datapacks() {
        let base = crate::server::test_dir("import");
        let dir = base.join("srv");
        std::fs::create_dir_all(&dir).unwrap();
        let server = Server {
            id: "x".into(),
            name: "x".into(),
            dir: dir.clone(),
            settings: Default::default(),
            hidden: false,
        };
        let source = base.join("world");
        std::fs::create_dir_all(source.join("region")).unwrap();
        std::fs::write(source.join("level.dat"), "x").unwrap();
        assert_eq!(import(&server, &source).unwrap(), "world");
        let second = import(&server, &source).unwrap();
        assert_ne!(second, "world", "不盖掉已有的世界");
        assert_eq!(worlds(&server).len(), 2);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "不留临时文件");
        let pack = base.join("pack");
        std::fs::create_dir_all(pack.join("data/a")).unwrap();
        assert!(!is_datapack(&pack));
        std::fs::write(pack.join("pack.mcmeta"), "{}").unwrap();
        assert!(is_datapack(&pack));
        add_datapack(&server, &pack).unwrap();
        assert!(dir.join("world/datapacks/pack/pack.mcmeta").is_file());
        assert!(add_datapack(&server, &pack).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }
}
