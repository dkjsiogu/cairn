//! 认出一个文件夹里的服务端：版本、加载器、怎么开。

use crate::error::{Error, Result};
use crate::java::{self, JavaRuntime};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loader {
    Vanilla,
    Fabric,
    Forge,
    NeoForge,
    /// Paper、Spigot 之类：能开，不管插件。
    Other,
}

impl Loader {
    pub fn label(self) -> &'static str {
        match self {
            Self::Vanilla => "原版",
            Self::Fabric => "Fabric",
            Self::Forge => "Forge",
            Self::NeoForge => "NeoForge",
            Self::Other => "其他",
        }
    }

    /// 查 Mod 用的加载器。
    pub fn content(self) -> Option<crate::mods::Loader> {
        match self {
            Self::Fabric => Some(crate::mods::Loader::Fabric),
            Self::Forge => Some(crate::mods::Loader::Forge),
            Self::NeoForge => Some(crate::mods::Loader::NeoForge),
            Self::Vanilla | Self::Other => None,
        }
    }
}

/// 怎么开。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// Forge / NeoForge 1.17 起：参数文件（相对服务端文件夹）。
    Args(PathBuf),
    /// `java -jar`。
    Jar(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runtime {
    pub loader: Loader,
    pub mc: Option<String>,
    pub loader_version: Option<String>,
    pub kind: Kind,
}

impl Runtime {
    pub fn label(&self) -> String {
        let mc = self.mc.as_deref().unwrap_or("未知版本");
        match &self.loader_version {
            Some(v) => format!("{mc} · {} {v}", self.loader.label()),
            None => format!("{mc} · {}", self.loader.label()),
        }
    }
}

pub fn detect(dir: &Path) -> Option<Runtime> {
    args_runtime(dir).or_else(|| jar_runtime(dir))
}

fn args_runtime(dir: &Path) -> Option<Runtime> {
    let file = if cfg!(windows) {
        "win_args.txt"
    } else {
        "unix_args.txt"
    };
    let places = [
        ("libraries/net/neoforged/neoforge", Loader::NeoForge),
        ("libraries/net/neoforged/forge", Loader::NeoForge),
        ("libraries/net/minecraftforge/forge", Loader::Forge),
    ];
    for (place, loader) in places {
        let mut versions: Vec<String> = std::fs::read_dir(dir.join(place))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join(file).is_file())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        // 升级过的文件夹会有好几个：先信启动脚本里写的，再取最新的。
        versions.sort_by_key(|v| numbers(v));
        let script = script_text(dir);
        let picked = versions
            .iter()
            .find(|v| script.contains(&format!("/{v}/")))
            .or(versions.last())
            .cloned();
        let Some(version) = picked else { continue };
        let args = Path::new(place).join(&version).join(file);
        let text = std::fs::read_to_string(dir.join(&args)).unwrap_or_default();
        let mc = word_after(&text, "--fml.mcVersion")
            .or_else(|| version.split_once('-').map(|(mc, _)| mc.to_string()));
        let loader_version = match (&mc, version.split_once('-')) {
            (Some(mc), Some((head, rest))) if head == mc => rest.to_string(),
            _ => version.clone(),
        };
        return Some(Runtime {
            loader,
            mc,
            loader_version: Some(loader_version),
            kind: Kind::Args(args),
        });
    }
    None
}

fn numbers(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|p| p.parse().ok())
        .collect()
}

fn word_after(text: &str, key: &str) -> Option<String> {
    let mut words = text.split_whitespace();
    words.find(|w| *w == key)?;
    words.next().map(str::to_string)
}

fn script_text(dir: &Path) -> String {
    ["run.sh", "run.bat", "start.sh", "start.bat"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(dir.join(f)).ok())
        .collect::<Vec<_>>()
        .join("\n")
        .replace('\\', "/")
}

