use anyhow::Context;
use clap::{Parser, Subcommand};
use nailong_core::install::modpack;
use nailong_core::launch::{self, LaunchOptions};
use nailong_core::manifest::{self, Context as ResolveContext};
use nailong_core::progress::{Progress, Sink, from_fn};
use nailong_core::versions::{self, Loader};
use nailong_core::{Root, bench, cancel, java, tuning};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

#[derive(Parser, Debug)]
#[command(
    name = "cairn-cli",
    version,
    about = "轻量的 Minecraft 启动器（neoForge 预览版）"
)]
struct Cli {
    /// 游戏数据目录（默认 ~/.local/share/cairn/.minecraft；Windows 默认在程序旁边的 .minecraft）
    #[arg(long, global = true)]
    root: Option<PathBuf>,

    /// 下载源：official（官方优先，连不上自动换镜像）| bmcl（镜像优先）
    #[arg(long, global = true, default_value = "official")]
    mirror: String,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand, Debug)]
enum Commands {
    /// 列出已安装的版本
    List,
    /// 列出检测到的 Java
    Java,
    /// 下载官方的 Java 运行时到数据目录（例如 21、17、8）
    JavaInstall { major: u32 },
    /// 查一下有没有新版本的 Cairn
    Update,
    /// 查看某个版本的解析结果
    Info { profile: String },
    /// 安装一个版本（一个版本一个文件夹：versions/<名字>/）
    Install {
        /// 版本名；不填时用默认名，例如「1.21.1 NeoForge」。名字已存在就是补全或换加载器版本
        #[arg(long)]
        name: Option<String>,
        #[command(subcommand)]
        target: InstallTarget,
    },
    /// 删除一个版本：整个文件夹移到回收站，包括存档
    Remove {
        name: String,
        /// 不进回收站，直接删掉（找不回来）
        #[arg(long)]
        permanent: bool,
    },
    /// 给版本改名
    Rename { from: String, to: String },
    /// 导出整合包（.mrpack）：网上能下到的 Mod 只记地址，别的打包进去
    Export {
        name: String,
        /// 存到哪（.mrpack）
        dest: PathBuf,
        /// 整合包的版本号
        #[arg(long, default_value = "1.0.0")]
        version: String,
        /// 只导出这些（例如 mods config saves/家）；不填就用默认勾选的
        #[arg(long = "include")]
        include: Vec<String>,
    },
    /// 升级整合包：新版本和现在的文件比一比，谁改了听谁的。不加 --yes 只列出要做什么
    Upgrade {
        /// 要升级的版本
        name: String,
        /// 新版本的整合包文件
        pack: PathBuf,
        /// 旧版本的整合包文件（0.50 以前装的没有记录时，给了就分得清哪些是你加的）
        #[arg(long)]
        old: Option<PathBuf>,
        /// 另装一份（新版本名），原来的不动
        #[arg(long)]
        beside: Option<String>,
        /// 不给世界做快照
        #[arg(long)]
        no_snapshot: bool,
        /// 自动处理的也列出来
        #[arg(long)]
        list: bool,
        #[arg(long)]
        yes: bool,
    },
    /// 清理没有版本在用的运行库、资源和缓存；不加 --yes 只列出能释放多少
    Clean {
        #[arg(long)]
        yes: bool,
        /// 列出每个要删的文件
        #[arg(long)]
        list: bool,
    },
    /// 测一下这台电脑：用模拟游戏负载在每个 Java 21+ 上比较 G1 和 ZGC，所有版本共用结论
    Bench,
    /// 启动
    Launch {
        profile: String,
        #[arg(long, default_value = "Player")]
        username: String,
        #[arg(long)]
        uuid: Option<String>,
        /// 最大堆（MB）；不填时按电脑配置和 Mod 数量自动算
        #[arg(long)]
        memory: Option<u32>,
        #[arg(long)]
        min_memory: Option<u32>,
        /// 回收器：auto、g1 或 zgc
        #[arg(long, default_value = "auto")]
        gc: String,
        /// 额外的 JVM 参数，可重复；和自动参数冲突时以它为准
        #[arg(long = "jvm-arg", allow_hyphen_values = true)]
        jvm_args: Vec<String>,
        #[arg(long, default_value_t = 1280)]
        width: u32,
        #[arg(long, default_value_t = 720)]
        height: u32,
        #[arg(long)]
        demo: bool,
        #[arg(long)]
        game_dir: Option<PathBuf>,
        /// 启动后直接进这个世界（存档文件夹名，1.20 起）
        #[arg(long, conflicts_with = "server")]
        world: Option<String>,
        /// 启动后直接连这个服务器（地址，可以带端口）
        #[arg(long)]
        server: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        print_plan: bool,
    },
}

