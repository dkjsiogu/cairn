//! 控制台：实时输出、搜索、只看警告和报错、命令历史和补全。

use crate::app::App;
use crate::ui::*;
use nailong_core::server::console::{Level, level};
use nailong_core::server::daemon::{self, Command, State};
use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const MAX_LINES: usize = 8000;

const COMMANDS: &[&str] = &[
    "advancement",
    "ban",
    "clear",
    "debug",
    "deop",
    "difficulty",
    "effect",
    "enchant",
    "forceload",
    "forge tps",
    "function",
    "gamemode creative",
    "gamemode survival",
    "gamemode spectator",
    "gamerule",
    "give",
    "help",
    "kick",
    "kill",
    "list",
    "locate",
    "neoforge tps",
    "op",
    "pardon",
    "reload",
    "save-all",
    "save-off",
    "save-on",
    "say",
    "seed",
    "setworldspawn",
    "spawnpoint",
    "spark health",
    "spark profiler start",
    "spark profiler stop",
    "stop",
    "summon",
    "teleport",
    "tell",
    "time set day",
    "time set night",
    "tp",
    "weather clear",
    "weather rain",
    "whitelist add",
    "whitelist list",
    "whitelist off",
    "whitelist on",
    "whitelist reload",
    "whitelist remove",
    "worldborder",
];

#[derive(Default)]
pub struct ConsoleState {
    lines: VecDeque<(Level, String)>,
    offset: u64,
    /// 还没收完的半行。
    partial: Vec<u8>,
    query: String,
    only_errors: bool,
    pub follow: bool,
    pub focus: bool,
    input: String,
    history: Vec<String>,
    cursor: Option<usize>,
    /// 上一次补全到第几个，和补全前打了什么。
    complete: Option<(String, usize)>,
}

impl ConsoleState {
    /// 接着上次的地方读；文件变短说明重新开服了，从头来。
    pub fn poll(&mut self, path: &Path) {
        let Ok(mut file) = std::fs::File::open(path) else {
            return;
        };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < self.offset {
            self.lines.clear();
            self.partial.clear();
            self.offset = 0;
        }
        // 第一次只读最后一段，几百 MB 的日志也不卡。
        const TAIL: u64 = 1024 * 1024;
        let mut skip_first = false;
        if self.offset == 0 && len > TAIL {
            self.offset = len - TAIL;
            skip_first = true;
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return;
        }
        let mut bytes = Vec::new();
        if file.take(4 * TAIL).read_to_end(&mut bytes).is_err() {
            return;
        }
        self.offset += bytes.len() as u64;
        self.partial.extend_from_slice(&bytes);
        let Some(end) = self.partial.iter().rposition(|b| *b == b'\n') else {
            return;
        };
        let rest = self.partial.split_off(end + 1);
        let text = String::from_utf8_lossy(&std::mem::replace(&mut self.partial, rest)).to_string();
        for line in text.lines().skip(usize::from(skip_first)) {
            let line = strip_ansi(line.trim_end_matches('\r'));
            // 堆栈跟着上面那行的级别走。
            let lv = if line.starts_with(['\t', ' ']) {
                self.lines.back().map_or(Level::Info, |(l, _)| *l)
            } else {
                level(&line)
            };
            self.lines.push_back((lv, line));
        }
        while self.lines.len() > MAX_LINES {
            self.lines.pop_front();
        }
    }

    /// Tab 补全：命令名，或者最后一个词是在线玩家。
    fn complete(&mut self, players: &[String]) {
        let (base, next) = match self.complete.take() {
            Some((base, n)) => (base, n + 1),
            None => (self.input.clone(), 0),
        };
        let options = completions(&base, players);
        if options.is_empty() {
            return;
        }
        let index = next % options.len();
        self.input = options[index].clone();
        self.complete = Some((base, index));
    }
}

