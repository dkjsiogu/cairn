//! 按电脑配置、Java 版本和 Mod 数量算出游戏的堆大小和 GC 参数。
//!
//! 取值和依据见 `docs/design/19-jvm-tuning.md`。这里只放已在对应 Java 版本上
//! 验证过的参数：JVM 遇到不认识的参数会直接拒绝启动。

use crate::error::Result;
use crate::java::{self, JavaRuntime};
use crate::manifest::{self, Context, Resolved};
use crate::paths::Root;
use std::collections::HashSet;
use std::path::Path;

/// 自动模式最多给这么大的堆。再大只会让每次回收停得更久。
const AUTO_MAX_MB: u32 = 12 * 1024;
const AUTO_MIN_MB: u32 = 2048;
const MIN_HEAP_MB: u32 = 1024;
/// 32 位 Java 的地址空间放不下更大的堆。
const MAX_32BIT_MB: u32 = 1024;
/// 读不到电脑内存时沿用以前的默认值。
const UNKNOWN_MACHINE_MB: u32 = 4096;
/// 实验参数只在验证过的 Java 版本上使用；更新的版本只用正式参数。
const NEWEST_VERIFIED_JAVA: u32 = 25;

/// 自动选 ZGC 的门槛：分代 ZGC、足够的核和内存，而且堆大到 G1 的混合回收开始明显。
const ZGC_MIN_JAVA: u32 = 21;
const ZGC_MIN_THREADS: usize = 12;
const ZGC_MIN_TOTAL_MB: u32 = 24 * 1024;
const ZGC_MIN_HEAP_MB: u32 = 8 * 1024;

/// G1 至少给新生代 20%、预留 20%，存活数据最多占堆的 60%。
const G1_LIVE_SHARE: f32 = 0.6;
/// ZGC 并发回收时还要接住新分配，存活数据最多占一半。
const ZGC_LIVE_SHARE: f32 = 0.5;
/// 玩过之后存活数据到这么多，就看通用测试「大型整合包」那一档（测的是 3 GB）的结论。
pub const LARGE_TIER_LIVE_MB: u32 = 2048;
/// 没玩过时按公式：需要量到这么多（约 130 个 Forge Mod）才算大型整合包。公式本身偏宽松。
pub const LARGE_TIER_NEED_MB: u32 = 6144;

#[derive(Debug, Clone, Copy, Default)]
pub struct Machine {
    /// 物理内存，MB；读不到时为 None。
    pub total_mb: Option<u32>,
    /// 此刻可用的内存，MB。
    pub available_mb: Option<u32>,
    /// 逻辑处理器数，含超线程。
    pub threads: usize,
}

impl Machine {
    pub fn detect() -> Self {
        let (total_mb, available_mb) = memory();
        let threads = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        Self {
            total_mb,
            available_mb,
            threads,
        }
    }
}

#[cfg(target_os = "linux")]
fn memory() -> (Option<u32>, Option<u32>) {
    match std::fs::read_to_string("/proc/meminfo") {
        Ok(text) => parse_meminfo(&text),
        Err(_) => (None, None),
    }
}

#[cfg(any(target_os = "linux", test))]
fn parse_meminfo(text: &str) -> (Option<u32>, Option<u32>) {
    let field = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name))
            .and_then(|rest| {
                rest.trim()
                    .trim_end_matches("kB")
                    .trim()
                    .parse::<u64>()
                    .ok()
            })
            .map(|kb| (kb / 1024) as u32)
    };
    (field("MemTotal:"), field("MemAvailable:"))
}

#[cfg(windows)]
fn memory() -> (Option<u32>, Option<u32>) {
    #[repr(C)]
    #[allow(dead_code)]
    struct MemoryStatusEx {
        length: u32,
        memory_load: u32,
        total_phys: u64,
        avail_phys: u64,
        total_page_file: u64,
        avail_page_file: u64,
        total_virtual: u64,
        avail_virtual: u64,
        avail_extended_virtual: u64,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
    }
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    // SAFETY: 布局与 MEMORYSTATUSEX 一致，dwLength 已按要求填好。
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return (None, None);
    }
    let mb = |bytes: u64| Some((bytes / 1024 / 1024) as u32);
    (mb(status.total_phys), mb(status.avail_phys))
}

#[cfg(target_os = "macos")]
fn memory() -> (Option<u32>, Option<u32>) {
    let total = std::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|text| text.trim().parse::<u64>().ok())
        .map(|bytes| (bytes / 1024 / 1024) as u32);
    (total, None)
}

#[cfg(not(any(target_os = "linux", windows, target_os = "macos")))]
fn memory() -> (Option<u32>, Option<u32>) {
    (None, None)
}

/// 设置里的回收器选项。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum GcChoice {
    #[default]
    Auto,
    G1,
    Zgc,
}

impl GcChoice {
    pub const ALL: [GcChoice; 3] = [GcChoice::Auto, GcChoice::G1, GcChoice::Zgc];

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::G1 => "G1",
            Self::Zgc => "ZGC",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::G1 => "g1",
            Self::Zgc => "zgc",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.to_ascii_lowercase().as_str() {
            "g1" => Self::G1,
            "zgc" => Self::Zgc,
            _ => Self::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loader {
    Vanilla,
    Fabric,
    Forge,
}

impl Loader {
    pub fn from_main_class(main_class: &str) -> Self {
        let main = main_class.to_ascii_lowercase();
        if main.contains("fabricmc") || main.contains("quiltmc") {
            Self::Fabric
        } else if [
            "forge",
            "neoforged",
            "modlauncher",
            "bootstraplauncher",
            "launchwrapper",
        ]
        .iter()
        .any(|key| main.contains(key))
        {
            Self::Forge
        } else {
            Self::Vanilla
        }
    }

    /// 先看主类；主类是自定义的启动器（整合包常这样）时，再看库里有没有加载器。
    pub fn detect(resolved: &Resolved) -> Self {
        let by_main = Self::from_main_class(&resolved.main_class);
        if by_main != Self::Vanilla {
            return by_main;
        }
        let has = |prefix: &str| {
            resolved
                .libraries
                .iter()
                .any(|l| l.name.starts_with(prefix))
        };
        if has("net.fabricmc:fabric-loader:") || has("org.quiltmc:quilt-loader:") {
            Self::Fabric
        } else if has("net.minecraftforge:forge:")
            || has("net.minecraftforge:fmlloader:")
            || has("net.neoforged:")
        {
            Self::Forge
        } else {
            Self::Vanilla
        }
    }
}

/// 这次启动要跑的东西。
#[derive(Debug, Clone)]
pub struct Workload {
    pub java_major: u32,
    pub java_64bit: bool,
    pub graal: bool,
    pub loader: Loader,
    /// `mods` 目录里启用的 jar 数量；原版为 0。
    pub mods: usize,
    /// 版本文件 `default-user-jvm` 里 Mojang 给官方启动器的默认参数（26.1 起才有），
    /// 已按当前系统筛过规则。
    pub official: Vec<String>,
}

impl Workload {
    pub fn new(java: &JavaRuntime, resolved: &Resolved, game_dir: &Path) -> Self {
        let loader = Loader::detect(resolved);
        let mods = if loader == Loader::Vanilla {
            0
        } else {
            count_mods(&game_dir.join("mods"))
        };
        Self {
            java_major: java.major,
            java_64bit: java.is_64bit(),
            graal: java.is_graal(),
            loader,
            mods,
            official: crate::launch::expand_args(
                &resolved.arguments.default_user_jvm,
                &Context::current(),
            ),
        }
    }

    fn official_has(&self, flag: &str) -> bool {
        self.official.iter().any(|arg| arg == flag)
    }
}

/// 按启动时会选中的 Java 读出负载，界面用它预览参数。
/// `chosen` 是这个版本指定的 Java；None 时和启动一样按版本要求自动选。
pub fn workload(
    root: &Root,
    profile: &str,
    game_dir: &Path,
    javas: &[JavaRuntime],
    chosen: Option<&JavaRuntime>,
) -> Result<(Workload, JavaRuntime)> {
    let resolved = manifest::resolve(root, profile, &Context::current())?;
    let java = match chosen {
        Some(java) => java.clone(),
        None => java::select(crate::launch::required_java(&resolved), javas)?,
    };
    Ok((Workload::new(&java, &resolved, game_dir), java))
}

fn count_mods(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(".jar")
        })
        .count()
}

/// 用户在设置里能改的部分。
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// 手动指定的最大堆，MB；None 表示自动。
    pub memory_mb: Option<u32>,
    /// 手动指定的初始堆，MB；None 时按内存是否宽裕决定。
    pub min_memory_mb: Option<u32>,
    pub gc: GcChoice,
    /// 用户自己写的 JVM 参数。排在最后，和自动参数冲突时以它为准。
    pub extra: Vec<String>,
    /// 通用测试对这台电脑上这个 Java 的结论；有它时，自动回收器按它选。
    pub bench: Option<BenchVerdict>,
    /// 这个版本玩过之后从 GC 日志里学到的；有它时，自动内存按它算。
    pub learned: Option<Learned>,
    /// 其他运行中会话已预留的堆内存总量（MB）；单会话为 0。
    pub reserved_mb: u32,
}

