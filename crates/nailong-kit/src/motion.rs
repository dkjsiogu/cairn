//! 基础控件和动效工具。
//!
//! 过渡都很短，结束后不再请求重绘，所以空闲时 CPU 是 0。

use eframe::egui;
use egui::{Color32, Rect, Sense, Shape, Stroke, pos2, vec2};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::theme as t;

/// 统一圆角刻度：基础控件 7、卡片/缩略图 10、弹窗 12。
pub const R: u8 = 7;
pub const R_CARD: u8 = 10;
pub const R_MODAL: u8 = 12;

pub fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// 丝绒减速四次曲线：起步敏捷、尾段极度轻柔贴合。
pub fn ease_out_quart(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(4)
}

/// 轻巧二次减速曲线：适合短按沉降与微状态反馈。
pub fn ease_out_quad(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t) * (1.0 - t)
}

/// 柔顺对称缓动：适合退出层透明度平滑收敛。
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) * 0.5
    }
}

const FIXED_SPRING_DT: f32 = 1.0 / 120.0;
const MAX_SPRING_STEPS: usize = 8;

#[derive(Clone, Copy)]
struct SpringRectKeyState {
    x: [f32; 4],
    v: [f32; 4],
    acc: f32,
    last_key: u64,
    last_target: [f32; 4],
    animating: bool,
    last_time: f64,
}

#[derive(Clone, Copy)]
struct Spring1DState {
    x: f32,
    v: f32,
    acc: f32,
    last_time: f64,
    /// 上一帧还在动。静止后第一帧不积分（离上次画面可能隔了很久），之后按固定微步累计器推进。
    moving: bool,
}

#[derive(Clone, Copy)]
struct PressState {
    value: f32,
    target: bool,
    from: f32,
    started_at: f64,
    duration: f64,
}

#[derive(Clone, Copy)]
struct EasedBoolState {
    value: f32,
    from: f32,
    target: bool,
    started_at: f64,
}

#[derive(Clone, Copy, Default)]
struct FocusRingState {
    last_id: Option<egui::Id>,
    focused_at: f64,
}

/// 这一帧向累计器注入的时间增量。刚从静止醒来的那一帧为 0，确保连续起步。
fn spring_elapsed(elapsed: f64, waking: bool) -> f32 {
    if waking {
        0.0
    } else {
        (elapsed.max(0.0) as f32).min(FIXED_SPRING_DT * MAX_SPRING_STEPS as f32)
    }
}

/// 键值门控临界阻尼弹簧矩形（k=350, c=37.5, ζ≈1.002）：
/// - 只有当 `key` 真正变化（用户切换到另一项）时才启动丝滑滑行；
/// - 同一项在滚动列表、窗口缩放或侧栏宽窄折叠时 1:1 紧贴目标，零拖拽残影、零多余重绘；
/// - 滑行中途若列表滚动，自动叠加滚动增量，始终在局部坐标系内平滑收敛。
pub fn spring_rect_on_key(ctx: &egui::Context, id: egui::Id, key: u64, target: Rect) -> Rect {
    let now = ctx.input(|input| input.time);
    let goal = [target.min.x, target.min.y, target.max.x, target.max.y];
    if reduced() {
        // 开启「减少动效」时顺手清零残余速度并贴齐目标，防止关闭后冒出旧动量。
        ctx.data_mut(|d| {
            d.insert_temp(
                id,
                SpringRectKeyState {
                    x: goal,
                    v: [0.0; 4],
                    acc: 0.0,
                    last_key: key,
                    last_target: goal,
                    animating: false,
                    last_time: now,
                },
            );
        });
        return target;
    }
    let Some(mut st) = ctx.data(|d| d.get_temp::<SpringRectKeyState>(id)) else {
        ctx.data_mut(|d| {
            d.insert_temp(
                id,
                SpringRectKeyState {
                    x: goal,
                    v: [0.0; 4],
                    acc: 0.0,
                    last_key: key,
                    last_target: goal,
                    animating: false,
                    last_time: now,
                },
            );
        });
        return target;
    };

    let waking = !st.animating;
    if key != st.last_key {
        let jump = (goal[0] - st.x[0]).abs().max((goal[1] - st.x[1]).abs());
        st.last_key = key;
        st.last_target = goal;
        if jump > 560.0 {
            st.x = goal;
            st.v = [0.0; 4];
            st.acc = 0.0;
            st.animating = false;
            st.last_time = now;
            ctx.data_mut(|d| d.insert_temp(id, st));
            return target;
        }
        st.animating = true;
    } else if !st.animating {
        st.x = goal;
        st.v = [0.0; 4];
        st.acc = 0.0;
        st.last_target = goal;
        st.last_time = now;
        ctx.data_mut(|d| d.insert_temp(id, st));
        return target;
    } else {
        // 滑行中途遇到滚动或布局微调，把目标位移补偿到当前位置，避免残影漂移。
        for ((x, &g), &prev) in st.x.iter_mut().zip(&goal).zip(&st.last_target) {
            let delta = g - prev;
            if delta.abs() > 0.01 {
                *x += delta;
            }
        }
        st.last_target = goal;
    }

    if waking {
        st.acc = 0.0;
    } else {
        st.acc = (st.acc + spring_elapsed(now - st.last_time, false))
            .min(FIXED_SPRING_DT * MAX_SPRING_STEPS as f32);
    }
    let stiffness = 350.0_f32;
    let damping = 37.5_f32;
    let mut steps = 0usize;
    while st.acc >= FIXED_SPRING_DT && steps < MAX_SPRING_STEPS {
        for ((x, v), &g) in st.x.iter_mut().zip(&mut st.v).zip(&goal) {
            *v += (stiffness * (g - *x) - damping * *v) * FIXED_SPRING_DT;
            *x += *v * FIXED_SPRING_DT;
        }
        st.acc -= FIXED_SPRING_DT;
        steps += 1;
    }
    let mut moving = false;
    for ((x, v), &g) in st.x.iter_mut().zip(&mut st.v).zip(&goal) {
        if (*x - g).abs() < 0.08 && v.abs() < 0.4 {
            *x = g;
            *v = 0.0;
        } else {
            moving = true;
        }
    }
    let disp = if moving && st.acc > 0.0 {
        // 240Hz 高刷帧间外插极短余量，避免每两帧跳一步的微抖。
        [
            st.x[0] + st.v[0] * st.acc,
            st.x[1] + st.v[1] * st.acc,
            st.x[2] + st.v[2] * st.acc,
            st.x[3] + st.v[3] * st.acc,
        ]
    } else {
        if !moving {
            st.acc = 0.0;
        }
        st.x
    };
    st.animating = moving;
    if moving {
        ctx.request_repaint();
    }
    st.last_time = now;
    ctx.data_mut(|d| d.insert_temp(id, st));
    Rect::from_min_max(pos2(disp[0], disp[1]), pos2(disp[2], disp[3]))
}

