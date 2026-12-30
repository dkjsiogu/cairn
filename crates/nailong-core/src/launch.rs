use crate::error::{Error, Result, io};
use crate::java;
use crate::manifest::{self, Argument, Context, Resolved, StringOrList};
use crate::paths::Root;
use crate::tuning::{self, GcChoice, Machine, Workload};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// 多开会话的唯一标识。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Hash, Serialize, Deserialize)]
pub struct SessionId(pub u64);

/// 规范化后的账户身份键：用于多开时精确判定同号 / 异号。
#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub enum AccountKey {
    Microsoft { uuid: String },
    External { api: String, uuid: String },
    Offline { folded_name: String },
}

impl AccountKey {
    pub fn offline(name: &str) -> Self {
        Self::Offline {
            folded_name: name.trim().to_lowercase(),
        }
    }

    pub fn from_account(account: &crate::accounts::Account) -> Self {
        match &account.login {
            crate::accounts::Login::Microsoft { .. } => Self::Microsoft {
                uuid: normalize_uuid(&account.uuid),
            },
            crate::accounts::Login::External { api, .. } => Self::External {
                api: normalize_api(api),
                uuid: normalize_uuid(&account.uuid),
            },
            crate::accounts::Login::Offline => Self::offline(&account.name),
        }
    }

    pub fn from_identity(identity: &crate::accounts::Identity) -> Self {
        match (&identity.external, identity.user_type) {
            (Some(ext), _) => Self::External {
                api: normalize_api(&ext.api),
                uuid: normalize_uuid(&identity.uuid),
            },
            (None, "legacy") => Self::offline(&identity.name),
            (None, _) => Self::Microsoft {
                uuid: normalize_uuid(&identity.uuid),
            },
        }
    }
}

fn normalize_uuid(raw: &str) -> String {
    raw.trim().replace('-', "").to_lowercase()
}

fn normalize_api(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

#[derive(Debug, Clone)]
pub struct LaunchOptions {
    pub username: String,
    pub uuid: Option<String>,
    /// Microsoft account access token; None keeps the offline placeholder `0`.
    pub access_token: Option<String>,
    pub xuid: Option<String>,
    pub client_id: Option<String>,
    /// 最大堆，MB；None 时按电脑配置和 Mod 数量自动算。
    pub memory_mb: Option<u32>,
    pub min_memory_mb: Option<u32>,
    pub gc: GcChoice,
    /// 用户自己的 JVM 参数，和自动参数冲突时以它为准。
    pub jvm_args: Vec<String>,
    pub width: u32,
    pub height: u32,
    pub demo: bool,
    pub game_dir: Option<PathBuf>,
    /// 指定用哪个 Java；None 时按版本要求自动选。
    pub java: Option<PathBuf>,
    pub dry_run: bool,
    pub print_plan: bool,
    /// `msa`（默认）、`mojang`（外置登录）或 `legacy`（离线）。
    pub user_type: Option<String>,
    /// 外置登录：启动时挂上 authlib-injector。
    pub injector: Option<Injector>,
    /// 截图时记下时间地点人物；None 就不管截图。
    pub shots: Option<crate::shots::Tag>,
    /// 启动后直接进一个世界或服务器；None 就停在主菜单。
    pub quick_play: Option<QuickPlay>,
    /// 自定义启动日志路径；优先于 `session_tag` 与默认单文件。
    pub log_path: Option<PathBuf>,
    /// 会话隔离标识：同时隔离启动日志、GC 日志与 run lease。
    pub session_tag: Option<String>,
    /// 会话 ID：用于截图归属与多开内存账本登记。
    pub session_id: Option<SessionId>,
    /// 已知目标世界文件夹名（供截图归属兜底，不覆盖日志中的 `context.level`）。
    pub world_hint: Option<String>,
    /// 其他运行中会话已预留的堆内存总量（MB）；单会话为 0。
    pub reserved_memory_mb: u32,
}

/// 启动后直接进哪里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickPlay {
    /// 存档的文件夹名。
    World(String),
    /// 服务器地址，可以带端口。
    Server(String),
}

/// 外置登录要交给 authlib-injector 的东西。
#[derive(Debug, Clone)]
pub struct Injector {
    pub jar: PathBuf,
    /// 认证服务器的接口地址。
    pub api: String,
    /// 接口根路径的元数据原文；有就预取给它，省得它自己再连一次。
    pub metadata: Option<String>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            username: "Player".into(),
            uuid: None,
            access_token: None,
            xuid: None,
            client_id: None,
            memory_mb: None,
            min_memory_mb: None,
            gc: GcChoice::Auto,
            jvm_args: Vec::new(),
            width: 1280,
            height: 720,
            demo: false,
            game_dir: None,
            java: None,
            dry_run: false,
            print_plan: false,
            user_type: None,
            injector: None,
            shots: None,
            quick_play: None,
            log_path: None,
            session_tag: None,
            session_id: None,
            world_hint: None,
            reserved_memory_mb: 0,
        }
    }
}

/// 准备好的启动命令：解析版本、选 Java、解压 natives、算好调参和全部参数，但还没启动。
#[derive(Debug, Clone)]
pub struct Prepared {
    pub version_id: String,
    pub java: java::JavaRuntime,
    pub main_class: String,
    pub classpath: Vec<PathBuf>,
    pub jvm: Vec<String>,
    pub game: Vec<String>,
    pub game_dir: PathBuf,
    pub client_jar: PathBuf,
    pub plan: tuning::Plan,
}

impl Prepared {
    /// 启动用的命令；标准输出和错误由调用方决定接到哪里。
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.java.path);
        cmd.args(&self.jvm)
            .arg("-cp")
            .arg(join_paths(&self.classpath))
            .arg(&self.main_class)
            .args(&self.game)
            .current_dir(&self.game_dir)
            .stdin(Stdio::null());
        if std::env::var_os("NAILONG_KEEP_JAVA_OPTIONS").is_none() {
            cmd.env_remove("_JAVA_OPTIONS");
            cmd.env_remove("JAVA_TOOL_OPTIONS");
            cmd.env_remove("JDK_JAVA_OPTIONS");
        }
        crate::paths::no_window(&mut cmd);
        cmd
    }

    /// 给人看的命令：每个参数一行，类路径只写数量，令牌打码。
    pub fn display_lines(&self) -> Vec<String> {
        let mut lines = vec![self.java.path.display().to_string()];
        lines.extend(self.jvm.iter().map(|a| redact(a)));
        lines.push(format!("-cp <{} 个文件>", self.classpath.len()));
        lines.push(self.main_class.clone());
        lines.extend(redact_game_args(&self.game));
        lines
    }

    /// 能直接粘贴到终端运行的完整命令（令牌打码，离线账户不受影响）。
    pub fn command_line(&self) -> String {
        let mut parts = vec![quote(&self.java.path.display().to_string())];
        parts.extend(self.jvm.iter().map(|a| quote(&redact(a))));
        parts.push("-cp".into());
        parts.push(quote(&join_paths(&self.classpath)));
        parts.push(quote(&self.main_class));
        parts.extend(redact_game_args(&self.game).iter().map(|a| quote(a)));
        parts.join(" ")
    }

    fn print(&self) {
        println!("\nJava: {}", self.java.path.display());
        println!("Classpath ({}):", self.classpath.len());
        for p in &self.classpath {
            println!("  {}", p.display());
        }
        println!("调参（{}）:", self.plan.headline());
        for step in &self.plan.steps {
            println!("  {step}");
        }
        println!("JVM:");
        for a in &self.jvm {
            println!("  {}", redact(a));
        }
        println!("Main: {}", self.main_class);
        println!("Game:");
        let mut i = 0;
        while i < self.game.len() {
            let a = &self.game[i];
            if a == "--accessToken" {
                println!("  --accessToken <redacted>");
                i += 2;
                continue;
            }
            println!("  {}", a);
            i += 1;
        }
        println!();
    }
}

/// 准备启动：解压 natives、建好游戏目录，返回完整命令。
pub fn prepare(root: &Root, profile: &str, opts: &LaunchOptions) -> Result<Prepared> {
    build(root, profile, opts, true, None).map(|(p, _, _)| p)
}

/// 只算出会用的命令，不碰磁盘：界面在启动前预览参数用。
pub fn preview(root: &Root, profile: &str, opts: &LaunchOptions) -> Result<Prepared> {
    build(root, profile, opts, false, None).map(|(p, _, _)| p)
}

/// 这个版本需要的 Java：最低大版本，以及官方运行时的组件名（版本文件里写了的话）。
pub fn java_requirement(root: &Root, profile: &str) -> Result<(u32, Option<String>)> {
    let resolved = manifest::resolve(root, profile, &Context::current())?;
    Ok((required_java(&resolved), resolved.java_component.clone()))
}

/// 这个版本需要的最低 Java 大版本。
pub fn required_java_for(root: &Root, profile: &str) -> Result<u32> {
    Ok(required_java(&manifest::resolve(
        root,
        profile,
        &Context::current(),
    )?))
}

/// 用户指定了 Java 就用它（版本不够时说清楚），否则按版本要求自动选。
pub fn choose_java(
    root: &Root,
    required: u32,
    chosen: Option<&std::path::Path>,
) -> Result<java::JavaRuntime> {
    match chosen {
        Some(path) => {
            let runtime = java::probe(path)
                .map_err(|_| Error::Launch(format!("找不到指定的 Java：{}", path.display())))?;
            if runtime.major < required {
                return Err(Error::Launch(format!(
                    "这个版本需要 Java {required} 或更新，指定的是 Java {}：{}",
                    runtime.major,
                    path.display()
                )));
            }
            Ok(runtime)
        }
        None => java::select(required, &java::find_all(root)),
    }
}

