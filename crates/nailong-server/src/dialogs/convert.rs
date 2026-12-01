//! 客户端转服务端：选版本 → 准备 → 看 Mod → EULA → 试开服 → 报告。

use crate::app::{App, Page};
use crate::ui::*;
use nailong_core::server::convert::{self, Client, Draft, Trial};
use nailong_core::server::sides::{Pick, Reason};
use nailong_core::{Error, cancel};
use std::sync::{Arc, Mutex};

const MAX_TRIES: u32 = 5;

enum Step {
    Choose,
    Preparing,
    Review(Box<Draft>),
    Eula,
    Trying,
    /// 试开服找出来的客户端 Mod，问过再停用。
    Culprits(Vec<(String, String)>),
    Done {
        ok: bool,
        text: String,
    },
}

impl Step {
    /// 每一步一个窗口：大小不一样，共用会留着上一步的高度。
    fn id(&self) -> &'static str {
        match self {
            Self::Choose => "convert_choose",
            Self::Preparing => "convert_preparing",
            Self::Review(_) => "convert_review",
            Self::Eula => "convert_eula",
            Self::Trying => "convert_trying",
            Self::Culprits(_) => "convert_culprits",
            Self::Done { .. } => "convert_done",
        }
    }
}

pub struct Convert {
    list: Vec<Client>,
    picked: usize,
    name: String,
    step: Step,
    error: Option<String>,
    server: Option<String>,
    agree: bool,
    tries: u32,
    log: Arc<Mutex<Vec<String>>>,
    /// 停用了哪些：(名字, 为什么)。
    disabled: Vec<(String, String)>,
    show_keep: bool,
}

impl Convert {
    pub fn new(list: Vec<Client>) -> Self {
        let name = list
            .first()
            .map(|c| server_name(&c.name))
            .unwrap_or_default();
        Self {
            list,
            picked: 0,
            name,
            step: Step::Choose,
            error: None,
            server: None,
            agree: false,
            tries: 0,
            log: Default::default(),
            disabled: Vec::new(),
            show_keep: false,
        }
    }

    /// 没做完就关掉：临时文件不留。
    pub fn discard(&self) {
        if let Step::Review(draft) = &self.step {
            draft.discard();
        }
    }

    fn working(&self) -> bool {
        matches!(self.step, Step::Preparing | Step::Trying)
    }
}

fn server_name(client: &str) -> String {
    format!("{client} 服务端")
}

impl App {
    fn convert_prepare(&mut self) {
        let Some(c) = &mut self.convert else { return };
        let client = c.list[c.picked].clone();
        let name = c.name.trim().to_string();
        c.error = None;
        let data = self.data.clone();
        let mirror = self.prefs.source.clone();
        let started = self.start(
            "转成服务端",
            move |sink| convert::prepare(&data, &client, &name, &mirror, sink),
            |app, result| {
                let Some(c) = &mut app.convert else {
                    if let Ok(draft) = result {
                        draft.discard();
                    }
                    return;
                };
                match result {
                    Ok(draft) => c.step = Step::Review(Box::new(draft)),
                    Err(Error::Cancelled) => c.step = Step::Choose,
                    Err(e) => {
                        c.step = Step::Choose;
                        c.error = Some(e.to_string());
                    }
                }
            },
        );
        if let Some(c) = &mut self.convert
            && started
        {
            c.step = Step::Preparing;
        }
    }

    /// 按决定放到正式位置，登记成一台服务器。
    fn convert_finish(&mut self) {
        let Some(c) = &mut self.convert else { return };
        let Step::Review(draft) = &c.step else { return };
        let result = draft
            .finish()
            .and_then(|dir| self.data.adopt(&dir, Some(&draft.name)));
        match result {
            Ok(server) => {
                c.disabled = draft
                    .verdicts
                    .iter()
                    .filter(|v| v.pick == Pick::Disable)
                    .map(|v| (v.info.name.clone(), v.reason.text()))
                    .collect();
                c.server = Some(server.id.clone());
                c.step = Step::Eula;
                self.reload_servers();
                self.select(&server.id);
                self.go(Page::Overview);
            }
            Err(e) => c.error = Some(e.to_string()),
        }
    }