/// 卡片、胶囊与规格条顶部的 1px 轻高光棱线：哑光界面层级的精密微边界（无 3D 渐变）。
pub fn rim_top(painter: &egui::Painter, rect: Rect, radius: u8) {
    let inset = f32::from(radius).max(2.0);
    let x0 = rect.left() + inset;
    let x1 = rect.right() - inset;
    if x1 > x0 {
        painter.line_segment(
            [pos2(x0, rect.top() + 1.0), pos2(x1, rect.top() + 1.0)],
            Stroke::new(1.0, t::rim()),
        );
    }
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| egui::lerp(x as f32..=y as f32, t).round() as u8;
    Color32::from_rgba_premultiplied(
        ch(a.r(), b.r()),
        ch(a.g(), b.g()),
        ch(a.b(), b.b()),
        ch(a.a(), b.a()),
    )
}

/// 物理弹簧（用于状态圆环与滑动开关）；采用固定微步累计器（最多追赶 8 步），运动中才请求下一帧。
pub fn spring(ctx: &egui::Context, id: egui::Id, target: f32, stiffness: f32, damping: f32) -> f32 {
    let now = ctx.input(|input| input.time);
    if reduced() {
        // 开启「减少动效」时清零残余速度并贴齐目标。
        ctx.data_mut(|data| {
            data.insert_temp(
                id,
                Spring1DState {
                    x: target,
                    v: 0.0,
                    acc: 0.0,
                    last_time: now,
                    moving: false,
                },
            );
        });
        return target;
    }
    let mut st = ctx
        .data(|data| data.get_temp::<Spring1DState>(id))
        .unwrap_or(Spring1DState {
            x: target,
            v: 0.0,
            acc: 0.0,
            last_time: now,
            moving: false,
        });
    if !st.moving {
        st.acc = 0.0;
    } else {
        st.acc = (st.acc + spring_elapsed(now - st.last_time, false))
            .min(FIXED_SPRING_DT * MAX_SPRING_STEPS as f32);
    }
    let mut steps = 0usize;
    while st.acc >= FIXED_SPRING_DT && steps < MAX_SPRING_STEPS {
        st.v += (stiffness * (target - st.x) - damping * st.v) * FIXED_SPRING_DT;
        st.x += st.v * FIXED_SPRING_DT;
        st.acc -= FIXED_SPRING_DT;
        steps += 1;
    }
    let disp = if (st.x - target).abs() < 0.002 && st.v.abs() < 0.01 {
        st.x = target;
        st.v = 0.0;
        st.acc = 0.0;
        st.moving = false;
        target
    } else {
        st.moving = true;
        ctx.request_repaint();
        st.x + st.v * st.acc
    };
    st.last_time = now;
    ctx.data_mut(|data| data.insert_temp(id, st));
    disp
}

