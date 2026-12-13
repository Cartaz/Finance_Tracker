//! Fast, pixel-faithful Dark Neumorphism surfaces for `iced_tiny_skia`.
//!
//! Architectural rationale:
//! - Dark Neumorphism uses identical `ThemeTokens::SURFACE` (`#141414`) for both the
//!   window background and every raised/inset plate interior. Because `iced_tiny_skia`
//!   clears damaged regions to `ThemeTokens::SURFACE` in ~0.3ms, non-floating surfaces
//!   do not need to re-fill their `#141414` interior with hundreds of anti-aliased quads
//!   or opaque center images; only floating overlays (`Toast`, `Modal`) set
//!   `.opaque_plate(true)`.
//! - Analytical Gaussian dual shadows and directional inset bevels are synthesized once
//!   into a bounded, size-independent 9-slice / 3-slice cache keyed only by visual
//!   style (not widget width/height). Corners and 1D edge profiles are tight-trimmed to
//!   their exact non-zero alpha bounds (pixel-identical output, zero transparent margin
//!   blending), and exact-length edge strips are materialized on demand from the cached
//!   1D profile into a bounded LRU cache (`FilterMethod::Nearest`, 1:1 scale) so each
//!   straight edge requires a single `draw_image` call instead of 5-8 power-of-two tiles.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use iced::advanced::image as adv_image;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad};
use iced::advanced::widget::{Operation, Tree};
use iced::advanced::{Clipboard, Shell, Widget};
use iced::{
    Background, Border, Color, Element, Event, Length, Padding, Rectangle, Shadow, Size, Vector,
    mouse,
};
use suite_ui::ThemeTokens;

const INSET_GLOW_PAD: u32 = 12;
const MAX_ATLAS_ENTRIES: usize = 64;
const MAX_STRIP_ENTRIES: usize = 80;
const MAX_FALLBACK_ENTRIES: usize = 32;
const MAX_SINGLE_STRIP_LEN: u32 = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NeuKind {
    RaisedStrong,
    RaisedSoft,
    InsetSdf,
}

#[derive(Debug, Clone, Copy)]
struct ShadowParams {
    dark_offset: (f32, f32),
    dark_blur: f32,
    dark_alpha: f32,
    light_offset: (f32, f32),
    light_blur: f32,
    light_alpha: f32,
    pad: u32,
    max_offset: u32,
}

