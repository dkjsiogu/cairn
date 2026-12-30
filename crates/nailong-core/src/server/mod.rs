//! 服务器版的核心：认服务端、参数、玩家、Mod 分类、守护进程、快照和客户端转服务端。
//!
//! 接管的服务端原地使用，不搬文件。Cairn 自己的数据放在 [`Data`] 里，服务端文件夹里
//! 只会多一个 Mod 索引。

pub mod config;
pub mod console;
pub mod convert;
pub mod daemon;
pub mod detect;
pub mod players;
pub mod properties;
pub mod sides;
pub mod world;

use crate::error::{Error, Result};
use crate::paths::{Root, write_atomic, write_atomic_private};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub use detect::{Kind, Loader, Runtime};

/// 服务器版的数据目录。
#[derive(Debug, Clone)]
pub struct Data {
    dir: PathBuf,
}

/// 一台服务器在 Cairn 里的登记。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub dir: PathBuf,
    #[serde(default)]
    pub settings: Settings,
    /// 从列表里去掉了。留着登记，再拖回来时快照和设置都还在。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// 指定的 Java；空着自动选。
    pub java: Option<PathBuf>,
    /// 崩溃后自动重启。
    pub restart_on_crash: bool,
    /// 每隔多少分钟做一次快照；0 是不做。
    pub snapshot_minutes: u64,
    pub snapshot_keep: usize,
    /// 每天几点重启（分钟数），空着不重启。
    pub daily_restart: Option<u32>,
    /// 玩家用的公网地址，只用来复制。
    pub public_address: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            java: None,
            restart_on_crash: true,
            snapshot_minutes: 30,
            snapshot_keep: 48,
            daily_restart: None,
            public_address: String::new(),
        }
    }
}

impl Data {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        Self {
            dir: std::path::absolute(&dir).unwrap_or(dir),
        }
    }

    /// `CAIRN_SERVER_DATA` 优先；否则是系统的程序数据目录。
    pub fn default_dir() -> PathBuf {
        if let Some(dir) = std::env::var_os("CAIRN_SERVER_DATA") {
            return PathBuf::from(dir);
        }
        directories::BaseDirs::new()
            .map(|dirs| dirs.data_local_dir().join("cairn-server"))
            .unwrap_or_else(|| PathBuf::from("cairn-server"))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 下载的 Java、缓存放在这里，和启动器同样的结构。
    pub fn root(&self) -> Root {
        Root::new(self.dir.join("runtime"))
    }

    /// 新建的服务器默认放在哪。
    pub fn servers_dir(&self) -> PathBuf {
        self.dir.join("servers")
    }

    /// 一台服务器的状态目录：守护进程、快照、配置历史。
    pub fn state(&self, id: &str) -> PathBuf {
        self.dir.join("state").join(id)
    }

    fn registry(&self) -> PathBuf {
        self.dir.join("servers.json")
    }

    fn lock_path(&self) -> PathBuf {
        self.dir.join("servers.lock")
    }

    /// 登记的全部服务器。文件坏了要报错，不能当成空的再写回去。
    pub fn load(&self) -> Result<Vec<Server>> {
        let mut servers = self.load_all_unlocked()?;
        servers.retain(|s| !s.hidden);
        Ok(servers)
    }

    fn load_all_unlocked(&self) -> Result<Vec<Server>> {
        let path = self.registry();
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| crate::error::json(path, e)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(crate::error::io(path, e)),
        }
    }

    fn save_unlocked(&self, servers: &[Server]) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(servers)
            .map_err(|e| Error::Plain(format!("服务器列表序列化失败: {e}")))?;
        write_atomic_private(&self.registry(), &bytes)
    }

    #[cfg(all(test, unix))]
    fn save(&self, servers: &[Server]) -> Result<()> {
        crate::lock::with_file_lock(&self.lock_path(), || self.save_unlocked(servers))
    }

    pub fn get(&self, id: &str) -> Result<Server> {
        self.load()?
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| Error::Plain("找不到这台服务器".into()))
    }

    /// 接管一个服务端文件夹。已经登记过的直接返回。
    pub fn adopt(&self, dir: &Path, name: Option<&str>) -> Result<Server> {
        let dir = crate::paths::canonical(dir).map_err(|e| crate::error::io(dir, e))?;
        detect::detect(&dir).ok_or_else(|| Error::Plain("这个文件夹里没有能开的服务端".into()))?;
        crate::lock::with_file_lock(&self.lock_path(), || {
            let mut servers = self.load_all_unlocked()?;
            if let Some(found) = servers.iter_mut().find(|s| s.dir == dir) {
                found.hidden = false;
                let found = found.clone();
                self.save_unlocked(&servers)?;
                return Ok(found);
            }
            let name = name
                .map(str::to_string)
                .or_else(|| dir.file_name().map(|n| n.to_string_lossy().to_string()))
                .unwrap_or_else(|| "服务器".into());
            let server = Server {
                id: uuid::Uuid::new_v4().simple().to_string(),
                name,
                dir,
                settings: Settings::default(),
                hidden: false,
            };
            servers.push(server.clone());
            self.save_unlocked(&servers)?;
            Ok(server)
        })
    }

    pub fn update(&self, server: &Server) -> Result<()> {
        crate::lock::with_file_lock(&self.lock_path(), || {
            let mut servers = self.load_all_unlocked()?;
            let slot = servers
                .iter_mut()
                .find(|s| s.id == server.id)
                .ok_or_else(|| Error::Plain("找不到这台服务器".into()))?;
            *slot = server.clone();
            self.save_unlocked(&servers)
        })
    }

    /// 从列表里去掉，服务端文件夹和快照都不动。
    pub fn forget(&self, id: &str) -> Result<()> {
        crate::lock::with_file_lock(&self.lock_path(), || {
            let mut servers = self.load_all_unlocked()?;
            for server in servers.iter_mut().filter(|s| s.id == id) {
                server.hidden = true;
            }
            self.save_unlocked(&servers)
        })
    }
}