static REDUCED: AtomicBool = AtomicBool::new(false);

pub fn set_reduced(value: bool) {
    REDUCED.store(value, Ordering::Relaxed);
}

pub fn reduced() -> bool {
    REDUCED.load(Ordering::Relaxed)
}

/// 悬停过渡的进度（130ms `ease_out_cubic`）；减少动效时直接到位。
pub fn hover_amount(ui: &egui::Ui, id: egui::Id, hovered: bool) -> f32 {
    animate_eased(ui.ctx(), id, hovered, 0.13)
}

/// 通用连续重定目标布尔缓动（`ease_out_cubic`）：
/// 方向中途反转时从当前真实显示值平滑衔接，彻底消除快速进出时的瞬跳；
/// 稳态零重绘，`reduced()` 时直接贴齐并清状态。
pub fn animate_eased(ctx: &egui::Context, id: egui::Id, value: bool, duration: f32) -> f32 {
    let now = ctx.input(|i| i.time);
    let goal = if value { 1.0 } else { 0.0 };
    if reduced() || duration <= 0.0 {
        ctx.data_mut(|d| {
            d.insert_temp(
                id,
                EasedBoolState {
                    value: goal,
                    from: goal,
                    target: value,
                    started_at: now,
                },
            );
        });
        return goal;
    }
    let dur = f64::from(duration);
    let mut st = ctx
        .data(|d| d.get_temp::<EasedBoolState>(id))
        .unwrap_or(EasedBoolState {
            value: goal,
            from: goal,
            target: value,
            started_at: now,
        });
    // 先按旧目标推进到当前帧真实值，避免反转瞬间跳回起点。
    let old_goal = if st.target { 1.0 } else { 0.0 };
    let old_elapsed = (now - st.started_at).max(0.0);
    if old_elapsed >= dur || (st.value - old_goal).abs() <= 0.0005 {
        st.value = old_goal;
    } else {
        let t = (old_elapsed / dur) as f32;
        st.value = egui::lerp(st.from..=old_goal, ease_out_cubic(t));
    }
    if value != st.target {
        st.from = st.value;
        st.target = value;
        st.started_at = now;
    }
    if (st.value - goal).abs() <= 0.0005 {
        st.value = goal;
    } else {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(id, st));
    st.value
}

/// 双速非对称按压反馈（无同帧点击脉冲兼容入口，等价于 `press_amount_clicked(..., false)`）。
pub fn press_amount(ui: &egui::Ui, id: egui::Id, down: bool) -> f32 {
    press_amount_clicked(ui, id, down, false)
}

/// 双速非对称按压反馈：按下 55ms 敏捷沉降，松手 135ms `ease_out_cubic` 柔顺回弹。
/// 若 `down == false && clicked == true`（同帧完成按下与松手），或极短释放时 `value < 0.35`，
/// 立即注入最小克制脉冲 `0.35` 并按 `110ms` `ease_out_cubic` 柔顺回弹至 `0.0`。
pub fn press_amount_clicked(ui: &egui::Ui, id: egui::Id, down: bool, clicked: bool) -> f32 {
    let now = ui.ctx().input(|i| i.time);
    let goal = if down { 1.0 } else { 0.0 };
    if reduced() {
        ui.ctx().data_mut(|d| {
            d.insert_temp(
                id,
                PressState {
                    value: goal,
                    target: down,
                    from: goal,
                    started_at: now,
                    duration: 0.055,
                },
            );
        });
        return goal;
    }
    let mut st = ui
        .ctx()
        .data(|d| d.get_temp::<PressState>(id))
        .unwrap_or(PressState {
            value: goal,
            target: down,
            from: goal,
            started_at: now,
            duration: if down { 0.055 } else { 0.135 },
        });
    // 1) 先按旧目标推进采样当前帧真实显示值。
    let old_goal = if st.target { 1.0 } else { 0.0 };
    let old_elapsed = (now - st.started_at).max(0.0);
    if old_elapsed >= st.duration || (st.value - old_goal).abs() <= 0.0005 {
        st.value = old_goal;
    } else {
        let t = (old_elapsed / st.duration) as f32;
        let eased = if st.target {
            ease_out_quad(t)
        } else {
            ease_out_cubic(t)
        };
        st.value = egui::lerp(st.from..=old_goal, eased);
    }
    // 2) 同帧极速点击（down=false 且 clicked=true）或状态反转：注入脉冲 / 连续衔接。
    if !down && clicked {
        st.from = st.value.max(0.35);
        st.value = st.from;
        st.duration = 0.110;
        st.target = false;
        st.started_at = now;
    } else if down != st.target {
        if !down && st.value < 0.35 {
            st.from = st.value.max(0.35);
            st.value = st.from;
            st.duration = 0.110;
        } else {
            st.from = st.value;
            st.duration = if down { 0.055 } else { 0.135 };
        }
        st.target = down;
        st.started_at = now;
    }
    if (st.value - goal).abs() <= 0.0005 {
        st.value = goal;
    } else {
        ui.ctx().request_repaint();
    }
    ui.ctx().data_mut(|d| d.insert_temp(id, st));
    st.value
}