/// 一条运行中会话的内存预留记录（使用全局唯一 `reservation_id` 与进程启动时间戳防 PID 复用）。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MemoryReservation {
    pub reservation_id: String,
    pub pid: u32,
    #[serde(default)]
    pub owner_start_id: u64,
    pub heap_mb: u32,
    pub started_at: u64,
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default)]
    pub game_dir_key: Option<String>,
}

/// 原子预占位 RAII 守卫：Drop 时自动释放临时预留，除非移交给运行中会话。
pub struct ReservationGuard {
    root: Root,
    reservation_id: String,
    active: bool,
}

impl ReservationGuard {
    pub fn reservation_id(&self) -> &str {
        &self.reservation_id
    }

    /// 交由长生命周期子进程（已更新为真实 JVM PID）托管后调用，避免 Drop 提前释放。
    pub fn disarm(mut self) -> String {
        self.active = false;
        std::mem::take(&mut self.reservation_id)
    }
}

impl Drop for ReservationGuard {
    fn drop(&mut self) {
        if self.active && !self.reservation_id.is_empty() {
            release_memory_id(&self.root, &self.reservation_id);
        }
    }
}

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
struct MemoryLedger {
    #[serde(default)]
    entries: Vec<MemoryReservation>,
}

const RESERVATION_TTL_SECS: u64 = 24 * 3600;

fn ledger_path(root: &Root) -> std::path::PathBuf {
    root.cache().join("memory-reservations.json")
}

fn ledger_lock_path(root: &Root) -> std::path::PathBuf {
    root.cache().join("memory-reservations.lock")
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(target_os = "linux")]
    {
        let stat_path = format!("/proc/{pid}/stat");
        match std::fs::read_to_string(&stat_path) {
            Ok(text) => {
                // 跳过括号里的 comm，后面第一个字段是进程状态（Z 为僵尸）。
                if let Some(after) = text.rsplit_once(')').map(|(_, r)| r.trim_start()) {
                    return !after.starts_with('Z');
                }
                true
            }
            Err(_) => false,
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        unsafe extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        const EPERM: i32 = 1;
        if pid > i32::MAX as u32 {
            return false;
        }
        let rc = unsafe { kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(EPERM)
    }
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(
                dw_desired_access: u32,
                b_inherit_handle: i32,
                dw_process_id: u32,
            ) -> *mut core::ffi::c_void;
            fn GetExitCodeProcess(h_process: *mut core::ffi::c_void, lp_exit_code: *mut u32)
            -> i32;
            fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
        }
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        const ERROR_ACCESS_DENIED: i32 = 5;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return std::io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED);
        }
        let mut code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut code) };
        unsafe { CloseHandle(handle) };
        ok != 0 && code == STILL_ACTIVE
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

fn load_ledger(root: &Root) -> MemoryLedger {
    std::fs::read(ledger_path(root))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn process_start_id(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let after = text.rsplit_once(')')?.1.trim_start();
    // 跳过 pid/comm 之后，索引 19 即第 22 字段 starttime。
    after.split_whitespace().nth(19)?.parse::<u64>().ok()
}

#[cfg(windows)]
fn process_start_id(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(
            dw_desired_access: u32,
            b_inherit_handle: i32,
            dw_process_id: u32,
        ) -> *mut core::ffi::c_void;
        fn GetProcessTimes(
            h_process: *mut core::ffi::c_void,
            lp_creation_time: *mut FileTime,
            lp_exit_time: *mut FileTime,
            lp_kernel_time: *mut FileTime,
            lp_user_time: *mut FileTime,
        ) -> i32;
        fn CloseHandle(h_object: *mut core::ffi::c_void) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let mut create = FileTime { low: 0, high: 0 };
    let mut exit = FileTime { low: 0, high: 0 };
    let mut kernel = FileTime { low: 0, high: 0 };
    let mut user = FileTime { low: 0, high: 0 };
    let ok = unsafe { GetProcessTimes(handle, &mut create, &mut exit, &mut kernel, &mut user) };
    unsafe { CloseHandle(handle) };
    if ok == 0 {
        return None;
    }
    Some(((create.high as u64) << 32) | (create.low as u64))
}

#[cfg(not(any(target_os = "linux", windows)))]
fn process_start_id(_pid: u32) -> Option<u64> {
    None
}

fn is_pid_alive(pid: u32, expected_start_id: u64) -> bool {
    if !pid_alive(pid) {
        return false;
    }
    if expected_start_id > 0
        && let Some(actual) = process_start_id(pid)
    {
        return actual == expected_start_id;
    }
    true
}

fn prune_ledger(ledger: &mut MemoryLedger, now: u64) -> bool {
    let before = ledger.entries.len();
    // 存活进程（且创建时间匹配，防 PID 复用）绝不因超过 24 小时而被强删。
    ledger.entries.retain(|e| {
        if e.pid == 0 {
            now.saturating_sub(e.started_at) <= RESERVATION_TTL_SECS
        } else {
            is_pid_alive(e.pid, e.owner_start_id)
        }
    });
    ledger.entries.len() != before
}

fn sum_reservations(ledger: &MemoryLedger, exclude_id: Option<&str>) -> u32 {
    ledger
        .entries
        .iter()
        .filter(|e| exclude_id != Some(e.reservation_id.as_str()))
        .fold(0u32, |acc, e| acc.saturating_add(e.heap_mb))
}

/// 读取当前仍存活会话已预留的堆内存总量（MB），自动清理死 PID 与无效过期条目。
pub fn reserved_memory_mb(root: &Root) -> u32 {
    crate::lock::with_file_lock(&ledger_lock_path(root), || {
        let mut ledger = load_ledger(root);
        let pruned = prune_ledger(&mut ledger, unix_now());
        if pruned && let Ok(bytes) = serde_json::to_vec_pretty(&ledger) {
            let _ = crate::paths::write_atomic(&ledger_path(root), &bytes);
        }
        Ok(sum_reservations(&ledger, None))
    })
    .unwrap_or(0)
}

/// 原子登记一条全局唯一内存预留，返回 Drop 时自动回滚的 [`ReservationGuard`]。
pub fn reserve_memory_auto(
    root: &Root,
    reservation_id: &str,
    owner_pid: u32,
    heap_mb: u32,
) -> Result<ReservationGuard> {
    reserve_memory_inner(root, reservation_id, owner_pid, heap_mb, None, None)
}

/// 原子登记一条绑定到特定版本与游戏目录的内存预留（即使启动器退出、JVM 仍在后台存活也能被识别）。
pub fn reserve_memory_for(
    root: &Root,
    reservation_id: &str,
    owner_pid: u32,
    heap_mb: u32,
    profile: &str,
    game_dir: &std::path::Path,
) -> Result<ReservationGuard> {
    reserve_memory_inner(
        root,
        reservation_id,
        owner_pid,
        heap_mb,
        Some(profile.to_string()),
        Some(crate::lock::path_identity_key(game_dir)),
    )
}

fn reserve_memory_inner(
    root: &Root,
    reservation_id: &str,
    owner_pid: u32,
    heap_mb: u32,
    profile: Option<String>,
    game_dir_key: Option<String>,
) -> Result<ReservationGuard> {
    crate::lock::with_file_lock(&ledger_lock_path(root), || {
        let now = unix_now();
        let mut ledger = load_ledger(root);
        prune_ledger(&mut ledger, now);
        ledger
            .entries
            .retain(|e| e.reservation_id != reservation_id);
        ledger.entries.push(MemoryReservation {
            reservation_id: reservation_id.to_string(),
            pid: owner_pid,
            owner_start_id: process_start_id(owner_pid).unwrap_or(0),
            heap_mb,
            started_at: now,
            profile,
            game_dir_key,
        });
        let bytes = serde_json::to_vec_pretty(&ledger)
            .map_err(|e| crate::error::Error::Plain(e.to_string()))?;
        crate::paths::write_atomic(&ledger_path(root), &bytes)
    })?;
    Ok(ReservationGuard {
        root: root.clone(),
        reservation_id: reservation_id.to_string(),
        active: true,
    })
}

/// 探测是否存在与指定版本或游戏目录关联且仍然存活（含游离后台）的 JVM 预留记录。
pub fn has_live_jvm_for_dir(root: &Root, profile: &str, game_dir: &std::path::Path) -> bool {
    let dir_key = crate::lock::path_identity_key(game_dir);
    crate::lock::with_file_lock(&ledger_lock_path(root), || {
        let mut ledger = load_ledger(root);
        let pruned = prune_ledger(&mut ledger, unix_now());
        if pruned && let Ok(bytes) = serde_json::to_vec_pretty(&ledger) {
            let _ = crate::paths::write_atomic(&ledger_path(root), &bytes);
        }
        Ok(ledger.entries.iter().any(|e| {
            e.profile.as_deref() == Some(profile)
                || e.game_dir_key.as_deref() == Some(dir_key.as_str())
        }))
    })
    .unwrap_or(false)
}

/// `plan_and_reserve` 的目标会话身份与目录信息。
pub(crate) struct ReservationTarget<'a> {
    pub id: &'a str,
    pub owner_pid: u32,
    pub profile: &'a str,
    pub game_dir: &'a std::path::Path,
}

