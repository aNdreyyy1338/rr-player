//! Colors, fonts, global style and small vector icons.

use std::f32::consts::{PI, TAU};
use std::sync::Arc;

use egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Painter, Pos2,
    Rect, Shape, Stroke, TextStyle, Vec2, pos2, vec2,
};

pub const BG: Color32 = Color32::from_rgb(0x0D, 0x0E, 0x12);
pub const SURFACE: Color32 = Color32::from_rgb(0x16, 0x18, 0x1E);
pub const SURFACE_HI: Color32 = Color32::from_rgb(0x1E, 0x21, 0x29);
pub const TILE: Color32 = Color32::from_rgb(0x21, 0x24, 0x2D);
pub const BORDER: Color32 = Color32::from_rgb(0x25, 0x28, 0x31);
pub const TEXT: Color32 = Color32::from_rgb(0xEE, 0xF0, 0xF4);
pub const MUTED: Color32 = Color32::from_rgb(0x8B, 0x91, 0x9F);
pub const DIM: Color32 = Color32::from_rgb(0x5C, 0x61, 0x6D);
pub const ACCENT: Color32 = Color32::from_rgb(0xFF, 0x6A, 0x1A);
pub const ACCENT_HI: Color32 = Color32::from_rgb(0xFF, 0x86, 0x45);
pub const DANGER: Color32 = Color32::from_rgb(0xF2, 0x5C, 0x5C);

pub fn accent_soft() -> Color32 {
    Color32::from_rgba_unmultiplied(0xFF, 0x6A, 0x1A, 22)
}

pub const SEMIBOLD: &str = "semibold";

pub fn semibold(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(SEMIBOLD.into()))
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size, FontFamily::Proportional)
}

/// Uses the Windows system font (Segoe UI) – full Latin + Cyrillic coverage
/// without bundling font files into the binary.
pub fn install_fonts(ctx: &egui::Context) {
    let dir = std::env::var_os("WINDIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "C:\\Windows".into())
        .join("Fonts");
    let read = |names: &[&str]| {
        names
            .iter()
            .find_map(|n| std::fs::read(dir.join(n)).ok())
    };

    let regular = read(&["segoeui.ttf", "arial.ttf", "tahoma.ttf"]);
    let bold = read(&["seguisb.ttf", "segoeuib.ttf", "arialbd.ttf"]);

    let Some(regular) = regular else {
        return; // keep egui defaults (none) – text would be invisible, so bail out early
    };

    let mut fonts = FontDefinitions::empty();
    fonts
        .font_data
        .insert("ui".into(), Arc::new(FontData::from_owned(regular)));
    let mut bold_family = vec![];
    if let Some(bold) = bold {
        fonts
            .font_data
            .insert("ui-bold".into(), Arc::new(FontData::from_owned(bold)));
        bold_family.push("ui-bold".to_string());
    }
    bold_family.push("ui".to_string());

    fonts
        .families
        .insert(FontFamily::Proportional, vec!["ui".into()]);
    fonts
        .families
        .insert(FontFamily::Monospace, vec!["ui".into()]);
    fonts
        .families
        .insert(FontFamily::Name(SEMIBOLD.into()), bold_family);
    ctx.set_fonts(fonts);
}

pub fn apply_style(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.text_styles = [
            (TextStyle::Small, regular(11.5)),
            (TextStyle::Body, regular(14.0)),
            (TextStyle::Button, regular(13.5)),
            (TextStyle::Heading, semibold(18.0)),
            (TextStyle::Monospace, regular(13.0)),
        ]
        .into();

        style.spacing.item_spacing = vec2(8.0, 6.0);
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.scroll = egui::style::ScrollStyle::floating();
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.floating_allocated_width = 0.0;
        style.interaction.selectable_labels = false;

        let v = &mut style.visuals;
        v.dark_mode = true;
        v.panel_fill = BG;
        v.window_fill = SURFACE;
        v.extreme_bg_color = SURFACE;
        v.faint_bg_color = SURFACE_HI;
        v.override_text_color = Some(TEXT);
        v.hyperlink_color = ACCENT;
        v.selection.bg_fill = Color32::from_rgba_unmultiplied(0xFF, 0x6A, 0x1A, 90);
        v.selection.stroke = Stroke::new(1.0, ACCENT);
        v.text_cursor.stroke = Stroke::new(2.0, ACCENT);
        v.window_stroke = Stroke::new(1.0, BORDER);
        v.window_corner_radius = CornerRadius::same(12);
        v.menu_corner_radius = CornerRadius::same(10);
        v.popup_shadow = egui::Shadow::NONE;
        v.window_shadow = egui::Shadow::NONE;

        for w in [
            &mut v.widgets.noninteractive,
            &mut v.widgets.inactive,
            &mut v.widgets.hovered,
            &mut v.widgets.active,
            &mut v.widgets.open,
        ] {
            w.corner_radius = CornerRadius::same(8);
            w.bg_stroke = Stroke::NONE;
            w.fg_stroke.color = TEXT;
        }
        v.widgets.noninteractive.bg_fill = SURFACE;
        v.widgets.inactive.bg_fill = SURFACE_HI;
        v.widgets.inactive.weak_bg_fill = SURFACE_HI;
        v.widgets.hovered.bg_fill = TILE;
        v.widgets.hovered.weak_bg_fill = TILE;
        v.widgets.active.bg_fill = TILE;
        v.widgets.active.weak_bg_fill = TILE;
        v.widgets.noninteractive.fg_stroke.color = MUTED;
    });
}

