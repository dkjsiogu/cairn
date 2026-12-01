//! `server.properties`：保留顺序和注释，只改动过的行。

use crate::error::Result;
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct Properties {
    lines: Vec<Line>,
}

#[derive(Debug, Clone)]
enum Line {
    Raw(String),
    Pair { key: String, value: String },
}

impl Properties {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .map(|b| Self::parse(&String::from_utf8_lossy(&b)))
            .unwrap_or_default()
    }

    pub fn parse(text: &str) -> Self {
        let lines = text
            .lines()
            .map(|line| {
                let trimmed = line.trim_start();
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                    return Line::Raw(line.to_string());
                }
                let (key, value) = split_pair(trimmed);
                Line::Pair {
                    key: unescape(key),
                    value: unescape(value),
                }
            })
            .collect();
        Self { lines }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        self.lines.iter().rev().find_map(|l| match l {
            Line::Pair { key: k, value } if k == key => Some(value.clone()),
            _ => None,
        })
    }

    pub fn set(&mut self, key: &str, new: &str) {
        let mut found = false;
        for line in &mut self.lines {
            if let Line::Pair { key: k, value } = line
                && k == key
            {
                *value = new.to_string();
                found = true;
            }
        }
        if !found {
            self.lines.push(Line::Pair {
                key: key.into(),
                value: new.into(),
            });
        }
    }

    pub fn pairs(&self) -> Vec<(String, String)> {
        self.lines
            .iter()
            .filter_map(|l| match l {
                Line::Pair { key, value } => Some((key.clone(), value.clone())),
                Line::Raw(_) => None,
            })
            .collect()
    }

    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            match line {
                Line::Raw(text) => out.push_str(text),
                Line::Pair { key, value } => {
                    out.push_str(&escape(key, true));
                    out.push('=');
                    out.push_str(&escape(value, false));
                }
            }
            out.push('\n');
        }
        out
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        crate::paths::write_atomic(path, self.to_text().as_bytes())
    }
}

fn split_pair(line: &str) -> (&str, &str) {
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '=' || c == ':' {
            return (line[..i].trim_end(), line[i + 1..].trim_start());
        }
    }
    (line, "")
}

fn unescape(text: &str) -> String {
    let mut out: Vec<u16> = Vec::new();
    let mut chars = text.chars();
    let mut buf = [0u16; 2];
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.extend_from_slice(c.encode_utf16(&mut buf));
            continue;
        }
        match chars.next() {
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                out.push(u16::from_str_radix(&hex, 16).unwrap_or(0xFFFD));
            }
            Some('n') => out.push(b'\n' as u16),
            Some('t') => out.push(b'\t' as u16),
            Some('r') => out.push(b'\r' as u16),
            Some('f') => out.push(0x0c),
            Some(c) => out.extend_from_slice(c.encode_utf16(&mut buf)),
            None => {}
        }
    }
    String::from_utf16_lossy(&out)
}

