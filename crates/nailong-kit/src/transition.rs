//! 双页合成转场引擎：彻底消除界面切换时的“跳一下”。
//!
//! 核心原理：
//! - 常规即时模式 UI 在切换页面那 1 帧，旧页面瞬间消失、新页面凭空出现，人眼会看到一次生硬闪断。
//! - 本模块直接在 `egui::Context::graphics` 的 `PaintList` 上抓取上一帧已画好的矢量图形快照
//!   （`TextShape` 只共享 `Arc<Galley>`，平移与透明度调节零深拷贝、零堆分配）：
//!   1. **页面与子区域切换（`run_region`）**：旧画面留在屏幕上继续向反方向柔和滑出并淡出，
//!      同时新画面在最终布局矩形内原位排版（零布局抖动、零重排）后，在绘制层向语义方向同步滑入并淡入；
//!      第 0 帧（`t = 0`）旧画面 100% 原位、新画面 0% 透明，与切换前完全连续，数学上消除跳变。
//!   2. **弹窗开合（`modal_enter` / `finish_modal` / `paint_closing_modals`）**：
//!      不仅打开时对整个弹窗框架（含外框底色、边框、投影与全部内容）统一淡入上浮，
//!      关闭时也会自动用最后一帧快照柔和淡出回落，按 `Esc` 不再生硬消失。
//! - 过渡期间自动跟随屏幕原生刷新率（60/120/144/240Hz），结束后立即停止请求重绘（空闲 CPU 仍为 0%）；
//!   开启「减少动效」时所有过渡直接零延迟到位。

use crate::prelude::*;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

/// 区域快照与进行中的双页合成转场。
#[derive(Clone)]
struct RegionMem {
    last_frame: u64,
    last_key: u64,
    last_shapes: Arc<Vec<egui::epaint::ClippedShape>>,
    last_rect: egui::Rect,
    active: Option<ActiveRegion>,
}

#[derive(Clone)]
struct ActiveRegion {
    outgoing: Arc<Vec<egui::epaint::ClippedShape>>,
    started_at: f64,
    duration: f64,
    dir: egui::Vec2,
    enter_dist: f32,
    exit_dist: f32,
}

/// 弹窗开合配置与规格。
#[derive(Clone, Copy)]
pub struct Spec {
    pub duration: f64,
    pub enter_dist: f32,
    pub exit_dist: f32,
}

impl Spec {
    /// 一级侧栏切页（纵向耦合滑行，柔和从容）。
    pub const PAGE_VERTICAL: Self = Self {
        duration: 0.22,
        enter_dist: 18.0,
        exit_dist: 11.0,
    };

    /// 模块内钻取与返回（如 版本↔安装、已安装↔发现↔详情，横向推拉）。
    pub const PAGE_HORIZONTAL: Self = Self {
        duration: 0.23,
        enter_dist: 24.0,
        exit_dist: 14.0,
    };

    /// 页内右侧详情或子分栏切换（轻巧柔和，不喧宾夺主）。
    pub const SUB_PANE: Self = Self {
        duration: 0.18,
        enter_dist: 11.0,
        exit_dist: 7.0,
    };

    /// 页内横向子标签切换（Mod/资源包/光影、截图总览/时间/地点/人物）。
    pub const SUB_TAB: Self = Self {
        duration: 0.19,
        enter_dist: 14.0,
        exit_dist: 8.0,
    };
}

