//! 回档区块：地图和启动器的一样，动手时开着服就先停、完了再开。

use crate::app::App;
use crate::ui::*;
use nailong_core::server::world::{self, Operation};
use nailong_core::snapshots::{self, Snapshot};
use nailong_kit::chunkmap::MapView;

pub struct Chunks {
    snapshot: String,
    at: u64,
    view: MapView,
    error: Option<String>,
    request: u64,
}

impl App {
    pub fn open_chunks(&mut self, snapshot: &Snapshot) {
        let dims = snapshots::dimensions(snapshot);
        if dims.is_empty() {
            self.error = Some("这份快照里没有区块".into());
            return;
        }
        self.chunks = Some(Chunks {
            snapshot: snapshot.id.clone(),
            at: snapshot.created_at,
            view: MapView::new(dims),
            error: None,
            request: 0,
        });
        self.load_chunks();
    }

    fn load_chunks(&mut self) {
        let Some(server) = self.server().cloned() else {
            return;
        };
        let site = world::site(&self.data, &server);
        let sel_gen = self.selection_gen;
        let Some(dialog) = &mut self.chunks else {
            return;
        };
        dialog.view.map = None;
        dialog.view.loading = true;
        dialog.error = None;
        dialog.request += 1;
        let (request, id, dim, server_id) = (
            dialog.request,
            dialog.snapshot.clone(),
            dialog.view.dim_dir(),
            server.id.clone(),
        );
        let same = id.clone();
        self.run(
            move || snapshots::chunk_map_site(&site, &id, &dim),
            move |app, result| {
                if app.selection_gen != sel_gen || app.selected.as_ref() != Some(&server_id) {
                    return;
                }
                let Some(dialog) = &mut app.chunks else {
                    return;
                };
                if dialog.request != request || dialog.snapshot != same {
                    return;
                }
                dialog.view.loading = false;
                match result {
                    Ok(map) => dialog.view.set_map(map),
                    Err(e) => dialog.error = Some(e.to_string()),
                }
            },
        );
    }

    pub fn chunks_dialog(&mut self, ctx: &egui::Context) {
        let up = self.is_up();
        let online = self.current_status().players.len();
        let busy = self.task.is_some();
        let Some(dialog) = &mut self.chunks else {
            return;
        };
        let mut reload = false;
        let mut start = false;
        let mut close = false;
        let ((), dismissed) = nailong_kit::widgets::dialog(ctx, "chunks", 620.0, |ui| {
            dialog_title(ui, "回档区块", &format!("{}的快照", human_age(dialog.at)));
            ui.add_space(12.0);
            reload = dialog.view.show(ui, true);
            if up {
                ui.add_space(8.0);
                let text = if online > 0 {
                    format!("会先停服，{online} 人断开，完了自动再开")
                } else {
                    "会先停服，完了自动再开".into()
                };
                ui.label(egui::RichText::new(text).size(13.0).color(t::warn()));
            }
            if let Some(error) = &dialog.error {
                ui.add_space(8.0);
                ui.label(egui::RichText::new(error).size(13.0).color(t::danger()));
            }
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let (changed, added) = dialog.view.counts();
                let label = format!("回档 {} 个区块", changed + added);
                let ready = dialog.view.ready() && changed + added > 0 && !busy;
                start = motion::primary_sized(ui, &label, ready, 140.0, 34.0, 13.0);
                close = motion::secondary_sized(ui, "取消", true, 72.0, 34.0, 13.0).clicked();
            });
        });
        if start && let Some(area) = dialog.view.picked() {
            let operation = Operation::Chunks {
                id: dialog.snapshot.clone(),
                dim: area.dim.clone(),
                min: area.min,
                max: area.max,
            };
            self.chunks = None;
            self.perform(operation);
        } else if close || dismissed {
            self.chunks = None;
        } else if reload {
            self.load_chunks();
        }
    }
}
