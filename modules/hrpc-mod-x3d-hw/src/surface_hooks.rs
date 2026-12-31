//! Extensible surface layer hooks and raster/animation overlay compositor.
//!
//! Lets other HRPC modules push custom images, animated GIFs, RGBA frames, or
//! procedural shader callbacks onto the circular pixel matrix while respecting
//! the physical display rotation angle (`rotation_deg` + `flip_h`).

use crate::hardware::matrix::{
    physical_led_norm, rotate_to_upright, LED_MAP, MATRIX_COLS, MATRIX_ROWS,
};
use image::codecs::gif::GifDecoder;
use image::imageops::FilterType;
use image::AnimationDecoder;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::Cursor;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MAX_OVERLAY_DIM: u32 = 128;
const MAX_OVERLAY_FRAMES: usize = 120;
const MIN_FRAME_DELAY_MS: u32 = 16;

/// Compositing blend mode for surface layer hooks and overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HookBlend {
    Replace,
    #[default]
    Alpha,
    Add,
}

/// Procedural callback interface for HRPC modules to draw live layers onto a surface.
pub trait SurfaceLayerHook: Send + Sync {
    /// Unique identifier for this hook (registering with an existing ID replaces it).
    fn id(&self) -> &str;
    /// Compositing order (lower draws first, higher draws on top).
    fn priority(&self) -> i32 {
        0
    }
    /// Blend mode applied when compositing into the base grid.
    fn blend(&self) -> HookBlend {
        HookBlend::Alpha
    }
    /// Whether `(ux, uy)` coordinates are rotated into upright case orientation.
    fn respect_angle(&self) -> bool {
        true
    }
    /// Samples RGBA `[r, g, b, a]` in `0.0..=1.0` at normalized coords `[-1.0, 1.0]`.
    fn sample(&self, ux: f32, uy: f32, t_secs: f32) -> Option<[f32; 4]>;
}

/// Decoded RGBA8 raster frame ready for upright bilinear sampling.
#[derive(Debug, Clone)]
pub struct SurfaceRasterFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl SurfaceRasterFrame {
    /// Constructs a validated RGBA8 frame from raw bytes.
    pub fn from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Result<Self, String> {
        if width == 0 || height == 0 {
            return Err("frame dimensions must be non-zero".into());
        }
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| "frame dimensions overflow".to_string())?;
        if rgba.len() != expected {
            return Err(format!(
                "rgba length mismatch: got {}, expected {expected}",
                rgba.len()
            ));
        }
        Ok(Self {
            width,
            height,
            rgba,
        })
    }

    /// Decodes a single PNG/JPEG/BMP/GIF image into a bounded RGBA8 frame.
    pub fn from_encoded_bytes(bytes: &[u8]) -> Result<Self, String> {
        let img = image::load_from_memory(bytes)
            .map_err(|e| format!("decode surface image: {e}"))?
            .to_rgba8();
        Ok(Self::from_rgba_image(img))
    }

    fn from_rgba_image(img: image::RgbaImage) -> Self {
        let (w, h) = img.dimensions();
        if w > MAX_OVERLAY_DIM || h > MAX_OVERLAY_DIM {
            let resized = image::imageops::resize(
                &img,
                w.min(MAX_OVERLAY_DIM),
                h.min(MAX_OVERLAY_DIM),
                FilterType::Triangle,
            );
            let (rw, rh) = resized.dimensions();
            Self {
                width: rw,
                height: rh,
                rgba: resized.into_raw(),
            }
        } else {
            Self {
                width: w,
                height: h,
                rgba: img.into_raw(),
            }
        }
    }

    #[inline]
    fn texel(&self, x: usize, y: usize) -> [f32; 4] {
        let idx = (y * self.width as usize + x) * 4;
        [
            self.rgba[idx] as f32 / 255.0,
            self.rgba[idx + 1] as f32 / 255.0,
            self.rgba[idx + 2] as f32 / 255.0,
            self.rgba[idx + 3] as f32 / 255.0,
        ]
    }

    /// Bilinearly samples RGBA `[0.0..=1.0]` at normalized coords `ux, uy in [-1.0, 1.0]`.
    pub fn sample_bilinear(&self, ux: f32, uy: f32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 || self.rgba.is_empty() {
            return [0.0; 4];
        }
        if !(-1.0..=1.0).contains(&ux) || !(-1.0..=1.0).contains(&uy) {
            return [0.0; 4];
        }
        let u = ((ux + 1.0) * 0.5).clamp(0.0, 1.0);
        let v = ((uy + 1.0) * 0.5).clamp(0.0, 1.0);
        let fx = u * (self.width.saturating_sub(1)) as f32;
        let fy = v * (self.height.saturating_sub(1)) as f32;
        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(self.width as usize - 1);
        let y1 = (y0 + 1).min(self.height as usize - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let p00 = self.texel(x0, y0);
        let p10 = self.texel(x1, y0);
        let p01 = self.texel(x0, y1);
        let p11 = self.texel(x1, y1);

        let mut out = [0.0f32; 4];
        for c in 0..4 {
            let top = p00[c] * (1.0 - tx) + p10[c] * tx;
            let bot = p01[c] * (1.0 - tx) + p11[c] * tx;
            out[c] = top * (1.0 - ty) + bot * ty;
        }
        out
    }
}