/// 在给定 `stage_rect` 内运行一次双页合成转场区域。
///
/// - `key`：当前内容标识；变化时自动用上一帧图形作为退出层，与本帧新内容同步交叉淡入滑行。
/// - `dir_spec`：根据 `(old_key, new_key)` 返回 `(滑动方向单位向量, Spec)`。
/// - 首次出现或父页面刚切入时自动跳过子转场，绝不与外层切页叠加重影。
pub fn run_region<F>(
    ui: &mut egui::Ui,
    id: egui::Id,
    key: u64,
    stage_rect: egui::Rect,
    dir_spec: impl FnOnce(u64, u64) -> (egui::Vec2, Spec),
    render: F,
) where
    F: FnOnce(&mut egui::Ui),
{
    let ctx = ui.ctx().clone();
    let layer_id = ui.layer_id();
    let now = ctx.input(|i| i.time);
    let frame = ctx.cumulative_frame_nr();
    let key_hash = key;

    let mut mem = ctx.data(|d| d.get_temp::<RegionMem>(id));
    let just_appeared = match &mem {
        Some(m) => frame > m.last_frame.saturating_add(2),
        None => true,
    };

    if just_appeared || motion::reduced() {
        if let Some(m) = &mut mem {
            m.active = None;
        }
    } else if let Some(m) = &mut mem
        && m.last_key != key_hash
    {
        let size_stable = (m.last_rect.size() - stage_rect.size()).length() < 48.0;
        if size_stable && !m.last_shapes.is_empty() {
            let (dir, spec) = dir_spec(m.last_key, key_hash);
            m.active = Some(ActiveRegion {
                outgoing: Arc::clone(&m.last_shapes),
                started_at: now,
                duration: spec.duration,
                dir,
                enter_dist: spec.enter_dist,
                exit_dist: spec.exit_dist,
            });
        } else {
            m.active = None;
        }
    }

    // 计算当前转场帧参数；已结束则立即清掉并停止重绘。
    let active_params = mem.as_mut().and_then(|m| {
        let tr = m.active.as_ref()?;
        let raw_t = ((now - tr.started_at) / tr.duration) as f32;
        if raw_t >= 1.0 || motion::reduced() {
            m.active = None;
            None
        } else {
            let t = raw_t.clamp(0.0, 1.0);
            ctx.request_repaint();
            let enter_pos = motion::ease_out_quart(t);
            let exit_pos = motion::ease_out_quart(t);
            let enter_offset = tr.dir * (tr.enter_dist * (1.0 - enter_pos));
            let exit_offset = -tr.dir * (tr.exit_dist * exit_pos);
            // 错峰交叉淡变（Shared-Axis）：旧页在前 40% 迅速清空，新页从 6% 柔和显现到 72% 满透，
            // 避免两页文字大面积重影打架，同时保持全程亮度连贯无黑屏闪断。
            let exit_alpha = 1.0 - motion::ease_in_out_cubic((t / 0.40).clamp(0.0, 1.0));
            let enter_alpha = motion::ease_out_quart(((t - 0.06) / 0.66).clamp(0.0, 1.0));
            Some((
                Arc::clone(&tr.outgoing),
                exit_offset,
                exit_alpha,
                enter_offset,
                enter_alpha,
            ))
        }
    });

    // 1) 记录整个舞台（含退出层 + 新进入层）起点，保证急速连点切页时快照保留完整可见合成画面。
    let stage_start = ctx.graphics(|g| g.get(layer_id).map_or(0, |l| l.next_idx().0));
    if let Some((ref outgoing, exit_offset, exit_alpha, _, _)) = active_params
        && exit_alpha > 0.005
    {
        ctx.graphics_mut(|g| {
            let list = g.entry(layer_id);
            for orig in outgoing.iter() {
                let clipped = orig.clip_rect.translate(exit_offset).intersect(stage_rect);
                if clipped.is_positive() {
                    let mut shape = orig.shape.clone();
                    translate_shape_fast(&mut shape, exit_offset);
                    fade_shape_fast(&mut shape, exit_alpha);
                    list.add(clipped, shape);
                }
            }
        });
    }

    // 2) 新页面始终在最终的 stage_rect 原位排版，并按 `key` 隔离自动控件 ID 命名空间：
    //    彻底消灭切换首帧（frame 0）因复用旧页面同序 ID 而导致的点击穿透！
    let enter_start = ctx.graphics(|g| g.get(layer_id).map_or(0, |l| l.next_idx().0));
    ui.push_id(key_hash, |ui| render(ui));
    let enter_end = ctx.graphics(|g| g.get(layer_id).map_or(0, |l| l.next_idx().0));

    // 3) 若处于转场中，对刚画出的新页面图形原地施加滑入偏移与统一淡入。
    if let Some((_, _, _, enter_offset, enter_alpha)) = active_params {
        ctx.graphics_mut(|g| {
            if let Some(list) = g.get_mut(layer_id) {
                for i in enter_start..enter_end {
                    list.mutate_shape(egui::layers::ShapeIdx(i), |cs| {
                        cs.clip_rect = cs.clip_rect.translate(enter_offset).intersect(stage_rect);
                        if enter_alpha <= 0.004 || !cs.clip_rect.is_positive() {
                            cs.shape = egui::Shape::Noop;
                        } else {
                            translate_shape_fast(&mut cs.shape, enter_offset);
                            fade_shape_fast(&mut cs.shape, enter_alpha);
                        }
                    });
                }
            }
        });
    }

    // 仅在新页面仍半透明（enter_alpha < 0.55）时拦截点击，绝不阻断滚轮与拖拽，也不误闪手形光标。
    if active_params
        .as_ref()
        .is_some_and(|(_, _, _, _, enter_alpha)| *enter_alpha < 0.55)
    {
        let block = ui.interact(
            stage_rect,
            id.with("transition_input_block"),
            egui::Sense::click(),
        );
        motion::mark_no_pointer_cursor(&ctx, block.id);
    }

    // 4) 记录当前可见的完整合成画面快照：转场中从 stage_start 到 enter_end，避免急速连点丢掉退出层。
    let snap_from = if active_params.is_some() {
        stage_start
    } else {
        enter_start
    };
    let next_shapes = {
        let captured = ctx.graphics(|g| {
            g.get(layer_id)
                .map(|list| {
                    list.all_entries()
                        .skip(snap_from)
                        .take(enter_end.saturating_sub(snap_from))
                        .cloned()
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default()
        });
        Arc::new(captured)
    };

    let active_keep = mem.and_then(|m| m.active);
    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            RegionMem {
                last_frame: frame,
                last_key: key_hash,
                last_shapes: next_shapes,
                last_rect: stage_rect,
                active: active_keep,
            },
        );
    });
}

