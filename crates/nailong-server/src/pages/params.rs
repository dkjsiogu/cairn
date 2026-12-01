//! 参数：`server.properties` 的中文表单。

use crate::app::App;
use crate::ui::*;
use nailong_core::server::properties::{Field, KNOWN, Known, Properties, check};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct ParamsState {
    saved: Properties,
    draft: BTreeMap<String, String>,
    loaded: bool,
    pub query: String,
    pub focus: bool,
    /// 显示密码。
    reveal: bool,
}

impl ParamsState {
    pub fn dirty(&self) -> bool {
        !self.draft.is_empty()
    }

    fn value(&self, key: &str, default: &str) -> String {
        self.draft
            .get(key)
            .cloned()
            .or_else(|| self.saved.get(key))
            .unwrap_or_else(|| default.to_string())
    }

    fn set(&mut self, key: &str, value: String) {
        if self.saved.get(key).as_deref() == Some(value.as_str()) {
            self.draft.remove(key);
        } else {
            self.draft.insert(key.to_string(), value);
        }
    }

    /// 草稿里有错的项。
    fn problem(&self) -> Option<String> {
        self.draft.iter().find_map(|(key, value)| {
            let known = KNOWN.iter().find(|k| k.key == key)?;
            check(known, value)
                .err()
                .map(|e| format!("{}：{e}", known.label))
        })
    }
}

impl App {
    /// 重新读文件；有没保存的改动时不动它，除非 `force`。
    pub fn load_params(&mut self, force: bool) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        if self.params.dirty() && !force {
            return;
        }
        self.params.saved = server.properties();
        let saved = self.params.saved.clone();
        self.params
            .draft
            .retain(|k, v| saved.get(k).as_deref() != Some(v.as_str()));
        self.params.loaded = true;
    }

    fn save_params(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        if let Some(problem) = self.params.problem() {
            self.error = Some(problem);
            return;
        }
        // 用最新的文件套上改动：服务器自己也会写这个文件。
        let mut props = server.properties();
        for (key, value) in &self.params.draft {
            props.set(key, value);
        }
        match props.save(&server.properties_path()) {
            Ok(()) => {
                let names: Vec<String> = self
                    .params
                    .draft
                    .keys()
                    .map(|k| {
                        KNOWN
                            .iter()
                            .find(|known| known.key == k)
                            .map_or_else(|| k.clone(), |known| known.label.to_string())
                    })
                    .collect();
                self.params.draft.clear();
                self.load_params(true);
                self.overview.stale = true;
                let n = names.len();
                for name in names {
                    self.needs_restart(format!("参数：{name}"));
                }
                self.notice(format!("已保存 {n} 项"));
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub fn params_page(&mut self, ui: &mut egui::Ui) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let n = self.params.draft.len();
        let mut save = false;
        let mut drop = false;
        header(ui, "参数", "server.properties", |ui| {
            if n > 0 {
                save = motion::primary_sized(ui, &format!("保存 {n} 项"), true, 104.0, 34.0, 13.0);
                drop = motion::secondary_sized(ui, "不要了", true, 72.0, 34.0, 13.0).clicked();
            } else if action_link(ui, "打开文件").clicked() {
                open_folder(&server.properties_path());
            }
            let p = &mut self.params;
            let search = search_field(ui, &mut p.query, "搜索参数", 200.0);
            if std::mem::take(&mut p.focus) {
                search.request_focus();
            }
        });
        if save || ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S)) && n > 0 {
            self.save_params();
        }
        if drop {
            self.params.draft.clear();
        }
        if !server.properties_path().is_file() {
            note(
                ui,
                "还没有这个文件，开一次服会生成；也可以现在改，会直接建好。",
            );
            ui.add_space(8.0);
        }
        let query = self.params.query.trim().to_lowercase();
        let hit = |texts: &[&str]| {
            query.is_empty() || texts.iter().any(|s| s.to_lowercase().contains(&query))
        };
        let mut groups: Vec<&str> = Vec::new();
        for known in KNOWN {
            if !groups.contains(&known.group) {
                groups.push(known.group);
            }
        }
        let others: Vec<String> = self
            .params
            .saved
            .pairs()
            .into_iter()
            .map(|(k, _)| k)
            .filter(|k| !KNOWN.iter().any(|known| known.key == k))
            .filter(|k| hit(&[k]))
            .collect();
        let p = &mut self.params;
        let mut any = false;
        scroll(ui, "params", |ui| {
            for group in groups {
                let items: Vec<&Known> = KNOWN
                    .iter()
                    .filter(|k| k.group == group && hit(&[k.key, k.label, k.help, k.group]))
                    .collect();
                if items.is_empty() {
                    continue;
                }
                any = true;
                settings_card(ui, |ui| {
                    section(ui, group);
                    for known in items {
                        known_row(ui, p, known);
                    }
                });
                ui.add_space(12.0);
            }
            if !others.is_empty() {
                any = true;
                settings_card(ui, |ui| {
                    section(ui, "其他");
                    for key in &others {
                        let secret = key.contains("password");
                        let changed = p.draft.contains_key(key);
                        setting(ui, key, "", changed, |ui| {
                            let mut value = p.value(key, "");
                            if secret
                                && action_link(ui, if p.reveal { "藏起来" } else { "显示" })
                                    .clicked()
                            {
                                p.reveal = !p.reveal;
                            }
                            let width = if secret { 190.0 } else { 240.0 };
                            let edit = egui::TextEdit::singleline(&mut value)
                                .password(secret && !p.reveal)
                                .desired_width(width)
                                .frame(field_frame());
                            if ui.add(edit).changed() {
                                p.set(key, value);
                            }
                        });
                    }
                });
            }
        });
        if !any {
            empty(ui, "没有这个参数", "换个词试试");
        }
    }
}