fn build(
    root: &Root,
    profile: &str,
    opts: &LaunchOptions,
    write: bool,
    reservation_id: Option<&str>,
) -> Result<(
    Prepared,
    Option<crate::lock::LeaseGuard>,
    Option<crate::tuning::ReservationGuard>,
)> {
    let mut ctx = Context::current();
    ctx.features.custom_resolution = true;
    ctx.features.demo = opts.demo;
    let resolved = manifest::resolve(root, profile, &ctx)?;
    // 1.20 起版本文件里有 quickPlay 参数，按规则打开；更老的版本连服务器用 --server。
    match &opts.quick_play {
        Some(QuickPlay::World(_)) => {
            ctx.features.quick_play_singleplayer =
                has_feature(&resolved.arguments.game, "is_quick_play_singleplayer");
        }
        Some(QuickPlay::Server(_)) => {
            ctx.features.quick_play_multiplayer =
                has_feature(&resolved.arguments.game, "is_quick_play_multiplayer");
        }
        None => {}
    }
    let required = required_java(&resolved);
    let java_rt = choose_java(root, required, opts.java.as_deref())?;
    if write {
        println!(
            "→ 版本 {}，使用 {}（需要 Java {required}）",
            resolved.id,
            java_rt.label()
        );
    }

    // 游戏目录就是版本文件夹（见 docs/design/27-version-folders.md）。
    let game_dir = opts
        .game_dir
        .clone()
        .unwrap_or_else(|| root.version_dir(profile));
    // 游戏以这个目录为工作目录启动，--gameDir 再给相对路径就会被解析两次。
    let game_dir = std::path::absolute(&game_dir).unwrap_or(game_dir);
    if write {
        std::fs::create_dir_all(&game_dir).map_err(|e| io(&game_dir, e))?;
    }
    let (plan, mem_guard) = if let Some(res_id) = reservation_id {
        let (p, g) =
            tuning_plan_and_reserve(root, profile, &java_rt, &resolved, &game_dir, opts, res_id)?;
        (p, Some(g))
    } else {
        (
            tuning_plan(root, profile, &java_rt, &resolved, &game_dir, opts),
            None,
        )
    };
    if write {
        println!("→ JVM {}", plan.headline());
        for warning in &plan.warnings {
            println!("  ! {warning}");
        }
    }

    let (natives, native_lease) = if write {
        prepare_natives(root, &resolved, &ctx)?
    } else {
        (preview_natives_dir(root, &resolved, &ctx), None)
    };
    let asset_id = resolved
        .asset_index
        .as_ref()
        .map(|a| a.id.clone())
        .unwrap_or_else(|| "legacy".into());
    let uuid = opts
        .uuid
        .clone()
        .unwrap_or_else(|| offline_uuid(&opts.username));
    let mut classpath = manifest::classpath(root, &resolved, &ctx);
    // 1.17+ 的 Forge/NeoForge 由 BootstrapLauncher/ModLauncher 自己发现
    // patched client jar 与 universal jar；如果 classpath 再带游戏 jar，
    // 会出现 minecraft / _1._21._1 / 两个 neoforge 模块冲突。
    if resolved.main_class.contains("bootstraplauncher")
        || resolved.main_class.contains("modlauncher")
    {
        classpath.retain(|p| p != &resolved.client_jar);
    }

    let mut vars = BTreeMap::new();
    let access_token = opts
        .access_token
        .clone()
        .filter(|token| !token.is_empty())
        .unwrap_or_else(|| "0".to_string());
    vars.insert("auth_player_name".to_string(), opts.username.clone());
    vars.insert("auth_uuid".to_string(), uuid.clone());
    vars.insert("auth_access_token".to_string(), access_token.clone());
    vars.insert(
        "auth_session".to_string(),
        format!("token:{access_token}:{uuid}"),
    );
    vars.insert(
        "clientid".to_string(),
        opts.client_id.clone().unwrap_or_default(),
    );
    vars.insert(
        "auth_xuid".to_string(),
        opts.xuid.clone().unwrap_or_default(),
    );
    vars.insert(
        "user_type".to_string(),
        opts.user_type.clone().unwrap_or_else(|| "msa".to_string()),
    );
    vars.insert("user_properties".to_string(), "{}".to_string());
    vars.insert("version_name".to_string(), resolved.id.clone());
    vars.insert("version_type".to_string(), "release".to_string());
    vars.insert("profile_name".to_string(), resolved.id.clone());
    vars.insert(
        "game_directory".to_string(),
        game_dir.to_string_lossy().to_string(),
    );
    vars.insert(
        "game_assets".to_string(),
        root.assets().to_string_lossy().to_string(),
    );
    vars.insert(
        "assets_root".to_string(),
        root.assets().to_string_lossy().to_string(),
    );
    vars.insert("assets_index_name".to_string(), asset_id);
    vars.insert(
        "natives_directory".to_string(),
        natives.to_string_lossy().to_string(),
    );
    vars.insert(
        "library_directory".to_string(),
        root.libraries().to_string_lossy().to_string(),
    );
    vars.insert(
        "classpath_separator".to_string(),
        if cfg!(windows) {
            ";".into()
        } else {
            ":".into()
        },
    );
    vars.insert("launcher_name".to_string(), "cairn".to_string());
    vars.insert(
        "launcher_version".to_string(),
        env!("CARGO_PKG_VERSION").to_string(),
    );
    vars.insert(
        "primary_jar".to_string(),
        resolved.client_jar.to_string_lossy().to_string(),
    );
    vars.insert(
        "primary_jar_name".to_string(),
        resolved
            .client_jar
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string(),
    );
    vars.insert("resolution_width".to_string(), opts.width.to_string());
    vars.insert("resolution_height".to_string(), opts.height.to_string());
    vars.insert("classpath".to_string(), join_paths(&classpath));
    vars.insert("quickPlayPath".into(), String::new());
    vars.insert(
        "quickPlaySingleplayer".into(),
        match &opts.quick_play {
            Some(QuickPlay::World(name)) => name.clone(),
            _ => String::new(),
        },
    );
    vars.insert(
        "quickPlayMultiplayer".into(),
        match &opts.quick_play {
            Some(QuickPlay::Server(address)) => address.clone(),
            _ => String::new(),
        },
    );
    vars.insert("quickPlayRealms".into(), String::new());

    let mut jvm = expand_args(&resolved.arguments.jvm, &ctx);
    // 去掉 manifest 里的 -cp/classpath，由我们统一追加
    remove_classpath_args(&mut jvm);
    // 老版本的版本文件（只有 minecraftArguments）不写这个，LWJGL2 会找不到 native 库。
    push_default(
        &mut jvm,
        "-Djava.library.path=",
        &format!("-Djava.library.path={}", natives.display()),
    );
    push_default(&mut jvm, "-Dfile.encoding=", "-Dfile.encoding=UTF-8");
    // Java 19 起标准输出另有编码设置，不写的话 Windows 上是系统编码，日志里的中文会乱。
    push_default(&mut jvm, "-Dstdout.encoding=", "-Dstdout.encoding=UTF-8");
    push_default(&mut jvm, "-Dstderr.encoding=", "-Dstderr.encoding=UTF-8");
    push_default(
        &mut jvm,
        "-Dlog4j2.formatMsgNoLookups=",
        "-Dlog4j2.formatMsgNoLookups=true",
    );
    push_default(
        &mut jvm,
        "-Dminecraft.launcher.brand=",
        "-Dminecraft.launcher.brand=cairn",
    );
    push_default(
        &mut jvm,
        "-Dminecraft.launcher.version=",
        &format!("-Dminecraft.launcher.version={}", env!("CARGO_PKG_VERSION")),
    );
    push_default(
        &mut jvm,
        "-Dminecraft.client.jar=",
        &format!("-Dminecraft.client.jar={}", resolved.client_jar.display()),
    );
    plan.apply(&mut jvm);
    // 每局都记下回收日志，退出后从里面学这个版本真正需要多少内存。
    if let Some(arg) = crate::learned::jvm_arg_for(&java_rt, opts.session_tag.as_deref()) {
        jvm.push(arg);
    }
    if let Some(logging) = &resolved.logging {
        let p = root.assets().join("log_configs").join(&logging.file.id);
        if p.exists() {
            let arg = logging.argument.replace("${path}", &p.to_string_lossy());
            push_default(&mut jvm, "-Dlog4j.configurationFile=", &arg);
        }
    }
    jvm = jvm.into_iter().map(|a| substitute(&a, &vars)).collect();
    // 外置登录：authlib-injector 要在最前面挂上，替游戏把认证请求转到皮肤站。
    if let Some(injector) = &opts.injector {
        let mut agent = vec![format!(
            "-javaagent:{}={}",
            injector.jar.display(),
            injector.api
        )];
        if let Some(metadata) = &injector.metadata {
            agent.push(format!(
                "-Dauthlibinjector.yggdrasil.prefetched={}",
                crate::yggdrasil::prefetched(metadata)
            ));
        }
        jvm.splice(0..0, agent);
    }

    let mut game = expand_args(&resolved.arguments.game, &ctx);
    if let Some(legacy) = &resolved.legacy_arguments {
        game.extend(legacy.split_whitespace().map(|s| s.to_string()));
    }
    if !game.iter().any(|a| a == "--username") {
        game.push("--username".into());
        game.push(opts.username.clone());
    }
    if !game.iter().any(|a| a == "--uuid") {
        game.push("--uuid".into());
        game.push(uuid.clone());
    }
    if !game.iter().any(|a| a == "--accessToken") {
        game.push("--accessToken".into());
        game.push(access_token.clone());
    }
    if !game.iter().any(|a| a == "--version") {
        game.push("--version".into());
        game.push(resolved.id.clone());
    }
    if !game.iter().any(|a| a == "--gameDir") {
        game.push("--gameDir".into());
        game.push(game_dir.to_string_lossy().to_string());
    }
    if !game.iter().any(|a| a == "--assetsDir") {
        game.push("--assetsDir".into());
        game.push(root.assets().to_string_lossy().to_string());
    }
    if opts.demo && !game.iter().any(|a| a == "--demo") {
        game.push("--demo".into());
    }
    if let Some(QuickPlay::Server(address)) = &opts.quick_play
        && !ctx.features.quick_play_multiplayer
        && !game.iter().any(|a| a == "--server")
    {
        let (host, port) = split_address(address);
        game.extend(["--server".into(), host, "--port".into(), port.to_string()]);
    }
    game = game.into_iter().map(|a| substitute(&a, &vars)).collect();

    Ok((
        Prepared {
            version_id: resolved.id.clone(),
            java: java_rt,
            main_class: resolved.main_class.clone(),
            classpath,
            jvm,
            game,
            game_dir,
            client_jar: resolved.client_jar.clone(),
            plan,
        },
        native_lease,
        mem_guard,
    ))
}

/// 启动游戏并等它退出，返回退出码。命令行用；界面用 [`start`]，能中途结束。
pub fn launch(root: &Root, profile: &str, opts: &LaunchOptions) -> Result<i32> {
    if opts.dry_run {
        prepare(root, profile, opts)?.print();
        return Ok(0);
    }
    start(root, profile, opts)?.wait()
}

/// 一个正在运行的游戏。[`Game::wait`] 等它退出，[`Game::handle`] 给别的线程一个能结束它的把手。
pub struct Game {
    pub version_id: String,
    pub game_dir: PathBuf,
    pub log: PathBuf,
    /// 本会话使用的 GC 日志相对路径（Java 8 / OpenJ9 为 None）。
    pub gc_log: Option<String>,
    root: Root,
    profile: String,
    session_tag: Option<String>,
    reservation_id: Option<String>,
    /// 当 `update_reservation_pid` 重试后仍失败时保留临时占位直至游戏退出，绝不让运行中 JVM 在账本里隐身。
    _mem_reservation: Option<crate::tuning::ReservationGuard>,
    _row_lease: Option<RowLease>,
    _native_lease: Option<crate::lock::LeaseGuard>,
    _log_lease: Option<crate::lock::LeaseGuard>,
    _gc_lease: Option<crate::lock::LeaseGuard>,
    plan: tuning::Plan,
    shared: Arc<Shared>,
    pumps: Vec<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
unsafe extern "C" {
    fn kill(pid: i32, sig: i32) -> i32;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn waitid(idtype: u32, id: u32, infop: *mut u64, options: i32) -> i32;
}
#[cfg(unix)]
const SIGTERM: i32 = 15;
#[cfg(unix)]
const SIGKILL: i32 = 9;

#[cfg(all(unix, not(target_os = "linux")))]
fn pgrp_alive(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    const EPERM: i32 = 1;
    // SAFETY: 探测子进程组是否仍有存活成员，不发送致命信号。
    let rc = unsafe { kill(-(pid as i32), 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
}

/// 非破坏性探测 leader 子进程是否已退出（`WNOWAIT` 绝不 reap zombie，保证退出前 PID/PGID 零复用）。
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn leader_exited_nwait(pid: u32) -> bool {
    if pid == 0 {
        return true;
    }
    const P_PID: u32 = 1;
    const WNOHANG: i32 = 1;
    const WEXITED: i32 = 4;
    #[cfg(target_os = "linux")]
    const WNOWAIT: i32 = 0x0100_0000;
    #[cfg(target_os = "macos")]
    const WNOWAIT: i32 = 0x20;
    let mut siginfo = [0u64; 16];
    // SAFETY: 128 字节 8 字节对齐零初始化缓冲区足以容纳 Linux/macOS 的 siginfo_t。
    let rc = unsafe {
        waitid(
            P_PID,
            pid,
            siginfo.as_mut_ptr(),
            WEXITED | WNOHANG | WNOWAIT,
        )
    };
    if rc != 0 {
        return true;
    }
    siginfo.iter().any(|&w| w != 0)
}

/// 在 leader 已成僵尸且尚未 reap 期间，判断同进程组是否还有其他非僵尸成员存活。
#[cfg(target_os = "linux")]
fn other_pgrp_member_alive(leader_pid: u32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            continue;
        };
        if pid == leader_pid {
            continue;
        }
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(after) = stat.rsplit_once(')').map(|(_, r)| r.trim_start()) else {
            continue;
        };
        let mut fields = after.split_whitespace();
        let state = fields.next().unwrap_or("");
        let _ppid = fields.next();
        let pgrp = fields.next().and_then(|s| s.parse::<u32>().ok());
        if state != "Z" && pgrp == Some(leader_pid) {
            return true;
        }
    }
    false
}

#[cfg(all(unix, not(target_os = "linux")))]
fn other_pgrp_member_alive(leader_pid: u32) -> bool {
    pgrp_alive(leader_pid)
}

/// Windows Job Object：绝不设置 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`！
/// 仅在显式调用 `Handle::stop()` 时终止整棵进程树，Drop 仅关闭句柄、不杀子进程。
#[cfg(windows)]
struct WinJob(*mut core::ffi::c_void);

#[cfg(windows)]
unsafe impl Send for WinJob {}
#[cfg(windows)]
unsafe impl Sync for WinJob {}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateJobObjectW(
        lp_job_attributes: *mut core::ffi::c_void,
        lp_name: *const u16,
    ) -> *mut core::ffi::c_void;
    fn AssignProcessToJobObject(
        h_job: *mut core::ffi::c_void,
        h_process: *mut core::ffi::c_void,
    ) -> i32;
    fn TerminateJobObject(h_job: *mut core::ffi::c_void, u_exit_code: u32) -> i32;
    fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
}

#[cfg(windows)]
impl WinJob {
    fn create_and_assign(child: &std::process::Child) -> Option<Self> {
        use std::os::windows::io::AsRawHandle;
        let handle = unsafe { CreateJobObjectW(std::ptr::null_mut(), std::ptr::null()) };
        if handle.is_null() {
            let err = std::io::Error::last_os_error();
            eprintln!("! 无法创建 Windows Job Object：{err}（停止时仅能结束主进程）");
            tracing::warn!(error = %err, "CreateJobObjectW failed");
            return None;
        }
        // 绝不调用 SetInformationJobObject 设置 KILL_ON_JOB_CLOSE，保持默认 LimitFlags=0。
        let ok = unsafe { AssignProcessToJobObject(handle, child.as_raw_handle()) };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            eprintln!("! 无法将游戏进程绑定到 Windows Job Object：{err}（停止时仅能结束主进程）");
            tracing::warn!(error = %err, "AssignProcessToJobObject failed");
            unsafe { CloseHandle(handle) };
            return None;
        }
        Some(Self(handle))
    }

    fn terminate(&self) {
        unsafe { TerminateJobObject(self.0, 1) };
    }
}

#[cfg(windows)]
impl Drop for WinJob {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

struct Shared {
    child: Mutex<std::process::Child>,
    pid: u32,
    /// 游戏窗口出来了：从输出里认。
    window: Arc<AtomicBool>,
    /// 子进程已经退出（`Game::wait` 退出前立即置为 true）。
    exited: Arc<AtomicBool>,
    /// 从游戏输出实时捕获的崩溃报告路径。
    crash_report: Arc<Mutex<Option<PathBuf>>>,
    stopping: AtomicBool,
    #[cfg(unix)]
    stop_at: Mutex<Option<std::time::Instant>>,
    #[cfg(windows)]
    job: Option<WinJob>,
}

/// 结束游戏用的把手，可以复制到别的线程。
#[derive(Clone)]
pub struct Handle(Arc<Shared>);

impl Handle {
    pub fn pid(&self) -> u32 {
        self.0.pid
    }

