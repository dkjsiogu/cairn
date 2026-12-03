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
    let message = curse_blocked_error(&["example.jar (project 1, file 2)".to_string()]).to_string();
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
    let pack: MmcPack =
        serde_json::from_str(r#"{"components":[{"uid":"example.args","cachedVersion":"3.0.42"}]}"#)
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
