//! The user interface.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    self, Align, Color32, CornerRadius, FontId, Frame, Galley, Key, Layout, Margin, Modifiers,
    Pos2, Rect, RichText, Sense, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2,
};
use egui::load::SizedTexture;
use egui::text::{LayoutJob, TextFormat, TextWrapping};

use crate::api::{self, Catalog, Cmd, Msg, Station, Track};
use crate::audio::{Player, State};
use crate::images::{self, ImageJob, ImageLoader, ImgKey};
use crate::settings::Settings;
use crate::theme::{self, ACCENT, ACCENT_HI, BG, DANGER, DIM, MUTED, SURFACE, SURFACE_HI, TEXT, TILE};

/// Dark ink used on top of the orange accent (better contrast than white).
const ON_ACCENT: Color32 = Color32::from_rgb(0x14, 0x0C, 0x06);
const ROW_H: f32 = 60.0;
const ART: f32 = 88.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Favorites,
    Genre(u32),
}

enum Action {
    Select(u32),
    ToggleFavorite(u32),
}

pub struct App {
    catalog: Catalog,
    catalog_live: bool,
    catalog_error: Option<String>,
    now: HashMap<u32, Track>,

    logos: HashMap<u32, (String, TextureHandle)>,
    logo_pending: HashSet<u32>,
    logo_failed: HashSet<u32>,
    logo_px: u32,
    cover: Option<(u32, String, TextureHandle)>,
    cover_pending: Option<String>,
    cover_failed: Option<String>,

    player: Player,
    current: Option<u32>,
    autoplay: bool,

    settings: Settings,
    saved_settings: Settings,
    dirty_since: Option<Instant>,

    search: String,
    search_id: egui::Id,
    filter: Filter,
    chip_scroll: f32,

    rx: Receiver<Msg>,
    service: Sender<Cmd>,
    images: ImageLoader,
    active: Arc<AtomicBool>,
    window_title: String,
}

impl App {
    pub fn new(ctx: &egui::Context) -> Self {
        let ctx = ctx.clone();
        theme::install_fonts(&ctx);
        theme::apply_style(&ctx);

        let settings = Settings::load();
        let (tx, rx) = mpsc::channel();
        let agent = api::api_agent();
        let images = ImageLoader::new(agent.clone(), tx.clone(), ctx.clone(), 2);
        let active = Arc::new(AtomicBool::new(true));
        let service = api::spawn_service(agent, tx, ctx.clone(), Arc::clone(&active));
        let catalog = api::load_cached_catalog().unwrap_or_default();
        let volume = if settings.muted { 0.0 } else { settings.volume };
        let player = Player::new(ctx.clone(), volume);
        let logo_px = ((64.0 * ctx.pixels_per_point()).ceil() as u32).clamp(48, 160);

        let mut app = Self {
            catalog,
            catalog_live: false,
            catalog_error: None,
            now: HashMap::new(),
            logos: HashMap::new(),
            logo_pending: HashSet::new(),
            logo_failed: HashSet::new(),
            logo_px,
            cover: None,
            cover_pending: None,
            cover_failed: None,
            player,
            current: settings.last_station,
            autoplay: settings.was_playing,
            saved_settings: settings.clone(),
            settings,
            dirty_since: None,
            search: String::new(),
            search_id: egui::Id::unique("search"),
            filter: Filter::All,
            chip_scroll: 0.0,
            rx,
            service,
            images,
            active,
            window_title: String::new(),
        };
        app.try_autoplay();
        app
    }

    // -----------------------------------------------------------------------
    // State helpers

    fn station(&self, id: u32) -> Option<&Station> {
        self.catalog.stations.iter().find(|s| s.id == id)
    }

    fn current_station(&self) -> Option<&Station> {
        self.current.and_then(|id| self.station(id))
    }

    fn try_autoplay(&mut self) {
        if self.autoplay
            && let Some(id) = self.current
            && self.station(id).is_some()
        {
            self.autoplay = false;
            self.play(id);
        }
    }

