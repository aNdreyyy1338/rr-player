//! Minimal CPU rasterizer for egui meshes.
//!
//! Rendering on the CPU into a GDI framebuffer (via `softbuffer`) avoids
//! loading an OpenGL/Direct3D driver, which alone costs 80–100 MB of RAM.
//! The UI only repaints on input or when new data arrives, so the CPU cost
//! is negligible.
//!
//! egui produces premultiplied, gamma-space colors and anti-aliases by
//! feathering, so plain triangle rasterization with barycentric
//! interpolation and "over" blending reproduces the GPU output.

use std::collections::HashMap;

use egui::epaint::{ClippedPrimitive, ImageData, ImageDelta, Primitive, TextureId, Vertex};
use egui::{Color32, TextureFilter, TexturesDelta};

struct Level {
    w: usize,
    h: usize,
    px: Vec<Color32>,
}

struct Texture {
    levels: Vec<Level>,
    nearest: bool,
}

#[derive(Default)]
pub struct Renderer {
    textures: HashMap<TextureId, Texture>,
}

/// The font atlas is patched incrementally and never minified.
const FONT_ATLAS: TextureId = TextureId::Managed(0);

impl Renderer {
    pub fn set_textures(&mut self, delta: &mut TexturesDelta) {
        for (id, d) in delta.set.drain() {
            for delta in d {
                self.set_texture(id, &delta);
            }
        }
    }

    pub fn free_textures(&mut self, delta: &mut TexturesDelta) {
        for id in delta.free.drain() {
            self.textures.remove(&id);
        }
    }

    fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        #[allow(unreachable_patterns)]
        let img = match &delta.image {
            ImageData::Color(img) => img,
            _ => return,
        };
        let [w, h] = img.size;
        // Glyphs are rasterized at physical pixel size and pixel-aligned, so a
        // single texel fetch gives the same result as bilinear filtering.
        let nearest = id == FONT_ATLAS || delta.options.magnification == TextureFilter::Nearest;
        match delta.pos {
            None => {
                let mut levels = vec![Level {
                    w,
                    h,
                    px: img.pixels.clone(),
                }];
                if id != FONT_ATLAS {
                    build_mips(&mut levels);
                }
                self.textures.insert(id, Texture { levels, nearest });
            }
            Some([x0, y0]) => {
                let Some(tex) = self.textures.get_mut(&id) else {
                    return;
                };
                let base = &mut tex.levels[0];
                for row in 0..h {
                    let ty = y0 + row;
                    if ty >= base.h {
                        break;
                    }
                    let n = w.min(base.w.saturating_sub(x0));
                    let dst = ty * base.w + x0;
                    base.px[dst..dst + n].copy_from_slice(&img.pixels[row * w..row * w + n]);
                }
                if tex.levels.len() > 1 {
                    tex.levels.truncate(1);
                    build_mips(&mut tex.levels);
                }
            }
        }
    }

    /// Renders all primitives into `target` (0RGB `u32` pixels, row-major).
    pub fn render(
        &self,
        target: &mut [u32],
        width: usize,
        height: usize,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        clear: Color32,
    ) {
        target.fill(pack(clear.r() as f32, clear.g() as f32, clear.b() as f32));
        let ppp = pixels_per_point;
        for prim in primitives {
            let Primitive::Mesh(mesh) = &prim.primitive else {
                continue;
            };
            let clip = [
                ((prim.clip_rect.min.x * ppp).round() as i32).clamp(0, width as i32),
                ((prim.clip_rect.min.y * ppp).round() as i32).clamp(0, height as i32),
                ((prim.clip_rect.max.x * ppp).round() as i32).clamp(0, width as i32),
                ((prim.clip_rect.max.y * ppp).round() as i32).clamp(0, height as i32),
            ];
            if clip[0] >= clip[2] || clip[1] >= clip[3] {
                continue;
            }
            let tex = self.textures.get(&mesh.texture_id);
            for tri in mesh.indices.as_chunks::<3>().0 {
                let (Some(a), Some(b), Some(c)) = (
                    mesh.vertices.get(tri[0] as usize),
                    mesh.vertices.get(tri[1] as usize),
                    mesh.vertices.get(tri[2] as usize),
                ) else {
                    continue;
                };
                raster(
                    target,
                    width,
                    clip,
                    V::new(a, ppp),
                    V::new(b, ppp),
                    V::new(c, ppp),
                    tex,
                );
            }
        }
    }
}

