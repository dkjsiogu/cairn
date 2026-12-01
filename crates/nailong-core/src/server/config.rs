//! Mod 配置：列文件、搜索、按行改值、保存前检查、留旧版本。
//!
//! 只替换要改的那个值，注释、顺序和排版都不动。

use super::{Data, Server};
use crate::error::{Error, Result, io};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    /// 相对服务端文件夹，用 `/`。
    pub path: String,
    pub size: u64,
}

const EXTENSIONS: [&str; 14] = [
    "toml",
    "json",
    "json5",
    "jsonc",
    "properties",
    "ini",
    "cfg",
    "conf",
    "yml",
    "yaml",
    "txt",
    "snbt",
    "js",
    "zs",
];
/// 太大的不当配置改。
const MAX: u64 = 1024 * 1024;

/// 能改的配置：`config`、`defaultconfigs`、`kubejs` 和世界里的 `serverconfig`。
pub fn list(server: &Server) -> Vec<File> {
    let world = server.level_name();
    let mut out = Vec::new();
    for top in [
        "config".to_string(),
        format!("{world}/serverconfig"),
        "defaultconfigs".into(),
        "kubejs".into(),
    ] {
        walk(&server.dir, Path::new(&top), &mut out, 0);
    }
    out
}

fn walk(base: &Path, relative: &Path, out: &mut Vec<File>, depth: u32) {
    if depth > 12 {
        return;
    }
    let mut entries: Vec<_> = std::fs::read_dir(base.join(relative))
        .into_iter()
        .flatten()
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let inner = relative.join(entry.file_name());
        if kind.is_dir() {
            walk(base, &inner, out, depth + 1);
        } else if kind.is_file()
            && let Ok(meta) = entry.metadata()
            && meta.len() <= MAX
            && inner
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
        {
            out.push(File {
                path: inner.to_string_lossy().replace('\\', "/"),
                size: meta.len(),
            });
        }
    }
}

/// 只许改服务端文件夹里面的。
fn resolve(server: &Server, path: &str) -> Result<PathBuf> {
    let relative = Path::new(path);
    if path.is_empty()
        || !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(Error::Plain(format!("路径无效：{path}")));
    }
    let full = server.dir.join(relative);
    let base = crate::paths::canonical(&server.dir).map_err(|e| io(&server.dir, e))?;
    let real = crate::paths::canonical(&full).map_err(|e| io(&full, e))?;
    if !real.starts_with(&base) {
        return Err(Error::Plain(format!("{path} 指到了服务端文件夹外面")));
    }
    Ok(full)
}

pub fn read(server: &Server, path: &str) -> Result<String> {
    let full = resolve(server, path)?;
    let bytes = std::fs::read(&full).map_err(|e| io(&full, e))?;
    String::from_utf8(bytes).map_err(|_| Error::Plain(format!("{path} 不是 UTF-8 文本")))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub path: String,
    pub line: usize,
    pub text: String,
}

