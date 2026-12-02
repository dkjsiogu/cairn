use crate::builtin;
use crate::cancel;
use crate::error::{Error, Result};
use crate::http::{FileSpec, Http};
use crate::install::{fabric, forge, neoforge, prism, vanilla};
use crate::manifest::{Context, VersionJson, library_specs_for};
use crate::paths::{Root, write_atomic};
use crate::progress::{Progress, Sink};
use crate::versions;
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 导入好的整合包：`versions/<id>/` 一个版本文件夹，游戏文件就在里面。
#[derive(Debug, Clone)]
pub struct ImportedInstance {
    /// 版本名（文件夹名）。
    pub id: String,
    pub name: String,
    pub profile: String,
    pub game_dir: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackFormat {
    Modrinth,
    CurseForge,
    Prism,
    Mcbbs,
    Hmcl,
    Atl,
}

enum CurseFileLookup {
    Ready(FileSpec),
    Blocked(String),
}

enum CurseApiLookup {
    File(ResolvedCurseFile),
    Blocked(String),
    Failed,
}

#[derive(Debug, Deserialize)]
struct Index {
    #[serde(rename = "formatVersion")]
    format_version: u32,
    game: String,
    name: String,
    #[serde(rename = "versionId", default)]
    version_id: Option<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    #[serde(default)]
    files: Vec<PackFile>,
}

#[derive(Debug, Deserialize)]
struct PackFile {
    path: String,
    #[serde(default)]
    hashes: BTreeMap<String, String>,
    #[serde(default)]
    downloads: Vec<String>,
    #[serde(rename = "fileSize", default)]
    file_size: Option<u64>,
    #[serde(default)]
    env: Option<Env>,
}

#[derive(Debug, Deserialize)]
struct Env {
    #[serde(default)]
    client: Option<String>,
    #[serde(default)]
    server: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CurseManifest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
    minecraft: CurseMinecraft,
    #[serde(default)]
    files: Vec<CurseFile>,
    #[serde(default)]
    overrides: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CurseMinecraft {
    version: String,
    #[serde(rename = "modLoaders", default)]
    mod_loaders: Vec<CurseLoader>,
}

#[derive(Debug, Deserialize)]
struct CurseLoader {
    id: String,
    #[serde(default)]
    primary: bool,
}

#[derive(Debug, Deserialize)]
struct CurseFile {
    #[serde(rename = "projectID")]
    project_id: u64,
    #[serde(rename = "fileID")]
    file_id: u64,
    #[serde(default)]
    required: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct McbbsManifest {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    addons: Vec<McbbsAddon>,
    #[serde(default)]
    files: Vec<McbbsFile>,
    #[serde(rename = "fileApi", default)]
    file_api: Option<String>,
    #[serde(default)]
    libraries: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct McbbsAddon {
    id: String,
    version: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum McbbsFile {
    Addon {
        path: String,
        #[serde(default)]
        hash: Option<String>,
    },
    Curse {
        #[serde(rename = "projectID")]
        project_id: u64,
        #[serde(rename = "fileID")]
        file_id: u64,
    },
}

#[derive(Debug, Deserialize)]
struct MmcPack {
    #[serde(default)]
    components: Vec<MmcComponent>,
}

#[derive(Debug, Deserialize)]
struct MmcComponent {
    uid: String,
    /// 有的组件只写了 `cachedVersion`（比如只加参数的小组件）。
    #[serde(default)]
    version: String,
    #[serde(default, rename = "cachedVersion")]
    cached_version: String,
}

impl MmcComponent {
    fn version(&self) -> String {
        let version = self.version.trim();
        if version.is_empty() {
            self.cached_version.trim().to_string()
        } else {
            version.to_string()
        }
    }
}

/// 实例导出包可能套了一层文件夹（`<名字>/mmc-pack.json`）：返回这层前缀，没套就是空串。
fn pack_base(names: &[String], file: &str) -> Option<String> {
    names.iter().find_map(|name| {
        if name == file {
            return Some(String::new());
        }
        let (dir, rest) = name.split_once('/')?;
        (rest == file && !dir.is_empty()).then(|| format!("{dir}/"))
    })
}

/// 整合包放进一个文件夹之后：加载器装在缓存里，游戏文件在那个文件夹里。
/// 导入和升级都先走这一步；升级时放进临时文件夹，比较完再动现有的版本。
#[derive(Debug, Clone)]
pub struct Staged {
    pub name: String,
    /// 整合包自己的版本号（mrpack 的 `versionId`、CurseForge 的 `version`）；有的格式没有。
    pub version: Option<String>,
    pub format: &'static str,
    pub profile: String,
    pub mc: String,
    pub loader: versions::Loader,
    pub loader_version: Option<String>,
    /// 文件（相对游戏目录）在哪个平台的哪个项目：`modrinth:<id>`、`curseforge:<id>`。
    /// 升级时靠它认出改了名、改了 mod id 的同一个 Mod。
    pub projects: BTreeMap<String, String>,
}

/// 不下载、不解压，只看整合包叫什么、哪个版本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peek {
    pub name: String,
    pub version: Option<String>,
    pub format: &'static str,
}

pub fn import_pack(
    root: &Root,
    archive: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<ImportedInstance> {
    cancel::check()?;
    root.ensure()?;
    let info = peek(archive)?;
    let id = versions::unique_name(root, &versions::safe_name(&info.name));
    // 版本 JSON 在最后才写，没装完的不会出现在版本列表里。
    let dir = root.version_dir(&id);
    std::fs::create_dir_all(&dir).map_err(|e| crate::error::io(&dir, e))?;
    let result = stage(root, archive, &dir, mirror, sink).and_then(|staged| {
        (sink)(Progress::stage("记录整合包文件"));
        crate::packlock::record(&dir, &staged, archive)?;
        finish_instance(root, &id, &staged, archive, sink)
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    result
}

pub fn peek(archive: &Path) -> Result<Peek> {
    let format = detect_format(archive)?;
    let mut zip = open_zip(archive)?;
    let label = format.label();
    let (name, version) = match format {
        PackFormat::Modrinth => {
            let (index, _) = read_index(archive)?;
            (mrpack_name(&index, archive), index.version_id)
        }
        PackFormat::CurseForge => {
            let manifest = curse_manifest(&mut zip)?;
            (curse_name(&manifest, archive), manifest.version)
        }
        PackFormat::Prism => {
            let names = zip_names(&mut zip);
            let base = pack_base(&names, "mmc-pack.json").unwrap_or_default();
            let name = instance_cfg_name(&mut zip, &base).unwrap_or_else(|| archive_stem(archive));
            (name, None)
        }
        PackFormat::Mcbbs => {
            let manifest = mcbbs_manifest(&mut zip)?;
            (mcbbs_name(&manifest, archive), manifest.version)
        }
        PackFormat::Hmcl => {
            let meta = hmcl_meta(&mut zip)?;
            (hmcl_name(&meta, archive), text_at(&meta, &["version"]))
        }
        PackFormat::Atl => {
            let manifest = atl_manifest(&mut zip)?;
            (
                atl_name(&manifest, archive),
                text_at(&manifest, &["launcher", "version"]),
            )
        }
    };
    Ok(Peek {
        name,
        version: version
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty()),
        format: label,
    })
}

/// 把整合包装进 `dest`：先装加载器（进缓存），再下文件、解压覆盖文件。
/// 出错时 `dest` 里可能留着一半，调用的人负责删。
pub fn stage(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    cancel::check()?;
    root.ensure()?;
    std::fs::create_dir_all(dest).map_err(|e| crate::error::io(dest, e))?;
    let mut staged = match detect_format(archive)? {
        PackFormat::Modrinth => stage_mrpack(root, archive, dest, mirror, sink),
        PackFormat::CurseForge => stage_curseforge(root, archive, dest, mirror, sink),
        PackFormat::Prism => stage_prism(root, archive, dest, mirror, sink),
        PackFormat::Mcbbs => stage_mcbbs(root, archive, dest, mirror, sink),
        PackFormat::Hmcl => stage_hmcl(root, archive, dest, mirror, sink),
        PackFormat::Atl => stage_atl(root, archive, dest, mirror, sink),
    }?;
    // 名字、版本号以 peek 为准：导入时版本文件夹已经按它起了名。
    let info = peek(archive)?;
    staged.name = info.name;
    staged.version = info.version;
    Ok(staged)
}

impl PackFormat {
    fn label(self) -> &'static str {
        match self {
            Self::Modrinth => "mrpack",
            Self::CurseForge => "curseforge",
            Self::Prism => "prism",
            Self::Mcbbs => "mcbbs",
            Self::Hmcl => "hmcl",
            Self::Atl => "atl",
        }
    }
}

/// `known` 是已经知道的（MC 版本、加载器、加载器版本）；不知道就从 profile 认。
#[allow(clippy::type_complexity)]
fn staged(
    root: &Root,
    format: PackFormat,
    profile: String,
    known: Option<(String, versions::Loader, Option<String>)>,
) -> Staged {
    let (mc, loader, loader_version) =
        known.unwrap_or_else(|| versions::detect(&root.store(), &profile));
    Staged {
        name: String::new(),
        version: None,
        format: format.label(),
        profile,
        mc,
        loader,
        loader_version,
        projects: BTreeMap::new(),
    }
}

fn mrpack_name(index: &Index, archive: &Path) -> String {
    if index.name.trim().is_empty() {
        archive_stem(archive)
    } else {
        index.name.clone()
    }
}

fn curse_manifest(zip: &mut zip::ZipArchive<File>) -> Result<CurseManifest> {
    serde_json::from_slice(&read_zip_entry(zip, "manifest.json")?)
        .map_err(|e| Error::Install(format!("CurseForge manifest.json 解析失败: {e}")))
}

fn curse_name(manifest: &CurseManifest, archive: &Path) -> String {
    manifest
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| archive_stem(archive))
}

fn mcbbs_manifest(zip: &mut zip::ZipArchive<File>) -> Result<McbbsManifest> {
    let manifest_name = if zip.by_name("mcbbs.packmeta").is_ok() {
        "mcbbs.packmeta"
    } else {
        "manifest.json"
    };
    serde_json::from_slice(&read_zip_entry(zip, manifest_name)?)
        .map_err(|e| Error::Install(format!("{manifest_name} 解析失败: {e}")))
}

fn mcbbs_name(manifest: &McbbsManifest, archive: &Path) -> String {
    manifest
        .name
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or_else(|| archive_stem(archive))
}

fn hmcl_meta(zip: &mut zip::ZipArchive<File>) -> Result<Value> {
    serde_json::from_slice(&read_zip_entry(zip, "modpack.json")?)
        .map_err(|e| Error::Install(format!("HMCL modpack.json 解析失败: {e}")))
}

fn hmcl_name(meta: &Value, archive: &Path) -> String {
    text_at(meta, &["name"])
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| archive_stem(archive))
}

fn atl_manifest(zip: &mut zip::ZipArchive<File>) -> Result<Value> {
    serde_json::from_slice(&read_zip_entry(zip, "instance.json")?)
        .map_err(|e| Error::Install(format!("ATLauncher instance.json 解析失败: {e}")))
}

fn atl_name(manifest: &Value, archive: &Path) -> String {
    text_at(manifest, &["launcher", "name"])
        .filter(|v| !v.trim().is_empty())
        .or_else(|| text_at(manifest, &["id"]))
        .unwrap_or_else(|| archive_stem(archive))
}

fn text_at(value: &Value, path: &[&str]) -> Option<String> {
    let mut at = value;
    for key in path {
        at = at.get(key)?;
    }
    at.as_str().map(str::to_string)
}

fn detect_format(archive: &Path) -> Result<PackFormat> {
    let mut zip = open_zip(archive)?;
    let names = zip_names(&mut zip);
    if names.iter().any(|name| name == "modrinth.index.json") {
        return Ok(PackFormat::Modrinth);
    }
    if names.iter().any(|name| name == "mcbbs.packmeta") {
        return Ok(PackFormat::Mcbbs);
    }
    if names.iter().any(|name| name == "manifest.json") {
        let bytes = read_zip_entry(&mut zip, "manifest.json")?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|e| Error::Install(format!("manifest.json 解析失败: {e}")))?;
        if value.get("addons").is_some() {
            return Ok(PackFormat::Mcbbs);
        }
        return Ok(PackFormat::CurseForge);
    }
    if pack_base(&names, "mmc-pack.json").is_some() {
        return Ok(PackFormat::Prism);
    }
    if names.iter().any(|name| name == "modpack.json")
        && names.iter().any(|name| name == "minecraft/pack.json")
    {
        return Ok(PackFormat::Hmcl);
    }
    if names.iter().any(|name| name == "instance.json") {
        return Ok(PackFormat::Atl);
    }
    Err(Error::Unsupported(
        "无法识别的整合包格式；支持 Modrinth / CurseForge / Prism-MultiMC / HMCL / ATLauncher / MCBBS"
            .into(),
    ))
}

fn stage_mrpack(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    let (index, mut zip) = read_index(archive)?;
    if index.format_version != 1 {
        return Err(Error::Unsupported(format!(
            "不支持的 mrpack 版本: {}",
            index.format_version
        )));
    }
    if index.game != "minecraft" {
        return Err(Error::Unsupported(format!(
            "不支持的整合包类型: {}",
            index.game
        )));
    }
    let mc = index
        .dependencies
        .get("minecraft")
        .cloned()
        .ok_or_else(|| Error::Install("整合包没有声明 Minecraft 版本".into()))?;

    (sink)(Progress::stage("安装整合包加载器"));
    let profile = install_loader(&root.store(), &mc, &index.dependencies, mirror, sink)?;
    import_files_and_overrides(root, archive, &mut zip, &index, dest, mirror, sink)?;
    let mut out = staged(root, PackFormat::Modrinth, profile, None);
    for file in &index.files {
        if let Some(id) = file.downloads.iter().find_map(|url| modrinth_project(url)) {
            out.projects
                .insert(file.path.replace('\\', "/"), format!("modrinth:{id}"));
        }
    }
    Ok(out)
}

fn stage_curseforge(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    let mut zip = open_zip(archive)?;
    let manifest = curse_manifest(&mut zip)?;
    let mc = manifest.minecraft.version.trim().to_string();
    if mc.is_empty() {
        return Err(Error::Install(
            "CurseForge 整合包没有声明 Minecraft 版本".into(),
        ));
    }
    let loader = manifest
        .minecraft
        .mod_loaders
        .iter()
        .find(|loader| loader.primary)
        .or_else(|| manifest.minecraft.mod_loaders.first());
    (sink)(Progress::stage("安装整合包加载器"));
    let profile = match loader {
        Some(loader) => install_curse_loader(&root.store(), &mc, &loader.id, mirror, sink)?,
        None => {
            vanilla::install_with(&root.store(), &mc, mirror, sink)?;
            mc.clone()
        }
    };
    let projects = import_curse_files(&manifest.files, dest, mirror, sink)?;
    let overrides = manifest
        .overrides
        .clone()
        .unwrap_or_else(|| "overrides".to_string());
    let mut prefixes = vec![format!("{}/", overrides.trim_end_matches('/'))];
    if !prefixes.iter().any(|p| p == "client-overrides/") {
        prefixes.push("client-overrides/".to_string());
    }
    extract_prefixes(&mut zip, dest, &prefixes, sink)?;
    let mut out = staged(root, PackFormat::CurseForge, profile, None);
    out.projects = projects;
    Ok(out)
}

fn stage_prism(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    let mut zip = open_zip(archive)?;
    let names = zip_names(&mut zip);
    let base = pack_base(&names, "mmc-pack.json").unwrap_or_default();
    let pack: MmcPack =
        serde_json::from_slice(&read_zip_entry(&mut zip, &format!("{base}mmc-pack.json"))?)
            .map_err(|e| Error::Install(format!("mmc-pack.json 解析失败: {e}")))?;
    let mc = pack
        .components
        .iter()
        .find(|component| component.uid == "net.minecraft")
        .map(MmcComponent::version)
        .filter(|version| !version.is_empty())
        .ok_or_else(|| Error::Install("Prism/MultiMC 整合包没有声明 Minecraft 版本".into()))?;
    let name = instance_cfg_name(&mut zip, &base).unwrap_or_else(|| archive_stem(archive));
    // 自带组件补丁（patches/<uid>.json）的实例：按 Prism 的规则把组件叠起来。
    // 没带的：只看组件的版本号，用我们自己的安装器装加载器。
    let patched = names
        .iter()
        .any(|n| n.starts_with(&format!("{base}patches/")) && n.ends_with(".json"));
    (sink)(Progress::stage("安装整合包加载器"));
    let (profile, known) = if patched {
        let (profile, known) =
            install_prism_components(root, &mut zip, &base, &pack, &name, mirror, sink)?;
        (profile, Some(known))
    } else {
        let profile = install_prism_loader(&root.store(), &mc, &pack.components, mirror, sink)?;
        (profile, None)
    };
    let prefix = [".minecraft/", "minecraft/"]
        .iter()
        .map(|dir| format!("{base}{dir}"))
        .find(|prefix| names.iter().any(|name| name.starts_with(prefix.as_str())))
        .ok_or_else(|| Error::Install("Prism/MultiMC 整合包缺少 .minecraft/ 目录".into()))?;
    extract_prefixes(&mut zip, dest, &[prefix], sink)?;
    Ok(staged(root, PackFormat::Prism, profile, known))
}

/// 带组件补丁的 Prism/MultiMC 实例：合成版本 JSON 放进缓存，下好游戏本体、运行库和资源，
/// 把实例自带的库放进 `libraries/`。返回 profile 名和（MC 版本、加载器、加载器版本）。
#[allow(clippy::type_complexity)]
fn install_prism_components(
    root: &Root,
    zip: &mut zip::ZipArchive<File>,
    base: &str,
    pack: &MmcPack,
    name: &str,
    mirror: &str,
    sink: &Sink,
) -> Result<(String, (String, versions::Loader, Option<String>))> {
    let store = root.store();
    let http = Http::new(mirror)?;
    let profile = unique_loader_id(&store, "prism", name);
    (sink)(Progress::stage("读取整合包组件"));
    let components: Vec<(String, String)> = pack
        .components
        .iter()
        .map(|c| (c.uid.clone(), c.version()))
        .collect();
    let built = {
        let patch = |uid: &str| {
            read_zip_entry(zip, &format!("{base}patches/{uid}.json"))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        };
        prism::build(&profile, &components, patch, |uid, version| {
            prism::fetch(&http, uid, version)
        })?
    };
    for (file, relative) in &built.local {
        let bytes = read_zip_entry(zip, &format!("{base}libraries/{file}"))
            .map_err(|_| Error::Install(format!("整合包里缺少 libraries/{file}")))?;
        write_atomic(&root.libraries().join(relative), &bytes)?;
    }
    let text = serde_json::to_vec_pretty(&built.json).map_err(|e| Error::Install(e.to_string()))?;
    write_atomic(&store.version_json(&profile), &text)?;
    let version: VersionJson = serde_json::from_slice(&text)
        .map_err(|e| Error::Install(format!("合成的版本文件读不懂: {e}")))?;

    let client = version
        .downloads
        .client
        .clone()
        .ok_or_else(|| Error::Install("组件里没有游戏本体".into()))?;
    (sink)(Progress::stage("下载客户端"));
    crate::blob::download_specs(
        root,
        &http,
        vec![FileSpec {
            url: client.url,
            dest: store.client_jar(&profile),
            sha1: client.sha1,
            size: client.size,
            verify_existing: true,
            label: None,
        }],
        "下载客户端",
        sink,
    )?;
    let specs: Vec<FileSpec> = library_specs_for(root, &version.libraries, &Context::current())
        .into_iter()
        .filter(|spec| !spec.url.is_empty())
        .collect();
    (sink)(Progress::stage("下载整合包运行库"));
    crate::blob::download_specs(root, &http, specs, "下载整合包运行库", sink)?;
    vanilla::install_assets_with(&store, &profile, mirror, sink)?;
    Ok((profile, (built.mc, built.loader, built.loader_version)))
}

fn stage_mcbbs(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    let mut zip = open_zip(archive)?;
    let manifest = mcbbs_manifest(&mut zip)?;
    let mc = manifest
        .addons
        .iter()
        .find(|addon| addon.id == "net.minecraft")
        .map(|addon| addon.version.trim().to_string())
        .filter(|version| !version.is_empty())
        .ok_or_else(|| Error::Install("MCBBS 整合包没有声明 Minecraft 版本".into()))?;
    if !manifest.libraries.is_empty() {
        println!("! MCBBS 整合包含自定义 libraries，当前只安装 addon 加载器");
    }
    (sink)(Progress::stage("安装整合包加载器"));
    let profile = install_mcbbs_loader(&root.store(), &mc, &manifest.addons, mirror, sink)?;
    import_mcbbs_files(&manifest, dest, mirror, sink)?;
    extract_prefixes(
        &mut zip,
        dest,
        &["overrides/".to_string(), "client-overrides/".to_string()],
        sink,
    )?;
    Ok(staged(root, PackFormat::Mcbbs, profile, None))
}

fn install_mcbbs_loader(
    root: &Root,
    mc: &str,
    addons: &[McbbsAddon],
    mirror: &str,
    sink: &Sink,
) -> Result<String> {
    let find = |id: &str| {
        addons
            .iter()
            .find(|addon| addon.id == id)
            .map(|addon| addon.version.trim().to_string())
            .filter(|version| !version.is_empty())
    };
    if let Some(version) = find("net.fabricmc.fabric-loader") {
        return fabric::install_with(root, mc, &version, mirror, sink);
    }
    if let Some(version) = find("net.neoforged") {
        return neoforge::install_with(
            root,
            mc,
            &normalize_loader_version(mc, &version),
            mirror,
            sink,
        );
    }
    if let Some(version) = find("net.minecraftforge") {
        return forge::install_with(
            root,
            mc,
            &normalize_loader_version(mc, &version),
            mirror,
            sink,
        );
    }
    if find("org.quiltmc.quilt-loader").is_some() {
        return Err(Error::Unsupported("暂不支持 Quilt 整合包".into()));
    }
    vanilla::install_with(root, mc, mirror, sink)?;
    Ok(mc.to_string())
}

fn import_mcbbs_files(
    manifest: &McbbsManifest,
    game_dir: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<()> {
    if manifest.files.is_empty() {
        return Ok(());
    }
    let http = Http::new(mirror)?;
    let api_key = builtin::curseforge_api_key();
    (sink)(Progress::stage("解析 MCBBS 文件"));
    let mut specs = Vec::new();
    for file in &manifest.files {
        match file {
            McbbsFile::Curse {
                project_id,
                file_id,
            } => {
                let curse = CurseFile {
                    project_id: *project_id,
                    file_id: *file_id,
                    required: Some(true),
                };
                match curse_file_spec(&http, &curse, game_dir, api_key.as_deref()) {
                    CurseFileLookup::Ready(spec) => specs.push(spec),
                    CurseFileLookup::Blocked(label) => {
                        return Err(curse_blocked_error(&[label]));
                    }
                }
            }
            McbbsFile::Addon { path, hash } => {
                let Some(base) = manifest.file_api.as_deref() else {
                    println!("! MCBBS 文件缺少 fileApi，跳过: {path}");
                    continue;
                };
                let dest = match safe_join(game_dir, path) {
                    Ok(dest) => dest,
                    Err(e) => {
                        println!("! MCBBS 文件路径不安全，跳过: {e}");
                        continue;
                    }
                };
                specs.push(FileSpec {
                    url: format!(
                        "{}/{}",
                        base.trim_end_matches('/'),
                        path.trim_start_matches('/')
                    ),
                    dest,
                    sha1: hash.clone(),
                    size: None,
                    verify_existing: true,
                    label: None,
                });
            }
        }
    }
    if !specs.is_empty() {
        (sink)(Progress::stage("下载整合包文件"));
        http.download_many_with(specs, "下载整合包文件", sink)?;
    }
    Ok(())
}

fn stage_hmcl(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    let mut zip = open_zip(archive)?;
    let meta = hmcl_meta(&mut zip)?;
    let name = hmcl_name(&meta, archive);
    let game = meta
        .get("gameVersion")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let manifest: Value = serde_json::from_slice(&read_zip_entry(&mut zip, "minecraft/pack.json")?)
        .map_err(|e| Error::Install(format!("HMCL pack.json 解析失败: {e}")))?;
    let base = embedded_base(&manifest, game)
        .ok_or_else(|| Error::Install("HMCL 整合包没有声明 Minecraft 基础版本".into()))?;
    stage_embedded(
        root,
        &mut zip,
        manifest,
        &name,
        &base,
        "minecraft/",
        PackFormat::Hmcl,
        dest,
        mirror,
        sink,
    )
}

fn stage_atl(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    let mut zip = open_zip(archive)?;
    let manifest = atl_manifest(&mut zip)?;
    let name = atl_name(&manifest, archive);
    let base = embedded_base(&manifest, None)
        .ok_or_else(|| Error::Install("ATLauncher 实例没有声明基础版本".into()))?;
    stage_embedded(
        root,
        &mut zip,
        manifest,
        &name,
        &base,
        "",
        PackFormat::Atl,
        dest,
        mirror,
        sink,
    )
}

fn embedded_base(manifest: &Value, fallback: Option<String>) -> Option<String> {
    let from_inherit = manifest
        .get("inheritsFrom")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let from_jar = manifest.get("jar").and_then(|jar| {
        jar.as_str()
            .map(str::to_string)
            .or_else(|| jar.get("id").and_then(|v| v.as_str()).map(str::to_string))
    });
    from_inherit.or(from_jar).or(fallback)
}

#[allow(clippy::too_many_arguments)]
fn stage_embedded(
    root: &Root,
    zip: &mut zip::ZipArchive<File>,
    mut manifest: Value,
    name: &str,
    base: &str,
    prefix: &str,
    pack_format: PackFormat,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<Staged> {
    let format = pack_format.label();
    if manifest.get("mainClass").and_then(|v| v.as_str()).is_none() {
        return Err(Error::Unsupported(format!("{format} 整合包缺少 mainClass")));
    }
    (sink)(Progress::stage("安装 Minecraft 原版"));
    // 整合包自带的版本 JSON 当作一个 profile 放进缓存，和加载器一样再合并进版本文件夹。
    let store = root.store();
    vanilla::install_with(&store, base, mirror, sink)?;
    let profile = unique_loader_id(&store, format, name);
    let obj = manifest
        .as_object_mut()
        .ok_or_else(|| Error::Install(format!("{format} manifest 不是对象")))?;
    obj.insert("id".to_string(), Value::String(profile.clone()));
    if obj.get("inheritsFrom").and_then(|v| v.as_str()).is_none() {
        obj.insert("inheritsFrom".to_string(), Value::String(base.to_string()));
    }
    let jar_id = obj.get("jar").and_then(|jar| {
        jar.as_str()
            .map(str::to_string)
            .or_else(|| jar.get("id").and_then(|v| v.as_str()).map(str::to_string))
    });
    obj.insert(
        "jar".to_string(),
        Value::String(jar_id.unwrap_or_else(|| base.to_string())),
    );
    let text = serde_json::to_vec_pretty(&manifest).unwrap();
    write_atomic(&store.version_json(&profile), &text)?;
    let version: VersionJson = serde_json::from_slice(&text)
        .map_err(|e| Error::Install(format!("{format} 版本解析失败: {e}")))?;

    (sink)(Progress::stage("下载整合包运行库"));
    let specs: Vec<FileSpec> = library_specs_for(root, &version.libraries, &Context::current())
        .into_iter()
        .filter(|spec| !spec.url.is_empty())
        .collect();
    let http = Http::new(mirror)?;
    http.download_many_with(specs, "下载整合包运行库", sink)?;

    extract_prefixes(zip, dest, &[prefix.to_string()], sink)?;
    let _ = std::fs::remove_file(dest.join("pack.json"));
    let _ = std::fs::remove_file(dest.join("instance.json"));
    let _ = std::fs::remove_file(dest.join("instance.cfg"));
    Ok(staged(root, pack_format, profile, None))
}

fn unique_loader_id(root: &Root, prefix: &str, name: &str) -> String {
    let base = format!("{prefix}-{}", slug(name));
    let mut id = base.clone();
    let mut n = 2;
    while root.version_json(&id).exists() {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

fn open_zip(archive: &Path) -> Result<zip::ZipArchive<File>> {
    let file = File::open(archive).map_err(|e| crate::error::io(archive, e))?;
    zip::ZipArchive::new(file).map_err(|e| Error::Install(format!("打开整合包失败: {e}")))
}

fn zip_names(zip: &mut zip::ZipArchive<File>) -> Vec<String> {
    (0..zip.len())
        .filter_map(|index| {
            let file = zip.by_index(index).ok()?;
            file.name().ok().map(|name| name.to_string())
        })
        .collect()
}

fn read_zip_entry<R: Read + Seek>(zip: &mut zip::ZipArchive<R>, name: &str) -> Result<Vec<u8>> {
    let mut entry = zip
        .by_name(name)
        .map_err(|e| Error::Install(format!("整合包缺少 {name}: {e}")))?;
    let mut bytes = Vec::new();
    entry
        .read_to_end(&mut bytes)
        .map_err(|e| Error::Install(format!("读取 {name} 失败: {e}")))?;
    Ok(bytes)
}

/// 整合包里和开服有关的：版本、加载器、内容。
#[derive(Debug, Clone)]
pub struct ServerPack {
    pub name: String,
    pub mc: String,
    pub loader: versions::Loader,
    pub loader_version: Option<String>,
}

/// 读整合包的版本和加载器，不下载。服务端只认 Modrinth 和 CurseForge 的格式，
/// 别的格式先用启动器导入，再拖版本文件夹。
pub fn server_pack(archive: &Path) -> Result<ServerPack> {
    match detect_format(archive)? {
        PackFormat::Modrinth => {
            let (index, _) = read_index(archive)?;
            let dep = |key: &str| index.dependencies.get(key).cloned();
            let mc = dep("minecraft")
                .ok_or_else(|| Error::Install("整合包没有声明 Minecraft 版本".into()))?;
            let (loader, version) = if let Some(v) = dep("fabric-loader") {
                (versions::Loader::Fabric, Some(v))
            } else if let Some(v) = dep("neoforge") {
                (
                    versions::Loader::NeoForge,
                    Some(normalize_loader_version(&mc, &v)),
                )
            } else if let Some(v) = dep("forge") {
                (
                    versions::Loader::Forge,
                    Some(normalize_loader_version(&mc, &v)),
                )
            } else if index.dependencies.contains_key("quilt-loader") {
                return Err(Error::Unsupported("暂不支持 Quilt 整合包".into()));
            } else {
                (versions::Loader::Vanilla, None)
            };
            Ok(ServerPack {
                name: if index.name.trim().is_empty() {
                    archive_stem(archive)
                } else {
                    index.name
                },
                mc,
                loader,
                loader_version: version,
            })
        }
        PackFormat::CurseForge => {
            let mut zip = open_zip(archive)?;
            let manifest: CurseManifest =
                serde_json::from_slice(&read_zip_entry(&mut zip, "manifest.json")?)
                    .map_err(|e| Error::Install(format!("manifest.json 解析失败: {e}")))?;
            let mc = manifest.minecraft.version.trim().to_string();
            let id = manifest
                .minecraft
                .mod_loaders
                .iter()
                .find(|l| l.primary)
                .or_else(|| manifest.minecraft.mod_loaders.first())
                .map(|l| l.id.trim().to_string())
                .unwrap_or_default();
            let pick = |prefix: &str| id.strip_prefix(prefix).map(str::to_string);
            let (loader, version) = if let Some(v) = pick("fabric-loader-").or(pick("fabric-")) {
                (versions::Loader::Fabric, Some(v))
            } else if let Some(v) = pick("neoforge-") {
                (
                    versions::Loader::NeoForge,
                    Some(normalize_loader_version(&mc, &v)),
                )
            } else if let Some(v) = pick("forge-") {
                (
                    versions::Loader::Forge,
                    Some(normalize_loader_version(&mc, &v)),
                )
            } else if id.is_empty() {
                (versions::Loader::Vanilla, None)
            } else {
                return Err(Error::Unsupported(format!("不支持的加载器: {id}")));
            };
            Ok(ServerPack {
                name: manifest
                    .name
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| archive_stem(archive)),
                mc,
                loader,
                loader_version: version,
            })
        }
        _ => Err(Error::Unsupported(
            "这种整合包先用启动器导入，再把版本文件夹拖进来".into(),
        )),
    }
}

/// 把整合包的内容放进服务端文件夹：标明服务端不支持的不下，客户端覆盖文件不解压。
pub fn extract_for_server(
    root: &Root,
    archive: &Path,
    dest: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<()> {
    root.ensure()?;
    match detect_format(archive)? {
        PackFormat::Modrinth => {
            let (index, mut zip) = read_index(archive)?;
            let mut specs = Vec::new();
            for file in &index.files {
                if file.env.as_ref().and_then(|e| e.server.as_deref()) == Some("unsupported") {
                    continue;
                }
                let Some(url) = file.downloads.first().cloned() else {
                    continue;
                };
                let path = safe_join(dest, &file.path)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| crate::error::io(parent, e))?;
                }
                specs.push(FileSpec {
                    url,
                    dest: path,
                    sha1: file.hashes.get("sha1").cloned(),
                    size: file.file_size,
                    verify_existing: true,
                    label: None,
                });
            }
            if !specs.is_empty() {
                let http = Http::new(mirror)?;
                crate::blob::download_specs(root, &http, specs, "下载整合包文件", sink)?;
            }
            // 服务端的覆盖文件后解压，盖住通用的。
            extract_prefixes(&mut zip, dest, &["overrides/".into()], sink)?;
            extract_prefixes(&mut zip, dest, &["server-overrides/".into()], sink)
        }
        PackFormat::CurseForge => {
            let mut zip = open_zip(archive)?;
            let manifest: CurseManifest =
                serde_json::from_slice(&read_zip_entry(&mut zip, "manifest.json")?)
                    .map_err(|e| Error::Install(format!("manifest.json 解析失败: {e}")))?;
            import_curse_files(&manifest.files, dest, mirror, sink)?;
            let overrides = manifest.overrides.unwrap_or_else(|| "overrides".into());
            let prefix = format!("{}/", overrides.trim_end_matches('/'));
            extract_prefixes(&mut zip, dest, &[prefix], sink)
        }
        _ => Err(Error::Unsupported("这种整合包不能直接转成服务端".into())),
    }
}

/// 一个 Prism / MultiMC 实例文件夹用的版本和加载器。
pub fn prism_instance(dir: &Path) -> Option<ServerPack> {
    let text = std::fs::read(dir.join("mmc-pack.json")).ok()?;
    let pack: MmcPack = serde_json::from_slice(&text).ok()?;
    let find = |uid: &str| {
        pack.components
            .iter()
            .find(|c| c.uid == uid)
            .map(MmcComponent::version)
            .filter(|v| !v.is_empty())
    };
    let mc = find("net.minecraft")?;
    let (loader, version) = if let Some(v) = find("net.fabricmc.fabric-loader") {
        (versions::Loader::Fabric, Some(v))
    } else if let Some(v) = find("net.neoforged") {
        (versions::Loader::NeoForge, Some(v))
    } else if let Some(v) = find("net.minecraftforge") {
        (versions::Loader::Forge, Some(v))
    } else if find("org.quiltmc.quilt-loader").is_some() {
        return None;
    } else {
        (versions::Loader::Vanilla, None)
    };
    Some(ServerPack {
        name: dir.file_name()?.to_string_lossy().to_string(),
        loader_version: version.map(|v| normalize_loader_version(&mc, &v)),
        mc,
        loader,
    })
}

fn read_index(archive: &Path) -> Result<(Index, zip::ZipArchive<File>)> {
    let mut zip = open_zip(archive)?;
    let bytes = read_zip_entry(&mut zip, "modrinth.index.json")?;
    let index = serde_json::from_slice(&bytes)
        .map_err(|e| Error::Install(format!("整合包索引格式错误: {e}")))?;
    Ok((index, zip))
}

fn install_loader(
    root: &Root,
    mc: &str,
    deps: &BTreeMap<String, String>,
    mirror: &str,
    sink: &Sink,
) -> Result<String> {
    if let Some(loader) = deps.get("fabric-loader") {
        return fabric::install_with(root, mc, loader, mirror, sink);
    }
    if let Some(version) = deps.get("neoforge") {
        let version = normalize_loader_version(mc, version);
        return neoforge::install_with(root, mc, &version, mirror, sink);
    }
    if let Some(version) = deps.get("forge") {
        let version = normalize_loader_version(mc, version);
        return forge::install_with(root, mc, &version, mirror, sink);
    }
    if deps.contains_key("quilt-loader") {
        return Err(Error::Unsupported("暂不支持 Quilt 整合包".into()));
    }
    vanilla::install_with(root, mc, mirror, sink)?;
    Ok(mc.to_string())
}

fn install_curse_loader(
    root: &Root,
    mc: &str,
    id: &str,
    mirror: &str,
    sink: &Sink,
) -> Result<String> {
    let id = id.trim();
    if let Some(version) = id
        .strip_prefix("fabric-")
        .or_else(|| id.strip_prefix("fabric-loader-"))
    {
        return fabric::install_with(root, mc, version, mirror, sink);
    }
    if let Some(version) = id.strip_prefix("neoforge-") {
        let version = normalize_loader_version(mc, version);
        return neoforge::install_with(root, mc, &version, mirror, sink);
    }
    if let Some(version) = id.strip_prefix("forge-") {
        let version = normalize_loader_version(mc, version);
        return forge::install_with(root, mc, &version, mirror, sink);
    }
    if id.starts_with("quilt-") {
        return Err(Error::Unsupported("暂不支持 Quilt 整合包".into()));
    }
    // Some packs leave the loader id as just the loader version.
    if id.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        if mc.starts_with("1.20.1") {
            return forge::install_with(root, mc, &normalize_loader_version(mc, id), mirror, sink);
        }
        return neoforge::install_with(root, mc, &normalize_loader_version(mc, id), mirror, sink);
    }
    Err(Error::Unsupported(format!(
        "不支持的 CurseForge 加载器: {id}"
    )))
}

fn install_prism_loader(
    root: &Root,
    mc: &str,
    components: &[MmcComponent],
    mirror: &str,
    sink: &Sink,
) -> Result<String> {
    let find = |uid: &str| {
        components
            .iter()
            .find(|component| component.uid == uid)
            .map(MmcComponent::version)
            .filter(|version| !version.is_empty())
    };
    if let Some(version) = find("net.fabricmc.fabric-loader") {
        return fabric::install_with(root, mc, &version, mirror, sink);
    }
    if let Some(version) = find("net.neoforged") {
        return neoforge::install_with(
            root,
            mc,
            &normalize_loader_version(mc, &version),
            mirror,
            sink,
        );
    }
    if let Some(version) = find("net.minecraftforge") {
        return forge::install_with(
            root,
            mc,
            &normalize_loader_version(mc, &version),
            mirror,
            sink,
        );
    }
    if find("org.quiltmc.quilt-loader").is_some() {
        return Err(Error::Unsupported("暂不支持 Quilt 整合包".into()));
    }
    vanilla::install_with(root, mc, mirror, sink)?;
    Ok(mc.to_string())
}

fn normalize_loader_version(mc: &str, version: &str) -> String {
    version
        .trim()
        .strip_prefix(&format!("{mc}-"))
        .unwrap_or(version)
        .to_string()
}

/// 下好 CurseForge 文件，返回每个文件（相对游戏目录）是哪个项目。
fn import_curse_files(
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

/// `https://cdn.modrinth.com/data/<项目>/versions/<版本>/<文件>` 里的项目。
fn modrinth_project(url: &str) -> Option<&str> {
    let rest = url.split_once("://")?.1;
    let (host, path) = rest.split_once('/')?;
    if !host.ends_with("modrinth.com") {
        return None;
    }
    let id = path.strip_prefix("data/")?.split('/').next()?;
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

const CURSE_LOOKUP_INTERVAL: Duration = Duration::from_millis(120);
static CURSE_LOOKUP_GATE: Mutex<Option<Instant>> = Mutex::new(None);

/// CurseForge metadata is fetched from a shared worker pool. Space the starts
/// out so a large pack does not turn into a burst against the API or cfwidget.
fn throttle_curse_lookup() {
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

fn curse_blocked_error(blocked: &[String]) -> Error {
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

fn curse_file_spec(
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

type ResolvedCurseFile = (String, Option<u64>, Option<String>, Option<String>);

fn curse_api_file(http: &Http, file: &CurseFile, api_key: Option<&str>) -> CurseApiLookup {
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

fn curse_api_value(value: Value) -> CurseApiLookup {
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

fn curse_download_page_url(project_id: u64, file_id: u64) -> String {
    format!("https://www.curseforge.com/api/v1/mods/{project_id}/files/{file_id}/download")
}

fn curse_widget_file(http: &Http, file: &CurseFile) -> Option<(String, Option<u64>)> {
    let url = format!(
        "https://cfwidget.com/{}?version={}",
        file.project_id, file.file_id
    );
    let html = http.get_text(&url).ok()?;
    let name = find_jar_name(&html)?;
    Some((name, None))
}

fn find_jar_name(html: &str) -> Option<String> {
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

fn import_files_and_overrides(
    root: &Root,
    archive: &Path,
    zip: &mut zip::ZipArchive<File>,
    index: &Index,
    game_dir: &Path,
    mirror: &str,
    sink: &Sink,
) -> Result<()> {
    let _ = archive;
    let mut specs = Vec::new();
    for file in &index.files {
        if file.env.as_ref().and_then(|e| e.client.as_deref()) == Some("unsupported") {
            continue;
        }
        let Some(url) = file.downloads.first().cloned() else {
            continue;
        };
        let dest = safe_join(game_dir, &file.path)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::error::io(parent, e))?;
        }
        specs.push(FileSpec {
            url,
            dest,
            sha1: file.hashes.get("sha1").cloned(),
            size: file.file_size,
            verify_existing: true,
            label: None,
        });
    }
    if !specs.is_empty() {
        // 先下到内容库（按 SHA-1 存）：有几个没下成、重新导入时，下好的不用再下。
        let http = Http::new(mirror)?;
        crate::blob::download_specs(root, &http, specs, "下载整合包文件", sink)?;
    }

    (sink)(Progress::stage("解压整合包覆盖文件"));
    extract_prefixes(
        zip,
        game_dir,
        &["overrides/".to_string(), "client-overrides/".to_string()],
        sink,
    )
}

fn extract_prefixes(
    zip: &mut zip::ZipArchive<File>,
    game_dir: &Path,
    prefixes: &[String],
    sink: &Sink,
) -> Result<()> {
    (sink)(Progress::stage("解压整合包覆盖文件"));
    let names = zip_names(zip);
    let mut done = 0u64;
    for name in names {
        cancel::check()?;
        let Some(rest) = prefixes
            .iter()
            .find_map(|prefix| name.strip_prefix(prefix.as_str()))
        else {
            continue;
        };
        if rest.is_empty() || rest.ends_with('/') || name.starts_with("__MACOSX/") {
            continue;
        }
        let dest = safe_join(game_dir, rest)?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| crate::error::io(parent, e))?;
        }
        let mut entry = zip
            .by_name(&name)
            .map_err(|e| Error::Install(format!("读取覆盖文件 {name} 失败: {e}")))?;
        let mut out = Vec::new();
        entry
            .read_to_end(&mut out)
            .map_err(|e| Error::Install(format!("读取覆盖文件 {name} 失败: {e}")))?;
        std::fs::write(&dest, out).map_err(|e| crate::error::io(&dest, e))?;
        done += 1;
        if done.is_multiple_of(64) {
            (sink)(Progress {
                stage: "解压整合包覆盖文件".into(),
                files_done: done,
                files_total: 0,
                bytes_done: 0,
                bytes_total: 0,
                indeterminate: true,
                current: None,
                source: None,
            });
        }
    }
    Ok(())
}

fn instance_cfg_name(zip: &mut zip::ZipArchive<File>, base: &str) -> Option<String> {
    let mut bytes = Vec::new();
    zip.by_name(&format!("{base}instance.cfg"))
        .ok()?
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("name=") {
            let name = name.trim();
            if !name.is_empty() {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// 写好版本 JSON，整合包就出现在版本列表里了。
fn finish_instance(
    root: &Root,
    id: &str,
    staged: &Staged,
    archive: &Path,
    sink: &Sink,
) -> Result<ImportedInstance> {
    let meta = versions::Meta {
        mc: staged.mc.clone(),
        loader: staged.loader,
        loader_version: staged.loader_version.clone(),
        profile: staged.profile.clone(),
        pack: Some(versions::Pack {
            name: staged.name.clone(),
            format: staged.format.to_string(),
            source: archive
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default(),
            version: staged.version.clone(),
        }),
    };
    versions::create(root, id, &staged.profile, meta)?;
    (sink)(Progress {
        stage: "安装完成".into(),
        files_done: 1,
        files_total: 1,
        bytes_done: 1,
        bytes_total: 1,
        indeterminate: false,
        current: None,
        source: None,
    });
    let game_dir = root.version_dir(id);
    println!(
        "✓ 整合包 {} 导入完成（{}）",
        staged.name,
        game_dir.display()
    );
    Ok(ImportedInstance {
        id: id.to_string(),
        name: staged.name.clone(),
        profile: staged.profile.clone(),
        game_dir,
    })
}

fn archive_stem(archive: &Path) -> String {
    archive
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "整合包".to_string())
}

fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars().take(40) {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
            out.push(c.to_ascii_lowercase());
        } else if c.is_whitespace() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "modpack".to_string()
    } else {
        out
    }
}

fn safe_join(base: &Path, rel: &str) -> Result<PathBuf> {
    let rel = rel.replace('\\', "/");
    if rel.starts_with('/') {
        return Err(Error::Install(format!("整合包路径不安全: {rel}")));
    }
    if rel.is_empty() {
        return Err(Error::Install("整合包包含空路径".into()));
    }
    let path = Path::new(&rel);
    if path.is_absolute()
        || path.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        return Err(Error::Install(format!("整合包路径不安全: {rel}")));
    }
    Ok(base.join(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsafe_pack_paths() {
        let base = Path::new("/tmp/instance/minecraft");
        assert!(safe_join(base, "mods/a.jar").is_ok());
        assert!(safe_join(base, "../escape.jar").is_err());
        assert!(safe_join(base, "/absolute.jar").is_err());
        assert!(safe_join(base, "mods\\a.jar").is_ok());
    }

    #[test]
    fn modrinth_project_comes_from_cdn_url() {
        assert_eq!(
            modrinth_project("https://cdn.modrinth.com/data/AANobbMI/versions/x/sodium.jar"),
            Some("AANobbMI")
        );
        assert_eq!(
            modrinth_project("https://example.com/data/AANobbMI/x.jar"),
            None
        );
        assert_eq!(
            modrinth_project("https://cdn.modrinth.com/data/../x.jar"),
            None
        );
    }

    #[test]
    fn slug_handles_unicode_and_spaces() {
        assert_eq!(slug("Fabulously Optimized"), "fabulously-optimized");
        assert_eq!(slug("整合包"), "modpack");
        assert_eq!(slug("My_Pack-2"), "my_pack-2");
    }

    #[test]
    fn parses_curse_manifest() {
        let manifest: CurseManifest = serde_json::from_str(
            r#"{
                "name":"Test Pack",
                "minecraft":{"version":"1.21.1","modLoaders":[{"id":"neoforge-21.1.209","primary":true}]},
                "files":[{"projectID":238222,"fileID":9268986,"required":true}],
                "overrides":"overrides"
            }"#,
        )
        .unwrap();
        assert_eq!(manifest.minecraft.version, "1.21.1");
        assert_eq!(manifest.files[0].project_id, 238222);
        assert_eq!(manifest.files[0].required, Some(true));
        assert!(manifest.minecraft.mod_loaders[0].primary);
    }

    #[test]
    fn curse_fallback_uses_site_download_endpoint() {
        assert_eq!(
            curse_download_page_url(238222, 9268986),
            "https://www.curseforge.com/api/v1/mods/238222/files/9268986/download"
        );
    }

    #[test]
    fn curse_api_without_download_url_is_blocked() {
        let value = serde_json::json!({
            "data": {"fileName": "restricted.jar", "downloadUrl": null}
        });
        assert!(matches!(
            curse_api_value(value),
            CurseApiLookup::Blocked(name) if name == "restricted.jar"
        ));
    }

    #[test]
    fn curse_api_with_download_url_is_ready() {
        let value = serde_json::json!({
            "data": {
                "fileName": "allowed.jar",
                "fileLength": 123,
                "downloadUrl": "https://edge.forgecdn.net/files/1/2/allowed.jar?api-key=x",
                "hashes": [{"algo": 1, "value": "abc"}]
            }
        });
        match curse_api_value(value) {
            CurseApiLookup::File((name, size, url, sha1)) => {
                assert_eq!(name, "allowed.jar");
                assert_eq!(size, Some(123));
                assert!(url.as_deref().is_some_and(|u| u.starts_with("https://")));
                assert_eq!(sha1.as_deref(), Some("abc"));
            }
            _ => panic!("expected a ready file"),
        }
    }

    #[test]
    fn blocked_curse_files_produce_actionable_error() {
        let message =
            curse_blocked_error(&["example.jar (project 1, file 2)".to_string()]).to_string();
        assert!(message.contains("example.jar"));
        assert!(message.contains("第三方分发"));
        assert!(message.contains("CurseForge 官方启动器"));
    }

    #[test]
    fn parses_prism_components() {
        let pack: MmcPack = serde_json::from_str(
            r#"{"components":[
                {"uid":"net.minecraft","version":"1.21.1"},
                {"uid":"net.neoforged","version":"21.1.209"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(pack.components.len(), 2);
        assert_eq!(pack.components[1].uid, "net.neoforged");
        // 只写了 cachedVersion 的组件。
        let pack: MmcPack = serde_json::from_str(
            r#"{"components":[{"uid":"example.args","cachedVersion":"3.0.42"}]}"#,
        )
        .unwrap();
        assert_eq!(pack.components[0].version(), "3.0.42");
    }

    #[test]
    fn instance_exports_can_sit_in_one_folder() {
        let names: Vec<String> = ["Pack 2.9/mmc-pack.json", "Pack 2.9/.minecraft/mods/a.jar"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            pack_base(&names, "mmc-pack.json").as_deref(),
            Some("Pack 2.9/")
        );
        let flat = vec!["mmc-pack.json".to_string()];
        assert_eq!(pack_base(&flat, "mmc-pack.json").as_deref(), Some(""));
        // 再深一层的不算（比如整合包的 overrides 里碰巧有一个）。
        let deep = vec!["overrides/x/mmc-pack.json".to_string()];
        assert_eq!(pack_base(&deep, "mmc-pack.json"), None);
    }
}
