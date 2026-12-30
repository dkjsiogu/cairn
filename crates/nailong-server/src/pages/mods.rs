//! Mod：已装的列表、拖入、启停、更新、查客户端 Mod、和客户端比对、在线找。

use crate::app::{App, Page};
use crate::tasks::report;
use crate::ui::*;
use nailong_core::error::{Error, Result};
use nailong_core::installed::{self, InstalledEntry, UpdateCandidate};
use nailong_core::mods::{self, ContentKind, Project, SearchPage};
use nailong_core::paths;
use nailong_core::server::sides::{self, Diff, Pick, Verdict};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Installed,
    Browse,
    Check,
    Compare,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Filter {
    #[default]
    All,
    On,
    Off,
    Updates,
    Duplicates,
}

type Icon = (String, Option<Vec<u8>>);

pub struct ModsState {
    pub tab: Tab,
    list: Vec<InstalledEntry>,
    sizes: HashMap<String, u64>,
    scanning: bool,
    scanned: bool,
    /// 上次核对时文件夹的样子，变了才重扫。
    signature: u64,
    query: String,
    filter: Filter,
    pub focus: bool,
    updates: Vec<UpdateCandidate>,
    recent: HashSet<String>,
    // 在线找
    find: String,
    hits: Vec<Project>,
    total: u64,
    loading: bool,
    searched: bool,
    request: u64,
    installing: Option<String>,
    // 查客户端 Mod、比对
    verdicts: Option<Vec<Verdict>>,
    offline: bool,
    diff: Option<(PathBuf, Diff)>,
    // 图标
    icons: HashMap<String, egui::TextureHandle>,
    asked: HashSet<String>,
    icon_jobs: mpsc::Sender<(String, String)>,
    icon_rx: mpsc::Receiver<Icon>,
}

impl ModsState {
    pub fn new(ctx: &egui::Context) -> Self {
        let (icon_jobs, jobs) = mpsc::channel::<(String, String)>();
        let (done, icon_rx) = mpsc::channel::<Icon>();
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..4 {
            let (jobs, done, ctx) = (jobs.clone(), done.clone(), ctx.clone());
            std::thread::spawn(move || {
                loop {
                    let job = jobs.lock().map(|rx| rx.recv());
                    let Ok(Ok((key, url))) = job else { break };
                    if done.send((key, mods::fetch_icon(&url).ok())).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
        }
        Self {
            tab: Tab::default(),
            list: Vec::new(),
            sizes: HashMap::new(),
            scanning: false,
            scanned: false,
            signature: 0,
            query: String::new(),
            filter: Filter::default(),
            focus: false,
            updates: Vec::new(),
            recent: HashSet::new(),
            find: String::new(),
            hits: Vec::new(),
            total: 0,
            loading: false,
            searched: false,
            request: 0,
            installing: None,
            verdicts: None,
            offline: false,
            diff: None,
            icons: HashMap::new(),
            asked: HashSet::new(),
            icon_jobs,
            icon_rx,
        }
    }

    pub fn reset(&mut self) {
        self.list.clear();
        self.sizes.clear();
        self.scanning = false;
        self.scanned = false;
        self.signature = 0;
        self.updates.clear();
        self.recent.clear();
        self.hits.clear();
        self.searched = false;
        self.request += 1;
        self.loading = false;
        self.installing = None;
        self.verdicts = None;
        self.offline = false;
        self.diff = None;
        self.tab = Tab::Installed;
    }
}

fn key(project: &Project) -> String {
    format!("{}:{}", project.source.label(), project.id)
}

/// Mod 文件夹的样子：名字、大小、时间。
fn signature(dir: &Path) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut items: Vec<(std::ffi::OsString, u64, Option<std::time::SystemTime>)> =
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let meta = e.metadata().ok()?;
                Some((e.file_name(), meta.len(), meta.modified().ok()))
            })
            .collect();
    items.sort();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    items.hash(&mut hasher);
    hasher.finish()
}

impl App {
    fn mods_dir(&self) -> Option<PathBuf> {
        Some(self.server()?.dir.join("mods"))
    }

    pub fn scan_mods(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let dir = server.dir.join("mods");
        let now = signature(&dir);
        if self.mods.scanning || (self.mods.scanned && now == self.mods.signature) {
            return;
        }
        self.mods.scanning = true;
        if self.mods.list.is_empty() {
            // 先摆出上次的，后台核对。
            self.mods.list = installed::load(&server.dir).entries;
            self.mods.list.retain(|e| e.kind == ContentKind::Mod);
        }
        let id = server.id.clone();
        let sel_gen = self.selection_gen;
        self.run(
            move || {
                let list = installed::scan(&server.dir, ContentKind::Mod);
                let sizes: HashMap<String, u64> = list
                    .iter()
                    .flatten()
                    .filter_map(|e| {
                        let len = installed::path_of(&server.dir, e).metadata().ok()?.len();
                        Some((e.file.clone(), len))
                    })
                    .collect();
                (list, sizes, signature(&dir))
            },
            move |app, (list, sizes, signature)| {
                if app.selection_gen != sel_gen || app.selected.as_ref() != Some(&id) {
                    return;
                }
                app.mods.scanning = false;
                match list {
                    Ok(list) => {
                        app.mods.list = list;
                        app.mods.sizes = sizes;
                        app.mods.signature = signature;
                        app.mods.scanned = true;
                    }
                    Err(e) => app.error = Some(e.to_string()),
                }
            },
        );
    }

