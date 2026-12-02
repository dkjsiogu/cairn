//! 整合包装了哪些文件：导入、升级之后写在游戏目录的 `.cairn-pack.json`。
//!
//! 升级时它就是「旧包」：和现在的文件、新包一比，就分得清哪些是整合包的、
//! 哪些是你后来加的、改过的。

use crate::error::{Error, Result};
use crate::install::modpack::Staged;
use crate::mods::ContentKind;
use crate::versions::Loader;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const FILE: &str = ".cairn-pack.json";
/// 整合包里配置这类小文件的原样副本，按 SHA-1 存：升级时按键合并要用旧包的内容。
const BASE_DIR: &str = ".cairn-pack/base";
/// 比这个大的不留副本（世界、贴图包这类，升级时只按哈希比）。
const BASE_MAX: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lock {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub format: String,
    /// 装的时候用的文件名。
    #[serde(default)]
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha1: Option<String>,
    pub mc: String,
    pub loader: Loader,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loader_version: Option<String>,
    /// Unix 秒。
    #[serde(default)]
    pub installed_at: u64,
    pub files: Vec<LockFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LockFile {
    /// 相对游戏目录，用 `/`。停用的 Mod 带 `.disabled`。
    pub path: String,
    pub sha1: String,
    pub size: u64,
    /// `mods/` 第一层 jar 里写的 mod id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mod_id: Option<String>,
    /// 在哪个平台的哪个项目（整合包清单里写了的才有）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
}

impl Lock {
    pub fn file(&self, path: &str) -> Option<&LockFile> {
        self.files.iter().find(|f| f.path == path)
    }

    /// 显示用：「新模拟大都市 1.2.0」。
    pub fn title(&self) -> String {
        match &self.version {
            Some(v) => format!("{} {v}", self.name),
            None => self.name.clone(),
        }
    }
}

pub fn load(game_dir: &Path) -> Option<Lock> {
    let bytes = std::fs::read(game_dir.join(FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save(game_dir: &Path, lock: &Lock) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(lock)
        .map_err(|e| Error::Install(format!("整合包记录写不出来: {e}")))?;
    crate::paths::write_atomic(&game_dir.join(FILE), &bytes)
}

/// 记下 `dir` 里现在的全部文件（刚装好整合包时，里面就只有整合包的东西）。
pub fn scan(dir: &Path, staged: &Staged, archive: &Path) -> Result<Lock> {
    let mut paths = Vec::new();
    walk(dir, Path::new(""), &mut paths)?;
    let mut files = paths
        .par_iter()
        .map(|relative| {
            let full = dir.join(relative);
            let (sha1, size) = crate::rollback::hash_file(&full)?;
            let path = slash(relative);
            let mod_id = content_kind(&path)
                .filter(|kind| *kind == ContentKind::Mod)
                .and_then(|kind| crate::installed::archive_info(&full, kind).1);
            let project = staged.projects.get(&path).cloned();
            Ok(LockFile {
                path,
                sha1,
                size,
                mod_id,
                project,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let source_sha1 = crate::rollback::hash_file(archive).ok().map(|(h, _)| h);
    Ok(Lock {
        name: staged.name.clone(),
        version: staged.version.clone(),
        format: staged.format.to_string(),
        source: archive
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        source_sha1,
        mc: staged.mc.clone(),
        loader: staged.loader,
        loader_version: staged.loader_version.clone(),
        installed_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        files,
    })
}

/// 扫一遍并写进 `dir`，顺便给小文件留原样副本。
pub fn record(dir: &Path, staged: &Staged, archive: &Path) -> Result<Lock> {
    let lock = scan(dir, staged, archive)?;
    for file in &lock.files {
        if file.size <= BASE_MAX && content_kind(&file.path).is_none() {
            keep_base(dir, &dir.join(&file.path), &file.sha1)?;
        }
    }
    save(dir, &lock)?;
    Ok(lock)
}

/// 旧包里这个文件的内容（留过副本的才有）。
pub fn base_text(game_dir: &Path, sha1: &str) -> Option<String> {
    String::from_utf8(std::fs::read(base_path(game_dir, sha1)?).ok()?).ok()
}

pub(crate) fn base_path(game_dir: &Path, sha1: &str) -> Option<PathBuf> {
    let ok = sha1.len() == 40 && sha1.bytes().all(|b| b.is_ascii_hexdigit());
    ok.then(|| game_dir.join(BASE_DIR).join(sha1.to_ascii_lowercase()))
}

/// 复制，不用硬链接：游戏会原地改写配置文件，硬链接会把副本一起改掉。
pub(crate) fn keep_base(game_dir: &Path, source: &Path, sha1: &str) -> Result<()> {
    let Some(dest) = base_path(game_dir, sha1) else {
        return Ok(());
    };
    if dest.is_file() {
        return Ok(());
    }
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| crate::error::io(parent, e))?;
    }
    let tmp = dest.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::copy(source, &tmp).map_err(|e| crate::error::io(source, e))?;
    std::fs::rename(&tmp, &dest).map_err(|e| crate::error::io(&dest, e))
}

/// 删掉 `lock` 用不到的副本。
pub fn prune_base(game_dir: &Path, lock: &Lock) {
    let keep: std::collections::HashSet<&str> =
        lock.files.iter().map(|f| f.sha1.as_str()).collect();
    if let Ok(entries) = std::fs::read_dir(game_dir.join(BASE_DIR)) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !keep.contains(name.as_str()) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

/// 这个路径是不是 `mods/`、`resourcepacks/`、`shaderpacks/` 第一层的内容文件（可以带 `.disabled`）。
pub fn content_kind(path: &str) -> Option<ContentKind> {
    let (dir, file) = path.split_once('/')?;
    if file.contains('/') {
        return None;
    }
    let file = file
        .strip_suffix(".disabled")
        .unwrap_or(file)
        .to_ascii_lowercase();
    match dir {
        "mods" if file.ends_with(".jar") => Some(ContentKind::Mod),
        "resourcepacks" if file.ends_with(".zip") || file.ends_with(".jar") => {
            Some(ContentKind::ResourcePack)
        }
        "shaderpacks" if file.ends_with(".zip") => Some(ContentKind::Shader),
        _ => None,
    }
}

/// 不算整合包内容的：启动器和 Cairn 自己的记录文件。
fn skipped(relative: &Path) -> bool {
    let text = slash(relative);
    text == FILE || text == ".nailong-content.json" || text.starts_with(".cairn-pack/")
}

fn walk(dir: &Path, relative: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let here = dir.join(relative);
    let entries = std::fs::read_dir(&here).map_err(|e| crate::error::io(&here, e))?;
    for entry in entries.flatten() {
        let inner = relative.join(entry.file_name());
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            walk(dir, &inner, out)?;
        } else if kind.is_file() && !skipped(&inner) {
            out.push(inner);
        }
    }
    Ok(())
}

pub(crate) fn slash(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_paths_are_first_level_only() {
        assert_eq!(content_kind("mods/a.jar"), Some(ContentKind::Mod));
        assert_eq!(content_kind("mods/a.jar.disabled"), Some(ContentKind::Mod));
        assert_eq!(content_kind("mods/sub/a.jar"), None);
        assert_eq!(content_kind("mods/a.txt"), None);
        assert_eq!(
            content_kind("resourcepacks/Faithful.zip"),
            Some(ContentKind::ResourcePack)
        );
        assert_eq!(content_kind("shaderpacks/x.zip"), Some(ContentKind::Shader));
        assert_eq!(content_kind("config/a.jar"), None);
    }

    #[test]
    fn records_every_file_with_its_hash() {
        let dir = std::env::temp_dir().join(format!("cairn-lock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("config/sub")).unwrap();
        std::fs::write(dir.join("config/sub/a.toml"), b"x = 1\n").unwrap();
        std::fs::write(dir.join(".nailong-content.json"), b"{}").unwrap();
        let archive = dir.join("pack.mrpack");
        std::fs::write(&archive, b"zip").unwrap();
        let staged = Staged {
            name: "包".into(),
            version: Some("1.0".into()),
            format: "mrpack",
            profile: "1.21.1".into(),
            mc: "1.21.1".into(),
            loader: Loader::Vanilla,
            loader_version: None,
            projects: Default::default(),
        };
        let lock = record(&dir, &staged, &archive).unwrap();
        let paths: Vec<&str> = lock.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, ["config/sub/a.toml", "pack.mrpack"]);
        assert_eq!(load(&dir), Some(lock.clone()));
        assert_eq!(lock.title(), "包 1.0");
        assert_eq!(
            base_text(&dir, &lock.files[0].sha1).as_deref(),
            Some("x = 1\n")
        );
        // 再记一次：副本不算整合包的文件。
        let again = record(&dir, &staged, &archive).unwrap();
        assert_eq!(again.files.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