    /// 游戏窗口出来了没有。
    pub fn window_shown(&self) -> bool {
        self.0.window.load(Ordering::Relaxed)
    }

    /// 进程是否已经退出。
    pub fn exited(&self) -> bool {
        self.0.exited.load(Ordering::Acquire)
    }

    /// 若游戏输出中报告了崩溃报告路径，返回该路径。
    pub fn crash_report(&self) -> Option<PathBuf> {
        self.0.crash_report.lock().ok().and_then(|g| g.clone())
    }

    /// 已经按过结束。
    pub fn stopping(&self) -> bool {
        self.0.stopping.load(Ordering::Relaxed)
    }

    /// 结束游戏进程树：Unix 先给进程组发 SIGTERM，3 秒后仍在跑再发 SIGKILL；
    /// Windows 调用 `TerminateJobObject` 并兜底 `child.kill()`。没存盘的进度会丢。
    pub fn stop(&self) {
        if self.0.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        if self.0.exited.load(Ordering::Acquire) {
            return;
        }
        #[cfg(unix)]
        {
            let pid = self.0.pid;
            // 单所有权收敛：此处绝不调用 child.try_wait() reap，也不再 spawn 第二升级线程；
            // 由 Game::wait() 通过 waitid(WNOWAIT) 无破坏观察并在满 3s 时升级 SIGKILL 后统一 reap。
            if let Ok(_child) = self.0.child.lock() {
                if self.0.exited.load(Ordering::Acquire) {
                    return;
                }
                if let Ok(mut stop_at) = self.0.stop_at.lock() {
                    *stop_at = Some(std::time::Instant::now());
                }
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                let should_signal = !leader_exited_nwait(pid) || other_pgrp_member_alive(pid);
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                let should_signal = pgrp_alive(pid);
                if should_signal && pid > 0 && pid <= i32::MAX as u32 {
                    // SAFETY: spawn 时调用了 process_group(0)，且尚未由 Game::wait() reap，-pid 必属本子进程组。
                    unsafe { kill(-(pid as i32), SIGTERM) };
                }
            }
        }
        #[cfg(not(unix))]
        {
            let alive = self
                .0
                .child
                .lock()
                .map(|mut child| matches!(child.try_wait(), Ok(None)))
                .unwrap_or(false);
            if !alive {
                return;
            }
            #[cfg(windows)]
            {
                if let Some(job) = &self.0.job {
                    job.terminate();
                }
                if let Ok(mut child) = self.0.child.lock()
                    && matches!(child.try_wait(), Ok(None))
                {
                    let _ = child.kill();
                }
            }
            #[cfg(not(windows))]
            if let Ok(mut child) = self.0.child.lock() {
                let _ = child.kill();
            }
        }
    }
}

impl Game {
    pub fn handle(&self) -> Handle {
        Handle(self.shared.clone())
    }

    /// 等游戏退出，返回退出码；被结束或被信号杀掉时是 -1。退出后记下这局学到的内存。
    pub fn wait(self) -> Result<i32> {
        #[cfg(unix)]
        let mut sigkilled = false;
        let status = loop {
            let sleep_dur = {
                let mut child = self
                    .shared
                    .child
                    .lock()
                    .map_err(|_| Error::Launch("等待游戏失败".into()))?;
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if self.shared.stopping.load(Ordering::Acquire) {
                    let pid = self.shared.pid;
                    let leader_done = leader_exited_nwait(pid);
                    let others_alive = if leader_done {
                        other_pgrp_member_alive(pid)
                    } else {
                        true
                    };
                    if leader_done
                        && !others_alive
                        && let Some(status) = child
                            .try_wait()
                            .map_err(|e| Error::Launch(format!("等待游戏失败: {e}")))?
                    {
                        self.shared.exited.store(true, Ordering::Release);
                        break status;
                    }
                    let started = self
                        .shared
                        .stop_at
                        .lock()
                        .ok()
                        .map(|mut g| *g.get_or_insert_with(std::time::Instant::now))
                        .unwrap_or_else(std::time::Instant::now);
                    if started.elapsed() >= Duration::from_secs(3) {
                        if !sigkilled {
                            sigkilled = true;
                            if pid > 0 && pid <= i32::MAX as u32 {
                                // SAFETY: leader 尚未被 reap，PID 与 PGID 在内核 PID 表中 100% 不可复用。
                                unsafe { kill(-(pid as i32), SIGKILL) };
                            }
                            if !leader_done {
                                let _ = child.kill();
                            }
                        }
                        if (leader_done && !other_pgrp_member_alive(pid))
                            || started.elapsed() >= Duration::from_millis(3500)
                        {
                            let status = child
                                .wait()
                                .map_err(|e| Error::Launch(format!("等待游戏失败: {e}")))?;
                            self.shared.exited.store(true, Ordering::Release);
                            break status;
                        }
                    }
                    Duration::from_millis(25)
                } else if let Some(status) = child
                    .try_wait()
                    .map_err(|e| Error::Launch(format!("等待游戏失败: {e}")))?
                {
                    self.shared.exited.store(true, Ordering::Release);
                    break status;
                } else {
                    Duration::from_millis(100)
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                {
                    if let Some(status) = child
                        .try_wait()
                        .map_err(|e| Error::Launch(format!("等待游戏失败: {e}")))?
                    {
                        self.shared.exited.store(true, Ordering::Release);
                        break status;
                    }
                    Duration::from_millis(100)
                }
            };
            std::thread::sleep(sleep_dur);
        };
        // 所有退出路径（含正常退出）均对 pump 做 2s 有界回收：残留孙进程占住 stdout 时 detach，绝不卡死 wait()。
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        for pump in self.pumps {
            while !pump.is_finished() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if pump.is_finished() {
                let _ = pump.join();
            }
        }
        drop(self._log_lease);
        let code = status.code().unwrap_or(-1);
        if let Some(res_id) = &self.reservation_id {
            crate::tuning::release_memory_id(&self.root, res_id);
        }
        drop(self._mem_reservation);
        if let Some(session) = crate::learned::record_for(
            &self.root,
            &self.profile,
            &self.game_dir,
            self.session_tag.as_deref(),
            self.plan.heap_mb,
            self.plan.collector,
            code != 0,
        ) {
            match session.live_mb {
                Some(live) => println!(
                    "→ 这局存活数据最多 {}，下次「自动」内存按实测算",
                    tuning::gb(live)
                ),
                None => println!("→ 这局没有发生老年代回收，存活数据未知"),
            }
        }
        drop(self._gc_lease);
        drop(self._row_lease);
        drop(self._native_lease);
        if code == 0 {
            println!("✓ 游戏正常退出");
        } else {
            println!(
                "✗ 游戏异常退出（exit {code}），日志: {}",
                self.log.display()
            );
        }
        Ok(code)
    }
}

/// 先获取独立侧边共享锁，再以 `create_new` 创建会话日志文件；若发生锁竞争或撞名自动递增后缀。
fn open_locked_session_log(
    root: &Root,
    base: &Path,
) -> Result<(PathBuf, std::fs::File, Option<crate::lock::LeaseGuard>)> {
    if let Some(parent) = base.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    let stem = base
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "launch".into());
    let ext = base
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    for seq in 1..10_000 {
        let candidate = if seq == 1 {
            base.to_path_buf()
        } else {
            parent.join(format!("{stem}-{seq}{ext}"))
        };
        let Some(lease) =
            crate::lock::try_acquire_exclusive_lease(&log_lock_path(root, &candidate))?
        else {
            continue;
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file, Some(lease))),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io(&candidate, e)),
        }
    }
    Err(Error::Launch(format!(
        "无法创建独立启动日志：{}",
        base.display()
    )))
}

/// 在准备 GC 日志文件前强制取得该会话 GC 日志的侧边共享锁；若发生竞争自动追加后缀重试。
fn acquire_unique_session_gc(
    root: &Root,
    game_dir: &Path,
    base_tag: &str,
) -> Result<(String, Option<crate::lock::LeaseGuard>)> {
    for seq in 1..=8 {
        let tag = if seq == 1 {
            base_tag.to_string()
        } else {
            format!("{base_tag}-{seq}")
        };
        let abs = game_dir.join(crate::learned::gc_log_rel(Some(&tag)));
        if let Some(lease) =
            crate::lock::try_acquire_exclusive_lease(&crate::learned::gc_lock_path(root, &abs))?
        {
            return Ok((tag, Some(lease)));
        }
    }
    Err(Error::Launch("无法获取可用的会话 GC 日志锁，请重试".into()))
}

/// 启动游戏，不等它退出。核心强制持有规范外部目录共享读锁、日志侧边锁与 GC 侧边锁直至退出。
pub fn start(root: &Root, profile: &str, opts: &LaunchOptions) -> Result<Game> {
    let target_game_dir = opts
        .game_dir
        .clone()
        .unwrap_or_else(|| root.version_dir(profile));
    let target_game_dir = std::path::absolute(&target_game_dir).unwrap_or(target_game_dir);
    let row_lease = acquire_row_shared_leases(root, profile, &target_game_dir)?
        .ok_or_else(|| Error::Launch("这个版本正在修改文件，完成后再启动".into()))?;

    // 即便调用方（如 CLI）未传 session_tag，核心也强制生成唯一会话标识，绝不共写同一份日志或 GC 文件。
    let base_tag = opts.session_tag.clone().unwrap_or_else(|| {
        format!(
            "cli-{:x}-{}",
            std::process::id(),
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        )
    });
    let (effective_tag, mut gc_lease) =
        acquire_unique_session_gc(root, &target_game_dir, &base_tag)?;
    let mut effective_opts = opts.clone();
    effective_opts.session_tag = Some(effective_tag.clone());

    let reservation_id = match opts.session_id {
        Some(sid) => format!(
            "{}-{}-s{}",
            std::process::id(),
            uuid::Uuid::new_v4().simple(),
            sid.0
        ),
        None => format!(
            "{}-{}-cli",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ),
    };
    // 原子地在 memory-reservations.lock 下读取活跃预留、计算堆大小并写入临时预占位（失败自动 Drop 回滚）。
    let (prepared, native_lease, mem_guard) = build(
        root,
        profile,
        &effective_opts,
        true,
        Some(reservation_id.as_str()),
    )?;
    if opts.print_plan {
        prepared.print();
    }

    println!("→ 启动游戏…（日志会输出到终端）");
    let base_log = opts
        .log_path
        .clone()
        .unwrap_or_else(|| log_path_for_session(root, &prepared.version_id, &effective_tag));
    let (log_path, log_file, log_lease) = open_locked_session_log(root, &base_log)?;
    let log = Arc::new(Mutex::new(log_file));

    let gc_log = crate::learned::jvm_arg_for(&prepared.java, Some(&effective_tag))
        .map(|_| crate::learned::gc_log_rel(Some(&effective_tag)));
    if gc_log.is_some() {
        // 已持有 gc_lease 后才准备/清理 GC 日志，绝不在未持锁前截断或删除文件。
        crate::learned::prepare_for_root(root, &prepared.game_dir, Some(&effective_tag));
    } else {
        gc_lease = None;
    }
    let world_hint = opts.world_hint.clone().or_else(|| match &opts.quick_play {
        Some(QuickPlay::World(name)) => Some(name.clone()),
        _ => None,
    });
    let watcher = opts.shots.clone().map(|mut tag| {
        if tag.session_id.is_none() {
            tag.session_id = opts.session_id.map(|s| s.0);
        }
        if tag.world_hint.is_none() {
            tag.world_hint = world_hint.clone();
        }
        Arc::new(crate::shots::Watcher::new(root, &prepared.game_dir, tag))
    });
    let mut cmd = prepared.command();
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Launch(format!("无法启动 Java: {e}")))?;
    let pid = child.id();
    #[cfg(windows)]
    let job = WinJob::create_and_assign(&child);
    let (reservation_id, mem_reservation) = if let Some(guard) = mem_guard {
        let res = crate::tuning::update_reservation_pid(root, guard.reservation_id(), pid)
            .or_else(|_| crate::tuning::update_reservation_pid(root, guard.reservation_id(), pid));
        match res {
            Ok(()) => (Some(guard.disarm()), None),
            Err(e) => {
                eprintln!("! 更新内存预留 PID 失败，保留临时占位直至游戏退出：{e}");
                tracing::warn!(error = %e, "update_reservation_pid failed; keeping guard until game exit");
                (None, Some(guard))
            }
        }
    } else {
        (None, None)
    };
    let window = Arc::new(AtomicBool::new(false));
    let exited = Arc::new(AtomicBool::new(false));
    let crash_report = Arc::new(Mutex::new(None));
    let mut pumps = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let (log, watcher, window, crash_report) = (
            log.clone(),
            watcher.clone(),
            window.clone(),
            crash_report.clone(),
        );
        pumps.push(std::thread::spawn(move || {
            pump(stdout, log, watcher, window, Some(crash_report))
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let (window, crash_report) = (window.clone(), crash_report.clone());
        pumps.push(std::thread::spawn(move || {
            pump(stderr, log, watcher, window, Some(crash_report))
        }));
    }
    Ok(Game {
        version_id: prepared.version_id.clone(),
        game_dir: prepared.game_dir.clone(),
        log: log_path,
        gc_log,
        root: root.clone(),
        profile: profile.to_string(),
        session_tag: Some(effective_tag),
        reservation_id,
        _mem_reservation: mem_reservation,
        _row_lease: Some(row_lease),
        _native_lease: native_lease,
        _log_lease: log_lease,
        _gc_lease: gc_lease,
        plan: prepared.plan,
        shared: Arc::new(Shared {
            pid,
            child: Mutex::new(child),
            window,
            exited,
            crash_report,
            stopping: AtomicBool::new(false),
            #[cfg(unix)]
            stop_at: Mutex::new(None),
            #[cfg(windows)]
            job,
        }),
        pumps,
    })
}

/// 这个版本能不能启动后直接进世界（1.20 起）。连服务器所有版本都行。
pub fn can_quick_play_world(root: &Root, profile: &str) -> bool {
    manifest::resolve(root, profile, &Context::current())
        .map(|resolved| has_feature(&resolved.arguments.game, "is_quick_play_singleplayer"))
        .unwrap_or(false)
}

/// 版本文件的参数里有没有按这个特性开关的条目。
fn has_feature(args: &[Argument], feature: &str) -> bool {
    args.iter().any(|arg| match arg {
        Argument::Ruled { rules, .. } => rules.iter().any(|rule| {
            rule.features
                .as_ref()
                .is_some_and(|features| features.contains_key(feature))
        }),
        Argument::Plain(_) => false,
    })
}

/// `host:port` 拆开；没写端口就是 25565。`[::1]:25565` 这种 IPv6 写法也认。
fn split_address(address: &str) -> (String, u16) {
    let address = address.trim();
    if let Some(rest) = address.strip_prefix('[')
        && let Some((host, tail)) = rest.split_once(']')
    {
        let port = tail.strip_prefix(':').and_then(|p| p.parse().ok());
        return (host.to_string(), port.unwrap_or(25565));
    }
    match address.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => match port.parse() {
            Ok(port) => (host.to_string(), port),
            Err(_) => (address.to_string(), 25565),
        },
        _ => (address.to_string(), 25565),
    }
}