impl NeuKind {
    fn shadow_params(self) -> Option<ShadowParams> {
        match self {
            Self::RaisedStrong => Some(ShadowParams {
                dark_offset: (8.0, 8.0),
                dark_blur: 14.0,
                dark_alpha: 0.45,
                light_offset: (-6.0, -6.0),
                light_blur: 11.0,
                light_alpha: 0.045,
                pad: 20,
                max_offset: 8,
            }),
            Self::RaisedSoft => Some(ShadowParams {
                dark_offset: (3.5, 3.5),
                dark_blur: 8.0,
                dark_alpha: 0.34,
                light_offset: (-3.0, -3.0),
                light_blur: 7.0,
                light_alpha: 0.032,
                pad: 12,
                max_offset: 4,
            }),
            Self::InsetSdf => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StyleKey {
    kind: NeuKind,
    radius_tenths: u16,
    depth_tenths: u16,
    active: bool,
    selected: bool,
    border_rgba: Option<[u8; 4]>,
    /// Fixed height for horizontal 3-slice surfaces (`h <= 2 * corner_in`), or `0` for full 9-slice.
    fixed_h: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum EdgeSide {
    Top,
    Bottom,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StripKey {
    style: StyleKey,
    side: EdgeSide,
    len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct FallbackKey {
    style: StyleKey,
    w: u32,
    h: u32,
}

/// Tightly cropped non-zero-alpha slice positioned at `(dx, dy)` inside its logical cell.
#[derive(Clone)]
struct TrimmedSlice {
    dx: u32,
    dy: u32,
    w: u32,
    h: u32,
    handle: adv_image::Handle,
}

/// Tightly trimmed 1D cross-section of a straight edge strip.
#[derive(Clone)]
struct EdgeProfile {
    /// Offset from the logical cell origin along the cross-axis (`dy` for horizontal, `dx` for vertical).
    offset: u32,
    /// Non-zero-alpha bounded cross-axis pixels (`len >= 1`).
    pixels: Vec<[u8; 4]>,
}

impl EdgeProfile {
    #[inline]
    fn thickness(&self) -> u32 {
        self.pixels.len() as u32
    }

    fn materialize_horizontal(&self, len: u32) -> adv_image::Handle {
        let w = len as usize;
        let h = self.pixels.len();
        let mut rgba = vec![0u8; w * h * 4];
        for (row, px) in self.pixels.iter().enumerate() {
            let row_bytes = &mut rgba[row * w * 4..(row + 1) * w * 4];
            let (chunks, _) = row_bytes.as_chunks_mut::<4>();
            for chunk in chunks {
                *chunk = *px;
            }
        }
        adv_image::Handle::from_rgba(len, h as u32, rgba)
    }

    fn materialize_vertical(&self, len: u32) -> adv_image::Handle {
        let w = self.pixels.len();
        let h = len as usize;
        let row_bytes = w * 4;
        let mut single_row = Vec::with_capacity(row_bytes);
        for px in &self.pixels {
            single_row.extend_from_slice(px);
        }
        let mut rgba = vec![0u8; row_bytes * h];
        for row in 0..h {
            let off = row * row_bytes;
            rgba[off..off + row_bytes].copy_from_slice(&single_row);
        }
        adv_image::Handle::from_rgba(w as u32, len, rgba)
    }
}

#[derive(Clone)]
struct SliceAtlas {
    key: StyleKey,
    pad: u32,
    /// Horizontal inner margin owned by each left/right corner or endcap inside the plate.
    corner_in_x: u32,
    /// Vertical inner margin owned by each top/bottom corner inside the plate (`0` for 3-slice).
    corner_in_y: u32,
    /// Logical thickness of top/bottom horizontal edge regions (px).
    edge_h: u32,
    /// Logical thickness of left/right vertical edge regions (px; `0` for 3-slice).
    edge_w: u32,
    /// True for full 9-slice, false for horizontal 3-slice.
    is_nine_slice: bool,
    /// Tightly trimmed corners (9-slice) or endcaps (3-slice, `bl`/`br` = `None`).
    tl: Option<TrimmedSlice>,
    tr: Option<TrimmedSlice>,
    bl: Option<TrimmedSlice>,
    br: Option<TrimmedSlice>,
    /// Tightly trimmed 1D edge profiles used to materialize exact-length 1-blit strips.
    top_profile: Option<EdgeProfile>,
    bottom_profile: Option<EdgeProfile>,
    left_profile: Option<EdgeProfile>,
    right_profile: Option<EdgeProfile>,
}

struct NeuCache {
    atlases: HashMap<StyleKey, Rc<SliceAtlas>>,
    strips: HashMap<StripKey, (u64, adv_image::Handle)>,
    fallback: HashMap<FallbackKey, (u64, Option<TrimmedSlice>)>,
    tick: u64,
}

impl NeuCache {
    fn new() -> Self {
        Self {
            atlases: HashMap::new(),
            strips: HashMap::new(),
            fallback: HashMap::new(),
            tick: 0,
        }
    }

    fn get_or_build_atlas(
        &mut self,
        key: StyleKey,
        build: impl FnOnce() -> SliceAtlas,
    ) -> Rc<SliceAtlas> {
        if let Some(existing) = self.atlases.get(&key) {
            return Rc::clone(existing);
        }
        if self.atlases.len() >= MAX_ATLAS_ENTRIES {
            self.atlases.clear();
            self.strips.clear();
        }
        let atlas = Rc::new(build());
        self.atlases.insert(key, Rc::clone(&atlas));
        atlas
    }

    fn get_or_build_strip(
        &mut self,
        key: StripKey,
        profile: &EdgeProfile,
        horizontal: bool,
    ) -> adv_image::Handle {
        self.tick = self.tick.wrapping_add(1);
        if let Some((used, handle)) = self.strips.get_mut(&key) {
            *used = self.tick;
            return handle.clone();
        }
        if self.strips.len() >= MAX_STRIP_ENTRIES
            && let Some(oldest) = self
                .strips
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
        {
            self.strips.remove(&oldest);
        }
        let handle = if horizontal {
            profile.materialize_horizontal(key.len)
        } else {
            profile.materialize_vertical(key.len)
        };
        self.strips.insert(key, (self.tick, handle.clone()));
        handle
    }

    fn get_or_build_fallback(
        &mut self,
        key: FallbackKey,
        build: impl FnOnce() -> Option<TrimmedSlice>,
    ) -> Option<TrimmedSlice> {
        self.tick = self.tick.wrapping_add(1);
        if let Some((used, slice)) = self.fallback.get_mut(&key) {
            *used = self.tick;
            return slice.clone();
        }
        if self.fallback.len() >= MAX_FALLBACK_ENTRIES
            && let Some(oldest) = self
                .fallback
                .iter()
                .min_by_key(|(_, (t, _))| *t)
                .map(|(k, _)| *k)
        {
            self.fallback.remove(&oldest);
        }
        let slice = build();
        self.fallback.insert(key, (self.tick, slice.clone()));
        slice
    }
}

thread_local! {
    static NEU_CACHE: RefCell<NeuCache> = RefCell::new(NeuCache::new());
}

#[inline]
fn sd_round_rect(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn erf_approx(x: f32) -> f32 {
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs();
    let t = 1.0 / (1.0 + 0.327_591_1 * ax);
    let poly = (((((1.061_405_4 * t - 1.453_152_1) * t) + 1.421_413_8) * t - 0.284_496_72) * t
        + 0.254_829_6)
        * t;
    sign * (1.0 - poly * (-ax * ax).exp())
}

#[inline]
fn shadow_coverage(sd: f32, blur: f32) -> f32 {
    let sigma = (blur * 0.5).max(0.5);
    let x = -sd / (sigma * std::f32::consts::SQRT_2);
    0.5 * (1.0 + erf_approx(x))
}

#[inline]
fn blend_over(dst: &mut [f32; 4], src_r: f32, src_g: f32, src_b: f32, src_a: f32) {
    if src_a <= 0.0001 {
        return;
    }
    let inv = 1.0 - src_a;
    dst[0] = src_r * src_a + dst[0] * inv;
    dst[1] = src_g * src_a + dst[1] * inv;
    dst[2] = src_b * src_a + dst[2] * inv;
    dst[3] = src_a + dst[3] * inv;
}

#[inline]
fn straight_rgba(acc: [f32; 4], opacity: f32) -> [u8; 4] {
    let alpha = acc[3] * opacity;
    if alpha <= 0.002 {
        return [0; 4];
    }
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    let inv_a = 1.0 / acc[3];
    [
        byte(acc[0] * inv_a),
        byte(acc[1] * inv_a),
        byte(acc[2] * inv_a),
        byte(alpha),
    ]
}

fn color_to_rgba8(c: Color) -> [u8; 4] {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
    [byte(c.r), byte(c.g), byte(c.b), byte(c.a)]
}

fn rgba8_to_f32(c: [u8; 4]) -> [f32; 4] {
    [
        c[0] as f32 / 255.0,
        c[1] as f32 / 255.0,
        c[2] as f32 / 255.0,
        c[3] as f32 / 255.0,
    ]
}

fn rasterize_trimmed_rect(
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
    pixel: impl Fn(f32, f32) -> [u8; 4],
) -> Option<TrimmedSlice> {
    if w == 0 || h == 0 {
        return None;
    }
    let mut full = vec![[0u8; 4]; w as usize * h as usize];
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0u32;
    let mut max_y = 0u32;
    let mut any = false;

    for row in 0..h {
        let yf = (y0 + row) as f32 + 0.5;
        let row_off = row as usize * w as usize;
        for col in 0..w {
            let px = pixel((x0 + col) as f32 + 0.5, yf);
            full[row_off + col as usize] = px;
            if px[3] != 0 {
                any = true;
                if col < min_x {
                    min_x = col;
                }
                if col > max_x {
                    max_x = col;
                }
                if row < min_y {
                    min_y = row;
                }
                if row > max_y {
                    max_y = row;
                }
            }
        }
    }

    if !any {
        return None;
    }

    let tw = max_x - min_x + 1;
    let th = max_y - min_y + 1;
    let mut rgba = vec![0u8; tw as usize * th as usize * 4];
    for row in 0..th {
        let src_row = (min_y + row) as usize * w as usize + min_x as usize;
        let dst_row = row as usize * tw as usize * 4;
        for col in 0..tw as usize {
            let off = dst_row + col * 4;
            rgba[off..off + 4].copy_from_slice(&full[src_row + col]);
        }
    }

    Some(TrimmedSlice {
        dx: min_x,
        dy: min_y,
        w: tw,
        h: th,
        handle: adv_image::Handle::from_rgba(tw, th, rgba),
    })
}

fn trim_profile(samples: Vec<[u8; 4]>) -> Option<EdgeProfile> {
    let first = samples.iter().position(|px| px[3] != 0)?;
    let last = samples.iter().rposition(|px| px[3] != 0)?;
    Some(EdgeProfile {
        offset: first as u32,
        pixels: samples[first..=last].to_vec(),
    })
}

fn make_horizontal_profile(
    sample_x: f32,
    y0: u32,
    h: u32,
    pixel: impl Fn(f32, f32) -> [u8; 4],
) -> Option<EdgeProfile> {
    let samples: Vec<[u8; 4]> = (0..h)
        .map(|row| pixel(sample_x, (y0 + row) as f32 + 0.5))
        .collect();
    trim_profile(samples)
}

fn make_vertical_profile(
    x0: u32,
    w: u32,
    sample_y: f32,
    pixel: impl Fn(f32, f32) -> [u8; 4],
) -> Option<EdgeProfile> {
    let samples: Vec<[u8; 4]> = (0..w)
        .map(|col| pixel((x0 + col) as f32 + 0.5, sample_y))
        .collect();
    trim_profile(samples)
}

/// Rounded-box geometry passed to SDF pixel evaluators.
#[derive(Debug, Clone, Copy)]
struct BoxGeom {
    cx: f32,
    cy: f32,
    bx: f32,
    by: f32,
    r: f32,
}

/// Evaluate one pixel of an outer Gaussian dual shadow (strictly outside plate + optional 1px border).
fn raised_pixel(
    x: f32,
    y: f32,
    geom: BoxGeom,
    p: ShadowParams,
    selected: bool,
    border_f: Option<[f32; 4]>,
) -> [u8; 4] {
    let (px, py) = (x - geom.cx, y - geom.cy);
    let plate_sd = sd_round_rect(px, py, geom.bx, geom.by, geom.r);

    let mut acc = [0.0_f32; 4];

    // Outer shadow fades cleanly to 0 right at the plate boundary so the interior
    // requires zero overdraw over ThemeTokens::SURFACE.
    if plate_sd > -0.75 {
        let outer_fade = smoothstep(-0.75, 0.75, plate_sd);
        let dark_sd = sd_round_rect(
            px - p.dark_offset.0,
            py - p.dark_offset.1,
            geom.bx,
            geom.by,
            geom.r,
        );
        let light_sd = sd_round_rect(
            px - p.light_offset.0,
            py - p.light_offset.1,
            geom.bx,
            geom.by,
            geom.r,
        );

        let a_dark = (p.dark_alpha * shadow_coverage(dark_sd, p.dark_blur)).clamp(0.0, 1.0);
        let a_light = (p.light_alpha * shadow_coverage(light_sd, p.light_blur)).clamp(0.0, 1.0);

        blend_over(&mut acc, 0.0, 0.0, 0.0, a_dark * outer_fade);
        blend_over(&mut acc, 1.0, 1.0, 1.0, a_light * outer_fade);
        if selected {
            let g1 = (0.075 * shadow_coverage(plate_sd + 0.4, 7.0)).clamp(0.0, 1.0);
            let g2 = (0.035 * shadow_coverage(plate_sd + 1.0, 14.0)).clamp(0.0, 1.0);
            blend_over(&mut acc, 1.0, 0.4, 0.0, g1 * outer_fade);
            blend_over(&mut acc, 1.0, 0.4, 0.0, g2 * outer_fade);
        }
    }

    // Optional crisp 1px border baked directly into the perimeter strips (zero extra quads).
    if let Some([br, bg, bb, ba]) = border_f
        && ba > 0.002
    {
        let ring = 1.0 - smoothstep(0.35, 1.15, (plate_sd + 0.5).abs());
        if ring > 0.002 {
            blend_over(&mut acc, br, bg, bb, ba * ring);
        }
    }

    straight_rgba(acc, 1.0)
}

/// Evaluate one pixel of the directional SDF inset bevel + optional outer glow + 1px border.
/// Flat interior pixels equal to `ThemeTokens::SURFACE` are emitted transparent so they do not
/// redundantly repaint `#141414` over `#141414`.
fn inset_pixel(
    x: f32,
    y: f32,
    geom: BoxGeom,
    depth: f32,
    active: bool,
    selected: bool,
    border_f: Option<[f32; 4]>,
) -> [u8; 4] {
    let (px, py) = (x - geom.cx, y - geom.cy);
    let sd = sd_round_rect(px, py, geom.bx, geom.by, geom.r);

    let decay = (depth * 0.88).max(1.0);
    let reach = (decay * 3.9)
        .ceil()
        .max(if active || selected { 9.0 } else { 0.0 })
        + 1.5;

    // Deep interior is pure ThemeTokens::SURFACE — skip completely!
    if sd < -reach {
        return [0; 4];
    }

    let surf = ThemeTokens::SURFACE.r;
    let shadow_dark_a = 0.60_f32;
    let shadow_light_a = 0.09_f32;
    let accent_a = if selected { 0.075_f32 } else { 0.035_f32 };
    let state_active = if active || selected { 1.0_f32 } else { 0.0_f32 };
    let inv_depth = 1.0 / decay;
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;

    let mut acc = [0.0_f32; 4];

    if selected {
        let g1 = (0.075 * shadow_coverage(sd + 0.4, 7.0)).clamp(0.0, 1.0);
        let g2 = (0.035 * shadow_coverage(sd + 1.0, 14.0)).clamp(0.0, 1.0);
        blend_over(&mut acc, 1.0, 0.4, 0.0, g1);
        blend_over(&mut acc, 1.0, 0.4, 0.0, g2);
    } else if active {
        let g = (0.035 * shadow_coverage(sd + 1.0, 9.0)).clamp(0.0, 1.0);
        blend_over(&mut acc, 1.0, 0.4, 0.0, g);
    }

    let coverage = smoothstep(1.1, -0.8, sd);
    if coverage > 0.001 {
        let inside = (-sd).max(0.0);
        let eps = 0.8;
        let sx = sd_round_rect(px + eps, py, geom.bx, geom.by, geom.r)
            - sd_round_rect(px - eps, py, geom.bx, geom.by, geom.r);
        let sy = sd_round_rect(px, py + eps, geom.bx, geom.by, geom.r)
            - sd_round_rect(px, py - eps, geom.bx, geom.by, geom.r);
        let nx = sx + 0.0001;
        let ny = sy + 0.0001;
        let inv_len = 1.0 / nx.hypot(ny);
        let nx = nx * inv_len;
        let ny = ny * inv_len;

        let edge = (-inside * inv_depth).exp();
        let dot_dark = ((-nx - ny) * inv_sqrt2).max(0.0);
        let dot_light = ((nx + ny) * inv_sqrt2).max(0.0);
        let dark_w = dot_dark.powf(1.18) * edge;
        let light_w = dot_light.powf(1.18) * edge;

        let base = surf * (1.0 - shadow_dark_a * dark_w) + shadow_light_a * light_w;
        let accent_band = (-inside / 1.85).exp() * state_active * accent_a * 0.52;
        let r_c = (base + 1.0 * accent_band).clamp(0.0, 1.0);
        let g_c = (base + 0.4 * accent_band).clamp(0.0, 1.0);
        let b_c = base.clamp(0.0, 1.0);

        // Emit transparent once 8-bit quantized RGB equals ThemeTokens::SURFACE (#141414)
        // so inner bevel bands never repaint identical #141414 pixels over #141414.
        let surf_b = (surf * 255.0 + 0.5) as u8;
        let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        if q(r_c) != surf_b || q(g_c) != surf_b || q(b_c) != surf_b || acc[3] > 0.002 {
            if !active && !selected {
                // Pure alpha-only black/white shading: mathematically identical over SURFACE
                // while letting an overlay_bevel child's focus/open border shine cleanly through.
                if dark_w > 0.0 {
                    blend_over(
                        &mut acc,
                        0.0,
                        0.0,
                        0.0,
                        (shadow_dark_a * dark_w * coverage).clamp(0.0, 1.0),
                    );
                } else if light_w > 0.0 {
                    let a = ((shadow_light_a * light_w) / (1.0 - surf) * coverage).clamp(0.0, 1.0);
                    blend_over(&mut acc, 1.0, 1.0, 1.0, a);
                }
            } else {
                blend_over(&mut acc, r_c, g_c, b_c, coverage);
            }
        }
    }

    if let Some([br, bg, bb, ba]) = border_f
        && ba > 0.002
    {
        let ring = 1.0 - smoothstep(0.35, 1.15, (sd + 0.5).abs());
        if ring > 0.002 {
            blend_over(&mut acc, br, bg, bb, ba * ring);
        }
    }

    straight_rgba(acc, 1.0)
}

fn build_raised_atlas(key: StyleKey, p: ShadowParams) -> SliceAtlas {
    let r = key.radius_tenths as f32 / 10.0;
    let border_f = key.border_rgba.map(rgba8_to_f32);
    let border_in: u32 = if border_f.is_some() { 2 } else { 1 };
    let corner_in = r.ceil() as u32 + p.max_offset + 1;
    let edge = p.pad + border_in;

    if key.fixed_h > 0 {
        let h = key.fixed_h;
        let ref_w = corner_in * 2 + 4;
        let full_w = ref_w + p.pad * 2;
        let full_h = h + p.pad * 2;
        let bx = ref_w as f32 * 0.5;
        let by = h as f32 * 0.5;
        let eff_r = r.min(bx).min(by);
        let geom = BoxGeom {
            cx: p.pad as f32 + bx,
            cy: p.pad as f32 + by,
            bx,
            by,
            r: eff_r,
        };
        let px_fn = |x, y| raised_pixel(x, y, geom, p, key.selected, border_f);

        let end_w = p.pad + corner_in;
        let tl = rasterize_trimmed_rect(0, 0, end_w, full_h, px_fn);
        let tr = rasterize_trimmed_rect(full_w - end_w, 0, end_w, full_h, px_fn);
        let mid_x = full_w as f32 * 0.5;
        let strip_h = edge.min(full_h);
        let top_profile = make_horizontal_profile(mid_x, 0, strip_h, px_fn);
        let bottom_profile = make_horizontal_profile(mid_x, full_h - strip_h, strip_h, px_fn);
        return SliceAtlas {
            key,
            pad: p.pad,
            corner_in_x: corner_in,
            corner_in_y: 0,
            edge_h: strip_h,
            edge_w: 0,
            is_nine_slice: false,
            tl,
            tr,
            bl: None,
            br: None,
            top_profile,
            bottom_profile,
            left_profile: None,
            right_profile: None,
        };
    }

    let ref_side = corner_in * 2 + 4;
    let full = ref_side + p.pad * 2;
    let half = ref_side as f32 * 0.5;
    let eff_r = r.min(half);
    let c = p.pad as f32 + half;
    let geom = BoxGeom {
        cx: c,
        cy: c,
        bx: half,
        by: half,
        r: eff_r,
    };
    let px_fn = |x, y| raised_pixel(x, y, geom, p, key.selected, border_f);

    let corner_sz = p.pad + corner_in;
    let tl = rasterize_trimmed_rect(0, 0, corner_sz, corner_sz, px_fn);
    let tr = rasterize_trimmed_rect(full - corner_sz, 0, corner_sz, corner_sz, px_fn);
    let bl = rasterize_trimmed_rect(0, full - corner_sz, corner_sz, corner_sz, px_fn);
    let br = rasterize_trimmed_rect(
        full - corner_sz,
        full - corner_sz,
        corner_sz,
        corner_sz,
        px_fn,
    );
    let mid = full as f32 * 0.5;
    let top_profile = make_horizontal_profile(mid, 0, edge, px_fn);
    let bottom_profile = make_horizontal_profile(mid, full - edge, edge, px_fn);
    let left_profile = make_vertical_profile(0, edge, mid, px_fn);
    let right_profile = make_vertical_profile(full - edge, edge, mid, px_fn);

    SliceAtlas {
        key,
        pad: p.pad,
        corner_in_x: corner_in,
        corner_in_y: corner_in,
        edge_h: edge,
        edge_w: edge,
        is_nine_slice: true,
        tl,
        tr,
        bl,
        br,
        top_profile,
        bottom_profile,
        left_profile,
        right_profile,
    }
}

fn build_inset_atlas(key: StyleKey) -> SliceAtlas {
    let r = key.radius_tenths as f32 / 10.0;
    let depth = key.depth_tenths as f32 / 10.0;
    let pad = if key.active || key.selected {
        INSET_GLOW_PAD
    } else {
        0
    };
    let decay = (depth * 0.88).max(1.0);
    let reach =
        ((decay * 3.9).ceil() as u32 + 2).max(if key.active || key.selected { 10 } else { 2 });
    let corner_in = r.ceil() as u32 + reach;
    let border_f = key.border_rgba.map(rgba8_to_f32);

    if key.fixed_h > 0 {
        let h = key.fixed_h;
        let ref_w = corner_in * 2 + 4;
        let full_w = ref_w + pad * 2;
        let full_h = h + pad * 2;
        let bx = (ref_w as f32 * 0.5 - 0.75).max(1.0);
        let by = (h as f32 * 0.5 - 0.75).max(1.0);
        let eff_r = r.min(bx).min(by);
        let geom = BoxGeom {
            cx: pad as f32 + ref_w as f32 * 0.5,
            cy: pad as f32 + h as f32 * 0.5,
            bx,
            by,
            r: eff_r,
        };
        let px_fn = |x, y| inset_pixel(x, y, geom, depth, key.active, key.selected, border_f);

        let end_w = pad + corner_in;
        let tl = rasterize_trimmed_rect(0, 0, end_w, full_h, px_fn);
        let tr = rasterize_trimmed_rect(full_w - end_w, 0, end_w, full_h, px_fn);
        let mid_x = full_w as f32 * 0.5;
        // Split top/bottom bevel strips without overlapping if tall enough; otherwise single full strip.
        let strip_h = (pad + reach).min(full_h / 2).max(1);
        let top_profile = make_horizontal_profile(mid_x, 0, strip_h, px_fn);
        let bottom_profile = make_horizontal_profile(mid_x, full_h - strip_h, strip_h, px_fn);
        return SliceAtlas {
            key,
            pad,
            corner_in_x: corner_in,
            corner_in_y: 0,
            edge_h: strip_h,
            edge_w: 0,
            is_nine_slice: false,
            tl,
            tr,
            bl: None,
            br: None,
            top_profile,
            bottom_profile,
            left_profile: None,
            right_profile: None,
        };
    }

    let ref_side = corner_in * 2 + 4;
    let full = ref_side + pad * 2;
    let bx = (ref_side as f32 * 0.5 - 0.75).max(1.0);
    let eff_r = r.min(bx);
    let c = pad as f32 + ref_side as f32 * 0.5;
    let geom = BoxGeom {
        cx: c,
        cy: c,
        bx,
        by: bx,
        r: eff_r,
    };
    let px_fn = |x, y| inset_pixel(x, y, geom, depth, key.active, key.selected, border_f);

    let corner_sz = pad + corner_in;
    let edge = pad + reach;
    let tl = rasterize_trimmed_rect(0, 0, corner_sz, corner_sz, px_fn);
    let tr = rasterize_trimmed_rect(full - corner_sz, 0, corner_sz, corner_sz, px_fn);
    let bl = rasterize_trimmed_rect(0, full - corner_sz, corner_sz, corner_sz, px_fn);
    let br = rasterize_trimmed_rect(
        full - corner_sz,
        full - corner_sz,
        corner_sz,
        corner_sz,
        px_fn,
    );
    let mid = full as f32 * 0.5;
    let top_profile = make_horizontal_profile(mid, 0, edge, px_fn);
    let bottom_profile = make_horizontal_profile(mid, full - edge, edge, px_fn);
    let left_profile = make_vertical_profile(0, edge, mid, px_fn);
    let right_profile = make_vertical_profile(full - edge, edge, mid, px_fn);

    SliceAtlas {
        key,
        pad,
        corner_in_x: corner_in,
        corner_in_y: corner_in,
        edge_h: edge,
        edge_w: edge,
        is_nine_slice: true,
        tl,
        tr,
        bl,
        br,
        top_profile,
        bottom_profile,
        left_profile,
        right_profile,
    }
}

struct BlitCtx<'a> {
    renderer: &'a mut iced::Renderer,
    opacity: f32,
    viewport: Rectangle,
}

impl BlitCtx<'_> {
    #[inline]
    fn blit_1to1(&mut self, handle: &adv_image::Handle, x: f32, y: f32, w: u32, h: u32) {
        use iced::advanced::image::Renderer as _;

        // Keep exact 1:1 integer scale whenever fully inside viewport; apply the tiny-skia
        // negative-origin safeguard only when a scrolled piece starts before the viewport edge.
        let scale = if x < self.viewport.x || y < self.viewport.y {
            0.99999
        } else {
            1.0
        };
        let rect = Rectangle {
            x,
            y,
            width: w as f32 * scale,
            height: h as f32 * scale,
        };
        if !rect.intersects(&self.viewport) {
            return;
        }
        self.renderer.draw_image(
            adv_image::Image {
                handle: handle.clone(),
                filter_method: adv_image::FilterMethod::Nearest,
                rotation: iced::Radians(0.0),
                border_radius: 0.0.into(),
                opacity: self.opacity,
                snap: false,
            },
            rect,
            self.viewport,
        );
    }

    #[inline]
    fn blit_trimmed(&mut self, slice: Option<&TrimmedSlice>, cell_x: f32, cell_y: f32) {
        if let Some(s) = slice {
            self.blit_1to1(
                &s.handle,
                cell_x + s.dx as f32,
                cell_y + s.dy as f32,
                s.w,
                s.h,
            );
        }
    }

    fn draw_horizontal_span(
        &mut self,
        cache: &mut NeuCache,
        style: StyleKey,
        side: EdgeSide,
        profile: Option<&EdgeProfile>,
        origin: (f32, f32),
        mut rem: u32,
    ) {
        let Some(prof) = profile else {
            return;
        };
        let mut x = origin.0;
        let y = origin.1 + prof.offset as f32;
        let h = prof.thickness();
        // Skip building strips entirely if the span lies outside the vertical viewport.
        if y + h as f32 <= self.viewport.y || y >= self.viewport.y + self.viewport.height {
            return;
        }
        while rem > 0 {
            let chunk = rem.min(MAX_SINGLE_STRIP_LEN);
            let span_rect = Rectangle {
                x,
                y,
                width: chunk as f32,
                height: h as f32,
            };
            if span_rect.intersects(&self.viewport) {
                let handle = cache.get_or_build_strip(
                    StripKey {
                        style,
                        side,
                        len: chunk,
                    },
                    prof,
                    true,
                );
                self.blit_1to1(&handle, x, y, chunk, h);
            }
            x += chunk as f32;
            rem -= chunk;
        }
    }

    fn draw_vertical_span(
        &mut self,
        cache: &mut NeuCache,
        style: StyleKey,
        side: EdgeSide,
        profile: Option<&EdgeProfile>,
        origin: (f32, f32),
        mut rem: u32,
    ) {
        let Some(prof) = profile else {
            return;
        };
        let x = origin.0 + prof.offset as f32;
        let mut y = origin.1;
        let w = prof.thickness();
        if x + w as f32 <= self.viewport.x || x >= self.viewport.x + self.viewport.width {
            return;
        }
        while rem > 0 {
            let chunk = rem.min(MAX_SINGLE_STRIP_LEN);
            let span_rect = Rectangle {
                x,
                y,
                width: w as f32,
                height: chunk as f32,
            };
            if span_rect.intersects(&self.viewport) {
                let handle = cache.get_or_build_strip(
                    StripKey {
                        style,
                        side,
                        len: chunk,
                    },
                    prof,
                    false,
                );
                self.blit_1to1(&handle, x, y, w, chunk);
            }
            y += chunk as f32;
            rem -= chunk;
        }
    }

    fn draw_atlas(
        &mut self,
        cache: &mut NeuCache,
        atlas: &SliceAtlas,
        origin: (f32, f32),
        size: (u32, u32),
    ) {
        let (x0, y0) = origin;
        let (w, h) = size;
        let pad = atlas.pad;
        let ox = x0 - pad as f32;
        let oy = y0 - pad as f32;
        let full_w = w + pad * 2;
        let full_h = h + pad * 2;
        let corner_w = pad + atlas.corner_in_x;
        let mid_w = w.saturating_sub(atlas.corner_in_x * 2);

        if atlas.is_nine_slice {
            let corner_h = pad + atlas.corner_in_y;
            let mid_h = h.saturating_sub(atlas.corner_in_y * 2);

            self.blit_trimmed(atlas.tl.as_ref(), ox, oy);
            self.blit_trimmed(atlas.tr.as_ref(), ox + (full_w - corner_w) as f32, oy);
            self.blit_trimmed(atlas.bl.as_ref(), ox, oy + (full_h - corner_h) as f32);
            self.blit_trimmed(
                atlas.br.as_ref(),
                ox + (full_w - corner_w) as f32,
                oy + (full_h - corner_h) as f32,
            );

            if mid_w > 0 {
                self.draw_horizontal_span(
                    cache,
                    atlas.key,
                    EdgeSide::Top,
                    atlas.top_profile.as_ref(),
                    (ox + corner_w as f32, oy),
                    mid_w,
                );
                self.draw_horizontal_span(
                    cache,
                    atlas.key,
                    EdgeSide::Bottom,
                    atlas.bottom_profile.as_ref(),
                    (ox + corner_w as f32, oy + (full_h - atlas.edge_h) as f32),
                    mid_w,
                );
            }
            if mid_h > 0 {
                self.draw_vertical_span(
                    cache,
                    atlas.key,
                    EdgeSide::Left,
                    atlas.left_profile.as_ref(),
                    (ox, oy + corner_h as f32),
                    mid_h,
                );
                self.draw_vertical_span(
                    cache,
                    atlas.key,
                    EdgeSide::Right,
                    atlas.right_profile.as_ref(),
                    (ox + (full_w - atlas.edge_w) as f32, oy + corner_h as f32),
                    mid_h,
                );
            }
        } else {
            // Horizontal 3-slice (endcaps + top/bottom edge strips).
            self.blit_trimmed(atlas.tl.as_ref(), ox, oy);
            self.blit_trimmed(atlas.tr.as_ref(), ox + (full_w - corner_w) as f32, oy);
            if mid_w > 0 {
                self.draw_horizontal_span(
                    cache,
                    atlas.key,
                    EdgeSide::Top,
                    atlas.top_profile.as_ref(),
                    (ox + corner_w as f32, oy),
                    mid_w,
                );
                self.draw_horizontal_span(
                    cache,
                    atlas.key,
                    EdgeSide::Bottom,
                    atlas.bottom_profile.as_ref(),
                    (ox + corner_w as f32, oy + (full_h - atlas.edge_h) as f32),
                    mid_w,
                );
            }
        }
    }
}

/// Custom container widget drawing pixel-faithful, zero-overdraw Dark Neumorphism surfaces.
pub struct NeuSurface<'a, Message> {
    content: Element<'a, Message>,
    kind: NeuKind,
    radius: f32,
    depth: f32,
    padding: Padding,
    width: Length,
    height: Length,
    opacity: f32,
    focused: bool,
    active: bool,
    selected: bool,
    borderless: bool,
    opaque_plate: bool,
    overlay_bevel: bool,
}

impl<'a, Message> NeuSurface<'a, Message> {
    pub fn new(content: impl Into<Element<'a, Message>>, kind: NeuKind) -> Self {
        let radius = match kind {
            NeuKind::RaisedStrong => ThemeTokens::CARD_RADIUS,
            NeuKind::RaisedSoft | NeuKind::InsetSdf => ThemeTokens::CONTROL_RADIUS,
        };
        Self {
            content: content.into(),
            kind,
            radius,
            depth: 7.0,
            padding: Padding::ZERO,
            width: Length::Shrink,
            height: Length::Shrink,
            opacity: 1.0,
            focused: false,
            active: false,
            selected: false,
            borderless: false,
            opaque_plate: false,
            overlay_bevel: false,
        }
    }

    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    pub fn depth(mut self, depth: f32) -> Self {
        self.depth = depth.max(1.0);
        self
    }

    pub fn padding(mut self, padding: impl Into<Padding>) -> Self {
        self.padding = padding.into();
        self
    }

    pub fn width(mut self, width: impl Into<Length>) -> Self {
        self.width = width.into();
        self
    }

    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    pub fn focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn borderless(mut self, borderless: bool) -> Self {
        self.borderless = borderless;
        self
    }

    /// Fill the plate interior with `ThemeTokens::SURFACE`. Enable ONLY for floating overlays
    /// (`Toast`, `Modal`) drawn over non-`SURFACE` backdrops or content.
    pub fn opaque_plate(mut self, opaque: bool) -> Self {
        self.opaque_plate = opaque;
        self
    }

    /// Draw the SDF bevel AFTER the child content. Safe for inset controls whose child uses an
    /// opaque `ThemeTokens::SURFACE` background (`tiny-skia` `memset2d` fast path) and keeps its
    /// text inside the zero-alpha interior padding of the bevel.
    pub fn overlay_bevel(mut self, overlay: bool) -> Self {
        self.overlay_bevel = overlay;
        self
    }

    fn effective_border(&self) -> Option<Color> {
        match self.kind {
            NeuKind::RaisedStrong | NeuKind::RaisedSoft => {
                if self.focused {
                    Some(ThemeTokens::ACCENT)
                } else if self.selected {
                    Some(ThemeTokens::ACCENT_BORDER)
                } else if self.borderless {
                    None
                } else {
                    Some(ThemeTokens::DIVIDER)
                }
            }
            NeuKind::InsetSdf => {
                if self.focused {
                    Some(ThemeTokens::ACCENT)
                } else if self.selected {
                    Some(ThemeTokens::ACCENT_BORDER)
                } else {
                    None
                }
            }
        }
    }
}

pub fn neu_raised_strong<'a, Message>(
    content: impl Into<Element<'a, Message>>,
) -> NeuSurface<'a, Message> {
    NeuSurface::new(content, NeuKind::RaisedStrong)
}

pub fn neu_raised_soft<'a, Message>(
    content: impl Into<Element<'a, Message>>,
) -> NeuSurface<'a, Message> {
    NeuSurface::new(content, NeuKind::RaisedSoft)
}

