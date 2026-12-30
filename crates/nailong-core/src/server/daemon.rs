//! 看着一台服务器的守护进程：`cairn-server --serve <id>`。
//!
//! 窗口和它只通过状态目录里的文件说话：命令放进 `cmd/`，状态写在 `status.json`，控制台写进
//! `console.log`。不开端口，关掉、更新或弄崩窗口都不影响服务器；新旧版本之间也能看懂对方。
//! 守护进程活着时一直锁着 `daemon.lock`，所以“在不在”是确切的，不用猜进程号。

use super::console::{self, Event};
use super::world::{self, Operation};
use super::{Data, Server, detect};
use crate::error::{Error, Result, io};
use crate::snapshots;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command as Process, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    Console {
        line: String,
    },
    Stop,
    Restart,
    /// 强制结束：没存盘的会丢。
    Kill,
    Snapshot,
    /// 停服 → 回档 → 再开。
    Operation {
        operation: Operation,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Stopped,
    Starting,
    Running,
    Stopping,
    /// 停着服，正在回档。
    Working,
    /// 崩溃了，等着自动重启。
    Waiting,
    Crashed,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopped => "已停",
            Self::Starting => "启动中",
            Self::Running => "运行中",
            Self::Stopping => "停服中",
            Self::Working => "回档中",
            Self::Waiting => "等待重启",
            Self::Crashed => "崩溃",
        }
    }

    /// Java 进程在跑。
    pub fn alive(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct Status {
    pub state: State,
    pub java_pid: Option<u32>,
    /// 这次开服的时间（Unix 秒）。
    pub started_at: Option<u64>,
    pub ready_secs: Option<f32>,
    pub players: BTreeSet<String>,
    pub tps: Option<f32>,
    /// 上次卡顿：落后多少毫秒、什么时候。
    pub lag: Option<(u64, u64)>,
    pub snapshotting: bool,
    pub last_snapshot: Option<u64>,
    /// 最近一句要给人看的话。
    pub message: Option<String>,
    pub failed: bool,
    pub crashes: u32,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn run_dir(data: &Data, id: &str) -> PathBuf {
    data.state(id).join("run")
}

pub fn console_path(data: &Data, id: &str) -> PathBuf {
    run_dir(data, id).join("console.log")
}

/// 守护进程在不在。
pub fn is_up(data: &Data, id: &str) -> bool {
    let path = run_dir(data, id).join("daemon.lock");
    let Ok(file) = File::options().read(true).write(true).open(path) else {
        return false;
    };
    match file.try_lock() {
        Ok(()) => {
            let _ = file.unlock();
            false
        }
        Err(std::fs::TryLockError::WouldBlock) => true,
        Err(std::fs::TryLockError::Error(_)) => false,
    }
}

/// 现在的状态。守护进程不在时，留下的状态只当历史看。
pub fn status(data: &Data, id: &str) -> Status {
    let path = run_dir(data, id).join("status.json");
    let mut status: Status = std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    if !is_up(data, id) {
        if status.state != State::Crashed {
            status.state = State::Stopped;
        }
        status.java_pid = None;
        status.players.clear();
        status.snapshotting = false;
    }
    status
}

pub fn send(data: &Data, id: &str, command: &Command) -> Result<()> {
    if !is_up(data, id) {
        return Err(Error::Plain("服务器没在运行".into()));
    }
    let dir = run_dir(data, id).join("cmd");
    let name = format!("{:020}-{}.json", nanos(), uuid::Uuid::new_v4().simple());
    let bytes = serde_json::to_vec(command).map_err(|e| Error::Plain(e.to_string()))?;
    crate::paths::write_atomic_private(&dir.join(name), &bytes)
}

fn nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// 从窗口里开服：放到后台，窗口关了也在。
pub fn spawn(data: &Data, server: &Server) -> Result<()> {
    if is_up(data, &server.id) {
        return Err(Error::Plain("服务器已经在运行".into()));
    }
    if snapshots::world_in_use(&server.world_dir()) {
        return Err(Error::Plain(
            "这个世界正被别的服务端使用，先把它停掉".into(),
        ));
    }
    if !server.eula() {
        return Err(Error::Plain("还没同意 EULA".into()));
    }
    prepare(data, &server.id)?;
    let exe = daemon_exe(data, &server.id)?;
    #[cfg(target_os = "linux")]
    let started = systemd_run(data, server, &exe);
    #[cfg(not(target_os = "linux"))]
    let started = false;
    if !started {
        let mut cmd = Process::new(&exe);
        cmd.arg("--serve")
            .arg(&server.id)
            .env("CAIRN_SERVER_DATA", data.dir())
            .current_dir(&server.dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        crate::paths::no_window(&mut cmd);
        cmd.spawn().map_err(|e| io(&exe, e))?;
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    while Instant::now() < deadline {
        if is_up(data, &server.id) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let status = status(data, &server.id);
    Err(Error::Plain(
        status
            .message
            .filter(|_| status.failed)
            .unwrap_or_else(|| "后台进程没有起来".into()),
    ))
}

/// 建好目录，清掉上次没处理的命令。
fn prepare(data: &Data, id: &str) -> Result<()> {
    let dir = run_dir(data, id);
    let cmd = dir.join("cmd");
    let _ = std::fs::remove_dir_all(&cmd);
    std::fs::create_dir_all(&cmd).map_err(|e| io(&cmd, e))?;
    // 能往 cmd/ 里放文件就能执行控制台命令，只留给自己。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| io(&dir, e))?;
    }
    Ok(())
}

fn daemon_exe(data: &Data, id: &str) -> Result<PathBuf> {
    let exe = std::env::current_exe().map_err(|e| io("cairn-server", e))?;
    // 开着的时候程序被更新过，Linux 会在路径后面加 " (deleted)"。
    let text = exe.to_string_lossy();
    let exe = match text.strip_suffix(" (deleted)") {
        Some(path) => PathBuf::from(path),
        None => exe.clone(),
    };
    if !cfg!(windows) {
        return Ok(exe);
    }
    // Windows 上运行中的 exe 换不掉：按版本/代际生成唯一副本名，并清理空闲旧副本。
    let dir = run_dir(data, id);
    let stamp = std::fs::metadata(&exe)
        .ok()
        .map(|m| {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            format!("{}-{mtime}", m.len())
        })
        .unwrap_or_else(|| "0".into());
    let copy_name = format!(
        "cairn-server-daemon-{}-{}.exe",
        crate::paths::sanitize(env!("CARGO_PKG_VERSION")),
        crate::paths::sanitize(&stamp)
    );
    let copy = dir.join(&copy_name);
    if !copy.is_file() {
        let tmp = crate::paths::temp_beside(&copy, "tmp");
        std::fs::copy(&exe, &tmp).map_err(|e| io(&tmp, e))?;
        if let Err(e) = std::fs::rename(&tmp, &copy) {
            let _ = std::fs::remove_file(&tmp);
            if !copy.is_file() {
                return Err(io(&copy, e));
            }
        }
    }
    cleanup_old_daemon_exes(&dir, &copy_name);
    Ok(copy)
}

fn cleanup_old_daemon_exes(dir: &Path, keep_name: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name == keep_name {
            continue;
        }
        if name.starts_with("cairn-server-daemon") && name.ends_with(".exe") {
            // 正在运行的旧副本在 Windows 上删不掉，直接跳过。
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// 用 systemd 的用户服务跑：注销、关机时先给 Java 发停止信号，留时间存盘。
#[cfg(target_os = "linux")]
fn systemd_run(data: &Data, server: &Server, exe: &Path) -> bool {
    let mut cmd = Process::new("systemd-run");
    cmd.args(["--user", "--quiet", "--collect"])
        .arg(format!("--unit=cairn-server-{}", server.id))
        .arg("--description=Cairn 服务器")
        .arg("--property=TimeoutStopSec=180")
        .arg(format!("--working-directory={}", server.dir.display()))
        .arg(format!(
            "--setenv=CAIRN_SERVER_DATA={}",
            data.dir().display()
        ))
        .arg("--")
        .arg(exe)
        .arg("--serve")
        .arg(&server.id)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd.status().is_ok_and(|s| s.success())
}

/// 守护进程的入口：服务器停了才返回。
pub fn serve(data: &Data, id: &str) -> Result<()> {
    serve_with(data, id, &|data, server| {
        let runtime = detect::detect(&server.dir)
            .ok_or_else(|| Error::Plain("这个文件夹里没有能开的服务端".into()))?;
        let javas = crate::java::find_all(&data.root());
        let java = detect::choose_java(
            &server.dir,
            &runtime,
            server.settings.java.as_deref(),
            &javas,
        )?;
        Ok(detect::command(&server.dir, &runtime, &java))
    })
}

type MakeCommand<'a> = &'a dyn Fn(&Data, &Server) -> Result<Process>;

fn serve_with(data: &Data, id: &str, make: MakeCommand<'_>) -> Result<()> {
    let server = data.get(id)?;
    let dir = run_dir(data, id);
    std::fs::create_dir_all(dir.join("cmd")).map_err(|e| io(&dir, e))?;
    let lock_path = dir.join("daemon.lock");
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|e| io(&lock_path, e))?;
    // 窗口查「在不在」时会锁一下，多试几次，别把它当成另一个守护进程；
    // 遇到不支持文件锁的系统（Unsupported）温和降级，绝不误报“已在运行”。
    let mut tries = 0;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) => {
                tries += 1;
                if tries > 20 {
                    return Err(Error::Plain("服务器已经在运行".into()));
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
                return Err(Error::Plain(
                    "当前文件系统不支持文件锁，无法可靠管理后台服务器".into(),
                ));
            }
            Err(std::fs::TryLockError::Error(e)) => return Err(io(&lock_path, e)),
        }
    }
    let mut daemon = Daemon {
        data,
        server,
        status: Status {
            state: State::Starting,
            started_at: Some(now()),
            java_pid: None,
            last_snapshot: last_snapshot(data, id),
            message: None,
            failed: false,
            ..Status::default()
        },
        dirty: true,
        wrote: Instant::now(),
        crash_times: Vec::new(),
        last_daily: None,
        last_settings: Instant::now(),
    };
    // 在调用 Java 探测之前立刻落盘 Starting，避免重启曾崩溃的服务器时旧 Crashed 误导前端。
    daemon.write_status();
    let result = daemon.run(make);
    if let Err(e) = &result {
        daemon.say(&e.to_string(), true);
        if daemon.status.state != State::Crashed {
            daemon.status.state = State::Stopped;
        }
        daemon.status.java_pid = None;
        daemon.write_status();
    }
    result
}

fn last_snapshot(data: &Data, id: &str) -> Option<u64> {
    let server = data.get(id).ok()?;
    snapshots::summary(&data.state(id), &server.level_name())
        .ok()?
        .1
}

enum Next {
    Stop,
    Restart,
    Operation(Operation),
    Crashed(String),
}

enum Input {
    Line(String),
    Backup(std::result::Result<u64, String>),
}

/// 开着服做快照的进度。
enum Snapshotting {
    /// 已经让它写盘，等那句“写完了”。
    Saving(Instant),
    Copying,
}

struct Daemon<'a> {
    data: &'a Data,
    server: Server,
    status: Status,
    dirty: bool,
    wrote: Instant,
    crash_times: Vec<Instant>,
    /// 今天已经定时重启过（哪一天）。
    last_daily: Option<chrono::NaiveDate>,
    last_settings: Instant,
}

/// 等写盘最多这么久；超过就放弃这次快照。
const SAVE_TIMEOUT: Duration = Duration::from_secs(120);
const RESTART_DELAY: Duration = Duration::from_secs(10);

impl Daemon<'_> {
    fn run(&mut self, make: MakeCommand<'_>) -> Result<()> {
        loop {
            match self.session(make)? {
                Next::Stop => {
                    self.set(State::Stopped);
                    self.write_status();
                    return Ok(());
                }
                Next::Restart => {}
                Next::Operation(op) => {
                    self.set(State::Working);
                    self.write_status();
                    match world::perform(self.data, &self.server, &op) {
                        Ok(text) => self.say(&text, false),
                        Err(e) => self.say(&format!("回档失败: {e}"), true),
                    }
                }
                Next::Crashed(why) => {
                    self.status.crashes += 1;
                    let ready = self.status.ready_secs.is_some();
                    self.crash_times.push(Instant::now());
                    self.crash_times
                        .retain(|t| t.elapsed() < Duration::from_secs(600));
                    // 没开起来过，或者短时间里一直崩：再试也没用。
                    let again = self.server.settings.restart_on_crash
                        && ready
                        && self.crash_times.len() < 3;
                    if !again {
                        self.set(State::Crashed);
                        self.say(&why, true);
                        self.write_status();
                        return Ok(());
                    }
                    self.set(State::Waiting);
                    self.say(&format!("{why}，10 秒后重启"), true);
                    if self.wait_restart() {
                        self.set(State::Stopped);
                        self.write_status();
                        return Ok(());
                    }
                }
            }
        }
    }

    /// 等着自动重启；期间点了停服返回 true。
    fn wait_restart(&mut self) -> bool {
        let until = Instant::now() + RESTART_DELAY;
        while Instant::now() < until {
            for command in self.commands() {
                if matches!(command, Command::Stop | Command::Kill) {
                    return true;
                }
            }
            self.write_if_needed();
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// 开一次服，直到它退出。
    fn session(&mut self, make: MakeCommand<'_>) -> Result<Next> {
        self.reload_settings();
        self.status = Status {
            state: State::Starting,
            started_at: Some(now()),
            last_snapshot: self.status.last_snapshot,
            crashes: self.status.crashes,
            message: self.status.message.take(),
            failed: self.status.failed,
            ..Status::default()
        };
        let mut log = self.open_console()?;
        let mut cmd = make(self.data, &self.server)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = SystemTime::now();
        let mut child = cmd
            .spawn()
            .map_err(|e| Error::Plain(format!("没能启动 Java: {e}")))?;
        self.status.java_pid = Some(child.id());
        self.write_status();
        let mut stdin = child.stdin.take();
        let (tx, rx) = mpsc::channel();
        let mut pumps = Vec::new();
        if let Some(out) = child.stdout.take() {
            pumps.push(pump(out, tx.clone()));
        }
        if let Some(err) = child.stderr.take() {
            pumps.push(pump(err, tx.clone()));
        }

        let mut next: Option<Next> = None;
        let mut stop_at: Option<Instant> = None;
        let mut saw_stopping = false;
        let mut killed = false;
        let mut snapshotting: Option<Snapshotting> = None;
        let exit = loop {
            let mut inputs = Vec::new();
            if let Ok(first) = rx.recv_timeout(Duration::from_millis(100)) {
                inputs.push(first);
                // 启动时一秒几千行：一次收完再写。
                inputs.extend(rx.try_iter().take(5000));
            }
            for input in inputs {
                match input {
                    Input::Line(line) => {
                        let _ = writeln!(log.file, "{line}");
                        log.bytes += line.len() as u64 + 1;
                        match console::event(&line) {
                            Some(Event::Saved)
                                if matches!(snapshotting, Some(Snapshotting::Saving(_))) =>
                            {
                                snapshotting = Some(Snapshotting::Copying);
                                self.copy_world(tx.clone());
                            }
                            Some(Event::Stopping) => {
                                saw_stopping = true;
                                self.set(State::Stopping);
                            }
                            Some(event) => self.on_event(event),
                            None => {}
                        }
                    }
                    Input::Backup(result) => {
                        snapshotting = None;
                        self.status.snapshotting = false;
                        write_line(&mut stdin, "save-on");
                        match result {
                            Ok(at) => {
                                self.status.last_snapshot = Some(at);
                                self.say("快照完成", false);
                            }
                            Err(e) => self.say(&format!("快照失败: {e}"), true),
                        }
                    }
                }
            }
            if log.bytes > 32 * 1024 * 1024 {
                log = self.open_console()?;
            }
            if let Some(Snapshotting::Saving(since)) = snapshotting
                && since.elapsed() > SAVE_TIMEOUT
            {
                snapshotting = None;
                self.status.snapshotting = false;
                write_line(&mut stdin, "save-on");
                self.say("快照没做成：服务器两分钟没写完盘", true);
            }

            for command in self.commands() {
                match command {
                    Command::Console { line } => write_line(&mut stdin, &line),
                    Command::Kill => {
                        killed = true;
                        next.get_or_insert(Next::Stop);
                        let _ = child.kill();
                    }
                    Command::Snapshot => {
                        self.begin_snapshot(&mut stdin, &mut snapshotting, stop_at.is_some());
                    }
                    Command::Stop => {
                        next = Some(Next::Stop);
                        stop_at.get_or_insert(Instant::now());
                    }
                    Command::Restart => {
                        next = Some(Next::Restart);
                        stop_at.get_or_insert(Instant::now());
                    }
                    Command::Operation { operation } => {
                        next = Some(Next::Operation(operation));
                        write_line(
                            &mut stdin,
                            if cfg!(windows) {
                                "say Rolling back, server restarts in 5 seconds"
                            } else {
                                "say 5 秒后停服回档"
                            },
                        );
                        stop_at.get_or_insert(Instant::now() + Duration::from_secs(5));
                    }
                }
            }
            if stop_at.is_none() && self.status.state == State::Running {
                if self.daily_due() {
                    next = Some(Next::Restart);
                    write_line(
                        &mut stdin,
                        if cfg!(windows) {
                            "say Scheduled restart in 30 seconds"
                        } else {
                            "say 30 秒后定时重启"
                        },
                    );
                    stop_at = Some(Instant::now() + Duration::from_secs(30));
                } else if self.snapshot_due() {
                    self.begin_snapshot(&mut stdin, &mut snapshotting, false);
                }
            }
            // 快照正在读世界时不停服，做完再停。
            if let Some(at) = stop_at
                && Instant::now() >= at
                && snapshotting.is_none()
                && self.status.state != State::Stopping
            {
                write_line(&mut stdin, "stop");
                self.set(State::Stopping);
            }
            self.write_if_needed();
            if let Some(exit) = child.try_wait().map_err(|e| io("java", e))? {
                break exit;
            }
        };
        // 剩下的输出收完。
        for input in wait_rest(&rx, pumps, tx) {
            match input {
                Input::Line(line) => {
                    let _ = writeln!(log.file, "{line}");
                    saw_stopping |= console::event(&line) == Some(Event::Stopping);
                }
                Input::Backup(Ok(at)) => self.status.last_snapshot = Some(at),
                Input::Backup(Err(_)) => {}
            }
        }
        self.status.java_pid = None;
        self.status.players.clear();
        self.status.snapshotting = false;
        let report = new_crash_report(&self.server.dir, started);
        let clean = exit.success() && saw_stopping && report.is_none();
        if killed {
            return Ok(Next::Stop);
        }
        Ok(match next {
            Some(next) => next,
            // 游戏里有人用了 /stop。
            None if clean => Next::Stop,
            None => Next::Crashed(match report {
                Some(path) => {
                    let text = std::fs::read_to_string(path).unwrap_or_default();
                    let crash = console::crash_report(&text);
                    if crash.suspects.is_empty() {
                        format!("服务器崩溃：{}", crash.description)
                    } else {
                        format!(
                            "服务器崩溃：{}，可能和 {} 有关",
                            crash.description,
                            crash.suspects.join("、")
                        )
                    }
                }
                None if self.status.ready_secs.is_none() => "没能开起来".into(),
                None => "服务器意外退出".into(),
            }),
        })
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Ready(secs) => {
                self.status.ready_secs = Some(secs);
                self.set(State::Running);
                self.status.message = None;
                self.status.failed = false;
            }
            Event::Joined(name) => {
                self.status.players.insert(name);
            }
            Event::Left(name) => {
                self.status.players.remove(&name);
            }
            Event::Lag(ms) => self.status.lag = Some((ms, now())),
            Event::Tps(tps) => self.status.tps = Some(tps),
            Event::Saved | Event::Stopping => return,
        }
        self.dirty = true;
    }

    fn begin_snapshot(
        &mut self,
        stdin: &mut Option<ChildStdin>,
        snapshotting: &mut Option<Snapshotting>,
        stopping: bool,
    ) {
        if snapshotting.is_some() || stopping || self.status.state != State::Running {
            return;
        }
        write_line(stdin, "save-off");
        write_line(stdin, "save-all flush");
        *snapshotting = Some(Snapshotting::Saving(Instant::now()));
        self.status.snapshotting = true;
        self.dirty = true;
    }

    fn copy_world(&self, tx: mpsc::Sender<Input>) {
        let (data, server) = (self.data.clone(), self.server.clone());
        std::thread::spawn(move || {
            let result = world::backup(&data, &server, None)
                .map(|s| s.created_at)
                .map_err(|e| e.to_string());
            let _ = tx.send(Input::Backup(result));
        });
    }

    fn snapshot_due(&self) -> bool {
        let minutes = self.server.settings.snapshot_minutes;
        if minutes == 0 || self.status.snapshotting {
            return false;
        }
        let since = self
            .status
            .last_snapshot
            .max(self.status.started_at)
            .unwrap_or(0);
        now().saturating_sub(since) >= minutes * 60
    }

    fn daily_due(&mut self) -> bool {
        use chrono::Timelike;
        let Some(at) = self.server.settings.daily_restart else {
            return false;
        };
        let time = chrono::Local::now();
        let minute = time.hour() * 60 + time.minute();
        // 只在那一分钟里触发；刚开的不算。
        if minute != at || self.last_daily == Some(time.date_naive()) {
            return false;
        }
        self.last_daily = Some(time.date_naive());
        now().saturating_sub(self.status.started_at.unwrap_or(0)) > 300
    }

    fn open_console(&self) -> Result<Log> {
        let path = console_path(self.data, &self.server.id);
        let previous = path.with_file_name("console.prev.log");
        let _ = std::fs::rename(&path, previous);
        let file = File::create(&path).map_err(|e| io(&path, e))?;
        Ok(Log { file, bytes: 0 })
    }

    fn commands(&mut self) -> Vec<Command> {
        let dir = run_dir(self.data, &self.server.id).join("cmd");
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .collect();
        files.sort();
        let mut out = Vec::new();
        for path in files {
            let bytes = std::fs::read(&path);
            // 先删再做：删不掉的不执行，免得同一条命令反复执行。
            if std::fs::remove_file(&path).is_err() {
                continue;
            }
            if let Some(command) = bytes.ok().and_then(|b| serde_json::from_slice(&b).ok()) {
                out.push(command);
            }
        }
        if self.last_settings.elapsed() > Duration::from_secs(5) {
            self.reload_settings();
        }
        out
    }

    fn reload_settings(&mut self) {
        self.last_settings = Instant::now();
        if let Ok(server) = self.data.get(&self.server.id) {
            self.server = server;
        }
    }

    fn set(&mut self, state: State) {
        if self.status.state != state {
            self.status.state = state;
            self.dirty = true;
        }
    }

    fn say(&mut self, text: &str, failed: bool) {
        self.status.message = Some(text.to_string());
        self.status.failed = failed;
        self.dirty = true;
    }

    fn write_if_needed(&mut self) {
        if self.dirty && self.wrote.elapsed() > Duration::from_millis(200) {
            self.write_status();
        }
    }

    fn write_status(&mut self) {
        self.dirty = false;
        self.wrote = Instant::now();
        let path = run_dir(self.data, &self.server.id).join("status.json");
        if let Ok(bytes) = serde_json::to_vec(&self.status)
            && crate::paths::write_volatile(&path, &bytes).is_err()
        {
            // Windows 上正好有人在读时换不掉，下一轮再写。
            self.dirty = true;
        }
    }
}

struct Log {
    file: File,
    bytes: u64,
}

fn write_line(stdin: &mut Option<ChildStdin>, line: &str) {
    let line: String = line.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    if let Some(pipe) = stdin {
        let _ = pipe.write_all(format!("{line}\n").as_bytes());
        let _ = pipe.flush();
    }
}

fn pump(
    stream: impl std::io::Read + Send + 'static,
    tx: mpsc::Sender<Input>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    let line = String::from_utf8_lossy(&buf);
                    let line = strip_ansi(line.trim_end_matches(['\n', '\r']));
                    if tx.send(Input::Line(line)).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

/// 去掉终端颜色代码。
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.next_if_eq(&'[').is_some() {
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 进程退出后把剩下的输出和还没做完的快照收完。孙进程占着管道时不一直等。
fn wait_rest(
    rx: &mpsc::Receiver<Input>,
    pumps: Vec<std::thread::JoinHandle<()>>,
    tx: mpsc::Sender<Input>,
) -> Vec<Input> {
    drop(tx);
    let mut out = Vec::new();
    let mut quiet = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(input) => {
                quiet = Instant::now();
                out.push(input);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let done = pumps.iter().all(|p| p.is_finished());
                // 两条管道都关了还没断开，是快照线程还在跑，等它。
                if !done && quiet.elapsed() > Duration::from_secs(3) {
                    break;
                }
            }
        }
    }
    out
}

/// 这次开服之后写的崩溃报告。
fn new_crash_report(dir: &Path, since: SystemTime) -> Option<PathBuf> {
    std::fs::read_dir(dir.join("crash-reports"))
        .ok()?
        .flatten()
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .filter(|(t, _)| *t >= since)
        .max_by_key(|(t, _)| *t)
        .map(|(_, p)| p)
}

/// 进程实际占的内存（MB）。
pub fn memory_mb(pid: u32) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
        let kb: u64 = text
            .lines()
            .find_map(|l| l.strip_prefix("VmRSS:"))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()?;
        Some(kb / 1024)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = pid;
        None
    }
}