/// 游戏窗口出来的时候会打印这些：窗口建好后报 LWJGL 版本，再往后是声音和贴图。
fn window_line(line: &str) -> bool {
    line.contains("Backend library:")
        || line.contains("LWJGL Version")
        || line.contains("OpenAL initialized")
        || line.contains("Sound engine started")
        || line.contains("textures/atlas")
}

/// 游戏输出（标准输出和错误）写到这里，界面的日志窗口读的也是它。
pub fn log_path(root: &Root, version_id: &str) -> PathBuf {
    root.cache()
        .join("logs")
        .join(format!("launch-{version_id}.log"))
}

/// 独立会话的启动日志路径：使用 `--` 双连字符分隔版本名与会话标识，保证跨重启按版本精确分组。
pub fn log_path_for_session(root: &Root, version_id: &str, session_tag: &str) -> PathBuf {
    let safe_ver = crate::lock::safe_segment(version_id);
    let safe_tag = crate::lock::safe_segment(session_tag);
    root.cache()
        .join("logs")
        .join(format!("launch-{safe_ver}--{safe_tag}.log"))
}

/// 活跃启动日志的独立侧边锁路径（放在 `cache/locks/logs/`，不污染版本目录）。
pub fn log_lock_path(root: &Root, log_path: &Path) -> PathBuf {
    root.cache()
        .join("locks")
        .join("logs")
        .join(format!("{}.lock", crate::lock::path_identity_key(log_path)))
}

/// 清理 `cache/logs/launch-*.log`：保留所有活跃 `keep_paths`、最近 10 分钟内写入或持有侧边锁的日志、
/// 每个版本最新 20 份，且总大小不超过 256 MiB；删除任何候选前必须拿到其侧边排他锁。
pub fn prune_old_logs(root: &Root, keep_paths: &[PathBuf]) {
    const MAX_PER_VERSION: usize = 20;
    const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
    const RECENT_PROTECT_AGE: Duration = Duration::from_secs(600);
    let logs_dir = root.cache().join("logs");
    let Ok(entries) = std::fs::read_dir(&logs_dir) else {
        return;
    };
    let keep_keys: HashSet<String> = keep_paths
        .iter()
        .map(|p| crate::lock::path_identity_key(p))
        .collect();
    let now = SystemTime::now();

    struct LogFile {
        path: PathBuf,
        group: String,
        size: u64,
        modified: SystemTime,
        protected: bool,
    }

    let mut files: Vec<LogFile> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = name.strip_prefix("launch-")?.strip_suffix(".log")?;
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            let group = stem
                .split_once("--")
                .map_or(stem, |(ver, _)| ver)
                .to_string();
            let recent = now
                .duration_since(modified)
                .is_ok_and(|age| age < RECENT_PROTECT_AGE);
            let locked = crate::lock::is_exclusively_blocked(&log_lock_path(root, &path));
            let protected =
                keep_keys.contains(&crate::lock::path_identity_key(&path)) || recent || locked;
            Some(LogFile {
                path,
                group,
                size: meta.len(),
                modified,
                protected,
            })
        })
        .collect();

    // 按版本分组，每组最新 20 份之外的非活跃日志优先删除（删前必须拿到侧边排他锁）。
    let mut by_group: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, file) in files.iter().enumerate() {
        by_group.entry(file.group.clone()).or_default().push(idx);
    }
    let mut deleted = vec![false; files.len()];
    for indices in by_group.values_mut() {
        indices.sort_by(|&a, &b| files[b].modified.cmp(&files[a].modified));
        for &idx in indices.iter().skip(MAX_PER_VERSION) {
            if !files[idx].protected
                && let Ok(Some(_guard)) =
                    crate::lock::try_acquire_exclusive_lease(&log_lock_path(root, &files[idx].path))
            {
                let _ = std::fs::remove_file(&files[idx].path);
                deleted[idx] = true;
            }
        }
    }

    // 总大小仍超过 256 MiB 时，按修改时间从旧到新继续删除非活跃日志。
    let mut total: u64 = files
        .iter()
        .enumerate()
        .filter(|(i, _)| !deleted[*i])
        .map(|(_, f)| f.size)
        .sum();
    if total > MAX_TOTAL_BYTES {
        let mut order: Vec<usize> = (0..files.len()).filter(|i| !deleted[*i]).collect();
        order.sort_by(|&a, &b| files[a].modified.cmp(&files[b].modified));
        for idx in order {
            if total <= MAX_TOTAL_BYTES {
                break;
            }
            if files[idx].protected {
                continue;
            }
            if let Ok(Some(_guard)) =
                crate::lock::try_acquire_exclusive_lease(&log_lock_path(root, &files[idx].path))
                && std::fs::remove_file(&files[idx].path).is_ok()
            {
                total = total.saturating_sub(files[idx].size);
            }
        }
    }
    let _ = &mut files;
}

/// 规范化外部目录锁组合句柄（同时保护 `profile_dir` 与 `game_dir`，去重并按字典序加锁防死锁）。
pub struct RowLease {
    _guards: Vec<crate::lock::LeaseGuard>,
}

fn canonical_dir_lock_path(root: &Root, dir: &Path) -> PathBuf {
    root.cache()
        .join("locks")
        .join("dirs")
        .join(format!("{}.lock", crate::lock::path_identity_key(dir)))
}

fn sorted_unique_row_lock_paths(root: &Root, profile: &str, game_dir: &Path) -> Vec<PathBuf> {
    let mut keyed: Vec<(String, PathBuf)> = [root.version_dir(profile), game_dir.to_path_buf()]
        .into_iter()
        .map(|p| {
            let key = crate::lock::path_identity_key(&p);
            let lock = canonical_dir_lock_path(root, &p);
            (key, lock)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    keyed.dedup_by(|a, b| a.0 == b.0);
    keyed.into_iter().map(|(_, p)| p).collect()
}

/// 申请规范外部目录共享读锁组合（同时锁定 `root.version_dir(profile)` 与 `game_dir`）。
/// 多个游戏实例可并行持有；破坏性写操作持有排他锁期间返回 `Ok(None)`。
pub fn acquire_row_shared_leases(
    root: &Root,
    profile: &str,
    game_dir: &Path,
) -> Result<Option<RowLease>> {
    let mut guards = Vec::new();
    for path in sorted_unique_row_lock_paths(root, profile, game_dir) {
        let Some(guard) = crate::lock::try_acquire_shared_lease(&path)? else {
            return Ok(None);
        };
        guards.push(guard);
    }
    Ok(Some(RowLease { _guards: guards }))
}

/// 按确定性字典序申请一组规范外部目录锁（混合共享读锁与严格排他写锁）；
/// 若同一目录同时出现在两侧，自动升级为严格排他写锁，绝不死锁。
pub(crate) fn acquire_mixed_dir_leases(
    root: &Root,
    shared_dirs: &[PathBuf],
    exclusive_dirs: &[PathBuf],
) -> Result<Option<RowLease>> {
    let mut plan: BTreeMap<String, (PathBuf, bool)> = BTreeMap::new();
    for dir in shared_dirs {
        let key = crate::lock::path_identity_key(dir);
        let lock = canonical_dir_lock_path(root, dir);
        plan.entry(key).or_insert((lock, false));
    }
    for dir in exclusive_dirs {
        let key = crate::lock::path_identity_key(dir);
        let lock = canonical_dir_lock_path(root, dir);
        plan.entry(key)
            .and_modify(|(_, ex)| *ex = true)
            .or_insert((lock, true));
    }
    let mut guards = Vec::new();
    for (_, (path, exclusive)) in plan {
        let acquired = if exclusive {
            crate::lock::try_acquire_exclusive_strict(&path)?
        } else {
            crate::lock::try_acquire_shared_lease(&path)?
        };
        let Some(guard) = acquired else {
            return Ok(None);
        };
        guards.push(guard);
    }
    Ok(Some(RowLease { _guards: guards }))
}

/// 扫描 `game_dir/saves/` 下所有世界，确认无 `session.lock` 占用且均可获取世界排他租约。
pub(crate) fn ensure_no_worlds_in_use(game_dir: &Path) -> Result<Vec<crate::lock::LeaseGuard>> {
    let saves = game_dir.join("saves");
    let Ok(entries) = std::fs::read_dir(&saves) else {
        return Ok(Vec::new());
    };
    let mut worlds: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_dir() {
                Some(entry.file_name().to_string_lossy().into_owned())
            } else {
                None
            }
        })
        .collect();
    worlds.sort();
    let mut guards = Vec::new();
    for world in worlds {
        let world_dir = saves.join(&world);
        if crate::snapshots::world_in_use(&world_dir) {
            return Err(Error::Plain(format!(
                "世界「{world}」正在被游戏使用，无法删除版本"
            )));
        }
        let Some(guard) = acquire_world_lease(game_dir, &world)? else {
            return Err(Error::Plain(format!(
                "世界「{world}」正在被游戏使用，无法删除版本"
            )));
        };
        guards.push(guard);
    }
    Ok(guards)
}

/// 申请规范外部目录严格排他写锁组合（供安装/修复/删改/升级/备份独占使用）。
/// 遇 `ErrorKind::Unsupported` 直接返回 `Err`，不在无法互斥的文件系统上悄悄放行破坏性写操作。
/// 同时检查并拦截仍存在存活游离 JVM 预留记录的版本或目录。
pub fn acquire_row_write_leases(
    root: &Root,
    profile: &str,
    game_dir: &Path,
) -> Result<Option<RowLease>> {
    if crate::tuning::has_live_jvm_for_dir(root, profile, game_dir) {
        return Ok(None);
    }
    let mut guards = Vec::new();
    for path in sorted_unique_row_lock_paths(root, profile, game_dir) {
        let Some(guard) = crate::lock::try_acquire_exclusive_strict(&path)? else {
            return Ok(None);
        };
        guards.push(guard);
    }
    // 拿锁后二次校验，消除加锁与 JVM 交接/退出之间的竞态窗口。
    if crate::tuning::has_live_jvm_for_dir(root, profile, game_dir) {
        return Ok(None);
    }
    Ok(Some(RowLease { _guards: guards }))
}

/// 探测规范外部目录锁（`profile_dir` 与 `game_dir`）是否存在任意活跃持有者或存活游离 JVM。
pub fn has_active_row_lease_for(root: &Root, profile: &str, game_dir: &Path) -> bool {
    sorted_unique_row_lock_paths(root, profile, game_dir)
        .iter()
        .any(|p| crate::lock::is_exclusively_blocked(p))
        || crate::tuning::has_live_jvm_for_dir(root, profile, game_dir)
}

fn row_lock_path(game_dir: &Path) -> PathBuf {
    game_dir.join(".cairn").join("row.lock")
}

/// 申请单人世界排他租约（持久化 `.lock`，不删锁文件，避免 Windows/Unix unlink 竞态）。
pub fn acquire_world_lease(
    game_dir: &Path,
    world: &str,
) -> Result<Option<crate::lock::LeaseGuard>> {
    let world_dir = game_dir.join("saves").join(world);
    if crate::snapshots::world_in_use(&world_dir) {
        return Ok(None);
    }
    let key = crate::lock::path_identity_key(&world_dir);
    let lock_path = game_dir
        .join(".cairn")
        .join("world-leases")
        .join(format!("{key}.lock"));
    crate::lock::try_acquire_exclusive_lease(&lock_path)
}

/// 兼容旧签名：在 `game_dir/.cairn/row.lock` 上申请共享读租约（新代码请优先用 [`acquire_row_shared_leases`]）。
pub fn acquire_row_lease(
    game_dir: &Path,
    _session_tag: &str,
) -> Result<Option<crate::lock::LeaseGuard>> {
    crate::lock::try_acquire_shared_lease(&row_lock_path(game_dir))
}

