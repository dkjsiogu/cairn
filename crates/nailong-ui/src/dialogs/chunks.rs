//! 回档区块：只把世界里的一片区块换回某份快照的样子，别的地方不动。
//!
//! 地图上标出快照之后改过的区块，拖动框选，确认后换回去。动手前自动快照一份当前世界，
//! 回档错了从那份再回档回来。

use crate::prelude::*;
use nailong_core::snapshots::{ChunkMap, ChunkRestore};
use nailong_kit::chunkmap::MapView;

pub(crate) struct ChunkRollback {
    game_dir: PathBuf,
    row_id: String,
    world: String,
    snapshot_id: String,
    snapshot_at: u64,
    view: MapView,
    map_rx: Option<mpsc::Receiver<Result<ChunkMap, String>>>,
    rx: Option<mpsc::Receiver<Result<ChunkRestore, String>>>,
    error: Option<String>,
}

impl ChunkRollback {
    pub(crate) fn is_busy(&self) -> bool {
        self.rx.is_some()
    }
}

impl App {
    pub(crate) fn open_chunk_rollback(&mut self, world: &str, snapshot: &snapshots::Snapshot) {
        let Some(row) = self.worlds.row.as_ref() else {
            return;
        };
        let dims = snapshots::dimensions(snapshot);
        if dims.is_empty() {
            self.worlds.error = Some("这份快照里没有区块".into());
            return;
        }
        let mut dialog = ChunkRollback {
            game_dir: row.game_dir.clone(),
            row_id: row.id.clone(),
            world: world.to_string(),
            snapshot_id: snapshot.id.clone(),
            snapshot_at: snapshot.created_at,
            view: MapView::new(dims),
            map_rx: None,
            rx: None,
            error: None,
        };
        load_map(&mut dialog, &self.ctx);
        self.chunks = Some(dialog);
    }

    /// 调试：等地图读完后框选改动最集中的一片（无头截图用）。
    #[cfg(debug_assertions)]
    pub(crate) fn debug_pick_chunks(&mut self) {
        if let Some(dialog) = &mut self.chunks
            && let Some(rx) = dialog.map_rx.take()
            && let Ok(Ok(map)) = rx.recv()
        {
            let (x, z) = map.focus;
            dialog.view.set_map(map);
            dialog.view.selection = Some(((x - 6, z - 6), (x - 2, z - 2)));
        }
    }

    pub(crate) fn poll_chunk_rollback(&mut self) {
        let Some(dialog) = &mut self.chunks else {
            return;
        };
        if let Some(rx) = &dialog.map_rx
            && let Ok(result) = rx.try_recv()
        {
            dialog.map_rx = None;
            match result {
                Ok(map) => dialog.view.set_map(map),
                Err(e) => {
                    dialog.view.loading = false;
                    dialog.error = Some(e);
                }
            }
        }
        let Some(rx) = &dialog.rx else {
            return;
        };
        let Ok(result) = rx.try_recv() else {
            return;
        };
        dialog.rx = None;
        match result {
            Ok(done) => {
                self.chunks = None;
                self.worlds.error = None;
                self.worlds.notice = Some(if done.chunks == 0 {
                    "选中的区块和快照一样，没有改动".into()
                } else {
                    format!("已回档 {} 个区块", done.chunks)
                });
                self.reload_saves();
            }
            Err(e) => dialog.error = Some(e),
        }
    }

    pub(crate) fn chunk_rollback_overlay(&mut self, ctx: &egui::Context) {
        let Some(row_id) = self.chunks.as_ref().map(|d| d.row_id.clone()) else {
            return;
        };
        let blocked = self.write_block(Some(&row_id));
        let profile = self
            .row(&row_id)
            .map(|r| r.profile.clone())
            .unwrap_or_else(|| row_id.clone());
        let Some(dialog) = &mut self.chunks else {
            return;
        };
        let working = dialog.rx.is_some();
        if working || dialog.map_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let mut close = false;
        let mut start = false;
        let mut reload = false;
        let ((), dismissed) = crate::widgets::dialog(ctx, "chunks", 620.0, |ui| {
            dialog_title(
                ui,
                "回档区块",
                &format!("{} · {}的快照", dialog.world, human_age(dialog.snapshot_at)),
            );
            ui.add_space(12.0);
            reload = dialog.view.show(ui, !working);
            let ready_to_go = dialog.view.ready();
            if let Some(reason) = blocked {
                ui.add_space(8.0);
                ui.label(egui::RichText::new(reason).size(13.0).color(t::warn()));
            }
            if let Some(error) = &dialog.error {
                ui.add_space(8.0);
                ui.label(egui::RichText::new(error).size(13.0).color(t::danger()));
            }
            ui.add_space(16.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let label = if working {
                    "正在回档…".to_string()
                } else {
                    {
                        let (changed, added) = dialog.view.counts();
                        format!("回档 {} 个区块", changed + added)
                    }
                };
                let ready = ready_to_go && blocked.is_none() && !working;
                if motion::primary_sized(ui, &label, ready, 140.0, 34.0, 13.0) {
                    start = true;
                }
                if motion::secondary_sized(ui, "取消", !working, 72.0, 34.0, 13.0).clicked() {
                    close = true;
                }
            });
        });
        if (dismissed || close) && !working {
            self.chunks = None;
            return;
        }
        if reload {
            load_map(dialog, ctx);
        }
        if start && let Some(area) = dialog.view.picked() {
            let (dir, world, id) = (
                dialog.game_dir.clone(),
                dialog.world.clone(),
                dialog.snapshot_id.clone(),
            );
            let lease = match launch::acquire_row_write_leases(&self.root, &profile, &dir) {
                Ok(Some(guard)) => guard,
                Ok(None) => {
                    dialog.error = Some("游戏正在使用这个版本，退出游戏后再回档区块".into());
                    return;
                }
                Err(e) => {
                    dialog.error = Some(format!("无法锁定版本目录：{e}"));
                    return;
                }
            };
            let (tx, rx) = mpsc::channel();
            dialog.rx = Some(rx);
            dialog.error = None;
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let _lease = lease;
                let result =
                    snapshots::restore_chunks(&dir, &world, &id, &area).map_err(|e| e.to_string());
                let _ = tx.send(result);
                ctx.request_repaint();
            });
        }
    }
}

fn load_map(dialog: &mut ChunkRollback, ctx: &egui::Context) {
    let (tx, rx) = mpsc::channel();
    dialog.view.map = None;
    dialog.view.loading = true;
    dialog.map_rx = Some(rx);
    dialog.error = None;
    let (dir, world, id, dim) = (
        dialog.game_dir.clone(),
        dialog.world.clone(),
        dialog.snapshot_id.clone(),
        dialog.view.dim_dir(),
    );
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let result = snapshots::chunk_map(&dir, &world, &id, &dim).map_err(|e| e.to_string());
        let _ = tx.send(result);
        ctx.request_repaint();
    });
}