/// 在全部配置里搜文件名和内容，不分大小写。
pub fn search(server: &Server, files: &[File], query: &str, limit: usize) -> Vec<Hit> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for file in files {
        if file.path.to_lowercase().contains(&needle) {
            out.push(Hit {
                path: file.path.clone(),
                line: 0,
                text: String::new(),
            });
        }
        let Ok(text) = read(server, &file.path) else {
            continue;
        };
        for (i, line) in text.lines().enumerate() {
            if line.to_lowercase().contains(&needle) {
                out.push(Hit {
                    path: file.path.clone(),
                    line: i + 1,
                    text: line.trim().chars().take(160).collect(),
                });
                if out.len() >= limit {
                    return out;
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Bool,
    Int,
    Float,
    Text,
    /// 注释里列了可选值。
    Pick(Vec<String>),
}

/// 一个能直接改的值。
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    /// 第几行（从 0 数）。
    pub line: usize,
    pub section: String,
    pub key: String,
    pub value: String,
    pub help: String,
    pub kind: Kind,
    pub range: Option<(f64, f64)>,
    pub default: Option<String>,
}

/// 能按行改的格式。
pub fn has_fields(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".toml") || lower.ends_with(".properties") || lower.ends_with(".ini")
}

/// 读出能改的值。多行的、数组的不列，去文本里改。
pub fn fields(path: &str, text: &str) -> Vec<Field> {
    let toml = path.to_ascii_lowercase().ends_with(".toml");
    let mut out = Vec::new();
    let mut section = String::new();
    let mut comments: Vec<String> = Vec::new();
    let mut closing: Option<&str> = None;
    let mut depth = 0i32;
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if let Some(end) = closing {
            if line.contains(end) {
                closing = None;
            }
            continue;
        }
        if depth > 0 {
            depth += brackets(line);
            continue;
        }
        if line.is_empty() {
            comments.clear();
            continue;
        }
        if let Some(c) = line
            .strip_prefix('#')
            .or_else(|| (!toml).then(|| line.strip_prefix(';')).flatten())
        {
            comments.push(c.trim().to_string());
            continue;
        }
        if line.starts_with('[') {
            section = line.trim_matches(|c| "[]".contains(c)).trim().to_string();
            comments.clear();
            continue;
        }
        let Some((key, rest)) = line.split_once('=') else {
            comments.clear();
            continue;
        };
        let rest = rest.trim();
        let notes = std::mem::take(&mut comments);
        if toml {
            if let Some(quote) = ["'''", "\"\"\""].into_iter().find(|q| rest.starts_with(q)) {
                if !rest[3..].contains(quote) {
                    closing = Some(quote);
                }
                continue;
            }
            if rest.starts_with('[') || rest.starts_with('{') {
                depth = brackets(rest).max(0);
                continue;
            }
        }
        let Some((value, quoted)) = take_value(rest, toml) else {
            continue;
        };
        out.push(describe(index, &section, key.trim(), value, quoted, notes));
    }
    out
}

fn brackets(text: &str) -> i32 {
    let (mut depth, mut quote) = (0, None);
    for c in text.chars() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None => match c {
                '"' | '\'' => quote = Some(c),
                '[' | '{' => depth += 1,
                ']' | '}' => depth -= 1,
                '#' => break,
                _ => {}
            },
        }
    }
    depth
}

/// 等号后面的值（去掉引号和行尾注释），以及带没带引号。
fn take_value(rest: &str, toml: bool) -> Option<(String, bool)> {
    if !toml {
        return Some((rest.to_string(), false));
    }
    if let Some(body) = rest.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = body.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Some((out, true)),
                '\\' => match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    '"' => out.push('"'),
                    '\\' => out.push('\\'),
                    // 别的转义（\u 之类）不在表单里改，免得改坏。
                    _ => return None,
                },
                c => out.push(c),
            }
        }
        return None;
    }
    if let Some(body) = rest.strip_prefix('\'') {
        return body.split_once('\'').map(|(v, _)| (v.to_string(), true));
    }
    let value = rest.split('#').next().unwrap_or_default().trim();
    (!value.is_empty()).then(|| (value.to_string(), false))
}

fn describe(
    line: usize,
    section: &str,
    key: &str,
    value: String,
    quoted: bool,
    notes: Vec<String>,
) -> Field {
    let mut range = None;
    let mut default = None;
    let mut allowed = None;
    let mut help = Vec::new();
    for note in notes {
        let lower = note.to_ascii_lowercase();
        if let Some(r) = lower.strip_prefix("range:") {
            range = parse_range(r.trim());
        } else if lower.starts_with("default:") {
            default = Some(note[8..].trim().trim_matches('"').to_string());
        } else if lower.starts_with("allowed values:") {
            allowed = Some(
                note[15..]
                    .split(',')
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .collect::<Vec<_>>(),
            );
        } else if !note.is_empty() {
            help.push(note);
        }
    }
    let kind = match allowed {
        Some(values) if values.len() > 1 => Kind::Pick(values),
        _ if quoted => Kind::Text,
        _ if value == "true" || value == "false" => Kind::Bool,
        _ if value.parse::<i64>().is_ok() => Kind::Int,
        _ if value.parse::<f64>().is_ok() => Kind::Float,
        _ => Kind::Text,
    };
    Field {
        line,
        section: section.into(),
        key: key.trim_matches('"').into(),
        value,
        help: help.join(" "),
        kind,
        range,
        default,
    }
}