/// Time-based raster image or animation overlay pushed onto the surface registry.
#[derive(Debug, Clone)]
pub struct SurfaceAnimationOverlay {
    pub source_id: String,
    pub priority: i32,
    pub blend: HookBlend,
    pub respect_angle: bool,
    pub expires_at: Option<Instant>,
    pub frames: Vec<(SurfaceRasterFrame, u32)>,
    pub loop_count: Option<u32>,
    pub started_at: Instant,
}

impl SurfaceAnimationOverlay {
    /// Creates a single-frame overlay from a decoded raster frame.
    pub fn single_frame(
        source_id: String,
        frame: SurfaceRasterFrame,
        priority: i32,
        blend: HookBlend,
        respect_angle: bool,
        ttl_ms: Option<u64>,
    ) -> Self {
        let now = Instant::now();
        let expires_at = ttl_ms
            .filter(|&ms| ms > 0)
            .map(|ms| now + Duration::from_millis(ms));
        Self {
            source_id,
            priority,
            blend,
            respect_angle,
            expires_at,
            frames: vec![(frame, 100)],
            loop_count: None,
            started_at: now,
        }
    }

    /// Decodes an encoded static image or animated GIF into an overlay.
    #[allow(clippy::too_many_arguments)]
    pub fn from_encoded_animation(
        source_id: String,
        bytes: &[u8],
        default_delay_ms: u32,
        priority: i32,
        blend: HookBlend,
        respect_angle: bool,
        ttl_ms: Option<u64>,
        loop_count: Option<u32>,
    ) -> Result<Self, String> {
        let now = Instant::now();
        let expires_at = ttl_ms
            .filter(|&ms| ms > 0)
            .map(|ms| now + Duration::from_millis(ms));
        let fallback_delay = default_delay_ms.max(MIN_FRAME_DELAY_MS);

        let frames = if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
            let decoder = GifDecoder::new(Cursor::new(bytes))
                .map_err(|e| format!("decode gif header: {e}"))?;
            let decoded = decoder
                .into_frames()
                .take(MAX_OVERLAY_FRAMES)
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| format!("decode gif frames: {e}"))?;
            if decoded.is_empty() {
                return Err("animated gif contained no frames".into());
            }
            decoded
                .into_iter()
                .map(|f| {
                    let (num, den) = f.delay().numer_denom_ms();
                    let ms = if den > 0 { num / den } else { fallback_delay };
                    let delay = if ms == 0 { fallback_delay } else { ms.max(MIN_FRAME_DELAY_MS) };
                    (SurfaceRasterFrame::from_rgba_image(f.into_buffer()), delay)
                })
                .collect()
        } else {
            vec![(SurfaceRasterFrame::from_encoded_bytes(bytes)?, fallback_delay)]
        };

        Ok(Self {
            source_id,
            priority,
            blend,
            respect_angle,
            expires_at,
            frames,
            loop_count,
            started_at: now,
        })
    }

    pub fn is_expired(&self, now: Instant) -> bool {
        if let Some(exp) = self.expires_at
            && now >= exp
        {
            return true;
        }
        if let Some(loops) = self.loop_count
            && loops > 0
        {
            let total_ms = self.total_duration_ms();
            if total_ms > 0 {
                let elapsed = now.saturating_duration_since(self.started_at).as_millis() as u64;
                if elapsed >= total_ms.saturating_mul(loops as u64) {
                    return true;
                }
            }
        }
        false
    }

    fn total_duration_ms(&self) -> u64 {
        self.frames
            .iter()
            .map(|(_, d)| (*d).max(MIN_FRAME_DELAY_MS) as u64)
            .sum()
    }

    pub fn current_frame(&self, now: Instant) -> Option<&SurfaceRasterFrame> {
        if self.frames.is_empty() || self.is_expired(now) {
            return None;
        }
        if self.frames.len() == 1 {
            return Some(&self.frames[0].0);
        }
        let total_ms = self.total_duration_ms();
        if total_ms == 0 {
            return Some(&self.frames[0].0);
        }
        let elapsed_ms = now.saturating_duration_since(self.started_at).as_millis() as u64;
        let mut cursor = elapsed_ms % total_ms;
        for (frame, delay_ms) in &self.frames {
            let d = (*delay_ms).max(MIN_FRAME_DELAY_MS) as u64;
            if cursor < d {
                return Some(frame);
            }
            cursor -= d;
        }
        self.frames.last().map(|(f, _)| f)
    }
}