    fn convert_trial(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let Some(c) = &mut self.convert else { return };
        c.tries += 1;
        c.error = None;
        if let Ok(mut log) = c.log.lock() {
            log.clear();
        }
        let log = c.log.clone();
        let data = self.data.clone();
        let ctx = self.ctx.clone();
        let started = self.start(
            "试开服",
            move |sink| {
                // 没有合适的 Java 就先下一个。
                if let Some(runtime) = nailong_core::server::detect::detect(&server.dir)
                    && server.settings.java.is_none()
                {
                    let need = nailong_core::server::detect::required_java(runtime.mc.as_deref());
                    let http = nailong_core::http::Http::new("official")?;
                    convert::ensure_java(&data, need, &http, sink)?;
                }
                cancel::check()?;
                convert::trial(
                    &data,
                    &server.dir,
                    server.settings.java.as_deref(),
                    &|line| {
                        if let Ok(mut log) = log.lock() {
                            log.push(line.to_string());
                            let extra = log.len().saturating_sub(400);
                            log.drain(..extra);
                        }
                        ctx.request_repaint();
                    },
                )
            },
            |app, result| {
                let Some(c) = &mut app.convert else { return };
                c.step = match result {
                    Ok(Trial::Ok) => Step::Done {
                        ok: true,
                        text: "试开服成功，可以开服了".into(),
                    },
                    Ok(Trial::Client(list)) if c.tries < MAX_TRIES => Step::Culprits(list),
                    Ok(Trial::Client(list)) => Step::Done {
                        ok: false,
                        text: format!(
                            "试了 {MAX_TRIES} 次，{} 还是开不起来",
                            list.iter()
                                .map(|(_, n)| n.as_str())
                                .collect::<Vec<_>>()
                                .join("、")
                        ),
                    },
                    Ok(Trial::Failed(why)) => Step::Done {
                        ok: false,
                        text: why,
                    },
                    Err(Error::Cancelled) => Step::Done {
                        ok: false,
                        text: "没试完。可以直接开服看看".into(),
                    },
                    Err(e) => Step::Done {
                        ok: false,
                        text: e.to_string(),
                    },
                };
                app.overview.stale = true;
            },
        );
        if started && let Some(c) = &mut self.convert {
            c.step = Step::Trying;
        }
    }

    pub fn convert_dialog(&mut self, ctx: &egui::Context) {
        let progress = self
            .task
            .as_ref()
            .and_then(|t| t.progress.lock().ok().map(|p| p.clone()));
        let Some(c) = &mut self.convert else { return };
        let mut act: Option<Act> = None;
        let width = if matches!(c.step, Step::Review(_)) {
            720.0
        } else {
            560.0
        };
        let ((), dismissed) = dialog(ctx, c.step.id(), width, |ui| {
            act = body(ui, c, progress.as_ref());
            if let Some(error) = &c.error {
                ui.add_space(8.0);
                // 报错再长也不把按钮挤出去，全文悬停看。
                let shown = short_text(error, 260);
                ui.add(
                    egui::Label::new(egui::RichText::new(shown).size(13.0).color(t::danger()))
                        .wrap(),
                )
                .on_hover_text(error);
            }
        });
        // 点外面只在没东西可丢的时候关。
        if dismissed && act.is_none() && matches!(c.step, Step::Choose | Step::Done { .. }) {
            act = Some(Act::Close);
        }
        match act {
            None => {}
            Some(Act::Prepare) => self.convert_prepare(),
            Some(Act::Finish) => self.convert_finish(),
            Some(Act::Cancel) => {
                if let Some(task) = &self.task {
                    task.token.cancel();
                }
            }
            Some(Act::Trial) => self.convert_trial(),
            Some(Act::Agree) => {
                if let Some(server) = self.server().cloned()
                    && let Err(e) = server.accept_eula()
                {
                    self.error = Some(e.to_string());
                    return;
                }
                self.convert_trial();
            }
            Some(Act::DisableCulprits) => {
                let dir = self.server().map(|s| s.dir.clone());
                if let Some(c) = &mut self.convert
                    && let Step::Culprits(list) = &c.step
                    && let Some(dir) = dir
                {
                    for (file, name) in list {
                        match convert::disable(&dir, file) {
                            Ok(()) => c
                                .disabled
                                .push((name.clone(), "试开服时用到了客户端的类".into())),
                            Err(e) => c.error = Some(e.to_string()),
                        }
                    }
                }
                self.convert_trial();
            }
            Some(Act::Close) => {
                if let Some(c) = self.convert.take() {
                    c.discard();
                }
                self.load_overview();
            }
            Some(Act::Start) => {
                self.convert = None;
                self.start_server();
            }
            Some(Act::Console(text)) => ctx.copy_text(text),
        }
    }
}