fn completions(base: &str, players: &[String]) -> Vec<String> {
    let lower = base.trim_start_matches('/').to_lowercase();
    let mut out: Vec<String> = COMMANDS
        .iter()
        .filter(|c| !lower.is_empty() && c.starts_with(&lower) && **c != lower)
        .map(|c| c.to_string())
        .collect();
    if let Some((head, last)) = base.rsplit_once(' ') {
        for name in players {
            if name.to_lowercase().starts_with(&last.to_lowercase()) {
                out.push(format!("{head} {name}"));
            }
        }
    }
    out
}

fn strip_ansi(line: &str) -> String {
    if !line.contains('\u{1b}') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

impl App {
    pub fn console_page(&mut self, ui: &mut egui::Ui) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let status = self.current_status();
        let path = daemon::console_path(&self.data, &server.id);
        header(ui, "控制台", "", |ui| {
            if action_link(ui, "日志文件夹").clicked() {
                open_folder(&server.dir.join("logs"));
            }
            if path.is_file() && action_link(ui, "完整输出").clicked() {
                reveal_file(&path);
            }
            let c = &mut self.console;
            if action_link(ui, "复制")
                .on_hover_text("复制显示的内容")
                .clicked()
            {
                let text: Vec<&str> = filtered(c).map(|(_, l)| l.as_str()).collect();
                ui.ctx().copy_text(text.join("\n"));
            }
            ui.add_space(6.0);
            if chip(ui, "警告和报错", c.only_errors).clicked() {
                c.only_errors = !c.only_errors;
            }
            let search = search_field(ui, &mut c.query, "搜索输出", 180.0);
            if std::mem::take(&mut c.focus) {
                search.request_focus();
            }
        });
        let c = &mut self.console;
        let input_height = 52.0;
        let size = egui::vec2(ui.available_width(), ui.available_height() - input_height);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        ui.painter().rect(
            rect,
            motion::R_CARD,
            t::surface(),
            egui::Stroke::new(1.0, t::hairline()),
            egui::StrokeKind::Inside,
        );
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(10.0)));
        inner.set_clip_rect(rect.shrink(4.0).intersect(ui.clip_rect()));
        let shown: Vec<&(Level, String)> = filtered(c).collect();
        if shown.is_empty() {
            empty(
                &mut inner,
                if c.lines.is_empty() {
                    "还没有输出"
                } else {
                    "没有符合的行"
                },
                if c.lines.is_empty() {
                    "开服后这里是服务器的输出"
                } else {
                    "换个词，或者关掉筛选"
                },
            );
        } else {
            let font = egui::FontId::monospace(12.5);
            let row = inner.fonts_mut(|f| f.row_height(&font));
            inner.spacing_mut().item_spacing.y = 3.0;
            let out = egui::ScrollArea::both()
                .id_salt("console_lines")
                .auto_shrink([false, false])
                .stick_to_bottom(c.follow)
                .show_rows(&mut inner, row, shown.len(), |ui, range| {
                    for (lv, line) in &shown[range] {
                        let color = match lv {
                            Level::Info => t::sub(),
                            Level::Warn => t::warn(),
                            Level::Error => t::danger(),
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(line.as_str())
                                    .font(font.clone())
                                    .color(color),
                            )
                            .extend(),
                        );
                    }
                });
            let at_end = out.state.unclamped_offset().y + out.inner_rect.height()
                >= out.content_size.y - 4.0;
            c.follow = at_end;
            if !at_end {
                let pos = egui::pos2(rect.right() - 92.0, rect.bottom() - 42.0);
                let spot = egui::Rect::from_min_size(pos, egui::vec2(80.0, 30.0));
                let mut over = ui.new_child(egui::UiBuilder::new().max_rect(spot));
                if motion::secondary_sized(&mut over, "到底部", true, 80.0, 28.0, 12.5).clicked()
                {
                    c.follow = true;
                }
            }
        }
        ui.add_space(10.0);
        let ready = matches!(status.state, State::Running | State::Starting);
        let mut submit = false;
        ui.horizontal(|ui| {
            let width = ui.available_width() - 84.0;
            let field = ui.add_enabled_ui(ready, |ui| {
                text_field(
                    ui,
                    &mut c.input,
                    if ready {
                        "输入命令，Tab 补全，↑↓ 翻历史"
                    } else {
                        "服务器没在运行"
                    },
                    width,
                )
            });
            let field = field.inner;
            if field.changed() {
                c.complete = None;
                c.cursor = None;
            }
            if field.has_focus() {
                // Tab 留给补全，不跳焦点。
                ui.memory_mut(|m| {
                    m.set_focus_lock_filter(
                        field.id,
                        egui::EventFilter {
                            tab: true,
                            vertical_arrows: true,
                            ..Default::default()
                        },
                    );
                });
                let (tab, up, down) = ui.input(|i| {
                    (
                        i.key_pressed(egui::Key::Tab),
                        i.key_pressed(egui::Key::ArrowUp),
                        i.key_pressed(egui::Key::ArrowDown),
                    )
                });
                if tab {
                    let players: Vec<String> = status.players.iter().cloned().collect();
                    c.complete(&players);
                }
                if up && !c.history.is_empty() {
                    let at = c.cursor.unwrap_or(c.history.len()).saturating_sub(1);
                    c.cursor = Some(at);
                    c.input = c.history[at].clone();
                }
                if down && let Some(at) = c.cursor {
                    if at + 1 < c.history.len() {
                        c.cursor = Some(at + 1);
                        c.input = c.history[at + 1].clone();
                    } else {
                        c.cursor = None;
                        c.input.clear();
                    }
                }
                if tab || up || down {
                    move_caret_to_end(ui.ctx(), field.id, c.input.chars().count());
                }
            }
            submit = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if submit {
                field.request_focus();
            }
            submit |= motion::primary_sized(ui, "发送", ready, 76.0, 32.0, 13.0);
        });
        if submit && ready {
            let line = self
                .console
                .input
                .trim()
                .trim_start_matches('/')
                .to_string();
            if !line.is_empty() && self.send(Command::Console { line: line.clone() }) {
                let c = &mut self.console;
                c.history.retain(|old| old != &line);
                c.history.push(line);
                c.input.clear();
                c.cursor = None;
                c.complete = None;
                c.follow = true;
            }
        }
    }
}