/// Summary of an active hook or overlay returned by `surfaces.hooks` and `surfaces.preview`.
#[derive(Debug, Clone, Serialize)]
pub struct ActiveHookInfo {
    pub id: String,
    pub kind: &'static str,
    pub priority: i32,
    pub blend: HookBlend,
    pub respect_angle: bool,
    pub frames: usize,
    pub remaining_ms: Option<u64>,
}

/// Thread-safe registry of procedural hooks and pushed image/animation overlays.
#[derive(Default)]
pub struct SurfaceHookRegistry {
    hooks: Mutex<Vec<Arc<dyn SurfaceLayerHook>>>,
    overlays: Mutex<Vec<SurfaceAnimationOverlay>>,
}

impl SurfaceHookRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register_hook(&self, hook: Arc<dyn SurfaceLayerHook>) {
        let mut list = self.hooks.lock();
        list.retain(|h| h.id() != hook.id());
        list.push(hook);
    }

    pub fn unregister_hook(&self, id: &str) -> bool {
        let mut list = self.hooks.lock();
        let before = list.len();
        list.retain(|h| h.id() != id);
        list.len() != before
    }

    pub fn push_overlay(&self, overlay: SurfaceAnimationOverlay) {
        let mut list = self.overlays.lock();
        list.retain(|o| o.source_id != overlay.source_id);
        list.push(overlay);
    }

    /// Clears a specific overlay/hook by ID, or clears all pushed overlays when `id` is `None`.
    pub fn clear_overlay(&self, id: Option<&str>) -> usize {
        match id {
            Some(target) => {
                let mut removed = 0;
                {
                    let mut ov = self.overlays.lock();
                    let before = ov.len();
                    ov.retain(|o| o.source_id != target);
                    removed += before - ov.len();
                }
                {
                    let mut hk = self.hooks.lock();
                    let before = hk.len();
                    hk.retain(|h| h.id() != target);
                    removed += before - hk.len();
                }
                removed
            }
            None => {
                let mut ov = self.overlays.lock();
                let count = ov.len();
                ov.clear();
                count
            }
        }
    }

    fn prune_expired(overlays: &mut Vec<SurfaceAnimationOverlay>, now: Instant) {
        overlays.retain(|o| !o.is_expired(now));
    }

    pub fn list_active(&self) -> Vec<ActiveHookInfo> {
        let now = Instant::now();
        let mut out = Vec::new();
        {
            let hooks = self.hooks.lock();
            for h in hooks.iter() {
                out.push(ActiveHookInfo {
                    id: h.id().to_string(),
                    kind: "hook",
                    priority: h.priority(),
                    blend: h.blend(),
                    respect_angle: h.respect_angle(),
                    frames: 1,
                    remaining_ms: None,
                });
            }
        }
        {
            let mut overlays = self.overlays.lock();
            Self::prune_expired(&mut overlays, now);
            for o in overlays.iter() {
                let remaining_ms = o
                    .expires_at
                    .map(|exp| exp.saturating_duration_since(now).as_millis() as u64);
                out.push(ActiveHookInfo {
                    id: o.source_id.clone(),
                    kind: "overlay",
                    priority: o.priority,
                    blend: o.blend,
                    respect_angle: o.respect_angle,
                    frames: o.frames.len(),
                    remaining_ms,
                });
            }
        }
        out.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id)));
        out
    }

    /// Composites all active hooks and overlays into `grid`.
    /// Returns `true` if at least one active layer contributed to compositing.
    pub fn composite_into_grid(
        &self,
        grid: &mut [[[u8; 3]; MATRIX_COLS]; MATRIX_ROWS],
        rotation_deg: i32,
        flip_h: bool,
        t_secs: f32,
    ) -> bool {
        let now = Instant::now();
        let hooks: Vec<Arc<dyn SurfaceLayerHook>> = self.hooks.lock().clone();
        let overlays: Vec<(i32, String, HookBlend, bool, SurfaceRasterFrame)> = {
            let mut ov = self.overlays.lock();
            Self::prune_expired(&mut ov, now);
            ov.iter()
                .filter_map(|o| {
                    o.current_frame(now).map(|f| {
                        (
                            o.priority,
                            o.source_id.clone(),
                            o.blend,
                            o.respect_angle,
                            f.clone(),
                        )
                    })
                })
                .collect()
        };

        if hooks.is_empty() && overlays.is_empty() {
            return false;
        }

        enum Layer {
            Hook(Arc<dyn SurfaceLayerHook>),
            Overlay {
                blend: HookBlend,
                respect_angle: bool,
                frame: SurfaceRasterFrame,
            },
        }

        let mut layers: Vec<(i32, String, Layer)> =
            Vec::with_capacity(hooks.len() + overlays.len());
        for h in hooks {
            layers.push((h.priority(), h.id().to_string(), Layer::Hook(h)));
        }
        for (prio, id, blend, respect_angle, frame) in overlays {
            layers.push((
                prio,
                id,
                Layer::Overlay {
                    blend,
                    respect_angle,
                    frame,
                },
            ));
        }
        layers.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        for r in 0..MATRIX_ROWS {
            for c in 0..MATRIX_COLS {
                if LED_MAP[r][c] == 0 {
                    continue;
                }
                let (nx, ny) = physical_led_norm(c, r);
                let (ux, uy) = rotate_to_upright(nx, ny, rotation_deg, flip_h);
                let base = grid[r][c];
                let mut rgb = [
                    base[0] as f32 / 255.0,
                    base[1] as f32 / 255.0,
                    base[2] as f32 / 255.0,
                ];
                let mut touched = false;

                for (_, _, layer) in &layers {
                    let (sample, blend) = match layer {
                        Layer::Hook(h) => {
                            let (sx, sy) = if h.respect_angle() { (ux, uy) } else { (nx, ny) };
                            (h.sample(sx, sy, t_secs), h.blend())
                        }
                        Layer::Overlay {
                            blend,
                            respect_angle,
                            frame,
                        } => {
                            let (sx, sy) = if *respect_angle { (ux, uy) } else { (nx, ny) };
                            (Some(frame.sample_bilinear(sx, sy)), *blend)
                        }
                    };
                    if let Some(src) = sample {
                        let a = src[3].clamp(0.0, 1.0);
                        if a <= 0.001 {
                            continue;
                        }
                        touched = true;
                        match blend {
                            HookBlend::Replace => {
                                rgb = [
                                    src[0].clamp(0.0, 1.0),
                                    src[1].clamp(0.0, 1.0),
                                    src[2].clamp(0.0, 1.0),
                                ];
                            }
                            HookBlend::Alpha => {
                                rgb[0] = rgb[0] * (1.0 - a) + src[0].clamp(0.0, 1.0) * a;
                                rgb[1] = rgb[1] * (1.0 - a) + src[1].clamp(0.0, 1.0) * a;
                                rgb[2] = rgb[2] * (1.0 - a) + src[2].clamp(0.0, 1.0) * a;
                            }
                            HookBlend::Add => {
                                rgb[0] = (rgb[0] + src[0].clamp(0.0, 1.0) * a).min(1.0);
                                rgb[1] = (rgb[1] + src[1].clamp(0.0, 1.0) * a).min(1.0);
                                rgb[2] = (rgb[2] + src[2].clamp(0.0, 1.0) * a).min(1.0);
                            }
                        }
                    }
                }

                if touched {
                    grid[r][c] = [
                        (rgb[0] * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                        (rgb[1] * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                        (rgb[2] * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
                    ];
                }
            }
        }
        true
    }
}

/// Minimal dependency-free RFC 4648 base64 decoder (also strips optional `data:...;base64,` prefixes).
pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let raw = match input.split_once(";base64,") {
        Some((_, b64)) => b64,
        None => input,
    };
    let mut out = Vec::with_capacity(raw.len() * 3 / 4);
    let mut buf = 0u32;
    let mut bits = 0u8;
    for b in raw.bytes() {
        let val = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return Err(format!("invalid base64 byte: {b}")),
        };
        buf = (buf << 6) | val as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xFF) as u8);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top_half_red_frame() -> SurfaceRasterFrame {
        // 2x2: top row opaque red, bottom row opaque blue
        let rgba = vec![
            255, 0, 0, 255, 255, 0, 0, 255, // top (uy = -1)
            0, 0, 255, 255, 0, 0, 255, 255, // bottom (uy = +1)
        ];
        SurfaceRasterFrame::from_rgba(2, 2, rgba).unwrap()
    }

    #[test]
    fn upright_sampling_respects_rotation_angle() {
        let reg = SurfaceHookRegistry::new();
        reg.push_overlay(SurfaceAnimationOverlay::single_frame(
            "orient".into(),
            top_half_red_frame(),
            10,
            HookBlend::Replace,
            true,
            None,
        ));

        let mut grid_0 = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
        assert!(reg.composite_into_grid(&mut grid_0, 0, false, 0.0));
        // Top LED at row 0, col 9 (LED 7) should be strongly red at 0 deg
        assert!(grid_0[0][9][0] > 200);
        assert!(grid_0[0][9][2] < 55);

        let mut grid_90 = [[[0u8; 3]; MATRIX_COLS]; MATRIX_ROWS];
        assert!(reg.composite_into_grid(&mut grid_90, 90, false, 0.0));
        // At 90 deg rotation, left side (col 1, row 7) rotates to upright top (-uy) -> red!
        assert!(grid_90[7][1][0] > 180);
        assert!(grid_90[7][1][2] < 80);
    }

    #[test]
    fn blend_modes_alpha_add_replace() {
        let reg = SurfaceHookRegistry::new();
        let make_solid = |rgba: [u8; 4]| {
            SurfaceRasterFrame::from_rgba(1, 1, rgba.to_vec()).unwrap()
        };

        // Alpha 50% green over base (100, 0, 0)
        reg.push_overlay(SurfaceAnimationOverlay::single_frame(
            "a".into(),
            make_solid([0, 200, 0, 128]),
            1,
            HookBlend::Alpha,
            true,
            None,
        ));
        let mut grid = [[[100u8, 0, 0]; MATRIX_COLS]; MATRIX_ROWS];
        reg.composite_into_grid(&mut grid, 0, false, 0.0);
        let px = grid[7][10];
        assert!(px[0] > 40 && px[0] < 60);
        assert!(px[1] > 90 && px[1] < 110);

        // Add blue on top of existing pixel
        reg.clear_overlay(None);
        reg.push_overlay(SurfaceAnimationOverlay::single_frame(
            "add".into(),
            make_solid([0, 0, 100, 255]),
            1,
            HookBlend::Add,
            true,
            None,
        ));
        let mut grid_add = [[[100u8, 50, 100]; MATRIX_COLS]; MATRIX_ROWS];
        reg.composite_into_grid(&mut grid_add, 0, false, 0.0);
        assert_eq!(grid_add[7][10], [100, 50, 200]);

        // Replace completely overrides
        reg.clear_overlay(None);
        reg.push_overlay(SurfaceAnimationOverlay::single_frame(
            "rep".into(),
            make_solid([12, 34, 56, 255]),
            1,
            HookBlend::Replace,
            true,
            None,
        ));
        let mut grid_rep = [[[250u8, 250, 250]; MATRIX_COLS]; MATRIX_ROWS];
        reg.composite_into_grid(&mut grid_rep, 0, false, 0.0);
        assert_eq!(grid_rep[7][10], [12, 34, 56]);
    }

    #[test]
    fn animation_frame_advances_and_clear_removes_overlay() {
        let f0 = SurfaceRasterFrame::from_rgba(1, 1, vec![255, 0, 0, 255]).unwrap();
        let f1 = SurfaceRasterFrame::from_rgba(1, 1, vec![0, 255, 0, 255]).unwrap();
        let start = Instant::now();
        let ov = SurfaceAnimationOverlay {
            source_id: "anim".into(),
            priority: 5,
            blend: HookBlend::Replace,
            respect_angle: true,
            expires_at: None,
            frames: vec![(f0, 50), (f1, 50)],
            loop_count: None,
            started_at: start,
        };
        let cur0 = ov.current_frame(start + Duration::from_millis(10)).unwrap();
        assert_eq!(cur0.rgba[0], 255);
        let cur1 = ov.current_frame(start + Duration::from_millis(60)).unwrap();
        assert_eq!(cur1.rgba[1], 255);

        let reg = SurfaceHookRegistry::new();
        reg.push_overlay(ov);
        assert_eq!(reg.list_active().len(), 1);
        assert_eq!(reg.clear_overlay(Some("anim")), 1);
        assert!(reg.list_active().is_empty());
    }

    #[test]
    fn base64_decoder_handles_data_uri_and_padding() {
        let out = decode_base64("data:image/png;base64,aGVsbG8=").unwrap();
        assert_eq!(out, b"hello");
    }
}
