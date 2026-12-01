//! 判断 Mod 在服务端要不要留。规矩见 `docs/design/31-servers.md` §4.1：
//! 自己声明的 → Modrinth 标明的 → 别的 Mod 要用的改回保留 → 看着像的问用户 → 其余保留。

use crate::error::{Error, Result};
use crate::http::Http;
use crate::progress::{Progress, Sink};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub path: PathBuf,
    /// 不带 `.disabled` 的文件名。
    pub file: String,
    pub enabled: bool,
    pub ids: Vec<String>,
    pub name: String,
    pub declared_client: bool,
    /// 在服务端也必须有的前置。
    pub needs: Vec<String>,
    pub sha1: String,
    /// 看着像客户端 Mod：没有数据包，Mixin 全在客户端，客户端类占比高。
    pub looks_client: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Reason {
    Declared,
    Modrinth,
    NeededBy(String),
    Looks,
    None,
}

impl Reason {
    pub fn text(&self) -> String {
        match self {
            Self::Declared => "Mod 自己声明只在客户端".into(),
            Self::Modrinth => "Modrinth 标明服务端不支持".into(),
            Self::NeededBy(name) => format!("{name} 要用它"),
            Self::Looks => "像是客户端 Mod，没法确定".into(),
            Self::None => String::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Keep,
    Disable,
    /// 要用户决定。
    Ask,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub info: Info,
    pub pick: Pick,
    pub reason: Reason,
}

/// 读一个文件夹里的全部 Mod（包括停用的）。
pub fn scan(mods: &Path, sink: &Sink) -> Result<Vec<Info>> {
    let mut paths: Vec<PathBuf> = match std::fs::read_dir(mods) {
        Ok(entries) => entries.flatten().map(|e| e.path()).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(crate::error::io(mods, e)),
    };
    paths.retain(|p| {
        let name = p.to_string_lossy();
        p.is_file() && (name.ends_with(".jar") || name.ends_with(".jar.disabled"))
    });
    paths.sort();
    let total = paths.len() as u64;
    let done = std::sync::atomic::AtomicU64::new(0);
    let token = crate::cancel::current();
    paths
        .par_iter()
        .map(|path| {
            crate::cancel::with(token.clone(), || {
                crate::cancel::check()?;
                let info = inspect(path)?;
                let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                (sink)(Progress {
                    stage: "看 Mod".into(),
                    files_done: n,
                    files_total: total,
                    ..Default::default()
                });
                Ok(info)
            })
        })
        .collect()
}

fn inspect(path: &Path) -> Result<Info> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let file = name.trim_end_matches(".disabled").to_string();
    let mut info = Info {
        path: path.to_path_buf(),
        enabled: !name.ends_with(".disabled"),
        name: file.trim_end_matches(".jar").to_string(),
        file,
        sha1: crate::http::sha1_file(path)?,
        ..Default::default()
    };
    // 打不开的 jar 不下判断，照样保留。
    let Some(mut zip) = std::fs::File::open(path)
        .ok()
        .and_then(|f| zip::ZipArchive::new(f).ok())
    else {
        return Ok(info);
    };
    for toml in ["META-INF/neoforge.mods.toml", "META-INF/mods.toml"] {
        if let Some(text) = read(&mut zip, toml) {
            let m = parse_mods_toml(&text);
            info.ids = m.ids;
            if let Some(name) = m.name {
                info.name = name;
            }
            info.needs = m.needs;
            info.declared_client |= m.client;
            break;
        }
    }
    if info.ids.is_empty()
        && let Some(text) = read(&mut zip, "fabric.mod.json")
    {
        // 有的文件在字符串里直接换行，严格的解析器读不了，先把换行压平。
        let flat = text.replace(['\n', '\r', '\t'], " ");
        if let Ok(v) = serde_json::from_str::<Value>(&flat) {
            let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_string);
            info.ids.extend(s("id"));
            if let Some(name) = s("name") {
                info.name = name;
            }
            info.declared_client = s("environment").as_deref() == Some("client");
            if let Some(depends) = v.get("depends").and_then(|d| d.as_object()) {
                info.needs = depends
                    .keys()
                    .filter(|k| !["minecraft", "java", "fabricloader"].contains(&k.as_str()))
                    .cloned()
                    .collect();
            }
            if let Some(provides) = v.get("provides").and_then(|p| p.as_array()) {
                info.ids.extend(
                    provides
                        .iter()
                        .filter_map(|p| p.as_str())
                        .map(str::to_string),
                );
            }
        }
    }
    if !info.declared_client {
        info.looks_client = looks_client(&mut zip);
    }
    Ok(info)
}