/// 单调时钟渐现：负差值钳为 0，完成后停止重绘；减少动效时直接返回 1.0。
pub fn fade_in_since(ctx: &egui::Context, ready_at: f64, duration: f32) -> f32 {
    if reduced() || duration <= 0.0 {
        return 1.0;
    }
    let now = ctx.input(|i| i.time);
    let raw = (((now - ready_at).max(0.0)) as f32 / duration).clamp(0.0, 1.0);
    if raw < 1.0 {
        ctx.request_repaint();
    }
    ease_out_cubic(raw)
}

/// 标记某控件在当前帧不要触发手形光标（如转场透明点击遮罩层），帧级自动过期。
pub fn mark_no_pointer_cursor(ctx: &egui::Context, id: egui::Id) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(id.with("cairn_no_pointer_cursor"), frame));
}

/// 指着能点的东西时变成手形。自己画的行、卡片、图标按钮不用各自设置：每帧最后看一眼
/// 指针下面的控件，能点、没禁用、又不是拖动用的，就换成手形。已经设了别的光标
/// （输入框的竖线、拖动时的手掌）或被 `mark_no_pointer_cursor` 标记的就不动。
pub fn pointer_on_clickables(ctx: &egui::Context) {
    if ctx.output(|o| o.cursor_icon) != egui::CursorIcon::Default {
        return;
    }
    let frame = ctx.cumulative_frame_nr();
    let hovered: Vec<egui::Id> = ctx.interaction_snapshot(|s| s.hovered.iter().copied().collect());
    let clickable = hovered.into_iter().any(|id| {
        if ctx.data(|d| d.get_temp::<u64>(id.with("cairn_no_pointer_cursor"))) == Some(frame) {
            return false;
        }
        ctx.read_response(id).is_some_and(|response| {
            response.enabled() && response.sense.senses_click() && !response.sense.senses_drag()
        })
    });
    if clickable {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

/// 标记自带聚焦边框的输入框（帧级作用域，过期自动失效，避免残留脏标记）。
pub fn mark_custom_focus(ctx: &egui::Context, id: egui::Id) {
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(id.with("cairn_custom_focus"), frame));
}

/// 键盘聚焦的外框。每帧统一画一次，带 100ms 柔和淡入。
pub fn focus_ring(ctx: &egui::Context) {
    let state_id = egui::Id::unique("cairn_focus_ring_state");
    let Some(id) = ctx.memory(|memory| memory.focused()) else {
        ctx.data_mut(|d| d.insert_temp(state_id, FocusRingState::default()));
        return;
    };
    let frame = ctx.cumulative_frame_nr();
    if ctx.data(|d| d.get_temp::<u64>(id.with("cairn_custom_focus"))) == Some(frame) {
        return;
    }
    let Some(response) = ctx.read_response(id) else {
        return;
    };
    let now = ctx.input(|i| i.time);
    let mut st = ctx
        .data(|d| d.get_temp::<FocusRingState>(state_id))
        .unwrap_or_default();
    if st.last_id != Some(id) {
        st.last_id = Some(id);
        st.focused_at = now;
        ctx.data_mut(|d| d.insert_temp(state_id, st));
    }
    let alpha = fade_in_since(ctx, st.focused_at, 0.10);
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("nailong_focus_ring"),
    ));
    painter.rect_stroke(
        response.rect.expand(2.0),
        R + 2,
        Stroke::new(2.0, t::tint(t::accent(), alpha)),
        egui::StrokeKind::Outside,
    );
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PrimaryGlyph {
    None,
    Play,
    Download,
}

pub fn primary_sized(
    ui: &mut egui::Ui,
    text: &str,
    enabled: bool,
    width: f32,
    height: f32,
    font_size: f32,
) -> bool {
    primary_sized_glyph(
        ui,
        text,
        enabled,
        width,
        height,
        font_size,
        PrimaryGlyph::None,
    )
}

