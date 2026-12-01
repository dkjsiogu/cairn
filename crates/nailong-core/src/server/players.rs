//! 玩家名单：OP、白名单、封禁，以及来过的人。
//!
//! 开着服时界面走控制台命令；停着服才直接改文件，不然会被服务器写回去。

use crate::error::{Error, Result};
use crate::http::Http;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Op {
    pub uuid: String,
    pub name: String,
    #[serde(default = "four")]
    pub level: u8,
    #[serde(rename = "bypassesPlayerLimit", default)]
    pub bypass: bool,
}

fn four() -> u8 {
    4
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Player {
    pub uuid: String,
    pub name: String,
    pub op: Option<u8>,
    pub whitelisted: bool,
    pub banned: bool,
    /// `playerdata` 的修改时间（Unix 秒）：上次在服里。
    pub last_seen: Option<u64>,
}

/// 名单文件不在是空的；在但坏了要报错，不能覆盖掉。
fn read_list(path: &Path) -> Result<Vec<Value>> {
    match std::fs::read(path) {
        Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Ok(Vec::new()),
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| crate::error::json(path, e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(crate::error::io(path, e)),
    }
}

fn write_list(path: &Path, list: &[Value]) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(list)
        .map_err(|e| Error::Plain(format!("名单序列化失败: {e}")))?;
    crate::paths::write_atomic(path, &bytes)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(|v| v.as_str()).unwrap_or_default()
}

pub fn ops(dir: &Path) -> Result<Vec<Op>> {
    Ok(read_list(&dir.join("ops.json"))?
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect())
}

/// 名单里和来过的人，合在一起。
pub fn all(dir: &Path, world: &Path) -> Result<Vec<Player>> {
    let mut map: BTreeMap<String, Player> = BTreeMap::new();
    let mut entry = |uuid: &str, name: &str| -> Option<String> {
        if uuid.is_empty() {
            return None;
        }
        let key = uuid.to_ascii_lowercase();
        let player = map.entry(key.clone()).or_default();
        player.uuid = key.clone();
        if player.name.is_empty() {
            player.name = name.to_string();
        }
        Some(key)
    };
    let mut marks: Vec<(String, u8, u8)> = Vec::new();
    for op in ops(dir)? {
        if let Some(key) = entry(&op.uuid, &op.name) {
            marks.push((key, 0, op.level));
        }
    }
    for (file, mark) in [("whitelist.json", 1u8), ("banned-players.json", 2)] {
        for v in read_list(&dir.join(file))? {
            if let Some(key) = entry(text(&v, "uuid"), text(&v, "name")) {
                marks.push((key, mark, 0));
            }
        }
    }
    for v in read_list(&dir.join("usercache.json")).unwrap_or_default() {
        entry(text(&v, "uuid"), text(&v, "name"));
    }
    let mut seen: Vec<(String, u64)> = Vec::new();
    for file in std::fs::read_dir(world.join("playerdata"))
        .into_iter()
        .flatten()
        .flatten()
    {
        let path = file.path();
        if path.extension().is_none_or(|e| e != "dat") {
            continue;
        }
        let Some(uuid) = path.file_stem().map(|s| s.to_string_lossy().to_string()) else {
            continue;
        };
        let when = file
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs());
        if let (Some(key), Some(when)) = (entry(&uuid, ""), when) {
            seen.push((key, when));
        }
    }
    for (key, mark, level) in marks {
        if let Some(p) = map.get_mut(&key) {
            match mark {
                0 => p.op = Some(level),
                1 => p.whitelisted = true,
                _ => p.banned = true,
            }
        }
    }
    for (key, when) in seen {
        if let Some(p) = map.get_mut(&key) {
            p.last_seen = Some(when);
        }
    }
    let mut out: Vec<Player> = map.into_values().collect();
    for p in &mut out {
        if p.name.is_empty() {
            p.name = p.uuid.chars().take(8).collect();
        }
    }
    out.sort_by(|a, b| b.last_seen.cmp(&a.last_seen).then(a.name.cmp(&b.name)));
    Ok(out)
}

