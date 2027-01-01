//! Headless Visual Testing & Screenshot Framework for `tally`.
//!
//! Features:
//! - Pure-Rust `SoftwareRenderer` that consumes `egui::FullOutput` (including full & partial
//!   `TexturesDelta` updates and `ClippedPrimitive` triangle meshes) and writes real RGBA8 PNGs.
//! - Rich realistic Canadian personal-finance fixture seeder (`seed_visual_test_db`).
//! - Automated geometry, visual non-blank, and horizontal layout/overflow audit (`LayoutAuditReport`)
//!   serialized to `target/visual_tests/audit_report.json`.
//! - Comprehensive screenshot matrix across 3 viewport sizes (`960x640`, `1280x820`, `1920x1080`),
//!   all 7 screens + Spending sub-tabs, modal/overlay states, and Dark/Light themes.

use chrono::NaiveDate;
use egui::{Color32, Pos2, Rect, TextureId, Vec2};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Instant;
use tally::categorize::CascadeStats;
use tally::config::AppConfig;
use tally::crypto::{KeySource, MasterKey};
use tally::db::{Database, NewTransaction};
use tally::import::pipeline::ImportSummary;
use tally::models::{AccountType, AssetKind, CategorySource, Goal, GoalAssumptions};
use tally::ui::import_screen::{ImportEntryStatus, ImportLogEntry};
use tally::ui::spending_screen::SpendingSubTab;
use tally::ui::theme::apply_theme;
use tally::ui::{BackgroundJobProgress, FinanceApp, Screen};

// ============================================================================
// Pure-Rust Software Rasterizer for egui::FullOutput -> RGBA8 PNG
// ============================================================================

#[derive(Debug, Clone)]
struct SoftwareTexture {
    width: usize,
    height: usize,
    /// Premultiplied sRGBA8 texels matching `egui::Color32::to_array()`.
    pixels: Vec<[u8; 4]>,
}

impl SoftwareTexture {
    fn sample_nearest(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [255, 255, 255, 255];
        }
        let x =
            ((u * self.width as f32).floor() as isize).clamp(0, self.width as isize - 1) as usize;
        let y =
            ((v * self.height as f32).floor() as isize).clamp(0, self.height as isize - 1) as usize;
        self.pixels[y * self.width + x]
    }

    fn sample_bilinear(&self, u: f32, v: f32) -> [u8; 4] {
        if self.width == 0 || self.height == 0 {
            return [255, 255, 255, 255];
        }
        let max_x = (self.width - 1) as f32;
        let max_y = (self.height - 1) as f32;
        let fx = (u * self.width as f32 - 0.5).clamp(0.0, max_x);
        let fy = (v * self.height as f32 - 0.5).clamp(0.0, max_y);

        let x0 = fx.floor() as usize;
        let y0 = fy.floor() as usize;
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);

        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let p00 = self.pixels[y0 * self.width + x0];
        let p10 = self.pixels[y0 * self.width + x1];
        let p01 = self.pixels[y1 * self.width + x0];
        let p11 = self.pixels[y1 * self.width + x1];

        let w00 = (1.0 - tx) * (1.0 - ty);
        let w10 = tx * (1.0 - ty);
        let w01 = (1.0 - tx) * ty;
        let w11 = tx * ty;

        let blend = |ch: usize| -> u8 {
            let val = p00[ch] as f32 * w00
                + p10[ch] as f32 * w10
                + p01[ch] as f32 * w01
                + p11[ch] as f32 * w11;
            val.round().clamp(0.0, 255.0) as u8
        };

        [blend(0), blend(1), blend(2), blend(3)]
    }
}

/// Pure-Rust software renderer for `egui` textures and tessellated triangle meshes.
#[derive(Default)]
pub struct SoftwareRenderer {
    textures: HashMap<TextureId, SoftwareTexture>,
}