fn filtered(c: &ConsoleState) -> impl Iterator<Item = &(Level, String)> {
    let query = c.query.trim().to_lowercase();
    let only = c.only_errors;
    c.lines.iter().filter(move |(lv, line)| {
        (!only || *lv != Level::Info) && (query.is_empty() || line.to_lowercase().contains(&query))
    })
}

fn move_caret_to_end(ctx: &egui::Context, id: egui::Id, chars: usize) {
    if let Some(mut state) = egui::TextEdit::load_state(ctx, id) {
        let end = egui::text::CCursor::new(chars);
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::one(end)));
        state.store(ctx, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tails_the_log_and_notices_a_restart() {
        let path = std::env::temp_dir().join(format!("cairn-console-{}", std::process::id()));
        let mut c = ConsoleState::default();
        std::fs::write(&path, "[12:00:00] [Server thread/INFO]: a\n半").unwrap();
        c.poll(&path);
        assert_eq!(c.lines.len(), 1, "半行先留着");
        std::fs::write(&path, "[12:00:00] [Server thread/INFO]: a\n半行\n").unwrap();
        c.poll(&path);
        assert_eq!(c.lines[1].1, "半行");
        std::fs::write(&path, "新\n").unwrap();
        c.poll(&path);
        assert_eq!(c.lines.len(), 1);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(strip_ansi("\u{1b}[32mok\u{1b}[0m"), "ok");
    }

    #[test]
    fn completes_commands_and_players() {
        let players = vec!["Steve".to_string()];
        assert!(completions("whitelist o", &players).contains(&"whitelist on".to_string()));
        assert!(completions("kick st", &players).contains(&"kick Steve".to_string()));
        assert!(completions("", &players).is_empty());
    }
}