fn build_mips(levels: &mut Vec<Level>) {
    while let Some(prev) = levels.last() {
        if prev.w < 16 || prev.h < 16 || levels.len() >= 5 {
            break;
        }
        let (w, h) = (prev.w / 2, prev.h / 2);
        let mut px = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let p = |dx: usize, dy: usize| prev.px[(y * 2 + dy) * prev.w + x * 2 + dx];
                let q = [p(0, 0), p(1, 0), p(0, 1), p(1, 1)];
                let avg = |f: fn(&Color32) -> u8| {
                    ((q.iter().map(|c| u16::from(f(c))).sum::<u16>() + 2) / 4) as u8
                };
                px.push(Color32::from_rgba_premultiplied(
                    avg(Color32::r),
                    avg(Color32::g),
                    avg(Color32::b),
                    avg(Color32::a),
                ));
            }
        }
        levels.push(Level { w, h, px });
    }
}

#[derive(Clone, Copy)]
struct V {
    x: f32,
    y: f32,
    c: [f32; 4],
    u: f32,
    v: f32,
}

impl V {
    fn new(v: &Vertex, ppp: f32) -> Self {
        Self {
            x: v.pos.x * ppp,
            y: v.pos.y * ppp,
            c: [
                v.color.r() as f32,
                v.color.g() as f32,
                v.color.b() as f32,
                v.color.a() as f32,
            ],
            u: v.uv.x,
            v: v.uv.y,
        }
    }
}

/// Edge function `E(p) = a*x + b*y + c`, positive on the inner side.
#[derive(Clone, Copy)]
struct Edge {
    a: f32,
    b: f32,
    c: f32,
    /// Top-left fill rule: pixels exactly on this edge belong to the triangle.
    inclusive: bool,
}

impl Edge {
    fn new(p: V, q: V) -> Self {
        let (dx, dy) = (q.x - p.x, q.y - p.y);
        Self {
            a: -dy,
            b: dx,
            c: dy * p.x - dx * p.y,
            inclusive: dy < 0.0 || (dy == 0.0 && dx > 0.0),
        }
    }
    #[inline(always)]
    fn eval(&self, x: f32, y: f32) -> f32 {
        self.a * x + self.b * y + self.c
    }
    #[inline(always)]
    fn inside(&self, w: f32) -> bool {
        w > 0.0 || (w == 0.0 && self.inclusive)
    }
}

#[inline(always)]
fn pack(r: f32, g: f32, b: f32) -> u32 {
    let q = |v: f32| (v + 0.5).clamp(0.0, 255.0) as u32;
    (q(r) << 16) | (q(g) << 8) | q(b)
}

fn sample(level: &Level, nearest: bool, u: f32, v: f32) -> [f32; 4] {
    let (w, h) = (level.w as i32, level.h as i32);
    if w == 0 || h == 0 {
        return [255.0; 4];
    }
    let fx = u * w as f32 - 0.5;
    let fy = v * h as f32 - 0.5;
    let texel = |x: i32, y: i32| level.px[(y.clamp(0, h - 1) * w + x.clamp(0, w - 1)) as usize];
    if nearest {
        let c = texel((fx + 0.5).floor() as i32, (fy + 0.5).floor() as i32);
        return [c.r() as f32, c.g() as f32, c.b() as f32, c.a() as f32];
    }
    let (x0, y0) = (fx.floor(), fy.floor());
    let (tx, ty) = (fx - x0, fy - y0);
    let (x0, y0) = (x0 as i32, y0 as i32);
    let (p00, p10, p01, p11) = (
        texel(x0, y0),
        texel(x0 + 1, y0),
        texel(x0, y0 + 1),
        texel(x0 + 1, y0 + 1),
    );
    let mix = |f: fn(&Color32) -> u8| {
        let top = f(&p00) as f32 * (1.0 - tx) + f(&p10) as f32 * tx;
        let bottom = f(&p01) as f32 * (1.0 - tx) + f(&p11) as f32 * tx;
        top * (1.0 - ty) + bottom * ty
    };
    [mix(Color32::r), mix(Color32::g), mix(Color32::b), mix(Color32::a)]
}

