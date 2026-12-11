#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! RR Player – a lightweight Radio Record player.
//!
//! The window shell is deliberately minimal: winit for the window, egui for
//! the UI and a small CPU rasterizer presenting through GDI (softbuffer).

mod api;
mod app;
mod audio;
mod images;
mod render;
mod settings;
mod theme;
mod tray;

use std::num::NonZeroU32;
use std::rc::Rc;
use std::time::{Duration, Instant};

use egui::{ViewportId, ViewportInfo};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::{Icon, Theme, Window, WindowId};

/// Upper bound for the font atlas & textures – keeps the atlas small.
const MAX_TEXTURE_SIDE: usize = 2048;

enum UserEvent {
    Repaint(Duration),
    Tray(tray::TrayEvent),
}

struct Gui {
    window: Rc<Window>,
    surface: softbuffer::Surface<Rc<Window>, Rc<Window>>,
    state: egui_winit::State,
    info: ViewportInfo,
    app: app::App,
    shown: bool,
    /// Input collected while minimized, handed to the next ui pass.
    pending_input: Option<egui::RawInput>,
    /// Last on-screen geometry – still known while the window sits in the tray.
    geometry: Option<settings::WindowGeometry>,
    focused: bool,
    /// Clicking the tray icon activates the taskbar first, so "was the window
    /// in front?" means "did it lose focus just now?".
    blurred_at: Option<Instant>,
}

impl Gui {
    fn remember_geometry(&mut self) {
        let window = &self.window;
        if window.is_minimized() == Some(true) || window.is_visible() == Some(false) {
            return;
        }
        let Ok(pos) = window.outer_position() else { return };
        let size = window.inner_size().to_logical::<f32>(window.scale_factor());
        if size.width >= 1.0 && size.height >= 1.0 {
            self.geometry = Some(settings::WindowGeometry {
                x: pos.x,
                y: pos.y,
                width: size.width,
                height: size.height,
            });
        }
    }

    fn in_front(&self) -> bool {
        self.window.is_minimized() != Some(true)
            && self.window.is_visible() != Some(false)
            && (self.focused || self.blurred_at.is_some_and(|t| t.elapsed() < Duration::from_millis(800)))
    }

    fn show(&self) {
        self.window.set_visible(true);
        self.window.set_minimized(false);
        self.window.focus_window();
    }
}

/// Minimum interval between logic ticks while the window is minimized.
const HIDDEN_TICK: Duration = Duration::from_millis(500);
/// Frame cap while the window is visible (~60 fps).
const FRAME_INTERVAL: Duration = Duration::from_millis(16);

fn is_hidden(window: &Window) -> bool {
    let size = window.inner_size();
    window.is_minimized() == Some(true) || size.width == 0 || size.height == 0
}

struct Shell {
    ctx: egui::Context,
    proxy: EventLoopProxy<UserEvent>,
    renderer: render::Renderer,
    gui: Option<Gui>,
    next_repaint: Option<Instant>,
    last_frame: Instant,
    /// Hash of the last presented frame, to skip re-rasterizing identical frames.
    last_hash: Option<u64>,
    tray: Option<tray::Tray>,
}

/// Cheap FNV-style hash over everything that determines the rendered pixels.
fn frame_hash(primitives: &[egui::ClippedPrimitive], width: u32, height: u32) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |v: u32| h = (h ^ u64::from(v)).wrapping_mul(0x0000_0100_0000_01b3);
    mix(width);
    mix(height);
    for p in primitives {
        let r = p.clip_rect;
        for v in [r.min.x, r.min.y, r.max.x, r.max.y] {
            mix(v.to_bits());
        }
        if let egui::epaint::Primitive::Mesh(mesh) = &p.primitive {
            match mesh.texture_id {
                egui::TextureId::Managed(id) => mix(id as u32),
                egui::TextureId::User(id) => mix(id as u32 | 0x8000_0000),
            }
            for v in &mesh.vertices {
                mix(v.pos.x.to_bits());
                mix(v.pos.y.to_bits());
                mix(v.uv.x.to_bits());
                mix(v.uv.y.to_bits());
                mix(u32::from_le_bytes(v.color.to_array()));
            }
            for &i in &mesh.indices {
                mix(i);
            }
        }
    }
    h
}