#[derive(Subcommand, Debug)]
enum InstallTarget {
    /// 原版
    Vanilla { mc: String },
    /// Fabric（原版 + Fabric profile）
    Fabric { mc: String, loader: String },
    /// NeoForge（先安装原版，再执行客户端 processors）
    Neoforge { mc: String, version: String },
    /// Forge（先安装原版，再执行客户端 processors）
    Forge { mc: String, version: String },
    /// 整合包（Modrinth / CurseForge / Prism / HMCL / ATLauncher / MCBBS）
    Modpack { path: PathBuf },
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    let root = Root::new(cli.root.clone().unwrap_or_else(Root::default_root));
    root.migrate_legacy_cache();
    println!(
        "Cairn {} · 数据目录: {}",
        env!("CARGO_PKG_VERSION"),
        root.dir().display()
    );

    match cli.command {
        Commands::List => {
            let names = versions::names(&root);
            if names.is_empty() {
                println!("（还没有安装任何版本）");
            }
            for name in names {
                let what = match versions::meta(&root, &name) {
                    Some(meta) => {
                        let loader = match &meta.loader_version {
                            Some(v) => format!(" · {} {v}", meta.loader.label()),
                            None => String::new(),
                        };
                        let pack = meta
                            .pack
                            .map(|p| format!(" · 整合包 {}", p.name))
                            .unwrap_or_default();
                        format!("{}{loader}{pack}", meta.mc)
                    }
                    None => "别的启动器装的".to_string(),
                };
                println!("  ● {name}  （{what}）");
            }
        }
        Commands::Remove { name, permanent } => {
            if permanent {
                versions::remove_permanently(&root, &name)?;
                println!("✓ 已删除「{name}」");
            } else {
                versions::remove(&root, &name)?;
                println!("✓ 已把「{name}」移到回收站");
            }
        }
        Commands::Rename { from, to } => {
            let to = versions::rename(&root, &from, &to)?;
            println!("✓ 「{from}」改名为「{to}」");
        }
        Commands::Export {
            name,
            dest,
            version,
            include,
        } => {
            let game_dir = versions::game_dir(&root, &name);
            let include = if include.is_empty() {
                nailong_core::export::items(&game_dir, &name)
                    .into_iter()
                    .filter(|item| item.default_on)
                    .map(|item| item.path)
                    .collect()
            } else {
                include
            };
            println!("→ 导出：{}", include.join("、"));
            let options = nailong_core::export::Options {
                name: name.clone(),
                version,
                summary: String::new(),
                include,
            };
            let start = std::time::Instant::now();
            let report =
                nailong_core::export::export(&root, &name, &options, &dest, &cli_progress())?;
            println!(
                "✓ {}：{} 个文件在线下载，{} 个打包进去，{:.1} MB，用时 {:.1} 秒",
                report.path.display(),
                report.online,
                report.packed,
                report.bytes as f64 / 1024.0 / 1024.0,
                start.elapsed().as_secs_f64()
            );
            if !report.not_found.is_empty() {
                println!("  网上找不到、打包进去的：");
                for path in &report.not_found {
                    println!("    {path}");
                }
            }
            for warning in &report.warnings {
                println!("  ! {warning}");
            }
        }
        Commands::Upgrade {
            name,
            pack,
            old,
            beside,
            no_snapshot,
            list,
            yes,
        } => {
            use nailong_core::upgrade::{self, Case, Change, Compat};
            let start = std::time::Instant::now();
            let plan = upgrade::prepare(
                &root,
                &name,
                &pack,
                old.as_deref(),
                &cli.mirror,
                &cli_progress(),
            )?;
            let from =
                plan.old
                    .as_ref()
                    .map(|l| l.title())
                    .unwrap_or_else(|| match &plan.old_version {
                        Some(v) => format!("{v}（没有记录）"),
                        None => "（没有记录）".into(),
                    });
            println!(
                "\n{} → {}　MC {} → {}　{} {} → {} {}",
                from,
                plan.new_lock.title(),
                plan.old_mc,
                plan.staged.mc,
                plan.old_loader.label(),
                plan.old_loader_version.clone().unwrap_or_default(),
                plan.staged.loader.label(),
                plan.staged.loader_version.clone().unwrap_or_default(),
            );
            let s = plan.summary();
            println!(
                "更新 {} · 新加 {} · 去掉 {} · 配置更新 {} · 留你的 {} · 要你选 {}（准备用时 {:.1} 秒）",
                s.updated,
                s.added,
                s.removed,
                s.configs,
                s.kept,
                s.asks,
                start.elapsed().as_secs_f64()
            );
            if list {
                for c in plan.content.iter().filter(|c| !c.case.ask()) {
                    let what = if c.case == Case::Added {
                        "新加"
                    } else {
                        "更新"
                    };
                    let path = |s: &Option<upgrade::Side>| {
                        s.as_ref().map(|s| s.path.clone()).unwrap_or_default()
                    };
                    println!(
                        "  · {what} {}：{} → {}",
                        c.name,
                        path(&c.mine),
                        path(&c.new)
                    );
                }
                for f in plan.files.iter().filter(|f| !f.ask()) {
                    let what = match &f.change {
                        Change::Take => "用新包的".to_string(),
                        Change::Delete => "删掉".to_string(),
                        Change::Keep => "留你的".to_string(),
                        Change::Merged { kept, .. } => format!("合并，留你 {kept} 个键"),
                        _ => String::new(),
                    };
                    println!("  · {}：{what}", f.path);
                }
            }
            for c in plan.content.iter().filter(|c| c.case.ask()) {
                let what = match c.case {
                    Case::YouChanged => "你换过版本",
                    Case::YouRemoved => "你删过，新包还有",
                    Case::PackRemoved => "整合包去掉了",
                    Case::YouAdded => "你自己加的",
                    Case::BothAdded => "你加的，新包也带了",
                    Case::Unknown => "新包里没有",
                    Case::Update | Case::Added => "",
                };
                let pick = if c.keep_mine {
                    "照你的"
                } else {
                    "照新包"
                };
                let compat = match &c.compat {
                    Compat::Same => String::new(),
                    Compat::Fits => " · 能用".into(),
                    Compat::Update(r) => format!(" · 换成 {}", r.version),
                    Compat::Missing => " · 没有适配的，停用".into(),
                    Compat::Unknown => " · 查不到，停用".into(),
                };
                let blocks = if c.blocks { " · 加了方块" } else { "" };
                println!("  [{pick}] {}：{what}{compat}{blocks}", c.name);
            }
            for f in plan.files.iter().filter(|f| f.ask()) {
                let pick = if f.keep_mine {
                    "留你的"
                } else {
                    "用新包"
                };
                match &f.change {
                    Change::Conflict(m) => {
                        println!(
                            "  [{pick}] {}：{} 个键两边都改了",
                            f.path,
                            m.conflicts.len()
                        );
                        for c in m.conflicts.iter().take(5) {
                            println!("      {} = 你 {} / 新包 {}", c.key, c.mine, c.pack);
                        }
                    }
                    _ => println!("  [{pick}] {}：整份两边都改了", f.path),
                }
            }
            if !plan.new_worlds.is_empty() {
                println!("  新包带的世界：{}", plan.new_worlds.join("、"));
            }
            if !yes {
                println!("\n加 --yes 按上面的默认选择升级");
                plan.discard();
                return Ok(());
            }
            let report = match beside {
                Some(new_name) => {
                    upgrade::apply_beside(&root, plan, &new_name, &cli.mirror, &cli_progress())?
                }
                None => upgrade::apply(
                    &root,
                    plan,
                    upgrade::Options {
                        snapshot_worlds: !no_snapshot,
                    },
                    &cli.mirror,
                    &cli_progress(),
                )?,
            };
            println!(
                "✓ 「{}」：更新 {}、新加 {}、去掉 {}、留你的 {}、停用 {}、换成新版本 {}，世界 {} 个，共用时 {:.1} 秒",
                report.id,
                report.updated,
                report.added,
                report.removed,
                report.kept,
                report.disabled,
                report.replaced,
                report.worlds,
                start.elapsed().as_secs_f64()
            );
        }
        Commands::Clean { yes, list } => {
            let plan = versions::plan_cleanup(&root)?;
            if list {
                for file in &plan.files {
                    println!(
                        "  {}",
                        file.strip_prefix(root.dir()).unwrap_or(file).display()
                    );
                }
            }
            let mb = plan.bytes as f64 / 1024.0 / 1024.0;
            if plan.files.is_empty() {
                println!("没有可以清理的文件");
            } else if yes {
                let removed = versions::run_cleanup(&root, &plan)?;
                println!("✓ 删了 {removed} 个文件，释放 {mb:.0} MB");
            } else {
                println!(
                    "能清理 {} 个文件，释放 {mb:.0} MB。加 --yes 执行",
                    plan.files.len()
                );
            }
        }
        Commands::Bench => {
            let last = Arc::new(Mutex::new(String::new()));
            let sink = from_fn(move |p: Progress| {
                let line = format!("  {} {:>3}%", p.stage, (p.fraction() * 100.0) as u32);
                let mut last = last.lock().unwrap();
                if *last != line {
                    println!("{line}");
                    *last = line;
                }
            });
            bench::run(&root, &sink)?;
            let store = bench::load(&root).context("读不回刚保存的测试结果")?;
            for java in &store.javas {
                println!("\n{}", java.label());
                println!(
                    "  {:<12} {:<4} {:>7} {:>7} {:>8} {:>9} {:>9} {:>6}",
                    "档位", "回收", "堆", "平均帧", "1%低帧", "顿/分钟", "tick P95", "CPU核"
                );
                for tier in &java.tiers {
                    for run in [&tier.g1, &tier.zgc] {
                        println!(
                            "  {:<12} {:<4} {:>7} {:>7.0} {:>8.0} {:>9.1} {:>7.1}ms {:>6}",
                            tier.label,
                            run.collector.label(),
                            tuning::gb(run.heap_mb),
                            run.fps,
                            run.low_fps,
                            run.hitches_per_min,
                            run.tick_p95_ms,
                            run.cpu_cores
                                .map(|c| format!("{c:.1}"))
                                .unwrap_or_else(|| "-".into())
                        );
                    }
                    println!(
                        "  → {}档：一般版本 {}，官方默认 ZGC 的版本 {}",
                        tier.label,
                        tier.collector.label(),
                        tier.official.label()
                    );
                }
                for note in &java.notes {
                    println!("  {note}");
                }
            }
            for note in &store.skipped {
                println!("  跳过 {note}");
            }
            println!("\n✓ 结论已保存，所有版本的「自动」回收器按它选");
        }
        Commands::JavaInstall { major } => {
            let http = nailong_core::http::Http::new(&cli.mirror)?;
            let offer = nailong_core::runtime::find(&http, major, None)?;
            println!(
                "→ 下载 Java {}（{} {}）",
                offer.major, offer.component, offer.version
            );
            let last = Arc::new(Mutex::new(String::new()));
            let sink = from_fn(move |p: Progress| {
                let line = format!(
                    "  {} {:>3}%{}",
                    p.stage,
                    (p.fraction() * 100.0) as u32,
                    p.source.map(|s| format!(" · {s}")).unwrap_or_default()
                );
                let mut last = last.lock().unwrap();
                if *last != line {
                    println!("{line}");
                    *last = line;
                }
            });
            let java = nailong_core::runtime::install(&root, &http, &offer, &sink)?;
            println!("✓ 已装好：{}", java.display());
        }
        Commands::Update => {
            let http = nailong_core::http::Http::new("official")?;
            let release = nailong_core::update::latest(&http)?;
            let current = nailong_core::update::current();
            if nailong_core::update::is_newer(&release.version, current) {
                println!(
                    "有新版本 {}（现在是 {current}）：{}",
                    release.version, release.page
                );
            } else {
                println!("已经是最新版 {current}（GitHub 最新 {}）", release.version);
            }
        }
        Commands::Java => {
            let all = java::find_all(&root);
            if all.is_empty() {
                println!("没有检测到 Java");
            }
            for j in all {
                println!(
                    "  Java {:<3} {:<28} {}",
                    j.major,
                    j.version,
                    j.path.display()
                );
            }
        }
        Commands::Info { profile } => {
            let ctx = ResolveContext::current();
            let r = manifest::resolve(&root, &profile, &ctx)?;
            println!("版本: {}", r.id);
            println!("继承链: {}", r.chain.join(" -> "));
            println!("主类: {}", r.main_class);
            println!("Java: {:?}", r.java_major);
            println!("客户端: {}", r.client_jar.display());
            println!("库: {}", r.libraries.len());
            println!(
                "资源索引: {:?}",
                r.asset_index.as_ref().map(|a| a.id.clone())
            );
        }
        Commands::Install { name, target } => {
            cancel::reset();
            let sink = cli_progress();
            let (mc, loader, version) = match target {
                InstallTarget::Vanilla { mc } => (mc, Loader::Vanilla, None),
                InstallTarget::Fabric { mc, loader } => (mc, Loader::Fabric, Some(loader)),
                InstallTarget::Neoforge { mc, version } => (mc, Loader::NeoForge, Some(version)),
                InstallTarget::Forge { mc, version } => (mc, Loader::Forge, Some(version)),
                InstallTarget::Modpack { path } => {
                    let pack = modpack::import_pack(&root, &path, &cli.mirror, &sink)?;
                    println!("✓ 版本「{}」", pack.id);
                    return Ok(());
                }
            };
            let name = name.unwrap_or_else(|| {
                versions::unique_name(&root, &versions::default_name(&mc, loader))
            });
            let name = versions::install(
                &root,
                &name,
                &mc,
                loader,
                version.as_deref(),
                &cli.mirror,
                &sink,
            )?;
            println!("✓ 版本「{name}」：{}", root.version_dir(&name).display());
        }
        Commands::Launch {
            profile,
            username,
            uuid,
            memory,
            min_memory,
            gc,
            jvm_args,
            width,
            height,
            demo,
            game_dir,
            world,
            server,
            dry_run,
            print_plan,
        } => {
            let opts = LaunchOptions {
                username,
                uuid,
                memory_mb: memory,
                min_memory_mb: min_memory,
                gc: tuning::GcChoice::from_key(&gc),
                jvm_args,
                width,
                height,
                demo,
                game_dir: Some(game_dir.unwrap_or_else(|| versions::game_dir(&root, &profile))),
                dry_run,
                print_plan,
                quick_play: world
                    .map(launch::QuickPlay::World)
                    .or(server.map(launch::QuickPlay::Server)),
                ..Default::default()
            };
            let code = launch::launch(&root, &profile, &opts)?;
            if code != 0 {
                std::process::exit(code);
            }
        }
    }
    Ok(())
}

fn cli_progress() -> Sink {
    let last = Arc::new(Mutex::new((String::new(), u32::MAX)));
    from_fn(move |p: Progress| {
        let bucket = if p.indeterminate {
            0
        } else {
            (p.fraction() * 100.0) as u32 / 5
        };
        if let Ok(mut last) = last.lock()
            && (last.0 != p.stage || last.1 != bucket)
        {
            *last = (p.stage.clone(), bucket);
            if p.indeterminate {
                eprintln!("  {}", p.stage);
            } else {
                eprintln!("  {} {}%", p.stage, (p.fraction() * 100.0) as u32);
            }
        }
    })
}