/// 在单把 `memory-reservations.lock` 下读取活跃预留、计算最终 `Plan` 并写入临时预占位。
pub(crate) fn plan_and_reserve(
    root: &Root,
    target: ReservationTarget<'_>,
    machine: &Machine,
    work: &Workload,
    settings: &Settings,
) -> Result<(Plan, ReservationGuard)> {
    let dir_key = crate::lock::path_identity_key(target.game_dir);
    let computed = crate::lock::with_file_lock(&ledger_lock_path(root), || {
        let now = unix_now();
        let mut ledger = load_ledger(root);
        prune_ledger(&mut ledger, now);
        let reserved_mb = sum_reservations(&ledger, Some(target.id));
        let mut effective = settings.clone();
        effective.reserved_mb = reserved_mb;
        let computed = plan(machine, work, &effective);
        ledger.entries.retain(|e| e.reservation_id != target.id);
        ledger.entries.push(MemoryReservation {
            reservation_id: target.id.to_string(),
            pid: target.owner_pid,
            owner_start_id: process_start_id(target.owner_pid).unwrap_or(0),
            heap_mb: computed.heap_mb,
            started_at: now,
            profile: Some(target.profile.to_string()),
            game_dir_key: Some(dir_key),
        });
        let bytes = serde_json::to_vec_pretty(&ledger)
            .map_err(|e| crate::error::Error::Plain(e.to_string()))?;
        crate::paths::write_atomic(&ledger_path(root), &bytes)?;
        Ok(computed)
    })?;
    Ok((
        computed,
        ReservationGuard {
            root: root.clone(),
            reservation_id: target.id.to_string(),
            active: true,
        },
    ))
}

/// 子进程 `spawn()` 成功后，将临时 owner PID 与进程创建时间更新为真实 JVM PID。
/// 若找不到对应预留条目，明确返回 `Err`。
pub fn update_reservation_pid(root: &Root, reservation_id: &str, jvm_pid: u32) -> Result<()> {
    crate::lock::with_file_lock(&ledger_lock_path(root), || {
        let mut ledger = load_ledger(root);
        let _pruned = prune_ledger(&mut ledger, unix_now());
        let Some(entry) = ledger
            .entries
            .iter_mut()
            .find(|e| e.reservation_id == reservation_id)
        else {
            return Err(crate::error::Error::Plain(format!(
                "找不到内存预留条目：{reservation_id}"
            )));
        };
        entry.pid = jvm_pid;
        entry.owner_start_id = process_start_id(jvm_pid).unwrap_or(0);
        let bytes = serde_json::to_vec_pretty(&ledger)
            .map_err(|e| crate::error::Error::Plain(e.to_string()))?;
        crate::paths::write_atomic(&ledger_path(root), &bytes)
    })
}

/// 按全局唯一 `reservation_id` 释放内存预留。
pub fn release_memory_id(root: &Root, reservation_id: &str) {
    let _ = crate::lock::with_file_lock(&ledger_lock_path(root), || {
        let mut ledger = load_ledger(root);
        let pruned = prune_ledger(&mut ledger, unix_now());
        let before = ledger.entries.len();
        ledger
            .entries
            .retain(|e| e.reservation_id != reservation_id);
        if (pruned || ledger.entries.len() != before)
            && let Ok(bytes) = serde_json::to_vec_pretty(&ledger)
        {
            let _ = crate::paths::write_atomic(&ledger_path(root), &bytes);
        }
        Ok(())
    });
}