// ============================================================================
// 弹窗开合统一转场（打开淡入上浮 + 关闭平滑淡出回落）
// ============================================================================

#[derive(Clone)]
struct ModalEntry {
    last_frame: u64,
    opened_at: f64,
    opened_from: f32,
    opened_from_slide: f32,
    closing_at: Option<f64>,
    closing_from_alpha: f32,
    closing_from_slide: f32,
    last_alpha: f32,
    last_slide: f32,
    veil_scale: f32,
    shapes: Arc<Vec<egui::epaint::ClippedShape>>,
}

const MODAL_OPEN_DURATION: f64 = 0.18;
const MODAL_CLOSE_DURATION: f64 = 0.15;
const MODAL_OPEN_SLIDE: f32 = 9.0;
const MODAL_CLOSE_SLIDE: f32 = 6.0;

#[derive(Clone, Default)]
struct ModalRegistry {
    entries: HashMap<egui::Id, ModalEntry>,
}

fn modal_registry_id() -> egui::Id {
    egui::Id::unique("cairn_modal_transition_registry")
}

/// 获取弹窗打开进度（0..=1，用于设定遮罩透明度）。
/// 无论打开中途关闭还是关闭中途重开，均从当前真实 `(last_alpha, last_slide)` 连续衔接，零跳变。
pub fn modal_enter(ctx: &egui::Context, modal_id: egui::Id) -> f32 {
    if motion::reduced() {
        return 1.0;
    }
    let frame = ctx.cumulative_frame_nr();
    let now = ctx.input(|i| i.time);
    let mut reg = ctx
        .data(|d| d.get_temp::<ModalRegistry>(modal_registry_id()))
        .unwrap_or_default();
    let (opened_at, opened_from, opened_from_slide) = match reg.entries.get(&modal_id) {
        Some(entry)
            if entry.closing_at.is_none() && frame <= entry.last_frame.saturating_add(2) =>
        {
            (entry.opened_at, entry.opened_from, entry.opened_from_slide)
        }
        Some(entry) if entry.closing_at.is_some() => {
            let closing_at = entry.closing_at.unwrap_or(now);
            let close_raw = (((now - closing_at) / MODAL_CLOSE_DURATION) as f32).clamp(0.0, 1.0);
            let eased = motion::ease_out_quart(close_raw);
            let cur_alpha = (entry.closing_from_alpha * (1.0 - eased)).clamp(0.0, 1.0);
            let cur_slide = entry.closing_from_slide + eased * MODAL_CLOSE_SLIDE;
            (now, cur_alpha, cur_slide)
        }
        _ => (now, 0.0, MODAL_OPEN_SLIDE),
    };
    let raw = (((now - opened_at) / MODAL_OPEN_DURATION) as f32).clamp(0.0, 1.0);
    let eased = motion::ease_out_quart(raw);
    let alpha = egui::lerp(opened_from..=1.0, eased).clamp(0.0, 1.0);
    let slide = egui::lerp(opened_from_slide..=0.0, eased);
    let entry = reg.entries.entry(modal_id).or_insert_with(|| ModalEntry {
        last_frame: frame,
        opened_at,
        opened_from,
        opened_from_slide,
        closing_at: None,
        closing_from_alpha: alpha,
        closing_from_slide: slide,
        last_alpha: alpha,
        last_slide: slide,
        veil_scale: 1.0,
        shapes: Arc::new(Vec::new()),
    });
    entry.opened_at = opened_at;
    entry.opened_from = opened_from;
    entry.opened_from_slide = opened_from_slide;
    entry.closing_at = None;
    entry.last_frame = frame;
    entry.last_alpha = alpha;
    entry.last_slide = slide;
    ctx.data_mut(|d| d.insert_temp(modal_registry_id(), reg));

    if raw < 1.0 {
        ctx.request_repaint();
    }
    alpha
}

