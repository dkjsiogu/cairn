//! 客户端转服务端：认出拖进来的东西 → 装服务端 → 拷内容 → 给 Mod 分类 → 试开服。
//!
//! 源文件夹只读；东西先做在旁边的临时文件夹里，成了才换成正式名字。

use super::sides::{self, Pick, Verdict};
use super::{Data, console, daemon, detect};
use crate::error::{Error, Result, io};
use crate::http::{FileSpec, Http};
use crate::install::{forge, modpack, neoforge};
use crate::java::{self, JavaRuntime};
use crate::paths::Root;
use crate::progress::{Progress, Sink};
use crate::versions::{self, Loader};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

/// 拖进来的是什么。
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// 已经是服务端：直接接管。
    Server(PathBuf),
    Client(Client),
    Pack(Client),
    /// `.minecraft` 里有好几个版本，让用户挑。
    Choose(Vec<Client>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Client {
    pub name: String,
    /// 整合包文件，或者装着 `mods`、`config` 的文件夹。
    pub path: PathBuf,
    pub mc: String,
    pub loader: Loader,
    pub loader_version: Option<String>,
}

impl Client {
    pub fn label(&self) -> String {
        match &self.loader_version {
            Some(v) => format!("{} · {} {v}", self.mc, self.loader.label()),
            None => format!("{} · {}", self.mc, self.loader.label()),
        }
    }
}

pub fn identify(path: &Path) -> Result<Source> {
    let path = &crate::paths::canonical(path).map_err(|e| io(path, e))?;
    if path.is_file() {
        let pack = modpack::server_pack(path)?;
        return Ok(Source::Pack(client(pack, path.clone())));
    }
    if detect::detect(path).is_some() {
        return Ok(Source::Server(path.clone()));
    }
    if let Some(pack) = modpack::prism_instance(path) {
        let game = [".minecraft", "minecraft"]
            .iter()
            .map(|d| path.join(d))
            .find(|d| d.is_dir())
            .ok_or_else(|| Error::Plain("实例里没有 .minecraft".into()))?;
        return Ok(Source::Client(client(pack, game)));
    }
    if let Some(found) = version_folder(path) {
        return Ok(Source::Client(found));
    }
    for base in [path.clone(), path.join(".minecraft")] {
        let mut all: Vec<Client> = std::fs::read_dir(base.join("versions"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| version_folder(&e.path()))
            .collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        match all.len() {
            0 => {}
            1 => return Ok(Source::Client(all.remove(0))),
            _ => return Ok(Source::Choose(all)),
        }
    }
    // 压缩包解开后常常多套一层文件夹。
    let dirs: Vec<PathBuf> = std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    if let [only] = dirs.as_slice()
        && detect::detect(only).is_some()
    {
        return Ok(Source::Server(only.clone()));
    }
    Err(Error::Plain(
        "认不出来：拖服务端文件夹、客户端的版本文件夹、.minecraft 或整合包".into(),
    ))
}

fn client(pack: modpack::ServerPack, path: PathBuf) -> Client {
    Client {
        name: pack.name,
        path,
        mc: pack.mc,
        loader: pack.loader,
        loader_version: pack.loader_version,
    }
}

/// `versions/<名字>/<名字>.json` 这样的版本文件夹。
fn version_folder(dir: &Path) -> Option<Client> {
    let name = dir.file_name()?.to_string_lossy().to_string();
    if !dir.join(format!("{name}.json")).is_file() {
        return None;
    }
    let base = dir.parent()?.parent()?;
    let root = Root::new(base);
    let (mc, loader, loader_version) = match versions::meta(&root, &name) {
        Some(m) => (m.mc, m.loader, m.loader_version),
        None => versions::detect(&root, &name),
    };
    // 没开版本隔离的，Mod 在 `.minecraft` 里。
    let path = if dir.join("mods").is_dir() || !base.join("mods").is_dir() {
        dir.to_path_buf()
    } else {
        base.to_path_buf()
    };
    Some(Client {
        name,
        path,
        mc,
        loader,
        loader_version,
    })
}

/// 客户端才用的文件夹，不拷。
const SKIP: [&str; 39] = [
    "mods",
    "saves",
    "screenshots",
    "logs",
    "crash-reports",
    "resourcepacks",
    "shaderpacks",
    "versions",
    "libraries",
    "assets",
    "backups",
    "downloads",
    "runtime",
    "cache",
    "caches",
    "journeymap",
    "xaero",
    "xaerowaypoints",
    "xaeroworldmap",
    "voxelmap",
    "replay_recordings",
    "replay_videos",
    "essential",
    "emotes",
    "customskinloader",
    "cachedimages",
    "local",
    "pcl",
    "hmcl",
    "world",
    "server-resource-packs",
    "fancymenu_data",
    "moddata",
    "webcache2",
    "modernfix",
    "natives",
    "bin",
    "data_trash",
    "simplebackups",
];

fn skipped(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || lower.starts_with("natives")
        || lower.starts_with("$")
        || SKIP.contains(&lower.as_str())
}

/// 装一个没有 Mod 的服务端。
pub fn install_runtime(
    data: &Data,
    dir: &Path,
    mc: &str,
    loader: Loader,
    version: Option<&str>,
    mirror: &str,
    sink: &Sink,
) -> Result<()> {
    std::fs::create_dir_all(dir).map_err(|e| io(dir, e))?;
    let http = Http::new(mirror)?;
    let need_version = || Error::Plain(format!("不知道 {} 的版本", loader.label()));
    match loader {
        Loader::Vanilla => vanilla_jar(&http, dir, mc, sink)?,
        Loader::Fabric => {
            let version = version.ok_or_else(need_version)?;
            (sink)(Progress::stage("下载 Fabric 服务端"));
            let list = http.get_json("https://meta.fabricmc.net/v2/versions/installer")?;
            let installer = list
                .as_array()
                .and_then(|a| {
                    a.iter()
                        .find(|v| v["stable"].as_bool() == Some(true))
                        .or(a.first())
                })
                .and_then(|v| v["version"].as_str())
                .ok_or_else(|| Error::Plain("读不到 Fabric 安装器版本".into()))?
                .to_string();
            let url = format!(
                "https://meta.fabricmc.net/v2/versions/loader/{mc}/{version}/{installer}/server/jar"
            );
            fetch(&http, url, &dir.join("fabric-server-launch.jar"), sink)?;
            // 启动 jar 第一次会自己下原版；先下好，开服就不用联网，镜像也用得上。
            vanilla_jar(&http, dir, mc, sink)?;
        }
        Loader::Forge | Loader::NeoForge => {
            let version = version.ok_or_else(need_version)?;
            let (url, file) = if loader == Loader::Forge {
                forge::installer_url(mc, version)
            } else {
                neoforge::installer_url(version)
            };
            (sink)(Progress::stage(format!("下载 {} 安装器", loader.label())));
            let installer = dir.join(&file);
            fetch(&http, url, &installer, sink)?;
            let java = ensure_java(data, detect::required_java(Some(mc)), &http, sink)?;
            // 运行库先用自己的下载器下好：能并发、能换镜像，安装器核对过就不再下。
            predownload(data, &http, dir, &installer, mc, sink)?;
            let label = loader.label();
            (sink)(Progress::stage(format!("安装 {label} 服务端")));
            match run_installer(&java, dir, &file, label, sink) {
                // 多半是安装器自己那几次下载断了，再来一次会接着做。
                Err(Error::Install(_)) => run_installer(&java, dir, &file, label, sink)?,
                other => other?,
            }
            let _ = std::fs::remove_file(&installer);
            for log in [format!("{file}.log"), "installer.log".into()] {
                let _ = std::fs::remove_file(dir.join(log));
            }
        }
    }
    detect::detect(dir).ok_or_else(|| Error::Plain("装完了，但没找到能开的服务端".into()))?;
    Ok(())
}

fn fetch(http: &Http, url: String, dest: &Path, sink: &Sink) -> Result<()> {
    let spec = FileSpec {
        url,
        dest: dest.to_path_buf(),
        sha1: None,
        size: None,
        verify_existing: false,
        label: None,
    };
    http.download_with(spec, "下载服务端", sink)
}

/// 安装器要的运行库和原版服务端，先下到 `libraries` 里它会去找的位置。
fn predownload(
    data: &Data,
    http: &Http,
    dir: &Path,
    installer: &Path,
    mc: &str,
    sink: &Sink,
) -> Result<()> {
    let file = std::fs::File::open(installer).map_err(|e| io(installer, e))?;
    let Ok(mut zip) = zip::ZipArchive::new(file) else {
        return Err(Error::Install("安装器下坏了，再试一次".into()));
    };
    let mut read = |name: &str| -> Option<serde_json::Value> {
        let mut entry = zip.by_name(name).ok()?;
        let mut text = Vec::new();
        std::io::Read::read_to_end(&mut entry, &mut text).ok()?;
        serde_json::from_slice(&text).ok()
    };
    // 老安装器没有这两个文件，让它自己下。
    let (Some(profile), Some(version)) = (read("install_profile.json"), read("version.json"))
    else {
        return Ok(());
    };
    let libraries = dir.join("libraries");
    let specs: Vec<FileSpec> = [&profile, &version]
        .iter()
        .flat_map(|v| v["libraries"].as_array().into_iter().flatten())
        .filter_map(|lib| {
            let artifact = &lib["downloads"]["artifact"];
            let url = artifact["url"].as_str().filter(|u| !u.is_empty())?;
            let path = Path::new(artifact["path"].as_str()?);
            path.components()
                .all(|c| matches!(c, std::path::Component::Normal(_)))
                .then(|| FileSpec {
                    url: url.into(),
                    dest: libraries.join(path),
                    sha1: artifact["sha1"].as_str().map(str::to_string),
                    size: artifact["size"].as_u64(),
                    verify_existing: true,
                    label: None,
                })
        })
        .collect();
    data.root().ensure()?;
    crate::blob::download_specs(&data.root(), http, specs, "下载运行库", sink)?;
    if let Some(path) = profile["serverJarPath"].as_str() {
        let path = path
            .replace("{LIBRARY_DIR}", "libraries")
            .replace("{MINECRAFT_VERSION}", mc);
        let inside = Path::new(&path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
        if inside {
            vanilla_to(http, &dir.join(&path), mc, sink)?;
        }
    }
    Ok(())
}

fn vanilla_jar(http: &Http, dir: &Path, mc: &str, sink: &Sink) -> Result<()> {
    vanilla_to(http, &dir.join("server.jar"), mc, sink)
}

fn vanilla_to(http: &Http, dest: &Path, mc: &str, sink: &Sink) -> Result<()> {
    (sink)(Progress::stage("下载原版服务端"));
    let list = http.get_json("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")?;
    let url = list["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["id"].as_str() == Some(mc))
        .and_then(|v| v["url"].as_str())
        .ok_or_else(|| Error::VersionNotFound(mc.into()))?;
    let version = http.get_json(url)?;
    let server = &version["downloads"]["server"];
    let url = server["url"]
        .as_str()
        .ok_or_else(|| Error::Plain(format!("{mc} 没有官方服务端")))?;
    http.download_with(
        FileSpec {
            url: url.into(),
            dest: dest.to_path_buf(),
            sha1: server["sha1"].as_str().map(str::to_string),
            size: server["size"].as_u64(),
            verify_existing: true,
            label: None,
        },
        "下载原版服务端",
        sink,
    )
}

/// 有合适的 Java 就用，没有就下官方的。
pub fn ensure_java(data: &Data, required: u32, http: &Http, sink: &Sink) -> Result<JavaRuntime> {
    let all: Vec<JavaRuntime> = java::find_all(&data.root())
        .into_iter()
        .filter(|j| required > 8 || j.major == 8)
        .collect();
    if let Ok(java) = java::select(required, &all) {
        return Ok(java);
    }
    let offer = crate::runtime::find(http, required, None)?;
    let path = crate::runtime::install(&data.root(), http, &offer, sink)?;
    java::probe(&path)
}

/// 跑官方安装器，把它的输出当进度显示。
fn run_installer(
    java: &JavaRuntime,
    dir: &Path,
    file: &str,
    label: &str,
    sink: &Sink,
) -> Result<()> {
    use std::io::{BufRead, BufReader, Read};
    let mut cmd = std::process::Command::new(&java.path);
    cmd.current_dir(dir)
        .arg("-jar")
        .arg(file)
        .arg("--installServer")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::paths::no_window(&mut cmd);
    let mut child = cmd.spawn().map_err(|e| io(&java.path, e))?;
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let streams: [Option<Box<dyn Read + Send>>; 2] = [
        child.stdout.take().map(|s| Box::new(s) as _),
        child.stderr.take().map(|s| Box::new(s) as _),
    ];
    for stream in streams.into_iter().flatten() {
        let tx = tx.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stream).split(b'\n').map_while(|l| l.ok()) {
                let _ = tx.send(String::from_utf8_lossy(&line).trim().to_string());
            }
        });
    }
    drop(tx);
    let mut tail: std::collections::VecDeque<String> = Default::default();
    loop {
        use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
        match rx.recv_timeout(Duration::from_millis(150)) {
            Ok(line) if line.is_empty() => {}
            Ok(line) => {
                // 只挑看得懂的说，其余（主机、地址）不显示。
                if ["Considering ", "Downloading ", "  ", "MainClass", "Task:"]
                    .iter()
                    .any(|p| line.starts_with(p))
                {
                    let shown: String = line
                        .rsplit(['/', ' '])
                        .next()
                        .unwrap_or_default()
                        .chars()
                        .take(48)
                        .collect();
                    (sink)(Progress::stage(format!("安装 {label} 服务端：{shown}")));
                }
                tail.push_back(line.chars().take(160).collect());
                if tail.len() > 4 {
                    tail.pop_front();
                }
            }
            Err(Timeout) => {}
            Err(Disconnected) => break,
        }
        if crate::cancel::is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Error::Cancelled);
        }
    }
    if child.wait().map_err(|e| io(&java.path, e))?.success() {
        return Ok(());
    }
    Err(Error::Install(
        tail.into_iter().collect::<Vec<_>>().join("；"),
    ))
}

