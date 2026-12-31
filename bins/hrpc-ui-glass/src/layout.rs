//! Mouse- and touch-friendly modular pane grid with magnetic edge snapping,
//! per-card resize tabs (lower-right), and drag-to-reorder grabbers (top-right).
//!
//! Layouts are stored per `(display_key, panel_id)` using normalized width
//! fractions and generic card IDs so they map cleanly across different monitors,
//! OSes, and machines (missing capabilities simply reflow with zero gaps, and
//! Handheld / SteamOS auto-collapses to a single-column touch layout).

use crate::config::{CardTileLayout, EffectiveDensity, FormFactor};
use crate::panels::PanelContext;
use rust_glass::animation::Tuning;
use rust_glass::context::Cursor;
use rust_glass::prelude::*;

const SNAP_X_RADIUS: f32 = 16.0;
const SNAP_Y_RADIUS: f32 = 14.0;
const JUSTIFIED_RATIOS: &[(f32, &str)] = &[
    (0.25, "25%"),
    (1.0 / 3.0, "33%"),
    (0.5, "50%"),
    (2.0 / 3.0, "67%"),
    (0.75, "75%"),
    (1.0, "100%"),
];

#[derive(Debug, Clone, Copy)]
pub struct TileSpec {
    pub id: &'static str,
    pub default_width_frac: f32,
    pub min_width_pt: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlacedTile {
    pub id: &'static str,
    pub rect: Rect,
    pub width_frac: f32,
    pub content_h: f32,
    pub min_height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SnapResult {
    pub width: f32,
    pub height: f32,
    pub width_frac: f32,
    pub min_height: f32,
    pub snap_x: Option<f32>,
    pub snap_y: Option<f32>,
    pub snap_label: Option<String>,
}

#[derive(Debug, Clone, Copy)]
struct ResizeDragStart {
    start_rect: Rect,
    start_ptr: Vec2,
    cur_w: f32,
    cur_h: f32,
    moved: bool,
}

#[derive(Debug, Clone, Copy)]
struct MoveDragState {
    start_ptr: Vec2,
    moved: bool,
    last_target: Option<usize>,
}

/// Resolves tile order against saved order, skipping unavailable capabilities
/// and appending any newly added specs in default order.
pub fn resolve_tile_order<'a>(specs: &'a [TileSpec], saved_order: &[String]) -> Vec<&'a TileSpec> {
    let mut out = Vec::with_capacity(specs.len());
    for saved_id in saved_order {
        if let Some(spec) = specs.iter().find(|s| s.id == saved_id.as_str())
            && !out.iter().any(|existing: &&TileSpec| existing.id == spec.id)
        {
            out.push(spec);
        }
    }
    for spec in specs {
        if !out.iter().any(|existing| existing.id == spec.id) {
            out.push(spec);
        }
    }
    out
}

#[inline]
fn width_from_frac(frac: f32, avail_w: f32, gap: f32) -> f32 {
    frac * (avail_w + gap) - gap
}

#[inline]
fn frac_from_width(w: f32, avail_w: f32, gap: f32) -> f32 {
    ((w + gap) / (avail_w + gap).max(1.0)).clamp(0.20, 1.0)
}