/// 主按钮：一屏最多一个，只变颜色，不位移。
pub fn primary_sized_glyph(
    ui: &mut egui::Ui,
    text: &str,
    enabled: bool,
    width: f32,
    height: f32,
    _font_size: f32,
    glyph: PrimaryGlyph,
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width.max(72.0), height.max(32.0)), sense);
    let hover = hover_amount(ui, response.id.with("hover"), enabled && response.hovered());
    let press = press_amount_clicked(
        ui,
        response.id.with("press"),
        enabled && response.is_pointer_button_down_on(),
        enabled && response.clicked(),
    );
    let paint_rect = if enabled {
        rect.shrink2(vec2(0.5 * press, 0.35 * press))
    } else {
        rect
    };
    let (fill, color) = if !enabled {
        (t::wash(), t::dim())
    } else {
        let base = mix(t::accent(), t::accent_hover(), hover);
        (mix(base, t::accent_press(), press), t::on_accent())
    };
    ui.painter().rect_filled(paint_rect, R, fill);
    if enabled {
        // 顶部 1px 轻高光线 + 克制描边，按下时顶部棱线柔和隐去、松手再浮现。
        let top_highlight = Color32::from_white_alpha(if t::is_light() { 58 } else { 44 })
            .gamma_multiply(1.0 - press);
        let rim_x0 = paint_rect.left() + R as f32;
        let rim_x1 = paint_rect.right() - R as f32;
        if rim_x1 > rim_x0 && press < 0.99 {
            ui.painter().line_segment(
                [
                    pos2(rim_x0, paint_rect.top() + 1.0),
                    pos2(rim_x1, paint_rect.top() + 1.0),
                ],
                Stroke::new(1.0, top_highlight),
            );
        }
        let edge_base = mix(t::tint(t::accent_hover(), 0.7), t::accent_hover(), hover);
        let edge = mix(edge_base, t::accent_press(), press);
        ui.painter().rect_stroke(
            paint_rect,
            R,
            Stroke::new(1.0, edge),
            egui::StrokeKind::Inside,
        );
    }
    paint_label(ui.painter(), paint_rect, text, glyph, color, 14.0, true);
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response.clicked()
}