    fn play(&mut self, id: u32) {
        let Some(url) = self
            .station(id)
            .and_then(|s| s.stream_url(self.settings.quality))
            .map(str::to_owned)
        else {
            return;
        };
        if self.current != Some(id) {
            self.cover = None;
            self.cover_pending = None;
        }
        self.current = Some(id);
        self.settings.last_station = Some(id);
        self.player.play(url);
        let _ = self.service.send(Cmd::RefreshNow);
    }

    pub fn toggle_playback(&mut self) {
        if self.player.state().is_active() {
            self.player.stop();
        } else if let Some(id) = self.current.filter(|&id| self.station(id).is_some()) {
            self.play(id);
        } else if let Some(id) = self.catalog.stations.first().map(|s| s.id) {
            self.play(id);
        }
    }

    fn apply_volume(&self) {
        let v = if self.settings.muted { 0.0 } else { self.settings.volume };
        self.player.set_volume(v);
    }

    fn handle(&mut self, ctx: &egui::Context, action: Action) {
        match action {
            Action::Select(id) => {
                if self.current == Some(id) && self.player.state().is_active() {
                    self.player.stop();
                } else {
                    self.play(id);
                }
            }
            Action::ToggleFavorite(id) => self.settings.toggle_favorite(id),
        }
        ctx.request_repaint();
    }

    fn filtered(&self) -> Vec<usize> {
        let query = self.search.trim().to_lowercase();
        self.catalog
            .stations
            .iter()
            .enumerate()
            .filter(|(_, s)| match self.filter {
                Filter::All => true,
                Filter::Favorites => self.settings.is_favorite(s.id),
                Filter::Genre(g) => s.genre.iter().any(|x| x.id == g),
            })
            .filter(|(_, s)| {
                query.is_empty()
                    || s.name().to_lowercase().contains(&query)
                    || s.description().to_lowercase().contains(&query)
                    || self
                        .now
                        .get(&s.id)
                        .is_some_and(|t| t.line().to_lowercase().contains(&query))
            })
            .map(|(i, _)| i)
            .collect()
    }