/// Packs tiles using compact 2D skyline/masonry placement with exact column-gap math
/// so smaller panes tuck tightly underneath shorter neighbors beside taller panes.
#[allow(clippy::too_many_arguments)]
pub fn pack_tile_rows(
    origin: Vec2,
    avail_w: f32,
    gap: f32,
    ordered: &[&TileSpec],
    fracs: &[f32],
    heights: &[f32],
    min_heights: &[f32],
    single_col: bool,
) -> (Vec<PlacedTile>, f32) {
    if ordered.is_empty() {
        return (Vec::new(), 0.0);
    }
    let mut placed: Vec<PlacedTile> = Vec::with_capacity(ordered.len());

    if single_col {
        let mut y = origin.y;
        for (i, spec) in ordered.iter().enumerate() {
            let content_h = heights[i].max(80.0);
            let min_h = min_heights[i].max(0.0);
            let h = content_h.max(min_h);
            placed.push(PlacedTile {
                id: spec.id,
                rect: rect(origin.x, y, avail_w, h),
                width_frac: 1.0,
                content_h,
                min_height: min_h,
            });
            y += h + gap;
        }
        let total = (y - origin.y - gap).max(0.0);
        return (placed, total);
    }

    let clearance = (gap - 0.5).max(0.0);
    for (i, spec) in ordered.iter().enumerate() {
        let min_w = spec.min_width_pt.min(avail_w);
        let frac = fracs[i].clamp(0.20, 1.0);
        let content_h = heights[i].max(80.0);
        let min_h = min_heights[i].max(0.0);
        let h = content_h.max(min_h);
        let raw_w = width_from_frac(frac, avail_w, gap).clamp(min_w, avail_w);

        // Candidate X offsets: left margin plus every placed tile's left edge and right+gap edge.
        let mut candidates: Vec<f32> = Vec::with_capacity(1 + placed.len() * 2);
        candidates.push(0.0);
        for p in &placed {
            candidates.push((p.rect.min.x - origin.x).max(0.0));
            candidates.push((p.rect.max.x - origin.x + gap).max(0.0));
        }
        candidates.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        candidates.dedup_by(|a, b| (*a - *b).abs() < 1.0);

        let mut best: Option<(f32, f32, f32)> = None; // (y, x, w)
        for cand_x in candidates {
            let rem_w = avail_w - cand_x;
            if rem_w < min_w - 0.5 {
                continue;
            }
            if cand_x + raw_w > avail_w + 12.0 {
                continue;
            }
            let slack = rem_w - raw_w;
            let cand_w = if slack <= 0.0 || slack <= 18.0 {
                rem_w
            } else {
                raw_w
            };

            // Drop to the lowest non-overlapping Y position at (cand_x, cand_w).
            let mut cand_y = 0.0f32;
            loop {
                let mut bumped = false;
                for p in &placed {
                    let px0 = p.rect.min.x - origin.x;
                    let px1 = p.rect.max.x - origin.x;
                    let py0 = p.rect.min.y - origin.y;
                    let py1 = p.rect.max.y - origin.y;
                    let overlap_x = cand_x < px1 + clearance && cand_x + cand_w > px0 - clearance;
                    let overlap_y = cand_y < py1 + clearance && cand_y + h > py0 - clearance;
                    if overlap_x && overlap_y {
                        cand_y = (py1 + gap).max(cand_y);
                        bumped = true;
                    }
                }
                if !bumped {
                    break;
                }
            }

            let better = match best {
                None => true,
                Some((by, bx, _)) => cand_y < by - 1.0 || ((cand_y - by).abs() <= 1.0 && cand_x < bx),
            };
            if better {
                best = Some((cand_y, cand_x, cand_w));
            }
        }

        let (best_y, best_x, best_w) = best.unwrap_or_else(|| {
            let bottom = placed
                .iter()
                .map(|p| p.rect.max.y - origin.y + gap)
                .fold(0.0f32, f32::max);
            (bottom, 0.0, raw_w.min(avail_w))
        });

        placed.push(PlacedTile {
            id: spec.id,
            rect: rect(origin.x + best_x, origin.y + best_y, best_w, h),
            width_frac: frac,
            content_h,
            min_height: min_h,
        });
    }

    let total_h = placed
        .iter()
        .map(|t| t.rect.max.y - origin.y)
        .fold(0.0f32, f32::max);
    (placed, total_h)
}