enum Act {
    Prepare,
    Cancel,
    Finish,
    Agree,
    Trial,
    DisableCulprits,
    Close,
    Start,
    Console(String),
}

fn body(
    ui: &mut egui::Ui,
    c: &mut Convert,
    progress: Option<&nailong_core::progress::Progress>,
) -> Option<Act> {
    let mut act = None;
    match &mut c.step {
        Step::Choose => {
            dialog_title(ui, "转成服务端", "原来的客户端只读，不会改动");
            ui.add_space(12.0);
            if c.list.len() > 1 {
                section(ui, &format!("选一个版本（{} 个）", c.list.len()));
                egui::ScrollArea::vertical()
                    .id_salt("convert_list")
                    .max_height(220.0)
                    .show(ui, |ui| {
                        for (i, client) in c.list.iter().enumerate() {
                            let (rect, response) = ui.allocate_exact_size(
                                egui::vec2(ui.available_width(), 42.0),
                                egui::Sense::click(),
                            );
                            list_row_fill(ui, rect, c.picked == i, &response);
                            ui.painter().text(
                                egui::pos2(rect.left() + 12.0, rect.center().y - 9.0),
                                egui::Align2::LEFT_CENTER,
                                short_text(&client.name, 40),
                                egui::FontId::new(13.5, bold_family()),
                                t::ink(),
                            );
                            ui.painter().text(
                                egui::pos2(rect.left() + 12.0, rect.center().y + 9.0),
                                egui::Align2::LEFT_CENTER,
                                client.label(),
                                egui::FontId::proportional(12.5),
                                t::sub(),
                            );
                            if response.clicked() {
                                c.picked = i;
                                c.name = server_name(&client.name);
                            }
                        }
                    });
                ui.add_space(10.0);
            } else {
                let client = &c.list[0];
                info_line(ui, "来源", &short_text(&client.name, 40));
                info_line(ui, "版本", &client.label());
                ui.add_space(10.0);
            }
            section(ui, "服务端名字");
            text_field(ui, &mut c.name, "名字", ui.available_width());
            ui.add_space(10.0);
            note(
                ui,
                "会装服务端，拷 Mod 和配置，停用只能在客户端用的 Mod。存档、截图、光影不拷。",
            );
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let ok = !c.name.trim().is_empty();
                if motion::primary_sized(ui, "开始", ok, 92.0, 34.0, 13.0) {
                    act = Some(Act::Prepare);
                }
                if motion::secondary_sized(ui, "取消", true, 72.0, 34.0, 13.0).clicked() {
                    act = Some(Act::Close);
                }
            });
        }
        Step::Preparing => {
            dialog_title(ui, "正在转换", "可以取消，源文件夹不动");
            ui.add_space(18.0);
            let p = progress.cloned().unwrap_or_default();
            ui.label(egui::RichText::new(&p.stage).size(14.0).color(t::ink()));
            ui.add_space(8.0);
            let known = p.bytes_total > 0 || p.files_total > 0;
            let time = ui.input(|i| i.time);
            motion::progress_bar(ui, p.fraction(), !known, time);
            ui.add_space(6.0);
            dim(ui, &progress_detail(&p));
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if motion::secondary_sized(ui, "取消", true, 72.0, 34.0, 13.0).clicked() {
                    act = Some(Act::Cancel);
                }
            });
        }
        Step::Review(draft) => act = review(ui, draft, &mut c.show_keep),
        Step::Eula => {
            dialog_title(ui, "同意 EULA", "开服前要同意 Mojang 的最终用户许可协议");
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut c.agree, egui::RichText::new("我看过并同意").size(13.5));
                if action_link(ui, "看协议").clicked() {
                    ui.ctx()
                        .open_url(egui::OpenUrl::new_tab("https://aka.ms/MinecraftEULA"));
                }
            });
            ui.add_space(8.0);
            note(
                ui,
                "接着试开一次服：开起来就正常停掉，用了客户端类的 Mod 会问你再停用。",
            );
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if motion::primary_sized(ui, "试开服", c.agree, 92.0, 34.0, 13.0) {
                    act = Some(Act::Agree);
                }
                if motion::secondary_sized(ui, "以后再说", true, 92.0, 34.0, 13.0).clicked() {
                    act = Some(Act::Close);
                }
            });
        }
        Step::Trying => {
            dialog_title(
                ui,
                "试开服",
                &format!("第 {} 次，大整合包要几分钟", c.tries),
            );
            ui.add_space(10.0);
            let time = ui.input(|i| i.time);
            motion::progress_bar(ui, 0.0, true, time);
            ui.add_space(10.0);
            log_box(ui, &c.log);
            ui.add_space(14.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if motion::secondary_sized(ui, "不试了", true, 76.0, 34.0, 13.0).clicked() {
                    act = Some(Act::Cancel);
                }
            });
        }
        Step::Culprits(list) => {
            dialog_title(ui, "这些 Mod 用了客户端的类", "停用后再试一次");
            ui.add_space(12.0);
            for (file, name) in list.iter() {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(name).size(13.5).family(bold_family()));
                    dim(ui, file);
                });
            }
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if motion::primary_sized(ui, "停用并再试", true, 116.0, 34.0, 13.0) {
                    act = Some(Act::DisableCulprits);
                }
                if motion::secondary_sized(ui, "先不管", true, 76.0, 34.0, 13.0).clicked() {
                    act = Some(Act::Close);
                }
            });
        }
        Step::Done { ok, text } => {
            let ok = *ok;
            dialog_title(ui, if ok { "好了" } else { "没能开起来" }, "");
            ui.add_space(6.0);
            let color = if ok { t::ok() } else { t::danger() };
            ui.add(
                egui::Label::new(egui::RichText::new(text.as_str()).size(13.5).color(color)).wrap(),
            );
            ui.add_space(10.0);
            if !c.disabled.is_empty() {
                section(ui, &format!("停用了 {} 个 Mod", c.disabled.len()));
                egui::ScrollArea::vertical()
                    .id_salt("convert_report")
                    .max_height(180.0)
                    .show(ui, |ui| {
                        for (name, why) in &c.disabled {
                            ui.horizontal(|ui| {
                                ui.label(egui::RichText::new(name).size(13.0).color(t::ink()));
                                dim(ui, why);
                            });
                        }
                    });
                note(ui, "只是改名，在 Mod 页随时能开回来。");
            }
            if !ok {
                ui.add_space(8.0);
                log_box(ui, &c.log);
            }
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ok {
                    if motion::primary_sized(ui, "开服", true, 92.0, 34.0, 13.0) {
                        act = Some(Act::Start);
                    }
                } else {
                    if motion::primary_sized(ui, "再试一次", true, 100.0, 34.0, 13.0) {
                        act = Some(Act::Trial);
                    }
                    if motion::secondary_sized(ui, "复制输出", true, 92.0, 34.0, 13.0).clicked()
                    {
                        let log = c.log.lock().map(|l| l.join("\n")).unwrap_or_default();
                        act = Some(Act::Console(log));
                    }
                }
                if motion::secondary_sized(ui, "关闭", true, 72.0, 34.0, 13.0).clicked() {
                    act = Some(Act::Close);
                }
            });
        }
    }
    if c.working() {
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(60));
    }
    act
}