pub fn neu_inset_sdf<'a, Message>(
    content: impl Into<Element<'a, Message>>,
) -> NeuSurface<'a, Message> {
    NeuSurface::new(content, NeuKind::InsetSdf)
}

impl<'a, Message> Widget<Message, iced::Theme, iced::Renderer> for NeuSurface<'a, Message> {
    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.content.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.content.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.width, self.height)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::padded(limits, self.width, self.height, self.padding, |inner| {
            self.content
                .as_widget_mut()
                .layout(&mut tree.children[0], renderer, inner)
        })
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget_mut().operate(
                &mut tree.children[0],
                child_layout,
                renderer,
                operation,
            );
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        if let Some(child_layout) = layout.children().next() {
            self.content.as_widget_mut().update(
                &mut tree.children[0],
                event,
                child_layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        layout
            .children()
            .next()
            .map(|child_layout| {
                self.content.as_widget().mouse_interaction(
                    &tree.children[0],
                    child_layout,
                    cursor,
                    viewport,
                    renderer,
                )
            })
            .unwrap_or(mouse::Interaction::None)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        use iced::advanced::Renderer as _;

        let bounds = layout.bounds();
        let x0 = bounds.x.round();
        let y0 = bounds.y.round();
        let w = bounds.width.round().max(1.0) as u32;
        let h = bounds.height.round().max(1.0) as u32;
        let radius_tenths = (self.radius * 10.0).round() as u16;
        let depth_tenths = if self.kind == NeuKind::InsetSdf {
            (self.depth * 10.0).round() as u16
        } else {
            0
        };
        let border_rgba = self.effective_border().map(color_to_rgba8);

        // Floating overlays (`Toast`, `Modal`) sit above non-SURFACE pixels, so fill their plate once.
        if self.opaque_plate {
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle {
                        x: x0,
                        y: y0,
                        width: w as f32,
                        height: h as f32,
                    },
                    border: Border {
                        color: Color::TRANSPARENT,
                        width: 0.0,
                        radius: self.radius.into(),
                    },
                    shadow: Shadow::default(),
                    snap: false,
                },
                Background::Color(ThemeTokens::SURFACE),
            );
        }

        if self.overlay_bevel
            && let Some(child_layout) = layout.children().next()
        {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                child_layout,
                cursor,
                viewport,
            );
        }

        let mut blit = BlitCtx {
            renderer,
            opacity: self.opacity,
            viewport: *viewport,
        };

        if let Some(params) = self.kind.shadow_params() {
            let corner_in = self.radius.ceil() as u32 + params.max_offset + 1;
            let outer_bounds = Rectangle {
                x: x0 - params.pad as f32,
                y: y0 - params.pad as f32,
                width: (w + params.pad * 2) as f32,
                height: (h + params.pad * 2) as f32,
            };
            if outer_bounds.intersects(viewport) {
                if w >= corner_in * 2 && h >= corner_in * 2 {
                    let key = StyleKey {
                        kind: self.kind,
                        radius_tenths,
                        depth_tenths: 0,
                        active: false,
                        selected: self.selected,
                        border_rgba,
                        fixed_h: 0,
                    };
                    NEU_CACHE.with(|c| {
                        let mut cache = c.borrow_mut();
                        let atlas =
                            cache.get_or_build_atlas(key, || build_raised_atlas(key, params));
                        blit.draw_atlas(&mut cache, &atlas, (x0, y0), (w, h));
                    });
                } else if w >= corner_in * 2 && h <= 96 {
                    let key = StyleKey {
                        kind: self.kind,
                        radius_tenths,
                        depth_tenths: 0,
                        active: false,
                        selected: self.selected,
                        border_rgba,
                        fixed_h: h,
                    };
                    NEU_CACHE.with(|c| {
                        let mut cache = c.borrow_mut();
                        let atlas =
                            cache.get_or_build_atlas(key, || build_raised_atlas(key, params));
                        blit.draw_atlas(&mut cache, &atlas, (x0, y0), (w, h));
                    });
                } else {
                    let fkey = FallbackKey {
                        style: StyleKey {
                            kind: self.kind,
                            radius_tenths,
                            depth_tenths: 0,
                            active: false,
                            selected: self.selected,
                            border_rgba,
                            fixed_h: 0,
                        },
                        w,
                        h,
                    };
                    let full_w = w + params.pad * 2;
                    let full_h = h + params.pad * 2;
                    let slice = NEU_CACHE.with(|c| {
                        c.borrow_mut().get_or_build_fallback(fkey, || {
                            let bx = w as f32 * 0.5;
                            let by = h as f32 * 0.5;
                            let geom = BoxGeom {
                                cx: params.pad as f32 + bx,
                                cy: params.pad as f32 + by,
                                bx,
                                by,
                                r: self.radius.min(bx).min(by),
                            };
                            let bf = border_rgba.map(rgba8_to_f32);
                            rasterize_trimmed_rect(0, 0, full_w, full_h, |x, y| {
                                raised_pixel(x, y, geom, params, self.selected, bf)
                            })
                        })
                    });
                    blit.blit_trimmed(
                        slice.as_ref(),
                        x0 - params.pad as f32,
                        y0 - params.pad as f32,
                    );
                }
            }
        } else {
            let pad = if self.active || self.selected {
                INSET_GLOW_PAD
            } else {
                0
            };
            let outer_bounds = Rectangle {
                x: x0 - pad as f32,
                y: y0 - pad as f32,
                width: (w + pad * 2) as f32,
                height: (h + pad * 2) as f32,
            };
            if outer_bounds.intersects(viewport) {
                let decay = (self.depth * 0.88).max(1.0);
                let reach = ((decay * 3.9).ceil() as u32 + 2)
                    .max(if self.active || self.selected { 10 } else { 2 });
                let corner_in = self.radius.ceil() as u32 + reach;
                if w >= corner_in * 2 && h >= corner_in * 2 {
                    let key = StyleKey {
                        kind: NeuKind::InsetSdf,
                        radius_tenths,
                        depth_tenths,
                        active: self.active,
                        selected: self.selected,
                        border_rgba,
                        fixed_h: 0,
                    };
                    NEU_CACHE.with(|c| {
                        let mut cache = c.borrow_mut();
                        let atlas = cache.get_or_build_atlas(key, || build_inset_atlas(key));
                        blit.draw_atlas(&mut cache, &atlas, (x0, y0), (w, h));
                    });
                } else if w >= corner_in * 2 && h <= 96 {
                    let key = StyleKey {
                        kind: NeuKind::InsetSdf,
                        radius_tenths,
                        depth_tenths,
                        active: self.active,
                        selected: self.selected,
                        border_rgba,
                        fixed_h: h,
                    };
                    NEU_CACHE.with(|c| {
                        let mut cache = c.borrow_mut();
                        let atlas = cache.get_or_build_atlas(key, || build_inset_atlas(key));
                        blit.draw_atlas(&mut cache, &atlas, (x0, y0), (w, h));
                    });
                } else {
                    let fkey = FallbackKey {
                        style: StyleKey {
                            kind: NeuKind::InsetSdf,
                            radius_tenths,
                            depth_tenths,
                            active: self.active,
                            selected: self.selected,
                            border_rgba,
                            fixed_h: 0,
                        },
                        w,
                        h,
                    };
                    let full_w = w + pad * 2;
                    let full_h = h + pad * 2;
                    let slice = NEU_CACHE.with(|c| {
                        c.borrow_mut().get_or_build_fallback(fkey, || {
                            let bx = (w as f32 * 0.5 - 0.75).max(1.0);
                            let by = (h as f32 * 0.5 - 0.75).max(1.0);
                            let geom = BoxGeom {
                                cx: pad as f32 + w as f32 * 0.5,
                                cy: pad as f32 + h as f32 * 0.5,
                                bx,
                                by,
                                r: self.radius.min(bx).min(by),
                            };
                            let bf = border_rgba.map(rgba8_to_f32);
                            rasterize_trimmed_rect(0, 0, full_w, full_h, |x, y| {
                                inset_pixel(x, y, geom, self.depth, self.active, self.selected, bf)
                            })
                        })
                    });
                    blit.blit_trimmed(slice.as_ref(), x0 - pad as f32, y0 - pad as f32);
                }
            }
        }

        if !self.overlay_bevel
            && let Some(child_layout) = layout.children().next()
        {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                child_layout,
                cursor,
                viewport,
            );
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        layout.children().next().and_then(|child_layout| {
            self.content.as_widget_mut().overlay(
                &mut tree.children[0],
                child_layout,
                renderer,
                viewport,
                translation,
            )
        })
    }
}

