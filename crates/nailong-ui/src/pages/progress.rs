//! 安装和下载进行中的页面：现在在做哪一步、做完了哪几步、刚下载了哪些文件、从哪下、多快、还要多久。

use crate::prelude::*;

impl App {
    pub(crate) fn progress_view(&mut self, ui: &mut egui::Ui) {
        let fallback;
        let activity = match &self.activity {
            Some(activity) => activity,
            None => {
                fallback = Activity::new("", "准备中");
                &fallback
            }
        };
        let p = &activity.progress;
        let bench = matches!(self.busy, Some(Task::Bench));
        let verb = activity.verb.unwrap_or(match self.busy {
            Some(Task::Mods) => "正在下载内容",
            Some(Task::Export) => "正在导出整合包",
            Some(Task::Bench) => "正在测试",
            Some(Task::Java) => "正在下载 Java",
            _ => "正在安装",
        });
        let compact_h = ui.ctx().content_rect().height() < 680.0;
        let width = (ui.available_width() - 48.0).clamp(360.0, 640.0);
        let pad = ((ui.available_width() - width) / 2.0).max(24.0);
        let now = ui.input(|input| input.time);
        // 总进度：几步同时进行时加在一起算，不会每一步都从 0 开始。
        let overall = activity.overall();
        let indeterminate = overall.is_none();
        let shown = motion::spring(
            ui.ctx(),
            egui::Id::unique("cairn_progress_value"),
            overall.unwrap_or(0.0),
            85.0,
            19.0,
        )
        .clamp(0.0, 1.0);
        let ring_h: f32 = if compact_h { 140.0 } else { 190.0 };
        let (files_done, files_total) = activity.files();
        let counts = if files_total > 0 {
            format!("{files_done} / {files_total} 个文件")
        } else {
            String::new()
        };
        let active = activity.active();
        let stage_line = if active.is_empty() {
            p.stage.clone()
        } else {
            active
                .iter()
                .rev()
                .take(2)
                .rev()
                .copied()
                .collect::<Vec<_>>()
                .join(" · ")
        };
        let data = rings::Data {
            version_key: transition::hash_u64(&"progress"),
            state: rings::State::Installing,
            fraction: if indeterminate { 0.0 } else { shown },
            missing: 0,
            progress_detail: counts.clone(),
            mods: self
                .home
                .cache
                .as_ref()
                .map(|cache| vec![rings::ModDot::default(); cache.mod_entries.len()])
                .unwrap_or_default(),
            update_names: Vec::new(),
            snapshots: self.home.cache.as_ref().map_or(0, |cache| cache.snapshots),
            latest_snapshot: self
                .home
                .cache
                .as_ref()
                .and_then(|cache| cache.latest_snapshot.map(human_age)),
            running_minutes: 0,
        };
        let mut cancel_clicked = false;
        ui.add_space(if compact_h { 8.0 } else { 20.0 });
        ui.horizontal(|ui| {
            ui.add_space(pad);
            ui.vertical(|ui| {
                ui.set_width(width);
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(width, ring_h), egui::Sense::hover());
                let ring_rect = egui::Rect::from_center_size(
                    rect.center(),
                    egui::vec2(ring_h * 300.0 / 260.0, ring_h),
                );
                let _ = rings::show(ui, ring_rect, &data);

                // 标题、这一步、百分比。
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        let title = if activity.title.is_empty() {
                            verb.to_string()
                        } else {
                            format!("{verb} · {}", activity.title)
                        };
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(title).size(15.0).family(bold_family()),
                            )
                            .truncate(),
                        );
                        ui.label(egui::RichText::new(&stage_line).size(13.0).color(t::sub()));
                    });
                    if !indeterminate {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(format!("{:.0}%", shown * 100.0))
                                    .size(30.0)
                                    .family(light_family()),
                            );
                        });
                    }
                });
                ui.add_space(8.0);
                motion::progress_bar(ui, shown, indeterminate, now);
                ui.add_space(8.0);

                // 数量和速度。
                ui.horizontal(|ui| {
                    let mut left = Vec::new();
                    if !counts.is_empty() {
                        left.push(counts.clone());
                    }
                    let (bytes_done, bytes_total) = activity.bytes();
                    if bytes_total > 0 {
                        left.push(format!("{} / {}", bytes(bytes_done), bytes(bytes_total)));
                    }
                    let left = if bench {
                        "后台模拟负载测试中，期间 CPU 占用较高".to_string()
                    } else {
                        left.join(" · ")
                    };
                    ui.label(egui::RichText::new(left).size(13.0).color(t::sub()));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let mut right = Vec::new();
                        if let Some(speed) = activity.speed() {
                            right.push(rate(speed));
                        }
                        if let Some(secs) = activity.eta() {
                            right.push(remaining(secs));
                        }
                        ui.label(
                            egui::RichText::new(right.join(" · "))
                                .size(13.0)
                                .color(t::sub()),
                        );
                    });
                });

                // 步骤和刚下载的文件。
                if !bench {
                    ui.add_space(14.0);
                    let card_resp = egui::Frame::new()
                        .fill(t::surface())
                        .stroke(egui::Stroke::new(1.0, t::hairline()))
                        .corner_radius(motion::R_CARD)
                        .inner_margin(egui::Margin::symmetric(18, 14))
                        .show(ui, |ui| {
                            let inner_w = width - 36.0;
                            ui.set_width(inner_w);
                            let two_columns = inner_w >= 480.0;
                            let column = if two_columns {
                                (inner_w - 28.0) / 2.0
                            } else {
                                inner_w
                            };
                            let rows = if compact_h { 4 } else { 6 };
                            let steps = |ui: &mut egui::Ui| {
                                ui.set_width(column);
                                ui.label(
                                    egui::RichText::new("步骤")
                                        .size(13.0)
                                        .family(bold_family())
                                        .color(t::sub()),
                                );
                                ui.add_space(6.0);
                                let skip = activity.steps.len().saturating_sub(rows);
                                if skip > 0 {
                                    ui.label(
                                        egui::RichText::new(format!("…前面还有 {skip} 步"))
                                            .size(12.0)
                                            .color(t::dim()),
                                    );
                                }
                                ui.spacing_mut().item_spacing.y = 3.0;
                                for step in activity.steps.iter().skip(skip) {
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().interact_size.y = 20.0;
                                        let (glyph, color) = match step.took {
                                            Some(_) => ("✓", t::ok()),
                                            None => ("•", t::accent()),
                                        };
                                        ui.label(
                                            egui::RichText::new(glyph).size(12.0).color(color),
                                        );
                                        ui.label(egui::RichText::new(&step.name).size(13.0).color(
                                            if step.took.is_some() {
                                                t::sub()
                                            } else {
                                                t::ink()
                                            },
                                        ));
                                        let right = match step.took {
                                            Some(d) => Some((took(d), t::dim())),
                                            None => step.detail().map(|d| (d, t::sub())),
                                        };
                                        if let Some((text, color)) = right {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        egui::RichText::new(text)
                                                            .size(12.0)
                                                            .color(color),
                                                    );
                                                },
                                            );
                                        }
                                    });
                                }
                            };
                            let files = |ui: &mut egui::Ui| {
                                ui.set_width(column);
                                ui.horizontal(|ui| {
                                    ui.label(
                                        egui::RichText::new("刚下载")
                                            .size(13.0)
                                            .family(bold_family())
                                            .color(t::sub()),
                                    );
                                    if let Some(source) = activity.source_label() {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    egui::RichText::new(format!("来自 {source}"))
                                                        .size(12.0)
                                                        .color(t::dim()),
                                                )
                                                .on_hover_text(
                                                    activity.source.as_deref().unwrap_or(""),
                                                );
                                            },
                                        );
                                    }
                                });
                                ui.add_space(6.0);
                                if activity.recent.is_empty() {
                                    ui.label(
                                        egui::RichText::new("正在校验本地文件")
                                            .size(12.5)
                                            .color(t::dim()),
                                    );
                                }
                                let font = egui::FontId::proportional(12.5);
                                for (index, name) in
                                    activity.recent.iter().take(rows + 1).enumerate()
                                {
                                    let fade = 1.0 - index as f32 * 0.13;
                                    let color =
                                        motion::mix(t::dim(), t::ink(), fade.clamp(0.0, 1.0) * 0.8);
                                    let shown = elide_middle(ui, name, &font, column - 4.0);
                                    ui.label(
                                        egui::RichText::new(shown).font(font.clone()).color(color),
                                    )
                                    .on_hover_text(name);
                                }
                            };
                            if two_columns {
                                ui.horizontal_top(|ui| {
                                    ui.vertical(steps);
                                    ui.add_space(24.0);
                                    ui.vertical(files);
                                });
                            } else {
                                ui.vertical(steps);
                                ui.add_space(10.0);
                                ui.vertical(files);
                            }
                        })
                        .response;
                    motion::rim_top(ui.painter(), card_resp.rect, motion::R_CARD);
                }

                ui.add_space(if compact_h { 12.0 } else { 18.0 });
                ui.vertical_centered(|ui| {
                    let label = match (self.cancel_requested, bench) {
                        (true, _) => "正在取消…",
                        (false, true) => "停止测试",
                        (false, false) => "取消",
                    };
                    if motion::secondary_sized(ui, label, !self.cancel_requested, 96.0, 34.0, 13.0)
                        .clicked()
                    {
                        cancel_clicked = true;
                    }
                    ui.add_space(4.0);
                    ui.label(
                        egui::RichText::new(if bench {
                            "随时可停止，不影响已有配置"
                        } else {
                            "取消后保留已下载文件"
                        })
                        .size(13.0)
                        .color(t::dim()),
                    );
                });
            });
        });
        if cancel_clicked {
            self.cancel_requested = true;
            cancel::cancel();
        }
    }
}