/// 和 Java 的 Properties 一样的写法；非 ASCII 写成 `\uXXXX`，各版本都读得对。
fn escape(text: &str, key: bool) -> String {
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ' ' if key || i == 0 => out.push_str("\\ "),
            '=' | ':' | '#' | '!' => {
                out.push('\\');
                out.push(c);
            }
            c if (' '..='~').contains(&c) => out.push(c),
            c => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    out.push_str(&format!("\\u{unit:04X}"));
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Field {
    Bool,
    Int(i64, i64),
    Text,
    Pick(&'static [(&'static str, &'static str)]),
}

#[derive(Debug, Clone, Copy)]
pub struct Known {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub default: &'static str,
    pub field: Field,
    pub group: &'static str,
}

const fn k(
    group: &'static str,
    key: &'static str,
    label: &'static str,
    help: &'static str,
    default: &'static str,
    field: Field,
) -> Known {
    Known {
        key,
        label,
        help,
        default,
        field,
        group,
    }
}

const DIFFICULTY: &[(&str, &str)] = &[
    ("peaceful", "和平"),
    ("easy", "简单"),
    ("normal", "普通"),
    ("hard", "困难"),
];
const GAMEMODE: &[(&str, &str)] = &[
    ("survival", "生存"),
    ("creative", "创造"),
    ("adventure", "冒险"),
    ("spectator", "旁观"),
];
const OP_LEVEL: &[(&str, &str)] = &[("1", "1"), ("2", "2"), ("3", "3"), ("4", "4")];

/// 认识的参数，按界面上的顺序。没列出来的在「其他」里当文本改。
pub const KNOWN: &[Known] = &[
    k(
        "玩法",
        "difficulty",
        "难度",
        "",
        "easy",
        Field::Pick(DIFFICULTY),
    ),
    k(
        "玩法",
        "gamemode",
        "默认模式",
        "新玩家的模式",
        "survival",
        Field::Pick(GAMEMODE),
    ),
    k(
        "玩法",
        "force-gamemode",
        "强制默认模式",
        "每次进服都改回默认模式",
        "false",
        Field::Bool,
    ),
    k(
        "玩法",
        "hardcore",
        "极限模式",
        "死亡后只能旁观",
        "false",
        Field::Bool,
    ),
    k("玩法", "pvp", "玩家对战", "", "true", Field::Bool),
    k(
        "玩法",
        "allow-flight",
        "允许飞行",
        "关掉会踢出飞行的生存玩家",
        "false",
        Field::Bool,
    ),
    k("玩法", "allow-nether", "开放下界", "", "true", Field::Bool),
    k(
        "玩法",
        "enable-command-block",
        "命令方块",
        "",
        "false",
        Field::Bool,
    ),
    k(
        "玩法",
        "spawn-monsters",
        "生成怪物",
        "",
        "true",
        Field::Bool,
    ),
    k("玩法", "spawn-animals", "生成动物", "", "true", Field::Bool),
    k("玩法", "spawn-npcs", "生成村民", "", "true", Field::Bool),
    k(
        "玩法",
        "spawn-protection",
        "出生点保护",
        "半径，0 关闭",
        "16",
        Field::Int(0, 1000),
    ),
    k(
        "进服",
        "max-players",
        "人数上限",
        "",
        "20",
        Field::Int(1, 10000),
    ),
    k(
        "进服",
        "motd",
        "介绍",
        "服务器列表里显示的文字",
        "A Minecraft Server",
        Field::Text,
    ),
    k(
        "进服",
        "online-mode",
        "正版验证",
        "关掉后名字可以冒用",
        "true",
        Field::Bool,
    ),
    k(
        "进服",
        "white-list",
        "白名单",
        "只让名单里的人进",
        "false",
        Field::Bool,
    ),
    k(
        "进服",
        "enforce-whitelist",
        "强制白名单",
        "不在名单里的立刻踢出",
        "false",
        Field::Bool,
    ),
    k(
        "进服",
        "enforce-secure-profile",
        "要求签名",
        "只让有正版聊天签名的人进",
        "true",
        Field::Bool,
    ),
    k(
        "进服",
        "op-permission-level",
        "OP 默认等级",
        "",
        "4",
        Field::Pick(OP_LEVEL),
    ),
    k(
        "进服",
        "function-permission-level",
        "函数等级",
        "",
        "2",
        Field::Pick(OP_LEVEL),
    ),
    k(
        "进服",
        "player-idle-timeout",
        "挂机踢出",
        "分钟，0 不踢",
        "0",
        Field::Int(0, 100000),
    ),
    k(
        "进服",
        "hide-online-players",
        "隐藏在线名单",
        "",
        "false",
        Field::Bool,
    ),
    k(
        "性能",
        "view-distance",
        "视距",
        "区块，越大越吃内存",
        "10",
        Field::Int(2, 32),
    ),
    k(
        "性能",
        "simulation-distance",
        "模拟距离",
        "区块，越大越吃 CPU",
        "10",
        Field::Int(2, 32),
    ),
    k(
        "性能",
        "entity-broadcast-range-percentage",
        "实体可见范围",
        "百分比",
        "100",
        Field::Int(10, 1000),
    ),
    k(
        "性能",
        "max-tick-time",
        "单次卡顿上限",
        "毫秒，超过会强制停服；-1 不停",
        "60000",
        Field::Int(-1, 10_000_000),
    ),
    k(
        "性能",
        "network-compression-threshold",
        "压缩阈值",
        "字节，-1 不压缩",
        "256",
        Field::Int(-1, 100000),
    ),
    k(
        "性能",
        "sync-chunk-writes",
        "同步写区块",
        "关掉更快，断电可能丢",
        "true",
        Field::Bool,
    ),
    k(
        "性能",
        "use-native-transport",
        "Linux 网络加速",
        "",
        "true",
        Field::Bool,
    ),
    k(
        "世界",
        "level-name",
        "世界文件夹",
        "改了会换一个世界",
        "world",
        Field::Text,
    ),
    k(
        "世界",
        "level-seed",
        "种子",
        "只对新世界有用",
        "",
        Field::Text,
    ),
    k(
        "世界",
        "level-type",
        "世界类型",
        "只对新世界有用",
        "minecraft:normal",
        Field::Text,
    ),
    k(
        "世界",
        "generate-structures",
        "生成结构",
        "只对新区块有用",
        "true",
        Field::Bool,
    ),
    k(
        "世界",
        "max-world-size",
        "世界半径上限",
        "方块",
        "29999984",
        Field::Int(1, 29_999_984),
    ),
    k(
        "网络",
        "server-port",
        "端口",
        "",
        "25565",
        Field::Int(1, 65535),
    ),
    k("网络", "server-ip", "绑定地址", "一般空着", "", Field::Text),
    k(
        "网络",
        "enable-status",
        "显示在列表",
        "",
        "true",
        Field::Bool,
    ),
    k(
        "网络",
        "rate-limit",
        "包速率上限",
        "每秒，0 不限",
        "0",
        Field::Int(0, 1_000_000),
    ),
    k(
        "网络",
        "prevent-proxy-connections",
        "拦截代理",
        "",
        "false",
        Field::Bool,
    ),
    k("网络", "enable-query", "查询接口", "", "false", Field::Bool),
    k(
        "网络",
        "query.port",
        "查询端口",
        "",
        "25565",
        Field::Int(1, 65535),
    ),
    k(
        "网络",
        "enable-rcon",
        "RCON",
        "能远程执行命令",
        "false",
        Field::Bool,
    ),
    k(
        "网络",
        "rcon.port",
        "RCON 端口",
        "",
        "25575",
        Field::Int(1, 65535),
    ),
    k("资源包", "resource-pack", "资源包地址", "", "", Field::Text),
    k(
        "资源包",
        "resource-pack-sha1",
        "资源包 SHA-1",
        "",
        "",
        Field::Text,
    ),
    k(
        "资源包",
        "require-resource-pack",
        "必须用资源包",
        "",
        "false",
        Field::Bool,
    ),
    k(
        "资源包",
        "resource-pack-prompt",
        "资源包提示",
        "",
        "",
        Field::Text,
    ),
];

/// 值对不对；不对时给一句话。
pub fn check(known: &Known, value: &str) -> std::result::Result<(), String> {
    match known.field {
        Field::Bool if value != "true" && value != "false" => Err("只能是 true 或 false".into()),
        Field::Int(min, max) => match value.parse::<i64>() {
            Ok(n) if (min..=max).contains(&n) => Ok(()),
            _ => Err(format!("要在 {min} 到 {max} 之间")),
        },
        Field::Text if known.key == "level-name" => {
            let ok =
                !value.is_empty() && !value.contains(['/', '\\']) && value != ".." && value != ".";
            if ok {
                Ok(())
            } else {
                Err("只能是文件夹名".into())
            }
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_order_comments_and_escapes() {
        let text = "#Minecraft\n#date\nlevel-type=minecraft\\:normal\nmotd=\\u4F60\\u597D a\nrcon.password=\n";
        let mut p = Properties::parse(text);
        assert_eq!(p.get("level-type").as_deref(), Some("minecraft:normal"));
        assert_eq!(p.get("motd").as_deref(), Some("你好 a"));
        assert_eq!(p.to_text(), text, "没改就一个字都不变");
        p.set("motd", "§a服务器 = #1");
        let again = Properties::parse(&p.to_text());
        assert_eq!(again.get("motd").as_deref(), Some("§a服务器 = #1"));
        p.set("pvp", "false");
        assert!(p.to_text().ends_with("pvp=false\n"));
    }

    #[test]
    fn values_are_checked() {
        let find = |key| KNOWN.iter().find(|k| k.key == key).unwrap();
        assert!(check(find("view-distance"), "16").is_ok());
        assert!(check(find("view-distance"), "99").is_err());
        assert!(check(find("level-name"), "../x").is_err());
        let mut keys: Vec<_> = KNOWN.iter().map(|k| k.key).collect();
        keys.sort();
        keys.dedup();
        assert_eq!(keys.len(), KNOWN.len());
    }
}