/// 玩家名能不能用在命令里：防止带空格或换行的名字拼出别的命令。
pub fn valid_name(name: &str) -> bool {
    (1..=16).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

pub fn dashed(uuid: &str) -> String {
    let hex: String = uuid.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return uuid.to_string();
    }
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// 按名字找 UUID：离线服直接算，正版服先看缓存再问 Mojang。
pub fn lookup(dir: &Path, name: &str, online: bool) -> Result<String> {
    if !valid_name(name) {
        return Err(Error::Plain("名字只能是 1–16 个字母、数字或下划线".into()));
    }
    if !online {
        return Ok(dashed(&crate::launch::offline_uuid(name)));
    }
    for v in read_list(&dir.join("usercache.json")).unwrap_or_default() {
        if text(&v, "name").eq_ignore_ascii_case(name) {
            return Ok(text(&v, "uuid").to_string());
        }
    }
    let url = format!("https://api.mojang.com/users/profiles/minecraft/{name}");
    match Http::new("official")?.get_json(&url) {
        Ok(v) => v
            .get("id")
            .and_then(|v| v.as_str())
            .map(dashed)
            .ok_or_else(|| Error::Plain(format!("没有叫 {name} 的正版玩家"))),
        Err(Error::Http {
            status: 404 | 204, ..
        }) => Err(Error::Plain(format!("没有叫 {name} 的正版玩家"))),
        Err(e) => Err(e),
    }
}

/// 停着服时改 OP：`level` 为 None 是取消。
pub fn set_op(dir: &Path, uuid: &str, name: &str, level: Option<u8>) -> Result<()> {
    let path = dir.join("ops.json");
    let mut list = read_list(&path)?;
    let old = list
        .iter()
        .position(|v| text(v, "uuid").eq_ignore_ascii_case(uuid));
    match (level, old) {
        (Some(level), Some(i)) => list[i]["level"] = json!(level.clamp(1, 4)),
        (Some(level), None) => list.push(json!({
            "uuid": uuid, "name": name, "level": level.clamp(1, 4), "bypassesPlayerLimit": false
        })),
        (None, Some(i)) => {
            list.remove(i);
        }
        (None, None) => return Ok(()),
    }
    write_list(&path, &list)
}

pub fn set_whitelisted(dir: &Path, uuid: &str, name: &str, on: bool) -> Result<()> {
    set_listed(
        &dir.join("whitelist.json"),
        uuid,
        on,
        || json!({"uuid": uuid, "name": name}),
    )
}

pub fn set_banned(dir: &Path, uuid: &str, name: &str, on: bool) -> Result<()> {
    set_listed(&dir.join("banned-players.json"), uuid, on, || {
        let now = chrono::Local::now()
            .format("%Y-%m-%d %H:%M:%S %z")
            .to_string();
        json!({"uuid": uuid, "name": name, "created": now, "source": "Cairn",
               "expires": "forever", "reason": "Banned by an operator."})
    })
}

fn set_listed(path: &Path, uuid: &str, on: bool, make: impl FnOnce() -> Value) -> Result<()> {
    let mut list = read_list(path)?;
    let had = list.len();
    let exists = list
        .iter()
        .any(|v| text(v, "uuid").eq_ignore_ascii_case(uuid));
    if on && !exists {
        list.push(make());
    } else if !on {
        list.retain(|v| !text(v, "uuid").eq_ignore_ascii_case(uuid));
    }
    if list.len() == had {
        return Ok(());
    }
    write_list(path, &list)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::test_dir;

    #[test]
    fn lists_are_merged_and_edited() {
        let dir = test_dir("players");
        let world = dir.join("world");
        std::fs::create_dir_all(world.join("playerdata")).unwrap();
        let uuid = lookup(&dir, "Notch", false).unwrap();
        assert_eq!(uuid, "b50ad385-829d-3141-a216-7e7d7539ba7f");
        std::fs::write(world.join("playerdata").join(format!("{uuid}.dat")), "x").unwrap();
        set_op(&dir, &uuid, "Notch", Some(3)).unwrap();
        set_whitelisted(&dir, &uuid, "Notch", true).unwrap();
        set_whitelisted(&dir, &uuid, "Notch", true).unwrap();
        set_banned(&dir, &uuid, "Notch", true).unwrap();
        let list = all(&dir, &world).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(
            (list[0].op, list[0].whitelisted, list[0].banned),
            (Some(3), true, true)
        );
        assert!(list[0].last_seen.is_some());
        set_op(&dir, &uuid, "Notch", None).unwrap();
        set_banned(&dir, &uuid, "Notch", false).unwrap();
        assert_eq!(all(&dir, &world).unwrap()[0].op, None);
        std::fs::write(dir.join("ops.json"), "{坏").unwrap();
        assert!(
            set_op(&dir, &uuid, "Notch", Some(4)).is_err(),
            "坏文件不覆盖"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn names_cannot_smuggle_commands() {
        assert!(valid_name("Alex_1"));
        for bad in ["", "a b", "a\nstop", "名字", "aaaaaaaaaaaaaaaaa"] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }
}