/// 64×64 app icon (RGBA, width, height): orange disc with a white play symbol.
pub fn app_icon() -> (Vec<u8>, u32, u32) {
    const S: usize = 64;
    (icon_rgba(S, ACCENT), S as u32, S as u32)
}

/// The app icon as RGBA (`size`×`size`), drawn crisply at that size.
pub fn icon_rgba(size: usize, disc: Color32) -> Vec<u8> {
    const S: f32 = 64.0; // design grid
    const SS: usize = 4; // supersampling
    let k = size as f32 / S;
    let mut rgba = vec![0u8; size * size * 4];
    let c = size as f32 / 2.0;
    let r_out = c - k;
    // play triangle
    let tri = [
        pos2(c - 9.0 * k, c - 13.0 * k),
        pos2(c - 9.0 * k, c + 13.0 * k),
        pos2(c + 14.0 * k, c),
    ];
    let inside_tri = |p: Pos2| {
        let sign = |a: Pos2, b: Pos2, q: Pos2| (q.x - b.x) * (a.y - b.y) - (a.x - b.x) * (q.y - b.y);
        let d1 = sign(p, tri[0], tri[1]);
        let d2 = sign(p, tri[1], tri[2]);
        let d3 = sign(p, tri[2], tri[0]);
        !((d1 < 0.0 || d2 < 0.0 || d3 < 0.0) && (d1 > 0.0 || d2 > 0.0 || d3 > 0.0))
    };
    for y in 0..size {
        for x in 0..size {
            let (mut cov, mut white) = (0u32, 0u32);
            for sy in 0..SS {
                for sx in 0..SS {
                    let p = pos2(
                        x as f32 + (sx as f32 + 0.5) / SS as f32,
                        y as f32 + (sy as f32 + 0.5) / SS as f32,
                    );
                    if (p - pos2(c, c)).length() <= r_out {
                        cov += 1;
                        if inside_tri(p) {
                            white += 1;
                        }
                    }
                }
            }
            let n = (SS * SS) as f32;
            let a = cov as f32 / n;
            let w = if cov > 0 { white as f32 / cov as f32 } else { 0.0 };
            let mix = |ch: u8| (ch as f32 * (1.0 - w) + 255.0 * w).round() as u8;
            let i = (y * size + x) * 4;
            rgba[i] = mix(disc.r());
            rgba[i + 1] = mix(disc.g());
            rgba[i + 2] = mix(disc.b());
            rgba[i + 3] = (a * 255.0).round() as u8;
        }
    }
    rgba
}

// ---------------------------------------------------------------------------
// Vector icons

pub fn play_icon(p: &Painter, center: Pos2, size: f32, color: Color32) {
    let h = size * 0.5;
    let pts = vec![
        pos2(center.x - h * 0.42, center.y - h * 0.62),
        pos2(center.x - h * 0.42, center.y + h * 0.62),
        pos2(center.x + h * 0.62, center.y),
    ];
    p.add(Shape::convex_polygon(pts, color, Stroke::NONE));
}

pub fn stop_icon(p: &Painter, center: Pos2, size: f32, color: Color32) {
    let r = Rect::from_center_size(center, Vec2::splat(size * 0.36));
    p.rect_filled(r, CornerRadius::same(2), color);
}