/// 在 `egui::Modal::show`（或 `egui::Area::show`）之后调用：
/// - 保存未淡化前的卡片图形快照，供关闭时平滑淡出；
/// - 打开阶段对整张弹窗卡片（含外框、细边、投影和全部子控件）统一施加柔和上浮与淡入。
///
/// `has_backdrop`: `egui::Modal` 传 `true`（跳过索引 0 的全屏遮罩矩形），`egui::Area` 浮层传 `false`。
pub fn finish_modal(
    ctx: &egui::Context,
    modal_id: egui::Id,
    layer_id: egui::LayerId,
    enter: f32,
    veil_scale: f32,
    has_backdrop: bool,
) {
    if motion::reduced() {
        return;
    }
    let skip = usize::from(has_backdrop);
    let snapshot: Vec<egui::epaint::ClippedShape> = ctx.graphics(|g| {
        g.get(layer_id)
            .map(|list| list.all_entries().skip(skip).cloned().collect())
            .unwrap_or_default()
    });
    let frame = ctx.cumulative_frame_nr();
    let mut reg = ctx
        .data(|d| d.get_temp::<ModalRegistry>(modal_registry_id()))
        .unwrap_or_default();
    let mut slide_y = (1.0 - enter) * MODAL_OPEN_SLIDE;
    if let Some(entry) = reg.entries.get_mut(&modal_id) {
        entry.last_frame = frame;
        entry.veil_scale = if has_backdrop { veil_scale } else { 0.0 };
        if !snapshot.is_empty() {
            entry.shapes = Arc::new(snapshot);
        }
        let span = 1.0 - entry.opened_from;
        let t = if span > 0.001 {
            ((enter - entry.opened_from) / span).clamp(0.0, 1.0)
        } else {
            1.0
        };
        slide_y = egui::lerp(entry.opened_from_slide..=0.0, t);
        entry.last_alpha = enter;
        entry.last_slide = slide_y;
    }
    ctx.data_mut(|d| d.insert_temp(modal_registry_id(), reg));

    if enter < 0.999 || slide_y.abs() > 0.05 {
        let slide = egui::vec2(0.0, slide_y);
        ctx.graphics_mut(|g| {
            if let Some(list) = g.get_mut(layer_id) {
                let end = list.next_idx().0;
                for i in skip..end {
                    list.mutate_shape(egui::layers::ShapeIdx(i), |cs| {
                        cs.clip_rect = cs.clip_rect.translate(slide);
                        if enter <= 0.004 {
                            cs.shape = egui::Shape::Noop;
                        } else {
                            translate_shape_fast(&mut cs.shape, slide);
                            fade_shape_fast(&mut cs.shape, enter);
                        }
                    });
                }
            }
        });
    }
}

