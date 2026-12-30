//! 配置：所有 Mod 的配置文件。能按项改的出表单，其余用文本框；保存前检查，留旧版本。

use crate::app::App;
use crate::ui::*;
use nailong_core::server::config::{self, Field, File, Hit, Kind};

#[derive(Default)]
pub struct ConfigState {
    files: Vec<File>,
    pub query: String,
    last_query: String,
    debounce_until: Option<std::time::Instant>,
    searched: String,
    hits: Option<Vec<Hit>>,
    searching: bool,
    pub focus: bool,
    open: Option<Open>,
    /// 读好列表后要打开的文件。
    pub want: Option<String>,
    loaded: bool,
    list_epoch: u64,
    search_epoch: u64,
}

struct Open {
    path: String,
    /// 磁盘上的内容，保存时核对有没有被别人改过。
    saved: String,
    text: String,
    fields: Vec<Field>,
    as_text: bool,
    filter: String,
    problem: Option<String>,
    history: Vec<String>,
}

impl Open {
    fn refresh(&mut self) {
        self.fields = config::fields(&self.path, &self.text);
        self.problem = config::check_text(&self.path, &self.saved, &self.text).err();
    }
}

impl ConfigState {
    pub fn dirty(&self) -> bool {
        self.open.as_ref().is_some_and(|o| o.saved != o.text)
    }
}

impl App {
    pub fn load_config_list(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        // 打开着的文件在外面改了：没改动就换成新的。
        if let Some(open) = &self.config.open
            && open.saved == open.text
            && let Ok(text) = config::read(&server, &open.path)
            && text != open.saved
        {
            let path = open.path.clone();
            self.open_config(&path);
        }
        let id = server.id.clone();
        let sel_gen = self.selection_gen;
        self.config.list_epoch = self.config.list_epoch.wrapping_add(1);
        let epoch = self.config.list_epoch;
        self.run(
            move || config::list(&server),
            move |app, files| {
                if app.selection_gen != sel_gen
                    || app.selected.as_ref() != Some(&id)
                    || app.config.list_epoch != epoch
                {
                    return;
                }
                app.config.files = files;
                app.config.loaded = true;
                app.config.searched.clear();
                if let Some(path) = app.config.want.take() {
                    app.open_config(&path);
                }
            },
        );
    }

    fn search_config(&mut self, ctx: &egui::Context) {
        let query = self.config.query.trim().to_string();
        if query != self.config.last_query {
            self.config.last_query = query.clone();
            if query.is_empty() {
                self.config.debounce_until = None;
            } else {
                self.config.debounce_until =
                    Some(std::time::Instant::now() + std::time::Duration::from_millis(180));
                ctx.request_repaint_after(std::time::Duration::from_millis(185));
                return;
            }
        }
        if let Some(until) = self.config.debounce_until {
            let now = std::time::Instant::now();
            if now < until {
                ctx.request_repaint_after(until.duration_since(now));
                return;
            }
            self.config.debounce_until = None;
        }
        if query == self.config.searched {
            return;
        }
        self.config.searched = query.clone();
        self.config.search_epoch = self.config.search_epoch.wrapping_add(1);
        let epoch = self.config.search_epoch;
        if query.is_empty() {
            self.config.searching = false;
            self.config.hits = None;
            return;
        }
        let Some(server) = self.server().cloned() else {
            return;
        };
        let server_id = server.id.clone();
        let sel_gen = self.selection_gen;
        let files = self.config.files.clone();
        self.config.searching = true;
        self.run(
            move || config::search(&server, &files, &query, 400),
            move |app, hits| {
                if app.selection_gen != sel_gen
                    || app.selected.as_ref() != Some(&server_id)
                    || app.config.search_epoch != epoch
                {
                    return;
                }
                app.config.searching = false;
                app.config.hits = Some(hits);
            },
        );
    }

    /// 打开另一个文件；有没保存的改动先问。
    fn want_config(&mut self, path: &str, filter: &str) {
        let same = self.config.open.as_ref().is_some_and(|o| o.path == path);
        if same {
            if let Some(open) = &mut self.config.open
                && !filter.is_empty()
            {
                open.filter = filter.to_string();
            }
            return;
        }
        let (path, filter) = (path.to_string(), filter.to_string());
        let go = move |app: &mut App| {
            app.open_config(&path);
            if let Some(open) = &mut app.config.open
                && open
                    .fields
                    .iter()
                    .any(|f| field_matches(f, &filter.to_lowercase()))
            {
                open.filter = filter;
            }
        };
        if self.config.dirty() {
            self.ask("有没保存的改动", "打开别的文件会丢掉。", "不保存", go);
        } else {
            go(self);
        }
    }