pub fn speaker_icon(p: &Painter, rect: Rect, level: f32, muted: bool, color: Color32) {
    let c = rect.center();
    let s = rect.height() / 16.0;
    let body = Rect::from_min_max(pos2(c.x - 6.0 * s, c.y - 2.5 * s), pos2(c.x - 3.0 * s, c.y + 2.5 * s));
    p.rect_filled(body, CornerRadius::same(1), color);
    p.add(Shape::convex_polygon(
        vec![
            pos2(c.x - 3.2 * s, c.y - 2.5 * s),
            pos2(c.x + 1.0 * s, c.y - 6.0 * s),
            pos2(c.x + 1.0 * s, c.y + 6.0 * s),
            pos2(c.x - 3.2 * s, c.y + 2.5 * s),
        ],
        color,
        Stroke::NONE,
    ));
    let stroke = Stroke::new(1.4 * s.max(0.8), color);
    if muted || level <= 0.001 {
        let o = pos2(c.x + 5.0 * s, c.y);
        let d = 2.4 * s;
        p.line_segment([o + vec2(-d, -d), o + vec2(d, d)], stroke);
        p.line_segment([o + vec2(-d, d), o + vec2(d, -d)], stroke);
        return;
    }
    let waves = if level > 0.66 { 3 } else if level > 0.33 { 2 } else { 1 };
    for i in 0..waves {
        let r = (3.0 + i as f32 * 2.6) * s;
        arc(p, pos2(c.x + 1.2 * s, c.y), r, -0.9, 0.9, stroke);
    }
}

pub fn arc(p: &Painter, center: Pos2, radius: f32, from: f32, to: f32, stroke: Stroke) {
    let n = 16;
    let pts: Vec<Pos2> = (0..=n)
        .map(|i| {
            let t = from + (to - from) * i as f32 / n as f32;
            center + radius * vec2(t.cos(), t.sin())
        })
        .collect();
    p.add(Shape::line(pts, stroke));
}

pub fn spinner(p: &Painter, center: Pos2, radius: f32, time: f64, color: Color32) {
    let start = (time * 4.0) as f32 % TAU;
    arc(p, center, radius, start, start + PI * 0.6, Stroke::new(2.0, color));
}

fn star_points(center: Pos2, r: f32) -> (Vec<Pos2>, Vec<Pos2>) {
    let inner_r = r * 0.45;
    let mut outer = Vec::with_capacity(5);
    let mut inner = Vec::with_capacity(5);
    for i in 0..5 {
        let a = -PI / 2.0 + i as f32 * TAU / 5.0;
        outer.push(center + r * vec2(a.cos(), a.sin()));
        let b = a + TAU / 10.0;
        inner.push(center + inner_r * vec2(b.cos(), b.sin()));
    }
    (outer, inner)
}

pub fn star(p: &Painter, center: Pos2, r: f32, filled: bool, color: Color32) {
    let (outer, inner) = star_points(center, r);
    if filled {
        // star = convex pentagon + 5 convex tips
        p.add(Shape::convex_polygon(inner.clone(), color, Stroke::NONE));
        for i in 0..5 {
            let prev = inner[(i + 4) % 5];
            p.add(Shape::convex_polygon(
                vec![prev, outer[i], inner[i]],
                color,
                Stroke::NONE,
            ));
        }
    } else {
        let mut pts = Vec::with_capacity(10);
        for i in 0..5 {
            pts.push(outer[i]);
            pts.push(inner[i]);
        }
        p.add(Shape::closed_line(pts, Stroke::new(1.3, color)));
    }
}

pub fn search_icon(p: &Painter, center: Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    p.circle_stroke(center + vec2(-1.5, -1.5), 5.0, stroke);
    p.line_segment([center + vec2(2.2, 2.2), center + vec2(6.0, 6.0)], stroke);
}

pub fn close_icon(p: &Painter, center: Pos2, color: Color32) {
    let stroke = Stroke::new(1.5, color);
    let d = 4.0;
    p.line_segment([center + vec2(-d, -d), center + vec2(d, d)], stroke);
    p.line_segment([center + vec2(-d, d), center + vec2(d, -d)], stroke);
}

/// Three static equalizer bars marking the playing station.
pub fn eq_bars(p: &Painter, center: Pos2, color: Color32) {
    let heights = [7.0, 12.0, 9.0];
    for (i, h) in heights.iter().enumerate() {
        let x = center.x - 5.0 + i as f32 * 5.0;
        let r = Rect::from_min_max(pos2(x - 1.5, center.y + 6.0 - h), pos2(x + 1.5, center.y + 6.0));
        p.rect_filled(r, CornerRadius::same(1), color);
    }
}