/// 每帧在全部弹窗绘制完毕后调用一次：自动为刚关闭的弹窗播放 150ms 柔和淡出回落动效。
pub fn paint_closing_modals(ctx: &egui::Context) {
    if motion::reduced() {
        return;
    }
    let mut reg = ctx
        .data(|d| d.get_temp::<ModalRegistry>(modal_registry_id()))
        .unwrap_or_default();
    if reg.entries.is_empty() {
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    let now = ctx.input(|i| i.time);
    let screen = ctx.content_rect();
    let ghost_layer = egui::LayerId::new(
        egui::Order::Foreground,
        egui::Id::unique("cairn_modal_closing_ghost"),
    );

    let mut remove = Vec::new();
    let mut need_repaint = false;

    for (&id, entry) in &mut reg.entries {
        if entry.last_frame == frame {
            continue;
        }
        // 刚刚关闭：冻结上一帧真实可见的 (last_alpha, last_slide)，中途按 Esc 绝不跳回 1.0。
        let closing_at = match entry.closing_at {
            Some(at) => at,
            None if frame <= entry.last_frame.saturating_add(2) && !entry.shapes.is_empty() => {
                entry.closing_from_alpha = entry.last_alpha.clamp(0.0, 1.0);
                entry.closing_from_slide = entry.last_slide;
                entry.closing_at = Some(now);
                now
            }
            None => {
                remove.push(id);
                continue;
            }
        };
        let raw = ((now - closing_at) / MODAL_CLOSE_DURATION) as f32;
        if raw >= 1.0 {
            remove.push(id);
            continue;
        }
        need_repaint = true;
        let eased = motion::ease_out_quart(raw.clamp(0.0, 1.0));
        let alpha = (entry.closing_from_alpha * (1.0 - eased)).clamp(0.0, 1.0);
        let slide_y = entry.closing_from_slide + eased * MODAL_CLOSE_SLIDE;
        entry.last_alpha = alpha;
        entry.last_slide = slide_y;
        let slide = egui::vec2(0.0, slide_y);

        ctx.graphics_mut(|g| {
            let list = g.entry(ghost_layer);
            if entry.veil_scale > 0.0 && alpha > 0.005 {
                list.add(
                    screen,
                    egui::Shape::rect_filled(screen, 0.0, t::veil(entry.veil_scale * alpha)),
                );
            }
            if alpha > 0.005 {
                for orig in entry.shapes.iter() {
                    let clipped = orig.clip_rect.translate(slide).intersect(screen);
                    if clipped.is_positive() {
                        let mut shape = orig.shape.clone();
                        translate_shape_fast(&mut shape, slide);
                        fade_shape_fast(&mut shape, alpha);
                        list.add(clipped, shape);
                    }
                }
            }
        });
    }

    for id in remove {
        reg.entries.remove(&id);
    }
    if need_repaint {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(modal_registry_id(), reg));
}

// ============================================================================
// 全屏深浅主题平滑交融（Dark ↔ Light 零闪断亮度柔化过渡）
// ============================================================================

#[derive(Clone, Copy, Default)]
struct ThemeDissolve {
    old_bg: egui::Color32,
    peak_alpha: f32,
    started_at: f64,
    duration: f64,
}

fn theme_dissolve_id() -> egui::Id {
    egui::Id::unique("cairn_theme_dissolve")
}

fn theme_dissolve_layer() -> egui::LayerId {
    egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("cairn_theme_dissolve_layer"),
    )
}

/// 切换深浅外观时启动 220ms 哑光亮度交融：按人眼亮度曲线设定起始不透明度
/// （深→浅 0.85 单调提亮防闪白；浅→深 0.55 单调沉降防泛白），绝不触碰跨主题字体图集。
pub fn begin_theme_dissolve(ctx: &egui::Context, old_bg: egui::Color32) {
    if motion::reduced() {
        return;
    }
    let now = ctx.input(|i| i.time);
    let old_is_light = old_bg.r() > 128;
    ctx.data_mut(|d| {
        d.insert_temp(
            theme_dissolve_id(),
            ThemeDissolve {
                old_bg,
                peak_alpha: if old_is_light { 0.55 } else { 0.85 },
                started_at: now,
                duration: 0.22,
            },
        );
    });
    ctx.request_repaint();
}

