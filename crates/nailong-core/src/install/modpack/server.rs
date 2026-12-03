//! 开服用到的部分：读整合包的版本，解出服务端要的文件。

use super::*;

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