/// 兼容旧签名：在 `game_dir/.cairn/row.lock` 上申请严格排他写租约（新代码请优先用 [`acquire_row_write_leases`]）。
pub fn acquire_row_write_lease(game_dir: &Path) -> Result<Option<crate::lock::LeaseGuard>> {
    crate::lock::try_acquire_exclusive_strict(&row_lock_path(game_dir))
}

/// 兼容旧签名：探测 `game_dir/.cairn/row.lock`（新代码请优先用 [`has_active_row_lease_for`]）。
pub fn has_active_row_lease(game_dir: &Path) -> bool {
    crate::lock::is_exclusively_blocked(&row_lock_path(game_dir))
}

/// 从游戏输出里认出几种常见的失败，给一句玩家能看懂、能照着做的话。
/// 认不出时为 None，界面就只显示日志里的错误行。
pub fn diagnose(text: &str) -> Option<String> {
    let has = |needle: &str| text.contains(needle);
    let after = |needle: &str| {
        text.lines()
            .find_map(|line| line.split_once(needle).map(|(_, rest)| rest.trim()))
            .map(|rest| rest.trim_matches(|c| c == '\'' || c == '"').to_string())
    };
    if has("java.lang.OutOfMemoryError") {
        return Some("内存不够：游戏用完了分到的内存。在设置里调大内存，或关掉一些 Mod".into());
    }
    if has("Could not reserve enough space")
        || has("Failed to commit")
        || has("Cannot allocate memory")
    {
        return Some("Java 申请不到这么多内存：电脑空闲内存不够，调小内存或关掉别的程序".into());
    }
    if let Some(option) = after("Unrecognized VM option") {
        return Some(format!(
            "这个 Java 不认识参数 {option}：在设置里删掉额外 JVM 参数里的它"
        ));
    }
    if has("UnsupportedClassVersionError") || has("has been compiled by a more recent version") {
        return Some("Java 版本太旧：这个版本或某个 Mod 需要更新的 Java".into());
    }
    if has("Incompatible mods found") || has("Incompatible mod set") || has("incompatible mod set")
    {
        return Some("Mod 之间不兼容或缺少前置：日志里写了是哪几个".into());
    }
    if let Some(missing) = missing_dependencies(text) {
        return Some(missing);
    }
    if has("Missing or unsupported mandatory dependencies") || has("MissingModsException") {
        return Some("缺少前置 Mod：日志里写了缺哪个".into());
    }
    if has("DuplicateModsFoundException")
        || has("Duplicate mods found")
        || has("Found duplicate mods")
    {
        return Some("装了重复的 Mod：到「内容」里筛「重复」删掉一份".into());
    }
    if has("Mixin apply failed") || has("MixinApplyError") || has("InvalidInjectionException") {
        return Some("有 Mod 注入失败，通常是 Mod 和游戏版本或其他 Mod 冲突".into());
    }
    if has("GLFW error") && (has("65542") || has("65543") || has("WGL")) {
        return Some("显卡驱动不支持需要的 OpenGL：更新显卡驱动".into());
    }
    None
}

/// `key` 后面第一对单引号里的内容。
fn quoted_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = &line[line.find(key)? + key.len()..];
    let start = rest.find('\'')? + 1;
    let len = rest[start..].find('\'')?;
    Some(&rest[start..start + len])
}

/// 提取崩溃文本里首个缺失前置的 Mod ID，供界面一键跳发现页搜索。
pub fn diagnose_missing_mod(text: &str) -> Option<String> {
    find_missing_dependencies(text)
        .into_iter()
        .next()
        .map(|(id, _)| id)
}

/// 提取 `key` 后面紧跟的真实 Mod ID：优先解析 `'Display Name' (mod_id)` 括号里的 ID，
/// 无括号时回退到单引号里的名称。
fn mod_id_after<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let rest = &line[line.find(key)? + key.len()..];
    let open_q = rest.find('\'')?;
    let after_open = &rest[open_q + 1..];
    let close_q = after_open.find('\'')?;
    let quoted = &after_open[..close_q];
    let tail = after_open[close_q + 1..].trim_start();
    if let Some(paren) = tail.strip_prefix('(')
        && let Some((id, _)) = paren.split_once(')')
    {
        let id = id.trim();
        if !id.is_empty() && !id.contains(char::is_whitespace) {
            return Some(id);
        }
    }
    Some(quoted)
}

/// 缺了哪些前置、谁要它们。认得 NeoForge/Forge 和 Fabric 的写法。
fn find_missing_dependencies(text: &str) -> Vec<(String, String)> {
    let mut found: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        // NeoForge/Forge：`Mod ID: 'flywheel', Requested by: 'create', ... '[MISSING]'`
        if let (Some(id), Some(by)) = (
            quoted_after(line, "Mod ID:"),
            quoted_after(line, "Requested by:"),
        ) && (line.contains("MISSING") || line.contains("Actual version"))
        {
            found.push((id.to_string(), by.to_string()));
            continue;
        }
        // NeoForge：`Mod 'create' requires mod 'flywheel' which is not installed`
        if let Some(id) = mod_id_after(line, "requires mod")
            && let Some(by) = mod_id_after(line, "Mod ")
        {
            found.push((id.to_string(), by.to_string()));
            continue;
        }
        // Fabric：`Mod 'Create' (create) 0.5.1 requires any version of mod 'Flywheel' (flywheel), which is missing!`
        if line.contains("which is missing")
            && let Some(id) = mod_id_after(line, "of mod")
            && let Some(by) = mod_id_after(line, "Mod ")
        {
            found.push((id.to_string(), by.to_string()));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    found.retain(|(id, _)| seen.insert(id.clone()));
    found
}

fn missing_dependencies(text: &str) -> Option<String> {
    let found = find_missing_dependencies(text);
    let (id, by) = found.first()?;
    let more = if found.len() > 1 {
        format!(" 等 {} 个", found.len())
    } else {
        String::new()
    };
    Some(format!(
        "缺少前置 Mod「{id}」{more}（{by} 需要它）：去「内容 › 发现」搜它装上"
    ))
}

/// 日志里值得先看的行：错误、异常和它们的原因，最多 `limit` 行，取最后出现的。
pub fn error_lines(text: &str, limit: usize) -> Vec<String> {
    let mut found: Vec<String> = text
        .lines()
        .filter(|line| is_error_line(line))
        .map(|line| line.trim().chars().take(240).collect())
        .collect();
    found.dedup();
    let skip = found.len().saturating_sub(limit);
    found.split_off(skip)
}

/// 一行是不是错误：日志级别是 ERROR/FATAL，或者是异常和它的原因。
pub fn is_error_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    line.contains("/ERROR]")
        || line.contains("/FATAL]")
        || line.contains("[ERROR]")
        || line.contains(" ERROR ")
        || trimmed.starts_with("Caused by:")
        || trimmed.starts_with("Exception in thread")
        || (trimmed.contains("Exception:") && !trimmed.starts_with("at "))
        || trimmed.starts_with("Error:")
}

const CRASH_REPORT_MARKER: &str = "#@!@# Game crashed! Crash report saved to: #@!@# ";

fn parse_crash_report_line(line: &str) -> Option<PathBuf> {
    let rest = line.split_once(CRASH_REPORT_MARKER)?.1.trim();
    if rest.is_empty() || rest.contains('\0') {
        return None;
    }
    Some(PathBuf::from(rest))
}

fn pump<R: std::io::Read + Send + 'static>(
    reader: R,
    log: Arc<Mutex<std::fs::File>>,
    watcher: Option<Arc<crate::shots::Watcher>>,
    window: Arc<AtomicBool>,
    crash_report: Option<Arc<Mutex<Option<PathBuf>>>>,
) {
    let mut out = std::io::stdout();
    let mut reader = BufReader::new(reader);
    let mut bytes = Vec::new();
    loop {
        bytes.clear();
        // 按字节读：输出里有不是 UTF-8 的字（Windows 上的中文路径、玩家名）也照样往下读。
        // 要是在这里停下，管道写满后游戏会卡住。
        match reader.read_until(b'\n', &mut bytes) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&bytes);
        let line = text.trim_end_matches(['\n', '\r']);
        if let Some(watcher) = &watcher {
            watcher.line(line);
        }
        if let Some(slot) = &crash_report
            && let Some(path) = parse_crash_report_line(line)
            && let Ok(mut guard) = slot.lock()
        {
            *guard = Some(path);
        }
        if !window.load(Ordering::Relaxed) && window_line(line) {
            window.store(true, Ordering::Relaxed);
        }
        let red = redact(line);
        let _ = writeln!(out, "{red}");
        let _ = out.flush();
        if let Ok(mut f) = log.lock() {
            let _ = writeln!(f, "{red}");
        }
    }
}

/// 游戏参数里的访问令牌打码。
fn redact_game_args(game: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(game.len());
    let mut hide = false;
    for arg in game {
        if hide {
            out.push(if arg == "0" {
                arg.clone()
            } else {
                "***".into()
            });
            hide = false;
            continue;
        }
        hide = arg == "--accessToken";
        out.push(arg.clone());
    }
    out
}

/// 按当前系统的写法给参数加引号，粘贴到终端能直接跑。
fn quote(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_=./:,+@%\\".contains(c));
    if plain {
        return arg.to_string();
    }
    if cfg!(windows) {
        format!("\"{}\"", arg.replace('"', "\\\""))
    } else {
        format!("'{}'", arg.replace('\'', "'\\''"))
    }
}

fn join_paths(paths: &[PathBuf]) -> String {
    let sep = if cfg!(windows) { ";" } else { ":" };
    paths
        .iter()
        .map(|p| p.to_string_lossy().to_string())
        .collect::<Vec<_>>()
        .join(sep)
}