/// 每帧收尾时绘制深浅主题亮度交融层；220ms 后自动清除并停止重绘（空闲 CPU 为 0%）。
pub fn paint_theme_dissolve(ctx: &egui::Context) {
    let Some(tr) = ctx.data(|d| d.get_temp::<ThemeDissolve>(theme_dissolve_id())) else {
        return;
    };
    let now = ctx.input(|i| i.time);
    let raw = ((now - tr.started_at) / tr.duration) as f32;
    if raw >= 1.0 || motion::reduced() {
        ctx.data_mut(|d| d.remove_temp::<ThemeDissolve>(theme_dissolve_id()));
        return;
    }
    ctx.request_repaint();
    let alpha =
        ((1.0 - motion::ease_out_cubic(raw.clamp(0.0, 1.0))) * tr.peak_alpha).clamp(0.0, 1.0);
    if alpha <= 0.005 {
        return;
    }
    let screen = ctx.content_rect();
    let painter = ctx.layer_painter(theme_dissolve_layer());
    painter.rect_filled(screen, 0.0, tr.old_bg.gamma_multiply(alpha));
}

// ============================================================================
// 零深拷贝图形平移与透明度调节
// ============================================================================

/// 对任意 `egui::Shape` 原地平移；文字只改 `pos`，不克隆 `Arc<Galley>`。
pub fn translate_shape_fast(shape: &mut egui::Shape, delta: egui::Vec2) {
    if delta == egui::Vec2::ZERO {
        return;
    }
    match shape {
        egui::Shape::Noop => {}
        egui::Shape::Text(text) => {
            text.pos += delta;
        }
        egui::Shape::Vec(shapes) => {
            for s in shapes {
                translate_shape_fast(s, delta);
            }
        }
        other => other.translate(delta),
    }
}

/// 对任意 `egui::Shape` 原地乘以透明度；文字直接走 GPU `opacity_factor`，零 `Galley` 深拷贝。
pub fn fade_shape_fast(shape: &mut egui::Shape, opacity: f32) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity >= 0.999 {
        return;
    }
    if opacity <= 0.004 {
        *shape = egui::Shape::Noop;
        return;
    }
    match shape {
        egui::Shape::Noop => {}
        egui::Shape::Text(text) => {
            text.opacity_factor *= opacity;
        }
        egui::Shape::Vec(shapes) => {
            for s in shapes {
                fade_shape_fast(s, opacity);
            }
        }
        other => {
            egui::epaint::shape_transform::adjust_colors(other, move |color| {
                if *color != egui::Color32::PLACEHOLDER {
                    *color = color.gamma_multiply(opacity);
                }
            });
        }
    }
}