/// 转换做到分类这一步：东西都在 `staging` 里，等用户决定。
#[derive(Debug, Clone)]
pub struct Draft {
    pub name: String,
    pub staging: PathBuf,
    pub dest: PathBuf,
    pub verdicts: Vec<Verdict>,
    /// 没连上 Modrinth：只看了 Mod 自己的声明。
    pub offline: bool,
    pub label: String,
}

pub fn prepare(
    data: &Data,
    client: &Client,
    name: &str,
    mirror: &str,
    sink: &Sink,
) -> Result<Draft> {
    let name = versions::check_name(name)?;
    let dest = data.servers_dir().join(&name);
    if dest.exists() {
        return Err(Error::Plain(format!("已经有一台叫「{name}」的服务器")));
    }
    let staging = data
        .servers_dir()
        .join(format!(".new-{}", uuid::Uuid::new_v4().simple()));
    let result = (|| {
        install_runtime(
            data,
            &staging,
            &client.mc,
            client.loader,
            client.loader_version.as_deref(),
            mirror,
            sink,
        )?;
        if client.path.is_file() {
            modpack::extract_for_server(&data.root(), &client.path, &staging, mirror, sink)?;
            for entry in std::fs::read_dir(&staging).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                // 整合包的覆盖文件里也会带客户端的东西。
                if entry.path().is_dir()
                    && ["shaderpacks", "resourcepacks", "saves", "screenshots"]
                        .contains(&name.as_str())
                {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
            let _ = std::fs::remove_file(staging.join("options.txt"));
        } else {
            copy_client(&client.path, &staging, sink)?;
        }
        let infos = sides::scan(&staging.join("mods"), sink)?;
        if detect::heap_mb(&staging).is_none() {
            let total = crate::tuning::Machine::detect().total_mb;
            detect::set_heap(&staging, default_heap(infos.len(), total))?;
        }
        (sink)(Progress::stage("查 Modrinth"));
        // 客户端里本来就停用的不动，也不用判断。
        let hashes: Vec<String> = infos
            .iter()
            .filter(|i| i.enabled)
            .map(|i| i.sha1.clone())
            .collect();
        let (unsupported, offline) = match sides::unsupported_on_server(&hashes) {
            Ok(set) => (set, false),
            Err(Error::Cancelled) => return Err(Error::Cancelled),
            Err(_) => (HashSet::new(), true),
        };
        let enabled = infos.into_iter().filter(|i| i.enabled).collect();
        Ok(Draft {
            name: name.clone(),
            staging: staging.clone(),
            dest: dest.clone(),
            verdicts: sides::classify(enabled, &unsupported),
            offline,
            label: client.label(),
        })
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// 新服务端的内存上限：按 Mod 多少给，不超过电脑的三分之一。
fn default_heap(mods: usize, total_mb: Option<u32>) -> u32 {
    let want = match mods {
        0..=20 => 2,
        21..=80 => 4,
        81..=160 => 5,
        _ => 6,
    };
    let limit = total_mb.unwrap_or(16 * 1024) / 1024 / 3;
    want.min(limit.max(2)) * 1024
}

fn copy_client(from: &Path, to: &Path, sink: &Sink) -> Result<()> {
    let mut files = Vec::new();
    collect(&from.join("mods"), Path::new("mods"), &mut files)?;
    for entry in std::fs::read_dir(from).map_err(|e| io(from, e))?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if entry.file_type().is_ok_and(|t| t.is_dir()) && !skipped(&name) {
            collect(&entry.path(), Path::new(&name), &mut files)?;
        }
    }
    let total = files.len() as u64;
    for (i, (source, relative)) in files.into_iter().enumerate() {
        crate::cancel::check()?;
        let dest = to.join(&relative);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
        }
        std::fs::copy(&source, &dest).map_err(|e| io(&source, e))?;
        if i % 32 == 0 {
            (sink)(Progress {
                stage: "拷贝内容".into(),
                files_done: i as u64,
                files_total: total,
                ..Default::default()
            });
        }
    }
    Ok(())
}

fn collect(dir: &Path, relative: &Path, out: &mut Vec<(PathBuf, PathBuf)>) -> Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(io(dir, e)),
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let inner = relative.join(entry.file_name());
        // 链接不跟，免得绕圈或拷到外面的东西。
        if kind.is_dir() {
            collect(&entry.path(), &inner, out)?;
        } else if kind.is_file() {
            out.push((entry.path(), inner));
        }
    }
    Ok(())
}