impl SoftwareRenderer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Apply `textures_delta.set` BEFORE rasterizing the current frame.
    /// Supports both full texture replacement (`pos == None`) and sub-rectangle updates (`pos == Some([px, py])`).
    pub fn apply_textures_set(&mut self, delta: &mut egui::TexturesDelta) {
        for (id, image_deltas) in delta.set.drain() {
            for image_delta in image_deltas {
                let (src_w, src_h, src_pixels): (usize, usize, Vec<[u8; 4]>) =
                    match &image_delta.image {
                        egui::ImageData::Color(color_img) => (
                            color_img.width(),
                            color_img.height(),
                            color_img.pixels().iter().map(|c| c.to_array()).collect(),
                        ),
                    };

                if let Some([px, py]) = image_delta.pos {
                    if let Some(existing) = self.textures.get_mut(&id) {
                        let copy_w = src_w.min(existing.width.saturating_sub(px));
                        let copy_h = src_h.min(existing.height.saturating_sub(py));
                        for row in 0..copy_h {
                            let src_row_start = row * src_w;
                            let dst_row_start = (py + row) * existing.width + px;
                            existing.pixels[dst_row_start..dst_row_start + copy_w].copy_from_slice(
                                &src_pixels[src_row_start..src_row_start + copy_w],
                            );
                        }
                    } else {
                        // Fallback: allocate a texture large enough if a partial delta arrived first.
                        let w = px + src_w;
                        let h = py + src_h;
                        let mut pixels = vec![[0u8; 4]; w * h];
                        for row in 0..src_h {
                            let src_row_start = row * src_w;
                            let dst_row_start = (py + row) * w + px;
                            pixels[dst_row_start..dst_row_start + src_w]
                                .copy_from_slice(&src_pixels[src_row_start..src_row_start + src_w]);
                        }
                        self.textures.insert(
                            id,
                            SoftwareTexture {
                                width: w,
                                height: h,
                                pixels,
                            },
                        );
                    }
                } else {
                    self.textures.insert(
                        id,
                        SoftwareTexture {
                            width: src_w,
                            height: src_h,
                            pixels: src_pixels,
                        },
                    );
                }
            }
        }
    }

    /// Apply `textures_delta.free` AFTER rasterizing the current frame.
    pub fn apply_textures_free(&mut self, delta: &mut egui::TexturesDelta) {
        for id in delta.free.drain() {
            self.textures.remove(&id);
        }
    }

    /// Rasterize tessellated `ClippedPrimitive`s into an RGBA8 framebuffer (`width * height * 4` bytes).
    pub fn render_primitives(
        &self,
        width: usize,
        height: usize,
        pixels_per_point: f32,
        bg_color: Color32,
        primitives: &[egui::ClippedPrimitive],
    ) -> Vec<u8> {
        let bg = [bg_color.r(), bg_color.g(), bg_color.b(), 255u8];
        let mut fb: Vec<[u8; 4]> = vec![bg; width * height];

        for clipped in primitives {
            let egui::epaint::Primitive::Mesh(mesh) = &clipped.primitive else {
                continue;
            };
            if mesh.indices.len() < 3 || mesh.vertices.is_empty() {
                continue;
            }

            let clip_min_x = (clipped.clip_rect.min.x * pixels_per_point)
                .floor()
                .max(0.0) as i32;
            let clip_min_y = (clipped.clip_rect.min.y * pixels_per_point)
                .floor()
                .max(0.0) as i32;
            let clip_max_x = (clipped.clip_rect.max.x * pixels_per_point)
                .ceil()
                .min(width as f32) as i32;
            let clip_max_y = (clipped.clip_rect.max.y * pixels_per_point)
                .ceil()
                .min(height as f32) as i32;

            if clip_min_x >= clip_max_x || clip_min_y >= clip_max_y {
                continue;
            }

            let tex = self.textures.get(&mesh.texture_id);

            for tri in mesh.indices.as_chunks::<3>().0 {
                let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
                if i0 >= mesh.vertices.len()
                    || i1 >= mesh.vertices.len()
                    || i2 >= mesh.vertices.len()
                {
                    continue;
                }

                let v0 = mesh.vertices[i0];
                let mut v1 = mesh.vertices[i1];
                let mut v2 = mesh.vertices[i2];

                // Fast skip completely transparent triangles.
                if v0.color.a() == 0 && v1.color.a() == 0 && v2.color.a() == 0 {
                    continue;
                }

                let x0 = v0.pos.x * pixels_per_point;
                let y0 = v0.pos.y * pixels_per_point;
                let mut x1 = v1.pos.x * pixels_per_point;
                let mut y1 = v1.pos.y * pixels_per_point;
                let mut x2 = v2.pos.x * pixels_per_point;
                let mut y2 = v2.pos.y * pixels_per_point;

                let mut area = edge_fn(x0, y0, x1, y1, x2, y2);
                if area.abs() < 1e-5 {
                    continue;
                }

                // Ensure positive winding so inside test is uniformly w0 >= 0 && w1 >= 0 && w2 >= 0.
                if area < 0.0 {
                    std::mem::swap(&mut v1, &mut v2);
                    std::mem::swap(&mut x1, &mut x2);
                    std::mem::swap(&mut y1, &mut y2);
                    area = -area;
                }

                let min_x = x0.min(x1).min(x2).floor().max(clip_min_x as f32) as i32;
                let min_y = y0.min(y1).min(y2).floor().max(clip_min_y as f32) as i32;
                let max_x = x0.max(x1).max(x2).ceil().min(clip_max_x as f32) as i32 - 1;
                let max_y = y0.max(y1).max(y2).ceil().min(clip_max_y as f32) as i32 - 1;

                if min_x > max_x || min_y > max_y {
                    continue;
                }

                let uniform_color = v0.color == v1.color && v1.color == v2.color;
                let constant_uv = v0.uv == v1.uv && v1.uv == v2.uv;

                // Incremental edge-function deltas for pixel center stepping.
                // edge_fn(ax, ay, bx, by, px, py) = (px - ax)*(by - ay) - (py - ay)*(bx - ax)
                let dx0 = y2 - y1;
                let dy0 = x1 - x2;
                let dx1 = y0 - y2;
                let dy1 = x2 - x0;
                let dx2 = y1 - y0;
                let dy2 = x0 - x1;

                let start_px = min_x as f32 + 0.5;
                let start_py = min_y as f32 + 0.5;

                let mut row_w0 = edge_fn(x1, y1, x2, y2, start_px, start_py);
                let mut row_w1 = edge_fn(x2, y2, x0, y0, start_px, start_py);
                let mut row_w2 = edge_fn(x0, y0, x1, y1, start_px, start_py);

                if uniform_color && constant_uv {
                    // Fast path for solid-color untextured triangles (panels, frames, cards, bars, lines).
                    let tex_px = tex
                        .map(|t| t.sample_nearest(v0.uv.x, v0.uv.y))
                        .unwrap_or([255, 255, 255, 255]);
                    let src = modulate_premul(v0.color.to_array(), tex_px);
                    if src[3] == 0 {
                        continue;
                    }

                    if src[3] == 255 {
                        let opaque = [src[0], src[1], src[2], 255];
                        for py in min_y..=max_y {
                            if let Some((xs, xe)) =
                                scanline_span(min_x, max_x, row_w0, dx0, row_w1, dx1, row_w2, dx2)
                            {
                                let row_off = py as usize * width;
                                fb[row_off + xs..=row_off + xe].fill(opaque);
                            }
                            row_w0 += dy0;
                            row_w1 += dy1;
                            row_w2 += dy2;
                        }
                    } else {
                        for py in min_y..=max_y {
                            if let Some((xs, xe)) =
                                scanline_span(min_x, max_x, row_w0, dx0, row_w1, dx1, row_w2, dx2)
                            {
                                let row_off = py as usize * width;
                                for dst in &mut fb[row_off + xs..=row_off + xe] {
                                    *dst = blend_premul_over(src, *dst);
                                }
                            }
                            row_w0 += dy0;
                            row_w1 += dy1;
                            row_w2 += dy2;
                        }
                    }
                    continue;
                }

                // General path: textured glyphs (bilinear) and/or per-vertex color interpolation.
                let inv_area = 1.0 / area;
                let c0 = v0.color.to_array();
                let c1 = v1.color.to_array();
                let c2 = v2.color.to_array();

                for py in min_y..=max_y {
                    let mut w0 = row_w0;
                    let mut w1 = row_w1;
                    let mut w2 = row_w2;
                    let row_off = py as usize * width;

                    for px in min_x..=max_x {
                        if w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0 {
                            let b0 = w0 * inv_area;
                            let b1 = w1 * inv_area;
                            let b2 = w2 * inv_area;

                            let v_col = if uniform_color {
                                c0
                            } else {
                                [
                                    (c0[0] as f32 * b0 + c1[0] as f32 * b1 + c2[0] as f32 * b2)
                                        .round()
                                        .clamp(0.0, 255.0)
                                        as u8,
                                    (c0[1] as f32 * b0 + c1[1] as f32 * b1 + c2[1] as f32 * b2)
                                        .round()
                                        .clamp(0.0, 255.0)
                                        as u8,
                                    (c0[2] as f32 * b0 + c1[2] as f32 * b1 + c2[2] as f32 * b2)
                                        .round()
                                        .clamp(0.0, 255.0)
                                        as u8,
                                    (c0[3] as f32 * b0 + c1[3] as f32 * b1 + c2[3] as f32 * b2)
                                        .round()
                                        .clamp(0.0, 255.0)
                                        as u8,
                                ]
                            };

                            if v_col[3] > 0 {
                                let tex_px = match tex {
                                    Some(t) if !constant_uv => {
                                        let u = v0.uv.x * b0 + v1.uv.x * b1 + v2.uv.x * b2;
                                        let v = v0.uv.y * b0 + v1.uv.y * b1 + v2.uv.y * b2;
                                        t.sample_bilinear(u, v)
                                    }
                                    Some(t) => t.sample_nearest(v0.uv.x, v0.uv.y),
                                    None => [255, 255, 255, 255],
                                };

                                let src = modulate_premul(v_col, tex_px);
                                if src[3] > 0 {
                                    let dst = &mut fb[row_off + px as usize];
                                    *dst = if src[3] == 255 {
                                        [src[0], src[1], src[2], 255]
                                    } else {
                                        blend_premul_over(src, *dst)
                                    };
                                }
                            }
                        }

                        w0 += dx0;
                        w1 += dx1;
                        w2 += dx2;
                    }

                    row_w0 += dy0;
                    row_w1 += dy1;
                    row_w2 += dy2;
                }
            }
        }

        let mut bytes = Vec::with_capacity(width * height * 4);
        for px in fb {
            bytes.extend_from_slice(&px);
        }
        bytes
    }
}

#[inline(always)]
fn edge_fn(ax: f32, ay: f32, bx: f32, by: f32, px: f32, py: f32) -> f32 {
    (px - ax) * (by - ay) - (py - ay) * (bx - ax)
}

/// Computes the exact inclusive pixel column span `[x_start, x_end]` along a scanline
/// where all three edge functions `row_w + (x - min_x) * dx >= 0.0`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn scanline_span(
    min_x: i32,
    max_x: i32,
    w0: f32,
    dx0: f32,
    w1: f32,
    dx1: f32,
    w2: f32,
    dx2: f32,
) -> Option<(usize, usize)> {
    let mut lo = 0.0_f32;
    let mut hi = (max_x - min_x) as f32;

    for (w, dx) in [(w0, dx0), (w1, dx1), (w2, dx2)] {
        if dx > 0.0 {
            lo = lo.max((-w) / dx);
        } else if dx < 0.0 {
            hi = hi.min((-w) / dx);
        } else if w < 0.0 {
            return None;
        }
    }

    let start = lo.ceil() as i32;
    let end = hi.floor() as i32;
    if start > end {
        return None;
    }
    let xs = (min_x + start).max(min_x);
    let xe = (min_x + end).min(max_x);
    if xs <= xe {
        Some((xs as usize, xe as usize))
    } else {
        None
    }
}

#[inline(always)]
fn modulate_premul(v: [u8; 4], t: [u8; 4]) -> [u8; 4] {
    [
        ((v[0] as u16 * t[0] as u16 + 127) / 255) as u8,
        ((v[1] as u16 * t[1] as u16 + 127) / 255) as u8,
        ((v[2] as u16 * t[2] as u16 + 127) / 255) as u8,
        ((v[3] as u16 * t[3] as u16 + 127) / 255) as u8,
    ]
}

#[inline(always)]
fn blend_premul_over(src: [u8; 4], dst: [u8; 4]) -> [u8; 4] {
    let inv_a = (255u16).saturating_sub(src[3] as u16);
    let r = (src[0] as u16 + (dst[0] as u16 * inv_a + 127) / 255).min(255) as u8;
    let g = (src[1] as u16 + (dst[1] as u16 * inv_a + 127) / 255).min(255) as u8;
    let b = (src[2] as u16 + (dst[2] as u16 * inv_a + 127) / 255).min(255) as u8;
    [r, g, b, 255]
}

fn write_rgba_png(path: &Path, width: u32, height: u32, rgba: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create screenshot output dir");
    }
    let file = File::create(path).expect("create png file");
    let writer = BufWriter::new(file);
    let mut encoder = png::Encoder::new(writer, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut png_writer = encoder.write_header().expect("write png header");
    png_writer
        .write_image_data(rgba)
        .expect("write png image data");
}