/// 通用测试（`bench.rs`）对某个 Java 的结论。
#[derive(Debug, Clone)]
pub struct BenchVerdict {
    /// 存活约 1 GB 的负载：原版、轻量 Mod。
    pub standard: TierVerdict,
    /// 存活约 3 GB 的负载：大型整合包。电脑放不下时没测。
    pub large: Option<TierVerdict>,
    /// 例如「今天」「3 天前」。
    pub age: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TierVerdict {
    /// 一般版本用哪个。
    pub collector: Collector,
    /// 官方默认是 ZGC 的版本（26.1 起）用哪个。
    pub official: Collector,
}

/// 正常游戏时从 GC 日志里学到的（`learned.rs`）。
#[derive(Debug, Clone, Default)]
pub struct Learned {
    /// 清理过老年代的回收之后剩下的最大值，取最近几局里最大的。
    pub live_mb: Option<u32>,
    /// 最近几局出现过整堆回收或晋升失败时，那一局的堆加 1/4。
    pub floor_mb: Option<u32>,
    /// 有存活数据的局数。
    pub sessions: usize,
    /// 最近一局，例如「今天」。
    pub age: String,
}

/// G1 需要的堆：存活数据占 60%，至少比存活多 1 GB。
pub fn g1_heap_for(live: u32) -> u32 {
    let need = ((live as f32 / G1_LIVE_SHARE) as u32).max(live + 1024);
    ceil_to(need, 512).clamp(AUTO_MIN_MB, AUTO_MAX_MB.max(ceil_to(live + 1024, 512)))
}

/// ZGC 需要的堆：存活数据占一半，且不少于 G1 的 1.25 倍。
pub fn zgc_heap_for(live: u32) -> u32 {
    let g1 = g1_heap_for(live);
    ceil_to(
        ((live as f32 / ZGC_LIVE_SHARE) as u32).max(g1 + g1 / 4),
        512,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Collector {
    G1,
    Zgc,
}

impl Collector {
    pub fn label(self) -> &'static str {
        match self {
            Self::G1 => "G1",
            Self::Zgc => "ZGC",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// 堆大小，用户写了 -Xmx 或 -Xms 时整组让给用户。
    Heap,
    /// 只属于所选回收器，用户指定了别的回收器时整组去掉。
    Gc,
    /// 解锁实验参数。必须排在实验参数前面，所以从不去重。
    Unlock,
    Other,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub heap_mb: u32,
    pub min_heap_mb: u32,
    pub collector: Collector,
    pub auto_memory: bool,
    /// 按公式算出的需要量，MB。
    pub need_mb: u32,
    /// 这台电脑能给的最大堆，MB；读不到内存时为 None。
    pub cap_mb: Option<u32>,
    /// 版本文件里官方默认的回收器（26.1 起才有）。
    pub official_collector: Option<Collector>,
    /// 例如「按 16 GB 内存、16 线程、Java 21、87 个 Mod 计算」。
    pub basis: String,
    /// 计算过程，一行一条，给设置页和 `--dry-run` 看。
    pub steps: Vec<String>,
    /// 需要用户留意的事。
    pub warnings: Vec<String>,
    flags: Vec<(String, Kind)>,
    extra: Vec<String>,
}

impl Plan {
    /// 例如「G1 · 5.5 GB」。
    pub fn headline(&self) -> String {
        format!("{} · {}", self.collector.label(), gb(self.heap_mb))
    }

    /// 最终交给 JVM 的参数（不含版本文件自带的）。
    pub fn args(&self) -> Vec<String> {
        let mut args = Vec::new();
        self.apply(&mut args);
        args
    }

    /// 把参数接到 `jvm` 后面。`jvm` 里已有的和用户写的参数优先。
    pub fn apply(&self, jvm: &mut Vec<String>) {
        let given: Vec<&str> = jvm
            .iter()
            .chain(self.extra.iter())
            .map(String::as_str)
            .collect();
        let custom_gc = given.iter().any(|arg| selects_gc(arg));
        let taken: HashSet<&str> = given.iter().filter_map(|arg| flag_name(arg)).collect();
        let custom_heap = taken.contains("Xmx") || taken.contains("Xms");
        let mut out = Vec::new();
        for (flag, kind) in &self.flags {
            let keep = match kind {
                Kind::Unlock => true,
                Kind::Heap => !custom_heap,
                Kind::Gc => !custom_gc && flag_name(flag).is_none_or(|name| !taken.contains(name)),
                Kind::Other => flag_name(flag).is_none_or(|name| !taken.contains(name)),
            };
            if keep {
                out.push(flag.clone());
            }
        }
        jvm.extend(out);
        jvm.extend(self.extra.iter().cloned());
    }
}

/// `-XX:+Foo`、`-XX:Foo=1` 得到 `Foo`；`-Xmx4G` 得到 `Xmx`。
fn flag_name(arg: &str) -> Option<&str> {
    if let Some(rest) = arg.strip_prefix("-XX:") {
        let rest = rest.strip_prefix(['+', '-']).unwrap_or(rest);
        return rest.split('=').next();
    }
    ["-Xmx", "-Xms", "-Xmn", "-Xss"]
        .into_iter()
        .find(|prefix| arg.starts_with(prefix))
        .map(|prefix| &prefix[1..])
}

fn selects_gc(arg: &str) -> bool {
    arg.starts_with("-XX:+Use") && arg.ends_with("GC")
}

/// 按空白拆分用户填的参数，支持单双引号。
pub fn split_args(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut started = false;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => current.push(c),
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                started = true;
            }
            None if c.is_whitespace() => {
                if started || !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            None => current.push(c),
        }
    }
    if started || !current.is_empty() {
        out.push(current);
    }
    out
}

pub fn gb(mb: u32) -> String {
    if mb.is_multiple_of(1024) {
        format!("{} GB", mb / 1024)
    } else {
        format!("{:.1} GB", mb as f32 / 1024.0)
    }
}

fn ceil_to(mb: u32, step: u32) -> u32 {
    mb.div_ceil(step) * step
}

fn floor_to(mb: u32, step: u32) -> u32 {
    mb / step * step
}

/// 游戏本身大约要多少堆：基础 + 加载器 + 每个 Mod。
fn demand(work: &Workload) -> (u32, String) {
    // 1.18 起世界变高、区块更大，同时要求 Java 17。
    let base = if work.java_major >= 17 { 3072 } else { 2048 };
    let (loader, per_mod) = match work.loader {
        Loader::Vanilla => (0, 0),
        Loader::Fabric => (256, 10),
        Loader::Forge => (512, 20),
    };
    let mods = work.mods.min(10_000) as u32;
    let raw = base + loader + per_mod * mods;
    let need = ceil_to(raw, 512).clamp(AUTO_MIN_MB, AUTO_MAX_MB);
    let detail = if work.loader == Loader::Vanilla {
        format!("需要 {}：原版基础 {}", gb(need), gb(base))
    } else {
        format!(
            "需要 {}：基础 {} + 加载器 {} MB + {} 个 Mod × {} MB",
            gb(need),
            gb(base),
            loader,
            mods,
            per_mod
        )
    };
    (need, detail)
}

/// 堆之外 JVM 自己要用的：类元数据、编译后的代码、线程栈和本地内存。
fn non_heap(work: &Workload) -> u32 {
    (768 + 2 * work.mods.min(10_000) as u32).min(2048)
}

/// 留给系统和其他程序的内存。
fn reserve(total: u32) -> u32 {
    (total / 5).clamp(1536, 4096)
}

fn region_mb(heap: u32) -> u32 {
    match heap {
        0..=4096 => 8,
        4097..=8192 => 16,
        _ => 32,
    }
}

pub fn plan(machine: &Machine, work: &Workload, settings: &Settings) -> Plan {
    let mut steps = Vec::new();
    let mut warnings = Vec::new();

    let (need, detail) = demand(work);
    steps.push(detail);

    let nonheap = non_heap(work);
    let reserved = settings.reserved_mb;
    let mut cap = machine.total_mb.map(|total| {
        let reserve = reserve(total);
        let cap = floor_to(total.saturating_sub(reserve + nonheap), 512).max(MIN_HEAP_MB);
        steps.push(format!(
            "上限 {}：{} 内存 − 系统预留 {} − Java 自身 {}",
            gb(cap),
            gb(total),
            gb(reserve),
            gb(nonheap)
        ));
        cap
    });
    if reserved > 0 {
        steps.push(format!("其他运行中会话已预留 {}", gb(reserved)));
    }
    let effective_cap = if reserved > 0 {
        machine.total_mb.map(|total| {
            let reserve = reserve(total);
            let rem = total.saturating_sub(reserve + nonheap + reserved);
            let base = floor_to(rem, 512).max(MIN_HEAP_MB);
            if cap.is_some_and(|c| c >= AUTO_MIN_MB) {
                base.max(AUTO_MIN_MB)
            } else {
                base
            }
        })
    } else {
        cap
    };
    let effective_available = machine
        .available_mb
        .map(|avail| avail.saturating_sub(reserved));
    if machine.total_mb.is_none() {
        steps.push(format!(
            "没读到电脑内存，按 {} 处理",
            gb(UNKNOWN_MACHINE_MB)
        ));
    }
    if !work.java_64bit {
        cap = Some(cap.unwrap_or(MAX_32BIT_MB).min(MAX_32BIT_MB));
        steps.push(format!("32 位 Java 最多 {}", gb(MAX_32BIT_MB)));
    }
    let effective_cap = if !work.java_64bit {
        Some(effective_cap.unwrap_or(MAX_32BIT_MB).min(MAX_32BIT_MB))
    } else {
        effective_cap
    };

    let zgc_ok = work.java_major >= 17 && work.java_64bit;
    let official_zgc = work.official_has("-XX:+UseZGC");
    let live = settings
        .learned
        .as_ref()
        .and_then(|learned| learned.live_mb);
    // G1 大概要多少：玩过就按实测存活，没玩过按公式。
    let g1_guess = live.map(g1_heap_for).unwrap_or(need);
    let bench = settings
        .bench
        .as_ref()
        .filter(|_| zgc_ok && !work.graal && work.java_major >= ZGC_MIN_JAVA)
        .map(|bench| {
            let large_pack = match live {
                Some(live) => live >= LARGE_TIER_LIVE_MB,
                None => need >= LARGE_TIER_NEED_MB,
            };
            let (tier, label) = match bench.large {
                Some(large) if large_pack => (large, "大型整合包档"),
                _ => (bench.standard, "常规档"),
            };
            let pick = if official_zgc {
                tier.official
            } else {
                tier.collector
            };
            (pick, label, bench.age.as_str())
        });
    let mut collector = match (settings.gc, bench) {
        (GcChoice::Auto, Some((pick, label, age))) => {
            steps.push(match (pick, official_zgc) {
                (Collector::Zgc, true) => {
                    format!("回收器 ZGC：官方默认，{age}在这台电脑上测过（{label}）不比 G1 差")
                }
                (Collector::G1, true) => {
                    format!("回收器 G1：{age}在这台电脑上测过（{label}），ZGC 明显更慢")
                }
                (Collector::Zgc, false) => {
                    format!("回收器 ZGC：{age}在这台电脑上测过（{label}），G1 会顿、ZGC 更顺")
                }
                (Collector::G1, false) => {
                    format!("回收器 G1：{age}在这台电脑上测过（{label}），G1 已经够顺")
                }
            });
            pick
        }
        _ => match settings.gc {
            GcChoice::G1 => {
                steps.push("回收器 G1：手动选择".into());
                Collector::G1
            }
            GcChoice::Zgc if zgc_ok => {
                if work.java_major < ZGC_MIN_JAVA {
                    warnings.push(format!(
                        "Java {} 只有不分代的 ZGC，帧率可能比 G1 低",
                        work.java_major
                    ));
                }
                if work.graal {
                    warnings.push("GraalVM 用 ZGC 时会关掉 Graal 编译器".into());
                }
                steps.push("回收器 ZGC：手动选择".into());
                Collector::Zgc
            }
            GcChoice::Zgc => {
                warnings.push(if work.java_64bit {
                    format!("Java {} 不支持 ZGC，改用 G1", work.java_major)
                } else {
                    "32 位 Java 不支持 ZGC，改用 G1".into()
                });
                Collector::G1
            }
            GcChoice::Auto if !work.official.is_empty() => {
                // 26.1 起 Mojang 在版本文件里写了官方启动器的默认回收器：
                // 新系统用 ZGC，Windows 10 1803 以前用 G1。这是他们在大量机器上验证过的选择。
                if official_zgc && zgc_ok {
                    steps.push("回收器 ZGC：这个版本的官方默认".into());
                    Collector::Zgc
                } else {
                    steps.push("回收器 G1：这个版本在本系统上的官方默认".into());
                    Collector::G1
                }
            }
            GcChoice::Auto => {
                // 没测过这台电脑时按经验：堆很大、核和内存都够才值得用 ZGC。
                let zgc_heap = live
                    .map(zgc_heap_for)
                    .unwrap_or_else(|| ceil_to(need + need / 4, 512));
                let strong = work.java_major >= ZGC_MIN_JAVA
                    && zgc_ok
                    && !work.graal
                    && machine.threads >= ZGC_MIN_THREADS
                    && machine
                        .total_mb
                        .is_some_and(|total| total >= ZGC_MIN_TOTAL_MB)
                    && g1_guess >= ZGC_MIN_HEAP_MB
                    && effective_cap.is_some_and(|cap| cap >= zgc_heap);
                if strong {
                    steps.push("回收器 ZGC：堆很大，核和内存也够，用分代 ZGC 消除回收停顿".into());
                    Collector::Zgc
                } else {
                    steps.push(format!(
                    "回收器 G1：ZGC 要 Java {ZGC_MIN_JAVA}+、{ZGC_MIN_THREADS} 线程、{} 内存、堆 {} 以上才划算",
                    gb(ZGC_MIN_TOTAL_MB),
                    gb(ZGC_MIN_HEAP_MB)
                ));
                    Collector::G1
                }
            }
        },
    };

    let auto_memory = settings.memory_mb.is_none();
    // 堆多大和回收器有关（ZGC 要多留空间给并发回收），所以按回收器算。
    let size_heap = |collector: Collector| -> (u32, Vec<String>, Vec<String>) {
        let mut heap_steps: Vec<String> = Vec::new();
        let mut heap_warnings: Vec<String> = Vec::new();
        let heap = match settings.memory_mb {
            Some(manual) => {
                let mut heap = manual.max(MIN_HEAP_MB);
                if !work.java_64bit && heap > MAX_32BIT_MB {
                    heap_warnings.push(format!(
                        "32 位 Java 最多 {}，已按这个值启动",
                        gb(MAX_32BIT_MB)
                    ));
                    heap = MAX_32BIT_MB;
                } else if let Some(cap) = cap
                    && heap > cap
                {
                    heap_warnings.push(format!(
                        "手动设置的 {} 超过建议上限 {}，可能挤占系统内存",
                        gb(heap),
                        gb(cap)
                    ));
                } else if reserved > 0
                    && let Some(eff_cap) = effective_cap
                    && heap > eff_cap
                {
                    heap_warnings.push(format!(
                        "多开总内存吃紧：其他会话已预留 {}，手动设置的 {} 可能挤占系统内存",
                        gb(reserved),
                        gb(heap)
                    ));
                }
                heap_steps.push(format!("最大堆 {}：手动设置", gb(heap)));
                heap
            }
            None => {
                let learned = settings.learned.as_ref();
                let sessions = learned.map_or(0, |learned| learned.sessions);
                let mut want = match (live, collector) {
                    (Some(live), Collector::G1) => {
                        let heap = g1_heap_for(live);
                        heap_steps.push(format!(
                            "最近 {sessions} 局游戏里存活数据最多 {}，G1 要给新生代和预留留出 40%：{}",
                            gb(live),
                            gb(heap)
                        ));
                        heap
                    }
                    (Some(live), Collector::Zgc) => {
                        let heap = zgc_heap_for(live);
                        heap_steps.push(format!(
                            "最近 {sessions} 局游戏里存活数据最多 {}，ZGC 并发回收要留一半：{}",
                            gb(live),
                            gb(heap)
                        ));
                        heap
                    }
                    // ZGC 回收时不暂停，但要多留空间给并发回收，所以多给 1/4。
                    (None, Collector::Zgc) => ceil_to(need + need / 4, 512),
                    (None, Collector::G1) => need,
                };
                if let Some(floor) = learned.and_then(|learned| learned.floor_mb)
                    && floor > want
                {
                    heap_steps.push(format!(
                        "最近的游戏里出现过整堆回收或晋升失败，至少给 {}",
                        gb(floor)
                    ));
                    want = floor;
                }
                let limit = effective_cap.unwrap_or(UNKNOWN_MACHINE_MB);
                let heap = want.min(limit).max(MIN_HEAP_MB);
                if heap < want {
                    if reserved > 0 {
                        heap_steps.push(format!(
                            "最大堆 {}：扣除其他会话预留 {} 后安全降档",
                            gb(heap),
                            gb(reserved)
                        ));
                        heap_warnings.push(format!(
                            "多开总内存吃紧：其他会话已预留 {}，本次自动降档为 {}",
                            gb(reserved),
                            gb(heap)
                        ));
                    } else {
                        heap_steps.push(format!("最大堆 {}：受电脑内存限制", gb(heap)));
                        if heap < need {
                            heap_warnings.push(format!(
                                "电脑内存偏少，这个版本建议 {}，现在只能给 {}",
                                gb(need),
                                gb(heap)
                            ));
                        }
                    }
                } else {
                    heap_steps.push(format!("最大堆 {}", gb(heap)));
                }
                heap
            }
        };
        (heap, heap_steps, heap_warnings)
    };
    // 初始堆等于最大堆，一开始就要占住整个堆。ZGC 会立刻向系统要实打实的内存，
    // 不够就直接启动失败，所以看此刻空闲的内存，而不是总内存。
    let roomy = |heap: u32| match (effective_available, machine.total_mb) {
        (Some(available), _) => available >= heap + nonheap + 1024,
        (None, Some(total)) => total >= heap + nonheap + reserve(total) + reserved + 2048,
        (None, None) => false,
    };
    let (mut heap, mut heap_steps, mut heap_warnings) = size_heap(collector);
    let mut tight = !roomy(heap);
    let mut zgc_warned = false;
    if tight && collector == Collector::Zgc {
        if settings.gc == GcChoice::Auto {
            let (g1_heap, g1_steps, g1_warnings) = size_heap(Collector::G1);
            steps.push("这次改用 G1：空闲内存不够 ZGC 占满整个堆".into());
            collector = Collector::G1;
            heap = g1_heap;
            heap_steps = g1_steps;
            heap_warnings = g1_warnings;
            tight = !roomy(heap);
        } else {
            warnings.push("空闲内存不足，ZGC 可能无法启动".into());
            zgc_warned = true;
        }
    }
    steps.extend(heap_steps);
    warnings.extend(heap_warnings);

    let min_heap = match settings.min_memory_mb {
        Some(min) => min.clamp(MIN_HEAP_MB.min(heap), heap),
        None => {
            steps.push("初始堆 = 最大堆，运行中不扩容".into());
            heap
        }
    };

    if let Some(available) = effective_available
        && !zgc_warned
        && available < heap + nonheap
    {
        if reserved > 0 {
            if !warnings.iter().any(|w| w.contains("多开总内存吃紧")) {
                warnings.push(format!(
                    "多开总内存吃紧：扣除已预留 {} 后仅剩 {}，先关掉多余程序会更流畅",
                    gb(reserved),
                    gb(floor_to(available, 128))
                ));
            }
        } else {
            warnings.push(format!(
                "现在只剩 {} 可用内存，先关掉一些程序会更流畅",
                gb(floor_to(available, 128))
            ));
        }
    }

    let verified = work.java_major <= NEWEST_VERIFIED_JAVA;
    let mut flags = vec![
        (format!("-Xms{min_heap}m"), Kind::Heap),
        (format!("-Xmx{heap}m"), Kind::Heap),
    ];
    match collector {
        Collector::G1 => {
            let region = region_mb(heap);
            flags.push(("-XX:+UseG1GC".into(), Kind::Gc));
            if verified {
                flags.push(("-XX:+UnlockExperimentalVMOptions".into(), Kind::Unlock));
                flags.push(("-XX:G1NewSizePercent=20".into(), Kind::Gc));
            }
            flags.push(("-XX:G1ReservePercent=20".into(), Kind::Gc));
            flags.push(("-XX:MaxGCPauseMillis=50".into(), Kind::Gc));
            flags.push((format!("-XX:G1HeapRegionSize={region}M"), Kind::Gc));
            // Java 11 起 G1 默认就是并行处理引用。
            if work.java_major < 11 {
                flags.push(("-XX:+ParallelRefProcEnabled".into(), Kind::Gc));
            }
            flags.push(("-XX:+ExplicitGCInvokesConcurrent".into(), Kind::Gc));
            if (25..=NEWEST_VERIFIED_JAVA).contains(&work.java_major) {
                flags.push(("-XX:+UseCompactObjectHeaders".into(), Kind::Gc));
            }
            steps.push(format!(
                "G1：新生代 20%、预留 20%、目标停顿 50 ms、Region {region} MB{}",
                if (25..=NEWEST_VERIFIED_JAVA).contains(&work.java_major) {
                    "，开启紧凑对象头"
                } else {
                    ""
                }
            ));
        }
        Collector::Zgc => {
            flags.push(("-XX:+UseZGC".into(), Kind::Gc));
            // Java 21、22 默认还是不分代；23 起分代是默认，24 起这个参数被废弃。
            if (21..=22).contains(&work.java_major) {
                flags.push(("-XX:+ZGenerational".into(), Kind::Gc));
            }
        }
    }
    // 官方默认里与回收器无关的参数（紧凑对象头、预先占用、字符串去重）照用；
    // 堆大小和回收器由上面算出来。
    let skip_pretouch = tight && work.official_has("-XX:+AlwaysPreTouch");
    if skip_pretouch {
        steps.push("这次不预先占用堆：空闲内存不多".into());
    }
    for arg in &work.official {
        let name = flag_name(arg);
        let skip = arg.starts_with("-Xm")
            || (skip_pretouch && arg == "-XX:+AlwaysPreTouch")
            || selects_gc(arg)
            || name.is_some_and(|name| {
                name.starts_with("G1")
                    || name.starts_with('Z')
                    || name == "MaxGCPauseMillis"
                    || name.starts_with("Unlock")
                    || flags.iter().any(|(flag, _)| flag_name(flag) == Some(name))
            });
        if !skip {
            flags.push((arg.clone(), Kind::Other));
        }
    }
    flags.push(("-XX:+PerfDisableSharedMem".into(), Kind::Other));
    if !verified {
        steps.push(format!(
            "Java {} 比已验证的版本新，只用正式参数",
            work.java_major
        ));
    }

    Plan {
        heap_mb: heap,
        min_heap_mb: min_heap,
        collector,
        auto_memory,
        need_mb: need,
        cap_mb: cap,
        official_collector: if official_zgc {
            Some(Collector::Zgc)
        } else if work.official_has("-XX:+UseG1GC") {
            Some(Collector::G1)
        } else {
            None
        },
        basis: match (live, settings.learned.as_ref()) {
            (Some(live), Some(learned)) if auto_memory => format!(
                "按最近 {} 局游戏实测：存活数据最多 {}",
                learned.sessions,
                gb(live)
            ),
            _ => basis(machine, work),
        },
        steps,
        warnings,
        flags,
        extra: settings.extra.clone(),
    }
}

fn basis(machine: &Machine, work: &Workload) -> String {
    let mut parts = Vec::new();
    // 系统报告的总内存比标称少一点（显存、固件保留），向上取整到整 GB 更好认。
    if let Some(total) = machine.total_mb {
        parts.push(format!("{} GB 内存", total.div_ceil(1024)));
    }
    parts.push(format!("{} 线程", machine.threads));
    parts.push(format!("Java {}", work.java_major));
    if work.loader != Loader::Vanilla {
        parts.push(format!("{} 个 Mod", work.mods));
    }
    format!("按 {} 计算", parts.join("、"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(total_gb: u32, threads: usize) -> Machine {
        Machine {
            total_mb: Some(total_gb * 1024),
            // 开着浏览器之类的程序，平时大约一半空闲。
            available_mb: Some(total_gb * 512),
            threads,
        }
    }

    fn work(java_major: u32, loader: Loader, mods: usize) -> Workload {
        Workload {
            java_major,
            java_64bit: true,
            graal: false,
            loader,
            mods,
            official: Vec::new(),
        }
    }

    /// 26.3 版本文件在 Linux 上展开后的 `default-user-jvm`。
    fn official_26() -> Vec<String> {
        [
            "-Xms2G",
            "-Xmx4G",
            "-XX:+UseCompactObjectHeaders",
            "-XX:+AlwaysPreTouch",
            "-XX:+UseStringDeduplication",
            "-XX:+UseZGC",
        ]
        .map(String::from)
        .to_vec()
    }

    fn auto(machine: &Machine, work: &Workload) -> Plan {
        plan(machine, work, &Settings::default())
    }

    #[test]
    fn reads_meminfo() {
        let text = "MemTotal:       16303268 kB\nMemFree:  1 kB\nMemAvailable:    6710886 kB\n";
        assert_eq!(parse_meminfo(text), (Some(15921), Some(6553)));
    }

    #[test]
    fn vanilla_gets_three_gigabytes_on_a_normal_pc() {
        let plan = auto(&machine(16, 8), &work(21, Loader::Vanilla, 40));
        assert_eq!(plan.heap_mb, 3072);
        assert_eq!(plan.min_heap_mb, 3072);
        assert_eq!(plan.collector, Collector::G1);
        assert!(plan.args().contains(&"-XX:G1HeapRegionSize=8M".to_string()));
        assert_eq!(plan.basis, "按 16 GB 内存、8 线程、Java 21 计算");
    }

    #[test]
    fn old_versions_need_less() {
        let plan = auto(&machine(16, 8), &work(8, Loader::Vanilla, 0));
        assert_eq!(plan.heap_mb, 2048);
        let args = plan.args();
        assert!(args.contains(&"-XX:+ParallelRefProcEnabled".to_string()));
        assert!(!args.iter().any(|a| a.contains("CompactObjectHeaders")));
    }

    #[test]
    fn modpacks_scale_with_mod_count() {
        let pc = machine(16, 8);
        let fabric = auto(&pc, &work(21, Loader::Fabric, 70)).heap_mb;
        let forge = auto(&pc, &work(21, Loader::Forge, 150)).heap_mb;
        assert_eq!(fabric, 4096);
        assert_eq!(forge, 6656);
    }

    #[test]
    fn big_packs_stop_at_the_machine_limit() {
        let plan = auto(&machine(16, 8), &work(17, Loader::Forge, 430));
        // 16 GB − 3.2 GB 预留 − 1.6 GB 非堆 = 11.2 GB，向下取整到 11 GB。
        assert_eq!(plan.heap_mb, 11264);
        assert_eq!(plan.min_heap_mb, plan.heap_mb);
        assert!(
            plan.args()
                .contains(&"-XX:G1HeapRegionSize=32M".to_string())
        );
        let plan = auto(&machine(32, 8), &work(17, Loader::Forge, 430));
        assert_eq!(plan.heap_mb, AUTO_MAX_MB);
    }

    #[test]
    fn small_machines_keep_room_for_the_system() {
        let plan = auto(&machine(8, 4), &work(21, Loader::Forge, 87));
        assert_eq!(plan.heap_mb, 5120);
        assert_eq!(plan.min_heap_mb, 5120);
        let plan = auto(&machine(4, 4), &work(21, Loader::Vanilla, 0));
        assert_eq!(plan.heap_mb, 1536);
        assert!(!plan.warnings.is_empty());
    }

    #[test]
    fn follows_the_official_defaults_when_the_version_has_them() {
        let mut w = work(25, Loader::Vanilla, 0);
        w.official = official_26();
        let plan = auto(&machine(16, 8), &w);
        assert_eq!(plan.collector, Collector::Zgc);
        // 原版需要 3 GB，ZGC 多给 1/4，正好是官方的 4 GB。
        assert_eq!(plan.heap_mb, 4096);
        assert_eq!(plan.min_heap_mb, 4096);
        let args = plan.args();
        for flag in [
            "-XX:+UseZGC",
            "-XX:+UseCompactObjectHeaders",
            "-XX:+AlwaysPreTouch",
            "-XX:+UseStringDeduplication",
        ] {
            assert_eq!(args.iter().filter(|a| *a == flag).count(), 1, "{flag}");
        }
        assert!(!args.iter().any(|a| a.contains("ZGenerational")));

        // 手动选 G1 时用我们的 G1 参数，官方的通用参数照留，紧凑对象头不重复。
        let g1 = plan_for_gc(&machine(16, 8), &w, GcChoice::G1).args();
        assert!(g1.contains(&"-XX:+UseG1GC".to_string()));
        assert!(!g1.contains(&"-XX:+UseZGC".to_string()));
        assert_eq!(
            g1.iter()
                .filter(|a| a.contains("CompactObjectHeaders"))
                .count(),
            1
        );

        // 旧版 Windows 上官方默认是 G1。
        w.official.retain(|a| a != "-XX:+UseZGC");
        w.official.push("-XX:+UseG1GC".into());
        assert_eq!(auto(&machine(16, 8), &w).collector, Collector::G1);
    }

    #[test]
    fn initial_heap_equals_max_heap() {
        let mut pc = machine(32, 16);
        let huge = work(21, Loader::Forge, 300);
        let roomy = auto(&pc, &huge);
        assert_eq!(roomy.collector, Collector::Zgc);
        assert_eq!(roomy.min_heap_mb, AUTO_MAX_MB);
        assert_eq!(roomy.min_heap_mb, roomy.heap_mb);
        // 总内存够，但此刻只剩 6 GB：ZGC 一开始就要占满整个堆，会启动失败，这次改用 G1。
        pc.available_mb = Some(6 * 1024);
        let tight = auto(&pc, &huge);
        assert_eq!(tight.collector, Collector::G1);
        assert_eq!(tight.min_heap_mb, tight.heap_mb);
        assert!(tight.steps.iter().any(|s| s.contains("这次改用 G1")));
        // 手动选了 ZGC 就照用，只提醒一句。
        let forced = plan_for_gc(&pc, &huge, GcChoice::Zgc);
        assert_eq!(forced.collector, Collector::Zgc);
        assert!(
            forced
                .warnings
                .iter()
                .any(|w| w.contains("ZGC 可能无法启动"))
        );
        // 官方默认的预先占用，空闲内存紧时这次不用。
        let mut vanilla = work(25, Loader::Vanilla, 0);
        vanilla.official = official_26();
        let mut small = machine(16, 8);
        small.available_mb = Some(3 * 1024);
        let args = auto(&small, &vanilla).args();
        assert!(!args.contains(&"-XX:+AlwaysPreTouch".to_string()));
        assert!(args.contains(&"-XX:+UseCompactObjectHeaders".to_string()));
        let xms = args.iter().find(|a| a.starts_with("-Xms")).unwrap();
        let xmx = args.iter().find(|a| a.starts_with("-Xmx")).unwrap();
        assert_eq!(xms[4..], xmx[4..]);
    }

    #[test]
    fn thirty_two_bit_java_is_capped() {
        let mut w = work(8, Loader::Forge, 100);
        w.java_64bit = false;
        let capped = auto(&machine(16, 8), &w);
        assert_eq!(capped.heap_mb, MAX_32BIT_MB);
        let manual = plan(
            &machine(16, 8),
            &w,
            &Settings {
                memory_mb: Some(4096),
                gc: GcChoice::Zgc,
                ..Default::default()
            },
        );
        assert_eq!(manual.heap_mb, MAX_32BIT_MB);
        assert_eq!(manual.collector, Collector::G1);
    }

    #[test]
    fn zgc_only_when_everything_is_strong() {
        let huge = work(21, Loader::Forge, 300);
        let plan = auto(&machine(32, 16), &huge);
        assert_eq!(plan.collector, Collector::Zgc);
        assert!(plan.args().contains(&"-XX:+ZGenerational".to_string()));
        assert_eq!(plan.heap_mb, AUTO_MAX_MB);
        assert_eq!(auto(&machine(32, 8), &huge).collector, Collector::G1);
        assert_eq!(auto(&machine(16, 16), &huge).collector, Collector::G1);
        assert_eq!(
            auto(&machine(32, 16), &work(21, Loader::Fabric, 80)).collector,
            Collector::G1
        );
        assert_eq!(
            auto(&machine(32, 16), &work(17, Loader::Forge, 300)).collector,
            Collector::G1
        );
        let mut graal = huge.clone();
        graal.graal = true;
        assert_eq!(auto(&machine(32, 16), &graal).collector, Collector::G1);
        let java25 = auto(&machine(32, 16), &work(25, Loader::Forge, 300));
        assert_eq!(java25.collector, Collector::Zgc);
        assert!(!java25.args().iter().any(|a| a.contains("ZGenerational")));
    }

    fn verdict(standard: Collector, large: Collector) -> BenchVerdict {
        BenchVerdict {
            standard: TierVerdict {
                collector: standard,
                official: Collector::Zgc,
            },
            large: Some(TierVerdict {
                collector: large,
                official: Collector::Zgc,
            }),
            age: "今天".into(),
        }
    }

    #[test]
    fn the_machine_test_picks_the_collector_by_tier() {
        let settings = Settings {
            bench: Some(verdict(Collector::G1, Collector::Zgc)),
            ..Default::default()
        };
        let mut pc = machine(16, 8);
        // 空闲内存够 ZGC 占满整个堆。
        pc.available_mb = Some(14 * 1024);
        // 原版要 3 GB：看常规档，G1。
        assert_eq!(
            plan(&pc, &work(21, Loader::Vanilla, 0), &settings).collector,
            Collector::G1
        );
        // 30 个 Mod 的小整合包（4.5 GB）仍是常规档。
        assert_eq!(
            plan(&pc, &work(21, Loader::Forge, 30), &settings).collector,
            Collector::G1
        );
        // 150 个 Forge Mod 要 6.5 GB：看大型整合包档，ZGC。
        let big = plan(&pc, &work(21, Loader::Forge, 150), &settings);
        assert_eq!(big.collector, Collector::Zgc);
        assert!(big.steps.iter().any(|s| s.contains("大型整合包档")));
        // 玩过之后按实测存活分档：150 个 Mod 实测只有 1.5 GB，回到常规档。
        let light = Settings {
            learned: Some(Learned {
                live_mb: Some(1500),
                sessions: 2,
                ..Default::default()
            }),
            ..settings.clone()
        };
        assert_eq!(
            plan(&pc, &work(21, Loader::Forge, 150), &light).collector,
            Collector::G1
        );
        // 官方默认 ZGC 的版本用官方那一栏的结论。
        let mut official = work(25, Loader::Vanilla, 0);
        official.official = official_26();
        assert_eq!(plan(&pc, &official, &settings).collector, Collector::Zgc);
        // Java 17 和 GraalVM 不看测试结论。
        assert_eq!(
            plan(&pc, &work(17, Loader::Forge, 100), &settings).collector,
            Collector::G1
        );
        let mut graal = work(21, Loader::Forge, 100);
        graal.graal = true;
        assert_eq!(plan(&pc, &graal, &settings).collector, Collector::G1);
        // 手动选择优先。
        let manual = Settings {
            gc: GcChoice::G1,
            ..settings.clone()
        };
        assert_eq!(
            plan(&pc, &work(21, Loader::Forge, 100), &manual).collector,
            Collector::G1
        );
    }

    #[test]
    fn learned_live_data_sizes_the_heap() {
        let pc = machine(16, 8);
        let pack = work(21, Loader::Forge, 150);
        // 公式：3 GB + 0.5 GB + 150 × 20 MB = 6.5 GB。
        assert_eq!(auto(&pc, &pack).heap_mb, 6656);
        let learned = Settings {
            learned: Some(Learned {
                live_mb: Some(2100),
                floor_mb: None,
                sessions: 3,
                age: "今天".into(),
            }),
            ..Default::default()
        };
        // 实测存活 2.1 GB：2100 / 0.6 = 3500 → 3.5 GB。
        let plan_g1 = plan(&pc, &pack, &learned);
        assert_eq!(plan_g1.heap_mb, 3584);
        assert!(plan_g1.basis.contains("3 局"));
        let zgc = Settings {
            gc: GcChoice::Zgc,
            ..learned.clone()
        };
        assert_eq!(plan(&pc, &pack, &zgc).heap_mb, 4608);
        // 出过整堆回收：至少给到那一局的 1.25 倍。
        let pressured = Settings {
            learned: Some(Learned {
                floor_mb: Some(5120),
                ..learned.learned.clone().unwrap()
            }),
            ..Default::default()
        };
        assert_eq!(plan(&pc, &pack, &pressured).heap_mb, 5120);
        // 手动内存优先。
        let manual = Settings {
            memory_mb: Some(8192),
            ..learned
        };
        assert_eq!(plan(&pc, &pack, &manual).heap_mb, 8192);
    }

    #[test]
    fn manual_choices_are_respected_with_warnings() {
        let pc = machine(16, 8);
        let settings = Settings {
            memory_mb: Some(14 * 1024),
            gc: GcChoice::Zgc,
            ..Default::default()
        };
        let plan = plan(&pc, &work(17, Loader::Fabric, 10), &settings);
        assert_eq!(plan.heap_mb, 14 * 1024);
        assert_eq!(plan.collector, Collector::Zgc);
        // 超过建议上限、Java 17 的 ZGC 不分代、此刻空闲内存不够。
        assert_eq!(plan.warnings.len(), 3);
        let old = plan_for_gc(&pc, &work(8, Loader::Vanilla, 0), GcChoice::Zgc);
        assert_eq!(old.collector, Collector::G1);
    }

    fn plan_for_gc(machine: &Machine, work: &Workload, gc: GcChoice) -> Plan {
        plan(
            machine,
            work,
            &Settings {
                gc,
                ..Default::default()
            },
        )
    }

    #[test]
    fn newer_java_only_gets_product_flags() {
        let plan = auto(&machine(16, 8), &work(30, Loader::Vanilla, 0));
        let args = plan.args();
        assert!(args.contains(&"-XX:+UseG1GC".to_string()));
        assert!(
            !args
                .iter()
                .any(|a| a.contains("Unlock") || a.contains("NewSize"))
        );
        assert!(!args.iter().any(|a| a.contains("CompactObjectHeaders")));
        let java25 = auto(&machine(16, 8), &work(25, Loader::Vanilla, 0)).args();
        assert!(java25.contains(&"-XX:+UseCompactObjectHeaders".to_string()));
    }

    #[test]
    fn user_arguments_win() {
        let settings = Settings {
            extra: split_args("-Xmx6G -XX:+UseShenandoahGC -XX:+PerfDisableSharedMem"),
            ..Default::default()
        };
        let plan = plan(&machine(16, 8), &work(21, Loader::Vanilla, 0), &settings);
        let mut jvm = vec!["-Xss1M".to_string()];
        plan.apply(&mut jvm);
        assert_eq!(
            jvm,
            vec![
                "-Xss1M",
                "-XX:+UnlockExperimentalVMOptions",
                "-Xmx6G",
                "-XX:+UseShenandoahGC",
                "-XX:+PerfDisableSharedMem",
            ]
        );
    }

    #[test]
    fn unlock_stays_before_experimental_flags() {
        let settings = Settings {
            extra: vec!["-XX:+UnlockExperimentalVMOptions".into()],
            ..Default::default()
        };
        let args = plan(&machine(16, 8), &work(21, Loader::Vanilla, 0), &settings).args();
        let unlock = args
            .iter()
            .position(|a| a == "-XX:+UnlockExperimentalVMOptions")
            .unwrap();
        let new_size = args
            .iter()
            .position(|a| a.starts_with("-XX:G1NewSizePercent"))
            .unwrap();
        assert!(unlock < new_size);
    }

    #[test]
    fn splits_quoted_arguments() {
        assert_eq!(
            split_args(r#" -Dname="a b"  -Dx='' -Xmx4G "#),
            vec!["-Dname=a b", "-Dx=", "-Xmx4G"]
        );
        assert!(split_args("   ").is_empty());
    }

    #[test]
    fn unknown_machine_falls_back_to_old_default() {
        let plan = auto(&Machine::default(), &work(21, Loader::Forge, 300));
        assert_eq!(plan.heap_mb, UNKNOWN_MACHINE_MB);
    }

    #[test]
    fn loader_comes_from_the_main_class() {
        assert_eq!(
            Loader::from_main_class("cpw.mods.bootstraplauncher.BootstrapLauncher"),
            Loader::Forge
        );
        assert_eq!(
            Loader::from_main_class("net.fabricmc.loader.impl.launch.knot.KnotClient"),
            Loader::Fabric
        );
        assert_eq!(
            Loader::from_main_class("net.minecraft.launchwrapper.Launch"),
            Loader::Forge
        );
        assert_eq!(
            Loader::from_main_class("net.minecraft.client.main.Main"),
            Loader::Vanilla
        );
    }

    #[test]
    fn a_custom_main_class_falls_back_to_the_libraries() {
        let resolved = |main: &str, libs: &[&str]| crate::manifest::Resolved {
            id: "pack".into(),
            main_class: main.into(),
            client_jar: std::path::PathBuf::new(),
            client_jar_id: "pack".into(),
            asset_index: None,
            libraries: libs
                .iter()
                .map(|name| serde_json::from_value(serde_json::json!({ "name": name })).unwrap())
                .collect(),
            arguments: Default::default(),
            legacy_arguments: None,
            java_major: None,
            java_component: None,
            logging: None,
            chain: vec!["pack".into()],
        };
        let custom = "com.example.bootstrap.Main";
        assert_eq!(
            Loader::detect(&resolved(
                custom,
                &["net.minecraftforge:forge:1.7.10-10.13.4.1614-1.7.10:universal"]
            )),
            Loader::Forge
        );
        assert_eq!(
            Loader::detect(&resolved(custom, &["net.fabricmc:fabric-loader:0.16.10"])),
            Loader::Fabric
        );
        assert_eq!(
            Loader::detect(&resolved(custom, &["org.lwjgl:lwjgl:3.3.3"])),
            Loader::Vanilla
        );
    }

    /// 用本机装的每个 Java 跑一遍生成的参数，确认 JVM 都认。
    #[test]
    #[ignore = "需要本机装有 Java"]
    fn generated_flags_start_every_installed_java() {
        let root = crate::paths::Root::new(crate::paths::Root::default_root());
        for java in java::find_all(&root) {
            for gc in GcChoice::ALL {
                let w = Workload {
                    java_major: java.major,
                    java_64bit: java.is_64bit(),
                    graal: java.is_graal(),
                    loader: Loader::Forge,
                    mods: 120,
                    official: Vec::new(),
                };
                let pc = Machine {
                    available_mb: Machine::detect().available_mb,
                    ..machine(16, 8)
                };
                let plan = plan_for_gc(&pc, &w, gc);
                let out = std::process::Command::new(&java.path)
                    .args(plan.args())
                    .arg("-version")
                    .output()
                    .unwrap();
                let stderr = String::from_utf8_lossy(&out.stderr);
                assert!(out.status.success(), "{}: {stderr}", java.label());
                assert!(
                    !stderr.contains("warning") || stderr.contains("JVMCI"),
                    "{} {:?}: {stderr}",
                    java.label(),
                    gc
                );
            }
        }
    }

    #[test]
    fn reserved_memory_downgrades_auto_without_blocking_manual() {
        let pc = Machine {
            total_mb: Some(16 * 1024),
            available_mb: Some(10 * 1024),
            threads: 8,
        };
        let pack = work(21, Loader::Forge, 150);
        // 单会话：6.5 GB。
        assert_eq!(auto(&pc, &pack).heap_mb, 6656);

        // 另一会话预留 7.5 GB：有效上限 16 - 3.2 - 1.07 - 7.5 = 4.23 -> 4 GB。
        let auto_plan = plan(
            &pc,
            &pack,
            &Settings {
                reserved_mb: 7680,
                ..Default::default()
            },
        );
        assert_eq!(auto_plan.heap_mb, 4096);
        assert!(
            auto_plan
                .warnings
                .iter()
                .any(|w| w.contains("多开总内存吃紧")),
            "{:?}",
            auto_plan.warnings
        );

        // 极端预留也不低于 AUTO_MIN_MB。
        let floor_plan = plan(
            &pc,
            &pack,
            &Settings {
                reserved_mb: 14 * 1024,
                ..Default::default()
            },
        );
        assert_eq!(floor_plan.heap_mb, AUTO_MIN_MB);

        // 手动设置只提醒、绝不硬拦。
        let manual = plan(
            &pc,
            &pack,
            &Settings {
                memory_mb: Some(8192),
                reserved_mb: 8192,
                ..Default::default()
            },
        );
        assert_eq!(manual.heap_mb, 8192);
        assert!(
            manual.warnings.iter().any(|w| w.contains("多开总内存吃紧")),
            "{:?}",
            manual.warnings
        );
    }

    #[test]
    fn memory_ledger_uses_global_ids_raii_rollback_and_keeps_long_lived_pids() {
        let dir =
            std::env::temp_dir().join(format!("cairn-ledger-{}", uuid::Uuid::new_v4().simple()));
        let root = Root::new(&dir);
        let me = std::process::id();
        let g1 = reserve_memory_auto(&root, "procA-s1", me, 4096).unwrap();
        let g2 = reserve_memory_auto(&root, "procB-s1", me, 2048).unwrap();
        assert_eq!(reserved_memory_mb(&root), 6144);
        // 更新 PID 后仍计入。
        update_reservation_pid(&root, g1.reservation_id(), me).unwrap();
        // 同 reservation_id 覆盖而非叠加。
        let g2_new = reserve_memory_auto(&root, "procB-s1", me, 3072).unwrap();
        assert_eq!(reserved_memory_mb(&root), 7168);
        // RAII Drop 自动回滚。
        drop(g2_new);
        assert_eq!(reserved_memory_mb(&root), 4096);
        drop(g2);
        assert_eq!(reserved_memory_mb(&root), 4096);
        // 更新不存在的条目应报错。
        assert!(update_reservation_pid(&root, "missing-id", me).is_err());
        // 存活 PID 即使 started_at 超过 24 小时也绝不误删；PID 复用（owner_start_id 不匹配）与死 PID 会被清理。
        let my_start = process_start_id(me).unwrap_or(0);
        let ledger = MemoryLedger {
            entries: vec![
                MemoryReservation {
                    reservation_id: "long-lived".into(),
                    pid: me,
                    owner_start_id: my_start,
                    heap_mb: 1024,
                    started_at: 0,
                    profile: None,
                    game_dir_key: None,
                },
                MemoryReservation {
                    reservation_id: "dead".into(),
                    pid: u32::MAX - 1,
                    owner_start_id: 0,
                    heap_mb: 8192,
                    started_at: unix_now(),
                    profile: Some("dead-pack".into()),
                    game_dir_key: None,
                },
                MemoryReservation {
                    reservation_id: "reused-pid".into(),
                    pid: me,
                    owner_start_id: my_start.saturating_add(999_999),
                    heap_mb: 4096,
                    started_at: unix_now(),
                    profile: None,
                    game_dir_key: None,
                },
            ],
        };
        crate::paths::write_atomic(&ledger_path(&root), &serde_json::to_vec(&ledger).unwrap())
            .unwrap();
        let expected_after_prune = if my_start > 0 { 1024 } else { 1024 + 4096 };
        assert_eq!(reserved_memory_mb(&root), expected_after_prune);
        // 清理 reused-pid（若本平台无 start_id）以便后续精确断言。
        release_memory_id(&root, "reused-pid");
        assert_eq!(reserved_memory_mb(&root), 1024);

        // 原子 plan_and_reserve：自动扣减已预留并写入守卫，Drop 立即回滚；同时追踪游离 JVM 目标目录。
        let pc = Machine {
            total_mb: Some(16 * 1024),
            available_mb: Some(10 * 1024),
            threads: 8,
        };
        let pack = work(21, Loader::Forge, 150);
        let dir1 = dir.join("pack-1");
        let dir2 = dir.join("pack-2");
        let (p1, r1) = plan_and_reserve(
            &root,
            ReservationTarget {
                id: "auto-1",
                owner_pid: me,
                profile: "pack-1",
                game_dir: &dir1,
            },
            &pc,
            &pack,
            &Settings::default(),
        )
        .unwrap();
        assert_eq!(p1.heap_mb, 6656);
        assert_eq!(reserved_memory_mb(&root), 1024 + 6656);
        assert!(has_live_jvm_for_dir(&root, "pack-1", &dir.join("other")));
        assert!(has_live_jvm_for_dir(&root, "other", &dir1));
        assert!(!has_live_jvm_for_dir(&root, "dead-pack", &dir2));
        let (p2, r2) = plan_and_reserve(
            &root,
            ReservationTarget {
                id: "auto-2",
                owner_pid: me,
                profile: "pack-2",
                game_dir: &dir2,
            },
            &pc,
            &pack,
            &Settings::default(),
        )
        .unwrap();
        assert!(
            p2.heap_mb < p1.heap_mb,
            "应扣除 r1 预留: {} vs {}",
            p2.heap_mb,
            p1.heap_mb
        );
        drop(r2);
        assert!(!has_live_jvm_for_dir(&root, "pack-2", &dir2));
        assert_eq!(reserved_memory_mb(&root), 1024 + 6656);
        let id = r1.disarm();
        assert_eq!(
            reserved_memory_mb(&root),
            1024 + 6656,
            "disarm 后 Drop 不应释放"
        );
        assert!(has_live_jvm_for_dir(&root, "pack-1", &dir1));
        release_memory_id(&root, &id);
        assert!(!has_live_jvm_for_dir(&root, "pack-1", &dir1));
        assert_eq!(reserved_memory_mb(&root), 1024);
        drop(g1);
        let _ = std::fs::remove_dir_all(dir);
    }
}