pub(crate) fn redact(s: &str) -> String {
    if let Some(value) = s.strip_prefix("-Dauthlibinjector.yggdrasil.prefetched=") {
        return format!(
            "-Dauthlibinjector.yggdrasil.prefetched=<服务器元数据 {} 字节>",
            value.len()
        );
    }
    // 游戏和 Mod 打出来的几种写法：`accessToken=x`、`accessToken: x`、
    // `"accessToken":"x"`、`--accessToken x`、`--accessToken "x"`、`[--accessToken, x]`。
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find("accessToken") {
        let (head, mut tail) = rest.split_at(pos + "accessToken".len());
        out.push_str(head);
        let flag = head.ends_with("--accessToken");
        // JSON 键名后面会先闭合引号，比如 `"accessToken":"..."`。
        let json_key = head
            .strip_suffix("accessToken")
            .is_some_and(|before| before.ends_with('"') || before.ends_with('\''));
        if json_key && let Some(quote) = tail.chars().next().filter(|&c| c == '"' || c == '\'') {
            out.push(quote);
            tail = &tail[quote.len_utf8()..];
        }
        let sep_len = if tail.starts_with(['=', ':']) {
            let after = tail[1..].trim_start_matches([' ', '\t']);
            tail.len() - after.len()
        } else if flag && tail.starts_with([' ', '\t', ',']) {
            tail.find(|c: char| !(c == ' ' || c == '\t' || c == '=' || c == ','))
                .unwrap_or(tail.len())
        } else if tail.starts_with([' ', '\t']) {
            let after_ws = tail.trim_start_matches([' ', '\t']);
            if let Some(after_op) = after_ws.strip_prefix(['=', ':']) {
                let after = after_op.trim_start_matches([' ', '\t']);
                tail.len() - after.len()
            } else {
                0
            }
        } else {
            0
        };
        let (separator, mut tail) = tail.split_at(sep_len);
        out.push_str(separator);
        rest = tail;
        if separator.is_empty() {
            continue;
        }
        let quote = tail.chars().next().filter(|&c| c == '"' || c == '\'');
        if let Some(q) = quote {
            out.push(q);
            tail = &tail[q.len_utf8()..];
        }
        let end = match quote {
            Some(q) => tail.find(q).unwrap_or(tail.len()),
            None => tail
                .find(|c: char| c.is_whitespace() || "&,;'\"])}".contains(c))
                .unwrap_or(tail.len()),
        };
        let value = &tail[..end];
        // 离线账户的 `0` 不是秘密。
        out.push_str(if value.is_empty() || value == "0" {
            value
        } else {
            "***"
        });
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

fn push_default(args: &mut Vec<String>, prefix: &str, value: &str) {
    if args.iter().any(|a| a == prefix || a.starts_with(prefix)) {
        return;
    }
    args.push(value.to_string());
}

fn remove_classpath_args(args: &mut Vec<String>) {
    let mut out = Vec::with_capacity(args.len());
    let mut skip = false;
    for a in args.drain(..) {
        if skip {
            skip = false;
            continue;
        }
        if a == "-cp" || a == "-classpath" || a == "--class-path" {
            skip = true;
            continue;
        }
        out.push(a);
    }
    *args = out;
}

pub(crate) fn expand_args(args: &[Argument], ctx: &Context) -> Vec<String> {
    let mut out = Vec::new();
    for arg in args {
        match arg {
            Argument::Plain(s) => out.push(s.clone()),
            Argument::Ruled { rules, value } => {
                if manifest::allowed(rules, ctx) {
                    match value {
                        StringOrList::One(s) => out.push(s.clone()),
                        StringOrList::Many(v) => out.extend(v.iter().cloned()),
                    }
                }
            }
        }
    }
    out
}

fn substitute(input: &str, vars: &BTreeMap<String, String>) -> String {
    let mut out = input.to_string();
    for (k, v) in vars {
        out = out.replace(&format!("${{{k}}}"), v);
    }
    out
}

/// 这个版本要求的 Java 大版本；版本文件没写时按版本号推断。
pub(crate) fn required_java(resolved: &Resolved) -> u32 {
    resolved
        .java_major
        .unwrap_or_else(|| guess_java(&resolved.id))
}

fn tuning_settings(
    root: &Root,
    profile: &str,
    java: &java::JavaRuntime,
    resolved: &Resolved,
    game_dir: &std::path::Path,
    opts: &LaunchOptions,
) -> (Workload, tuning::Settings) {
    let work = Workload::new(java, resolved, game_dir);
    let settings = tuning::Settings {
        memory_mb: opts.memory_mb,
        min_memory_mb: opts.min_memory_mb,
        gc: opts.gc,
        extra: opts.jvm_args.clone(),
        bench: crate::bench::verdict(root, java),
        learned: crate::learned::load(root, profile, game_dir),
        reserved_mb: opts.reserved_memory_mb,
    };
    (work, settings)
}

fn tuning_plan(
    root: &Root,
    profile: &str,
    java: &java::JavaRuntime,
    resolved: &Resolved,
    game_dir: &std::path::Path,
    opts: &LaunchOptions,
) -> tuning::Plan {
    let (work, settings) = tuning_settings(root, profile, java, resolved, game_dir, opts);
    tuning::plan(&Machine::detect(), &work, &settings)
}

fn tuning_plan_and_reserve(
    root: &Root,
    profile: &str,
    java: &java::JavaRuntime,
    resolved: &Resolved,
    game_dir: &std::path::Path,
    opts: &LaunchOptions,
    reservation_id: &str,
) -> Result<(tuning::Plan, crate::tuning::ReservationGuard)> {
    let (work, settings) = tuning_settings(root, profile, java, resolved, game_dir, opts);
    crate::tuning::plan_and_reserve(
        root,
        crate::tuning::ReservationTarget {
            id: reservation_id,
            owner_pid: std::process::id(),
            profile,
            game_dir,
        },
        &Machine::detect(),
        &work,
        &settings,
    )
}

fn guess_java(profile: &str) -> u32 {
    if profile.starts_with("26.") {
        25
    } else if profile.starts_with("1.20.5")
        || profile.starts_with("1.20.6")
        || profile.starts_with("1.21")
    {
        21
    } else if profile.starts_with("1.18")
        || profile.starts_with("1.19")
        || profile.starts_with("1.20")
    {
        17
    } else if profile.starts_with("1.17") {
        16
    } else {
        8
    }
}

pub fn offline_uuid(name: &str) -> String {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update(format!("OfflinePlayer:{name}").as_bytes());
    let digest = h.finalize();
    let mut b = [0u8; 16];
    b.copy_from_slice(&digest[..16]);
    b[6] = (b[6] & 0x0f) | 0x30;
    b[8] = (b[8] & 0x3f) | 0x80;
    let u = uuid::Uuid::from_bytes(b);
    u.simple().to_string()
}

/// 进程内 native generation 互斥锁表。
fn native_mem_lock(key: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|p| p.into_inner());
    guard
        .entry(key.to_string())
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone()
}

/// 计算 native generation 的确定性内容键：纳入子目录布局、保持原始顺序的 jar 列表、大小与纳秒 mtime。
fn native_generation_key(
    os: &str,
    arch: &str,
    version_id: &str,
    subdir: Option<&str>,
    root: &Root,
    jars: &[PathBuf],
) -> String {
    let libs = root.libraries();
    let mut hasher = Sha1::new();
    hasher.update(format!(
        "{os}|{arch}|{version_id}|{}\n",
        subdir.unwrap_or("")
    ));
    // 严格保持 manifest 返回顺序（不 sort），防止不同加载顺序误复用旧 generation。
    for jar in jars {
        let rel = jar
            .strip_prefix(&libs)
            .unwrap_or(jar)
            .to_string_lossy()
            .replace('\\', "/");
        let meta = std::fs::metadata(jar).ok();
        let size = meta.as_ref().map_or(0, |m| m.len());
        let mtime_nanos = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        hasher.update(format!("{rel}|{size}|{mtime_nanos}\n"));
    }
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    hex[..12].to_string()
}

fn native_subdir(resolved: &Resolved, ctx: &Context) -> Option<String> {
    // 26.x: -Djava.library.path=${natives_directory}/java
    for arg in expand_args(&resolved.arguments.jvm, ctx) {
        if let Some(v) = arg.strip_prefix("-Djava.library.path=${natives_directory}") {
            if let Some(sub) = v.strip_prefix('/')
                && !sub.is_empty()
                && !sub.contains("..")
            {
                return Some(sub.to_string());
            }
            break;
        }
    }
    None
}

fn native_generation_spec(
    root: &Root,
    resolved: &Resolved,
    ctx: &Context,
) -> (PathBuf, String, Option<String>, Vec<PathBuf>) {
    let base_dir = root.natives(&resolved.id);
    let jars = manifest::native_jars(root, resolved, ctx);
    let os = ctx.os.name();
    let arch = ctx.arch.name();
    let subdir = native_subdir(resolved, ctx);
    let key = native_generation_key(os, arch, &resolved.id, subdir.as_deref(), root, &jars);
    let gen_name = format!("{os}-{arch}-{key}");
    (base_dir, gen_name, subdir, jars)
}

/// 纯路径计算，让 `preview()` 与 `prepare()` 返回完全一致的 generation 目录。
fn preview_natives_dir(root: &Root, resolved: &Resolved, ctx: &Context) -> PathBuf {
    let (base_dir, gen_name, _, _) = native_generation_spec(root, resolved, ctx);
    base_dir.join(gen_name)
}

/// 不可变内容寻址 Native Generation：彻底消灭 `.part-{pid}` 并发冲突与 Windows DLL 占用崩溃。
/// 返回 `(generation_dir, shared_lease)`；共享租约随 `Game` 存活至进程退出，防止旧版清理器误删活跃目录。
fn prepare_natives(
    root: &Root,
    resolved: &Resolved,
    ctx: &Context,
) -> Result<(PathBuf, Option<crate::lock::LeaseGuard>)> {
    let (base_dir, gen_name, subdir, jars) = native_generation_spec(root, resolved, ctx);
    extract_native_generation(&base_dir, &gen_name, subdir.as_deref(), &jars)
}

fn extract_native_generation(
    base_dir: &Path,
    gen_name: &str,
    subdir: Option<&str>,
    jars: &[PathBuf],
) -> Result<(PathBuf, Option<crate::lock::LeaseGuard>)> {
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let gen_dir = base_dir.join(gen_name);
    let complete = gen_dir.join(".complete");
    let lock_path = base_dir.join(format!("{gen_name}.lock"));

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        // 快速路径：已完成且不可变，先拿共享读锁后直接复用（零写盘、零删文件）。
        if complete.is_file()
            && let Some(guard) = crate::lock::try_acquire_shared_lease(&lock_path)?
        {
            if complete.is_file() {
                cleanup_old_native_generations(base_dir, gen_name);
                return Ok((gen_dir, Some(guard)));
            }
            drop(guard);
        }

        // 绝不在共享/排他混用锁上调用阻塞 `file.lock()`，否则可能等待另一运行中游戏持有的共享锁而死锁！
        let Some(excl_guard) = crate::lock::try_acquire_exclusive_lease(&lock_path)? else {
            if std::time::Instant::now() >= deadline {
                return Err(Error::Install(format!(
                    "等待 native 目录 {} 超时，请重试",
                    gen_dir.display()
                )));
            }
            std::thread::sleep(Duration::from_millis(20));
            continue;
        };

        let lock_key = crate::lock::path_identity_key(&gen_dir);
        let mem_lock = native_mem_lock(&lock_key);
        let _mem_guard = mem_lock.lock().unwrap_or_else(|p| p.into_inner());

        if complete.is_file() {
            drop(_mem_guard);
            drop(excl_guard);
            continue;
        }
        std::fs::create_dir_all(base_dir).map_err(|e| io(base_dir, e))?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_dir = base_dir.join(format!(".tmp-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp_dir);
        let target = match subdir {
            Some(sub) => tmp_dir.join(sub.replace('/', std::path::MAIN_SEPARATOR_STR)),
            None => tmp_dir.clone(),
        };
        std::fs::create_dir_all(&target).map_err(|e| io(&target, e))?;

        let extract_res: Result<()> = (|| {
            if jars.is_empty() {
                println!("→ 没有需要解压的 native 库");
            } else {
                println!("→ 解压 native 库（{} 个 jar）…", jars.len());
            }
            for jar in jars {
                let file = std::fs::File::open(jar).map_err(|e| io(jar, e))?;
                let mut zip = zip::ZipArchive::new(file).map_err(|e| {
                    Error::Install(format!("读取 native 失败 {}: {e}", jar.display()))
                })?;
                for i in 0..zip.len() {
                    let mut entry = zip.by_index(i).map_err(|e| Error::Install(e.to_string()))?;
                    if entry.is_dir() {
                        continue;
                    }
                    let Some(name) = entry.enclosed_name() else {
                        continue;
                    };
                    let name_s = name.to_string_lossy().replace('\\', "/");
                    if name_s.starts_with("META-INF/")
                        || name_s.ends_with(".sha1")
                        || name_s.ends_with(".git")
                        || name_s.contains("..")
                    {
                        continue;
                    }
                    let dest = target.join(&name_s);
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
                    }
                    let mut out = std::fs::File::create(&dest).map_err(|e| io(&dest, e))?;
                    std::io::copy(&mut entry, &mut out).map_err(|e| io(&dest, e))?;
                    drop(out);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        if name_s.ends_with(".so") || name_s.ends_with(".dylib") {
                            let _ = std::fs::set_permissions(
                                &dest,
                                std::fs::Permissions::from_mode(0o755),
                            );
                        }
                    }
                }
            }
            let tmp_complete = tmp_dir.join(".complete");
            std::fs::write(&tmp_complete, gen_name.as_bytes()).map_err(|e| io(&tmp_complete, e))?;
            Ok(())
        })();
        if let Err(e) = extract_res {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }

        if gen_dir.exists() && !complete.is_file() {
            let _ = std::fs::remove_dir_all(&gen_dir);
        }
        if let Err(e) = std::fs::rename(&tmp_dir, &gen_dir) {
            let _ = std::fs::remove_dir_all(&tmp_dir);
            if !complete.is_file() {
                return Err(Error::Install(format!(
                    "native 目录 {} 切换失败（{e}）",
                    gen_dir.display()
                )));
            }
        }
        drop(_mem_guard);
        drop(excl_guard);
        // 回到循环顶部：立刻获取共享读锁保护刚发布的 generation，并清理旧 generation。
    }
}