// ============================================================================
// Automated Layout, Geometry & Overflow Audit Structures
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct ClippedBoxWarning {
    pub clip_rect: [f32; 4],
    pub mesh_bounds: [f32; 4],
    pub overflow_right_px: f32,
    pub overflow_bottom_px: f32,
    pub vertex_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct FrameAuditEntry {
    pub screenshot_path: String,
    pub screen_name: String,
    pub theme: String,
    pub width: u32,
    pub height: u32,
    pub primitive_count: usize,
    pub triangle_count: usize,
    pub distinct_colors_sampled: usize,
    pub pixel_luma_stddev: f64,
    pub central_panel_max_x: f32,
    pub viewport_width: f32,
    pub horizontal_overflow_px: f32,
    pub clipped_warnings: Vec<ClippedBoxWarning>,
    pub render_ms: u128,
}

#[derive(Debug, Clone, Serialize)]
pub struct LayoutAuditReport {
    pub total_screenshots: usize,
    pub total_render_ms: u128,
    pub total_clipped_warnings: usize,
    pub frames: Vec<FrameAuditEntry>,
}

struct GeometryStats {
    primitive_count: usize,
    triangle_count: usize,
    central_panel_max_x: f32,
    horizontal_overflow_px: f32,
    clipped_warnings: Vec<ClippedBoxWarning>,
}

fn audit_primitives(
    primitives: &[egui::ClippedPrimitive],
    viewport_width: f32,
    viewport_height: f32,
    screen_name: &str,
) -> GeometryStats {
    let sidebar_width = if viewport_width < 1024.0 {
        168.0_f32
    } else {
        196.0_f32
    };

    let mut triangle_count = 0usize;
    let mut central_panel_max_x = sidebar_width;
    let mut horizontal_overflow_px = 0.0_f32;
    let mut clipped_warnings = Vec::new();

    for (prim_idx, clipped) in primitives.iter().enumerate() {
        let egui::epaint::Primitive::Mesh(mesh) = &clipped.primitive else {
            continue;
        };

        // 1) Assert zero NaN/infinite vertex positions.
        for (v_idx, v) in mesh.vertices.iter().enumerate() {
            assert!(
                v.pos.x.is_finite() && v.pos.y.is_finite(),
                "Non-finite vertex position on screen '{}' primitive #{} vertex #{}: {:?}",
                screen_name,
                prim_idx,
                v_idx,
                v.pos
            );
            assert!(
                v.uv.x.is_finite() && v.uv.y.is_finite(),
                "Non-finite vertex UV on screen '{}' primitive #{} vertex #{}: {:?}",
                screen_name,
                prim_idx,
                v_idx,
                v.uv
            );
        }

        triangle_count += mesh.indices.len() / 3;
        if mesh.vertices.is_empty() {
            continue;
        }

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for v in &mesh.vertices {
            min_x = min_x.min(v.pos.x);
            min_y = min_y.min(v.pos.y);
            max_x = max_x.max(v.pos.x);
            max_y = max_y.max(v.pos.y);
        }

        // Measure CentralPanel content horizontal bounds (excluding full-screen backdrop/modal fills
        // that start at x = 0 and excluding scrolled-offscreen horizontal areas).
        let is_central_content =
            clipped.clip_rect.min.x >= sidebar_width - 2.0 && clipped.clip_rect.width() > 20.0;
        if is_central_content {
            let visible_max_x = max_x.min(clipped.clip_rect.max.x);
            central_panel_max_x = central_panel_max_x.max(visible_max_x);
            // Content inside an intentional horizontal ScrollArea (or any bounded inner
            // container) is clipped to a region whose right edge sits strictly inside the
            // viewport; the user scrolls to reveal the rest, so it is by design. Genuine
            // overflow is content clipped only by full-width containers (the central panel
            // or a vertical scroll area), whose clip reaches the viewport edge: those
            // meshes bleed off the window edge and inflate ancestor widths.
            // Threshold 4px: the central panel frame paints at content+inner_margin+stroke,
            // so its solid background fill structurally overhangs the viewport by up to
            // ~2.5px (stroke + pixel rounding) whenever content legitimately fills the full
            // width. Genuine layout defects in this app are an order of magnitude larger.
            let bounded_inside_viewport = clipped.clip_rect.max.x < viewport_width - 2.0;
            if max_x > viewport_width + 4.0 && !bounded_inside_viewport {
                let over_r = max_x - viewport_width;
                horizontal_overflow_px = horizontal_overflow_px.max(over_r);
                let over_b = (max_y - viewport_height).max(0.0);
                // Keep report concise by capping per-frame warnings to the worst 12.
                if clipped_warnings.len() < 12 {
                    clipped_warnings.push(ClippedBoxWarning {
                        clip_rect: [
                            clipped.clip_rect.min.x,
                            clipped.clip_rect.min.y,
                            clipped.clip_rect.max.x,
                            clipped.clip_rect.max.y,
                        ],
                        mesh_bounds: [min_x, min_y, max_x, max_y],
                        overflow_right_px: (over_r * 10.0).round() / 10.0,
                        overflow_bottom_px: (over_b * 10.0).round() / 10.0,
                        vertex_count: mesh.vertices.len(),
                    });
                }
            }
        }
    }

    // 2) Assert non-empty rendered geometry.
    assert!(
        triangle_count > 50,
        "Screen '{}' rendered too few triangles ({} <= 50)",
        screen_name,
        triangle_count
    );

    GeometryStats {
        primitive_count: primitives.len(),
        triangle_count,
        central_panel_max_x: (central_panel_max_x * 10.0).round() / 10.0,
        horizontal_overflow_px: (horizontal_overflow_px * 10.0).round() / 10.0,
        clipped_warnings,
    }
}

fn audit_pixel_variance(rgba: &[u8], screen_name: &str) -> (usize, f64) {
    let mut distinct: HashSet<[u8; 3]> = HashSet::new();
    let mut sum = 0.0_f64;
    let mut sum_sq = 0.0_f64;
    let mut count = 0u64;

    // Stride by 4 pixels (16 bytes) for rapid full-frame sampling while staying exact enough for variance.
    for px in rgba.as_chunks::<4>().0.iter().step_by(4) {
        if distinct.len() < 512 {
            distinct.insert([px[0], px[1], px[2]]);
        }
        let luma = 0.2126 * px[0] as f64 + 0.7152 * px[1] as f64 + 0.0722 * px[2] as f64;
        sum += luma;
        sum_sq += luma * luma;
        count += 1;
    }

    let mean = if count > 0 { sum / count as f64 } else { 0.0 };
    let var = if count > 0 {
        (sum_sq / count as f64 - mean * mean).max(0.0)
    } else {
        0.0
    };
    let stddev = var.sqrt();

    assert!(
        distinct.len() >= 2,
        "Screen '{}' produced blank/uniform image ({} distinct colors)",
        screen_name,
        distinct.len()
    );
    assert!(
        stddev > 1.0,
        "Screen '{}' produced near-blank image (luma stddev = {:.3})",
        screen_name,
        stddev
    );

    (distinct.len(), (stddev * 100.0).round() / 100.0)
}

// ============================================================================
// Headless Capture Harness
// ============================================================================

struct VisualHarness {
    ctx: egui::Context,
    renderer: SoftwareRenderer,
    frame_time: f64,
    out_dir: PathBuf,
    report: LayoutAuditReport,
}

impl VisualHarness {
    fn new(out_dir: PathBuf) -> Self {
        std::fs::create_dir_all(&out_dir).expect("create visual_tests output dir");
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        Self {
            ctx,
            renderer: SoftwareRenderer::new(),
            frame_time: 0.0,
            out_dir,
            report: LayoutAuditReport {
                total_screenshots: 0,
                total_render_ms: 0,
                total_clipped_warnings: 0,
                frames: Vec::new(),
            },
        }
    }

    fn capture_screen(
        &mut self,
        app: &mut FinanceApp,
        screen_name: &str,
        width: u32,
        height: u32,
        dark_mode: bool,
    ) {
        let start = Instant::now();
        app.dark_mode = dark_mode;
        apply_theme(&self.ctx, dark_mode);
        let bg_color = self.ctx.global_style().visuals.panel_fill;

        // Run 3 warmup frames with 0.25s steps so egui layout sizing, ScrollAreas,
        // Window fade-in animations, and egui_plot auto-bounds settle 100%.
        let mut final_output = None;
        for step in 0..3 {
            self.frame_time += 0.25;
            let raw_input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    Vec2::new(width as f32, height as f32),
                )),
                time: Some(self.frame_time),
                ..Default::default()
            };
            let mut output = self.ctx.run_ui(raw_input, |ui| app.render_ui(ui));
            self.renderer.apply_textures_set(&mut output.textures_delta);
            if step < 2 {
                self.renderer
                    .apply_textures_free(&mut output.textures_delta);
            } else {
                final_output = Some(output);
            }
        }

        let mut output = final_output.expect("final warmup frame produced output");
        let ppp = output.pixels_per_point;
        let primitives = self.ctx.tessellate(output.shapes, ppp);

        let geom = audit_primitives(&primitives, width as f32, height as f32, screen_name);
        let rgba = self.renderer.render_primitives(
            width as usize,
            height as usize,
            ppp,
            bg_color,
            &primitives,
        );
        self.renderer
            .apply_textures_free(&mut output.textures_delta);

        let (distinct_colors, luma_stddev) = audit_pixel_variance(&rgba, screen_name);

        let theme_tag = if dark_mode { "dark" } else { "light" };
        let filename = format!("{}_{}x{}_{}.png", theme_tag, width, height, screen_name);
        let out_path = self.out_dir.join(&filename);
        write_rgba_png(&out_path, width, height, &rgba);

        let elapsed_ms = start.elapsed().as_millis();
        self.report.total_screenshots += 1;
        self.report.total_render_ms += elapsed_ms;
        self.report.total_clipped_warnings += geom.clipped_warnings.len();
        self.report.frames.push(FrameAuditEntry {
            screenshot_path: out_path.to_string_lossy().to_string(),
            screen_name: screen_name.to_string(),
            theme: theme_tag.to_string(),
            width,
            height,
            primitive_count: geom.primitive_count,
            triangle_count: geom.triangle_count,
            distinct_colors_sampled: distinct_colors,
            pixel_luma_stddev: luma_stddev,
            central_panel_max_x: geom.central_panel_max_x,
            viewport_width: width as f32,
            horizontal_overflow_px: geom.horizontal_overflow_px,
            clipped_warnings: geom.clipped_warnings,
            render_ms: elapsed_ms,
        });
    }

    fn write_audit_report(&self) -> PathBuf {
        let report_path = self.out_dir.join("audit_report.json");
        let json = serde_json::to_string_pretty(&self.report).expect("serialize audit report");
        std::fs::write(&report_path, json).expect("write audit_report.json");
        report_path
    }
}