    // -----------------------------------------------------------------------
    // Background results

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::Catalog(catalog) => {
                    // Drop textures whose logo changed on the website.
                    for s in &catalog.stations {
                        let url = s.logo_url().unwrap_or_default();
                        if self.logos.get(&s.id).is_some_and(|(u, _)| u != url) {
                            self.logos.remove(&s.id);
                        }
                    }
                    let ids: HashSet<u32> = catalog.stations.iter().map(|s| s.id).collect();
                    self.logos.retain(|id, _| ids.contains(id));
                    self.logo_failed.clear();
                    self.catalog = catalog;
                    self.catalog_live = true;
                    self.catalog_error = None;
                    self.try_autoplay();
                }
                Msg::CatalogError(e) => self.catalog_error = Some(e),
                Msg::Now(now) => self.now = now,
                Msg::NowError => {}
                Msg::Image(res) => match res.key {
                    ImgKey::Logo(id) => {
                        self.logo_pending.remove(&id);
                        match res.image {
                            Some(img) => {
                                let tex = ctx.load_texture(format!("logo-{id}"), img, TextureOptions::LINEAR);
                                self.logos.insert(id, (res.url, tex));
                            }
                            None => {
                                self.logo_failed.insert(id);
                            }
                        }
                    }
                    ImgKey::Cover(url) => {
                        if self.cover_pending.as_deref() == Some(url.as_str()) {
                            self.cover_pending = None;
                            match (res.image, self.current) {
                                (Some(img), Some(id)) => {
                                    let tex = ctx.load_texture("cover", img, TextureOptions::LINEAR);
                                    self.cover = Some((id, url, tex));
                                }
                                _ => {
                                    // Show the station logo instead; don't retry this URL.
                                    self.cover = None;
                                    self.cover_failed = Some(url);
                                }
                            }
                        }
                    }
                },
            }
        }
    }

    fn request_images(&mut self, ctx: &egui::Context) {
        for s in &self.catalog.stations {
            if self.logos.contains_key(&s.id)
                || self.logo_pending.contains(&s.id)
                || self.logo_failed.contains(&s.id)
            {
                continue;
            }
            let Some(url) = s.logo_url() else { continue };
            self.logo_pending.insert(s.id);
            self.images.request(ImageJob {
                key: ImgKey::Logo(s.id),
                url: url.to_owned(),
                px: self.logo_px,
                cache_path: Some(images::logo_cache_path(s.id, url)),
            });
        }

        let wanted = self
            .current
            .and_then(|id| self.now.get(&id))
            .and_then(|t| t.cover_url())
            .map(str::to_owned);
        match wanted {
            None => {
                self.cover = None;
                self.cover_pending = None;
            }
            Some(url) => {
                let have = self
                    .cover
                    .as_ref()
                    .is_some_and(|(id, u, _)| Some(*id) == self.current && *u == url);
                if !have
                    && self.cover_pending.as_deref() != Some(url.as_str())
                    && self.cover_failed.as_deref() != Some(url.as_str())
                {
                    if self.cover.as_ref().is_some_and(|(id, _, _)| Some(*id) != self.current) {
                        self.cover = None;
                    }
                    self.cover_pending = Some(url.clone());
                    let px = ((ART * ctx.pixels_per_point()).ceil() as u32).clamp(64, 300);
                    self.images.request(ImageJob {
                        key: ImgKey::Cover(url.clone()),
                        url,
                        px,
                        cache_path: None,
                    });
                }
            }
        }
    }

    fn update_window_title(&mut self, ctx: &egui::Context) {
        let title = match (self.player.state().is_active(), self.current_station()) {
            (true, Some(st)) => match self.now.get(&st.id) {
                Some(t) => format!("{} · {}", t.line(), st.name()),
                None => format!("{} · RR Player", st.name()),
            },
            _ => "RR Player".to_owned(),
        };
        if title != self.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.window_title = title;
        }
    }

    fn autosave(&mut self, ctx: &egui::Context) {
        self.settings.was_playing = self.player.state().is_active();
        if self.settings == self.saved_settings {
            self.dirty_since = None;
            return;
        }
        let since = *self.dirty_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= Duration::from_millis(1500) {
            self.settings.save();
            self.saved_settings = self.settings.clone();
            self.dirty_since = None;
        } else {
            ctx.request_repaint_after(Duration::from_millis(1600));
        }
    }

    fn shortcuts(&mut self, ctx: &egui::Context) {
        let typing = ctx.egui_wants_keyboard_input();
        if !typing && ctx.input(|i| i.key_pressed(Key::Space)) {
            self.toggle_playback();
        }
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            ctx.memory_mut(|m| m.request_focus(self.search_id));
        }
        if typing && ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.search.clear();
            ctx.memory_mut(|m| m.surrender_focus(self.search_id));
        }
    }

    // -----------------------------------------------------------------------
    // UI sections

    fn now_playing(&mut self, ui: &mut Ui) {
        let state = self.player.state();
        Frame::new()
            .fill(SURFACE)
            .corner_radius(16)
            .inner_margin(14)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.now_info(ui);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    self.play_button(ui, state);
                    ui.add_space(6.0);
                    self.volume_controls(ui);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.state_label(ui, state);
                    });
                });
            });
    }

    fn now_info(&mut self, ui: &mut Ui) {
        let width = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(vec2(width, ART), Sense::hover());
        let art = Rect::from_min_size(rect.min, Vec2::splat(ART));
        let painter = ui.painter().clone();

        let station = self.current_station();
        let logo = station.and_then(|s| self.logos.get(&s.id)).map(|(_, t)| t.id());
        let cover = self
            .cover
            .as_ref()
            .filter(|(id, _, _)| Some(*id) == self.current)
            .map(|(_, _, t)| t.id());

        if let Some(cover) = cover {
            egui::Image::new(SizedTexture::new(cover, art.size()))
                .corner_radius(12)
                .paint_at(ui, art);
            if let Some(logo) = logo {
                let badge = Rect::from_min_size(art.max - vec2(30.0, 30.0), Vec2::splat(26.0));
                painter.rect_filled(badge.expand(2.0), CornerRadius::same(8), SURFACE);
                painter.rect_filled(badge, CornerRadius::same(7), TILE);
                egui::Image::new(SizedTexture::new(logo, badge.size()))
                    .paint_at(ui, badge.shrink(3.0));
            }
        } else {
            painter.rect_filled(art, CornerRadius::same(12), TILE);
            match logo {
                Some(logo) => egui::Image::new(SizedTexture::new(logo, art.size()))
                    .paint_at(ui, art.shrink(12.0)),
                None => theme::play_icon(&painter, art.center(), 40.0, DIM),
            }
        }

        let x = art.right() + 14.0;
        let w = (rect.right() - x).max(10.0);
        let (kicker, title, subtitle) = match station {
            Some(st) => {
                let track = self.now.get(&st.id);
                let kicker = st.name().to_uppercase();
                match track {
                    Some(t) if !t.song().is_empty() => (kicker, t.song().to_owned(), t.artist().to_owned()),
                    Some(t) => (kicker, t.line(), st.description().to_owned()),
                    None => (kicker, st.name().to_owned(), st.description().to_owned()),
                }
            }
            None => (
                "RADIO RECORD".to_owned(),
                "Kein Sender gewählt".to_owned(),
                "Wähle unten einen Sender aus".to_owned(),
            ),
        };

        let g1 = layout(ui, &kicker, theme::semibold(11.5), ACCENT, w);
        let g2 = layout(ui, &title, theme::semibold(18.0), TEXT, w);
        let g3 = layout(ui, &subtitle, theme::regular(13.5), MUTED, w);
        let total = g1.size().y + 3.0 + g2.size().y + 1.0 + g3.size().y;
        let mut y = art.center().y - total / 2.0;
        let h1 = g1.size().y;
        painter.galley(pos2(x, y), g1, TEXT);
        y += h1 + 3.0;
        let h2 = g2.size().y;
        painter.galley(pos2(x, y), g2, TEXT);
        y += h2 + 1.0;
        painter.galley(pos2(x, y), g3, TEXT);
    }

    fn play_button(&mut self, ui: &mut Ui, state: State) {
        let (rect, resp) = ui.allocate_exact_size(Vec2::splat(54.0), Sense::click());
        let painter = ui.painter();
        let c = rect.center();
        let fill = if resp.hovered() { ACCENT_HI } else { ACCENT };
        painter.circle_filled(c, 23.0, fill);
        if state.is_active() {
            theme::stop_icon(painter, c, 46.0, ON_ACCENT);
        } else {
            theme::play_icon(painter, c + vec2(1.5, 0.0), 30.0, ON_ACCENT);
        }
        if matches!(state, State::Connecting | State::Buffering | State::Reconnecting) {
            let time = ui.input(|i| i.time);
            theme::spinner(painter, c, 26.0, time, ACCENT);
            ui.ctx().request_repaint_after(Duration::from_millis(33));
        }
        let resp = resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(if state.is_active() { "Stopp (Leertaste)" } else { "Abspielen (Leertaste)" });
        if resp.clicked() {
            self.toggle_playback();
        }
    }

    fn volume_controls(&mut self, ui: &mut Ui) {
        let (srect, sresp) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::click());
        let color = if sresp.hovered() { TEXT } else { MUTED };
        theme::speaker_icon(ui.painter(), srect, self.settings.volume, self.settings.muted, color);
        let sresp = sresp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(if self.settings.muted { "Ton an" } else { "Stumm" });
        if sresp.clicked() {
            self.settings.muted = !self.settings.muted;
            self.apply_volume();
        }

        let width = (ui.available_width() - 90.0).clamp(60.0, 200.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, 26.0), Sense::click_and_drag());
        let track = Rect::from_center_size(rect.center(), vec2(width - 14.0, 4.0));

        let mut changed = false;
        if (resp.dragged() || resp.clicked())
            && let Some(p) = resp.interact_pointer_pos()
        {
            self.settings.volume = ((p.x - track.left()) / track.width()).clamp(0.0, 1.0);
            changed = true;
        }
        if resp.hovered() {
            let scroll = ui.input(|i| i.smooth_scroll_delta.y);
            if scroll != 0.0 {
                self.settings.volume = (self.settings.volume + scroll / 600.0).clamp(0.0, 1.0);
                changed = true;
            }
        }
        if changed {
            self.settings.muted = false;
            self.apply_volume();
        }

        let v = if self.settings.muted { 0.0 } else { self.settings.volume };
        let painter = ui.painter();
        painter.rect_filled(track, CornerRadius::same(2), TILE);
        let filled = Rect::from_min_max(track.min, pos2(track.left() + track.width() * v, track.max.y));
        let active = resp.hovered() || resp.dragged();
        painter.rect_filled(filled, CornerRadius::same(2), if active { ACCENT } else { TEXT });
        let knob = pos2(filled.right(), track.center().y);
        painter.circle_filled(knob, if active { 7.0 } else { 5.5 }, TEXT);

        resp.on_hover_text(format!("Lautstärke {:.0} %", v * 100.0));
    }

    fn state_label(&self, ui: &mut Ui, state: State) {
        let (text, color) = match state {
            State::Playing => ("LIVE", ACCENT),
            State::Connecting => ("Verbinde …", MUTED),
            State::Buffering => ("Puffern …", MUTED),
            State::Reconnecting => ("Neuverbindung …", DANGER),
            State::Stopped => ("", MUTED),
        };
        let error = self.player.error();
        if text.is_empty() {
            return;
        }
        let galley = ui
            .painter()
            .layout_no_wrap(text.to_owned(), theme::semibold(11.5), color);
        let dot = state == State::Playing;
        let size = galley.size() + vec2(if dot { 14.0 } else { 0.0 }, 0.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
        let mut x = rect.left();
        if dot {
            ui.painter()
                .circle_filled(pos2(x + 4.0, rect.center().y), 3.5, ACCENT);
            x += 14.0;
        }
        ui.painter()
            .galley(pos2(x, rect.center().y - galley.size().y / 2.0), galley, color);
        if let Some(e) = error {
            resp.on_hover_text(e);
        }
    }

    fn filters(&mut self, ui: &mut Ui) {
        // Search field
        Frame::new()
            .fill(SURFACE)
            .corner_radius(10)
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (irect, _) = ui.allocate_exact_size(vec2(18.0, 20.0), Sense::hover());
                    theme::search_icon(ui.painter(), irect.center(), DIM);
                    let clear_w = if self.search.is_empty() { 0.0 } else { 24.0 };
                    let edit = egui::TextEdit::singleline(&mut self.search)
                        .id(self.search_id)
                        .frame(Frame::NONE)
                        .font(theme::regular(14.0))
                        .hint_text(RichText::new("Sender oder Titel suchen").color(DIM))
                        .desired_width(ui.available_width() - clear_w);
                    ui.add(edit);
                    if !self.search.is_empty() {
                        let (crect, cresp) = ui.allocate_exact_size(vec2(20.0, 20.0), Sense::click());
                        let col = if cresp.hovered() { TEXT } else { MUTED };
                        theme::close_icon(ui.painter(), crect.center(), col);
                        if cresp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                            self.search.clear();
                        }
                    }
                });
            });

        ui.add_space(8.0);

        // Filter chips (vertical mouse wheel scrolls them horizontally)
        let mut area = egui::ScrollArea::horizontal()
            .id_salt("chips")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden);
        let hovered = ui.rect_contains_pointer(Rect::from_min_size(
            ui.cursor().min,
            vec2(ui.available_width(), 30.0),
        ));
        if hovered {
            let dy = ui.input(|i| i.smooth_scroll_delta.y);
            if dy != 0.0 {
                self.chip_scroll = (self.chip_scroll - dy).max(0.0);
                area = area.horizontal_scroll_offset(self.chip_scroll);
            }
        }
        let genres: Vec<(u32, String)> = self
            .catalog
            .genres
            .iter()
            .map(|g| (g.id, g.name.clone().unwrap_or_default()))
            .collect();
        let out = area.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if chip(ui, "Alle", self.filter == Filter::All) {
                    self.filter = Filter::All;
                }
                let fav_count = self.settings.favorites.len();
                let fav_label = if fav_count > 0 {
                    format!("Favoriten  {fav_count}")
                } else {
                    "Favoriten".to_owned()
                };
                if chip(ui, &fav_label, self.filter == Filter::Favorites) {
                    self.filter = if self.filter == Filter::Favorites { Filter::All } else { Filter::Favorites };
                }
                for (id, name) in &genres {
                    let selected = self.filter == Filter::Genre(*id);
                    if chip(ui, name, selected) {
                        self.filter = if selected { Filter::All } else { Filter::Genre(*id) };
                    }
                }
            });
        });
        self.chip_scroll = out.state.clamped_offset().x;

        // Soft edges hint that the chip row can be scrolled.
        let rect = out.inner_rect;
        let fade_w = 28.0_f32.min(rect.width() / 4.0);
        if self.chip_scroll > 1.0 {
            fade(ui.painter(), Rect::from_min_size(rect.min, vec2(fade_w, rect.height())), false);
        }
        if out.content_size.x - self.chip_scroll > rect.width() + 1.0 {
            let r = Rect::from_min_max(pos2(rect.right() - fade_w, rect.top()), rect.max);
            fade(ui.painter(), r, true);
        }
    }

    fn station_list(&mut self, ui: &mut Ui) {
        let rows = self.filtered();
        if rows.is_empty() {
            let msg = if self.catalog.stations.is_empty() {
                match &self.catalog_error {
                    Some(_) => "Senderliste konnte nicht geladen werden.\nNeuer Versuch läuft automatisch …",
                    None => "Senderliste wird geladen …",
                }
            } else if self.filter == Filter::Favorites && self.search.is_empty() {
                "Noch keine Favoriten.\nTippe auf den Stern neben einem Sender."
            } else {
                "Keine Treffer."
            };
            ui.add_space(40.0);
            ui.vertical_centered(|ui| {
                ui.label(RichText::new(msg).color(MUTED).font(theme::regular(13.5)));
            });
            return;
        }

        let mut action = None;
        ui.spacing_mut().item_spacing.y = 2.0;
        egui::ScrollArea::vertical()
            .id_salt("stations")
            .auto_shrink([false, false])
            .show_rows(ui, ROW_H, rows.len(), |ui, range| {
                ui.add_space(2.0);
                for &i in &rows[range] {
                    if let Some(a) = self.station_row(ui, i) {
                        action = Some(a);
                    }
                }
            });
        if let Some(a) = action {
            self.handle(ui.ctx(), a);
        }
    }

    fn station_row(&self, ui: &mut Ui, index: usize) -> Option<Action> {
        let st = &self.catalog.stations[index];
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
        if !ui.is_rect_visible(rect) {
            return None;
        }
        let painter = ui.painter().clone();
        let is_current = self.current == Some(st.id);
        let playing = is_current && self.player.state().is_active();
        let hovered = ui.rect_contains_pointer(rect);

        let bg = if playing {
            theme::accent_soft()
        } else if hovered {
            SURFACE_HI
        } else if is_current {
            SURFACE
        } else {
            Color32::TRANSPARENT
        };
        let row = rect.shrink2(vec2(8.0, 0.0));
        painter.rect_filled(row, CornerRadius::same(12), bg);

        // Logo tile
        let tile = Rect::from_center_size(pos2(row.left() + 8.0 + 22.0, row.center().y), Vec2::splat(44.0));
        painter.rect_filled(tile, CornerRadius::same(10), TILE);
        match self.logos.get(&st.id) {
            Some((_, tex)) => egui::Image::new(SizedTexture::new(tex.id(), tile.size()))
                .paint_at(ui, tile.shrink(5.0)),
            None => {
                let initial: String = st.name().chars().take(2).collect();
                painter.text(
                    tile.center(),
                    egui::Align2::CENTER_CENTER,
                    initial,
                    theme::semibold(14.0),
                    DIM,
                );
            }
        }

        // Favorite star
        let fav = self.settings.is_favorite(st.id);
        let star_c = pos2(row.right() - 20.0, row.center().y);
        let star_rect = Rect::from_center_size(star_c, Vec2::splat(30.0));
        let star_resp = ui.interact(star_rect, egui::Id::unique(("star", st.id)), Sense::click());
        if fav || hovered {
            let color = if fav {
                ACCENT
            } else if star_resp.hovered() {
                TEXT
            } else {
                DIM
            };
            theme::star(&painter, star_c, 7.5, fav, color);
        }

        let mut text_right = star_rect.left() - 2.0;
        if playing {
            theme::eq_bars(&painter, pos2(text_right - 8.0, row.center().y), ACCENT);
            text_right -= 22.0;
        }

        // Texts
        let x = tile.right() + 12.0;
        let w = (text_right - x).max(10.0);
        let title_color = if is_current { ACCENT_HI } else { TEXT };
        let title = layout(ui, st.name(), theme::semibold(14.5), title_color, w);
        let sub_text = self
            .now
            .get(&st.id)
            .map(Track::line)
            .unwrap_or_else(|| st.description().to_owned());
        let sub = layout(ui, &sub_text, theme::regular(12.5), MUTED, w);
        let total = title.size().y + 2.0 + sub.size().y;
        let top = row.center().y - total / 2.0;
        let th = title.size().y;
        painter.galley(pos2(x, top), title, title_color);
        painter.galley(pos2(x, top + th + 2.0), sub, MUTED);

        if star_resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(if fav { "Aus Favoriten entfernen" } else { "Zu Favoriten" })
            .clicked()
        {
            return Some(Action::ToggleFavorite(st.id));
        }
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let resp = if st.description().is_empty() {
            resp
        } else {
            resp.on_hover_text(st.description())
        };
        resp.clicked().then_some(Action::Select(st.id))
    }

    fn status_bar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            let n = self.catalog.stations.len();
            let left = if self.catalog_live {
                format!("{n} Sender")
            } else if self.catalog_error.is_some() {
                format!("{n} Sender · offline")
            } else {
                format!("{n} Sender · aktualisiere …")
            };
            ui.label(RichText::new(left).font(theme::regular(12.0)).color(DIM));

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let label = format!("Qualität  {}", self.settings.quality.label());
                let galley = ui.painter().layout_no_wrap(label, theme::regular(12.0), MUTED);
                let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(16.0, 8.0), Sense::click());
                if resp.hovered() {
                    ui.painter().rect_filled(rect, CornerRadius::same(6), SURFACE_HI);
                }
                let color = if resp.hovered() { TEXT } else { MUTED };
                ui.painter().galley(rect.center() - galley.size() / 2.0, galley, color);
                let resp = resp
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text("Stream-Qualität wechseln (AAC+ 32 / 64 / 96 kbps)");
                if resp.clicked() {
                    self.settings.quality = self.settings.quality.next();
                    if self.player.state().is_active()
                        && let Some(id) = self.current
                    {
                        self.play(id);
                    }
                }
            });
        });
    }
}

