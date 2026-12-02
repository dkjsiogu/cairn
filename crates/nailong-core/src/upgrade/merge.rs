//! 配置文件按键合并：旧包、现在、新包三份，谁改了听谁的，两边都改了同一个键才问。
//!
//! 不按整个文件比：游戏第一次开会把配置重写一遍（补默认值、改顺序、加注释），
//! 按文件比几乎每个配置都像是被你改过。按键比，只有值真的不一样才算。
//!
//! 结果以新包的文件为底：要留你的值的键，把你那几行原样搬过去；新包里没有的键，
//! 插到同一节的末尾。注释和排版用新包的。

use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// 太大的不按键合并，整份比。
const MAX: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Format {
    Toml,
    Props,
    /// `options.txt` 这类：`键:值` 或 `键=值`。
    Options,
    Ini,
    /// Forge 1.12 的 `.cfg`：`分类 {`、`B:键=值`、`S:列表 <` … `>`。
    ForgeCfg,
    Json,
}

/// 两边都改了的一个键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    pub key: String,
    pub mine: String,
    pub pack: String,
    /// 旧包里有这个键、你的值和旧包不一样：确定是你改的。
    pub yours: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// 两边都改了的键用新包的值。
    pub pack: String,
    /// 两边都改了的键用你的值。没有冲突时和 `pack` 一样。
    pub mine: String,
    pub conflicts: Vec<Conflict>,
    /// 留了你几个键的值（不算冲突）。
    pub kept: usize,
}

impl Merged {
    /// 冲突默认留谁的：能确定是你改的、或者是游戏设置这类个人文件，留你的。
    pub fn default_mine(&self, path: &str) -> bool {
        personal(path) || self.conflicts.iter().any(|c| c.yours)
    }
}

/// 游戏设置、按键、服务器列表：两边都改了时默认留你的。
pub fn personal(path: &str) -> bool {
    matches!(
        path,
        "options.txt" | "optionsof.txt" | "optionsshaders.txt" | "servers.dat"
    )
}

/// 能不能按键合并。
pub fn supported(path: &str) -> bool {
    format_of(path, "").is_some()
}

fn format_of(path: &str, text: &str) -> Option<Format> {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    if matches!(name, "options.txt" | "optionsof.txt" | "optionsshaders.txt") {
        return Some(Format::Options);
    }
    let ext = name.rsplit_once('.').map(|(_, e)| e)?;
    Some(match ext {
        "toml" => Format::Toml,
        "properties" => Format::Props,
        "ini" => Format::Ini,
        "json" | "mcmeta" => Format::Json,
        "cfg" if text.lines().any(|l| l.trim_end().ends_with('{')) => Format::ForgeCfg,
        "cfg" => Format::Ini,
        _ => return None,
    })
}