fn parse_range(text: &str) -> Option<(f64, f64)> {
    if let Some(min) = text.strip_prefix('>') {
        return Some((min.trim().parse().ok()?, f64::INFINITY));
    }
    if let Some(max) = text.strip_prefix('<') {
        return Some((f64::NEG_INFINITY, max.trim().parse().ok()?));
    }
    let (a, b) = text.split_once('~')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

/// 值能不能用；不能用时给一句话。
pub fn check_field(field: &Field, value: &str) -> std::result::Result<(), String> {
    let number = match field.kind {
        Kind::Bool if value != "true" && value != "false" => {
            return Err("只能是 true 或 false".into());
        }
        Kind::Int => Some(value.parse::<i64>().map_err(|_| "要填整数".to_string())? as f64),
        Kind::Float => Some(
            value
                .parse::<f64>()
                .ok()
                .filter(|n| n.is_finite())
                .ok_or("要填数字".to_string())?,
        ),
        _ => None,
    };
    if let (Some(n), Some((min, max))) = (number, field.range)
        && !(min..=max).contains(&n)
    {
        return Err(match (min.is_finite(), max.is_finite()) {
            (true, true) => format!("要在 {min} 到 {max} 之间"),
            (true, false) => format!("不能小于 {min}"),
            _ => format!("不能大于 {max}"),
        });
    }
    if value.contains('\n') {
        return Err("不能换行".into());
    }
    Ok(())
}

/// 只换那一行的值，其余一个字都不动。那一行已经变了就不改。
pub fn set_field(path: &str, text: &str, field: &Field, value: &str) -> Result<String> {
    check_field(field, value).map_err(Error::Plain)?;
    let toml = path.to_ascii_lowercase().ends_with(".toml");
    let moved = || Error::Plain("文件在别处改过了，重新打开再改".into());
    let mut out = String::with_capacity(text.len() + value.len());
    let mut done = false;
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        if index != field.line {
            out.push_str(raw);
            continue;
        }
        let eq = raw.find('=').ok_or_else(moved)?;
        if raw[..eq].trim().trim_matches('"') != field.key {
            return Err(moved());
        }
        let body = raw.trim_end_matches(['\n', '\r']);
        let ending = &raw[body.len()..];
        let after = &body[eq + 1..];
        let lead = &after[..after.len() - after.trim_start().len()];
        let rest = after.trim_start();
        let (old, quoted) = take_value(rest, toml).ok_or_else(moved)?;
        if old != field.value {
            return Err(moved());
        }
        let used = if quoted {
            raw_quoted_len(rest)
        } else if toml {
            rest.split('#').next().unwrap_or_default().trim_end().len()
        } else {
            rest.len()
        };
        let new = if quoted {
            format!(
                "\"{}\"",
                value
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\t', "\\t")
            )
        } else {
            value.to_string()
        };
        out.push_str(&raw[..=eq]);
        out.push_str(lead);
        out.push_str(&new);
        out.push_str(&rest[used..]);
        out.push_str(ending);
        done = true;
    }
    if done { Ok(out) } else { Err(moved()) }
}

fn raw_quoted_len(rest: &str) -> usize {
    let quote = rest.chars().next().unwrap_or('"');
    let mut escaped = false;
    for (i, c) in rest.char_indices().skip(1) {
        if escaped {
            escaped = false;
        } else if c == '\\' && quote == '"' {
            escaped = true;
        } else if c == quote {
            return i + 1;
        }
    }
    rest.len()
}

/// 保存前检查：JSON 要能解析（原来就带注释的不查）。
pub fn check_text(path: &str, old: &str, new: &str) -> std::result::Result<(), String> {
    if !path.to_ascii_lowercase().ends_with(".json") || serde_json::from_str::<Value>(old).is_err()
    {
        return Ok(());
    }
    serde_json::from_str::<Value>(new)
        .map(|_| ())
        .map_err(|e| format!("第 {} 行第 {} 列写得不对", e.line(), e.column()))
}

fn history_dir(data: &Data, server: &Server, path: &str) -> PathBuf {
    data.state(&server.id).join("config-history").join(path)
}

/// 保存，先留一份旧的。`expected` 是打开时的内容：别人改过就不覆盖。
pub fn save(data: &Data, server: &Server, path: &str, expected: &str, new: &str) -> Result<()> {
    let full = resolve(server, path)?;
    let old = read(server, path)?;
    if old != expected {
        return Err(Error::Plain("文件在别处改过了，重新打开再改".into()));
    }
    if old == new {
        return Ok(());
    }
    check_text(path, &old, new).map_err(Error::Plain)?;
    let dir = history_dir(data, server, path);
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S%3f");
    crate::paths::write_atomic(&dir.join(format!("{stamp}.bak")), old.as_bytes())?;
    let mut versions = history(data, server, path);
    while versions.len() > 30 {
        if let Some(oldest) = versions.pop() {
            let _ = std::fs::remove_file(dir.join(oldest));
        }
    }
    crate::paths::write_atomic(&full, new.as_bytes())
}