impl Draft {
    /// 按决定停用 Mod（改名），然后放到正式位置。还没决定的当保留。
    pub fn finish(&self) -> Result<PathBuf> {
        for v in self.verdicts.iter().filter(|v| v.pick == Pick::Disable) {
            let on = self.staging.join("mods").join(&v.info.file);
            let off = self
                .staging
                .join("mods")
                .join(format!("{}.disabled", v.info.file));
            if on.is_file() {
                std::fs::rename(&on, &off).map_err(|e| io(&on, e))?;
            }
        }
        std::fs::rename(&self.staging, &self.dest).map_err(|e| io(&self.dest, e))?;
        Ok(self.dest.clone())
    }

    pub fn discard(&self) {
        let _ = std::fs::remove_dir_all(&self.staging);
    }
}

/// 试开服的结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Trial {
    Ok,
    /// 这些 Mod 因为用了客户端的类开不起来：（文件名，名字）。
    Client(Vec<(String, String)>),
    Failed(String),
}

/// 试着开一次服，开起来就正常停掉。EULA 要先同意。
pub fn trial(
    data: &Data,
    dir: &Path,
    chosen: Option<&Path>,
    on_line: &dyn Fn(&str),
) -> Result<Trial> {
    let runtime = detect::detect(dir).ok_or_else(|| Error::Plain("找不到服务端".into()))?;
    let javas = java::find_all(&data.root());
    let java = detect::choose_java(dir, &runtime, chosen, &javas)?;
    let cmd = detect::command(dir, &runtime, &java);
    let token = crate::cancel::current();
    let start = std::time::SystemTime::now();
    let (ready, mut text) = daemon::trial(
        cmd,
        Duration::from_secs(15 * 60),
        &|| token.is_cancelled(),
        on_line,
    )?;
    if ready {
        return Ok(Trial::Ok);
    }
    // 控制台里常常只有一句“看崩溃报告”。
    let report = new_crash_report(dir, start).unwrap_or_default();
    text.push('\n');
    text.push_str(&report);
    let culprits = console::client_class_culprits(&text);
    if !culprits.is_empty() {
        let infos = sides::scan(&dir.join("mods"), &crate::progress::noop())?;
        let found: Vec<(String, String)> = infos
            .into_iter()
            .filter(|i| i.enabled && i.ids.iter().any(|id| culprits.contains(id)))
            .map(|i| (i.file, i.name))
            .collect();
        if !found.is_empty() {
            return Ok(Trial::Client(found));
        }
    }
    let failures: Vec<String> = console::mod_failures(&report)
        .into_iter()
        .take(3)
        .map(|(id, why)| format!("{id}：{why}"))
        .collect();
    let why = (!failures.is_empty())
        .then(|| failures.join("；"))
        .or_else(|| crate::launch::diagnose(&text))
        .or_else(|| {
            text.lines()
                .rev()
                .find(|l| console::level(l) == console::Level::Error && !l.starts_with('\t'))
                .map(|l| console::message(l).unwrap_or(l).chars().take(200).collect())
        })
        .unwrap_or_else(|| "没能开起来".into());
    Ok(Trial::Failed(why))
}