impl<'a, Message: 'a> From<NeuSurface<'a, Message>> for Element<'a, Message> {
    fn from(surface: NeuSurface<'a, Message>) -> Self {
        Self::new(surface)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunked_span_covers_exact_length_without_overlap() {
        for total in [0u32, 1, 2, 7, 15, 63, 255, 513, 1024, 1025, 2500] {
            let mut rem = total;
            let mut sum = 0u32;
            while rem > 0 {
                let chunk = rem.min(MAX_SINGLE_STRIP_LEN);
                assert!(chunk > 0 && chunk <= MAX_SINGLE_STRIP_LEN);
                sum += chunk;
                rem -= chunk;
            }
            assert_eq!(sum, total);
        }
    }

    #[test]
    fn raised_and_inset_interior_pixels_are_transparent() {
        let p = NeuKind::RaisedStrong.shadow_params().unwrap();
        let center_raised = raised_pixel(
            100.5,
            100.5,
            BoxGeom {
                cx: 100.0,
                cy: 100.0,
                bx: 80.0,
                by: 80.0,
                r: 22.0,
            },
            p,
            false,
            None,
        );
        assert_eq!(center_raised, [0, 0, 0, 0]);

        let center_inset = inset_pixel(
            100.5,
            100.5,
            BoxGeom {
                cx: 100.0,
                cy: 100.0,
                bx: 80.0,
                by: 40.0,
                r: 12.0,
            },
            3.0,
            false,
            false,
            None,
        );
        assert_eq!(center_inset, [0, 0, 0, 0]);
    }

    #[test]
    fn alpha_only_inset_bevel_matches_surface_compositing() {
        let geom = BoxGeom {
            cx: 100.0,
            cy: 50.0,
            bx: 80.0,
            by: 20.0,
            r: 10.0,
        };
        let surf = (ThemeTokens::SURFACE.r * 255.0 + 0.5) as i32;
        // Top bevel (dark side): composited pixel must be strictly darker than SURFACE.
        let top = inset_pixel(100.5, 31.5, geom, 3.0, false, false, None);
        assert!(
            top[3] > 0 && top[3] < 255,
            "non-active bevel uses alpha shading"
        );
        assert_eq!([top[0], top[1], top[2]], [0, 0, 0]);
        let comp_top = (surf * (255 - top[3] as i32) + 127) / 255;
        assert!(comp_top < surf);

        // Bottom bevel (light side): composited pixel must be strictly lighter than SURFACE.
        let bot = inset_pixel(100.5, 68.5, geom, 3.0, false, false, None);
        assert!(bot[3] > 0 && bot[3] < 255);
        assert_eq!([bot[0], bot[1], bot[2]], [255, 255, 255]);
        let comp_bot = (255 * bot[3] as i32 + surf * (255 - bot[3] as i32) + 127) / 255;
        assert!(comp_bot > surf);
    }

    #[test]
    fn trimmed_profile_preserves_every_nonzero_pixel_position() {
        let p = NeuKind::RaisedStrong.shadow_params().unwrap();
        let key = StyleKey {
            kind: NeuKind::RaisedStrong,
            radius_tenths: 220,
            depth_tenths: 0,
            active: false,
            selected: false,
            border_rgba: None,
            fixed_h: 0,
        };
        let atlas = build_raised_atlas(key, p);
        let top = atlas.top_profile.as_ref().expect("top profile");
        assert!(
            top.thickness() < atlas.edge_h,
            "top profile should trim outer transparent rows"
        );
        assert!(
            top.offset > 0,
            "top profile should skip leading zero-alpha rows"
        );
        assert_ne!(top.pixels[0][3], 0);
        assert_ne!(top.pixels[top.pixels.len() - 1][3], 0);
    }

    #[test]
    fn strip_cache_remains_bounded_under_resize_churn() {
        let mut cache = NeuCache::new();
        let style = StyleKey {
            kind: NeuKind::InsetSdf,
            radius_tenths: 100,
            depth_tenths: 30,
            active: false,
            selected: false,
            border_rgba: None,
            fixed_h: 38,
        };
        let prof = EdgeProfile {
            offset: 0,
            pixels: vec![[12, 12, 12, 255]; 8],
        };
        for len in 1..=(MAX_STRIP_ENTRIES as u32 + 40) {
            let _ = cache.get_or_build_strip(
                StripKey {
                    style,
                    side: EdgeSide::Top,
                    len,
                },
                &prof,
                true,
            );
        }
        assert!(cache.strips.len() <= MAX_STRIP_ENTRIES);
    }
}