/// 旧版本，新的在前。
pub fn history(data: &Data, server: &Server, path: &str) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(history_dir(data, server, path))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.ends_with(".bak"))
        .collect();
    out.sort_by(|a, b| b.cmp(a));
    out
}

pub fn old_version(data: &Data, server: &Server, path: &str, name: &str) -> Result<String> {
    if !history(data, server, path).iter().any(|n| n == name) {
        return Err(Error::Plain("没有这个旧版本".into()));
    }
    let file = history_dir(data, server, path).join(name);
    std::fs::read_to_string(&file).map_err(|e| io(&file, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{Settings, test_dir};

    const TOML: &str = "#General\n[general]\n\t#Belt length\n\t#Range: 5 ~ 500\n\t#Default: 20\n\tmaxBeltLength = 20 # tail\n\t#Allowed Values: A, B\n\tmode = \"A\"\n\tname = 'x'\n\tlist = [\n\t\t\"a = 1\",\n\t]\n\tflag = true\r\n\ttext = '''\nfake = 1\n'''\n";

    #[test]
    fn fields_read_comments_and_skip_multiline() {
        let f = fields("config/a.toml", TOML);
        let keys: Vec<&str> = f.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["maxBeltLength", "mode", "name", "flag"]);
        assert_eq!(f[0].range, Some((5.0, 500.0)));
        assert_eq!(f[0].default.as_deref(), Some("20"));
        assert_eq!(f[0].help, "Belt length");
        assert_eq!(f[0].section, "general");
        assert_eq!(f[1].kind, Kind::Pick(vec!["A".into(), "B".into()]));
        assert_eq!(f[3].kind, Kind::Bool);
    }

    #[test]
    fn only_the_value_changes() {
        let f = fields("a.toml", TOML);
        let new = set_field("a.toml", TOML, &f[0], "30").unwrap();
        assert_eq!(
            new,
            TOML.replace("maxBeltLength = 20", "maxBeltLength = 30")
        );
        let new = set_field("a.toml", &new, &f[1], "B \"q\"").unwrap();
        assert!(new.contains("mode = \"B \\\"q\\\"\"\n"));
        let new = set_field("a.toml", TOML, &f[3], "false").unwrap();
        assert!(new.contains("flag = false\r\n"), "换行符不变");
        assert!(set_field("a.toml", TOML, &f[0], "900").is_err(), "超范围");
        assert!(
            set_field("a.toml", &format!("x=1\n{TOML}"), &f[0], "30").is_err(),
            "行对不上不改"
        );
    }

    #[test]
    fn saving_keeps_history_and_refuses_stale_edits() {
        let base = test_dir("config");
        let dir = base.join("srv");
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::write(dir.join("config/a.json"), "{\"a\":1}").unwrap();
        std::fs::write(base.join("outside.json"), "{}").unwrap();
        let data = Data::new(base.join("data"));
        let server = Server {
            id: "s".into(),
            name: "s".into(),
            dir: dir.clone(),
            settings: Settings::default(),
            hidden: false,
        };
        assert_eq!(list(&server).len(), 1);
        assert!(
            save(&data, &server, "config/a.json", "{\"a\":1}", "{\"a\":").is_err(),
            "坏 JSON"
        );
        save(&data, &server, "config/a.json", "{\"a\":1}", "{\"a\":2}").unwrap();
        assert!(
            save(&data, &server, "config/a.json", "{\"a\":1}", "{\"a\":3}").is_err(),
            "过期"
        );
        let h = history(&data, &server, "config/a.json");
        assert_eq!(
            old_version(&data, &server, "config/a.json", &h[0]).unwrap(),
            "{\"a\":1}"
        );
        assert!(read(&server, "../outside.json").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(base.join("outside.json"), dir.join("config/link.json"))
                .unwrap();
            assert!(
                read(&server, "config/link.json").is_err(),
                "链接出去的也不许"
            );
        }
        assert_eq!(search(&server, &list(&server), "\"A\"", 10).len(), 1);
        std::fs::remove_dir_all(base).unwrap();
    }
}