/// 合并一个配置文件。格式不认识、读不懂时返回 None，由调用的人整份比。
pub fn merge(path: &str, base: Option<&str>, mine: &str, new: &str) -> Option<Merged> {
    if mine.len() > MAX || new.len() > MAX || base.is_some_and(|b| b.len() > MAX) {
        return None;
    }
    let format = format_of(path, if new.is_empty() { mine } else { new })?;
    if format == Format::Json {
        return merge_json(base, mine, new);
    }
    let b = base.map(|text| Doc::parse(format, text));
    let m = Doc::parse(format, mine);
    let n = Doc::parse(format, new);
    let bmap = b.as_ref().map(Doc::by_key).unwrap_or_default();
    let mmap = m.by_key();
    let nmap = n.by_key();

    let mut keys: Vec<&str> = n.entries.iter().map(|e| e.key.as_str()).collect();
    for e in &m.entries {
        if !nmap.contains_key(e.key.as_str()) {
            keys.push(e.key.as_str());
        }
    }
    keys.dedup();
    let mut seen = std::collections::HashSet::new();
    let mut take_mine = Vec::new();
    let mut conflicts = Vec::new();
    for key in keys {
        if !seen.insert(key) {
            continue;
        }
        let me = mmap.get(key).copied();
        let ne = nmap.get(key).copied();
        let bv = bmap.get(key).map(|e| e.norm.as_str());
        let documented = me.and_then(|e| e.default.as_deref());
        match decide(
            bv,
            me.map(|e| e.norm.as_str()),
            ne.map(|e| e.norm.as_str()),
            documented,
        ) {
            Pick::New => {}
            Pick::Mine => take_mine.push(key),
            Pick::Ask { yours } => conflicts.push(Conflict {
                key: key.to_string(),
                mine: me.map(|e| e.shown.clone()).unwrap_or_default(),
                pack: ne.map(|e| e.shown.clone()).unwrap_or_default(),
                yours,
            }),
        }
    }
    let pack_text = render(format, &n, &m, &take_mine);
    let mine_text = if conflicts.is_empty() {
        pack_text.clone()
    } else {
        let mut all = take_mine.clone();
        all.extend(conflicts.iter().map(|c| c.key.as_str()));
        render(format, &n, &m, &all)
    };
    Some(Merged {
        pack: pack_text,
        mine: mine_text,
        kept: take_mine.len(),
        conflicts,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum Pick {
    New,
    Mine,
    Ask { yours: bool },
}

/// 一个键：旧包、你、新包的值（规范化过的）。
fn decide(b: Option<&str>, m: Option<&str>, n: Option<&str>, documented: Option<&str>) -> Pick {
    if m == n || m.is_none() || m == b {
        return Pick::New;
    }
    // 新包没动这个键（两边都没有也算）：留你的。没有的键插进去，就算是游戏补的默认值也无害。
    if n == b || n.is_none() {
        return Pick::Mine;
    }
    // 旧包里没有这个键，你的值就是注释里写的默认值：是游戏补的，不是你改的。
    if b.is_none() && documented.is_some() && documented == m {
        return Pick::New;
    }
    Pick::Ask { yours: b.is_some() }
}

#[derive(Debug)]
struct Entry {
    /// `节.键`，没有节就是键。
    key: String,
    norm: String,
    /// 显示用的值（一行，太长截断）。
    shown: String,
    start: usize,
    end: usize,
    section: String,
    default: Option<String>,
}

#[derive(Debug, Default)]
struct Section {
    header: Option<usize>,
    /// 这一节最后一个键的下一行；还没有键时是标题的下一行。
    after: usize,
}

#[derive(Debug)]
struct Doc<'a> {
    lines: Vec<&'a str>,
    entries: Vec<Entry>,
    sections: BTreeMap<String, Section>,
}

impl<'a> Doc<'a> {
    fn parse(format: Format, text: &'a str) -> Self {
        let lines: Vec<&str> = text.split_inclusive('\n').collect();
        let mut entries = Vec::new();
        let mut sections: BTreeMap<String, Section> = BTreeMap::new();
        sections.insert(String::new(), Section::default());
        let mut section = String::new();
        let mut stack: Vec<String> = Vec::new();
        let mut tables: HashMap<String, usize> = HashMap::new();
        let mut comments: Vec<String> = Vec::new();
        let mut i = 0;
        while i < lines.len() {
            let t = lines[i].trim();
            if t.is_empty() {
                comments.clear();
                i += 1;
                continue;
            }
            if let Some(c) = comment(format, t) {
                comments.push(c.to_string());
                i += 1;
                continue;
            }
            let header = match format {
                Format::Toml if t.starts_with("[[") => {
                    let name = t
                        .trim_start_matches("[[")
                        .split("]]")
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_string();
                    let n = tables.entry(name.clone()).or_insert(0);
                    let full = format!("{name}[{n}]");
                    *n += 1;
                    Some(full)
                }
                Format::Toml | Format::Ini if t.starts_with('[') => Some(
                    t.trim_start_matches('[')
                        .split(']')
                        .next()
                        .unwrap_or_default()
                        .trim()
                        .to_string(),
                ),
                Format::ForgeCfg if t.ends_with('{') => {
                    stack.push(t.trim_end_matches('{').trim().trim_matches('"').to_string());
                    Some(stack.join("."))
                }
                Format::ForgeCfg if t == "}" => {
                    stack.pop();
                    section = stack.join(".");
                    comments.clear();
                    i += 1;
                    continue;
                }
                _ => None,
            };
            if let Some(name) = header {
                section = name;
                let s = sections.entry(section.clone()).or_default();
                s.header = Some(i);
                s.after = i + 1;
                comments.clear();
                i += 1;
                continue;
            }
            let Some(sep) = separator(format, t) else {
                comments.clear();
                i += 1;
                continue;
            };
            let key = t[..sep].trim().trim_matches('"').to_string();
            let first = if format == Format::ForgeCfg && t[sep..].starts_with('<') {
                &t[sep..]
            } else {
                &t[sep + 1..]
            };
            let start = i;
            let mut value = first.to_string();
            match format {
                Format::Toml => {
                    let v = first.trim_start();
                    if let Some(q) = ["\"\"\"", "'''"].into_iter().find(|q| v.starts_with(q)) {
                        if !v[3..].contains(q) {
                            while i + 1 < lines.len() {
                                i += 1;
                                value.push('\n');
                                value.push_str(lines[i]);
                                if lines[i].contains(q) {
                                    break;
                                }
                            }
                        }
                    } else if v.starts_with('[') || v.starts_with('{') {
                        let mut depth = brackets(v);
                        while depth > 0 && i + 1 < lines.len() {
                            i += 1;
                            value.push('\n');
                            value.push_str(lines[i]);
                            depth += brackets(lines[i]);
                        }
                    }
                }
                Format::ForgeCfg if first.trim_end().ends_with('<') => {
                    while i + 1 < lines.len() {
                        i += 1;
                        value.push('\n');
                        value.push_str(lines[i]);
                        if lines[i].trim() == ">" {
                            break;
                        }
                    }
                }
                _ => {}
            }
            let end = i + 1;
            let norm = normalize(format, &value);
            let default = comments.iter().find_map(|c| documented_default(format, c));
            entries.push(Entry {
                key: if section.is_empty() {
                    key
                } else {
                    format!("{section}.{key}")
                },
                shown: shown(&value),
                norm,
                start,
                end,
                section: section.clone(),
                default,
            });
            sections.entry(section.clone()).or_default().after = end;
            comments.clear();
            i = end;
        }
        Doc {
            lines,
            entries,
            sections,
        }
    }

    /// 同名的键以最后一个为准。
    fn by_key(&self) -> HashMap<&str, &Entry> {
        self.entries.iter().map(|e| (e.key.as_str(), e)).collect()
    }
}

fn comment(format: Format, t: &str) -> Option<&str> {
    let prefixes: &[char] = match format {
        Format::Toml | Format::ForgeCfg | Format::Options => &['#'],
        Format::Props => &['#', '!'],
        Format::Ini => &['#', ';'],
        Format::Json => &[],
    };
    prefixes
        .iter()
        .find_map(|p| t.strip_prefix(*p))
        .map(str::trim)
}

fn separator(format: Format, t: &str) -> Option<usize> {
    match format {
        Format::Options | Format::Props => {
            let eq = t.find('=');
            let colon = t.find(':');
            match (eq, colon) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            }
        }
        // 列表：`S:名字 <`，下面每行一个值，`>` 结束。
        Format::ForgeCfg if t.ends_with('<') && !t.contains('=') => t.rfind('<'),
        Format::Toml if t.starts_with('"') => {
            let close = t[1..].find('"')? + 1;
            t[close..].find('=').map(|p| p + close)
        }
        _ => t.find('='),
    }
}

/// 方括号/花括号的深度变化，引号里和 `#` 后面的不算。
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

/// 比较用的值：TOML 去掉注释和引号外的空白、末尾多的逗号；别的去掉首尾空白。
fn normalize(format: Format, value: &str) -> String {
    match format {
        Format::Toml => {
            let mut out = String::new();
            let mut quote = None;
            let mut skip = false;
            for c in value.chars() {
                if skip {
                    if c == '\n' {
                        skip = false;
                    }
                    continue;
                }
                match quote {
                    Some(q) => {
                        out.push(c);
                        if c == q {
                            quote = None;
                        }
                    }
                    None => match c {
                        '"' | '\'' => {
                            quote = Some(c);
                            out.push(c);
                        }
                        '#' => skip = true,
                        c if c.is_whitespace() => {}
                        c => out.push(c),
                    },
                }
            }
            out.replace(",]", "]").replace(",}", "}")
        }
        _ => value
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
    }
}

fn shown(value: &str) -> String {
    let one = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let one = one.trim();
    if one.chars().count() > 60 {
        format!("{}…", one.chars().take(60).collect::<String>())
    } else {
        one.to_string()
    }
}

/// 注释里写的默认值：Forge 新版 `Default: 1`，1.12 的 `[default: 1]`。
fn documented_default(format: Format, comment: &str) -> Option<String> {
    let lower = comment.to_ascii_lowercase();
    let at = lower.find("default:")?;
    let rest = &comment[at + "default:".len()..];
    let rest = rest.split(']').next().unwrap_or(rest).trim();
    let rest = rest.trim_matches('"');
    Some(normalize(format, rest))
}

/// 以新包的文件为底，把 `keys` 换成你的那几行。
fn render(format: Format, new: &Doc, mine: &Doc, keys: &[&str]) -> String {
    let nmap = new.by_key();
    let mmap = mine.by_key();
    // (行号, 删几行, 换成什么)。从后往前改，行号不乱。
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut appended: BTreeMap<String, String> = BTreeMap::new();
    for key in keys {
        let Some(me) = mmap.get(key) else {
            continue;
        };
        let text = mine.lines[me.start..me.end].concat();
        let text = if text.ends_with('\n') {
            text
        } else {
            format!("{text}\n")
        };
        if let Some(ne) = nmap.get(key) {
            edits.push((ne.start, ne.end - ne.start, text));
        } else if let Some(section) = new.sections.get(&me.section) {
            edits.push((section.after, 0, text));
        } else {
            appended
                .entry(me.section.clone())
                .or_default()
                .push_str(&text);
        }
    }
    let mut lines: Vec<String> = new.lines.iter().map(|l| l.to_string()).collect();
    if let Some(last) = lines.last_mut()
        && !last.ends_with('\n')
        && !edits.is_empty()
    {
        last.push('\n');
    }
    // 同一位置的插入保持原来的先后。
    edits.sort_by_key(|e| std::cmp::Reverse(e.0));
    let mut i = 0;
    while i < edits.len() {
        let mut j = i;
        while j + 1 < edits.len() && edits[j + 1].0 == edits[i].0 && edits[j + 1].1 == 0 {
            j += 1;
        }
        for (at, remove, text) in edits[i..=j].iter().rev() {
            let at = (*at).min(lines.len());
            let end = (at + remove).min(lines.len());
            lines.splice(at..end, std::iter::once(text.clone()));
        }
        i = j + 1;
    }
    let mut out = lines.concat();
    for (section, body) in appended {
        // 新包里没有这一节：Forge 1.12 的嵌套分类不好补，丢掉，游戏会补默认值。
        let header = match format {
            Format::Toml | Format::Ini if !section.contains('[') => mine
                .sections
                .get(&section)
                .and_then(|s| s.header)
                .map(|h| mine.lines[h].trim_end().to_string())
                .unwrap_or_else(|| format!("[{section}]")),
            _ => continue,
        };
        if !out.is_empty() && !out.ends_with("\n\n") {
            if !out.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
        }
        out.push_str(&header);
        out.push('\n');
        out.push_str(&body);
    }
    out
}

fn merge_json(base: Option<&str>, mine: &str, new: &str) -> Option<Merged> {
    let n: Value = serde_json::from_str(new).ok()?;
    let m: Value = serde_json::from_str(mine).ok()?;
    let b: Option<Value> = match base {
        Some(text) => Some(serde_json::from_str(text).ok()?),
        None => None,
    };
    let mut nl = BTreeMap::new();
    let mut ml = BTreeMap::new();
    let mut bl = BTreeMap::new();
    leaves(&n, &mut Vec::new(), &mut nl);
    leaves(&m, &mut Vec::new(), &mut ml);
    if let Some(b) = &b {
        leaves(b, &mut Vec::new(), &mut bl);
    }
    let mut take = Vec::new();
    let mut conflicts = Vec::new();
    let mut ask = Vec::new();
    let mut keys: Vec<&Vec<String>> = nl.keys().collect();
    keys.extend(ml.keys().filter(|k| !nl.contains_key(*k)));
    for key in keys {
        let mv = ml.get(key);
        let nv = nl.get(key);
        let bv = bl.get(key);
        let pick = if mv == nv || mv.is_none() || mv == bv {
            Pick::New
        } else if nv == bv || nv.is_none() {
            Pick::Mine
        } else {
            Pick::Ask {
                yours: bv.is_some(),
            }
        };
        match pick {
            Pick::New => {}
            Pick::Mine => take.push(key.clone()),
            Pick::Ask { yours } => {
                ask.push(key.clone());
                conflicts.push(Conflict {
                    key: key.join("."),
                    mine: shown(&mv.map(|v| v.to_string()).unwrap_or_default()),
                    pack: shown(&nv.map(|v| v.to_string()).unwrap_or_default()),
                    yours,
                });
            }
        }
    }
    let write = |keys: &[Vec<String>]| -> String {
        if keys.is_empty() {
            return new.to_string();
        }
        let mut out = n.clone();
        for key in keys {
            if let Some(v) = ml.get(key) {
                set_path(&mut out, key, v.clone());
            }
        }
        pretty(&out, new)
    };
    let pack = write(&take);
    let mine_text = if conflicts.is_empty() {
        pack.clone()
    } else {
        let mut all = take.clone();
        all.extend(ask);
        write(&all)
    };
    Some(Merged {
        pack,
        mine: mine_text,
        kept: take.len(),
        conflicts,
    })
}

/// 对象往下拆，数组和别的值算一个叶子。空对象也算叶子。
fn leaves(value: &Value, path: &mut Vec<String>, out: &mut BTreeMap<Vec<String>, Value>) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for (k, v) in map {
                path.push(k.clone());
                leaves(v, path, out);
                path.pop();
            }
        }
        _ => {
            out.insert(path.clone(), value.clone());
        }
    }
}

