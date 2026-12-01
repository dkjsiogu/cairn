//! 看懂服务端的控制台：级别、谁进谁出、开好了没有、卡没卡。

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// 开好了，用了多少秒。
    Ready(f32),
    Joined(String),
    Left(String),
    /// 世界写完盘了。
    Saved,
    /// 落后多少毫秒。
    Lag(u64),
    /// 全服平均 TPS。
    Tps(f32),
    Stopping,
}

pub fn level(line: &str) -> Level {
    let head: String = line.chars().take(90).collect();
    if head.contains("/ERROR]") || head.contains("/FATAL]") || head.contains(" ERROR]") {
        Level::Error
    } else if head.contains("/WARN]") || head.contains(" WARN ") || head.contains(" WARN]") {
        Level::Warn
    } else if line.starts_with("\tat ") || line.starts_with("Caused by:") {
        Level::Error
    } else {
        Level::Info
    }
}

/// 去掉前面的时间、线程和来源，只留内容。
pub fn message(line: &str) -> Option<&str> {
    if !line.starts_with('[') {
        return None;
    }
    let at = line.find("]: ")?;
    Some(&line[at + 3..])
}

/// 只认服务器自己的话：聊天以 `<名字>` 开头，`/say`、`/me` 以 `[`、`*` 开头，都不会被当成事件。
pub fn event(line: &str) -> Option<Event> {
    let text = message(line)?.trim_end();
    if let Some(rest) = text.strip_prefix("Done (") {
        let secs = rest.split_once("s)")?.0.replace(',', ".");
        return secs.parse().ok().map(Event::Ready);
    }
    if let Some(name) = text.strip_suffix(" joined the game") {
        return player(name).map(Event::Joined);
    }
    if let Some(name) = text.strip_suffix(" left the game") {
        return player(name).map(Event::Left);
    }
    if text == "Saved the game" || text == "Saved the world" {
        return Some(Event::Saved);
    }
    if text.starts_with("Can't keep up!") {
        let ms = text.split("Running ").nth(1)?.split("ms").next()?;
        return ms.trim().parse().ok().map(Event::Lag);
    }
    if text.starts_with("Overall") && text.contains("Mean TPS") {
        let tps = text.rsplit(':').next()?.trim().trim_end_matches('.');
        return tps.replace(',', ".").parse().ok().map(Event::Tps);
    }
    if text == "Stopping server" || text == "Stopping the server" {
        return Some(Event::Stopping);
    }
    None
}

fn player(name: &str) -> Option<String> {
    super::players::valid_name(name).then(|| name.to_string())
}

/// 崩溃报告里的要点：说明和被点名的 Mod。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Crash {
    pub description: String,
    pub error: String,
    pub suspects: Vec<String>,
}

pub fn crash_report(text: &str) -> Crash {
    let mut crash = Crash::default();
    let mut lines = text.lines().peekable();
    while let Some(line) = lines.next() {
        if let Some(d) = line.strip_prefix("Description: ") {
            crash.description = d.trim().into();
            while lines.next_if(|l| l.trim().is_empty()).is_some() {}
            if let Some(error) = lines.peek() {
                crash.error = error.trim().into();
            }
        } else if line.trim_start().starts_with("Suspected Mod") && !line.contains("NONE") {
            if let Some(next) = lines.next()
                && let Some(name) = next.split(", Version").next()
            {
                crash.suspects.push(name.trim().to_string());
            }
        } else if crash.suspects.len() >= 5 {
            break;
        }
    }
    crash.suspects.dedup();
    crash
}

/// 启动失败时，因为加载客户端的类而出错的 Mod（文件名里的或 mod id）。
pub fn client_class_culprits(log: &str) -> Vec<String> {
    let lines: Vec<&str> = log.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut push = |id: &str| {
        let id = id.trim().trim_end_matches(['.', ',', ':', ')']).to_string();
        let skip = ["minecraft", "forge", "neoforge", "fabricloader", "java"];
        if !id.is_empty() && !skip.contains(&id.as_str()) && !out.contains(&id) {
            out.push(id);
        }
    };
    // 崩溃报告里按 Mod 分段：`-- MOD id --`。
    let mut section: Option<&str> = None;
    for (i, line) in lines.iter().enumerate() {
        if let Some(rest) = line.strip_prefix("-- ") {
            section = rest
                .strip_prefix("MOD ")
                .and_then(|r| r.strip_suffix(" --"));
        }
        let hit = line.contains("for invalid dist DEDICATED_SERVER")
            || (line.contains("NoClassDefFoundError") && line.contains("net/minecraft/client"))
            || (line.contains("ClassNotFoundException") && line.contains("net.minecraft.client"));
        // 单独一行 DISTXFORM 只是某个可选 Mixin 没套上，不算失败；要在出错的堆栈附近才算。
        if !hit {
            continue;
        }
        if let Some(id) = section {
            push(id);
            continue;
        }
        let near = &lines[i.saturating_sub(12)..(i + 30).min(lines.len())];
        let fatal = near.iter().any(|l| {
            l.contains("Failed to create mod instance")
                || l.contains("has failed to load correctly")
                || l.contains("Could not execute entrypoint")
                || l.contains("encountered an error during the")
                || l.contains("Error during pre-loading phase")
        });
        if !fatal {
            continue;
        }
        for l in near {
            if let Some(rest) = l.split("ModID: ").nth(1) {
                push(rest.split([',', ' ']).next().unwrap_or_default());
            }
            if let Some(rest) = l.split("provided by '").nth(1) {
                push(rest.split('\'').next().unwrap_or_default());
            }
            if l.contains("has failed to load correctly")
                && let Some(id) = l.rsplit_once('(').and_then(|(_, r)| r.split_once(')'))
            {
                push(id.0);
            }
        }
    }
    out
}

