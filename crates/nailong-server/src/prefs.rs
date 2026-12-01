//! 界面自己的设置，存在数据目录的 `ui.json`。

use nailong_core::server::Data;
use nailong_kit::theme::Preference;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: String,
    pub zoom: f32,
    pub reduce_motion: bool,
    /// `official` 官方优先，`bmcl` 镜像优先。
    pub source: String,
    pub selected: Option<String>,
    pub window: Option<[f32; 2]>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            zoom: 1.0,
            reduce_motion: false,
            source: "official".into(),
            selected: None,
            window: None,
        }
    }
}

impl Prefs {
    pub fn load(data: &Data) -> Self {
        let mut prefs: Self = std::fs::read(data.dir().join("ui.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // 坏掉的数字不用。
        if !(0.7..=2.0).contains(&prefs.zoom) {
            prefs.zoom = 1.0;
        }
        prefs.window = prefs
            .window
            .filter(|[w, h]| (600.0..=10000.0).contains(w) && (400.0..=10000.0).contains(h));
        prefs
    }

    pub fn save(&self, data: &Data) {
        if let Ok(bytes) = serde_json::to_vec_pretty(self) {
            let _ = nailong_core::paths::write_atomic(&data.dir().join("ui.json"), &bytes);
        }
    }

    pub fn theme(&self) -> Preference {
        Preference::from_key(&self.theme)
    }
}