fn read(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    let mut bytes = Vec::new();
    zip.by_name(name)
        .ok()?
        .take(2 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(
        String::from_utf8_lossy(&bytes)
            .trim_start_matches('\u{feff}')
            .to_string(),
    )
}

#[derive(Default)]
struct ModsToml {
    ids: Vec<String>,
    name: Option<String>,
    needs: Vec<String>,
    client: bool,
}

/// `mods.toml` 的写法很固定，按行读就够。
fn parse_mods_toml(text: &str) -> ModsToml {
    #[derive(Default)]
    struct Dep {
        id: String,
        required: Option<bool>,
        side: String,
    }
    let mut out = ModsToml::default();
    let mut section = String::new();
    let mut deps: Vec<Dep> = Vec::new();
    let mut closing: Option<&str> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(end) = closing {
            if line.contains(end) {
                closing = None;
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(head) = line.strip_prefix('[') {
            section = head
                .split(']')
                .next()
                .unwrap_or_default()
                .trim_start_matches('[')
                .trim()
                .replace('"', "");
            if section.starts_with("dependencies") {
                deps.push(Dep::default());
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        for quote in ["'''", "\"\"\""] {
            if let Some(rest) = value.strip_prefix(quote)
                && !rest.contains(quote)
            {
                closing = Some(quote);
            }
        }
        let value = scalar(value);
        if section.is_empty() && key == "clientSideOnly" {
            out.client = value == "true";
        } else if section == "mods" {
            match key {
                "modId" => out.ids.push(value),
                "displayName" if out.name.is_none() => out.name = Some(value),
                _ => {}
            }
        } else if let Some(dep) = deps.last_mut()
            && section.starts_with("dependencies")
        {
            match key {
                "modId" => dep.id = value,
                "mandatory" => dep.required = Some(value == "true"),
                "type" => dep.required = Some(value.eq_ignore_ascii_case("required")),
                "side" => dep.side = value.to_ascii_uppercase(),
                _ => {}
            }
        }
    }
    let base = ["minecraft", "forge", "neoforge"];
    let sides: Vec<&str> = deps
        .iter()
        .filter(|d| base.contains(&d.id.as_str()) && !d.side.is_empty())
        .map(|d| d.side.as_str())
        .collect();
    out.client |= !sides.is_empty() && sides.iter().all(|s| *s == "CLIENT");
    out.needs = deps
        .into_iter()
        .filter(|d| {
            d.required.unwrap_or(true) && d.side != "CLIENT" && !base.contains(&d.id.as_str())
        })
        .map(|d| d.id)
        .collect();
    out
}

fn scalar(value: &str) -> String {
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest.split(quote).next().unwrap_or_default().to_string();
        }
    }
    value
        .split('#')
        .next()
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn looks_client(zip: &mut zip::ZipArchive<std::fs::File>) -> bool {
    const CLIENT: [&[u8]; 4] = [
        b"net/minecraft/client/",
        b"com/mojang/blaze3d/",
        b"net/minecraftforge/client/",
        b"org/lwjgl/",
    ];
    let names: Vec<String> = zip.file_names().flatten().map(|n| n.into_owned()).collect();
    if names.iter().any(|n| n.starts_with("data/")) {
        return false;
    }
    for name in &names {
        if !name.contains('/')
            && name.contains("mixin")
            && name.ends_with(".json")
            && !name.contains("refmap")
            && let Some(v) = read(zip, name).and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            let has = |k: &str| {
                v.get(k)
                    .and_then(|a| a.as_array())
                    .is_some_and(|a| !a.is_empty())
            };
            if has("mixins") || has("server") {
                return false;
            }
        }
    }
    let (mut client, mut total) = (0u32, 0u32);
    for name in names
        .iter()
        .filter(|n| n.ends_with(".class") && !n.starts_with("META-INF"))
    {
        let mut bytes = Vec::new();
        let Ok(entry) = zip.by_name(name) else {
            continue;
        };
        if entry.take(4 * 1024 * 1024).read_to_end(&mut bytes).is_err() {
            continue;
        }
        total += 1;
        if CLIENT.iter().any(|needle| contains(&bytes, needle)) {
            client += 1;
        }
    }
    total > 0 && client * 100 >= total * 35
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// 问 Modrinth 哪些文件标了“服务端不支持”。只发文件哈希。
pub fn unsupported_on_server(sha1s: &[String]) -> Result<HashSet<String>> {
    let http = Http::new("official")?;
    let mut projects: HashMap<String, Vec<String>> = HashMap::new();
    for batch in sha1s.chunks(300) {
        let body = json!({"hashes": batch, "algorithm": "sha1"});
        let (status, value) =
            http.post_json("https://api.modrinth.com/v2/version_files", &body, &[])?;
        if status != 200 {
            return Err(Error::Plain(format!("Modrinth 返回 {status}")));
        }
        for (sha1, version) in value.as_object().into_iter().flatten() {
            if let Some(id) = version.get("project_id").and_then(|v| v.as_str()) {
                projects.entry(id.into()).or_default().push(sha1.clone());
            }
        }
    }
    let ids: Vec<String> = projects.keys().cloned().collect();
    let mut out = HashSet::new();
    for batch in ids.chunks(80) {
        // id 只有字母数字，直接拼。
        let list: Vec<String> = batch
            .iter()
            .filter(|id| id.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(|id| format!("%22{id}%22"))
            .collect();
        let url = format!(
            "https://api.modrinth.com/v2/projects?ids=[{}]",
            list.join(",")
        );
        for project in http.get_json(&url)?.as_array().into_iter().flatten() {
            if project.get("server_side").and_then(|v| v.as_str()) == Some("unsupported")
                && let Some(id) = project.get("id").and_then(|v| v.as_str())
            {
                out.extend(projects.get(id).into_iter().flatten().cloned());
            }
        }
    }
    Ok(out)
}

/// 手工放进来的 Mod 没有来源：按文件校验值问 Modrinth 是哪个项目，写进索引，之后才能查更新。
/// 只发校验值。返回认出几个。
pub fn link_modrinth(game_dir: &Path) -> Result<usize> {
    use crate::installed;
    use crate::mods::{ContentKind, Source};
    let mut index = installed::load(game_dir);
    let token = crate::cancel::current();
    let hashes: HashMap<String, String> = index
        .entries
        .par_iter()
        .filter(|e| e.kind == ContentKind::Mod && e.source.is_none())
        .filter_map(|e| {
            crate::cancel::with(token.clone(), crate::cancel::check).ok()?;
            let sha1 = crate::http::sha1_file(&installed::path_of(game_dir, e)).ok()?;
            Some((sha1, e.file.clone()))
        })
        .collect();
    crate::cancel::check()?;
    let http = Http::new("official")?;
    let mut found = 0;
    let all: Vec<&String> = hashes.keys().collect();
    for batch in all.chunks(300) {
        let body = json!({"hashes": batch, "algorithm": "sha1"});
        let (status, value) =
            http.post_json("https://api.modrinth.com/v2/version_files", &body, &[])?;
        if status != 200 {
            return Err(Error::Plain(format!("Modrinth 返回 {status}")));
        }
        for (sha1, version) in value.as_object().into_iter().flatten() {
            let text = |key: &str| {
                version
                    .get(key)
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            if let (Some(file), Some(project), Some(id)) =
                (hashes.get(sha1), text("project_id"), text("id"))
                && let Some(entry) = index
                    .entries
                    .iter_mut()
                    .find(|e| e.kind == ContentKind::Mod && &e.file == file)
            {
                entry.source = Some(Source::Modrinth);
                entry.project_id = Some(project);
                entry.version_id = Some(id);
                entry.version_number = text("version_number");
                found += 1;
            }
        }
    }
    if found > 0 {
        installed::save(game_dir, &index)?;
    }
    Ok(found)
}

pub fn classify(infos: Vec<Info>, unsupported: &HashSet<String>) -> Vec<Verdict> {
    let mut out: Vec<Verdict> = infos
        .into_iter()
        .map(|info| {
            let (pick, reason) = if info.declared_client {
                (Pick::Disable, Reason::Declared)
            } else if unsupported.contains(&info.sha1) {
                (Pick::Disable, Reason::Modrinth)
            } else if info.looks_client {
                (Pick::Ask, Reason::Looks)
            } else {
                (Pick::Keep, Reason::None)
            };
            Verdict { info, pick, reason }
        })
        .collect();
    // 留下的 Mod 在服务端也要用的，改回保留；改回的又可能要别的，直到没有变化。
    loop {
        let mut need: HashMap<String, String> = HashMap::new();
        for v in out
            .iter()
            .filter(|v| v.pick == Pick::Keep && v.info.enabled)
        {
            for id in &v.info.needs {
                need.entry(id.clone())
                    .or_insert_with(|| v.info.name.clone());
            }
        }
        let mut changed = false;
        for v in out.iter_mut().filter(|v| v.pick != Pick::Keep) {
            if let Some(by) = v.info.ids.iter().find_map(|id| need.get(id)) {
                v.pick = Pick::Keep;
                v.reason = Reason::NeededBy(by.clone());
                changed = true;
            }
        }
        if !changed {
            return out;
        }
    }
}

/// 服务端和客户端的 Mod 差在哪。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diff {
    /// 客户端有、服务端没有（客户端专用的不算）。
    pub only_client: Vec<Info>,
    /// 服务端有、客户端没有。
    pub only_server: Vec<Info>,
    /// 同一个 Mod，文件不一样：（服务端，客户端）。
    pub different: Vec<(Info, Info)>,
}

impl Diff {
    pub fn is_empty(&self) -> bool {
        self.only_client.is_empty() && self.only_server.is_empty() && self.different.is_empty()
    }
}

pub fn compare(server: &[Info], client: &[Info]) -> Diff {
    let same = |a: &Info, b: &Info| {
        a.sha1 == b.sha1 || a.ids.iter().any(|id| b.ids.contains(id)) || a.file == b.file
    };
    let mut diff = Diff::default();
    for c in client.iter().filter(|c| c.enabled) {
        match server.iter().find(|s| same(s, c)) {
            Some(s) if s.enabled && s.sha1 != c.sha1 => {
                diff.different.push((s.clone(), c.clone()));
            }
            Some(_) => {}
            None if c.declared_client || c.looks_client => {}
            None => diff.only_client.push(c.clone()),
        }
    }
    for s in server.iter().filter(|s| s.enabled) {
        if !client.iter().any(|c| c.enabled && same(s, c)) {
            diff.only_server.push(s.clone());
        }
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str) -> Info {
        Info {
            file: format!("{id}.jar"),
            ids: vec![id.into()],
            name: id.into(),
            sha1: id.into(),
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn reads_mods_toml() {
        let m = parse_mods_toml(
            r#"
modLoader="javafml"
[[mods]]
modId = "a" # x
displayName='A 名'
description='''
modId = "假的"
'''
[[dependencies.a]]
modId="forge"
mandatory=true
side="CLIENT"
[[dependencies.a]]
modId="lib"
mandatory=true
side="BOTH"
[[dependencies.a]]
modId="opt"
mandatory=false
side="BOTH"
"#,
        );
        assert_eq!(m.ids, ["a"]);
        assert_eq!(m.name.as_deref(), Some("A 名"));
        assert_eq!(m.needs, ["lib"]);
        assert!(m.client);
        let both = parse_mods_toml(
            "[[mods]]\nmodId='b'\n[[dependencies.b]]\nmodId='neoforge'\ntype='required'\nside='BOTH'\n[[dependencies.b]]\nmodId='x'\ntype='optional'\n",
        );
        assert!(!both.client && both.needs.is_empty());
    }

    #[test]
    fn needed_mods_are_kept_transitively() {
        let mut keep = info("content");
        keep.needs = vec!["ui".into()];
        let mut ui = info("ui");
        ui.needs = vec!["core".into()];
        let mut core = info("core");
        core.looks_client = true;
        let mut client = info("shader");
        client.declared_client = true;
        client.needs = vec!["alone".into()];
        let alone = info("alone");
        let un: HashSet<String> = ["ui".into(), "alone".into()].into();
        let v = classify(vec![keep, ui, core, client, alone], &un);
        let pick = |n: &str| v.iter().find(|v| v.info.name == n).unwrap();
        assert_eq!(pick("ui").pick, Pick::Keep);
        assert_eq!(pick("ui").reason, Reason::NeededBy("content".into()));
        assert_eq!(pick("core").pick, Pick::Keep);
        assert_eq!(pick("shader").pick, Pick::Disable);
        assert_eq!(
            pick("alone").pick,
            Pick::Disable,
            "只有客户端 Mod 要它，不留"
        );
    }

    /// 和作者手工停用的对照：`CAIRN_REAL_MODS` 指到一个服务端的 mods。
    #[test]
    #[ignore = "要真实的 Mod 文件夹"]
    fn real_mods() {
        let dir = std::env::var("CAIRN_REAL_MODS").unwrap();
        let begin = std::time::Instant::now();
        let mut infos = scan(Path::new(&dir), &crate::progress::noop()).unwrap();
        let took = begin.elapsed();
        let hand: HashSet<String> = infos
            .iter()
            .filter(|i| !i.enabled)
            .map(|i| i.file.clone())
            .collect();
        for i in &mut infos {
            i.enabled = true;
        }
        let v = classify(infos, &HashSet::new());
        let off: Vec<_> = v.iter().filter(|v| v.pick == Pick::Disable).collect();
        let same = off.iter().filter(|v| hand.contains(&v.info.file)).count();
        println!(
            "{} 个，{took:?}；离线自动停 {}，手工也停了 {same}，问 {}",
            v.len(),
            off.len(),
            v.iter().filter(|v| v.pick == Pick::Ask).count()
        );
    }

    #[test]
    fn compares_with_a_client() {
        let info = |id: &str, sha: &str, enabled: bool| Info {
            file: format!("{id}-{sha}.jar"),
            ids: vec![id.into()],
            sha1: format!("{id}{sha}"),
            enabled,
            ..Info::default()
        };
        let mut shader = info("iris", "i", true);
        shader.declared_client = true;
        let server = [
            info("a", "1", true),
            info("b", "1", true),
            info("off", "1", false),
            info("srv", "1", true),
        ];
        let client = [
            info("a", "1", true),
            info("b", "2", true),
            info("off", "1", true),
            info("new", "1", true),
            shader,
        ];
        let diff = compare(&server, &client);
        assert_eq!(diff.only_client.len(), 1);
        assert_eq!(diff.only_client[0].ids[0], "new");
        assert_eq!(diff.only_server[0].ids[0], "srv");
        assert_eq!(diff.different[0].0.ids[0], "b");
    }
}