fn set_path(root: &mut Value, path: &[String], value: Value) {
    let Some((last, parents)) = path.split_last() else {
        *root = value;
        return;
    };
    let mut at = root;
    for key in parents {
        let Value::Object(map) = at else {
            return;
        };
        at = map
            .entry(key.clone())
            .or_insert_with(|| Value::Object(Default::default()));
    }
    if let Value::Object(map) = at {
        map.insert(last.clone(), value);
    }
}

/// 照新包文件的缩进写回去。
fn pretty(value: &Value, like: &str) -> String {
    let indent = like
        .lines()
        .nth(1)
        .map(|l| &l[..l.len() - l.trim_start().len()])
        .filter(|s| !s.is_empty())
        .unwrap_or("  ");
    let mut buf = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
    if serde::Serialize::serialize(value, &mut ser).is_err() {
        return like.to_string();
    }
    let mut text = String::from_utf8(buf).unwrap_or_default();
    if like.ends_with('\n') {
        text.push('\n');
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "\
# client settings
[client]
\t# Range: 1 ~ 64
\t# Default: 8
\tradius = 8
\tfancy = true

[server]
\tlimit = 100
";

    #[test]
    fn game_rewrite_alone_is_not_your_change() {
        // 游戏重写：缩进、空格变了，补了一个带默认值的键。
        let mine = "[client]\n    radius = 8\n    fancy = true\n    # Default: false\n    extra = false\n[server]\n    limit = 100\n";
        let new = BASE.replace("limit = 100", "limit = 200");
        let m = merge("config/a.toml", Some(BASE), mine, &new).unwrap();
        assert!(m.conflicts.is_empty());
        assert!(m.pack.contains("limit = 200"));
        assert!(m.pack.contains("# client settings"), "注释用新包的");
        // 游戏补的键插回去，无害。
        assert!(m.pack.contains("extra = false"));
    }

    #[test]
    fn each_side_keeps_its_own_change() {
        let mine = BASE.replace("radius = 8", "radius = 16");
        let new = BASE.replace("limit = 100", "limit = 200");
        let m = merge("config/a.toml", Some(BASE), &mine, &new).unwrap();
        assert!(m.conflicts.is_empty());
        assert!(m.pack.contains("radius = 16"));
        assert!(m.pack.contains("limit = 200"));
        assert_eq!(m.kept, 1);
    }

    #[test]
    fn both_changing_one_key_asks_and_defaults_to_yours() {
        let mine = BASE.replace("radius = 8", "radius = 16");
        let new = BASE.replace("radius = 8", "radius = 12");
        let m = merge("config/a.toml", Some(BASE), &mine, &new).unwrap();
        assert_eq!(m.conflicts.len(), 1);
        assert_eq!(m.conflicts[0].key, "client.radius");
        assert_eq!(
            (m.conflicts[0].mine.as_str(), m.conflicts[0].pack.as_str()),
            ("16", "12")
        );
        assert!(m.default_mine("config/a.toml"));
        assert!(m.pack.contains("radius = 12"));
        assert!(m.mine.contains("radius = 16"));
    }

    #[test]
    fn new_file_from_pack_trusts_documented_defaults() {
        // 旧包没带这个文件，你的是游戏生成的；值等于注释里的默认值就不问。
        let mine = BASE;
        let new = BASE
            .replace("radius = 8", "radius = 4")
            .replace("fancy = true", "fancy = false");
        let m = merge("config/a.toml", None, mine, &new).unwrap();
        // radius 有默认值注释 → 不问；fancy 没有 → 问，但默认用新包的。
        assert_eq!(m.conflicts.len(), 1);
        assert_eq!(m.conflicts[0].key, "client.fancy");
        assert!(!m.default_mine("config/a.toml"));
        assert!(m.pack.contains("radius = 4"));
    }

    #[test]
    fn multiline_arrays_compare_by_value() {
        let base = "list = [\"a\", \"b\"]\n";
        let mine = "list = [\n  \"a\",\n  \"b\",\n]\n";
        let new = "list = [\"a\", \"b\", \"c\"]\n";
        let m = merge("config/x.toml", Some(base), mine, new).unwrap();
        assert!(m.conflicts.is_empty());
        assert_eq!(m.pack, new);
    }

    #[test]
    fn keys_missing_from_new_go_into_their_section() {
        let base = "[a]\nx = 1\n[b]\ny = 2\n";
        let mine = "[a]\nx = 1\nmine = 5\n[b]\ny = 2\n[c]\nz = 3\n";
        let new = "[a]\nx = 1\n[b]\ny = 9\n";
        let m = merge("config/x.toml", Some(base), mine, new).unwrap();
        assert_eq!(m.pack, "[a]\nx = 1\nmine = 5\n[b]\ny = 9\n\n[c]\nz = 3\n");
    }

    #[test]
    fn options_txt_keeps_your_settings() {
        let base = "fov:0.0\nguiScale:2\nkey_key.jump:key.keyboard.space\n";
        let mine = "fov:0.5\nguiScale:2\nkey_key.jump:key.keyboard.space\nrenderDistance:16\n";
        let new = "fov:0.0\nguiScale:3\nkey_key.jump:key.keyboard.space\nkey_key.jei.show:key.keyboard.o\n";
        let m = merge("options.txt", Some(base), mine, new).unwrap();
        assert!(m.conflicts.is_empty());
        for want in [
            "fov:0.5",
            "guiScale:3",
            "key_key.jei.show",
            "renderDistance:16",
        ] {
            assert!(m.pack.contains(want), "{want} 不在 {}", m.pack);
        }
        // 两边都改了：默认留你的。
        let mine = base.replace("guiScale:2", "guiScale:4");
        let m = merge("options.txt", Some(base), &mine, new).unwrap();
        assert_eq!(m.conflicts.len(), 1);
        assert!(m.default_mine("options.txt"));
    }

    #[test]
    fn forge_cfg_sections_nest() {
        let base = "general {\n    B:enabled=true\n    S:list <\n        a\n     >\n}\n";
        let mine = base.replace("B:enabled=true", "B:enabled=false");
        let new = base.replace("        a\n", "        a\n        b\n");
        let m = merge("config/old.cfg", Some(base), &mine, &new).unwrap();
        assert!(m.conflicts.is_empty());
        assert!(m.pack.contains("B:enabled=false"));
        assert!(m.pack.contains("        b\n"));
    }

    #[test]
    fn json_merges_by_path() {
        let base = r#"{"a": {"x": 1, "y": 2}, "list": [1]}"#;
        let mine = r#"{"a": {"x": 5, "y": 2}, "list": [1], "mine": true}"#;
        let new = r#"{"a": {"x": 1, "y": 3}, "list": [1, 2]}"#;
        let m = merge("config/a.json", Some(base), mine, new).unwrap();
        assert!(m.conflicts.is_empty());
        let v: Value = serde_json::from_str(&m.pack).unwrap();
        assert_eq!(v["a"]["x"], 5);
        assert_eq!(v["a"]["y"], 3);
        assert_eq!(v["list"], serde_json::json!([1, 2]));
        assert_eq!(v["mine"], true);
        // 没有要留的：原样用新包的文本。
        let m = merge("config/a.json", Some(base), base, new).unwrap();
        assert_eq!(m.pack, new);
    }

    #[test]
    fn unknown_formats_are_left_to_the_caller() {
        assert!(merge("kubejs/server_scripts/a.js", None, "", "").is_none());
        assert!(merge("config/a.json5", None, "{}", "{}").is_none());
        assert!(merge("config/broken.json", None, "{", "{}").is_none());
        assert!(supported("config/a.toml") && !supported("config/a.snbt"));
    }
}