    fn open_config(&mut self, path: &str) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        match config::read(&server, path) {
            Ok(text) => {
                let mut open = Open {
                    path: path.to_string(),
                    saved: text.clone(),
                    text,
                    fields: Vec::new(),
                    as_text: !config::has_fields(path),
                    filter: String::new(),
                    problem: None,
                    history: config::history(&self.data, &server, path),
                };
                open.refresh();
                open.as_text |= open.fields.is_empty();
                self.config.open = Some(open);
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn save_config(&mut self) {
        let (Some(server), Some(open)) = (self.server().cloned(), self.config.open.as_mut()) else {
            return;
        };
        match config::save(&self.data, &server, &open.path, &open.saved, &open.text) {
            Ok(()) => {
                open.saved = open.text.clone();
                open.history = config::history(&self.data, &server, &open.path);
                let name = open.path.clone();
                self.needs_restart(format!("配置：{name}"));
                self.notice("已保存，旧的留着能改回");
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    pub fn config_page(&mut self, ui: &mut egui::Ui) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let subtitle = format!("{} 个文件", self.config.files.len());
        header(ui, "配置", &subtitle, |ui| {
            if action_link(ui, "打开文件夹").clicked() {
                open_folder(&server.dir.join("config"));
            }
        });
        let ctx = ui.ctx().clone();
        self.search_config(&ctx);
        let full = ui.available_rect_before_wrap();
        let left = egui::Rect::from_min_size(full.min, egui::vec2(264.0, full.height()));
        let right = egui::Rect::from_min_max(egui::pos2(left.right() + 18.0, full.top()), full.max);
        let mut list = ui.new_child(egui::UiBuilder::new().max_rect(left));
        self.config_list(&mut list);
        ui.painter().line_segment(
            [
                egui::pos2(left.right() + 9.0, full.top()),
                egui::pos2(left.right() + 9.0, full.bottom()),
            ],
            egui::Stroke::new(1.0, t::hairline()),
        );
        let mut editor = ui.new_child(egui::UiBuilder::new().max_rect(right));
        self.config_editor(&mut editor, &server);
        ui.allocate_rect(full, egui::Sense::hover());
    }

    fn config_list(&mut self, ui: &mut egui::Ui) {
        let search = search_field(
            ui,
            &mut self.config.query,
            "搜文件名和内容",
            ui.available_width(),
        );
        if std::mem::take(&mut self.config.focus) {
            search.request_focus();
        }
        ui.add_space(8.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let current = self.config.open.as_ref().map(|o| o.path.clone());
        let mut open: Option<(String, String)> = None;
        if let Some(hits) = &self.config.hits {
            if hits.is_empty() {
                note(ui, "没有找到");
            }
            let height = 38.0;
            let query = self.config.searched.clone();
            egui::ScrollArea::vertical()
                .id_salt("config_hits")
                .auto_shrink([false, false])
                .show_rows(ui, height, hits.len(), |ui, range| {
                    for hit in &hits[range] {
                        let title = hit.path.rsplit('/').next().unwrap_or(&hit.path);
                        let detail = if hit.line == 0 {
                            hit.path.clone()
                        } else {
                            format!("{} 行  {}", hit.line, hit.text.trim())
                        };
                        let on = current.as_deref() == Some(hit.path.as_str());
                        if two_lines(ui, title, &detail, on, height)
                            .on_hover_text(&hit.path)
                            .clicked()
                        {
                            let filter = if hit.line > 0 {
                                query.clone()
                            } else {
                                String::new()
                            };
                            open = Some((hit.path.clone(), filter));
                        }
                    }
                });
        } else {
            let files = &self.config.files;
            if files.is_empty() && self.config.loaded {
                note(ui, "没有配置文件，开一次服会生成");
            }
            let height = 26.0;
            egui::ScrollArea::vertical()
                .id_salt("config_files")
                .auto_shrink([false, false])
                .show_rows(ui, height, files.len(), |ui, range| {
                    for file in &files[range] {
                        let on = current.as_deref() == Some(file.path.as_str());
                        let (rect, response) = ui.allocate_exact_size(
                            egui::vec2(ui.available_width() - 10.0, height),
                            egui::Sense::click(),
                        );
                        list_row_fill(ui, rect, on, &response);
                        let shown = file.path.strip_prefix("config/").unwrap_or(&file.path);
                        let font = egui::FontId::proportional(13.0);
                        let text = elide_middle(ui, shown, &font, rect.width() - 16.0);
                        ui.painter().text(
                            egui::pos2(rect.left() + 8.0, rect.center().y),
                            egui::Align2::LEFT_CENTER,
                            text,
                            font,
                            if on { t::ink() } else { t::sub() },
                        );
                        if response
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(&file.path)
                            .clicked()
                        {
                            open = Some((file.path.clone(), String::new()));
                        }
                    }
                });
        }
        if let Some((path, filter)) = open {
            self.want_config(&path, &filter);
        }
    }

    fn config_editor(&mut self, ui: &mut egui::Ui, server: &nailong_core::server::Server) {
        let data = self.data.clone();
        let Some(open) = &mut self.config.open else {
            empty(ui, "选一个文件", "搜键名也能直接找到");
            return;
        };
        let dirty = open.saved != open.text;
        let mut save = false;
        let mut changed = false;
        let mut old: Option<String> = None;
        ui.horizontal(|ui| {
            let name = open.path.rsplit('/').next().unwrap_or(&open.path);
            let width = (ui.available_width() - 330.0).max(80.0);
            let font = egui::FontId::new(15.0, bold_family());
            let shown = elide_middle(ui, name, &font, width);
            ui.label(egui::RichText::new(shown).font(font).color(t::ink()))
                .on_hover_text(&open.path);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = dirty && open.problem.is_none();
                save = motion::primary_sized(ui, "保存", ok, 68.0, 30.0, 13.0);
                if dirty && motion::secondary_sized(ui, "不要了", true, 68.0, 30.0, 13.0).clicked()
                {
                    open.text = open.saved.clone();
                    changed = true;
                }
                if !open.history.is_empty() {
                    let menu = egui::containers::menu::MenuButton::from_button(
                        egui::Button::new(egui::RichText::new("旧版本").size(13.0).color(t::sub()))
                            .frame(false),
                    );
                    let _ = menu.ui(ui, |ui| {
                        ui.set_min_width(160.0);
                        for name in &open.history {
                            if ui.button(history_label(name)).clicked() {
                                old = Some(name.clone());
                                ui.close();
                            }
                        }
                    });
                }
                if config::has_fields(&open.path)
                    && !open.fields.is_empty()
                    && chip(ui, "文本", open.as_text).clicked()
                {
                    open.as_text = !open.as_text;
                }
                if action_link(ui, "打开")
                    .on_hover_text("用系统的编辑器打开")
                    .clicked()
                {
                    open_folder(&server.dir.join(&open.path));
                }
            });
        });
        ui.add_space(6.0);
        if let Some(problem) = &open.problem {
            ui.add(
                egui::Label::new(egui::RichText::new(problem).size(13.0).color(t::danger())).wrap(),
            );
            ui.add_space(6.0);
        }
        if open.as_text {
            egui::ScrollArea::both()
                .id_salt(("config_text", &open.path))
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let edit = egui::TextEdit::multiline(&mut open.text)
                        .font(egui::FontId::monospace(13.0))
                        .desired_width(f32::INFINITY)
                        .desired_rows(24)
                        .frame(field_frame());
                    changed |= ui.add(edit).changed();
                });
        } else {
            ui.horizontal(|ui| {
                search_field(ui, &mut open.filter, "搜这个文件", 220.0);
            });
            ui.add_space(6.0);
            let query = open.filter.trim().to_lowercase();
            let mut edit: Option<(Field, String)> = None;
            let path = open.path.clone();
            scroll(ui, &format!("config_fields_{path}"), |ui| {
                let mut last = None;
                for field in &open.fields {
                    if !field_matches(field, &query) {
                        continue;
                    }
                    if last != Some(&field.section) {
                        last = Some(&field.section);
                        ui.add_space(8.0);
                        if !field.section.is_empty() {
                            section(ui, &field.section);
                        }
                    }
                    let help = match &field.default {
                        Some(d) if !field.help.is_empty() => format!("{} · 默认 {d}", field.help),
                        Some(d) => format!("默认 {d}"),
                        None => field.help.clone(),
                    };
                    let help = help.trim_start_matches(['.', ' ']);
                    setting(ui, &field.key, help, false, |ui| {
                        if let Some(value) = field_control(ui, &path, field) {
                            edit = Some((field.clone(), value));
                        }
                    });
                }
            });
            if let Some((field, value)) = edit {
                match config::check_field(&field, &value)
                    .map_err(nailong_core::Error::Plain)
                    .and_then(|()| config::set_field(&open.path, &open.text, &field, &value))
                {
                    Ok(text) => {
                        open.text = text;
                        changed = true;
                    }
                    Err(e) => {
                        self.error = Some(format!("{}：{e}", field.key));
                        return;
                    }
                }
            }
        }
        if let Some(name) = old {
            match config::old_version(&data, server, &open.path, &name) {
                Ok(text) => {
                    open.text = text;
                    changed = true;
                    self.notice = Some("已换成旧版本，保存后生效".into());
                }
                Err(e) => self.error = Some(e.to_string()),
            }
        }
        if changed {
            open.refresh();
        }
        let shortcut = ui.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S));
        if save || shortcut && dirty {
            self.save_config();
        }
    }
}