fn known_row(ui: &mut egui::Ui, p: &mut ParamsState, known: &Known) {
    let changed = p.draft.contains_key(known.key);
    let mut value = p.value(known.key, known.default);
    let error = check(known, &value).err();
    let help = match &error {
        Some(e) => e.clone(),
        None => known.help.to_string(),
    };
    setting(ui, known.label, &help, changed, |ui| {
        let before = value.clone();
        match known.field {
            Field::Bool => {
                let on = value == "true";
                if toggle_switch(ui, on).clicked() {
                    value = (!on).to_string();
                }
            }
            Field::Int(min, max) => match value.trim().parse::<i64>() {
                Ok(mut n) if max - min <= 64 && n >= min && n <= max => {
                    // 范围小的用滑条。
                    ui.spacing_mut().slider_width = 150.0;
                    if ui
                        .add(egui::Slider::new(&mut n, min..=max).trailing_fill(true))
                        .changed()
                    {
                        value = n.to_string();
                    }
                }
                Ok(mut n) => {
                    if number(ui, &mut n, min..=max, "") {
                        value = n.to_string();
                    }
                }
                Err(_) => {
                    text_field(ui, &mut value, "", 120.0);
                }
            },
            Field::Text => {
                text_field(ui, &mut value, known.default, 240.0);
            }
            Field::Pick(options) => {
                pick(ui, known.key, &mut value, options, 150.0);
            }
        }
        if value != known.default
            && !known.default.is_empty()
            && action_link(ui, "默认")
                .on_hover_text(format!("默认是 {}", shown(known)))
                .clicked()
        {
            value = known.default.to_string();
        }
        if value != before {
            p.set(known.key, value);
        }
    });
}

fn shown(known: &Known) -> &'static str {
    match known.field {
        Field::Bool if known.default == "true" => "开",
        Field::Bool => "关",
        Field::Pick(options) => options
            .iter()
            .find(|(k, _)| *k == known.default)
            .map_or(known.default, |(_, label)| label),
        _ => known.default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drafts_only_hold_real_changes() {
        let mut p = ParamsState {
            saved: Properties::parse("pvp=true\nview-distance=10\n"),
            ..Default::default()
        };
        p.set("pvp", "false".into());
        assert!(p.dirty());
        p.set("pvp", "true".into());
        assert!(!p.dirty(), "改回去就不算改");
        p.set("view-distance", "99".into());
        assert!(p.problem().is_some());
    }
}