fn jar_runtime(dir: &Path) -> Option<Runtime> {
    let mut jars: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jar") && p.is_file())
        .filter(|p| {
            let name = file_name(p).to_ascii_lowercase();
            !name.contains("installer")
        })
        .collect();
    jars.sort();
    let mut best: Option<(u8, Runtime)> = None;
    for jar in jars {
        let Some((rank, runtime)) = inspect_jar(dir, &jar) else {
            continue;
        };
        if best.as_ref().is_none_or(|(r, _)| rank < *r) {
            best = Some((rank, runtime));
        }
    }
    best.map(|(_, r)| r)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// 数字越小越像要开的那个：Fabric、旧 Forge 的启动 jar 旁边常常还有一个原版 jar。
fn inspect_jar(dir: &Path, jar: &Path) -> Option<(u8, Runtime)> {
    let name = file_name(jar);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(jar).ok()?).ok()?;
    let manifest = read(&mut zip, "META-INF/MANIFEST.MF").unwrap_or_default();
    let main = manifest
        .lines()
        .find_map(|l| l.strip_prefix("Main-Class:"))
        .map(|m| m.trim().to_string())?;
    let kind = Kind::Jar(PathBuf::from(&name));
    let version = read(&mut zip, "version.json")
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| Some(v.get("id")?.as_str()?.to_string()));
    if main.starts_with("net.fabricmc.") {
        let props = read(&mut zip, "install.properties").unwrap_or_default();
        let value = |key: &str| {
            props
                .lines()
                .find_map(|l| l.strip_prefix(key)?.strip_prefix('='))
                .map(|v| v.trim().to_string())
        };
        let mc = value("game-version").or_else(|| vanilla_version(dir));
        return Some((
            0,
            Runtime {
                loader: Loader::Fabric,
                mc,
                loader_version: value("fabric-loader-version"),
                kind,
            },
        ));
    }
    if main.starts_with("net.minecraftforge.")
        && let Some(rest) = name
            .strip_prefix("forge-")
            .and_then(|n| n.strip_suffix(".jar"))
    {
        let rest = rest.trim_end_matches("-universal");
        let (mc, version) = rest.split_once('-')?;
        return Some((
            1,
            Runtime {
                loader: Loader::Forge,
                mc: Some(mc.into()),
                loader_version: Some(version.into()),
                kind,
            },
        ));
    }
    let vanilla = main == "net.minecraft.bundler.Main"
        || main == "net.minecraft.server.MinecraftServer"
        || main == "net.minecraft.server.Main";
    if vanilla {
        return Some((
            3,
            Runtime {
                loader: Loader::Vanilla,
                mc: version.or_else(|| {
                    name.strip_prefix("minecraft_server.")
                        .and_then(|n| n.strip_suffix(".jar"))
                        .map(str::to_string)
                }),
                loader_version: None,
                kind,
            },
        ));
    }
    let lower = name.to_ascii_lowercase();
    let known = [
        "paper", "purpur", "spigot", "folia", "mohist", "arclight", "server", "quilt",
    ];
    known.iter().any(|k| lower.contains(k)).then_some({
        (
            2,
            Runtime {
                loader: Loader::Other,
                mc: version,
                loader_version: None,
                kind,
            },
        )
    })
}

fn vanilla_version(dir: &Path) -> Option<String> {
    let path = dir.join("server.jar");
    let mut zip = zip::ZipArchive::new(std::fs::File::open(path).ok()?).ok()?;
    let value: serde_json::Value = serde_json::from_str(&read(&mut zip, "version.json")?).ok()?;
    Some(value.get("id")?.as_str()?.to_string())
}