/// Computes magnetically snapped width/height and alignment guide coordinates
/// during a lower-right corner resize drag.
#[allow(clippy::too_many_arguments)]
pub fn snap_tile_resize(
    tile_rect: Rect,
    origin: Vec2,
    avail_w: f32,
    gap: f32,
    min_w: f32,
    content_h: f32,
    raw_w: f32,
    raw_h: f32,
    others: &[Rect],
) -> SnapResult {
    let eff_min_w = min_w.min(avail_w);
    let max_w = (origin.x + avail_w - tile_rect.min.x).max(eff_min_w);
    let clamped_w = raw_w.clamp(eff_min_w, max_w);
    let desired_right = tile_rect.min.x + clamped_w;

    let mut best_x: Option<(f32, f32, String)> = None; // (dist, target_right, label)

    // 1. Justified ratio targets relative to grid container width
    for &(ratio, label) in JUSTIFIED_RATIOS {
        let ratio_w = if ratio >= 0.999 {
            avail_w
        } else {
            width_from_frac(ratio, avail_w, gap).max(eff_min_w)
        };
        let target_right = tile_rect.min.x + ratio_w;
        if target_right > origin.x + avail_w + 1.0 || ratio_w < eff_min_w - 0.5 {
            continue;
        }
        let dist = (desired_right - target_right).abs();
        if dist <= SNAP_X_RADIUS && best_x.as_ref().is_none_or(|b| dist < b.0) {
            best_x = Some((dist, target_right, label.to_string()));
        }
    }
    // Also allow snapping flush to container right edge
    {
        let right_edge = origin.x + avail_w;
        let dist = (desired_right - right_edge).abs();
        if dist <= SNAP_X_RADIUS
            && right_edge - tile_rect.min.x >= eff_min_w - 0.5
            && best_x.as_ref().is_none_or(|b| dist < b.0)
        {
            best_x = Some((dist, right_edge, "100%".into()));
        }
    }

    // 2. Sibling pane left/right edges (from rows above/below)
    for other in others {
        for (target_right, lbl) in [
            (other.max.x, "Align Edge"),
            (other.min.x - gap, "Flush Edge"),
        ] {
            if target_right - tile_rect.min.x < eff_min_w - 0.5
                || target_right > origin.x + avail_w + 1.0
            {
                continue;
            }
            let dist = (desired_right - target_right).abs();
            // Slightly prefer exact sibling edge alignment on ties
            if dist <= SNAP_X_RADIUS && best_x.as_ref().is_none_or(|b| dist <= b.0 + 0.5) {
                best_x = Some((dist, target_right, lbl.into()));
            }
        }
    }

    let (final_w, snap_x, x_lbl) = match best_x {
        Some((_, tx, lbl)) => ((tx - tile_rect.min.x).clamp(eff_min_w, max_w), Some(tx), Some(lbl)),
        None => (clamped_w, None, None),
    };

    // Vertical snapping against natural content height and sibling bottoms
    let min_h = content_h.max(84.0);
    let max_h = 760.0f32.max(min_h + 240.0);
    let clamped_h = raw_h.clamp(min_h, max_h);
    let desired_bot = tile_rect.min.y + clamped_h;
    let mut best_y: Option<(f32, f32, bool, String)> = None; // (dist, target_bot, is_auto, label)

    let auto_bot = tile_rect.min.y + content_h;
    let auto_dist = (desired_bot - auto_bot).abs();
    if auto_dist <= SNAP_Y_RADIUS {
        best_y = Some((auto_dist, auto_bot, true, "Auto H".into()));
    }
    for other in others {
        for (target_bot, lbl) in [
            (other.max.y, "Align Bottom"),
            (other.min.y - gap, "Flush Above"),
        ] {
            if target_bot < tile_rect.min.y + min_h - 0.5 {
                continue;
            }
            let dist = (desired_bot - target_bot).abs();
            if dist <= SNAP_Y_RADIUS && best_y.as_ref().is_none_or(|b| dist < b.0) {
                best_y = Some((dist, target_bot, false, lbl.into()));
            }
        }
    }

    let (final_h, out_min_h, snap_y, y_lbl) = match best_y {
        Some((_, ty, is_auto, lbl)) => {
            if is_auto {
                (min_h, 0.0, Some(ty), Some(lbl))
            } else {
                let h = (ty - tile_rect.min.y).clamp(min_h, max_h);
                (h, h, Some(ty), Some(lbl))
            }
        }
        None => {
            let mh = if (clamped_h - min_h).abs() <= 4.0 {
                0.0
            } else {
                clamped_h
            };
            (clamped_h, mh, None, None)
        }
    };

    let width_frac = if (final_w - avail_w).abs() <= 1.5 {
        1.0
    } else {
        frac_from_width(final_w, avail_w, gap)
    };
    let snap_label = match (x_lbl, y_lbl) {
        (Some(x), Some(y)) => Some(format!("{x} • {y}")),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    };

    SnapResult {
        width: final_w,
        height: final_h,
        width_frac,
        min_height: out_min_h,
        snap_x,
        snap_y,
        snap_label,
    }
}

fn paint_card_shell(
    ui: &mut Ui,
    id: Id,
    r: Rect,
    active_border: bool,
    drop_highlight: bool,
) {
    if ui.ctx.theme.liquid_cards && !ui.ctx.theme.reduce_transparency && r.height() > 1.0 {
        let a = ui.ctx.theme.card_opacity.clamp(0.05, 1.0);
        let mut m = ui.ctx.theme.thick;
        m.blur = (m.blur * 0.85).clamp(0.8, 12.0);
        m.refraction = (m.refraction * 1.05).min(40.0);
        m.magnify = 1.0 + 0.025 * ui.ctx.theme.liquidity;
        m.shadow = (m.shadow * 0.45).min(0.16);
        m.rim = (m.rim * 0.92).max(0.45);
        m.rim_width = 1.15;
        m.tint = if ui.surface.darkness() > 0.5 {
            Some(Color::rgba(0.09, 0.11, 0.16, (a * 0.38).clamp(0.04, 0.68)))
        } else {
            Some(Color::rgba(0.98, 0.99, 1.0, (a * 0.44).clamp(0.06, 0.72)))
        };
        let mut g = Glass::new(r, Corner::Radius(20.0), m);
        ui.ctx.prepare_glass(id.with("card_glass"), &mut g, false);
        if !ui.ctx.theme.reduce_motion && ui.ctx.theme.liquidity > 0.05 {
            let hovered = ui.ctx.input.pointer.is_some_and(|p| r.contains(p));
            let hov = ui.ctx.animate_bool(
                id.with("card_glow"),
                hovered,
                Tuning::new(0.24, 1.0),
            );
            let glow_id = id.with("card_glow_pos");
            if hovered
                && let Some(p) = ui.ctx.input.pointer
            {
                ui.ctx.set(glow_id, p);
            }
            if hov > 0.005 {
                let pos: Vec2 = ui.ctx.try_get(glow_id).unwrap_or_else(|| r.center());
                g.glow = Some((pos, hov * 0.18 * ui.ctx.theme.liquidity));
            }
        }
        ui.painter().glass(&g);
    } else {
        let a = ui.ctx.theme.card_opacity.clamp(0.0, 1.0);
        let fill = if ui.surface.darkness() > 0.5 {
            Color::gray(0.11).alpha(a)
        } else {
            Color::white(a)
        };
        let border = if ui.surface.darkness() > 0.5 {
            Color::white((0.12 * a.max(0.35)).min(0.18))
        } else {
            Color::black((0.08 * a.max(0.35)).min(0.14))
        };
        let mut p = ui.painter();
        p.fill(r, 20.0, fill);
        p.stroke(r, 20.0, 1.0, border);
    }

    if active_border || drop_highlight {
        let accent = ui.ctx.theme.accent;
        let width = if drop_highlight { 2.0 } else { 1.4 };
        ui.painter()
            .stroke(r, 20.0, width, accent.alpha(if drop_highlight { 0.85 } else { 0.65 }));
    }
}