// ---------------------------------------------------------------------------
// Widgets

fn layout(ui: &Ui, text: &str, font: FontId, color: Color32, max_width: f32) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(text.to_owned(), TextFormat::simple(font, color));
    job.wrap = TextWrapping::truncate_at_width(max_width);
    ui.painter().layout_job(job)
}

/// Horizontal gradient from transparent to the background color.
fn fade(painter: &egui::Painter, rect: Rect, to_right: bool) {
    let (l, r) = if to_right {
        (Color32::TRANSPARENT, BG)
    } else {
        (BG, Color32::TRANSPARENT)
    };
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), l);
    mesh.colored_vertex(rect.right_top(), r);
    mesh.colored_vertex(rect.right_bottom(), r);
    mesh.colored_vertex(rect.left_bottom(), l);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));
}

fn chip(ui: &mut Ui, text: &str, selected: bool) -> bool {
    let color = if selected { ON_ACCENT } else { MUTED };
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_owned(), theme::semibold(12.0), color);
    let size = galley.size() + vec2(24.0, 12.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click());
    let fill = if selected {
        ACCENT
    } else if resp.hovered() {
        SURFACE_HI
    } else {
        SURFACE
    };
    let radius = (size.y / 2.0).min(255.0) as u8;
    ui.painter().rect_filled(rect, CornerRadius::same(radius), fill);
    let text_color = if selected {
        ON_ACCENT
    } else if resp.hovered() {
        TEXT
    } else {
        MUTED
    };
    let pos: Pos2 = rect.center() - galley.size() / 2.0;
    ui.painter().galley(pos, galley, text_color);
    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

