use crate::error::{Error, Result, io};
use crate::java;
use crate::manifest::{self, Argument, Context, Resolved, StringOrList};
use crate::paths::Root;
use crate::tuning::{self, GcChoice, Machine, Workload};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    build(root, profile, opts, true)
}

/// 只算出会用的命令，不碰磁盘：界面在启动前预览参数用。
pub fn preview(root: &Root, profile: &str, opts: &LaunchOptions) -> Result<Prepared> {
    build(root, profile, opts, false)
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

fn build(root: &Root, profile: &str, opts: &LaunchOptions, write: bool) -> Result<Prepared> {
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
    let plan = tuning_plan(root, profile, &java_rt, &resolved, &game_dir, opts);
    if write {
        println!("→ JVM {}", plan.headline());
        for warning in &plan.warnings {
            println!("  ! {warning}");
        }
    }

    let natives = if write {
        prepare_natives(root, &resolved, &ctx)?
    } else {
        root.natives(&resolved.id)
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
    if let Some(arg) = crate::learned::jvm_arg(&java_rt) {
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

    Ok(Prepared {
        version_id: resolved.id.clone(),
        java: java_rt,
        main_class: resolved.main_class.clone(),
        classpath,
        jvm,
        game,
        game_dir,
        client_jar: resolved.client_jar.clone(),
        plan,
    })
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
    root: Root,
    profile: String,
    plan: tuning::Plan,
    shared: Arc<Shared>,
    pumps: Vec<std::thread::JoinHandle<()>>,
}

struct Shared {
    child: Mutex<std::process::Child>,
    pid: u32,
    /// 游戏窗口出来了：从输出里认。
    window: Arc<AtomicBool>,
    stopping: AtomicBool,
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

    /// 已经按过结束。
    pub fn stopping(&self) -> bool {
        self.0.stopping.load(Ordering::Relaxed)
    }

    /// 结束游戏：先请它自己退出，3 秒后还在就强制结束。没存盘的进度会丢。
    pub fn stop(&self) {
        if self.0.stopping.swap(true, Ordering::SeqCst) {
            return;
        }
        let alive = self
            .0
            .child
            .lock()
            .map(|mut child| matches!(child.try_wait(), Ok(None)))
            .unwrap_or(false);
        if !alive {
            return;
        }
        #[cfg(unix)]
        {
            let _ = Command::new("kill")
                .arg("-TERM")
                .arg(self.0.pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let shared = self.0.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(3));
                if let Ok(mut child) = shared.child.lock()
                    && matches!(child.try_wait(), Ok(None))
                {
                    let _ = child.kill();
                }
            });
        }
        #[cfg(not(unix))]
        if let Ok(mut child) = self.0.child.lock() {
            let _ = child.kill();
        }
    }
}

impl Game {
    pub fn handle(&self) -> Handle {
        Handle(self.shared.clone())
    }

    /// 等游戏退出，返回退出码；被结束或被信号杀掉时是 -1。退出后记下这局学到的内存。
    pub fn wait(self) -> Result<i32> {
        let status = loop {
            {
                let mut child = self
                    .shared
                    .child
                    .lock()
                    .map_err(|_| Error::Launch("等待游戏失败".into()))?;
                if let Some(status) = child
                    .try_wait()
                    .map_err(|e| Error::Launch(format!("等待游戏失败: {e}")))?
                {
                    break status;
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        };
        for pump in self.pumps {
            let _ = pump.join();
        }
        let code = status.code().unwrap_or(-1);
        if let Some(session) = crate::learned::record(
            &self.root,
            &self.profile,
            &self.game_dir,
            self.plan.heap_mb,
            self.plan.collector,
        ) {
            match session.live_mb {
                Some(live) => println!(
                    "→ 这局存活数据最多 {}，下次「自动」内存按实测算",
                    tuning::gb(live)
                ),
                None => println!("→ 这局没有发生老年代回收，存活数据未知"),
            }
        }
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

/// 启动游戏，不等它退出。
pub fn start(root: &Root, profile: &str, opts: &LaunchOptions) -> Result<Game> {
    let prepared = prepare(root, profile, opts)?;
    if opts.print_plan {
        prepared.print();
    }

    println!("→ 启动游戏…（日志会输出到终端）");
    let log_path = log_path(root, &prepared.version_id);
    if let Some(parent) = log_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
    }
    let log_file = std::fs::File::create(&log_path).map_err(|e| io(&log_path, e))?;
    let log = Arc::new(Mutex::new(log_file));

    crate::learned::prepare(&prepared.game_dir);
    let watcher = opts
        .shots
        .clone()
        .map(|tag| Arc::new(crate::shots::Watcher::new(root, &prepared.game_dir, tag)));
    let mut cmd = prepared.command();
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| Error::Launch(format!("无法启动 Java: {e}")))?;
    let window = Arc::new(AtomicBool::new(false));
    let mut pumps = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        let (log, watcher, window) = (log.clone(), watcher.clone(), window.clone());
        pumps.push(std::thread::spawn(move || {
            pump(stdout, log, watcher, window)
        }));
    }
    if let Some(stderr) = child.stderr.take() {
        let window = window.clone();
        pumps.push(std::thread::spawn(move || {
            pump(stderr, log, watcher, window)
        }));
    }
    Ok(Game {
        version_id: prepared.version_id.clone(),
        game_dir: prepared.game_dir.clone(),
        log: log_path,
        root: root.clone(),
        profile: profile.to_string(),
        plan: prepared.plan,
        shared: Arc::new(Shared {
            pid: child.id(),
            child: Mutex::new(child),
            window,
            stopping: AtomicBool::new(false),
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

/// 缺了哪些前置、谁要它们。认得 NeoForge/Forge 和 Fabric 的写法。
fn missing_dependencies(text: &str) -> Option<String> {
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
        if let Some(id) = quoted_after(line, "requires mod")
            && let Some(by) = quoted_after(line, "Mod ")
        {
            found.push((id.to_string(), by.to_string()));
            continue;
        }
        // Fabric：`Mod 'Create' (create) 0.5.1 requires any version of mod 'Flywheel' (flywheel), which is missing!`
        if line.contains("which is missing")
            && let Some(id) = quoted_after(line, "of mod")
            && let Some(by) = quoted_after(line, "Mod ")
        {
            found.push((id.to_string(), by.to_string()));
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    found.retain(|(id, _)| seen.insert(id.clone()));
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

fn pump<R: std::io::Read + Send + 'static>(
    reader: R,
    log: Arc<Mutex<std::fs::File>>,
    watcher: Option<Arc<crate::shots::Watcher>>,
    window: Arc<AtomicBool>,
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

fn tuning_plan(
    root: &Root,
    profile: &str,
    java: &java::JavaRuntime,
    resolved: &Resolved,
    game_dir: &std::path::Path,
    opts: &LaunchOptions,
) -> tuning::Plan {
    let work = Workload::new(java, resolved, game_dir);
    let settings = tuning::Settings {
        memory_mb: opts.memory_mb,
        min_memory_mb: opts.min_memory_mb,
        gc: opts.gc,
        extra: opts.jvm_args.clone(),
        bench: crate::bench::verdict(root, java),
        learned: crate::learned::load(root, profile, game_dir),
    };
    tuning::plan(&Machine::detect(), &work, &settings)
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

/// 解压 native 库，返回 `${natives_directory}`。
///
/// 26.x 把它拆成 `java`、`lwjgl`、`jna`、`netty` 几个子目录，只有 `java` 放解压出来的库；
/// 变量本身仍指向上一级，否则 `-Djava.library.path` 会变成 `.../java/java`。
fn prepare_natives(root: &Root, resolved: &Resolved, ctx: &Context) -> Result<PathBuf> {
    let root_dir = root.natives(&resolved.id);
    let mut target = root_dir.clone();
    // 26.x: -Djava.library.path=${natives_directory}/java
    for arg in expand_args(&resolved.arguments.jvm, ctx) {
        if let Some(v) = arg.strip_prefix("-Djava.library.path=${natives_directory}") {
            if let Some(sub) = v.strip_prefix('/')
                && !sub.is_empty()
                && !sub.contains("..")
            {
                target = root_dir.join(sub.replace('/', std::path::MAIN_SEPARATOR_STR));
            }
            break;
        }
    }
    std::fs::create_dir_all(&target).map_err(|e| io(&target, e))?;
    let jars = manifest::native_jars(root, resolved, ctx);
    // 不再先删整个目录：Windows 上同一个版本还开着（或残留进程没退）时 dll 被锁着，删不掉也写不进。
    // 内容一样的文件不动，不一样的先写临时文件再换过去，多出来的旧文件能删就删。
    let mut wanted: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    if jars.is_empty() {
        println!("→ 没有需要解压的 native 库");
    } else {
        println!("→ 解压 native 库（{} 个 jar）…", jars.len());
    }
    for jar in jars {
        let file = std::fs::File::open(&jar).map_err(|e| io(&jar, e))?;
        let mut zip = zip::ZipArchive::new(file)
            .map_err(|e| Error::Install(format!("读取 native 失败 {}: {e}", jar.display())))?;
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
            {
                continue;
            }
            if name_s.contains("..") {
                continue;
            }
            let dest = target.join(&name_s);
            wanted.insert(dest.clone());
            if same_file(&dest, entry.size(), entry.crc32()) {
                continue;
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
            }
            let tmp = dest.with_file_name(format!(
                "{}.part-{}",
                dest.file_name().unwrap_or_default().to_string_lossy(),
                std::process::id()
            ));
            let mut out = std::fs::File::create(&tmp).map_err(|e| io(&tmp, e))?;
            std::io::copy(&mut entry, &mut out).map_err(|e| io(&tmp, e))?;
            drop(out);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if name_s.ends_with(".so") || name_s.ends_with(".dylib") {
                    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
                }
            }
            if let Err(e) = std::fs::rename(&tmp, &dest) {
                let _ = std::fs::remove_file(&tmp);
                return Err(Error::Install(format!(
                    "native 库 {} 被占用，换不了：关掉还开着的这个版本再试（{e}）",
                    dest.display()
                )));
            }
        }
    }
    remove_stale(&root_dir, &wanted);
    Ok(root_dir)
}

/// 已经解压过、大小和 CRC 都一样的文件就不再写。
fn same_file(path: &Path, size: u64, crc: u32) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if meta.len() != size {
        return false;
    }
    let Ok(data) = std::fs::read(path) else {
        return false;
    };
    crc32fast::hash(&data) == crc
}

/// 删掉这次不需要的旧文件（换了版本、换了 LWJGL）；被占用的留着，不影响启动。
fn remove_stale(dir: &Path, wanted: &std::collections::HashSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            remove_stale(&path, wanted);
            let _ = std::fs::remove_dir(&path);
        } else if !wanted.contains(&path) {
            let _ = std::fs::remove_file(&path);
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
        pump(std::io::Cursor::new(bytes), log, None, window.clone());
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
        assert!(diagnose(fabric).unwrap().contains("「Flywheel」"));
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
}