/// 试开服用：开起来就停，返回控制台全文和有没有开起来。
pub fn trial(
    mut cmd: Process,
    limit: Duration,
    cancelled: &dyn Fn() -> bool,
    on_line: &dyn Fn(&str),
) -> Result<(bool, String)> {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child: Child = cmd
        .spawn()
        .map_err(|e| Error::Plain(format!("没能启动 Java: {e}")))?;
    let mut stdin = child.stdin.take();
    let (tx, rx) = mpsc::channel();
    let mut pumps = Vec::new();
    if let Some(out) = child.stdout.take() {
        pumps.push(pump(out, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        pumps.push(pump(err, tx.clone()));
    }
    let begin = Instant::now();
    let mut text = String::new();
    let mut ready = false;
    let mut stop_sent: Option<Instant> = None;
    loop {
        if let Ok(Input::Line(line)) = rx.recv_timeout(Duration::from_millis(100)) {
            on_line(&line);
            if matches!(console::event(&line), Some(Event::Ready(_))) {
                ready = true;
            }
            text.push_str(&line);
            text.push('\n');
        }
        let give_up = cancelled() || begin.elapsed() > limit;
        if (ready || give_up) && stop_sent.is_none() {
            write_line(&mut stdin, "stop");
            stop_sent = Some(Instant::now());
        }
        if stop_sent
            .is_some_and(|t| t.elapsed() > Duration::from_secs(if ready { 120 } else { 15 }))
        {
            let _ = child.kill();
        }
        if child.try_wait().map_err(|e| io("java", e))?.is_some() {
            break;
        }
    }
    for input in wait_rest(&rx, pumps, tx) {
        if let Input::Line(line) = input {
            text.push_str(&line);
            text.push('\n');
        }
    }
    if cancelled() {
        return Err(Error::Cancelled);
    }
    Ok((ready, text))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::server::{Settings, test_dir};

    /// 假的服务端：会应答写盘、停服，`boom` 会崩。
    const FAKE: &str = r#"
P='[00:00:00] [Server thread/INFO]: '
echo "${P}Done (1.5s)! For help"
while read line; do
  echo "${P}got $line" >> "$0.log"
  case "$line" in
    stop) echo "${P}Stopping server"; exit 0;;
    "save-all flush") echo "${P}Saved the game";;
    boom) exit 3;;
    join) echo "${P}Alex joined the game";;
  esac