impl Shell {
    fn create(&mut self, event_loop: &ActiveEventLoop) -> Result<(), String> {
        let icon = theme::app_icon();
        let icon = Icon::from_rgba(icon.0, icon.1, icon.2).ok();
        let geometry = settings::Settings::load().window;
        let (width, height) = geometry.map_or((420.0, 720.0), |g| (g.width.max(360.0), g.height.max(480.0)));
        let mut attrs = Window::default_attributes()
            .with_title("RR Player")
            .with_inner_size(LogicalSize::new(width, height))
            .with_min_inner_size(LogicalSize::new(360.0, 480.0))
            .with_theme(Some(Theme::Dark))
            .with_window_icon(icon.clone())
            .with_visible(false);
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs = attrs.with_taskbar_icon(icon);
        }
        // Wayland ignores window icons: the desktop finds the icon through the app id,
        // which must match the name of rr-player.desktop in ~/.local/share/applications.
        #[cfg(all(unix, not(target_vendor = "apple")))]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            attrs = attrs.with_name("rr-player", "rr-player");
        }
        // Restore the last position, but only if its title bar is on a connected monitor.
        if let Some(g) = geometry {
            let on_screen = event_loop.available_monitors().any(|m| {
                let (p, s) = (m.position(), m.size());
                let (x, y) = (g.x + 60, g.y + 10);
                x >= p.x && y >= p.y && x < p.x + s.width as i32 && y < p.y + s.height as i32
            });
            if on_screen {
                attrs = attrs.with_position(PhysicalPosition::new(g.x, g.y));
            }
        }
        let window = Rc::new(event_loop.create_window(attrs).map_err(|e| e.to_string())?);
        let context = softbuffer::Context::new(Rc::clone(&window)).map_err(|e| e.to_string())?;
        let surface = softbuffer::Surface::new(&context, Rc::clone(&window)).map_err(|e| e.to_string())?;

        let state = egui_winit::State::new(
            self.ctx.clone(),
            ViewportId::ROOT,
            &*window,
            Some(window.scale_factor() as f32),
            Some(Theme::Dark),
            Some(MAX_TEXTURE_SIDE),
        );
        let mut info = ViewportInfo::default();
        egui_winit::update_viewport_info(&mut info, &self.ctx, &window, true);

        let app = app::App::new(&self.ctx);
        self.gui = Some(Gui {
            window,
            surface,
            state,
            info,
            app,
            shown: false,
            pending_input: None,
            geometry: None,
            focused: false,
            blurred_at: None,
        });
        Ok(())
    }

    fn sync_tray(&self) {
        if let (Some(tray), Some(gui)) = (&self.tray, &self.gui) {
            tray.update(gui.app.is_playing(), gui.app.title());
        }
    }

    fn on_tray(&mut self, event_loop: &ActiveEventLoop, event: tray::TrayEvent) {
        let Some(gui) = self.gui.as_mut() else { return };
        match event {
            // Minimizing hides the window (see `window_event`).
            tray::TrayEvent::Toggle if gui.in_front() => gui.window.set_minimized(true),
            tray::TrayEvent::Toggle | tray::TrayEvent::Show => gui.show(),
            tray::TrayEvent::PlayStop => {
                gui.app.toggle_playback();
                self.sync_tray();
                self.schedule(Duration::ZERO);
            }
            tray::TrayEvent::Quit => self.quit(event_loop),
        }
    }

    fn quit(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(gui) = self.gui.as_mut() {
            gui.remember_geometry();
            if let Some(geometry) = gui.geometry {
                gui.app.set_window_geometry(geometry);
            }
            gui.app.on_exit();
            gui.window.set_visible(false);
        }
        self.tray = None; // removes the icon right away
        event_loop.exit();
    }

    fn schedule(&mut self, delay: Duration) {
        if delay > Duration::from_secs(3600) {
            return;
        }
        let mut when = Instant::now() + delay;
        // While minimized no ui pass runs, so egui animations never finish and
        // keep asking for repaints. Throttle to avoid a busy loop.
        if self.gui.as_ref().is_some_and(|g| is_hidden(&g.window)) {
            when = when.max(Instant::now() + HIDDEN_TICK);
        }
        self.next_repaint = Some(self.next_repaint.map_or(when, |t| t.min(when)));
    }

    /// Runs one egui pass; paints only if the window is visible.
    fn frame(&mut self) {
        let Some(gui) = self.gui.as_mut() else { return };
        let window = Rc::clone(&gui.window);
        let size = window.inner_size();
        let visible = !is_hidden(&window);

        egui_winit::update_viewport_info(&mut gui.info, &self.ctx, &window, false);
        let mut raw = gui.state.take_egui_input(&window);
        raw.viewports = std::iter::once((ViewportId::ROOT, gui.info.clone())).collect();
        if let Some(mut pending) = gui.pending_input.take() {
            pending.append(raw);
            raw = pending;
        }

        if !visible {
            self.last_hash = None; // repaint fully once visible again
            // Hidden: tick logic only (title updates, polling) – nothing to paint.
            let app = &mut gui.app;
            let out = self.ctx.run_logic(&raw, |ctx| app.logic(ctx));
            gui.pending_input = Some(raw); // not consumed – keep for the next ui pass
            gui.state.handle_platform_output(&window, out.platform_output);
            for (id, commands) in out.viewport_commands {
                if id == ViewportId::ROOT {
                    let mut actions = Vec::new();
                    egui_winit::process_viewport_commands(&self.ctx, &mut gui.info, commands, &window, &mut actions);
                }
            }
            self.sync_tray();
            return;
        }

        self.last_frame = Instant::now();
        let app = &mut gui.app;
        let output = self.ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx());
            app.ui(ui);
        });
        gui.state.handle_platform_output(&window, output.platform_output);

        let mut delay = Duration::MAX;
        for (id, vp) in output.viewport_output {
            if id == ViewportId::ROOT {
                let mut actions = Vec::new();
                egui_winit::process_viewport_commands(&self.ctx, &mut gui.info, vp.commands, &window, &mut actions);
                delay = vp.repaint_delay;
            }
        }

        let mut textures = output.textures_delta;
        let textures_changed = !textures.is_empty();
        self.renderer.set_textures(&mut textures);
        let primitives = self.ctx.tessellate(output.shapes, output.pixels_per_point);

        // Most input (e.g. moving the mouse within a row) changes nothing visible:
        // then the window already shows this exact frame.
        let hash = frame_hash(&primitives, size.width, size.height);
        let unchanged = !textures_changed && self.last_hash == Some(hash);
        if !unchanged
            && let (Some(w), Some(h)) = (NonZeroU32::new(size.width), NonZeroU32::new(size.height))
            && gui.surface.resize(w, h).is_ok()
            && let Ok(mut buffer) = gui.surface.buffer_mut()
        {
            self.renderer.render(
                &mut buffer,
                size.width as usize,
                size.height as usize,
                output.pixels_per_point,
                &primitives,
                theme::BG,
            );
            self.last_hash = buffer.present().is_ok().then_some(hash);
        }
        self.renderer.free_textures(&mut textures);
        drop(primitives);

        if !gui.shown {
            gui.shown = true;
            window.set_visible(true);
        }
        self.sync_tray();
        self.schedule(delay);
    }
}