    /// 强制重扫。
    fn rescan_mods(&mut self) {
        self.mods.signature = 0;
        self.mods.scanned = false;
        self.scan_mods();
    }

    pub fn import_mods(&mut self, paths: Vec<PathBuf>) {
        let Some(server) = self.server().cloned() else {
            self.error = Some("先添加一台服务器".into());
            return;
        };
        let existing: Vec<String> = paths
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
            .filter(|f| installed::contains(&server.dir, ContentKind::Mod, f))
            .collect();
        if existing.is_empty() {
            self.do_import_mods(paths, false);
            return;
        }
        let detail = existing.join("、");
        self.ask(
            &format!("{} 个 Mod 已经有了", existing.len()),
            &format!("{} 会换成新拖进来的。", short_text(&detail, 120)),
            "替换",
            move |app| app.do_import_mods(paths, true),
        );
    }

    fn do_import_mods(&mut self, paths: Vec<PathBuf>, replace: bool) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let sel_gen = self.selection_gen;
        let server_id = server.id.clone();
        self.start(
            "装 Mod",
            move |_| {
                let mut files = Vec::new();
                for path in &paths {
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if replace {
                        for old in [name.clone(), format!("{name}.disabled")] {
                            let old = server.dir.join("mods").join(old);
                            // 拖的就是这个文件本身时别把它扔了。
                            if old.is_file() && !same_file(&old, path) {
                                paths::to_trash(&old)?;
                            }
                        }
                    }
                    if !same_file(&server.dir.join("mods").join(&name), path) {
                        installed::import_local(&server.dir, ContentKind::Mod, path)?;
                    }
                    files.push(name);
                }
                let infos = sides::scan(&server.dir.join("mods"), &nailong_core::progress::noop())?;
                let (new, old): (Vec<_>, Vec<_>) = infos
                    .into_iter()
                    .filter(|i| i.enabled)
                    .partition(|i| files.contains(&i.file));
                let client: Vec<String> = new
                    .iter()
                    .filter(|i| i.declared_client)
                    .map(|i| i.name.clone())
                    .collect();
                // 同一个 Mod 的旧文件。
                let stale: Vec<String> = old
                    .into_iter()
                    .filter(|o| {
                        new.iter()
                            .any(|n| n.ids.first().is_some_and(|id| o.ids.first() == Some(id)))
                    })
                    .map(|o| o.file)
                    .collect();
                Ok((files, client, stale))
            },
            move |app, result| {
                let same =
                    app.selection_gen == sel_gen && app.selected.as_ref() == Some(&server_id);
                match result {
                    Ok((files, client, stale)) => {
                        if !same {
                            app.notice(format!("已装 {} 个 Mod", files.len()));
                            return;
                        }
                        app.needs_restart(format!("装了 {} 个 Mod", files.len()));
                        if client.is_empty() {
                            app.notice(format!("已装 {} 个 Mod", files.len()));
                        } else {
                            app.error = Some(format!(
                                "{} 声明只在客户端用，开服前停用它",
                                short_text(&client.join("、"), 80)
                            ));
                        }
                        app.mods.recent = files.into_iter().collect();
                        app.page = Page::Mods;
                        app.mods.tab = Tab::Installed;
                        app.rescan_mods();
                        if !stale.is_empty() {
                            app.ask_disable_old(stale);
                        }
                    }
                    Err(e) => {
                        app.error = Some(e.to_string());
                        if same {
                            app.rescan_mods();
                        }
                    }
                }
            },
        );
    }

    /// 装了新的，旧的还在：两份一起加载会起不来。
    fn ask_disable_old(&mut self, files: Vec<String>) {
        self.ask(
            "停用旧版本？",
            &format!(
                "{} 和刚装的是同一个 Mod。",
                short_text(&files.join("、"), 120)
            ),
            "停用旧的",
            move |app| {
                for file in files {
                    if let Some(entry) = app
                        .mods
                        .list
                        .iter()
                        .find(|e| e.file == file && e.enabled)
                        .cloned()
                    {
                        app.set_mod_enabled(&entry, false);
                    }
                }
            },
        );
    }

    fn set_mod_enabled(&mut self, entry: &InstalledEntry, on: bool) {
        let Some(dir) = self.server().map(|s| s.dir.clone()) else {
            return;
        };
        let mut copy = entry.clone();
        match installed::set_enabled(&dir, &mut copy, on) {
            Ok(()) => {
                if let Some(e) = self.mods.list.iter_mut().find(|e| e.file == entry.file) {
                    *e = copy;
                }
                self.mods.signature = signature(&dir.join("mods"));
                if let Some(list) = &mut self.mods.verdicts {
                    list.retain(|v| v.info.file != entry.file);
                }
                let verb = if on { "启用" } else { "停用" };
                self.needs_restart(format!("{verb} {}", entry.name));
            }
            Err(e) => {
                // Windows 上开着服改不了名。
                self.error = Some(e.to_string());
                self.rescan_mods();
            }
        }
    }

    fn delete_mod(&mut self, entry: &InstalledEntry) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let sel_gen = self.selection_gen;
        let server_id = server.id.clone();
        let entry = entry.clone();
        self.ask(
            &format!("删掉 {}？", entry.name),
            "移到回收站。",
            "删除",
            move |app| {
                let path = installed::path_of(&server.dir, &entry);
                app.run(
                    move || paths::to_trash(&path).map(|()| entry.name),
                    move |app, result| {
                        let same = app.selection_gen == sel_gen
                            && app.selected.as_ref() == Some(&server_id);
                        match result {
                            Ok(name) => {
                                if same {
                                    app.needs_restart(format!("删了 {name}"));
                                }
                                app.notice(format!("{name} 在回收站里"));
                            }
                            Err(e) => app.error = Some(e.to_string()),
                        }
                        if same {
                            app.rescan_mods();
                        }
                    },
                );
            },
        );
    }

    /// 查更新要的版本和加载器。
    fn content_target(&mut self) -> Option<(String, mods::Loader)> {
        let runtime = self.runtime()?;
        let target = runtime.mc.clone().zip(runtime.loader.content());
        if target.is_none() {
            self.error = Some("这个服务端不装 Mod".into());
        }
        target
    }

    fn check_mod_updates(&mut self) {
        let Some((mc, loader)) = self.content_target() else {
            return;
        };
        let Some(server) = self.server().cloned() else {
            return;
        };
        let sel_gen = self.selection_gen;
        let server_id = server.id.clone();
        self.start(
            "检查更新",
            move |sink| {
                (sink)(nailong_core::progress::Progress::stage("认一认 Mod"));
                // 手工放进来的先认出是哪个项目；连不上就只查认识的。
                if let Err(Error::Cancelled) = sides::link_modrinth(&server.dir) {
                    return Err(Error::Cancelled);
                }
                (sink)(nailong_core::progress::Progress::stage("查最新版本"));
                let entries: Vec<InstalledEntry> = installed::load(&server.dir)
                    .entries
                    .into_iter()
                    .filter(|e| e.kind == ContentKind::Mod && e.project_id.is_some())
                    .collect();
                Ok(installed::check_updates(&entries, &mc, loader))
            },
            move |app, result| {
                if app.selection_gen != sel_gen || app.selected.as_ref() != Some(&server_id) {
                    return;
                }
                match result {
                    Ok(list) if list.is_empty() => app.notice("都是最新的"),
                    Ok(list) => {
                        app.mods.updates = list;
                        app.mods.filter = Filter::Updates;
                    }
                    Err(e) => app.error = Some(e.to_string()),
                }
            },
        );
    }

    fn update_mods(&mut self, list: Vec<UpdateCandidate>) {
        let (Some((mc, loader)), Some(server)) = (self.content_target(), self.server().cloned())
        else {
            return;
        };
        let sel_gen = self.selection_gen;
        let server_id = server.id.clone();
        let done: HashSet<String> = list.iter().map(|c| c.entry.file.clone()).collect();
        self.start(
            "更新 Mod",
            move |sink| {
                let dir = server.dir.join("mods");
                let plans = installed::plan_updates(&list, &mc, loader)?;
                let mut all: Vec<mods::Version> = Vec::new();
                for version in plans.iter().flatten() {
                    if !all.iter().any(|v| v.file_name == version.file_name) {
                        all.push(version.clone());
                    }
                }
                mods::download_plan(&dir, &all, true, sink)?;
                let old = installed::load(&server.dir).entries;
                for (candidate, plan) in list.iter().zip(&plans) {
                    installed::record_versions(&server.dir, ContentKind::Mod, plan)?;
                    for version in plan {
                        // 旧文件进回收站，不直接删。
                        for entry in old.iter().filter(|e| {
                            e.source == Some(version.source)
                                && e.project_id.as_deref() == Some(version.project_id.as_str())
                                && e.file != version.file_name
                        }) {
                            let path = installed::path_of(&server.dir, entry);
                            if path.is_file() {
                                paths::to_trash(&path)?;
                            }
                        }
                        // 停用着的更新后还是停用。
                        if !candidate.entry.enabled
                            && version.project_id == candidate.latest.project_id
                        {
                            let index = installed::load(&server.dir);
                            if let Some(entry) =
                                index.entries.iter().find(|e| e.file == version.file_name)
                            {
                                installed::set_enabled(&server.dir, &mut entry.clone(), false)?;
                            }
                        }
                    }
                }
                Ok(list.len())
            },
            move |app, result| {
                let same =
                    app.selection_gen == sel_gen && app.selected.as_ref() == Some(&server_id);
                match result {
                    Ok(n) => {
                        if same {
                            app.needs_restart(format!("更新了 {n} 个 Mod"));
                            app.mods.updates.retain(|c| !done.contains(&c.entry.file));
                            if app.mods.updates.is_empty() {
                                app.mods.filter = Filter::All;
                            }
                        }
                        report(app, Ok(format!("已更新 {n} 个，旧的在回收站")));
                    }
                    Err(e) => report(app, Err(e)),
                }
                if same {
                    app.rescan_mods();
                }
            },
        );
    }

    /// 找一找哪些 Mod 不该装在服务端。
    fn check_sides(&mut self) {
        let Some(dir) = self.mods_dir() else { return };
        let sel_gen = self.selection_gen;
        let server_id = self.selected.clone();
        self.start(
            "查客户端 Mod",
            move |sink| {
                let infos: Vec<_> = sides::scan(&dir, sink)?
                    .into_iter()
                    .filter(|i| i.enabled)
                    .collect();
                let hashes: Vec<String> = infos.iter().map(|i| i.sha1.clone()).collect();
                let (known, offline) = match sides::unsupported_on_server(&hashes) {
                    Ok(set) => (set, false),
                    Err(Error::Cancelled) => return Err(Error::Cancelled),
                    Err(_) => (HashSet::new(), true),
                };
                let list: Vec<Verdict> = sides::classify(infos, &known)
                    .into_iter()
                    .filter(|v| v.pick != Pick::Keep)
                    .collect();
                Ok((list, offline))
            },
            move |app, result| {
                if app.selection_gen != sel_gen || app.selected != server_id {
                    return;
                }
                match result {
                    Ok((list, offline)) => {
                        app.mods.verdicts = Some(list);
                        app.mods.offline = offline;
                    }
                    Err(e) => report(app, Err(e)),
                }
            },
        );
    }

    fn compare_client(&mut self) {
        let Some(dir) = self.mods_dir() else { return };
        let Some(picked) = rfd::FileDialog::new()
            .set_title("选客户端的版本文件夹或 mods 文件夹")
            .pick_folder()
        else {
            return;
        };
        let client = if picked.join("mods").is_dir() {
            picked.join("mods")
        } else {
            picked
        };
        let sel_gen = self.selection_gen;
        let server_id = self.selected.clone();
        self.start(
            "和客户端比对",
            move |sink| {
                let theirs = sides::scan(&client, sink)?;
                if theirs.is_empty() {
                    return Err(Error::Plain("那里没有 Mod".into()));
                }
                let ours = sides::scan(&dir, sink)?;
                Ok((client, sides::compare(&ours, &theirs)))
            },
            move |app, result| {
                if app.selection_gen != sel_gen || app.selected != server_id {
                    return;
                }
                match result {
                    Ok(diff) => app.mods.diff = Some(diff),
                    Err(e) => report(app, Err(e)),
                }
            },
        );
    }

    fn update_from_client(&mut self, files: Vec<PathBuf>) {
        self.import_mods(files);
        self.mods.diff = None;
    }

    // ---- 在线找 ----

    pub fn browse_mods(&mut self, offset: usize) {
        let Some((mc, loader)) = self.content_target() else {
            return;
        };
        self.mods.request += 1;
        let sel_gen = self.selection_gen;
        let request = self.mods.request;
        self.mods.loading = true;
        self.mods.searched = true;
        let query = self.mods.find.trim().to_string();
        let work =
            move || -> Result<SearchPage> { mods::search_server(&query, &mc, loader, offset, 30) };
        self.run(work, move |app, result| {
            if app.selection_gen != sel_gen || app.mods.request != request {
                return;
            }
            app.mods.loading = false;
            match result {
                Ok(page) => {
                    for project in &page.hits {
                        let key = key(project);
                        if let Some(url) = &project.icon_url
                            && app.mods.asked.insert(key.clone())
                        {
                            let _ = app.mods.icon_jobs.send((key, url.clone()));
                        }
                    }
                    app.mods.total = page.total;
                    if offset == 0 {
                        app.mods.hits = page.hits;
                    } else {
                        app.mods.hits.extend(page.hits);
                    }
                    if let Some(warning) = page.warnings.first() {
                        app.error = Some(warning.clone());
                    }
                }
                Err(e) => app.error = Some(e.to_string()),
            }
        });
    }

    pub fn drain_icons(&mut self, ctx: &egui::Context) {
        while let Ok((key, bytes)) = self.mods.icon_rx.try_recv() {
            let Some(image) = bytes.and_then(|b| image::load_from_memory(&b).ok()) else {
                continue;
            };
            let image = image.thumbnail(96, 96).to_rgba8();
            let size = [image.width() as usize, image.height() as usize];
            let color = egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw());
            let texture = ctx.load_texture(&key, color, egui::TextureOptions::LINEAR);
            self.mods.icons.insert(key, texture);
        }
    }

    fn install_mod(&mut self, project: Project) {
        let (Some((mc, loader)), Some(server)) = (self.content_target(), self.server().cloned())
        else {
            return;
        };
        let sel_gen = self.selection_gen;
        let server_id = server.id.clone();
        let id = key(&project);
        let name = project.name.clone();
        let started = self.start(
            "装 Mod",
            move |sink| {
                mods::install_project(&server.dir, ContentKind::Mod, &project, &mc, loader, sink)
            },
            move |app, result| {
                let same =
                    app.selection_gen == sel_gen && app.selected.as_ref() == Some(&server_id);
                if same {
                    app.mods.installing = None;
                }
                match result {
                    Ok(done) => {
                        if same {
                            app.needs_restart(format!("装了 {name}"));
                        }
                        let more = done.downloaded.saturating_sub(1);
                        app.notice(if more > 0 {
                            format!("已装 {name}，带上 {more} 个前置")
                        } else {
                            format!("已装 {name}")
                        });
                    }
                    Err(e) => report(app, Err(e)),
                }
                if same {
                    app.rescan_mods();
                }
            },
        );
        if started {
            self.mods.installing = Some(id);
        }
    }

    // ---- 界面 ----

    pub fn mods_page(&mut self, ui: &mut egui::Ui) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let on = self.mods.list.iter().filter(|e| e.enabled).count();
        let off = self.mods.list.len() - on;
        let subtitle = format!("{on} 个启用 · {off} 个停用");
        let mut import = false;
        header(ui, "Mod", &subtitle, |ui| {
            import = accent_outline(ui, "＋ 导入文件")
                .on_hover_text("也可以直接拖进来")
                .clicked();
            if action_link(ui, "打开文件夹").clicked() {
                open_folder(&server.dir.join("mods"));
            }
        });
        if import
            && let Some(files) = rfd::FileDialog::new()
                .add_filter("Mod", &["jar"])
                .pick_files()
        {
            self.import_mods(files);
        }
        ui.horizontal(|ui| {
            segmented_bar(ui, "mods_tab", |ui| {
                for (tab, label, n) in [
                    (Tab::Installed, "已装", self.mods.list.len()),
                    (Tab::Browse, "在线找", 0),
                    (Tab::Check, "查客户端 Mod", 0),
                    (Tab::Compare, "和客户端比对", 0),
                ] {
                    if content_tab(ui, label, n, self.mods.tab == tab).clicked() {
                        self.mods.tab = tab;
                        if tab == Tab::Browse && !self.mods.searched {
                            self.browse_mods(0);
                        }
                    }
                }
            });
        });
        ui.add_space(12.0);
        match self.mods.tab {
            Tab::Installed => self.installed_tab(ui, &server.dir),
            Tab::Browse => self.browse_tab(ui),
            Tab::Check => self.check_tab(ui),
            Tab::Compare => self.compare_tab(ui),
        }
    }

    fn installed_tab(&mut self, ui: &mut egui::Ui, dir: &Path) {
        let duplicates: HashMap<String, usize> = installed::duplicates(&self.mods.list)
            .into_iter()
            .enumerate()
            .flat_map(|(n, (_, items))| items.into_iter().map(move |e| (e.file, n)))
            .collect();
        let updates: HashMap<String, String> = self
            .mods
            .updates
            .iter()
            .map(|c| (c.entry.file.clone(), c.latest.version_number.clone()))
            .collect();
        let keep = |e: &InstalledEntry, f: Filter| match f {
            Filter::All => true,
            Filter::On => e.enabled,
            Filter::Off => !e.enabled,
            Filter::Updates => updates.contains_key(&e.file),
            Filter::Duplicates => duplicates.contains_key(&e.file),
        };
        let mut check = false;
        let mut update_all = false;
        ui.horizontal(|ui| {
            let m = &mut self.mods;
            let search = search_field(ui, &mut m.query, "搜索名称、文件名、ID", 220.0);
            if std::mem::take(&mut m.focus) {
                search.request_focus();
            }
            for (f, label, tone) in [
                (Filter::All, "全部", None),
                (Filter::On, "启用", None),
                (Filter::Off, "停用", Some(t::warn())),
                (Filter::Updates, "可更新", Some(t::accent())),
                (Filter::Duplicates, "重复", Some(t::warn())),
            ] {
                let n = m.list.iter().filter(|e| keep(e, f)).count();
                if n == 0 && f != Filter::All && m.filter != f {
                    continue;
                }
                let _ = tone;
                if chip(ui, &format!("{label} {n}"), m.filter == f).clicked() {
                    m.filter = f;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if updates.is_empty() {
                    check = tiny_button(ui, "检查更新").clicked();
                } else {
                    update_all = small_accent(ui, &format!("全部更新 {}", updates.len())).clicked();
                }
            });
        });
        if check {
            self.check_mod_updates();
        }
        if update_all {
            self.update_mods(self.mods.updates.clone());
        }
        ui.add_space(10.0);
        let query = self.mods.query.trim().to_lowercase();
        let filter = self.mods.filter;
        let mut rows: Vec<InstalledEntry> = self
            .mods
            .list
            .iter()
            .filter(|e| keep(e, filter))
            .filter(|e| {
                query.is_empty()
                    || e.name.to_lowercase().contains(&query)
                    || e.file.to_lowercase().contains(&query)
                    || e.mod_id
                        .as_deref()
                        .is_some_and(|id| id.to_lowercase().contains(&query))
            })
            .cloned()
            .collect();
        if filter == Filter::Duplicates {
            rows.sort_by_key(|e| duplicates.get(&e.file).copied());
        } else {
            rows.sort_by_key(|e| (!self.mods.recent.contains(&e.file), e.name.to_lowercase()));
        }
        if rows.is_empty() {
            let (title, detail) = if self.mods.scanning {
                ("正在读…", "")
            } else if self.mods.list.is_empty() {
                ("还没有 Mod", "把 jar 拖进来，或者在线找")
            } else {
                ("没有符合的 Mod", "换个筛选或搜索词")
            };
            empty(ui, title, detail);
            return;
        }
        let mut toggle = None;
        let mut delete = None;
        let mut update = None;
        let height = 46.0;
        egui::ScrollArea::vertical()
            .id_salt("mods_list")
            .auto_shrink([false, false])
            .show_rows(ui, height, rows.len(), |ui, range| {
                ui.set_width(ui.available_width() - 10.0);
                for entry in &rows[range] {
                    let (rect, response) = ui.allocate_exact_size(
                        egui::vec2(ui.available_width(), height),
                        egui::Sense::hover(),
                    );
                    list_row_fill(ui, rect, false, &response);
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .id_salt(("mod", &entry.file))
                            .max_rect(rect.shrink2(egui::vec2(10.0, 4.0)))
                            .layout(egui::Layout::left_to_right(egui::Align::Center)),
                    );
                    let ui = &mut child;
                    if toggle_switch(ui, entry.enabled).clicked() {
                        toggle = Some((entry.clone(), !entry.enabled));
                    }
                    ui.add_space(4.0);
                    let width = (ui.available_width() - 130.0).max(120.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(width, 42.0),
                        egui::Layout::top_down(egui::Align::LEFT),
                        |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add_space(2.0);
                            let color = if entry.enabled { t::ink() } else { t::dim() };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(&entry.name)
                                        .size(13.5)
                                        .family(bold_family())
                                        .color(color),
                                )
                                .truncate(),
                            );
                            let recent = self.mods.recent.contains(&entry.file);
                            let mut meta = Vec::new();
                            if recent {
                                meta.push("刚装".to_string());
                            }
                            if !entry.enabled {
                                meta.push("停用".into());
                            }
                            meta.push(entry.file.clone());
                            if let Some(size) = self.mods.sizes.get(&entry.file) {
                                meta.push(human_size(*size));
                            }
                            if let Some(source) = entry.source {
                                meta.push(source.label().into());
                            }
                            let color = if recent { t::accent() } else { t::sub() };
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(meta.join(" · "))
                                        .size(12.5)
                                        .color(color),
                                )
                                .truncate(),
                            );
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let menu = egui::containers::menu::MenuButton::from_button(
                            egui::Button::new(egui::RichText::new("⋯").size(15.0).color(t::sub()))
                                .fill(egui::Color32::TRANSPARENT)
                                .stroke(egui::Stroke::NONE)
                                .min_size(egui::vec2(26.0, 24.0)),
                        );
                        let _ = menu.ui(ui, |ui| {
                            ui.set_min_width(150.0);
                            if ui.button("在文件夹中显示").clicked() {
                                reveal_file(&installed::path_of(dir, entry));
                                ui.close();
                            }
                            if let Some(id) = &entry.mod_id
                                && ui.button("找它的配置").clicked()
                            {
                                self.config.query = id.clone();
                                self.page = Page::Config;
                                self.enter_page();
                                ui.close();
                            }
                            let text = egui::RichText::new("删除…").color(t::danger());
                            if ui.button(text).clicked() {
                                delete = Some(entry.clone());
                                ui.close();
                            }
                        });
                        if let Some(version) = updates.get(&entry.file)
                            && small_accent(ui, "更新").on_hover_text(version).clicked()
                        {
                            update = Some(entry.file.clone());
                        }
                    });
                }
            });
        if let Some((entry, on)) = toggle {
            self.set_mod_enabled(&entry, on);
        }
        if let Some(entry) = delete {
            self.delete_mod(&entry);
        }
        if let Some(file) = update {
            let one: Vec<UpdateCandidate> = self
                .mods
                .updates
                .iter()
                .filter(|c| c.entry.file == file)
                .cloned()
                .collect();
            self.update_mods(one);
        }
    }

    fn browse_tab(&mut self, ui: &mut egui::Ui) {
        let mut search = false;
        ui.horizontal(|ui| {
            let m = &mut self.mods;
            let field = search_field(ui, &mut m.find, "搜索 Modrinth 和 CurseForge", 320.0);
            if std::mem::take(&mut m.focus) {
                field.request_focus();
            }
            search = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            search |= tiny_button(ui, "搜索").clicked();
            if m.loading {
                busy_spinner(ui);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(runtime) = self
                    .selected
                    .as_ref()
                    .and_then(|id| self.runtimes.get(id))
                    .and_then(|r| r.as_ref())
                {
                    dim(ui, &format!("只看 {}", runtime.label()));
                }
            });
        });
        if search {
            self.browse_mods(0);
        }
        ui.add_space(10.0);
        if self.mods.hits.is_empty() {
            if !self.mods.loading {
                empty(ui, "没有找到", "换个词试试");
            }
            return;
        }
        let have: HashSet<String> = self
            .mods
            .list
            .iter()
            .filter_map(|e| Some(format!("{}:{}", e.source?.label(), e.project_id.as_ref()?)))
            .collect();
        let hits = self.mods.hits.clone();
        let busy = self.task.is_some();
        let mut install = None;
        let mut more = false;
        scroll(ui, "mods_browse", |ui| {
            for project in &hits {
                let id = key(project);
                let (rect, response) = ui.allocate_exact_size(
                    egui::vec2(ui.available_width(), 58.0),
                    egui::Sense::hover(),
                );
                list_row_fill(ui, rect, false, &response);
                let icon = egui::Rect::from_center_size(
                    egui::pos2(rect.left() + 30.0, rect.center().y),
                    egui::vec2(38.0, 38.0),
                );
                if let Some(texture) = self.mods.icons.get(&id) {
                    ui.painter().add(
                        egui::epaint::RectShape::filled(icon, motion::R, egui::Color32::WHITE)
                            .with_texture(
                                texture.id(),
                                egui::Rect::from_min_max(
                                    egui::pos2(0.0, 0.0),
                                    egui::pos2(1.0, 1.0),
                                ),
                            ),
                    );
                } else {
                    let tone = t::monogram_tone(&project.name);
                    ui.painter()
                        .rect_filled(icon, motion::R, t::tint(tone, 0.14));
                    ui.painter().text(
                        icon.center(),
                        egui::Align2::CENTER_CENTER,
                        project.name.chars().next().unwrap_or('?').to_uppercase(),
                        egui::FontId::new(16.0, bold_family()),
                        tone,
                    );
                }
                let area = egui::Rect::from_min_max(
                    egui::pos2(rect.left() + 60.0, rect.top() + 7.0),
                    egui::pos2(rect.right() - 10.0, rect.bottom() - 5.0),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(("hit", &id))
                        .max_rect(area)
                        .layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                let ui = &mut child;
                let width = (ui.available_width() - 190.0).max(120.0);
                ui.allocate_ui_with_layout(
                    egui::vec2(width, 44.0),
                    egui::Layout::top_down(egui::Align::LEFT),
                    |ui| {
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&project.name)
                                    .size(14.0)
                                    .family(bold_family()),
                            )
                            .truncate(),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&project.summary)
                                    .size(12.5)
                                    .color(t::sub()),
                            )
                            .truncate(),
                        )
                        .on_hover_text(&project.summary);
                    },
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if have.contains(&id) {
                        tag_pill(ui, "✓ 已装", t::ok(), t::tint(t::ok(), 0.14));
                    } else if self.mods.installing.as_ref() == Some(&id) {
                        busy_spinner(ui);
                    } else if busy {
                        ui.label(egui::RichText::new("等一下").size(12.5).color(t::dim()));
                    } else if small_accent(ui, "安装")
                        .on_hover_text("装最新的，带上前置")
                        .clicked()
                    {
                        install = Some(project.clone());
                    }
                    ui.label(
                        egui::RichText::new(format!(
                            "{} · {}",
                            compact(project.downloads),
                            project.source.label()
                        ))
                        .size(12.5)
                        .color(t::dim()),
                    );
                });
            }
            if (hits.len() as u64) < self.mods.total {
                ui.add_space(8.0);
                ui.vertical_centered(|ui| {
                    more = tiny_button(ui, "更多").clicked() && !self.mods.loading;
                });
            }
        });
        if let Some(project) = install {
            self.install_mod(project);
        }
        if more {
            self.browse_mods(hits.len());
        }
    }

    fn check_tab(&mut self, ui: &mut egui::Ui) {
        let busy = self.task.is_some();
        let Some(list) = self.mods.verdicts.clone() else {
            empty(
                ui,
                "找出不该装在服务端的 Mod",
                "看 Mod 自己的声明，再按文件校验值问 Modrinth",
            );
            ui.add_space(14.0);
            ui.vertical_centered(|ui| {
                if motion::primary_sized(ui, "开始查", !busy, 120.0, 36.0, 14.0) {
                    self.check_sides();
                }
            });
            return;
        };
        let sure: Vec<&Verdict> = list.iter().filter(|v| v.pick == Pick::Disable).collect();
        let mut all = false;
        let mut again = false;
        ui.horizontal(|ui| {
            note(
                ui,
                &format!(
                    "{} 个确定，{} 个要你看",
                    sure.len(),
                    list.len() - sure.len()
                ),
            );
            if self.mods.offline {
                ui.label(
                    egui::RichText::new("没连上 Modrinth，只看了 Mod 自己的声明")
                        .size(13.0)
                        .color(t::warn()),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !sure.is_empty() {
                    all = small_accent(ui, &format!("停用确定的 {} 个", sure.len())).clicked();
                }
                again = tiny_button(ui, "再查一次").clicked();
            });
        });
        ui.add_space(8.0);
        if list.is_empty() {
            empty(ui, "没有客户端 Mod", "");
        }
        let mut off: Vec<String> = Vec::new();
        if all {
            off = sure.iter().map(|v| v.info.file.clone()).collect();
        }
        scroll(ui, "mods_check", |ui| {
            for v in &list {
                ui.horizontal(|ui| {
                    ui.set_min_height(40.0);
                    ui.label(
                        egui::RichText::new(&v.info.name)
                            .size(13.5)
                            .family(bold_family()),
                    )
                    .on_hover_text(&v.info.file);
                    let color = if v.pick == Pick::Disable {
                        t::warn()
                    } else {
                        t::sub()
                    };
                    ui.label(egui::RichText::new(v.reason.text()).size(13.0).color(color));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if tiny_button(ui, "停用").clicked() {
                            off.push(v.info.file.clone());
                        }
                    });
                });
            }
        });
        for file in off {
            if let Some(entry) = self.mods.list.iter().find(|e| e.file == file).cloned() {
                self.set_mod_enabled(&entry, false);
            }
        }
        if again {
            self.check_sides();
        }
    }

    fn compare_tab(&mut self, ui: &mut egui::Ui) {
        let busy = self.task.is_some();
        let Some((dir, diff)) = self.mods.diff.clone() else {
            empty(
                ui,
                "看客户端和服务端差在哪",
                "选客户端的版本文件夹，只读不改",
            );
            ui.add_space(14.0);
            ui.vertical_centered(|ui| {
                if motion::primary_sized(ui, "选客户端", !busy, 120.0, 36.0, 14.0) {
                    self.compare_client();
                }
            });
            return;
        };
        let mut again = false;
        let mut take: Vec<PathBuf> = Vec::new();
        let mut off = None;
        ui.horizontal(|ui| {
            dim(ui, &dir.display().to_string());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                again = tiny_button(ui, "换一个").clicked();
            });
        });
        ui.add_space(8.0);
        if diff.is_empty() {
            empty(ui, "两边一样", "客户端专用的 Mod 不算");
        }
        scroll(ui, "mods_compare", |ui| {
            let group = |ui: &mut egui::Ui, title: &str, n: usize| {
                if n > 0 {
                    ui.add_space(6.0);
                    section(ui, &format!("{title} {n}"));
                }
            };
            group(ui, "版本不一样", diff.different.len());
            for (ours, theirs) in &diff.different {
                line(
                    ui,
                    &theirs.name,
                    &format!("{} → {}", ours.file, theirs.file),
                    |ui| {
                        if tiny_button(ui, "用客户端的").clicked() {
                            take.push(theirs.path.clone());
                            off = Some(ours.clone());
                        }
                    },
                );
            }
            group(ui, "只有客户端有", diff.only_client.len());
            for info in &diff.only_client {
                line(ui, &info.name, &info.file, |ui| {
                    if tiny_button(ui, "装到服务端").clicked() {
                        take.push(info.path.clone());
                    }
                });
            }
            group(ui, "只有服务端有", diff.only_server.len());
            for info in &diff.only_server {
                line(ui, &info.name, &info.file, |_| {});
            }
        });
        if !take.is_empty() {
            // 换版本：旧的先停用，不会两份一起加载。
            if let Some(old) = off
                && !take.iter().any(|p| {
                    p.file_name()
                        .is_some_and(|n| n.to_string_lossy() == old.file)
                })
                && let Some(entry) = self.mods.list.iter().find(|e| e.file == old.file).cloned()
            {
                self.set_mod_enabled(&entry, false);
            }
            self.update_from_client(take);
        }
        if again {
            self.compare_client();
        }
    }
}

fn line(ui: &mut egui::Ui, name: &str, detail: &str, add: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        ui.label(egui::RichText::new(name).size(13.5).family(bold_family()));
        let width = (ui.available_width() - 110.0).max(60.0);
        ui.allocate_ui(egui::vec2(width, 20.0), |ui| dim(ui, detail));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), add);
    });
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (paths::canonical(a), paths::canonical(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_clears_scanning_installing_and_per_server_flags() {
        let ctx = egui::Context::default();
        let mut state = ModsState::new(&ctx);
        state.scanning = true;
        state.scanned = true;
        state.loading = true;
        state.searched = true;
        state.installing = Some("Modrinth:sodium".into());
        state.offline = true;
        state.verdicts = Some(Vec::new());
        state.tab = Tab::Browse;

        state.reset();

        assert!(!state.scanning);
        assert!(!state.scanned);
        assert!(!state.loading);
        assert!(!state.searched);
        assert_eq!(state.installing, None);
        assert!(!state.offline);
        assert!(state.verdicts.is_none());
        assert!(state.diff.is_none());
        assert_eq!(state.tab, Tab::Installed);
    }
}