#[allow(clippy::too_many_arguments)]
fn raster(target: &mut [u32], stride: usize, clip: [i32; 4], a: V, b: V, c: V, tex: Option<&Texture>) {
    let signed_area = (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    // Ensure a consistent winding so all edge functions are positive inside.
    let (b, c, area) = if signed_area < 0.0 {
        (c, b, -signed_area)
    } else {
        (b, c, signed_area)
    };
    if area < 1e-6 {
        return;
    }

    let min_x = (a.x.min(b.x).min(c.x).floor() as i32).max(clip[0]);
    let max_x = (a.x.max(b.x).max(c.x).ceil() as i32).min(clip[2]);
    let min_y = (a.y.min(b.y).min(c.y).floor() as i32).max(clip[1]);
    let max_y = (a.y.max(b.y).max(c.y).ceil() as i32).min(clip[3]);
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    // e0 is opposite to a (weight of a), e1 to b, e2 to c.
    let edges = [Edge::new(b, c), Edge::new(c, a), Edge::new(a, b)];
    let inv_area = 1.0 / area;

    // Texture: pick a mip level matching the on-screen size.
    let level = tex.map(|t| {
        let base = &t.levels[0];
        let uv_area = ((b.u - a.u) * (c.v - a.v) - (b.v - a.v) * (c.u - a.u)).abs()
            * base.w as f32
            * base.h as f32;
        let mut scale = (uv_area / area).sqrt();
        let mut i = 0;
        while scale >= 1.75 && i + 1 < t.levels.len() {
            scale *= 0.5;
            i += 1;
        }
        (&t.levels[i], t.nearest && i == 0)
    });

    let same_uv = a.u == b.u && b.u == c.u && a.v == b.v && b.v == c.v;
    let const_tex = if same_uv {
        Some(match level {
            Some((l, nearest)) => sample(l, nearest, a.u, a.v),
            None => [255.0; 4],
        })
    } else {
        None
    };
    let same_color = a.c == b.c && b.c == c.c;

    let attrs = |v: &V| [v.c[0], v.c[1], v.c[2], v.c[3], v.u, v.v];
    let (fa, fb, fc) = (attrs(&a), attrs(&b), attrs(&c));
    let mut dfdx = [0.0f32; 6];
    for k in 0..6 {
        dfdx[k] = (edges[0].a * fa[k] + edges[1].a * fb[k] + edges[2].a * fc[k]) * inv_area;
    }

    for y in min_y..max_y {
        let py = y as f32 + 0.5;

        // Conservative span of this row inside the triangle.
        let mut xs = min_x;
        let mut xe = max_x;
        let mut empty = false;
        for e in &edges {
            let w0 = e.eval(min_x as f32 + 0.5, py);
            if e.a > 0.0 {
                let t = (-w0 / e.a).floor() as i32 - 1;
                xs = xs.max(min_x.saturating_add(t));
            } else if e.a < 0.0 {
                let t = (w0 / -e.a).ceil() as i32 + 1;
                xe = xe.min(min_x.saturating_add(t));
            } else if w0 < 0.0 {
                empty = true;
            }
        }
        if empty || xs >= xe {
            continue;
        }

        // Tighten to the exact span: a triangle row is one contiguous run.
        let inside = |x: i32| {
            let px = x as f32 + 0.5;
            edges.iter().all(|e| e.inside(e.eval(px, py)))
        };
        while xs < xe && !inside(xs) {
            xs += 1;
        }
        while xe > xs && !inside(xe - 1) {
            xe -= 1;
        }
        if xs >= xe {
            continue;
        }

        let row = y as usize * stride;

        // Fast path: constant color (solid fills, most panel/row backgrounds).
        if same_color && let Some(t) = const_tex {
            const K: f32 = 1.0 / 255.0;
            let (sr, sg, sb, sa) = (a.c[0] * t[0] * K, a.c[1] * t[1] * K, a.c[2] * t[2] * K, a.c[3] * t[3] * K);
            let span = &mut target[row + xs as usize..row + xe as usize];
            if sa >= 254.5 {
                span.fill(pack(sr, sg, sb));
            } else if sa > 0.01 || sr > 0.01 || sg > 0.01 || sb > 0.01 {
                let k = 1.0 - sa * K;
                for d in span {
                    let v = *d;
                    *d = pack(
                        sr + ((v >> 16) & 0xFF) as f32 * k,
                        sg + ((v >> 8) & 0xFF) as f32 * k,
                        sb + (v & 0xFF) as f32 * k,
                    );
                }
            }
            continue;
        }

        // Attributes (r, g, b, a, u, v) are linear along the row: evaluate once, then step.
        let px = xs as f32 + 0.5;
        let (w0, w1, w2) = (edges[0].eval(px, py), edges[1].eval(px, py), edges[2].eval(px, py));
        let mut f = [0.0f32; 6];
        for k in 0..6 {
            f[k] = (w0 * fa[k] + w1 * fb[k] + w2 * fc[k]) * inv_area;
        }

        for x in xs..xe {
            let col = if same_color { a.c } else { [f[0], f[1], f[2], f[3]] };
            let t = match const_tex {
                Some(t) => t,
                None => match level {
                    Some((l, nearest)) => sample(l, nearest, f[4], f[5]),
                    None => [255.0; 4],
                },
            };
            for k in 0..6 {
                f[k] += dfdx[k];
            }

            const K: f32 = 1.0 / 255.0;
            let sa = col[3] * t[3] * K;
            let sr = col[0] * t[0] * K;
            let sg = col[1] * t[1] * K;
            let sb = col[2] * t[2] * K;
            if sa <= 0.01 && sr <= 0.01 && sg <= 0.01 && sb <= 0.01 {
                continue;
            }

            let i = row + x as usize;
            if sa >= 254.5 {
                target[i] = pack(sr, sg, sb);
            } else {
                let d = target[i];
                let k = 1.0 - sa * K;
                target[i] = pack(
                    sr + ((d >> 16) & 0xFF) as f32 * k,
                    sg + ((d >> 8) & 0xFF) as f32 * k,
                    sb + (d & 0xFF) as f32 * k,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Color32, CornerRadius, Frame, RawInput, Rect, pos2, vec2};

    fn run(ctx: &egui::Context, size: (usize, usize), ui_fn: impl FnMut(&mut egui::Ui)) -> Vec<u32> {
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(size.0 as f32, size.1 as f32))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, ui_fn);
        let mut r = Renderer::default();
        r.set_textures(&mut out.textures_delta);
        let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
        let mut buf = vec![0u32; size.0 * size.1];
        r.render(&mut buf, size.0, size.1, 1.0, &prims, Color32::BLACK);
        r.free_textures(&mut out.textures_delta);
        buf
    }

    fn ctx() -> egui::Context {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        ctx
    }

    #[test]
    fn opaque_fill_covers_content() {
        let ctx = ctx();
        let buf = run(&ctx, (200, 100), |ui| {
            let p = ui.painter();
            p.text(pos2(10.0, 40.0), egui::Align2::LEFT_CENTER, "Hintergrund Text", egui::FontId::proportional(20.0), Color32::WHITE);
            p.rect_filled(Rect::from_min_size(pos2(5.0, 20.0), vec2(190.0, 40.0)), CornerRadius::same(8), Color32::from_rgb(10, 20, 30));
        });
        for y in 25..55 {
            for x in 15..185 {
                assert_eq!(buf[y * 200 + x], 0x000A141E, "pixel {x},{y} not covered");
            }
        }
    }

    #[test]
    fn translucent_quad_has_no_seams() {
        let ctx = ctx();
        let buf = run(&ctx, (100, 100), |ui| {
            ui.painter().rect_filled(
                Rect::from_min_size(pos2(10.3, 10.7), vec2(70.0, 60.0)),
                CornerRadius::ZERO,
                Color32::from_rgba_unmultiplied(255, 255, 255, 100),
            );
        });
        let expected = buf[40 * 100 + 40];
        assert_ne!(expected, 0);
        for y in 13..68 {
            for x in 13..78 {
                assert_eq!(buf[y * 100 + x], expected, "seam at {x},{y}");
            }
        }
    }

    /// `cargo test --release render_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn render_speed() {
        let ctx = ctx();
        let ui_fn = |ui: &mut egui::Ui| {
            Frame::new().fill(Color32::from_gray(20)).show(ui, |ui| {
                ui.set_min_size(vec2(420.0, 720.0));
                for i in 0..14 {
                    ui.label(format!("Station {i} – ARTIST NAME – Some Song Title (Record Mix)"));
                    ui.add_space(30.0);
                }
            });
        };
        let _ = run(&ctx, (420, 720), ui_fn);
        let raw = RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 720.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, ui_fn);
        let mut r = Renderer::default();
        r.set_textures(&mut out.textures_delta);
        let prims = ctx.tessellate(out.shapes, 1.0);
        let mut buf = vec![0u32; 420 * 720];
        let t = std::time::Instant::now();
        for _ in 0..50 {
            r.render(&mut buf, 420, 720, 1.0, &prims, Color32::BLACK);
        }
        println!("render 420x720: {:.2} ms/frame", t.elapsed().as_secs_f64() * 1000.0 / 50.0);
        r.free_textures(&mut out.textures_delta);
    }
}