impl ApplicationHandler<UserEvent> for Shell {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gui.is_none() {
            if let Err(e) = self.create(event_loop) {
                eprintln!("window: {e}");
                event_loop.exit();
                return;
            }
            let proxy = self.proxy.clone();
            self.ctx.set_request_repaint_callback(move |info| {
                let _ = proxy.send_event(UserEvent::Repaint(info.delay));
            });
            let proxy = self.proxy.clone();
            self.tray = tray::Tray::new(move |event| {
                let _ = proxy.send_event(UserEvent::Tray(event));
            });
            self.frame();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                self.quit(event_loop);
                return;
            }
            WindowEvent::RedrawRequested => {
                self.frame();
                return;
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::Occluded(_) => {
                self.last_hash = None;
            }
            _ => {}
        }
        let has_tray = self.tray.is_some();
        if let Some(gui) = self.gui.as_mut() {
            match &event {
                WindowEvent::Moved(_) => gui.remember_geometry(),
                WindowEvent::Resized(_) => {
                    gui.remember_geometry();
                    // With a tray icon, minimizing also removes the taskbar button.
                    if has_tray && gui.window.is_minimized() == Some(true) && gui.window.is_visible() == Some(true) {
                        gui.window.set_visible(false);
                    }
                }
                &WindowEvent::Focused(focused) => {
                    gui.focused = focused;
                    if !focused {
                        gui.blurred_at = Some(Instant::now());
                    }
                }
                _ => {}
            }
            let response = gui.state.on_window_event(&gui.window, &event);
            if response.repaint {
                // Paced in `about_to_wait`: fast mice would otherwise trigger
                // hundreds of frames per second (there is no vsync without a GPU).
                self.schedule(Duration::ZERO);
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Repaint(delay) => self.schedule(delay),
            UserEvent::Tray(event) => self.on_tray(event_loop, event),
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Everything tied to the window must go while the display connection is
        // still open: `run_app` closes it on return, and on Wayland the clipboard
        // thread (smithay-clipboard inside egui-winit) and the softbuffer surface
        // would otherwise destroy their objects on a dead connection (SIGSEGV).
        self.tray = None;
        self.gui = None;
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if let Some(when) = self.next_repaint {
            let when = when.max(self.last_frame + FRAME_INTERVAL);
            self.next_repaint = Some(when);
            if Instant::now() >= when {
                self.next_repaint = None;
                if let Some(gui) = self.gui.as_ref() {
                    if is_hidden(&gui.window) {
                        self.frame();
                    } else {
                        gui.window.request_redraw();
                    }
                }
            }
        }
        match self.next_repaint {
            Some(when) => event_loop.set_control_flow(ControlFlow::WaitUntil(when)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }
}

fn main() {
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(el) => el,
        Err(e) => {
            eprintln!("event loop: {e}");
            return;
        }
    };
    let mut shell = Shell {
        ctx: egui::Context::default(),
        proxy: event_loop.create_proxy(),
        renderer: render::Renderer::default(),
        gui: None,
        next_repaint: None,
        last_frame: Instant::now(),
        last_hash: None,
        tray: None,
    };
    if let Err(e) = event_loop.run_app(&mut shell) {
        eprintln!("{e}");
    }
}