fn paint_move_grabber(ui: &mut Ui, hit: Rect, hovered: bool, held: bool) {
    let dark = ui.surface.darkness() > 0.5;
    let accent = ui.ctx.theme.accent;
    let pill = Rect::from_center_size(hit.center(), vec2(24.0, 16.0));
    let dot_col = if held {
        accent
    } else if hovered {
        accent.alpha(0.92)
    } else if dark {
        Color::white(0.38)
    } else {
        Color::black(0.34)
    };
    let mut p = ui.painter();
    if hovered || held {
        p.fill(pill, Corner::Capsule, accent.alpha(if held { 0.28 } else { 0.16 }));
        p.stroke(pill, Corner::Capsule, 1.0, accent.alpha(0.6));
    }
    let cx = pill.center().x;
    let cy = pill.center().y;
    for row in [-3.2f32, 3.2] {
        for col in [-5.0f32, 0.0, 5.0] {
            let dot = Rect::from_center_size(vec2(cx + col, cy + row), vec2(2.6, 2.6));
            p.fill(dot, Corner::Capsule, dot_col);
        }
    }
}

fn paint_resize_tab(ui: &mut Ui, card_r: Rect, hovered: bool, held: bool) {
    let dark = ui.surface.darkness() > 0.5;
    let accent = ui.ctx.theme.accent;
    let col = if held {
        accent
    } else if hovered {
        accent.alpha(0.95)
    } else if dark {
        Color::white(0.42)
    } else {
        Color::black(0.36)
    };
    let mut p = ui.painter();
    let corner_r = card_r.max - vec2(6.0, 6.0);
    if hovered || held {
        let glow = Rect::from_center_size(card_r.max - vec2(12.0, 12.0), vec2(24.0, 24.0));
        p.fill(glow, 8.0, accent.alpha(if held { 0.30 } else { 0.18 }));
    }
    // Crisp stepped L-curve corner indicator (two diagonal grip bars)
    for (len, off) in [(9.0f32, 0.0f32), (5.0f32, 4.0f32)] {
        let steps = 4;
        for s in 0..=steps {
            let t = s as f32 / steps as f32;
            let px = corner_r.x - len * (1.0 - t) - off;
            let py = corner_r.y - len * t - off;
            let d = Rect::from_center_size(vec2(px, py), vec2(2.1, 2.1));
            p.fill(d, Corner::Capsule, col);
        }
    }
}