fn read(zip: &mut zip::ZipArchive<std::fs::File>, name: &str) -> Option<String> {
    use std::io::Read;
    let mut text = String::new();
    zip.by_name(name)
        .ok()?
        .take(1024 * 1024)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// 这个版本要的 Java。版本号认不出时按 17。
pub fn required_java(mc: Option<&str>) -> u32 {
    let parts = numbers(mc.unwrap_or_default());
    match parts.as_slice() {
        [1, minor, rest @ ..] => match (*minor, rest.first().copied().unwrap_or(0)) {
            (0..=16, _) => 8,
            (17, _) => 16,
            (18..=19, _) => 17,
            (20, 0..=4) => 17,
            _ => 21,
        },
        [year, ..] if *year >= 26 => 25,
        _ => 17,
    }
}

/// 启动脚本里写死的 Java。
pub fn script_java(dir: &Path) -> Option<PathBuf> {
    let text = ["run.sh", "start.sh", "run.bat", "start.bat"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(dir.join(f)).ok())
        .collect::<Vec<_>>()
        .join("\n");
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#') && !l.to_ascii_lowercase().starts_with("rem "))
        .flat_map(|l| {
            let quoted = l
                .strip_prefix('"')
                .and_then(|r| r.split_once('"'))
                .map(|(p, _)| p.to_string());
            quoted
                .into_iter()
                .chain(l.split_whitespace().map(str::to_string))
        })
        .map(|w| PathBuf::from(w.trim_matches('"')))
        .find(|p| {
            let name = file_name(p).to_ascii_lowercase();
            (name == "java" || name == "java.exe") && p.is_absolute() && p.is_file()
        })
}

/// 选 Java：设置里指定的 → 启动脚本里写的 → 按版本自动选。
pub fn choose_java(
    dir: &Path,
    runtime: &Runtime,
    chosen: Option<&Path>,
    all: &[JavaRuntime],
) -> Result<JavaRuntime> {
    let required = required_java(runtime.mc.as_deref());
    if let Some(path) = chosen {
        let java = java::probe(path)
            .map_err(|_| Error::Plain(format!("找不到指定的 Java：{}", path.display())))?;
        if java.major < required {
            return Err(Error::Plain(format!(
                "指定的 Java {} 太旧，需要 {required} 或更新",
                java.major
            )));
        }
        return Ok(java);
    }
    if let Some(java) = script_java(dir).and_then(|p| java::probe(&p).ok())
        && java.major >= required
    {
        return Ok(java);
    }
    // 旧版本只能用 Java 8 那一档，太新的开不起来。
    let fits: Vec<JavaRuntime> = all
        .iter()
        .filter(|j| required > 8 || j.major == 8)
        .cloned()
        .collect();
    java::select(required, &fits)
}

/// 开服的命令。内存和 JVM 参数在 `user_jvm_args.txt` 里。
pub fn command(dir: &Path, runtime: &Runtime, java: &JavaRuntime) -> std::process::Command {
    let mut cmd = std::process::Command::new(&java.path);
    cmd.current_dir(dir);
    let user_args = dir.join("user_jvm_args.txt");
    if user_args.is_file() {
        if java.major >= 9 {
            cmd.arg("@user_jvm_args.txt");
        } else {
            cmd.args(jvm_args(&user_args));
        }
    }
    match &runtime.kind {
        Kind::Args(file) => {
            cmd.arg(format!("@{}", file.to_string_lossy().replace('\\', "/")));
        }
        Kind::Jar(jar) => {
            cmd.arg("-jar").arg(jar);
        }
    }
    cmd.arg("nogui");
    for name in ["_JAVA_OPTIONS", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS"] {
        cmd.env_remove(name);
    }
    crate::paths::no_window(&mut cmd);
    cmd
}

/// `user_jvm_args.txt` 里的参数（去掉注释）。
pub fn jvm_args(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .flat_map(crate::tuning::split_args)
        .collect()
}

/// 最大堆（MB）。
pub fn heap_mb(dir: &Path) -> Option<u32> {
    jvm_args(&dir.join("user_jvm_args.txt"))
        .iter()
        .rev()
        .find_map(|a| parse_size(a.strip_prefix("-Xmx")?))
}

fn parse_size(text: &str) -> Option<u32> {
    let split = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let n: u64 = text[..split].parse().ok()?;
    let mb = match text[split..].to_ascii_lowercase().as_str() {
        "g" => n.checked_mul(1024)?,
        "m" => n,
        "k" => n / 1024,
        "" => n / 1024 / 1024,
        _ => return None,
    };
    u32::try_from(mb).ok()
}

/// 改最大堆：别的参数和注释都不动。`-Xms` 大于新值时跟着改小，不然开不起来。
pub fn set_heap(dir: &Path, mb: u32) -> Result<()> {
    let path = dir.join("user_jvm_args.txt");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(crate::error::io(&path, e)),
    };
    let mut found = false;
    let mut lines: Vec<String> = Vec::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            lines.push(line.to_string());
            continue;
        }
        let words: Vec<String> = line
            .split(' ')
            .map(|word| {
                if word.starts_with("-Xmx") {
                    found = true;
                    format!("-Xmx{mb}M")
                } else if let Some(size) = word.strip_prefix("-Xms").and_then(parse_size) {
                    format!("-Xms{}M", size.min(mb))
                } else {
                    word.to_string()
                }
            })
            .collect();
        lines.push(words.join(" "));
    }
    if !found {
        lines.push(format!("-Xmx{mb}M"));
    }
    crate::paths::write_atomic(&path, (lines.join("\n") + "\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::test_dir;

    #[test]
    fn forge_args_files_follow_the_script() {
        let dir = test_dir("detect");
        for v in ["1.20.1-47.4.12", "1.20.1-47.10.1"] {
            let lib = dir.join("libraries/net/minecraftforge/forge").join(v);
            std::fs::create_dir_all(&lib).unwrap();
            for f in ["unix_args.txt", "win_args.txt"] {
                std::fs::write(lib.join(f), "-p x\n--fml.mcVersion 1.20.1\n").unwrap();
            }
        }
        let r = detect(&dir).unwrap();
        assert_eq!(
            r.loader_version.as_deref(),
            Some("47.10.1"),
            "没脚本取最新的"
        );
        std::fs::write(
            dir.join("run.sh"),
            "#!/bin/sh\n/no/such/java @user_jvm_args.txt @libraries/net/minecraftforge/forge/1.20.1-47.4.12/unix_args.txt \"$@\"\n",
        )
        .unwrap();
        let r = detect(&dir).unwrap();
        assert_eq!(r.loader, Loader::Forge);
        assert_eq!(r.label(), "1.20.1 · Forge 47.4.12");
        assert_eq!(script_java(&dir), None, "不存在的 Java 不算");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn java_per_version() {
        for (mc, want) in [
            ("1.7.10", 8),
            ("1.16.5", 8),
            ("1.17.1", 16),
            ("1.18.2", 17),
            ("1.20.1", 17),
            ("1.20.4", 17),
            ("1.20.6", 21),
            ("1.21.1", 21),
            ("26.3", 25),
        ] {
            assert_eq!(required_java(Some(mc)), want, "{mc}");
        }
    }

    #[test]
    fn heap_is_changed_without_touching_the_rest() {
        let dir = test_dir("heap");
        let path = dir.join("user_jvm_args.txt");
        std::fs::write(&path, "# -Xmx4G\n-Xms4G -Xmx4G\n\n# 调优\n-XX:+UseG1GC\n").unwrap();
        assert_eq!(heap_mb(&dir), Some(4096));
        set_heap(&dir, 3072).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# -Xmx4G\n-Xms3072M -Xmx3072M\n\n# 调优\n-XX:+UseG1GC\n"
        );
        std::fs::remove_file(&path).unwrap();
        set_heap(&dir, 2048).unwrap();
        assert_eq!(heap_mb(&dir), Some(2048));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