done
"#;

    fn setup(tag: &str) -> (PathBuf, Data, Server) {
        let base = test_dir(tag);
        let dir = base.join("srv");
        std::fs::create_dir_all(dir.join("world")).unwrap();
        std::fs::write(dir.join("world/level.dat"), "one").unwrap();
        std::fs::write(dir.join("eula.txt"), "eula=true").unwrap();
        std::fs::write(dir.join("fake.sh"), FAKE).unwrap();
        let data = Data::new(base.join("data"));
        let server = Server {
            hidden: false,
            id: "s1".into(),
            name: "s".into(),
            dir,
            settings: Settings {
                snapshot_minutes: 0,
                ..Settings::default()
            },
        };
        data.save(std::slice::from_ref(&server)).unwrap();
        prepare(&data, "s1").unwrap();
        (base, data, server)
    }

    fn start(data: &Data) -> std::thread::JoinHandle<Result<()>> {
        let data = data.clone();
        std::thread::spawn(move || {
            serve_with(&data, "s1", &|_, server| {
                let mut cmd = Process::new("sh");
                cmd.arg(server.dir.join("fake.sh")).current_dir(&server.dir);
                Ok(cmd)
            })
        })
    }

    fn until(data: &Data, what: &str, f: impl Fn(&Status) -> bool) -> Status {
        let end = Instant::now() + Duration::from_secs(15);
        loop {
            let s = status(data, "s1");
            if f(&s) {
                return s;
            }
            assert!(Instant::now() < end, "等不到 {what}: {s:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn start_console_snapshot_and_stop() {
        let (base, data, server) = setup("daemon");
        let thread = start(&data);
        until(&data, "运行", |s| s.state == State::Running);
        assert!(is_up(&data, "s1"));
        assert!(start(&data).join().unwrap().is_err(), "同一台只能有一个");
        send(
            &data,
            "s1",
            &Command::Console {
                line: "join\nstop".into(),
            },
        )
        .unwrap();
        send(
            &data,
            "s1",
            &Command::Console {
                line: "join".into(),
            },
        )
        .unwrap();
        until(&data, "玩家", |s| s.players.contains("Alex"));
        send(&data, "s1", &Command::Snapshot).unwrap();
        until(&data, "快照", |s| {
            s.last_snapshot.is_some() && !s.snapshotting
        });
        assert_eq!(world::list(&data, &server).unwrap().len(), 1);
        send(&data, "s1", &Command::Stop).unwrap();
        thread.join().unwrap().unwrap();
        assert!(!is_up(&data, "s1"));
        assert_eq!(status(&data, "s1").state, State::Stopped);
        let log = std::fs::read_to_string(server.dir.join("fake.sh.log")).unwrap();
        let order: Vec<&str> = log.lines().filter(|l| l.contains("save")).collect();
        assert!(order[0].ends_with("save-off") && order.last().unwrap().ends_with("save-on"));
        assert!(log.contains("got joinstop"), "换行拼不出第二条命令");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn rollback_stops_restores_and_restarts() {
        let (base, data, server) = setup("rollback");
        let snap = world::backup(&data, &server, None).unwrap();
        std::fs::write(server.world_dir().join("level.dat"), "two").unwrap();
        let thread = start(&data);
        until(&data, "运行", |s| s.state == State::Running);
        let operation = Operation::Whole { id: snap.id };
        send(&data, "s1", &Command::Operation { operation }).unwrap();
        until(&data, "回档后又开起来", |s| {
            s.state == State::Running
                && std::fs::read_to_string(server.world_dir().join("level.dat"))
                    .is_ok_and(|t| t == "one")
        });
        send(&data, "s1", &Command::Stop).unwrap();
        thread.join().unwrap().unwrap();
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn crash_waits_and_stop_cancels_the_restart() {
        let (base, data, _) = setup("crash");
        let thread = start(&data);
        until(&data, "运行", |s| s.state == State::Running);
        send(
            &data,
            "s1",
            &Command::Console {
                line: "boom".into(),
            },
        )
        .unwrap();
        let s = until(&data, "等待重启", |s| s.state == State::Waiting);
        assert!(s.failed && s.crashes == 1);
        send(&data, "s1", &Command::Stop).unwrap();
        thread.join().unwrap().unwrap();
        assert_eq!(status(&data, "s1").state, State::Stopped);
        assert!(send(&data, "s1", &Command::Stop).is_err(), "没在跑就说清楚");
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_server_that_never_starts_is_not_restarted() {
        let (base, data, server) = setup("nostart");
        std::fs::write(server.dir.join("fake.sh"), "echo broken; exit 1").unwrap();
        start(&data).join().unwrap().unwrap();
        let s = status(&data, "s1");
        assert_eq!(s.state, State::Crashed);
        assert_eq!(s.crashes, 1);
        std::fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn ansi_colors_are_dropped() {
        assert_eq!(strip_ansi("\u{1b}[32m[a]\u{1b}[0m b"), "[a] b");
    }
}