fn new_crash_report(dir: &Path, since: std::time::SystemTime) -> Option<String> {
    let newest = std::fs::read_dir(dir.join("crash-reports"))
        .ok()?
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(at, _)| *at >= since)
        .max()?;
    let bytes = std::fs::read(newest.1).ok()?;
    Some(String::from_utf8_lossy(&bytes).to_string())
}

/// 停用一个 Mod（改名）。
pub fn disable(dir: &Path, file: &str) -> Result<()> {
    if file.contains(['/', '\\']) || !file.ends_with(".jar") {
        return Err(Error::Plain("文件名无效".into()));
    }
    let on = dir.join("mods").join(file);
    let off = dir.join("mods").join(format!("{file}.disabled"));
    std::fs::rename(&on, &off).map_err(|e| io(&on, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::noop;
    use crate::server::test_dir;
    use std::io::Write;

    #[test]
    fn identifies_what_was_dropped() {
        let base = test_dir("identify");
        let srv = base.join("outer/srv");
        let lib = srv.join("libraries/net/neoforged/neoforge/21.1.209");
        std::fs::create_dir_all(&lib).unwrap();
        for f in ["unix_args.txt", "win_args.txt"] {
            std::fs::write(lib.join(f), "--fml.mcVersion 1.21.1").unwrap();
        }
        let is_server = |s: Source| matches!(s, Source::Server(p) if p.ends_with("srv"));
        assert!(is_server(identify(&srv).unwrap()));
        assert!(
            is_server(identify(&base.join("outer")).unwrap()),
            "多套一层也认"
        );

        let mc = base.join(".minecraft");
        for (name, id) in [("a", "neoforge-21.1.209"), ("b", "x")] {
            let dir = mc.join("versions").join(name);
            std::fs::create_dir_all(dir.join("mods")).unwrap();
            std::fs::write(
                dir.join(format!("{name}.json")),
                format!(r#"{{"id":"{name}","mainClass":"m","cairn":{{"mc":"1.21.1","loader":"neoforge","loader_version":"21.1.209","profile":"{id}"}}}}"#),
            )
            .unwrap();
        }
        match identify(&mc).unwrap() {
            Source::Choose(list) => {
                assert_eq!(list.len(), 2);
                assert!(list[0].path.ends_with("versions/a"));
            }
            other => panic!("{other:?}"),
        }
        let prism = base.join("prism");
        std::fs::create_dir_all(prism.join("minecraft")).unwrap();
        std::fs::write(
            prism.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.20.1"},{"uid":"net.minecraftforge","version":"47.4.12"}]}"#,
        )
        .unwrap();
        match identify(&prism).unwrap() {
            Source::Client(c) => assert_eq!(c.label(), "1.20.1 · Forge 47.4.12"),
            other => panic!("{other:?}"),
        }
        let empty = base.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(identify(&empty).is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn client_only_folders_are_not_copied() {
        let base = test_dir("copy");
        let from = base.join("client");
        for f in [
            "mods/a.jar",
            "config/a.toml",
            "kubejs/server_scripts/a.js",
            "saves/w/level.dat",
            "screenshots/a.png",
            "shaderpacks/a.zip",
            ".cache/x",
            "XaeroWorldMap/x",
        ] {
            let p = from.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        std::fs::write(from.join("options.txt"), "x").unwrap();
        let to = base.join("srv");
        copy_client(&from, &to, &noop()).unwrap();
        let mut top: Vec<String> = std::fs::read_dir(&to)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        top.sort();
        assert_eq!(top, ["config", "kubejs", "mods"]);
        assert!(from.join("saves/w/level.dat").is_file());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn finishing_renames_disabled_mods() {
        let base = test_dir("finish");
        let staging = base.join(".new");
        std::fs::create_dir_all(staging.join("mods")).unwrap();
        let verdict = |file: &str, pick| Verdict {
            info: sides::Info {
                file: file.into(),
                ..Default::default()
            },
            pick,
            reason: sides::Reason::None,
        };
        for f in ["a.jar", "b.jar"] {
            std::fs::write(staging.join("mods").join(f), "x").unwrap();
        }
        let draft = Draft {
            name: "n".into(),
            staging,
            dest: base.join("n"),
            verdicts: vec![verdict("a.jar", Pick::Disable), verdict("b.jar", Pick::Ask)],
            offline: false,
            label: String::new(),
        };
        let dir = draft.finish().unwrap();
        assert!(dir.join("mods/a.jar.disabled").is_file());
        assert!(dir.join("mods/b.jar").is_file());
        assert!(disable(&dir, "../x.jar").is_err());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn packs_for_servers_skip_client_files() {
        let base = test_dir("pack");
        let path = base.join("p.mrpack");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        for (name, text) in [
            (
                "modrinth.index.json",
                r#"{"formatVersion":1,"game":"minecraft","versionId":"1","name":"包","files":[{"path":"mods/c.jar","hashes":{},"env":{"client":"required","server":"unsupported"},"downloads":["https://invalid.invalid/c.jar"]}],"dependencies":{"minecraft":"1.21.1","neoforge":"21.1.209"}}"#,
            ),
            ("overrides/config/a.toml", "common"),
            ("server-overrides/config/a.toml", "server"),
            ("client-overrides/config/b.toml", "client"),
        ] {
            zip.start_file(name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        match identify(&path).unwrap() {
            Source::Pack(c) => assert_eq!(c.label(), "1.21.1 · NeoForge 21.1.209"),
            other => panic!("{other:?}"),
        }
        let dest = base.join("srv");
        std::fs::create_dir_all(&dest).unwrap();
        modpack::extract_for_server(
            &Root::new(base.join("root")),
            &path,
            &dest,
            "official",
            &noop(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(dest.join("config/a.toml")).unwrap(),
            "server"
        );
        assert!(!dest.join("config/b.toml").exists());
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn heap_fits_the_machine() {
        assert_eq!(default_heap(230, Some(15800)), 5 * 1024);
        assert_eq!(default_heap(0, Some(64 * 1024)), 2 * 1024);
        assert_eq!(default_heap(230, Some(4096)), 2 * 1024);
    }

    /// 联网装四种服务端并真的开一次。`CAIRN_LIVE_DIR=… cargo test live_runtimes -- --ignored`
    #[test]
    #[ignore]
    fn live_runtimes() {
        let base = PathBuf::from(std::env::var("CAIRN_LIVE_DIR").unwrap());
        let data = Data::new(base.join("data"));
        for (mc, loader, version) in [
            ("1.21.1", Loader::Vanilla, None),
            ("1.21.1", Loader::Fabric, Some("0.16.14")),
            ("1.21.1", Loader::NeoForge, Some("21.1.209")),
            ("1.20.1", Loader::Forge, Some("47.4.12")),
        ] {
            let dir = base.join(loader.label());
            let start = std::time::Instant::now();
            if detect::detect(&dir).is_none() {
                install_runtime(&data, &dir, mc, loader, version, "official", &noop()).unwrap();
            }
            let rt = detect::detect(&dir).unwrap();
            println!("{} 装好 {:.0?}", rt.label(), start.elapsed());
            std::fs::write(dir.join("eula.txt"), "eula=true\n").unwrap();
            std::fs::write(dir.join("server.properties"), "server-port=25597\n").unwrap();
            std::fs::write(dir.join("user_jvm_args.txt"), "-Xmx1500M\n").unwrap();
            let http = Http::new("official").unwrap();
            let need = detect::required_java(Some(mc));
            ensure_java(&data, need, &http, &noop()).unwrap();
            let start = std::time::Instant::now();
            let result = trial(&data, &dir, None, &|_| {}).unwrap();
            println!("  {result:?} {:.0?}", start.elapsed());
            assert_eq!(result, Trial::Ok);
            let names: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .flatten()
                .map(|e| e.file_name())
                .collect();
            println!("  {names:?}");
        }
    }
}