fn field_matches(field: &Field, query: &str) -> bool {
    query.is_empty()
        || [&field.key, &field.section, &field.help, &field.value]
            .iter()
            .any(|s| s.to_lowercase().contains(query))
}

/// 一个值的控件。文本和数字在离开输入框时才算改完。
fn field_control(ui: &mut egui::Ui, path: &str, field: &Field) -> Option<String> {
    let id = egui::Id::unique(("config_field", path, field.line, &field.value));
    match &field.kind {
        Kind::Bool => {
            let on = field.value == "true";
            toggle_switch(ui, on).clicked().then(|| (!on).to_string())
        }
        Kind::Pick(options) => {
            let list: Vec<(&str, &str)> =
                options.iter().map(|o| (o.as_str(), o.as_str())).collect();
            let mut value = field.value.clone();
            pick(ui, id, &mut value, &list, 180.0).then_some(value)
        }
        _ => {
            let mut value = ui
                .data(|d| d.get_temp::<String>(id))
                .unwrap_or_else(|| field.value.clone());
            let narrow = matches!(field.kind, Kind::Int | Kind::Float);
            let response = text_field(ui, &mut value, "", if narrow { 110.0 } else { 240.0 });
            let response = match field.range {
                Some((a, b)) => response.on_hover_text(format!("{a} 到 {b}")),
                None => response,
            };
            if response.changed() {
                ui.data_mut(|d| d.insert_temp(id, value.clone()));
            }
            if response.lost_focus() {
                ui.data_mut(|d| d.remove::<String>(id));
                if value != field.value {
                    return Some(value);
                }
            }
            None
        }
    }
}