// ---------------------------------------------------------------------------

impl App {
    /// Runs before every UI pass and also while the window is minimized.
    pub fn logic(&mut self, ctx: &egui::Context) {
        self.drain_messages(ctx);
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        self.active
            .store(!minimized || self.player.state().is_active(), Ordering::Relaxed);
        self.request_images(ctx);
        self.update_window_title(ctx);
        self.autosave(ctx);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        self.shortcuts(&ctx);

        egui::Panel::top("now_playing")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(BG).inner_margin(Margin {
                left: 14,
                right: 14,
                top: 14,
                bottom: 6,
            }))
            .show(ui, |ui| self.now_playing(ui));

        egui::Panel::top("filters")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(BG).inner_margin(Margin {
                left: 14,
                right: 14,
                top: 6,
                bottom: 8,
            }))
            .show(ui, |ui| self.filters(ui));

        egui::Panel::bottom("status")
            .resizable(false)
            .show_separator_line(false)
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(14, 6)))
            .show(ui, |ui| self.status_bar(ui));

        egui::CentralPanel::default()
            .frame(Frame::new().fill(BG).inner_margin(Margin::symmetric(6, 0)))
            .show(ui, |ui| self.station_list(ui));
    }

    /// "Track · Station" while playing, otherwise "RR Player" (also the tray tooltip).
    pub fn title(&self) -> &str {
        &self.window_title
    }

    pub fn is_playing(&self) -> bool {
        self.player.state().is_active()
    }

    pub fn set_window_geometry(&mut self, geometry: crate::settings::WindowGeometry) {
        self.settings.window = Some(geometry);
    }

    pub fn on_exit(&mut self) {
        self.settings.was_playing = self.player.state().is_active();
        self.settings.save();
        self.player.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the real UI headless (no input) and reports the repaint delays egui asks for.
    /// Uses the settings/catalog from APPDATA, so point it at a test profile:
    /// `APPDATA=... LOCALAPPDATA=... cargo test --release idle_repaint -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn idle_repaint() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        let mut continuous = 0;
        for i in 0..40 {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 720.0))),
                time: Some(i as f64 * 0.25),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| {
                app.logic(ui.ctx());
                app.ui(ui);
            });
            out.textures_delta.clear();
            let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            if delay < Duration::from_millis(100) {
                continuous += 1;
            }
            println!(
                "frame {i:2}: state {:?} repaint in {}",
                app.player.state(),
                if delay > Duration::from_secs(3600) { "never".to_string() } else { format!("{delay:?}") }
            );
            std::thread::sleep(Duration::from_millis(250));
        }
        app.on_exit();
        println!("frames asking for quick repaint: {continuous}/40");
    }

    /// `cargo test --release frame_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn frame_cost() {
        let ctx = egui::Context::default();
        let mut app = App::new(&ctx);
        let mut renderer = crate::render::Renderer::default();
        let mut buf = vec![0u32; 420 * 720];
        // let images & catalog arrive
        for i in 0..20 {
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 720.0))),
                time: Some(i as f64 * 0.1),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |ui| { app.logic(ui.ctx()); app.ui(ui); });
            renderer.set_textures(&mut out.textures_delta);
            renderer.free_textures(&mut out.textures_delta);
            std::thread::sleep(Duration::from_millis(100));
        }
        let (mut t_ui, mut t_tess, mut t_render) = (0.0, 0.0, 0.0);
        let n = 300;
        for i in 0..n {
            let y = 360.0 + 120.0 * (i as f32 / 40.0).sin() + 120.0;
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 720.0))),
                time: Some(2.0 + i as f64 * 0.016),
                events: vec![egui::Event::PointerMoved(pos2(60.0 + (i % 300) as f32, y))],
                ..Default::default()
            };
            let t = Instant::now();
            let mut out = ctx.run_ui(raw, |ui| { app.logic(ui.ctx()); app.ui(ui); });
            t_ui += t.elapsed().as_secs_f64();
            let t = Instant::now();
            renderer.set_textures(&mut out.textures_delta);
            let prims = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
            t_tess += t.elapsed().as_secs_f64();
            let t = Instant::now();
            renderer.render(&mut buf, 420, 720, 1.0, &prims, BG);
            t_render += t.elapsed().as_secs_f64();
            renderer.free_textures(&mut out.textures_delta);
        }
        let ms = |s: f64| s * 1000.0 / n as f64;
        println!("per frame: ui pass {:.2} ms, tessellate {:.2} ms, render {:.2} ms", ms(t_ui), ms(t_tess), ms(t_render));
        app.on_exit();
    }
}