// ============================================================================
// Rich Realistic Fixture Database Builder (`seed_visual_test_db`)
// ============================================================================

struct SeededTestEnv {
    _tmp_dir: tempfile::TempDir,
    app: FinanceApp,
    upload_staging_files: Vec<PathBuf>,
}

fn d(y: i32, m: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, day).expect("valid fixture date")
}

/// Builds a richly populated, realistic Canadian personal-finance database and `FinanceApp`
/// so every single screen renders realistic charts, tables, KPIs, review groups, and badges.
fn seed_visual_test_db() -> SeededTestEnv {
    let tmp_dir = tempfile::tempdir().expect("create temp dir for visual test db");
    let cfg = AppConfig::from_data_dir(tmp_dir.path().join("data"));
    cfg.ensure_dirs().expect("ensure data dirs");

    let key = MasterKey::generate();
    let db = Database::open(&cfg.db_path, Some(&key)).expect("open seeded test db");

    // 1) Three realistic Canadian accounts
    let cheq = db
        .upsert_account(
            "RBC",
            AccountType::Chequing,
            "2345",
            Some("RBC Chequing ••2345"),
            "CAD",
        )
        .unwrap();
    let visa = db
        .upsert_account(
            "RBC",
            AccountType::CreditCard,
            "3456",
            Some("RBC Avion Visa ••3456"),
            "CAD",
        )
        .unwrap();
    let amex = db
        .upsert_account(
            "Amex",
            AccountType::ChargeCard,
            "1008",
            Some("Amex Cobalt ••1008"),
            "CAD",
        )
        .unwrap();

    // 2) Three imported statements so Import screen archive history is populated
    let stmt_cheq = db
        .insert_statement(
            cheq.id,
            "a1b2c3d4e5f60001000000000000000000000000000000000000000000002345",
            d(2025, 10, 1),
            d(2025, 10, 31),
            Some(845_000),
            Some(962_450),
            true,
            "rbc_chequing_pdf@1.2",
            "RBC_Chequing_2345_2025-10.pdf",
            Some("archive/RBC_Chequing_2345_2025-10.pdf.enc"),
        )
        .unwrap();
    let stmt_visa = db
        .insert_statement(
            visa.id,
            "a1b2c3d4e5f60002000000000000000000000000000000000000000000003456",
            d(2025, 10, 1),
            d(2025, 10, 31),
            Some(-112_500),
            Some(-148_230),
            true,
            "rbc_credit_card_pdf@1.2",
            "RBC_Avion_Visa_3456_2025-10.pdf",
            Some("archive/RBC_Avion_Visa_3456_2025-10.pdf.enc"),
        )
        .unwrap();
    let stmt_amex = db
        .insert_statement(
            amex.id,
            "a1b2c3d4e5f60003000000000000000000000000000000000000000000001008",
            d(2025, 10, 1),
            d(2025, 10, 31),
            Some(-94_000),
            Some(-136_840),
            true,
            "amex_csv@1.1",
            "Amex_Cobalt_1008_2025-10.csv",
            Some("archive/Amex_Cobalt_1008_2025-10.csv.enc"),
        )
        .unwrap();

    // Helper to resolve seeded categories cleanly
    let cat = |path: &str| -> i64 {
        db.find_category_by_path(path)
            .unwrap()
            .unwrap_or_else(|| panic!("Expected seeded category '{}'", path))
            .id
    };

    let c_groceries = cat("Food > Groceries");
    let c_restaurants = cat("Food > Restaurants");
    let c_fast_food = cat("Food > Fast Food & Delivery");
    let c_coffee = cat("Food > Coffee & Cafes");
    let c_alcohol = cat("Entertainment > Alcohol & Cannabis");
    let c_rent = cat("Housing > Rent & Mortgage");
    let c_utilities = cat("Housing > Utilities");
    let c_internet = cat("Housing > Internet & Phone");
    let c_transit = cat("Transportation > Transit");
    let c_gas = cat("Transportation > Gas & Parking");
    let c_shopping = cat("Shopping > General Shopping");
    let c_clothing = cat("Shopping > Clothing");
    let c_electronics = cat("Shopping > Electronics");
    let c_personal_care = cat("Shopping > Personal Care");
    let c_subscriptions = cat("Entertainment > Subscriptions");
    let c_events = cat("Entertainment > Events & Recreation");
    let c_health = cat("Health > Pharmacy & Medical");
    let c_gym = cat("Health > Fitness & Wellness");
    let c_travel = cat("Travel > Flights & Hotels");
    let c_payroll = cat("Income > Payroll & Salary");
    let c_cc_payment = cat("Transfers > Credit Card Payment");
    let c_savings = cat("Savings > Investments & Contributions");

    let mut fp_seq = 0usize;
    let mut add_txn = |account_id: i64,
                       statement_id: Option<i64>,
                       date: NaiveDate,
                       amount_cents: i64,
                       raw: &str,
                       merchant_name: Option<&str>,
                       category_id: Option<i64>,
                       source: CategorySource,
                       confidence: f32,
                       transfer_group: Option<&str>|
     -> i64 {
        fp_seq += 1;
        let merchant_id = merchant_name.map(|m| {
            let merch = db.upsert_merchant(m, Some(raw)).unwrap();
            if let Some(cid) = category_id {
                if source != CategorySource::Uncategorized && confidence >= 0.85 {
                    let _ = db.set_merchant_default_category(merch.id, cid);
                }
            }
            merch.id
        });
        let clean = merchant_name.unwrap_or(raw).to_string();
        db.insert_transaction_dedup(&NewTransaction {
            account_id,
            statement_id,
            txn_date: date,
            post_date: Some(date),
            amount_cents,
            raw_description: raw.to_string(),
            clean_description: clean,
            merchant_id,
            category_id,
            category_source: source,
            confidence,
            transfer_group_id: transfer_group.map(str::to_string),
            fingerprint: format!("visual-seed-fp-{:04}", fp_seq),
            reference: Some(format!("REF{:06}", fp_seq)),
            fx_amount: None,
            fx_currency: None,
            source_page: Some(1),
            source_line: Some((fp_seq % 45) as i32 + 1),
            merchant_city: Some("Vancouver".into()),
            merchant_province: Some("BC".into()),
            merchant_country: Some("CA".into()),
        })
        .unwrap()
        .expect("unique fixture fingerprint")
    };

    // Track specific transaction IDs for splits and learning examples
    let mut split_costco_id = 0i64;
    let mut split_shoppers_id = 0i64;
    let mut learn_noode_id = 0i64;
    let mut learn_value_buds_id = 0i64;
    let mut learn_jj_bean_id = 0i64;
    let mut learn_openai_id = 0i64;

    // 3) 4 months of rich realistic transactions (July - October 2025)
    for (m_idx, month) in [7u32, 8, 9, 10].into_iter().enumerate() {
        let st_c = if month == 10 { Some(stmt_cheq) } else { None };
        let st_v = if month == 10 { Some(stmt_visa) } else { None };
        let st_a = if month == 10 { Some(stmt_amex) } else { None };
        let bump = (m_idx as i64) * 250; // Slight natural variation across months

        // Biweekly Payroll income
        add_txn(
            cheq.id,
            st_c,
            d(2025, month, 1),
            345_000,
            "ACME TECH CORP PAYROLL DIRECT DEPOSIT",
            Some("Acme Tech Payroll"),
            Some(c_payroll),
            CategorySource::Rule,
            0.99,
            None,
        );
        add_txn(
            cheq.id,
            st_c,
            d(2025, month, 15),
            345_000,
            "ACME TECH CORP PAYROLL DIRECT DEPOSIT",
            Some("Acme Tech Payroll"),
            Some(c_payroll),
            CategorySource::Rule,
            0.99,
            None,
        );

        // Housing & Utilities
        add_txn(
            cheq.id,
            st_c,
            d(2025, month, 1),
            -215_000,
            "BAYSIDE PROPERTY MGMT RENT PAD",
            Some("Bayside Property Mgmt"),
            Some(c_rent),
            CategorySource::Rule,
            0.99,
            None,
        );
        add_txn(
            cheq.id,
            st_c,
            d(2025, month, 12),
            -(7_450 + bump * 3),
            "BC HYDRO ELECTRICITY BILL",
            Some("BC Hydro"),
            Some(c_utilities),
            CategorySource::Rule,
            0.98,
            None,
        );
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 15),
            -(7_500 + bump * 3),
            "TELUS MOBILITY MONTHLY AUTOPAY",
            Some("Telus Mobility"),
            Some(c_internet),
            CategorySource::Rule,
            0.98,
            None,
        );
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 16),
            -(6_160 + bump * 2),
            "NOVUS ENTERTAINMENT INTERNET",
            Some("Novus Internet"),
            Some(c_internet),
            CategorySource::Rule,
            0.97,
            None,
        );

        // Recurring Subscriptions (consistent dates & amounts across all 4 months)
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 5),
            -2_099,
            "NETFLIX.COM VANCOUVER BC",
            Some("Netflix"),
            Some(c_subscriptions),
            CategorySource::Rule,
            0.99,
            None,
        );
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 8),
            -1_199,
            "SPOTIFY P29182 CANADA",
            Some("Spotify"),
            Some(c_subscriptions),
            CategorySource::Rule,
            0.99,
            None,
        );
        let openai_id = add_txn(
            amex.id,
            st_a,
            d(2025, month, 18),
            // October price bump exercises the PRICE UP badge / insight.
            -(2_800 + if month == 10 { 399 } else { 0 }),
            "OPENAI *CHATGPT SUBSCR",
            Some("OpenAI"),
            Some(c_subscriptions),
            CategorySource::Llm,
            0.92,
            None,
        );
        if month == 10 {
            learn_openai_id = openai_id;
        }
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 2),
            -5_999,
            "CLUB16 TREVOR LINDEN FITNESS",
            Some("Club16 Fitness"),
            Some(c_gym),
            CategorySource::Rule,
            0.96,
            None,
        );

        // Groceries (weekly)
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 3),
            -(12_840 + bump * 5),
            "SAVE-ON-FOODS #982 VANCOUVER",
            Some("Save-On-Foods"),
            Some(c_groceries),
            CategorySource::Rule,
            0.99,
            None,
        );
        let costco_id = add_txn(
            visa.id,
            st_v,
            d(2025, month, 11),
            -(21_000 - (m_idx % 2) as i64 * 4_000 + bump * 2),
            "COSTCO WHOLESALE W156 BURNABY",
            Some("Costco Wholesale"),
            Some(c_groceries),
            CategorySource::Rule,
            0.98,
            None,
        );
        if month == 10 {
            split_costco_id = costco_id;
        }
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 19),
            -(8_620 + bump * 4),
            "NO FRILLS #3612 VANCOUVER",
            Some("No Frills"),
            Some(c_groceries),
            CategorySource::Rule,
            0.98,
            None,
        );
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 26),
            -(10_950 + bump * 4),
            "SAVE-ON-FOODS #982 VANCOUVER",
            Some("Save-On-Foods"),
            Some(c_groceries),
            CategorySource::Rule,
            0.99,
            None,
        );

        // Restaurants (including "Noode House"!)
        let noode_id = add_txn(
            amex.id,
            st_a,
            d(2025, month, 6),
            -(4_680 + bump * 3),
            "NOODE HOUSE ROBSON VANCOUVER BC",
            Some("Noode House"),
            Some(c_restaurants),
            CategorySource::Llm,
            0.88,
            None,
        );
        if month == 10 {
            learn_noode_id = noode_id;
        }
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 14),
            -(7_450 + bump * 2),
            "CACTUS CLUB CAFE COAL HARBOUR",
            Some("Cactus Club Cafe"),
            Some(c_restaurants),
            CategorySource::Rule,
            0.96,
            None,
        );
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 22),
            -(3_240 + bump * 2),
            "RAMEN DANBO KITSILANO",
            Some("Ramen Danbo"),
            Some(c_restaurants),
            CategorySource::MerchantMemory,
            0.95,
            None,
        );

        // Fast Food & Coffee
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 9),
            -(2_190 + bump * 3),
            "CHIPOTLE MEXICAN GRILL #2104",
            Some("Chipotle"),
            Some(c_fast_food),
            CategorySource::Rule,
            0.95,
            None,
        );
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 21),
            -(3_450 + bump),
            "UBER EATS CANADA ORDER",
            Some("Uber Eats"),
            Some(c_fast_food),
            CategorySource::Rule,
            0.97,
            None,
        );
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 4),
            -(675 + bump * 2),
            "STARBUCKS COFFEE #1234",
            Some("Starbucks"),
            Some(c_coffee),
            CategorySource::Rule,
            0.99,
            None,
        );
        let jj_id = add_txn(
            amex.id,
            st_a,
            d(2025, month, 17),
            -(845 + bump * 2),
            "JJ BEAN COFFEE ROASTERS",
            Some("JJ Bean Coffee"),
            Some(c_coffee),
            CategorySource::Llm,
            0.91,
            None,
        );
        if month == 10 {
            learn_jj_bean_id = jj_id;
        }
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 24),
            -(560 + bump * 2),
            "TIM HORTONS #4419 VANCOUVER",
            Some("Tim Hortons"),
            Some(c_coffee),
            CategorySource::Rule,
            0.99,
            None,
        );

        // Alcohol & Cannabis
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 13),
            -(5_420 + bump * 3),
            "BC LIQUOR STORE #118 CAMBIE",
            Some("BC Liquor"),
            Some(c_alcohol),
            CategorySource::Rule,
            0.98,
            None,
        );
        let vb_id = add_txn(
            visa.id,
            st_v,
            d(2025, month, 25),
            -(4_250 + bump * 3),
            "VALUE BUDS CANNABIS VANCOUVER",
            Some("Value Buds Cannabis"),
            Some(c_alcohol),
            CategorySource::Rule,
            0.94,
            None,
        );
        if month == 10 {
            learn_value_buds_id = vb_id;
        }

        // Transportation
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 2),
            -10_730,
            "COMPASS CARD TRANSLINK MONTHLY",
            Some("TransLink Compass"),
            Some(c_transit),
            CategorySource::Rule,
            0.99,
            None,
        );
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 18),
            -(6_850 + bump * 3),
            "SHELL CANADA C04182",
            Some("Shell Canada"),
            Some(c_gas),
            CategorySource::Rule,
            0.98,
            None,
        );

        // Shopping & Health
        add_txn(
            visa.id,
            st_v,
            d(2025, month, 10),
            -(6_490 + bump * 3),
            "AMZN MKTP CA*2K81920",
            Some("Amazon.ca"),
            Some(c_shopping),
            CategorySource::Rule,
            0.96,
            None,
        );
        let shoppers_id = add_txn(
            visa.id,
            st_v,
            d(2025, month, 20),
            -(8_450 + bump * 3),
            "SHOPPERS DRUG MART #2210",
            Some("Shoppers Drug Mart"),
            Some(c_health),
            CategorySource::Rule,
            0.97,
            None,
        );
        if month == 10 {
            split_shoppers_id = shoppers_id;
        }

        // Linked Credit Card Payment Transfer (Chequing -> Amex)
        let tg = format!("xfer-amex-2025-{:02}", month);
        add_txn(
            cheq.id,
            st_c,
            d(2025, month, 27),
            -115_000,
            "AMEX BILL PAYMENT ONLINE",
            Some("Amex Bill Payment"),
            Some(c_cc_payment),
            CategorySource::Rule,
            1.0,
            Some(&tg),
        );
        add_txn(
            amex.id,
            st_a,
            d(2025, month, 27),
            115_000,
            "PAYMENT RECEIVED - THANK YOU",
            Some("Amex Bill Payment"),
            Some(c_cc_payment),
            CategorySource::Rule,
            1.0,
            Some(&tg),
        );

        // Monthly Savings / TFSA Contribution
        add_txn(
            cheq.id,
            st_c,
            d(2025, month, 16),
            -120_000,
            "WEALTHSIMPLE TFSA AUTO CONTRIB",
            Some("Wealthsimple TFSA"),
            Some(c_savings),
            CategorySource::Rule,
            0.99,
            None,
        );

        // Movie club renews on the 29th — lands after the ledger's "today"
        // (Oct ~27), so its budget shows "at risk" on projected spend.
        if month != 10 {
            add_txn(
                visa.id,
                None,
                d(2025, month, 29),
                -3_000,
                "LANDMARK CINEMAS MOVIE CLUB",
                Some("Landmark Movie Club"),
                Some(c_events),
                CategorySource::Rule,
                0.98,
                None,
            );
        }
    }

    // Extra category variety: Clothing, Electronics (one-off), Travel (one-off), Anomaly spike
    add_txn(
        visa.id,
        Some(stmt_visa),
        d(2025, 9, 14),
        -12_850,
        "UNIQLO METROTOWN BURNABY",
        Some("Uniqlo"),
        Some(c_clothing),
        CategorySource::Rule,
        0.95,
        None,
    );
    let one_off_apple_id = add_txn(
        visa.id,
        Some(stmt_visa),
        d(2025, 10, 7),
        -189_900,
        "APPLE STORE PACIFIC CENTRE",
        Some("Apple Store"),
        Some(c_electronics),
        CategorySource::Rule,
        0.99,
        None,
    );
    let one_off_air_canada_id = add_txn(
        amex.id,
        Some(stmt_amex),
        d(2025, 9, 23),
        -64_500,
        "AIR CANADA 01421984210",
        Some("Air Canada"),
        Some(c_travel),
        CategorySource::Rule,
        0.99,
        None,
    );
    // Anomaly spike: unusually large dinner celebration at Cactus Club (normal ~$75 -> $485)
    add_txn(
        amex.id,
        Some(stmt_amex),
        d(2025, 10, 19),
        -48_500,
        "CACTUS CLUB CAFE PRIVATE DINING",
        Some("Cactus Club Cafe"),
        Some(c_restaurants),
        CategorySource::Rule,
        0.96,
        None,
    );
    // Additional dental bill in Oct
    add_txn(
        visa.id,
        Some(stmt_visa),
        d(2025, 10, 11),
        -34_200,
        "PACIFIC DENTAL CLINIC VANCOUVER",
        Some("Pacific Dental Clinic"),
        Some(c_health),
        CategorySource::Llm,
        0.91,
        None,
    );

    // Possible duplicate charge in October -> PossibleDuplicate insight.
    for day in [8u32, 9] {
        add_txn(
            amex.id,
            Some(stmt_amex),
            d(2025, 10, day),
            -4_599,
            "PETSMART #2201 KINGSWAY",
            Some("PetSmart"),
            Some(c_shopping),
            CategorySource::Rule,
            0.97,
            None,
        );
    }

    // 4) Two Transaction Splits
    db.set_transaction_splits(
        split_costco_id,
        &[
            (c_groceries, -13_000, Some("Weekly bulk groceries".into())),
            (c_shopping, -5_500, Some("Household supplies".into())),
        ],
    )
    .unwrap();
    db.set_transaction_splits(
        split_shoppers_id,
        &[
            (c_health, -6_400, Some("Prescription & vitamins".into())),
            (c_personal_care, -4_300, Some("Toiletries".into())),
        ],
    )
    .unwrap();

    // 5) Two One-Off Purchases
    db.set_transaction_one_off(one_off_apple_id, true).unwrap();
    db.set_transaction_one_off(one_off_air_canada_id, true)
        .unwrap();

    // 6) Review Queue Items (18 items: 3 repeated identified merchants + 2 unidentified groups)
    let mut add_review_item = |account_id: i64,
                               stmt_id: Option<i64>,
                               date: NaiveDate,
                               amount_cents: i64,
                               raw: &str,
                               merchant_name: Option<&str>,
                               suggested_cat: Option<i64>,
                               conf: f32,
                               reason: &str| {
        let id = add_txn(
            account_id,
            stmt_id,
            date,
            amount_cents,
            raw,
            merchant_name,
            suggested_cat,
            CategorySource::Llm,
            conf,
            None,
        );
        db.update_transaction_category(
            id,
            suggested_cat,
            CategorySource::Llm,
            conf,
            true,
            Some(reason),
        )
        .unwrap();
    };

    // Repeated identified merchant: Local Bistro x5
    for (idx, (m, day, amt)) in [
        (7, 19, -3_850),
        (8, 12, -4_120),
        (9, 5, -3_690),
        (10, 4, -4_480),
        (10, 21, -3_920),
    ]
    .into_iter()
    .enumerate()
    {
        add_review_item(
            amex.id,
            if m == 10 { Some(stmt_amex) } else { None },
            d(2025, m, day),
            amt,
            &format!("SQ *LOCAL BISTRO #0{} VANCOUVER", idx + 1),
            Some("Local Bistro"),
            Some(c_restaurants),
            0.58,
            "Low LLM confidence (58%)",
        );
    }

    // Repeated identified merchant: Corner Market x3
    for (m, day, amt) in [(8, 20, -2_450), (9, 18, -3_180), (10, 16, -2_790)] {
        add_review_item(
            visa.id,
            if m == 10 { Some(stmt_visa) } else { None },
            d(2025, m, day),
            amt,
            "CORNER MARKET EXPRESS VANCOUVER",
            Some("Corner Market"),
            Some(c_groceries),
            0.61,
            "Ambiguous grocer vs convenience",
        );
    }

    // Repeated identified merchant: Mystery Cafe x2
    for (m, day, amt) in [(9, 27, -1_425), (10, 23, -1_680)] {
        add_review_item(
            amex.id,
            if m == 10 { Some(stmt_amex) } else { None },
            d(2025, m, day),
            amt,
            "TST* MYSTERY CAFE ROASTERY",
            Some("Mystery Cafe"),
            Some(c_coffee),
            0.55,
            "New merchant needs confirmation",
        );
    }

    // Unidentified generic items: POS Purchase x6
    for (idx, (m, day, amt)) in [
        (8, 3, -1_890),
        (8, 28, -2_340),
        (9, 11, -1_550),
        (9, 29, -4_200),
        (10, 9, -2_950),
        (10, 24, -1_720),
    ]
    .into_iter()
    .enumerate()
    {
        add_review_item(
            cheq.id,
            if m == 10 { Some(stmt_cheq) } else { None },
            d(2025, m, day),
            amt,
            &format!("POS PURCHASE OP{:05} VANCOUVER", 48210 + idx),
            None,
            None,
            0.22,
            "Generic POS description — verify merchant",
        );
    }

    // Unidentified generic items: Unknown x2
    for (idx, (day, amt)) in [(12, -5_600), (26, -3_100)].into_iter().enumerate() {
        add_review_item(
            visa.id,
            Some(stmt_visa),
            d(2025, 10, day),
            amt,
            &format!("UNKNOWN VENDOR 0091{}", idx + 1),
            None,
            None,
            0.18,
            "Unidentified merchant",
        );
    }

    // 7) Four LLM Learning Examples via `record_user_classification`
    db.record_user_classification(learn_noode_id, Some(c_restaurants), "review_queue")
        .unwrap();
    db.record_user_classification(learn_value_buds_id, Some(c_alcohol), "review_queue")
        .unwrap();
    db.record_user_classification(learn_jj_bean_id, Some(c_coffee), "user_edit")
        .unwrap();
    db.record_user_classification(learn_openai_id, Some(c_subscriptions), "user_edit")
        .unwrap();

    // 8) Saved Net Worth Goal + 2 Manual Assets + 4 Months of Balance Snapshots + Advisor Recommendation
    let goal_id = db
        .upsert_goal(&Goal {
            id: 0,
            name: "Home Down Payment & FI Milestone".into(),
            target_cents: 15_000_000, // $150,000
            target_date: d(2030, 12, 31),
            monthly_contribution_cents: 220_000, // $2,200/mo
            assumptions: GoalAssumptions {
                expected_annual_return: 0.06,
                inflation_rate: 0.02,
                expected_income_growth: 0.025,
                use_real_return: false,
            },
        })
        .unwrap();

    let tfsa_id = db
        .upsert_manual_asset(
            "Wealthsimple TFSA",
            AssetKind::Investment,
            false,
            "CAD",
            Some("Core global equity ETFs (XEQT)"),
        )
        .unwrap();
    let loan_id = db
        .upsert_manual_asset(
            "Student Loan",
            AssetKind::Loan,
            true,
            "CAD",
            Some("Canada Student Loan — 0% federal interest"),
        )
        .unwrap();

    let snapshots: &[(NaiveDate, i64, i64, i64, i64, i64)] = &[
        // (date, cheq, visa, amex, tfsa, student_loan); debts use positive balances.
        (
            d(2025, 7, 31),
            710_000,
            108_000,
            92_000,
            4_850_000,
            1_250_000,
        ),
        (
            d(2025, 8, 31),
            785_000,
            115_000,
            88_000,
            5_040_000,
            1_210_000,
        ),
        (
            d(2025, 9, 30),
            845_000,
            112_500,
            94_000,
            5_260_000,
            1_170_000,
        ),
        (
            d(2025, 10, 28),
            962_450,
            148_230,
            136_840,
            5_490_000,
            1_130_000,
        ),
    ];
    for &(snap_date, b_cheq, b_visa, b_amex, b_tfsa, b_loan) in snapshots {
        db.record_balance_snapshot(
            Some(cheq.id),
            None,
            snap_date,
            b_cheq,
            "statement",
            None,
            None,
        )
        .unwrap();
        db.record_balance_snapshot(
            Some(visa.id),
            None,
            snap_date,
            b_visa,
            "statement",
            None,
            None,
        )
        .unwrap();
        db.record_balance_snapshot(
            Some(amex.id),
            None,
            snap_date,
            b_amex,
            "statement",
            None,
            None,
        )
        .unwrap();
        db.record_balance_snapshot(
            None,
            Some(tfsa_id),
            snap_date,
            b_tfsa,
            "manual",
            Some(120_000),
            Some(95_000),
        )
        .unwrap();
        db.record_balance_snapshot(
            None,
            Some(loan_id),
            snap_date,
            b_loan,
            "manual",
            Some(40_000),
            None,
        )
        .unwrap();
    }

    db.save_recommendation(
        Some(goal_id),
        "qwen2.5:7b-local",
        "sha256:visual-fixture-advisor-v1",
        "### Goal Readiness Summary\n\
         You are currently on track to reach **$150,000** roughly **5 months ahead of schedule** if your $2,200/mo contribution pace holds.\n\n\
         ### Top 3 Actionable Levers\n\
         1. **Dining & Delivery (-$145/mo):** Restaurants & Uber Eats averaged $385/mo over the last 3 months; trimming 2 takeout orders/month accelerates your target by 3.5 months.\n\
         2. **Subscription Audit (-$35/mo):** Review overlapping streaming & AI subscriptions ($60.98/mo total).\n\
         3. **Automate Cash Buffer Sweep:** Your chequing balance sits at $9,624 — sweeping $2,000 above your 2-month cushion into Wealthsimple TFSA adds ~$680 in projected 5-year compounding.",
        r#"{"net_worth_cents":5037380,"target_cents":15000000,"monthly_contrib_cents":220000}"#,
        "saved",
    )
    .unwrap();

    // 9) Monthly budgets: one of each state for the Budgets card.
    // Restaurants ~$745 to-date vs $500 -> Over.
    db.upsert_budget(c_restaurants, 50_000).unwrap();
    // Movie club renews Oct 29 (after "today") -> projected $30 vs $25 -> At Risk.
    db.upsert_budget(c_events, 2_500).unwrap();
    // Internet & phone ~$137/mo steady vs $200 -> On Track.
    db.upsert_budget(c_internet, 20_000).unwrap();

    // 10) Construct FinanceApp and seed 2 realistic import_log entries for Import screen
    let mut app = FinanceApp::new(db, cfg, key, KeySource::Ephemeral);
    app.import_log = vec![
        ImportLogEntry {
            path: tmp_dir.path().join("Amex_Cobalt_1008_2025-10.csv"),
            filename: "Amex_Cobalt_1008_2025-10.csv".into(),
            status: ImportEntryStatus::Imported {
                transfer_linking_deferred: false,
                summary: Box::new(ImportSummary {
                    statement_id: stmt_amex,
                    account: amex.clone(),
                    parser_name: "amex_csv".into(),
                    parser_version: "1.1".into(),
                    file_sha256: "a1b2c3d4e5f60003000000000000000000000000000000000000000000001008"
                        .into(),
                    period_start: d(2025, 10, 1),
                    period_end: d(2025, 10, 31),
                    opening_cents: Some(-94_000),
                    closing_cents: Some(-136_840),
                    reconciled: true,
                    reconciliation_diff_cents: Some(0),
                    total_parsed: 26,
                    inserted_count: 24,
                    skipped_duplicates: 2,
                    linked_transfers: 1,
                    inserted_txn_ids: vec![],
                    warnings: vec![],
                    archived_path: Some("archive/Amex_Cobalt_1008_2025-10.csv.enc".into()),
                }),
                cascade: Some(CascadeStats {
                    total: 24,
                    user_rule: 4,
                    merchant_memory: 5,
                    builtin_rule: 9,
                    fuzzy_keyword: 1,
                    embedding_match: 1,
                    llm_classified: 2,
                    in_app_model: 0,
                    needs_review: 2,
                    uncategorized: 0,
                    ollama_available: true,
                    active_backend: "llama.cpp (Qwen2.5-3B)".into(),
                }),
            },
        },
        ImportLogEntry {
            path: tmp_dir.path().join("RBC_Chequing_2345_2025-10.pdf"),
            filename: "RBC_Chequing_2345_2025-10.pdf".into(),
            status: ImportEntryStatus::SkippedDuplicate {
                sha256: "a1b2c3d4e5f60001000000000000000000000000000000000000000000002345".into(),
                statement_id: stmt_cheq,
            },
        },
    ];
    app.mark_dirty();

    // 10) Create 4 fake statement files + 1 unsupported file in temp dir for Upload Dialog state
    let staging_dir = tmp_dir.path().join("staged_uploads");
    std::fs::create_dir_all(&staging_dir).unwrap();
    let f1 = staging_dir.join("RBC_Chequing_2345_2025-11.pdf");
    let f2 = staging_dir.join("RBC_Avion_Visa_3456_2025-11.pdf");
    let f3 = staging_dir.join("RBC_Savings_1234_2025-11.pdf");
    let f4 = staging_dir.join("Amex_Cobalt_1008_2025-11.csv");
    let f5 = staging_dir.join("budget_notes_2025.txt");
    std::fs::write(&f1, vec![b'%'; 145_200]).unwrap();
    std::fs::write(&f2, vec![b'%'; 98_400]).unwrap();
    std::fs::write(&f3, vec![b'%'; 64_120]).unwrap();
    std::fs::write(&f4, vec![b'a'; 18_750]).unwrap();
    std::fs::write(&f5, b"not a statement").unwrap();

    SeededTestEnv {
        _tmp_dir: tmp_dir,
        app,
        upload_staging_files: vec![f1, f2, f3, f4, f5],
    }
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn software_renderer_handles_partial_texture_updates_and_png_encoding() {
    let mut renderer = SoftwareRenderer::new();
    let tex_id = TextureId::Managed(1);

    // 1) Initial 4x4 red texture
    let base_img = egui::ColorImage::filled([4, 4], Color32::from_rgb(200, 40, 40));
    let mut delta_full = egui::TexturesDelta::default();
    delta_full.push(
        tex_id,
        egui::epaint::ImageDelta::full(base_img, egui::TextureOptions::LINEAR),
    );
    renderer.apply_textures_set(&mut delta_full);

    // 2) Partial 2x2 green sub-rect update at (2, 2)
    let patch_img = egui::ColorImage::filled([2, 2], Color32::from_rgb(40, 220, 60));
    let mut delta_part = egui::TexturesDelta::default();
    delta_part.push(
        tex_id,
        egui::epaint::ImageDelta::partial([2, 2], patch_img, egui::TextureOptions::LINEAR),
    );
    renderer.apply_textures_set(&mut delta_part);

    let tex = renderer.textures.get(&tex_id).expect("texture present");
    assert_eq!(tex.pixels[0], [200, 40, 40, 255]);
    assert_eq!(tex.pixels[3 * 4 + 3], [40, 220, 60, 255]);

    // 3) Render a textured quad covering 16x16 framebuffer and verify PNG output
    let mut mesh = egui::epaint::Mesh::with_texture(tex_id);
    mesh.add_rect_with_uv(
        Rect::from_min_size(Pos2::ZERO, Vec2::new(16.0, 16.0)),
        Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
    let prim = egui::ClippedPrimitive {
        clip_rect: Rect::from_min_size(Pos2::ZERO, Vec2::new(16.0, 16.0)),
        primitive: egui::epaint::Primitive::Mesh(mesh),
    };
    let rgba = renderer.render_primitives(16, 16, 1.0, Color32::BLACK, &[prim]);
    assert_eq!(rgba.len(), 16 * 16 * 4);
    // Top-left pixel should be reddish; bottom-right pixel should be greenish.
    assert!(rgba[0] > 180 && rgba[1] < 80);
    let br = (15 * 16 + 15) * 4;
    assert!(rgba[br + 1] > 180 && rgba[br] < 80);

    // Encode PNG to temp file and verify PNG signature
    let tmp = tempfile::tempdir().unwrap();
    let png_path = tmp.path().join("unit_test_quad.png");
    write_rgba_png(&png_path, 16, 16, &rgba);
    let bytes = std::fs::read(&png_path).unwrap();
    assert!(bytes.starts_with(&[137, 80, 78, 71, 13, 10, 26, 10]));

    // 4) Free texture
    let mut delta_free = egui::TexturesDelta::default();
    delta_free.free(tex_id);
    renderer.apply_textures_free(&mut delta_free);
    assert!(!renderer.textures.contains_key(&tex_id));
}

#[test]
fn visual_ui_screenshot_and_layout_audit_matrix() {
    let suite_start = Instant::now();
    let mut env = seed_visual_test_db();
    let out_dir = PathBuf::from("target").join("visual_tests");
    let mut harness = VisualHarness::new(out_dir);
    let tmp = tempfile::tempdir().unwrap();
    let mut fresh = FinanceApp::new(
        Database::open_in_memory().unwrap(),
        AppConfig::from_data_dir(tmp.path().into()),
        MasterKey::generate(),
        KeySource::Ephemeral,
    );
    assert_eq!(fresh.active_screen, Screen::Import);
    harness.capture_screen(&mut fresh, "first_import", 960, 640, true);

    let screen_specs: &[(&str, Screen, Option<SpendingSubTab>)] = &[
        ("import", Screen::Import, None),
        ("transactions", Screen::Transactions, None),
        ("review", Screen::Review, None),
        (
            "spending_overview",
            Screen::Spending,
            Some(SpendingSubTab::Overview),
        ),
        (
            "spending_trends",
            Screen::Spending,
            Some(SpendingSubTab::Trends),
        ),
        (
            "spending_habits",
            Screen::Spending,
            Some(SpendingSubTab::Habits),
        ),
        (
            "spending_subscriptions",
            Screen::Spending,
            Some(SpendingSubTab::Subscriptions),
        ),
        (
            "spending_changes",
            Screen::Spending,
            Some(SpendingSubTab::ChangesAndAlerts),
        ),
        ("burn", Screen::BurnAndCashFlow, None),
        ("budgets", Screen::Spending, Some(SpendingSubTab::Budgets)),
        ("goals", Screen::Goals, None),
        ("settings", Screen::Settings, None),
    ];

    // Main views and the transaction drawer at three desktop sizes.
    for &(w, h) in &[(960u32, 640u32), (1280, 820), (1920, 1080)] {
        for &(name, screen, subtab) in screen_specs {
            env.app.active_screen = screen;
            if let Some(tab) = subtab {
                env.app.spending_state.active_tab = tab;
            }
            harness.capture_screen(&mut env.app, name, w, h, true);
        }
        env.app.active_screen = Screen::Transactions;
        env.app.txns_state.detail = Some(env.app.db.purchases_over_50().unwrap()[0].id);
        harness.capture_screen(&mut env.app, "transaction_detail", w, h, true);
        env.app.txns_state.pending_delete = env.app.txns_state.detail;
        harness.capture_screen(&mut env.app, "delete_confirmation", w, h, true);
        env.app.txns_state.pending_delete = None;
        env.app.txns_state.detail = None;
    }

    // 2) Modal & Overlay states at 1280x820 & 960x640 (4 shots)
    for &(w, h) in &[(1280u32, 820u32), (960, 640)] {
        // Upload Dialog with 4 valid PDF/CSV files + 1 rejected .txt file
        env.app.active_screen = Screen::Import;
        env.app.upload_dialog = Default::default();
        env.app.open_upload_dialog(env.upload_staging_files.clone());
        assert_eq!(env.app.upload_dialog.files.len(), 4);
        assert_eq!(env.app.upload_dialog.rejected_files.len(), 1);
        harness.capture_screen(&mut env.app, "upload_dialog", w, h, true);
        env.app.upload_dialog.open = false;

        // Global Background Progress Bar overlay
        env.app.active_screen = Screen::Transactions;
        env.app.bg_progress = Some(BackgroundJobProgress {
            title: "Importing statements (34 / 112)".into(),
            detail: "Parsing Amex_Cobalt_1008_2025-10.csv…".into(),
            completed: 34,
            total: 112,
            cancel_flag: Arc::new(AtomicBool::new(false)),
        });
        harness.capture_screen(&mut env.app, "bg_progress_bar", w, h, true);
        env.app.bg_progress = None;
    }

    // 3) Light mode spot checks at 1280x820 (4 shots)
    let light_spots: &[(&str, Screen, Option<SpendingSubTab>)] = &[
        (
            "spending_overview",
            Screen::Spending,
            Some(SpendingSubTab::Overview),
        ),
        ("review", Screen::Review, None),
        ("settings", Screen::Settings, None),
        ("import", Screen::Import, None),
    ];
    for &(name, screen, subtab) in light_spots {
        env.app.active_screen = screen;
        if let Some(tab) = subtab {
            env.app.spending_state.active_tab = tab;
        }
        harness.capture_screen(&mut env.app, name, 1280, 820, false);
    }

    let report_path = harness.write_audit_report();
    assert_eq!(harness.report.total_screenshots, 51);
    assert!(report_path.exists());

    // Print concise visual audit summary for `--nocapture` runs
    let total_wall_ms = suite_start.elapsed().as_millis();
    println!(
        "\n=== Visual UI Test Suite Complete: {} screenshots in {} ms (render total {} ms) ===",
        harness.report.total_screenshots, total_wall_ms, harness.report.total_render_ms
    );
    println!("Audit report written to: {}", report_path.display());

    let overflowing: Vec<&FrameAuditEntry> = harness
        .report
        .frames
        .iter()
        .filter(|f| f.horizontal_overflow_px > 0.0)
        .collect();
    if overflowing.is_empty() {
        println!("Layout Audit: 0 horizontal overflow warnings across all screenshots!");
    } else {
        println!(
            "Layout Audit: {} frame(s) with horizontal mesh overflow (>4px past viewport):",
            overflowing.len()
        );
        for f in &overflowing {
            println!(
                "  - [{} {}x{}] {}: overflow_right={:.1}px ({} clipped box(es), central_max_x={:.1}/{:.0})",
                f.theme,
                f.width,
                f.height,
                f.screen_name,
                f.horizontal_overflow_px,
                f.clipped_warnings.len(),
                f.central_panel_max_x,
                f.viewport_width
            );
        }
    }

    assert!(
        overflowing.is_empty(),
        "horizontal layout overflow in {} frame(s): {}",
        overflowing.len(),
        overflowing
            .iter()
            .map(|f| format!(
                "[{} {}x{}] {} +{:.1}px",
                f.theme, f.width, f.height, f.screen_name, f.horizontal_overflow_px
            ))
            .collect::<Vec<_>>()
            .join("; ")
    );
}