pub fn hash_u64(value: &impl Hash) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shape_fast_helpers_cover_text_vec_rect_and_noop() {
        let ctx = egui::Context::default();
        let mut galley_opt = None;
        let mut full = ctx.run_ui(egui::RawInput::default(), |ui| {
            galley_opt = Some(ui.fonts_mut(|f| {
                f.layout_no_wrap(
                    "Cairn".to_string(),
                    egui::FontId::proportional(14.0),
                    egui::Color32::WHITE,
                )
            }));
        });
        full.textures_delta.clear();
        let galley = galley_opt.unwrap();
        let delta = egui::vec2(10.0, -5.0);

        // Noop
        let mut noop = egui::Shape::Noop;
        translate_shape_fast(&mut noop, delta);
        fade_shape_fast(&mut noop, 0.5);
        assert!(matches!(noop, egui::Shape::Noop));

        // Text
        let mut text = egui::Shape::Text(egui::epaint::TextShape::new(
            egui::pos2(2.0, 8.0),
            Arc::clone(&galley),
            egui::Color32::WHITE,
        ));
        translate_shape_fast(&mut text, delta);
        fade_shape_fast(&mut text, 0.4);
        match &text {
            egui::Shape::Text(t) => {
                assert_eq!(t.pos, egui::pos2(12.0, 3.0));
                assert!((t.opacity_factor - 0.4).abs() < 1e-4);
            }
            other => panic!("expected Text, got {other:?}"),
        }

        // Rect
        let rect_orig = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(40.0, 20.0));
        let mut rect = egui::Shape::rect_filled(rect_orig, 4.0, egui::Color32::WHITE);
        translate_shape_fast(&mut rect, delta);
        fade_shape_fast(&mut rect, 0.5);
        match &rect {
            egui::Shape::Rect(r) => {
                assert_eq!(r.rect, rect_orig.translate(delta));
                assert!(r.fill.a() < 255 && r.fill.a() > 0);
            }
            other => panic!("expected Rect, got {other:?}"),
        }

        // Vec containing Text + Rect + Noop
        let mut group = egui::Shape::Vec(vec![
            egui::Shape::Noop,
            egui::Shape::Text(egui::epaint::TextShape::new(
                egui::pos2(1.0, 1.0),
                galley,
                egui::Color32::WHITE,
            )),
            egui::Shape::rect_filled(rect_orig, 2.0, egui::Color32::WHITE),
        ]);
        translate_shape_fast(&mut group, delta);
        fade_shape_fast(&mut group, 0.5);
        match &group {
            egui::Shape::Vec(items) => {
                assert!(matches!(items[0], egui::Shape::Noop));
                match &items[1] {
                    egui::Shape::Text(t) => {
                        assert_eq!(t.pos, egui::pos2(11.0, -4.0));
                        assert!((t.opacity_factor - 0.5).abs() < 1e-4);
                    }
                    other => panic!("expected Text in Vec, got {other:?}"),
                }
                match &items[2] {
                    egui::Shape::Rect(r) => {
                        assert_eq!(r.rect, rect_orig.translate(delta));
                        assert!(r.fill.a() < 255);
                    }
                    other => panic!("expected Rect in Vec, got {other:?}"),
                }
            }
            other => panic!("expected Vec, got {other:?}"),
        }

        // 极低透明度自动收敛为 Noop。
        fade_shape_fast(&mut rect, 0.001);
        assert!(matches!(rect, egui::Shape::Noop));
    }

    #[test]
    fn reopening_closing_modal_continues_from_residual_alpha() {
        let _lock = motion::test_motion_lock();
        motion::set_reduced(false);
        let ctx = egui::Context::default();
        let modal_id = egui::Id::unique("test_modal_reopen");
        let layer_id = egui::LayerId::new(egui::Order::Foreground, modal_id);
        let rect = egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(100.0, 80.0));
        let run = |time: f64, f: &mut dyn FnMut(&egui::Context)| {
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| f(ui.ctx()));
            full.textures_delta.clear();
        };
        // 打开并稳住。
        for step in 0..=4 {
            let t = 1.0 + step as f64 * 0.06;
            run(t, &mut |ctx| {
                let enter = modal_enter(ctx, modal_id);
                ctx.layer_painter(layer_id)
                    .rect_filled(rect, 4.0, egui::Color32::WHITE);
                finish_modal(ctx, modal_id, layer_id, enter, 0.0, false);
            });
        }
        // 关闭 1 帧进入淡出。
        run(1.30, &mut |ctx| {
            paint_closing_modals(ctx);
        });
        // 淡出中途（45ms 后）立即重开：起始 alpha 必须大于 0（从残余衔接）。
        let mut reopened = 0.0;
        run(1.345, &mut |ctx| {
            reopened = modal_enter(ctx, modal_id);
        });
        assert!(reopened > 0.1 && reopened < 0.9, "reopened={reopened}");

        // 打开中途（50ms，未满 1.0）立刻关闭：closing_from_alpha 与 last_alpha 不得跳回 1.0。
        let mid_id = egui::Id::unique("test_modal_mid_close");
        let mid_layer = egui::LayerId::new(egui::Order::Foreground, mid_id);
        let mut mid_enter = 0.0;
        run(2.0, &mut |ctx| {
            mid_enter = modal_enter(ctx, mid_id);
            ctx.layer_painter(mid_layer)
                .rect_filled(rect, 4.0, egui::Color32::WHITE);
            finish_modal(ctx, mid_id, mid_layer, mid_enter, 0.0, false);
        });
        run(2.035, &mut |ctx| {
            mid_enter = modal_enter(ctx, mid_id);
            ctx.layer_painter(mid_layer)
                .rect_filled(rect, 4.0, egui::Color32::WHITE);
            finish_modal(ctx, mid_id, mid_layer, mid_enter, 0.0, false);
        });
        assert!(mid_enter > 0.1 && mid_enter < 0.95, "mid_enter={mid_enter}");
        run(2.051, &mut |ctx| {
            paint_closing_modals(ctx);
            let reg = ctx
                .data(|d| d.get_temp::<ModalRegistry>(modal_registry_id()))
                .unwrap();
            let entry = &reg.entries[&mid_id];
            assert!(
                (entry.closing_from_alpha - mid_enter).abs() < 1e-4,
                "closing jumped: from={} vs mid_enter={}",
                entry.closing_from_alpha,
                mid_enter
            );
            assert!(entry.last_alpha <= mid_enter);
        });
    }

    #[test]
    fn region_transition_blocks_stage_clicks_without_affecting_sidebar_or_scroll() {
        let _lock = motion::test_motion_lock();
        motion::set_reduced(false);
        let ctx = egui::Context::default();
        let region_id = egui::Id::unique("test_region_click_guard");
        let stage = egui::Rect::from_min_size(egui::pos2(200.0, 0.0), egui::vec2(600.0, 400.0));
        let btn_rect = egui::Rect::from_min_size(egui::pos2(240.0, 40.0), egui::vec2(120.0, 32.0));
        let sidebar_rect =
            egui::Rect::from_min_size(egui::pos2(10.0, 40.0), egui::vec2(140.0, 32.0));

        let run_frame =
            |time: f64, key: u64, events: Vec<egui::Event>| -> (bool, bool, egui::Vec2) {
                let mut stage_clicked = false;
                let mut sidebar_clicked = false;
                let mut scroll = egui::Vec2::ZERO;
                let raw = egui::RawInput {
                    time: Some(time),
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::pos2(0.0, 0.0),
                        egui::vec2(800.0, 400.0),
                    )),
                    events,
                    ..Default::default()
                };
                let mut full = ctx.run_ui(raw, |ui| {
                    sidebar_clicked = ui.put(sidebar_rect, egui::Button::new("Side")).clicked();
                    scroll = ui.input(|i| i.smooth_scroll_delta);
                    run_region(
                        ui,
                        region_id,
                        key,
                        stage,
                        |_, _| (egui::vec2(0.0, 1.0), Spec::PAGE_VERTICAL),
                        |ui| {
                            let resp = ui.allocate_rect(btn_rect, egui::Sense::click());
                            ui.painter()
                                .rect_filled(btn_rect, 4.0, egui::Color32::WHITE);
                            if key == 2 {
                                stage_clicked = resp.clicked();
                            }
                        },
                    );
                });
                full.textures_delta.clear();
                (stage_clicked, sidebar_clicked, scroll)
            };

        let click_at = |pos: egui::Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ]
        };

        // 第 0 帧渲染旧页 (key=1)。
        let _ = run_frame(1.0, 1, vec![]);
        // 切换帧 (key=2, enter_alpha=0)：点击舞台内新按钮不应触发。
        let (st0, _, _) = run_frame(1.016, 2, click_at(btn_rect.center()));
        assert!(!st0, "切换首帧舞台内按钮不得误触发点击");
        // 转场中 (enter_alpha < 0.55)：舞台点击被拦截，侧栏点击与滚轮保持畅通。
        let (st1, side1, _) = run_frame(1.032, 2, click_at(btn_rect.center()));
        assert!(!st1, "enter_alpha < 0.55 时舞台内点击应被拦截");
        assert!(!side1);
        let (_, side2, scroll) = run_frame(
            1.048,
            2,
            vec![
                egui::Event::PointerMoved(stage.center()),
                egui::Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta: egui::vec2(0.0, -32.0),
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Unknown,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerMoved(sidebar_rect.center()),
                egui::Event::PointerButton {
                    pos: sidebar_rect.center(),
                    button: egui::PointerButton::Primary,
                    pressed: true,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerButton {
                    pos: sidebar_rect.center(),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
        assert!(side2, "转场期间侧栏点击不得被拦截");
        assert!(scroll.y < 0.0, "转场期间滚轮不得被阻断: {scroll:?}");
    }
}