impl Server {
    pub fn properties_path(&self) -> PathBuf {
        self.dir.join("server.properties")
    }

    pub fn properties(&self) -> properties::Properties {
        properties::Properties::load(&self.properties_path())
    }

    /// 世界文件夹的名字（`level-name`）。写着路径的不认，按默认的 `world`。
    pub fn level_name(&self) -> String {
        let name = self.properties().get("level-name").unwrap_or_default();
        let mut parts = Path::new(&name).components();
        match (parts.next(), parts.next()) {
            (Some(std::path::Component::Normal(_)), None) => name,
            _ => "world".into(),
        }
    }

    pub fn world_dir(&self) -> PathBuf {
        self.dir.join(self.level_name())
    }

    pub fn port(&self) -> u16 {
        self.properties()
            .get("server-port")
            .and_then(|v| v.parse().ok())
            .unwrap_or(25565)
    }

    pub fn online_mode(&self) -> bool {
        self.properties().get("online-mode").as_deref() != Some("false")
    }

    pub fn eula(&self) -> bool {
        std::fs::read_to_string(self.dir.join("eula.txt")).is_ok_and(|text| {
            text.lines()
                .any(|l| l.trim().replace(' ', "").eq_ignore_ascii_case("eula=true"))
        })
    }

    /// 用户在界面上勾了同意才调用。
    pub fn accept_eula(&self) -> Result<()> {
        write_atomic(
            &self.dir.join("eula.txt"),
            b"# https://aka.ms/MinecraftEULA\neula=true\n",
        )
    }
}

/// 开服前要说清楚的事。
#[derive(Debug, Clone, PartialEq)]
pub struct Warning {
    pub title: String,
    pub detail: String,
    pub code: WarningCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarningCode {
    OfflineOps,
    RconPassword,
    PortBusy,
}

pub fn warnings(server: &Server, running: bool) -> Vec<Warning> {
    let props = server.properties();
    let mut out = Vec::new();
    let ops = players::ops(&server.dir).map(|v| v.len()).unwrap_or(0);
    if !server.online_mode() && props.get("white-list").as_deref() != Some("true") && ops > 0 {
        out.push(Warning {
            title: format!("离线模式没开白名单，有 {ops} 个 OP"),
            detail: "别人用 OP 的名字就能进来拿到权限".into(),
            code: WarningCode::OfflineOps,
        });
    }
    if props.get("enable-rcon").as_deref() == Some("true")
        && props
            .get("rcon.password")
            .unwrap_or_default()
            .chars()
            .count()
            < 10
    {
        out.push(Warning {
            title: "RCON 密码太短".into(),
            detail: "RCON 能执行所有命令".into(),
            code: WarningCode::RconPassword,
        });
    }
    if !running && std::net::TcpListener::bind(("0.0.0.0", server.port())).is_err() {
        out.push(Warning {
            title: format!("端口 {} 被占用", server.port()),
            detail: "可能已经有服务器在运行".into(),
            code: WarningCode::PortBusy,
        });
    }
    out
}

#[cfg(test)]
pub(crate) fn test_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "cairn-server-{tag}-{}",
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake(dir: &Path) {
        let lib = dir.join("libraries/net/minecraftforge/forge/1.20.1-47.4.12");
        std::fs::create_dir_all(&lib).unwrap();
        for f in ["unix_args.txt", "win_args.txt"] {
            std::fs::write(lib.join(f), "--fml.mcVersion 1.20.1").unwrap();
        }
    }

    #[test]
    fn adopting_keeps_files_and_is_idempotent() {
        let base = test_dir("adopt");
        let dir = base.join("srv");
        fake(&dir);
        let data = Data::new(base.join("data"));
        let a = data.adopt(&dir, None).unwrap();
        let b = data.adopt(&dir, Some("别的名字")).unwrap();
        assert_eq!(a, b);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "不往里写东西");
        data.forget(&a.id).unwrap();
        assert!(dir.is_dir());
        assert!(data.load().unwrap().is_empty());
        assert_eq!(
            data.adopt(&dir, None).unwrap().id,
            a.id,
            "拖回来还是原来那台"
        );
        assert!(data.adopt(&base, None).is_err());
        std::fs::write(data.registry(), "坏的").unwrap();
        assert!(data.adopt(&dir, None).is_err(), "坏的列表不能被覆盖");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn warns_when_anyone_can_log_in_as_op() {
        let base = test_dir("warn");
        let mut server = Server {
            hidden: false,
            id: "x".into(),
            name: "x".into(),
            dir: base.clone(),
            settings: Settings::default(),
        };
        std::fs::write(
            base.join("ops.json"),
            r#"[{"uuid":"u","name":"a","level":4,"bypassesPlayerLimit":false}]"#,
        )
        .unwrap();
        std::fs::write(
            base.join("server.properties"),
            "online-mode=false\nserver-port=0\n",
        )
        .unwrap();
        assert_eq!(warnings(&server, true)[0].code, WarningCode::OfflineOps);
        std::fs::write(
            base.join("server.properties"),
            "online-mode=false\nwhite-list=true\n",
        )
        .unwrap();
        assert!(warnings(&server, true).is_empty());
        std::fs::write(base.join("server.properties"), "level-name=../elsewhere\n").unwrap();
        assert_eq!(server.level_name(), "world", "不跟着路径跑出去");
        server.name = "y".into();
        std::fs::remove_dir_all(base).unwrap();
    }
}