/// 看 Mod：要你定的在最前面，确定停用的可以改回，保留的收着。
fn review(ui: &mut egui::Ui, draft: &mut Draft, show_keep: &mut bool) -> Option<Act> {
    let mut act = None;
    let count = |d: &Draft, p: Pick| d.verdicts.iter().filter(|v| v.pick == p).count();
    let (off, keep) = (count(draft, Pick::Disable), count(draft, Pick::Keep));
    dialog_title(
        ui,
        "看一下 Mod",
        &format!("{} · 保留 {keep} 个，停用 {off} 个", draft.label),
    );
    if draft.offline {
        ui.label(
            egui::RichText::new("没连上 Modrinth，只看了 Mod 自己的声明，试开服会再查")
                .size(13.0)
                .color(t::warn()),
        );
    }
    ui.add_space(10.0);
    egui::ScrollArea::vertical()
        .id_salt("convert_review")
        .max_height(400.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.set_width(ui.available_width() - 10.0);
            let looks = |r: &Reason| matches!(r, Reason::Looks);
            for (title, group) in [("没法确定，你来定", 0), ("停用", 1), ("保留", 2)] {
                let indexes: Vec<usize> = draft
                    .verdicts
                    .iter()
                    .enumerate()
                    .filter(|(_, v)| {
                        let g = if looks(&v.reason) {
                            0
                        } else if matches!(v.reason, Reason::Declared | Reason::Modrinth) {
                            1
                        } else {
                            2
                        };
                        g == group
                    })
                    .map(|(i, _)| i)
                    .collect();
                if indexes.is_empty() {
                    continue;
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    section(ui, &format!("{title} {}", indexes.len()));
                    if group == 2 {
                        let label = if *show_keep { "收起" } else { "展开" };
                        if action_link(ui, label).clicked() {
                            *show_keep = !*show_keep;
                        }
                    }
                });
                if group == 2 && !*show_keep {
                    continue;
                }
                for i in indexes {
                    let v = &mut draft.verdicts[i];
                    ui.horizontal(|ui| {
                        ui.set_min_height(30.0);
                        let on = v.pick != Pick::Disable;
                        if toggle_switch(ui, on).clicked() {
                            v.pick = if on { Pick::Disable } else { Pick::Keep };
                        }
                        ui.label(
                            egui::RichText::new(short_text(&v.info.name, 34))
                                .size(13.5)
                                .color(if on { t::ink() } else { t::dim() }),
                        )
                        .on_hover_text(&v.info.file);
                        dim(ui, &v.reason.text());
                    });
                }
            }
        });
    ui.add_space(14.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if motion::primary_sized(ui, "下一步", true, 92.0, 34.0, 13.0) {
            act = Some(Act::Finish);
        }
        if motion::secondary_sized(ui, "取消", true, 72.0, 34.0, 13.0)
            .on_hover_text("做好的服务端会删掉")
            .clicked()
        {
            act = Some(Act::Close);
        }
        let ask = count(draft, Pick::Ask);
        if ask > 0 {
            dim(ui, &format!("{ask} 个没定的先保留"));
        }
    });
    act
}

fn log_box(ui: &mut egui::Ui, log: &Arc<Mutex<Vec<String>>>) {
    let lines = log.lock().map(|l| l.clone()).unwrap_or_default();
    egui::Frame::new()
        .fill(t::bg())
        .stroke(egui::Stroke::new(1.0, t::hairline()))
        .corner_radius(motion::R)
        .inner_margin(egui::Margin::same(8))
        .show(ui, |ui| {
            egui::ScrollArea::both()
                .id_salt("trial_log")
                .max_height(180.0)
                .min_scrolled_height(180.0)
                .auto_shrink([false, false])
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    for line in lines.iter().rev().take(120).rev() {
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(line.as_str())
                                    .font(egui::FontId::monospace(12.0))
                                    .color(t::sub()),
                            )
                            .extend(),
                        );
                    }
                });
        });
}