fn paint_label(
    painter: &egui::Painter,
    rect: Rect,
    text: &str,
    glyph: PrimaryGlyph,
    color: Color32,
    font_px: f32,
    bold: bool,
) {
    let family = if bold {
        crate::bold_family()
    } else {
        egui::FontFamily::Proportional
    };
    let galley = painter.layout_no_wrap(text.to_owned(), egui::FontId::new(font_px, family), color);
    let icon_w = if glyph == PrimaryGlyph::None {
        0.0
    } else {
        14.0
    };
    let gap = if glyph == PrimaryGlyph::None {
        0.0
    } else {
        8.0
    };
    let left = rect.center().x - (icon_w + gap + galley.size().x) * 0.5;
    if glyph != PrimaryGlyph::None {
        paint_glyph(
            painter,
            pos2(left + icon_w * 0.5, rect.center().y),
            glyph,
            color,
        );
    }
    painter.galley(
        pos2(left + icon_w + gap, rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
}

fn paint_glyph(painter: &egui::Painter, c: egui::Pos2, glyph: PrimaryGlyph, color: Color32) {
    match glyph {
        PrimaryGlyph::None => {}
        PrimaryGlyph::Play => {
            painter.add(Shape::convex_polygon(
                vec![
                    c + vec2(-4.0, -6.0),
                    c + vec2(6.0, 0.0),
                    c + vec2(-4.0, 6.0),
                ],
                color,
                Stroke::NONE,
            ));
        }
        PrimaryGlyph::Download => {
            let stroke = Stroke::new(1.6, color);
            painter.line_segment([c + vec2(0.0, -6.0), c + vec2(0.0, 2.0)], stroke);
            painter.add(Shape::line(
                vec![
                    c + vec2(-4.0, -2.0),
                    c + vec2(0.0, 2.5),
                    c + vec2(4.0, -2.0),
                ],
                stroke,
            ));
            painter.line_segment([c + vec2(-6.0, 6.0), c + vec2(6.0, 6.0)], stroke);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SecondaryGlyph {
    None,
    Terminal,
    Stop,
}

/// 次按钮：克制表面底 + 细边，悬停和按下有平滑层级过渡。
pub fn secondary_sized(
    ui: &mut egui::Ui,
    text: &str,
    enabled: bool,
    width: f32,
    height: f32,
    font_size: f32,
) -> egui::Response {
    secondary_sized_glyph(
        ui,
        text,
        enabled,
        width,
        height,
        font_size,
        SecondaryGlyph::None,
    )
}

/// 带克制 1.4px 单色矢量小图标的次按钮（例如运行态的「查看日志」「结束游戏」）。
pub fn secondary_sized_glyph(
    ui: &mut egui::Ui,
    text: &str,
    enabled: bool,
    width: f32,
    height: f32,
    _font_size: f32,
    glyph: SecondaryGlyph,
) -> egui::Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(vec2(width.max(48.0), height.max(32.0)), sense);
    let hover = hover_amount(ui, response.id.with("hover"), enabled && response.hovered());
    let press = press_amount_clicked(
        ui,
        response.id.with("press"),
        enabled && response.is_pointer_button_down_on(),
        enabled && response.clicked(),
    );
    let paint_rect = if enabled {
        rect.shrink2(vec2(0.5 * press, 0.35 * press))
    } else {
        rect
    };
    let fill = if !enabled {
        Color32::TRANSPARENT
    } else {
        let base = mix(t::tint(t::surface(), 0.72), t::wash(), hover);
        mix(base, mix(t::wash(), t::control(), 0.28), press)
    };
    if fill != Color32::TRANSPARENT {
        ui.painter().rect_filled(paint_rect, R, fill);
        if enabled && press < 0.99 {
            let inset = f32::from(R).max(2.0);
            let x0 = paint_rect.left() + inset;
            let x1 = paint_rect.right() - inset;
            if x1 > x0 {
                ui.painter().line_segment(
                    [
                        pos2(x0, paint_rect.top() + 1.0),
                        pos2(x1, paint_rect.top() + 1.0),
                    ],
                    Stroke::new(1.0, t::rim().gamma_multiply(1.0 - press)),
                );
            }
        }
    }
    ui.painter().rect_stroke(
        paint_rect,
        R,
        Stroke::new(
            1.0,
            mix(t::hairline(), t::control(), hover.max(press * 0.6)),
        ),
        egui::StrokeKind::Inside,
    );
    let color = if enabled { t::ink() } else { t::dim() };
    let galley = ui.painter().layout_no_wrap(
        text.to_owned(),
        egui::FontId::new(13.5, egui::FontFamily::Proportional),
        color,
    );
    let icon_w = if glyph == SecondaryGlyph::None {
        0.0
    } else {
        13.0
    };
    let gap = if glyph == SecondaryGlyph::None {
        0.0
    } else {
        7.0
    };
    let left = paint_rect.center().x - (icon_w + gap + galley.size().x) * 0.5;
    if glyph != SecondaryGlyph::None {
        let c = pos2(left + icon_w * 0.5, paint_rect.center().y);
        let stroke = Stroke::new(1.4, if enabled { t::sub() } else { t::dim() });
        match glyph {
            SecondaryGlyph::None => {}
            SecondaryGlyph::Terminal => {
                ui.painter().add(Shape::line(
                    vec![
                        c + vec2(-4.5, -3.5),
                        c + vec2(-0.8, 0.0),
                        c + vec2(-4.5, 3.5),
                    ],
                    stroke,
                ));
                ui.painter()
                    .line_segment([c + vec2(0.8, 3.5), c + vec2(5.2, 3.5)], stroke);
            }
            SecondaryGlyph::Stop => {
                ui.painter().rect_stroke(
                    Rect::from_center_size(c, vec2(8.5, 8.5)),
                    1.5,
                    stroke,
                    egui::StrokeKind::Middle,
                );
            }
        }
    }
    ui.painter().galley(
        pos2(
            left + icon_w + gap,
            paint_rect.center().y - galley.size().y * 0.5,
        ),
        galley,
        color,
    );
    if enabled && response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    response
}

/// 高 5 的细进度条。
pub fn progress_bar(ui: &mut egui::Ui, fraction: f32, indeterminate: bool, time: f64) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(vec2(width, 5.0), Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3, t::hairline());
    let time = if reduced() { 0.0 } else { time as f32 };
    let (from, to) = if indeterminate {
        let seg = (rect.width() * 0.25).max(48.0);
        let x = rect.left() - seg + (rect.width() + seg) * (time * 0.4).rem_euclid(1.0);
        (x.max(rect.left()), (x + seg).min(rect.right()))
    } else {
        (
            rect.left(),
            rect.left() + rect.width() * fraction.clamp(0.0, 1.0),
        )
    };
    if to - from > 0.5 {
        painter.rect_filled(
            Rect::from_min_max(pos2(from, rect.top()), pos2(to, rect.bottom())),
            3,
            t::accent(),
        );
    }
}

#[cfg(test)]
pub(crate) fn test_motion_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spring_rect_on_key_snaps_on_scroll_and_glides_on_key_change() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_spring_rect_on_key");
        let a = Rect::from_min_size(pos2(12.0, 100.0), vec2(200.0, 56.0));
        let a_scrolled = Rect::from_min_size(pos2(12.0, 44.0), vec2(200.0, 56.0));
        let b = Rect::from_min_size(pos2(12.0, 160.0), vec2(200.0, 56.0));

        let step_run = |time: f64, key: u64, target: Rect| -> Rect {
            let mut out = Rect::NOTHING;
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                out = spring_rect_on_key(ui.ctx(), id, key, target);
            });
            full.textures_delta.clear();
            out
        };

        // 首次记录 key=1。
        let out = step_run(1.0, 1, a);
        assert!((out.min.y - 100.0).abs() < 0.01);

        // 同一 key=1 在列表滚动时必须 1:1 立即紧贴，绝不拖尾。
        let out = step_run(1.016, 1, a_scrolled);
        assert!(
            (out.min.y - 44.0).abs() < 0.01,
            "scroll lagged: {}",
            out.min.y
        );

        // 切换到 key=2：静息唤醒首帧平滑起步，几帧后处在中途滑行状态。
        let out = step_run(1.5, 2, b);
        assert!((out.min.y - 44.0).abs() < 0.01);
        let mut out = Rect::NOTHING;
        for step in 1..=3 {
            out = step_run(1.5 + step as f64 * 0.016, 2, b);
        }
        assert!(out.min.y > 50.0 && out.min.y < 140.0, "got y={}", out.min.y);
    }

    #[test]
    fn springs_still_arrive_when_every_frame_is_slow() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let run = |time: f64, f: &mut dyn FnMut(&egui::Context)| {
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| f(ui.ctx()));
            full.textures_delta.clear();
        };
        let id = egui::Id::unique("test_slow_spring");
        let rect_id = egui::Id::unique("test_slow_spring_rect");
        let a = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 40.0));
        let b = Rect::from_min_size(pos2(0.0, 200.0), vec2(100.0, 40.0));
        let mut x = 0.0;
        let mut rect = Rect::NOTHING;
        run(1.0, &mut |ctx| {
            x = spring(ctx, id, 0.0, 300.0, 30.0);
            rect = spring_rect_on_key(ctx, rect_id, 1, a);
        });
        // 每帧 150 ms：以前积分步长被当成 0，永远停在原地。
        for frame in 1..=80 {
            run(1.0 + frame as f64 * 0.15, &mut |ctx| {
                x = spring(ctx, id, 1.0, 300.0, 30.0);
                rect = spring_rect_on_key(ctx, rect_id, 2, b);
            });
        }
        assert_eq!(x, 1.0);
        assert_eq!(rect, b);
    }

    #[test]
    fn press_amount_is_asymmetric_and_stops_repainting_when_settled() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_press_amount");
        let step = |time: f64, down: bool| -> (f32, bool) {
            let mut val = 0.0;
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                val = press_amount(ui, id, down);
            });
            full.textures_delta.clear();
            (val, ctx.has_requested_repaint())
        };
        let (v0, _) = step(1.0, false);
        assert_eq!(v0, 0.0);
        // 按下 25ms 后已接近到位（55ms 敏捷沉降）。
        let _ = step(1.016, true);
        let (v_down_mid, _) = step(1.041, true);
        assert!(
            v_down_mid > 0.5 && v_down_mid < 1.0,
            "down mid={v_down_mid}"
        );
        let (v_down_end, _) = step(1.080, true);
        assert_eq!(v_down_end, 1.0);
        // 稳定态下一帧不再请求重绘（0% 闲置 CPU）。
        let (v_down_idle, repaint_idle) = step(1.100, true);
        assert_eq!(v_down_idle, 1.0);
        assert!(!repaint_idle);
        // 松手 25ms 后仍在中途（135ms 柔顺回弹）。
        let _ = step(1.116, false);
        let (v_up_mid, _) = step(1.141, false);
        assert!(v_up_mid > 0.4 && v_up_mid < 1.0, "up mid={v_up_mid}");
        let (v_up_end, _) = step(1.300, false);
        assert_eq!(v_up_end, 0.0);
    }

    #[test]
    fn fade_in_since_clamps_negative_and_respects_reduced_motion() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let eval = |time: f64, ready_at: f64, dur: f32| -> f32 {
            let mut out = 0.0;
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                out = fade_in_since(ui.ctx(), ready_at, dur);
            });
            full.textures_delta.clear();
            out
        };
        assert_eq!(eval(1.0, 2.0, 0.2), 0.0);
        let mid = eval(1.1, 1.0, 0.2);
        assert!(mid > 0.5 && mid < 1.0, "mid={mid}");
        assert_eq!(eval(1.5, 1.0, 0.2), 1.0);

        set_reduced(true);
        assert_eq!(eval(1.0, 1.0, 0.2), 1.0);
        set_reduced(false);
    }

    #[test]
    fn reduced_motion_zeroes_spring_velocity_and_snaps() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_reduced_zero_v");
        let rid = egui::Id::unique("test_reduced_zero_rv");
        let a = Rect::from_min_size(pos2(0.0, 0.0), vec2(40.0, 20.0));
        let b = Rect::from_min_size(pos2(0.0, 100.0), vec2(40.0, 20.0));
        let run = |time: f64, f: &mut dyn FnMut(&egui::Context)| {
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| f(ui.ctx()));
            full.textures_delta.clear();
        };
        // 先让两个弹簧产生明显速度。
        run(1.0, &mut |ctx| {
            spring(ctx, id, 0.0, 350.0, 37.5);
            spring_rect_on_key(ctx, rid, 1, a);
        });
        run(1.016, &mut |ctx| {
            spring(ctx, id, 1.0, 350.0, 37.5);
            spring_rect_on_key(ctx, rid, 2, b);
        });
        run(1.032, &mut |ctx| {
            spring(ctx, id, 1.0, 350.0, 37.5);
            spring_rect_on_key(ctx, rid, 2, b);
        });
        // 开启减少动效：应立即贴齐并把速度清零。
        set_reduced(true);
        run(1.048, &mut |ctx| {
            assert_eq!(spring(ctx, id, 1.0, 350.0, 37.5), 1.0);
            assert_eq!(spring_rect_on_key(ctx, rid, 2, b), b);
            let s1 = ctx.data(|d| d.get_temp::<Spring1DState>(id)).unwrap();
            let sr = ctx.data(|d| d.get_temp::<SpringRectKeyState>(rid)).unwrap();
            assert_eq!(s1.v, 0.0);
            assert!(!s1.moving);
            assert_eq!(sr.v, [0.0; 4]);
            assert!(!sr.animating);
        });
        set_reduced(false);
    }

    #[test]
    fn animate_eased_retargets_continuously_without_jumping() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_animate_eased_retarget");
        let step = |time: f64, val: bool| -> f32 {
            let mut out = 0.0;
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                out = animate_eased(ui.ctx(), id, val, 0.13);
            });
            full.textures_delta.clear();
            out
        };
        assert_eq!(step(1.0, false), 0.0);
        let _ = step(1.016, true);
        let v_up = step(1.066, true);
        assert!(v_up > 0.6 && v_up < 1.0, "v_up={v_up}");
        // 中途反转：切换那一帧必须从当前真实值连续衔接，绝不瞬间跳到 1-v_up。
        let v_rev = step(1.080, false);
        assert!(
            v_rev >= v_up && v_rev <= 1.0,
            "reversal jumped: v_up={v_up}, v_rev={v_rev}"
        );
        let v_down = step(1.130, false);
        assert!(v_down < v_rev && v_down > 0.0, "v_down={v_down}");
        assert_eq!(step(1.300, false), 0.0);
    }

    #[test]
    fn press_amount_short_click_injects_gentle_pulse() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_press_short_pulse");
        let step = |time: f64, down: bool| -> f32 {
            let mut out = 0.0;
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                out = press_amount(ui, id, down);
            });
            full.textures_delta.clear();
            out
        };
        assert_eq!(step(1.0, false), 0.0);
        // 仅按下 1 帧（尚未来得及推进到 0.35）立刻松手。
        assert_eq!(step(1.016, true), 0.0);
        let v_rel = step(1.020, false);
        assert!(
            (v_rel - 0.35).abs() < 1e-4,
            "expected pulse 0.35, got {v_rel}"
        );
        let v_mid = step(1.060, false);
        assert!(v_mid > 0.0 && v_mid < 0.35, "mid={v_mid}");
        assert_eq!(step(1.200, false), 0.0);
    }

    #[test]
    fn press_amount_clicked_pulses_on_same_frame_click() {
        let _lock = test_motion_lock();
        set_reduced(false);
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test_press_same_frame_click");
        let step = |time: f64, down: bool, clicked: bool| -> f32 {
            let mut out = 0.0;
            let raw = egui::RawInput {
                time: Some(time),
                ..Default::default()
            };
            let mut full = ctx.run_ui(raw, |ui| {
                out = press_amount_clicked(ui, id, down, clicked);
            });
            full.textures_delta.clear();
            out
        };
        assert_eq!(step(1.0, false, false), 0.0);
        // 按下与松手在同一帧完成：down=false, clicked=true。
        let v_click = step(1.016, false, true);
        assert!(
            (v_click - 0.35).abs() < 1e-4,
            "expected 0.35, got {v_click}"
        );
        let v_mid = step(1.056, false, false);
        assert!(v_mid > 0.0 && v_mid < 0.35, "mid={v_mid}");
        assert_eq!(step(1.200, false, false), 0.0);
    }
}