/// 崩溃报告里哪些 Mod 没加载起来：（ID，原因）。
pub fn mod_failures(report: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut section: Option<&str> = None;
    for line in report.lines() {
        if let Some(rest) = line.strip_prefix("-- ") {
            section = rest
                .strip_prefix("MOD ")
                .and_then(|r| r.strip_suffix(" --"));
        } else if let (Some(id), Some(text)) =
            (section, line.trim().strip_prefix("Failure message: "))
        {
            out.push((id.to_string(), text.trim().to_string()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: &str = "[21:04:11] [Server thread/INFO] [minecraft/MinecraftServer]: ";

    #[test]
    fn reads_server_events() {
        let e = |t: &str| event(&format!("{P}{t}"));
        assert_eq!(
            e("Done (41.396s)! For help, type \"help\""),
            Some(Event::Ready(41.396))
        );
        assert_eq!(
            e("Alex joined the game"),
            Some(Event::Joined("Alex".into()))
        );
        assert_eq!(e("Alex left the game"), Some(Event::Left("Alex".into())));
        assert_eq!(e("Saved the game"), Some(Event::Saved));
        assert_eq!(
            e("Can't keep up! Is the server overloaded? Running 2140ms or 42 ticks behind"),
            Some(Event::Lag(2140))
        );
        assert_eq!(
            e("Overall: Mean tick time: 5.123 ms. Mean TPS: 20.000"),
            Some(Event::Tps(20.0))
        );
        assert_eq!(e("Stopping server"), Some(Event::Stopping));
        assert_eq!(event("[12:00:00 INFO]: Saved the game"), Some(Event::Saved));
        assert_eq!(
            event("[12:00:00] [Server thread/INFO]: Saved the game"),
            Some(Event::Saved)
        );
    }

    #[test]
    fn chat_cannot_fake_events() {
        for text in [
            "<Bob> Alex joined the game",
            "<Bob> Saved the game",
            "[Not Secure] <Bob> Done (1.0s)! x",
            "[Server] Saved the game",
            "* Bob Alex left the game",
            "Bob has Alex joined the game",
        ] {
            assert_eq!(event(&format!("{P}{text}")), None, "{text}");
        }
    }

    #[test]
    fn levels_and_crash_report() {
        assert_eq!(level("[1] [main/WARN] [x/]: a"), Level::Warn);
        assert_eq!(level("[1] [main/ERROR] [x/]: a"), Level::Error);
        assert_eq!(level("[1] [main/INFO] [x/]: a"), Level::Info);
        let c = crash_report(
            "---- Minecraft Crash Report ----\nDescription: Watching Server\n\njava.lang.Error: hang\n\tat a\n\n-- Head --\nSuspected Mod: \n\tCurios API (curios), Version: 5.14.1\n",
        );
        assert_eq!(c.description, "Watching Server");
        assert_eq!(c.error, "java.lang.Error: hang");
        assert_eq!(c.suspects, ["Curios API (curios)"]);
    }

    #[test]
    fn only_fatal_client_classes_count() {
        let harmless = "[main/ERROR] [DISTXFORM]: Attempted to load class net/minecraft/client/A for invalid dist DEDICATED_SERVER\n[main/WARN] [mixin/]: Error loading class\n";
        assert!(client_class_culprits(harmless).is_empty());
        let fatal = "[main/ERROR]: Failed to create mod instance. ModID: badmod, class a.B\njava.lang.RuntimeException: Attempted to load class net/minecraft/client/X for invalid dist DEDICATED_SERVER\n";
        assert_eq!(client_class_culprits(fatal), ["badmod"]);
        let fabric = "Could not execute entrypoint stage 'main' due to errors, provided by 'clientmod' at 'a.B'!\nCaused by: java.lang.NoClassDefFoundError: net/minecraft/client/X\n";
        assert_eq!(client_class_culprits(fabric), ["clientmod"]);
    }

    #[test]
    fn reads_mod_sections_in_crash_reports() {
        let report = "-- Head --\nThread: main\n-- MOD ruokmod --\nDetails:\n\tFailure message: RuOK Mod has class loading errors\n\t\tjava.lang.RuntimeException: Attempted to load class a/B for invalid dist DEDICATED_SERVER\n-- MOD other --\nDetails:\n\tFailure message: needs x\n";
        assert_eq!(client_class_culprits(report), ["ruokmod"]);
        let failures = mod_failures(report);
        assert_eq!(failures.len(), 2);
        assert_eq!(failures[1], ("other".into(), "needs x".into()));
    }
}