fn two_lines(
    ui: &mut egui::Ui,
    title: &str,
    detail: &str,
    on: bool,
    height: f32,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width() - 10.0, height),
        egui::Sense::click(),
    );
    list_row_fill(ui, rect, on, &response);
    let clip = ui
        .painter()
        .with_clip_rect(rect.shrink2(egui::vec2(6.0, 0.0)));
    clip.text(
        egui::pos2(rect.left() + 8.0, rect.center().y - 8.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(13.0),
        t::ink(),
    );
    clip.text(
        egui::pos2(rect.left() + 8.0, rect.center().y + 8.0),
        egui::Align2::LEFT_CENTER,
        detail,
        egui::FontId::proportional(12.0),
        t::dim(),
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// `20261130-120501123.bak` → `11-30 12:05:01`。
fn history_label(name: &str) -> String {
    let d: Vec<char> = name.chars().filter(char::is_ascii_digit).collect();
    if d.len() < 14 {
        return name.to_string();
    }
    let part = |a: usize| d[a..a + 2].iter().collect::<String>();
    format!(
        "{}-{} {}:{}:{}",
        part(4),
        part(6),
        part(8),
        part(10),
        part(12)
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn old_versions_read_as_times() {
        assert_eq!(
            super::history_label("20261130-120501123.bak"),
            "11-30 12:05:01"
        );
        assert_eq!(super::history_label("x.bak"), "x.bak");
    }
}