/// Renders a responsive, reorderable, magnetically resizable grid of Liquid Glass cards.
pub fn render_modular_grid<F>(
    ui: &mut Ui,
    ctx: &mut PanelContext<'_>,
    panel_id: &'static str,
    specs: &[TileSpec],
    mut render_body: F,
) where
    F: FnMut(&mut Ui, &mut PanelContext<'_>, &'static str),
{
    if specs.is_empty() {
        return;
    }

    let gap = ui.spacing.clamp(8.0, 12.0);
    let avail_w = ui.available_width().max(220.0);
    let origin = ui.next_pos();
    let layout_key = format!("{}::{}", ctx.display.display_key, panel_id);
    let saved = ctx
        .cfg
        .panel_layouts
        .get(&layout_key)
        .cloned()
        .unwrap_or_default();

    let ordered = resolve_tile_order(specs, &saved.order);
    let single_col = ctx.form.kind == FormFactor::Handheld || avail_w < 540.0;
    let interactive = !single_col;
    let touch_ui = ui.ctx.theme.is_touch_layout() || ui.ctx.input.is_touch;
    let handle_sz = if touch_ui {
        46.0
    } else if ctx.form.kind == FormFactor::Tablet
        || ctx.display.density == EffectiveDensity::Spacious
    {
        38.0
    } else {
        28.0
    };

    let (pad_x, pad_y) = if ui.ctx.theme.spacing <= 7.5 {
        (12.0, 9.0)
    } else if ui.ctx.theme.spacing <= 9.0 {
        (14.0, 11.0)
    } else {
        (18.0, 16.0)
    };

    let mut fracs = Vec::with_capacity(ordered.len());
    let mut heights = Vec::with_capacity(ordered.len());
    let mut min_heights = Vec::with_capacity(ordered.len());
    for spec in &ordered {
        let tile_ov = saved.tiles.get(spec.id);
        fracs.push(tile_ov.map(|t| t.width_frac).unwrap_or(spec.default_width_frac));
        let mem_id = Id::new(("tile_content_h", panel_id, spec.id));
        heights.push(ui.ctx.try_get::<f32>(mem_id).unwrap_or(160.0));
        min_heights.push(tile_ov.map(|t| t.min_height).unwrap_or(0.0));
    }

    let (placed, total_h) = pack_tile_rows(
        origin,
        avail_w,
        gap,
        &ordered,
        &fracs,
        &heights,
        &min_heights,
        single_col,
    );

    let mut active_snap_x: Option<f32> = None;
    let mut active_snap_y: Option<f32> = None;
    let mut active_snap_label: Option<(Vec2, String)> = None;
    let mut drop_target_rect: Option<Rect> = None;
    let mut reorder_swap: Option<(usize, usize)> = None;
    let mut layout_update: Option<(&'static str, CardTileLayout)> = None;

    let accent = ui.ctx.theme.accent;
    let guide_layer = ui.ctx.layer(Id::new(("grid_guides", panel_id)), Order::Tooltip);

    for (idx, tile) in placed.iter().enumerate() {
        let spec = ordered[idx];
        let tile_id = ui.make_id(("tile", panel_id, spec.id));
        let move_id = tile_id.with("move_grab");
        let resize_id = tile_id.with("resize_tab");

        let move_hit = rect(
            tile.rect.max.x - handle_sz - 2.0,
            tile.rect.min.y + 2.0,
            handle_sz,
            handle_sz.max(32.0),
        );
        let resize_hit = rect(
            tile.rect.max.x - handle_sz,
            tile.rect.max.y - handle_sz,
            handle_sz,
            handle_sz,
        );

        let is_active_tile =
            interactive && (ui.ctx.is_active(move_id) || ui.ctx.is_active(resize_id));
        paint_card_shell(ui, tile_id, tile.rect, is_active_tile, false);

        // Give top content a right inset on interactive cards so badges clear the grabber
        let top_right_inset = if interactive {
            if touch_ui { 36.0 } else { 22.0 }
        } else {
            0.0
        };
        let inner = Rect {
            min: tile.rect.min + vec2(pad_x, pad_y),
            max: vec2(
                (tile.rect.max.x - pad_x - top_right_inset).max(tile.rect.min.x + pad_x + 80.0),
                tile.rect.max.y - pad_y + 400.0,
            ),
        };
        let (_, used) = ui.in_rect_sized(("tile_body", panel_id, spec.id), inner, |ui| {
            render_body(ui, ctx, spec.id);
        });
        let measured_h = used.y + pad_y * 2.0 + if interactive { 8.0 } else { 0.0 };
        let mem_id = Id::new(("tile_content_h", panel_id, spec.id));
        ui.ctx.set(mem_id, measured_h);

        // Register move & resize handles AFTER tile body so they stay on top for hit-testing.
        let (move_resp, resize_resp) = if interactive {
            (
                Some(ui.interact(move_id, move_hit, Sense::Drag)),
                Some(ui.interact(resize_id, resize_hit, Sense::Drag)),
            )
        } else {
            (None, None)
        };

        if let Some(mr) = move_resp {
            if mr.hovered || mr.held {
                ui.ctx.cursor = Cursor::Grab;
            }
            let move_mem = move_id.with("move_state");
            if mr.pressed
                && let Some(p) = mr.pointer
            {
                ui.ctx.set(
                    move_mem,
                    MoveDragState {
                        start_ptr: p,
                        moved: false,
                        last_target: None,
                    },
                );
            }
            if mr.held
                && let Some(p) = mr.pointer
                && let Some(mut st) = ui.ctx.try_get::<MoveDragState>(move_mem)
            {
                if !st.moved && (p - st.start_ptr).length() >= 6.0 {
                    st.moved = true;
                }
                if st.moved {
                    let target = placed
                        .iter()
                        .enumerate()
                        .find(|(j, other)| *j != idx && other.rect.contains(p))
                        .map(|(j, other)| (j, other.rect));
                    st.last_target = target.map(|(j, _)| j);
                    if let Some((_, dr)) = target {
                        drop_target_rect = Some(dr);
                        active_snap_label =
                            Some((p + vec2(14.0, -28.0), "Drop to swap".to_string()));
                    } else {
                        active_snap_label =
                            Some((p + vec2(14.0, -28.0), "Drag onto a pane".to_string()));
                    }
                    ui.ctx.request_repaint();
                }
                ui.ctx.set(move_mem, st);
            }
            if mr.released
                && let Some(st) = ui.ctx.try_get::<MoveDragState>(move_mem)
            {
                if st.moved {
                    let final_target = mr
                        .pointer
                        .and_then(|p| {
                            placed
                                .iter()
                                .enumerate()
                                .find(|(j, other)| *j != idx && other.rect.contains(p))
                                .map(|(j, _)| j)
                        })
                        .or(st.last_target);
                    if let Some(j) = final_target
                        && j != idx
                    {
                        reorder_swap = Some((idx, j));
                    }
                }
                ui.ctx.set(
                    move_mem,
                    MoveDragState {
                        start_ptr: st.start_ptr,
                        moved: false,
                        last_target: None,
                    },
                );
            }
            paint_move_grabber(ui, move_hit, mr.hovered, mr.held);
        }

        if let Some(rr) = resize_resp {
            if rr.hovered || rr.held {
                ui.ctx.cursor = Cursor::ResizeNwSe;
            }
            if rr.double_clicked {
                layout_update = Some((
                    spec.id,
                    CardTileLayout {
                        width_frac: spec.default_width_frac,
                        min_height: 0.0,
                    },
                ));
            } else {
                let start_mem = resize_id.with("start_sz");
                if rr.pressed
                    && let Some(p) = rr.pointer
                {
                    ui.ctx.set(
                        start_mem,
                        ResizeDragStart {
                            start_rect: tile.rect,
                            start_ptr: p,
                            cur_w: tile.rect.width(),
                            cur_h: tile.rect.height(),
                            moved: false,
                        },
                    );
                }
                if rr.held
                    && let Some(p) = rr.pointer
                    && let Some(mut start) = ui.ctx.try_get::<ResizeDragStart>(start_mem)
                {
                    if !start.moved && (p - start.start_ptr).length() >= 5.0 {
                        start.moved = true;
                    }
                    if start.moved {
                        let others: Vec<Rect> = placed
                            .iter()
                            .enumerate()
                            .filter(|(j, _)| *j != idx)
                            .map(|(_, o)| o.rect)
                            .collect();
                        let desired_w = start.start_rect.width() + (p.x - start.start_ptr.x);
                        let desired_h = start.start_rect.height() + (p.y - start.start_ptr.y);
                        let alpha = (1.0 - (-ui.ctx.dt * 22.0).exp()).clamp(0.18, 0.55);
                        start.cur_w += (desired_w - start.cur_w) * alpha;
                        start.cur_h += (desired_h - start.cur_h) * alpha;
                        if (desired_w - start.cur_w).abs() > 0.5
                            || (desired_h - start.cur_h).abs() > 0.5
                        {
                            ui.ctx.request_repaint();
                        }
                        let snapped = snap_tile_resize(
                            start.start_rect,
                            origin,
                            avail_w,
                            gap,
                            spec.min_width_pt,
                            measured_h,
                            start.cur_w,
                            start.cur_h,
                            &others,
                        );
                        active_snap_x = snapped.snap_x;
                        active_snap_y = snapped.snap_y;
                        let badge_text = snapped
                            .snap_label
                            .unwrap_or_else(|| format!("{:.0}×{:.0}", snapped.width, snapped.height));
                        active_snap_label =
                            Some((tile.rect.max + vec2(-78.0, 6.0), badge_text));
                        layout_update = Some((
                            spec.id,
                            CardTileLayout {
                                width_frac: snapped.width_frac,
                                min_height: snapped.min_height,
                            },
                        ));
                    }
                    ui.ctx.set(start_mem, start);
                }
            }
            paint_resize_tab(ui, tile.rect, rr.hovered, rr.held);
        }
    }

    // Apply persisted order / resize updates
    if let Some((from_i, to_i)) = reorder_swap {
        let mut new_order: Vec<String> = ordered.iter().map(|s| s.id.to_string()).collect();
        let moved = new_order.remove(from_i);
        new_order.insert(to_i, moved);
        let entry = ctx.cfg.panel_layouts.entry(layout_key.clone()).or_default();
        entry.order = new_order;
        *ctx.config_dirty = true;
    }
    if let Some((id, next_tile)) = layout_update {
        let entry = ctx.cfg.panel_layouts.entry(layout_key).or_default();
        if entry.order.is_empty() {
            entry.order = ordered.iter().map(|s| s.id.to_string()).collect();
        }
        entry.tiles.insert(id.to_string(), next_tile);
        *ctx.config_dirty = true;
    }

    // Paint magnetic alignment guide lines & drop-target highlight above all cards
    if active_snap_x.is_some()
        || active_snap_y.is_some()
        || active_snap_label.is_some()
        || drop_target_rect.is_some()
    {
        let badge_layout = active_snap_label.map(|(pos, text)| {
            let st = TextStyle::new(11.0).weight(Weight::Semibold);
            let tl = ui.ctx.text.layout(&text, &st);
            (pos, tl)
        });
        let mut gp = ui.ctx.painter(guide_layer, Rect::EVERYTHING);
        if let Some(sx) = active_snap_x {
            let line = rect(sx - 0.75, origin.y - 6.0, 1.5, total_h + 12.0);
            gp.fill(line, 0.0, accent.alpha(0.75));
        }
        if let Some(sy) = active_snap_y {
            let line = rect(origin.x - 6.0, sy - 0.75, avail_w + 12.0, 1.5);
            gp.fill(line, 0.0, accent.alpha(0.75));
        }
        if let Some(dr) = drop_target_rect {
            gp.stroke(dr.expand(2.0), 20.0, 2.2, accent.alpha(0.9));
        }
        if let Some((pos, tl)) = badge_layout {
            let br = Rect::from_min_size(pos, tl.size + vec2(14.0, 6.0));
            gp.fill(br, Corner::Capsule, Color::rgba(0.05, 0.08, 0.14, 0.90));
            gp.stroke(br, Corner::Capsule, 1.0, accent.alpha(0.7));
            gp.text_centered(br, &tl, accent, 1.0);
        }
    }

    // Advance surrounding ScrollArea cursor by exact packed height
    ui.allocate(vec2(avail_w, total_h));
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPECS: &[TileSpec] = &[
        TileSpec {
            id: "a",
            default_width_frac: 0.5,
            min_width_pt: 240.0,
        },
        TileSpec {
            id: "b",
            default_width_frac: 0.5,
            min_width_pt: 240.0,
        },
        TileSpec {
            id: "c",
            default_width_frac: 0.5,
            min_width_pt: 240.0,
        },
    ];

    #[test]
    fn tile_order_skips_absent_capabilities_and_appends_new() {
        let saved = vec!["missing".into(), "c".into(), "a".into()];
        let ordered = resolve_tile_order(SPECS, &saved);
        let ids: Vec<_> = ordered.iter().map(|s| s.id).collect();
        assert_eq!(ids, vec!["c", "a", "b"]);
    }

    #[test]
    fn pack_rows_wraps_and_justifies_edges() {
        let ordered: Vec<&TileSpec> = SPECS.iter().collect();
        let (placed, total_h) = pack_tile_rows(
            vec2(10.0, 20.0),
            1000.0,
            10.0,
            &ordered,
            &[0.5, 0.5, 0.5],
            &[120.0, 150.0, 100.0],
            &[0.0, 0.0, 0.0],
            false,
        );
        assert_eq!(placed.len(), 3);
        // First two sit side-by-side; third tucks directly under shorter tile 0 with zero dead gap.
        assert_eq!(placed[0].rect.min.y, 20.0);
        assert_eq!(placed[1].rect.min.y, 20.0);
        assert!((placed[1].rect.max.x - 1010.0).abs() < 0.5);
        assert!((placed[2].rect.min.x - 10.0).abs() < 0.5);
        assert!((placed[2].rect.min.y - 150.0).abs() < 0.5);
        assert!((total_h - 230.0).abs() < 0.5);

        // Handheld single-column stacks vertically at full width
        let (hh, _) = pack_tile_rows(
            vec2(0.0, 0.0),
            800.0,
            10.0,
            &ordered,
            &[0.5, 0.5, 0.5],
            &[100.0, 100.0, 100.0],
            &[0.0, 0.0, 0.0],
            true,
        );
        assert!(hh.iter().all(|t| (t.rect.width() - 800.0).abs() < 0.1));
        assert!(hh[1].rect.min.y > hh[0].rect.max.y);
    }

    #[test]
    fn magnetic_snap_aligns_to_justified_ratios_and_sibling_edges() {
        let tile = rect(0.0, 0.0, 480.0, 180.0);
        // Near 50% (avail_w=1000, gap=10 -> 495)
        let s_half = snap_tile_resize(
            tile,
            vec2(0.0, 0.0),
            1000.0,
            10.0,
            220.0,
            140.0,
            490.0,
            180.0,
            &[],
        );
        assert_eq!(s_half.snap_x, Some(495.0));
        assert!((s_half.width_frac - 0.5).abs() < 0.01);

        // Near sibling right edge (610) and sibling bottom edge (230)
        let sibling = rect(0.0, 0.0, 610.0, 230.0);
        let s_sib = snap_tile_resize(
            tile,
            vec2(0.0, 0.0),
            1000.0,
            10.0,
            220.0,
            140.0,
            604.0,
            225.0,
            &[sibling],
        );
        assert_eq!(s_sib.snap_x, Some(610.0));
        assert_eq!(s_sib.snap_y, Some(230.0));
        assert!(s_sib.snap_label.unwrap().contains("Align Edge"));
    }

    #[test]
    fn touch_snap_radii_match_expected_bounds() {
        let tile = rect(0.0, 0.0, 480.0, 180.0);
        // 15pt off 50% target (495 -> 480) and 13pt off sibling bottom (230 -> 217) should snap.
        let sibling = rect(0.0, 0.0, 610.0, 230.0);
        let s = snap_tile_resize(
            tile,
            vec2(0.0, 0.0),
            1000.0,
            10.0,
            220.0,
            140.0,
            480.0,
            217.0,
            &[sibling],
        );
        assert_eq!(s.snap_x, Some(495.0));
        assert_eq!(s.snap_y, Some(230.0));
    }

    #[test]
    fn skyline_packs_small_panes_beside_tall_pane_without_gap() {
        const FOUR: &[TileSpec] = &[
            TileSpec { id: "tall", default_width_frac: 0.5, min_width_pt: 220.0 },
            TileSpec { id: "s1", default_width_frac: 0.5, min_width_pt: 220.0 },
            TileSpec { id: "s2", default_width_frac: 0.5, min_width_pt: 220.0 },
            TileSpec { id: "s3", default_width_frac: 0.5, min_width_pt: 220.0 },
        ];
        let ordered: Vec<&TileSpec> = FOUR.iter().collect();
        let (placed, total_h) = pack_tile_rows(
            vec2(0.0, 0.0),
            1000.0,
            10.0,
            &ordered,
            &[0.5, 0.5, 0.5, 0.5],
            &[420.0, 150.0, 160.0, 90.0],
            &[0.0, 0.0, 0.0, 0.0],
            false,
        );
        // s1, s2, s3 should all stack cleanly in the right column beside tall (x=505, max.x=1000)
        for p in &placed[1..] {
            assert!((p.rect.min.x - 505.0).abs() < 0.5, "expected right col for {}, got {}", p.id, p.rect.min.x);
            assert!((p.rect.max.x - 1000.0).abs() < 0.5);
        }
        assert!((placed[1].rect.min.y - 0.0).abs() < 0.5);
        assert!((placed[2].rect.min.y - 160.0).abs() < 0.5);
        assert!((placed[3].rect.min.y - 330.0).abs() < 0.5);
        assert!((total_h - 420.0).abs() < 0.5);

        // Exact column-gap math: 3x33.3% and 4x25% fit on one row flush to avail_w.
        let thirds: Vec<&TileSpec> = FOUR[..3].iter().collect();
        let (p3, h3) = pack_tile_rows(
            vec2(0.0, 0.0),
            1000.0,
            10.0,
            &thirds,
            &[1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0],
            &[120.0, 120.0, 120.0],
            &[0.0, 0.0, 0.0],
            false,
        );
        assert!(p3.iter().all(|t| t.rect.min.y == 0.0));
        assert!((p3[2].rect.max.x - 1000.0).abs() < 0.5);
        assert!((h3 - 120.0).abs() < 0.5);

        let (p4, h4) = pack_tile_rows(
            vec2(0.0, 0.0),
            1000.0,
            10.0,
            &ordered,
            &[0.25, 0.25, 0.25, 0.25],
            &[120.0, 120.0, 120.0, 120.0],
            &[0.0, 0.0, 0.0, 0.0],
            false,
        );
        assert!(p4.iter().all(|t| t.rect.min.y == 0.0));
        assert!((p4[3].rect.max.x - 1000.0).abs() < 0.5);
        assert!((h4 - 120.0).abs() < 0.5);
    }

    #[test]
    fn snap_tile_resize_never_panics_when_content_exceeds_760pt() {
        let tile = rect(0.0, 0.0, 480.0, 820.0);
        let s = snap_tile_resize(
            tile,
            vec2(0.0, 0.0),
            1000.0,
            10.0,
            320.0,
            920.0,
            490.0,
            800.0,
            &[],
        );
        assert!(s.height >= 920.0);
        assert!(s.width >= 320.0);
    }

    #[test]
    fn snap_tile_resize_never_panics_when_avail_narrower_than_min_width() {
        let tile = rect(0.0, 0.0, 200.0, 200.0);
        let s = snap_tile_resize(
            tile,
            vec2(0.0, 0.0),
            180.0,
            10.0,
            320.0,
            120.0,
            250.0,
            180.0,
            &[],
        );
        assert!(s.width <= 180.5);
    }
}