/// 温和清理超过 1 小时的陈旧 `.tmp-*` 与超出最近 3 个的旧 generation。
/// 清理前必须拿到排他写锁，拿不到说明仍有运行中游戏持有共享读锁，绝不删除。
fn cleanup_old_native_generations(base_dir: &Path, current_name: &str) {
    const TMP_MAX_AGE: Duration = Duration::from_secs(3600);
    const KEEP_GENERATIONS: usize = 3;
    let Ok(entries) = std::fs::read_dir(base_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut gens: Vec<(SystemTime, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with(".tmp-") {
            let stale = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > TMP_MAX_AGE);
            if stale {
                let _ = std::fs::remove_dir_all(&path);
            }
            continue;
        }
        if name.starts_with('.') || !path.join(".complete").is_file() {
            continue;
        }
        let modified = entry
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .unwrap_or(UNIX_EPOCH);
        gens.push((modified, name, path));
    }
    gens.sort_by_key(|a| std::cmp::Reverse((a.1 == current_name, a.0)));
    for (_, name, path) in gens.into_iter().skip(KEEP_GENERATIONS) {
        if name == current_name {
            continue;
        }
        let lock_path = base_dir.join(format!("{name}.lock"));
        if let Ok(Some(_guard)) = crate::lock::try_acquire_exclusive_lease(&lock_path) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classpath_args_are_removed_with_their_value() {
        let mut args = vec![
            "-Xmx2G".into(),
            "-cp".into(),
            "a.jar:b.jar".into(),
            "-Dfoo=bar".into(),
            "-classpath".into(),
            "c.jar".into(),
        ];
        remove_classpath_args(&mut args);
        assert_eq!(args, vec!["-Xmx2G", "-Dfoo=bar"]);
    }

    #[test]
    fn defaults_do_not_duplicate_existing_flags() {
        let mut args = vec!["-Xmx2G".into()];
        push_default(&mut args, "-Xmx", "-Xmx4G");
        push_default(&mut args, "-Xms", "-Xms1G");
        assert_eq!(args, vec!["-Xmx2G", "-Xms1G"]);
    }

    #[test]
    fn substitute_replaces_named_placeholders_only() {
        let vars = BTreeMap::from([
            ("a".to_string(), "1".to_string()),
            ("ab".to_string(), "2".to_string()),
        ]);
        assert_eq!(substitute("${a}-${ab}-${c}", &vars), "1-2-${c}");
    }

    #[test]
    fn java_guess_covers_modern_versions() {
        assert_eq!(guess_java("1.12.2"), 8);
        assert_eq!(guess_java("1.17.1"), 16);
        assert_eq!(guess_java("1.20.1"), 17);
        assert_eq!(guess_java("1.21.1"), 21);
        assert_eq!(guess_java("26.3"), 25);
    }

    #[test]
    fn command_lines_are_pasteable_and_hide_tokens() {
        let game = [
            "--username",
            "Steve",
            "--accessToken",
            "secret-token",
            "--demo",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            redact_game_args(&game),
            ["--username", "Steve", "--accessToken", "***", "--demo"]
        );
        let offline = ["--accessToken", "0"].map(String::from).to_vec();
        assert_eq!(redact_game_args(&offline)[1], "0");
        assert_eq!(quote("-Xmx4096m"), "-Xmx4096m");
        let spaced = quote("/home/me/My Games/java");
        assert!(spaced.starts_with('\'') || spaced.starts_with('"'));
        assert!(spaced.contains("My Games"));
    }

    #[test]
    fn quick_play_arguments_follow_the_version_file() {
        // 1.20 起版本文件里的写法。
        let modern: Vec<Argument> = serde_json::from_str(
            r#"[
                "--username", "${auth_player_name}",
                {"rules":[{"action":"allow","features":{"is_quick_play_singleplayer":true}}],
                 "value":["--quickPlaySingleplayer","${quickPlaySingleplayer}"]},
                {"rules":[{"action":"allow","features":{"is_quick_play_multiplayer":true}}],
                 "value":["--quickPlayMultiplayer","${quickPlayMultiplayer}"]}
            ]"#,
        )
        .unwrap();
        assert!(has_feature(&modern, "is_quick_play_singleplayer"));
        assert!(has_feature(&modern, "is_quick_play_multiplayer"));
        let mut ctx = Context::current();
        // 没要求直接进世界时，这两个参数都不出现。
        assert_eq!(expand_args(&modern, &ctx).len(), 2);
        ctx.features.quick_play_singleplayer = true;
        let args = expand_args(&modern, &ctx);
        assert!(args.contains(&"--quickPlaySingleplayer".to_string()));
        assert!(!args.contains(&"--quickPlayMultiplayer".to_string()));
        // 老版本没有这些条目：进世界做不到，连服务器改用 --server。
        let old: Vec<Argument> =
            serde_json::from_str(r#"["--username", "${auth_player_name}"]"#).unwrap();
        assert!(!has_feature(&old, "is_quick_play_singleplayer"));
    }

    #[test]
    fn server_addresses_split_into_host_and_port() {
        assert_eq!(
            split_address("mc.example.com"),
            ("mc.example.com".into(), 25565)
        );
        assert_eq!(
            split_address(" mc.example.com:25570 "),
            ("mc.example.com".into(), 25570)
        );
        assert_eq!(
            split_address("192.168.1.8:1234"),
            ("192.168.1.8".into(), 1234)
        );
        assert_eq!(split_address("[::1]:25566"), ("::1".into(), 25566));
        assert_eq!(
            split_address("[2001:db8::1]"),
            ("2001:db8::1".into(), 25565)
        );
        // 写错的端口不当端口用。
        assert_eq!(split_address("host:abc"), ("host:abc".into(), 25565));
    }

    #[test]
    fn output_that_is_not_utf8_keeps_flowing() {
        let dir = std::env::temp_dir().join(format!(
            "cairn-pump-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.log");
        let log = Arc::new(Mutex::new(std::fs::File::create(&path).unwrap()));
        let window = Arc::new(AtomicBool::new(false));
        // GBK 的「中文」夹在两行正常输出中间，最后一行没有换行符。
        let mut bytes = b"[main/INFO]: Setting user: Steve\r\n".to_vec();
        bytes.extend([0xD6, 0xD0, 0xCE, 0xC4, b'\n']);
        bytes.extend(b"[Render thread/INFO]: Backend library: LWJGL version 3.3.3\n");
        bytes.extend(b"--accessToken secret-token-value last line");
        let crash_report = Arc::new(Mutex::new(None));
        pump(
            std::io::Cursor::new(bytes),
            log,
            None,
            window.clone(),
            Some(crash_report.clone()),
        );
        assert!(crash_report.lock().unwrap().is_none());
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert_eq!(lines[0], "[main/INFO]: Setting user: Steve");
        assert!(lines[2].contains("Backend library"));
        assert!(lines[3].ends_with("last line"));
        assert!(window.load(Ordering::Relaxed));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_whole_token_is_hidden_however_it_is_written() {
        let token = "T".repeat(200);
        assert_eq!(redact(&format!("accessToken={token}")), "accessToken=***");
        assert_eq!(
            redact(&format!("a --accessToken {token} --demo")),
            "a --accessToken *** --demo"
        );
        assert_eq!(
            redact(&format!("[--accessToken, {token}, --x]")),
            "[--accessToken, ***, --x]"
        );
        assert_eq!(
            redact(&format!("?accessToken={token}&a=1 accessToken={token}")),
            "?accessToken=***&a=1 accessToken=***"
        );
        assert_eq!(
            redact("accessToken=a中文中文中文中文中文中文"),
            "accessToken=***"
        );
        assert_eq!(
            redact(&format!("--accessToken \"{token}\" --demo")),
            "--accessToken \"***\" --demo"
        );
        assert_eq!(
            redact(&format!("accessToken='{token}'")),
            "accessToken='***'"
        );
        assert_eq!(
            redact(&format!("{{\"accessToken\":\"{token}\",\"x\":1}}")),
            "{\"accessToken\":\"***\",\"x\":1}"
        );
        assert_eq!(redact(&format!("accessToken: {token}")), "accessToken: ***");
        assert_eq!(
            redact(&format!("--accessToken\t{token}")),
            "--accessToken\t***"
        );
        assert_eq!(redact("--accessToken 0"), "--accessToken 0");
        assert_eq!(redact("{\"accessToken\":\"0\"}"), "{\"accessToken\":\"0\"}");
        assert_eq!(redact("accessToken is missing"), "accessToken is missing");
    }

    #[test]
    fn a_too_old_java_is_refused_with_a_reason() {
        let root = Root::new(std::env::temp_dir());
        let missing = choose_java(
            &root,
            21,
            Some(std::path::Path::new("/nonexistent/bin/java")),
        );
        assert!(
            missing
                .unwrap_err()
                .to_string()
                .contains("找不到指定的 Java")
        );
    }

    #[test]
    fn diagnoses_common_failures() {
        let neoforge = "\
[21:10:05] [main/ERROR] [net.neoforged.fml.loading.ModSorter/LOADING]: Missing or unsupported mandatory dependencies:
\tMod ID: 'flywheel', Requested by: 'create', Expected range: '[1.0.0,1.1)', Actual version: '[MISSING]'
[21:10:05] [main/ERROR] [net.neoforged.fml.loading.ModSorter/LOADING]: Mod 'create' requires mod 'flywheel' which is not installed";
        let reason = diagnose(neoforge).unwrap();
        assert!(reason.contains("「flywheel」"), "{reason}");
        assert!(reason.contains("create 需要它"), "{reason}");
        let fabric = "Mod 'Create' (create) 0.5.1 requires any version of mod 'Flywheel' (flywheel), which is missing!";
        assert!(diagnose(fabric).unwrap().contains("「flywheel」"));
        assert!(
            diagnose("Exception in thread \"main\" java.lang.OutOfMemoryError: Java heap space")
                .unwrap()
                .starts_with("内存不够")
        );
        assert!(
            diagnose(
                "Unrecognized VM option 'UseFoo'\nError: Could not create the Java Virtual Machine."
            )
            .unwrap()
            .contains("UseFoo")
        );
        assert!(diagnose("[main/INFO]: Setting user: Player").is_none());
        let errors = error_lines(neoforge, 5);
        assert_eq!(errors.len(), 2);
        assert!(!is_error_line(
            "[main/INFO] [x/]: loading ErrorProne helper"
        ));
        assert!(is_error_line("Caused by: java.lang.RuntimeException: boom"));
    }

    #[test]
    fn offline_uuid_matches_java_name_uuid() {
        // Java: UUID.nameUUIDFromBytes("OfflinePlayer:Notch".getBytes(UTF_8))
        assert_eq!(offline_uuid("Notch"), "b50ad385829d3141a2167e7d7539ba7f");
        assert_eq!(offline_uuid("Player"), "a01e3843e5213998958af459800e4d11");
    }

    #[test]
    fn account_key_distinguishes_same_and_different_accounts() {
        assert_eq!(AccountKey::offline(" Steve "), AccountKey::offline("steve"));
        assert_ne!(AccountKey::offline("Steve"), AccountKey::offline("Alex"));
        let ext_a = AccountKey::from_identity(&crate::accounts::Identity {
            name: "A".into(),
            uuid: "AABBCCDD-0011".into(),
            access_token: None,
            xuid: None,
            client_id: None,
            user_type: "mojang",
            external: Some(crate::accounts::External {
                api: "https://skin.example.com/api/".into(),
                metadata: None,
            }),
            kind: "Skin".into(),
        });
        let ext_b = AccountKey::from_identity(&crate::accounts::Identity {
            name: "A2".into(),
            uuid: "aabbccdd0011".into(),
            access_token: None,
            xuid: None,
            client_id: None,
            user_type: "mojang",
            external: Some(crate::accounts::External {
                api: "https://skin.example.com/api".into(),
                metadata: None,
            }),
            kind: "Skin".into(),
        });
        assert_eq!(ext_a, ext_b);
        assert_ne!(ext_a, AccountKey::offline("A"));
        let ms = AccountKey::from_account(&crate::accounts::Account::from_microsoft(
            crate::auth::Account {
                name: "M".into(),
                uuid: "aabbccdd0011".into(),
                access_token: "t".into(),
                refresh_token: "r".into(),
                expires_at: 0,
                xuid: None,
                client_id: "c".into(),
                skin: None,
            },
        ));
        assert_ne!(ext_a, ms);
    }

    #[test]
    fn session_log_path_sanitizes_and_prune_keeps_active_and_recent() {
        let dir = std::env::temp_dir().join(format!(
            "cairn-launch-logs-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let root = Root::new(&dir);
        let p = log_path_for_session(&root, "../1.21.1:a", "tag/with:chars");
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        assert!(!name.contains(".."));
        assert!(!name.contains('/'));
        assert!(!name.contains(':'));
        assert!(p.starts_with(root.cache().join("logs")));

        let logs_dir = root.cache().join("logs");
        std::fs::create_dir_all(&logs_dir).unwrap();
        let base_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let mut active = PathBuf::new();
        for i in 0..25u64 {
            let log = logs_dir.join(format!("launch-1.21.1-pack--s{i:02}.log"));
            std::fs::write(&log, format!("line {i}")).unwrap();
            std::fs::File::options()
                .write(true)
                .open(&log)
                .unwrap()
                .set_modified(base_time + Duration::from_secs(i * 10))
                .unwrap();
            if i == 0 {
                active = log;
            }
        }
        // 最近 10 分钟内写入的日志即使不在 keep_paths 里也不应被误删。
        let recent_log = logs_dir.join("launch-1.21.1-pack--recent.log");
        std::fs::write(&recent_log, "fresh").unwrap();
        // 持有侧边共享锁的旧日志即使超 10 分钟且超出 20 份也不得被删。
        let locked_old = logs_dir.join("launch-1.21.1-pack--locked.log");
        std::fs::write(&locked_old, "locked").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&locked_old)
            .unwrap()
            .set_modified(base_time)
            .unwrap();
        let _log_guard = crate::lock::try_acquire_shared_lease(&log_lock_path(&root, &locked_old))
            .unwrap()
            .unwrap();
        prune_old_logs(&root, std::slice::from_ref(&active));
        assert!(active.is_file(), "活跃日志绝不能被清理");
        assert!(recent_log.is_file(), "10 分钟内写入的日志不应被清理");
        assert!(locked_old.is_file(), "持有侧边共享锁的日志绝不能被清理");
        assert!(logs_dir.join("launch-1.21.1-pack--s24.log").is_file());
        assert!(!logs_dir.join("launch-1.21.1-pack--s01.log").exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn native_generation_is_idempotent_under_concurrency_and_supports_subdir() {
        let dir =
            std::env::temp_dir().join(format!("cairn-natgen-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("fake-natives.jar");
        {
            let file = std::fs::File::create(&jar).unwrap();
            let mut zip = zip::ZipWriter::new(file);
            let opts = zip::write::SimpleFileOptions::default();
            zip.start_file("libdemo.so", opts).unwrap();
            zip.write_all(b"ELF-DEMO").unwrap();
            zip.finish().unwrap();
        }
        let jar_b = dir.join("fake-natives-b.jar");
        std::fs::copy(&jar, &jar_b).unwrap();
        let root = Root::new(&dir);
        let k_ab = native_generation_key(
            "linux",
            "x86_64",
            "1.21.1",
            Some("java"),
            &root,
            &[jar.clone(), jar_b.clone()],
        );
        let k_ba = native_generation_key(
            "linux",
            "x86_64",
            "1.21.1",
            Some("java"),
            &root,
            &[jar_b.clone(), jar.clone()],
        );
        let k_nosub = native_generation_key(
            "linux",
            "x86_64",
            "1.21.1",
            None,
            &root,
            &[jar.clone(), jar_b.clone()],
        );
        assert_ne!(k_ab, k_ba, "native jar 顺序变化应产生不同 generation key");
        assert_ne!(k_ab, k_nosub, "子目录布局变化应产生不同 generation key");

        let base_dir = dir.join("natives/1.21.1");
        let gen_name = "linux-x86_64-0123456789ab";
        let results: Vec<(PathBuf, Option<crate::lock::LeaseGuard>)> =
            std::thread::scope(|scope| {
                let handles: Vec<_> = (0..6)
                    .map(|_| {
                        let base_dir = base_dir.clone();
                        let jar = jar.clone();
                        scope.spawn(move || {
                            extract_native_generation(&base_dir, gen_name, Some("java"), &[jar])
                                .unwrap()
                        })
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
        let expected = base_dir.join(gen_name);
        for (p, lease) in &results {
            assert_eq!(p, &expected);
            assert!(lease.is_some());
        }
        assert!(expected.join(".complete").is_file());
        assert_eq!(
            std::fs::read(expected.join("java/libdemo.so")).unwrap(),
            b"ELF-DEMO"
        );
        // 持有共享读锁期间，清理器绝对不能删除该 generation。
        let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
        for n in 0..4 {
            let extra = base_dir.join(format!("linux-x86_64-extra0000000{n}"));
            std::fs::create_dir_all(&extra).unwrap();
            std::fs::write(extra.join(".complete"), b"ok").unwrap();
            std::fs::File::options()
                .write(true)
                .open(&extra)
                .and_then(|f| f.set_modified(old_time))
                .ok();
        }
        cleanup_old_native_generations(&base_dir, "linux-x86_64-current0000");
        assert!(
            expected.exists(),
            "活跃共享读锁保护的 generation 不得被删除"
        );
        drop(results);

        // 快速路径复用：即使删除源 jar，有 `.complete` 也直接返回。
        std::fs::remove_file(&jar).unwrap();
        let (reused, _lease) =
            extract_native_generation(&base_dir, gen_name, Some("java"), &[jar]).unwrap();
        assert_eq!(reused, expected);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn diagnose_missing_mod_and_crash_report_capture() {
        let neoforge = "\tMod ID: 'flywheel', Requested by: 'create', Expected range: '[1.0,)', Actual version: '[MISSING]'";
        assert_eq!(diagnose_missing_mod(neoforge).as_deref(), Some("flywheel"));
        let fabric = "Mod 'Create' (create) 0.5.1 requires any version of mod 'Flywheel' (flywheel), which is missing!";
        assert_eq!(diagnose_missing_mod(fabric).as_deref(), Some("flywheel"));
        let fabric_no_paren =
            "Mod 'Create' requires any version of mod 'Flywheel', which is missing!";
        assert_eq!(
            diagnose_missing_mod(fabric_no_paren).as_deref(),
            Some("Flywheel")
        );
        assert_eq!(diagnose_missing_mod("[main/INFO]: ok"), None);

        let dir =
            std::env::temp_dir().join(format!("cairn-crashcap-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let log_file = std::fs::File::create(dir.join("out.log")).unwrap();
        let window = Arc::new(AtomicBool::new(false));
        let crash_report = Arc::new(Mutex::new(None));
        let output = "#@!@# Game crashed! Crash report saved to: #@!@# /tmp/crash-2026.txt\n";
        pump(
            std::io::Cursor::new(output.as_bytes()),
            Arc::new(Mutex::new(log_file)),
            None,
            window,
            Some(crash_report.clone()),
        );
        assert_eq!(
            *crash_report.lock().unwrap(),
            Some(PathBuf::from("/tmp/crash-2026.txt"))
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn world_and_row_rw_leases_enforce_shared_vs_exclusive() {
        let dir =
            std::env::temp_dir().join(format!("cairn-leases-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join("saves/home")).unwrap();

        let wl1 = acquire_world_lease(&dir, "home")
            .unwrap()
            .expect("应拿到世界租约");
        assert!(acquire_world_lease(&dir, "home").unwrap().is_none());
        let wl_other = acquire_world_lease(&dir, "creative")
            .unwrap()
            .expect("不同世界可并行");
        drop(wl1);
        assert!(acquire_world_lease(&dir, "home").unwrap().is_some());
        drop(wl_other);

        // 目录级共享读锁允许多开并发，排他写锁会被阻断。
        assert!(!has_active_row_lease(&dir));
        let rl1 = acquire_row_lease(&dir, "s1")
            .unwrap()
            .expect("应拿到共享读租约 1");
        let rl2 = acquire_row_lease(&dir, "s2")
            .unwrap()
            .expect("多个游戏实例应可并行持共享读租约");
        assert!(has_active_row_lease(&dir));
        assert!(acquire_row_write_lease(&dir).unwrap().is_none());
        drop(rl1);
        assert!(has_active_row_lease(&dir));
        drop(rl2);
        assert!(!has_active_row_lease(&dir));

        // 破坏性写操作持有排他写锁期间，禁止启动新游戏。
        let wl = acquire_row_write_lease(&dir)
            .unwrap()
            .expect("无运行会话时应拿到排他写租约");
        assert!(has_active_row_lease(&dir));
        assert!(acquire_row_lease(&dir, "s3").unwrap().is_none());
        drop(wl);
        assert!(!has_active_row_lease(&dir));

        // 规范化外部目录锁：当 profile_dir != game_dir 且目标尚不存在时，同时保护两端且锁落在 cache/locks/dirs/。
        let root = Root::new(dir.join("root"));
        let ext_game = dir.join("external/custom-game");
        let shared = acquire_row_shared_leases(&root, "pack", &ext_game)
            .unwrap()
            .expect("应拿到规范外部共享读锁");
        assert!(has_active_row_lease_for(&root, "pack", &ext_game));
        assert!(has_active_row_lease_for(
            &root,
            "pack",
            &root.version_dir("pack")
        ));
        assert!(has_active_row_lease_for(&root, "other", &ext_game));
        assert!(
            acquire_row_write_leases(&root, "pack", &ext_game)
                .unwrap()
                .is_none()
        );
        assert!(
            !ext_game.exists(),
            "外部目录锁不得在不存在的目标目录里建文件"
        );
        let shared2 = acquire_row_shared_leases(&root, "pack", &ext_game)
            .unwrap()
            .expect("多开应可并行持规范共享读锁");
        drop(shared);
        drop(shared2);
        assert!(!has_active_row_lease_for(&root, "pack", &ext_game));

        let exclusive = acquire_row_write_leases(&root, "pack", &ext_game)
            .unwrap()
            .expect("无运行会话时应拿到规范排他写锁");
        assert!(
            acquire_row_shared_leases(&root, "pack", &ext_game)
                .unwrap()
                .is_none()
        );
        drop(exclusive);
        assert!(!has_active_row_lease_for(&root, "pack", &ext_game));

        // 游离存活 JVM 预留必须令 has_active_row_lease_for 返回 true 且阻断排他写锁。
        let res_guard = crate::tuning::reserve_memory_for(
            &root,
            "detached-1",
            std::process::id(),
            2048,
            "pack",
            &ext_game,
        )
        .unwrap();
        assert!(has_active_row_lease_for(&root, "pack", &ext_game));
        assert!(
            acquire_row_write_leases(&root, "pack", &ext_game)
                .unwrap()
                .is_none()
        );
        drop(res_guard);
        assert!(!has_active_row_lease_for(&root, "pack", &ext_game));

        // 模拟生产态双启动撞完全相同的 session_tag：两次调用必须拿到不同 GC 路径且前一个文件毫发无损。
        let (tag_a, lease_a) = acquire_unique_session_gc(&root, &ext_game, "same-tag").unwrap();
        let gc_a = ext_game.join(crate::learned::gc_log_rel(Some(&tag_a)));
        std::fs::create_dir_all(gc_a.parent().unwrap()).unwrap();
        std::fs::write(&gc_a, b"session-a-gc").unwrap();
        let (tag_b, lease_b) = acquire_unique_session_gc(&root, &ext_game, "same-tag").unwrap();
        let gc_b = ext_game.join(crate::learned::gc_log_rel(Some(&tag_b)));
        assert_ne!(tag_a, tag_b);
        assert_ne!(gc_a, gc_b);
        assert_eq!(std::fs::read(&gc_a).unwrap(), b"session-a-gc");
        drop(lease_b);
        drop(lease_a);

        // 侧边排他锁竞争时，日志获取函数必须避开被占路径，未持锁前不创建或截断原文件。
        let base_log = log_path_for_session(&root, "1.21.1", "cli-dup");
        let (log_a, _fa, lease_log_a) = open_locked_session_log(&root, &base_log).unwrap();
        let (log_b, _fb, lease_log_b) = open_locked_session_log(&root, &base_log).unwrap();
        assert_eq!(log_a, base_log);
        assert_ne!(log_b, base_log);
        assert!(lease_log_a.is_some() && lease_log_b.is_some());
        drop(lease_log_b);
        drop(lease_log_a);

        // ensure_no_worlds_in_use 必须拦截被租约占用的世界。
        let busy_world = acquire_world_lease(&dir, "home").unwrap().unwrap();
        assert!(ensure_no_worlds_in_use(&dir).is_err());
        drop(busy_world);
        assert_eq!(ensure_no_worlds_in_use(&dir).unwrap().len(), 1);

        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    fn test_game_from_child(root: &Root, child: std::process::Child) -> Game {
        let pid = child.id();
        let plan = tuning::plan(
            &Machine {
                total_mb: Some(8192),
                available_mb: Some(4096),
                threads: 4,
            },
            &tuning::Workload {
                java_major: 21,
                java_64bit: true,
                graal: false,
                loader: tuning::Loader::Vanilla,
                mods: 0,
                official: Vec::new(),
            },
            &tuning::Settings::default(),
        );
        Game {
            version_id: "test".into(),
            game_dir: root.dir().to_path_buf(),
            log: root.dir().join("test.log"),
            gc_log: None,
            root: root.clone(),
            profile: "test".into(),
            session_tag: Some("test".into()),
            reservation_id: None,
            _mem_reservation: None,
            _row_lease: None,
            _native_lease: None,
            _log_lease: None,
            _gc_lease: None,
            plan,
            shared: Arc::new(Shared {
                child: Mutex::new(child),
                pid,
                window: Arc::new(AtomicBool::new(false)),
                exited: Arc::new(AtomicBool::new(false)),
                crash_report: Arc::new(Mutex::new(None)),
                stopping: AtomicBool::new(false),
                stop_at: Mutex::new(None),
            }),
            pumps: Vec::new(),
        }
    }

    #[cfg(unix)]
    fn is_non_zombie_alive(pid: u32) -> bool {
        #[cfg(target_os = "linux")]
        {
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
                return false;
            };
            if let Some(after) = stat.rsplit_once(')').map(|(_, r)| r.trim_start()) {
                return !after.starts_with('Z');
            }
            true
        }
        #[cfg(not(target_os = "linux"))]
        {
            // SAFETY: signal 0 仅探测进程是否存活。
            unsafe { kill(pid as i32, 0) == 0 }
        }
    }

    #[cfg(unix)]
    #[test]
    fn stop_returns_fast_on_sigterm_and_sigkills_stubborn_grandchild() {
        use std::os::unix::process::CommandExt;
        let dir =
            std::env::temp_dir().join(format!("cairn-stop-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let root = Root::new(dir.clone());

        // 1) 普通进程收到 SIGTERM 立刻退出：Game::wait() 应在 <0.5s 内返回，绝不傻等 3s。
        let mut fast_cmd = std::process::Command::new("sleep");
        fast_cmd.arg("30").process_group(0);
        let fast_child = fast_cmd.spawn().expect("应能启动 sleep");
        let fast_game = test_game_from_child(&root, fast_child);
        let fast_handle = fast_game.handle();
        let t0 = std::time::Instant::now();
        fast_handle.stop();
        let _ = fast_game.wait().unwrap();
        let fast_elapsed = t0.elapsed();
        assert!(
            fast_elapsed < Duration::from_millis(500),
            "SIGTERM 正常退出应快速返回，实际耗时 {fast_elapsed:?}"
        );

        // 2) leader 立即退出但子孙进程忽略 SIGTERM：Game::wait() 必须在 ~3s 后发 SIGKILL 清剿并返回。
        let pid_file = dir.join("grandchild.pid");
        let mut tree_cmd = std::process::Command::new("sh");
        tree_cmd
            .arg("-c")
            .arg(
                "trap '' TERM; (trap '' TERM; exec sleep 30) & echo $! > \"$1\"; sleep 0.2; exit 0",
            )
            .arg("sh")
            .arg(&pid_file)
            .process_group(0);
        let tree_child = tree_cmd.spawn().expect("应能启动进程组测试脚本");
        let tree_game = test_game_from_child(&root, tree_child);
        let wait_pid = std::time::Instant::now() + Duration::from_secs(2);
        while !pid_file.is_file() && std::time::Instant::now() < wait_pid {
            std::thread::sleep(Duration::from_millis(20));
        }
        let grandchild_pid: u32 = std::fs::read_to_string(&pid_file)
            .expect("应写下子孙 PID")
            .trim()
            .parse()
            .expect("子孙 PID 应为数字");
        let tree_handle = tree_game.handle();
        let t1 = std::time::Instant::now();
        tree_handle.stop();
        let _ = tree_game.wait().unwrap();
        let tree_elapsed = t1.elapsed();
        assert!(
            tree_elapsed >= Duration::from_millis(2800),
            "顽固子孙应等到约 3s 再升级 SIGKILL，实际 {tree_elapsed:?}"
        );
        let wait_dead = std::time::Instant::now() + Duration::from_millis(500);
        while is_non_zombie_alive(grandchild_pid) && std::time::Instant::now() < wait_dead {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !is_non_zombie_alive(grandchild_pid),
            "顽固子孙进程 {grandchild_pid} 应已被 SIGKILL"
        );

        let _ = std::fs::remove_dir_all(dir);
    }
}
