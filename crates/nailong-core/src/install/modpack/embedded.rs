//! 自带版本文件的整合包：MCBBS、HMCL、ATLauncher。

use super::*;

pub(super) fn stage_mcbbs(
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

pub(super) fn install_mcbbs_loader(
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

pub(super) fn import_mcbbs_files(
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

pub(super) fn stage_hmcl(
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

pub(super) fn stage_atl(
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

pub(super) fn embedded_base(manifest: &Value, fallback: Option<String>) -> Option<String> {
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
pub(super) fn stage_embedded(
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
    let version: VersionJson = serde_json::from_slice(&text)
        .map_err(|e| Error::Install(format!("{format} 版本解析失败: {e}")))?;
    write_atomic(&store.version_json(&profile), &text)?;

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
