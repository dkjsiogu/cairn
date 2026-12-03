//! CurseForge 整合包里的文件：查下载地址、下载。

use super::*;

pub(super) enum CurseFileLookup {
    Ready(FileSpec),
    Blocked(String),
}

pub(super) enum CurseApiLookup {
    File(ResolvedCurseFile),
    Blocked(String),
    Failed,
}

/// 下好 CurseForge 文件，返回每个文件（相对游戏目录）是哪个项目。
pub(super) fn import_curse_files(
    files: &[CurseFile],
    game_dir: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<BTreeMap<String, String>> {
    let mut projects = BTreeMap::new();
    if files.is_empty() {
        return Ok(projects);
    }
    (sink)(Progress::stage("解析 CurseForge 文件"));
    let http = Http::new(mirror)?;
    let api_key = builtin::curseforge_api_key();
    let token = cancel::current();
    let lookups: Vec<(u64, CurseFileLookup)> = files
        .par_iter()
        .filter(|file| file.required != Some(false))
        .map(|file| {
            cancel::with(token.clone(), || {
                (
                    file.project_id,
                    curse_file_spec(&http, file, game_dir, api_key.as_deref()),
                )
            })
        })
        .collect();
    let mut specs = Vec::new();
    let mut blocked = Vec::new();
    for (project, lookup) in lookups {
        match lookup {
            CurseFileLookup::Ready(spec) => {
                if let Ok(relative) = spec.dest.strip_prefix(game_dir) {
                    projects.insert(
                        relative.to_string_lossy().replace('\\', "/"),
                        format!("curseforge:{project}"),
                    );
                }
                specs.push(spec);
            }
            CurseFileLookup::Blocked(label) => blocked.push(label),
        }
    }
    if !blocked.is_empty() {
        return Err(curse_blocked_error(&blocked));
    }
    if specs.is_empty() {
        return Ok(projects);
    }
    (sink)(Progress::stage("下载整合包文件"));
    http.download_many_with(specs, "下载整合包文件", sink)?;
    Ok(projects)
}

pub(super) const CURSE_LOOKUP_INTERVAL: Duration = Duration::from_millis(120);
pub(super) static CURSE_LOOKUP_GATE: Mutex<Option<Instant>> = Mutex::new(None);

/// CurseForge metadata is fetched from a shared worker pool. Space the starts
/// out so a large pack does not turn into a burst against the API or cfwidget.
pub(super) fn throttle_curse_lookup() {
    let mut last = CURSE_LOOKUP_GATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(at) = *last {
        let elapsed = at.elapsed();
        if elapsed < CURSE_LOOKUP_INTERVAL {
            std::thread::sleep(CURSE_LOOKUP_INTERVAL - elapsed);
        }
    }
    *last = Some(Instant::now());
}

pub(super) fn curse_blocked_error(blocked: &[String]) -> Error {
    let shown = blocked
        .iter()
        .take(6)
        .cloned()
        .collect::<Vec<_>>()
        .join("；");
    let more = if blocked.len() > 6 {
        format!("；另有 {} 个", blocked.len() - 6)
    } else {
        String::new()
    };
    Error::Install(format!(
        "有 {} 个 CurseForge 文件被作者关闭了第三方分发，已停止导入：{}{}。请使用 CurseForge 官方启动器，或手动下载这些文件后重试。",
        blocked.len(),
        shown,
        more
    ))
}

pub(super) fn curse_file_spec(
    http: &Http,
    file: &CurseFile,
    game_dir: &Path,
    api_key: Option<&str>,
) -> CurseFileLookup {
    throttle_curse_lookup();
    let resolved = match curse_api_file(http, file, api_key) {
        CurseApiLookup::File(resolved) => Some(resolved),
        CurseApiLookup::Blocked(name) => {
            return CurseFileLookup::Blocked(format!(
                "{name} (project {}, file {})",
                file.project_id, file.file_id
            ));
        }
        CurseApiLookup::Failed => None,
    };
    let (name, size, direct, sha1) = match resolved {
        Some(resolved) => resolved,
        None => match curse_widget_file(http, file) {
            Some((name, size)) => (name, size, None, None),
            None => (String::new(), None, None, None),
        },
    };
    let fallback = format!("mods/{}-{}.jar", file.project_id, file.file_id);
    let rel = if name.is_empty() {
        fallback
    } else {
        format!("mods/{name}")
    };
    let dest = safe_join(game_dir, &rel).unwrap_or_else(|_| {
        game_dir
            .join("mods")
            .join(format!("{}-{}.jar", file.project_id, file.file_id))
    });
    // Never synthesize a CDN path. Without an official download URL the
    // website endpoint is the only fallback, and it enforces the author's
    // distribution setting (including returning an error when disabled).
    let url = direct.unwrap_or_else(|| curse_download_page_url(file.project_id, file.file_id));
    CurseFileLookup::Ready(FileSpec {
        url,
        dest,
        sha1,
        size,
        verify_existing: true,
        label: None,
    })
}

pub(super) type ResolvedCurseFile = (String, Option<u64>, Option<String>, Option<String>);

pub(super) fn curse_api_file(
    http: &Http,
    file: &CurseFile,
    api_key: Option<&str>,
) -> CurseApiLookup {
    let Some(key) = api_key else {
        return CurseApiLookup::Failed;
    };
    let url = format!(
        "https://api.curseforge.com/v1/mods/{}/files/{}",
        file.project_id, file.file_id
    );
    let Ok(value) =
        http.get_json_with_headers(&url, &[("x-api-key", key), ("Accept", "application/json")])
    else {
        return CurseApiLookup::Failed;
    };
    curse_api_value(value)
}

pub(super) fn curse_api_value(value: Value) -> CurseApiLookup {
    let Some(data) = value.get("data") else {
        return CurseApiLookup::Failed;
    };
    let Some(name) = data.get("fileName").and_then(|v| v.as_str()) else {
        return CurseApiLookup::Failed;
    };
    let Some(direct) = data
        .get("downloadUrl")
        .and_then(|v| v.as_str())
        .filter(|v| !v.trim().is_empty())
    else {
        return CurseApiLookup::Blocked(name.to_string());
    };
    if !direct.starts_with("https://") {
        return CurseApiLookup::Failed;
    }
    let size = data.get("fileLength").and_then(|v| v.as_u64());
    let sha1 = data
        .get("hashes")
        .and_then(|v| v.as_array())
        .and_then(|items| {
            items
                .iter()
                .find(|item| item.get("algo").and_then(|algo| algo.as_u64()) == Some(1))
                .and_then(|item| item.get("value").and_then(|v| v.as_str()))
                .map(str::to_string)
        });
    CurseApiLookup::File((name.to_string(), size, Some(direct.to_string()), sha1))
}

pub(super) fn curse_download_page_url(project_id: u64, file_id: u64) -> String {
    format!("https://www.curseforge.com/api/v1/mods/{project_id}/files/{file_id}/download")
}

pub(super) fn curse_widget_file(http: &Http, file: &CurseFile) -> Option<(String, Option<u64>)> {
    let url = format!(
        "https://cfwidget.com/{}?version={}",
        file.project_id, file.file_id
    );
    let html = http.get_text(&url).ok()?;
    let name = find_jar_name(&html)?;
    Some((name, None))
}

pub(super) fn find_jar_name(html: &str) -> Option<String> {
    let end = html.find(".jar")? + 4;
    let start = html[..end]
        .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+')))
        .map(|index| index + 1)
        .unwrap_or(0);
    let name = &html[start..end];
    if name.len() > 4 && name.len() < 200 {
        Some(name.to_string())
    } else {
        None
    }
}
