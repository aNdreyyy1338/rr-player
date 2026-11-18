//! Notification-area (tray) icon, written against plain Win32 so it needs no
//! extra crates: left click shows/hides the window, middle click starts or
//! stops playback, right click opens a small menu. The icon is orange while
//! playing and grey while stopped; its tooltip shows the current track.

#[derive(Debug, Clone, Copy)]
pub enum TrayEvent {
    /// Left click: hide the window if it is in front, otherwise bring it up.
    Toggle,
    Show,
    PlayStop,
    Quit,
}

#[cfg(windows)]
pub use imp::Tray;

#[cfg(not(windows))]
pub struct Tray;

#[cfg(not(windows))]
impl Tray {
    pub fn new(_on_event: impl Fn(TrayEvent) + 'static) -> Option<Self> {
        None
    }

    pub fn update(&self, _playing: bool, _tip: &str) {}
}

#[cfg(windows)]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ptr::{null, null_mut};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION,
        NIN_SELECT, NINF_KEY, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, ChangeWindowMessageFilterEx, CreateIcon, CreatePopupMenu, CreateWindowExW,
        DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, GWLP_USERDATA, GetSystemMetrics,
        GetWindowLongPtrW, HICON, MF_SEPARATOR, MF_STRING, MSGFLT_ALLOW, PostMessageW, RegisterClassW,
        RegisterWindowMessageW, SM_CXSMICON, SM_MENUDROPALIGNMENT, SetForegroundWindow,
        SetMenuDefaultItem, SetWindowLongPtrW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_NONOTIFY,
        TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, TrackPopupMenuEx, WM_APP, WM_CONTEXTMENU,
        WM_MBUTTONUP, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
    };

    use super::TrayEvent;
    use crate::theme;

    const WM_TRAY: u32 = WM_APP + 1;
    const ICON_ID: u32 = 1;
    const CMD_SHOW: usize = 1;
    const CMD_PLAY: usize = 2;
    const CMD_QUIT: usize = 3;

    /// State the window procedure needs; lives in a `Box` whose address is
    /// stored in the hidden window's user data.
    struct Inner {
        hwnd: HWND,
        on_event: Box<dyn Fn(TrayEvent)>,
        /// Icons for stopped and playing.
        icons: [HICON; 2],
        playing: Cell<bool>,
        tip: RefCell<String>,
        /// Broadcast when Explorer (re)starts – the icon must be added again.
        taskbar_created: u32,
        last_select: Cell<Option<Instant>>,
    }

    pub struct Tray {
        inner: Box<Inner>,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    impl Tray {
        pub fn new(on_event: impl Fn(TrayEvent) + 'static) -> Option<Self> {
            unsafe {
                let hinstance = GetModuleHandleW(null());
                let class = wide("rr-player-tray");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: hinstance,
                    lpszClassName: class.as_ptr(),
                    ..Default::default()
                };
                RegisterClassW(&wc);
                // A hidden top-level window (message-only windows miss the
                // TaskbarCreated broadcast). It also owns the context menu.
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class.as_ptr(),
                    class.as_ptr(),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    hinstance,
                    null(),
                );
                if hwnd.is_null() {
                    return None;
                }
                let taskbar_created = RegisterWindowMessageW(wide("TaskbarCreated").as_ptr());
                // Let the (unelevated) shell reach us when running elevated.
                ChangeWindowMessageFilterEx(hwnd, taskbar_created, MSGFLT_ALLOW, null_mut());
                ChangeWindowMessageFilterEx(hwnd, WM_TRAY, MSGFLT_ALLOW, null_mut());
                dark_menus();

                let size = GetSystemMetrics(SM_CXSMICON).clamp(16, 64) as usize;
                let inner = Box::new(Inner {
                    hwnd,
                    on_event: Box::new(on_event),
                    icons: [make_icon(size, theme::MUTED), make_icon(size, theme::ACCENT)],
                    playing: Cell::new(false),
                    tip: RefCell::new("RR Player".to_owned()),
                    taskbar_created,
                    last_select: Cell::new(None),
                });
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*inner as *const Inner as isize);
                let tray = Tray { inner };
                tray.inner.add().then_some(tray)
            }
        }

        /// Updates icon and tooltip; cheap when nothing changed.
        pub fn update(&self, playing: bool, tip: &str) {
            let inner = &*self.inner;
            if inner.playing.get() == playing && *inner.tip.borrow() == tip {
                return;
            }
            inner.playing.set(playing);
            tip.clone_into(&mut inner.tip.borrow_mut());
            inner.notify(NIM_MODIFY);
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            unsafe {
                self.inner.notify(NIM_DELETE);
                SetWindowLongPtrW(self.inner.hwnd, GWLP_USERDATA, 0);
                DestroyWindow(self.inner.hwnd);
                for icon in self.inner.icons {
                    DestroyIcon(icon);
                }
            }
        }
    }

    impl Inner {
        fn notify(&self, message: u32) -> bool {
            let mut nid = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: ICON_ID,
                uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP,
                uCallbackMessage: WM_TRAY,
                hIcon: self.icons[usize::from(self.playing.get())],
                ..Default::default()
            };
            // Max. 127 UTF-16 units plus terminator; never split a character.
            let mut n = 0;
            for c in self.tip.borrow().chars() {
                let mut buf = [0u16; 2];
                let units = c.encode_utf16(&mut buf);
                if n + units.len() > nid.szTip.len() - 1 {
                    break;
                }
                nid.szTip[n..n + units.len()].copy_from_slice(units);
                n += units.len();
            }
            unsafe {
                let ok = Shell_NotifyIconW(message, &nid) != 0;
                if ok && message == NIM_ADD {
                    nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                    Shell_NotifyIconW(NIM_SETVERSION, &nid);
                }
                ok
            }
        }

        fn add(&self) -> bool {
            self.notify(NIM_ADD)
        }

        fn select(&self) {
            // A double click would otherwise show and immediately hide again.
            let now = Instant::now();
            let double = Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }));
            if self.last_select.get().is_some_and(|t| now - t < double) {
                return;
            }
            self.last_select.set(Some(now));
            (self.on_event)(TrayEvent::Toggle);
        }

        fn menu(&self, x: i32, y: i32) {
            unsafe {
                let menu = CreatePopupMenu();
                if menu.is_null() {
                    return;
                }
                let show = wide("Fenster &anzeigen");
                let play = wide(if self.playing.get() { "&Stopp" } else { "&Abspielen" });
                let quit = wide("&Beenden");
                AppendMenuW(menu, MF_STRING, CMD_SHOW, show.as_ptr());
                AppendMenuW(menu, MF_STRING, CMD_PLAY, play.as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, null());
                AppendMenuW(menu, MF_STRING, CMD_QUIT, quit.as_ptr());
                SetMenuDefaultItem(menu, CMD_SHOW as u32, 0);
                // Without this the menu would not close when clicking elsewhere.
                SetForegroundWindow(self.hwnd);
                let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 { TPM_RIGHTALIGN } else { TPM_LEFTALIGN };
                let flags = align | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY;
                let cmd = TrackPopupMenuEx(menu, flags, x, y, self.hwnd, null());
                PostMessageW(self.hwnd, WM_NULL, 0, 0);
                DestroyMenu(menu);
                let event = match cmd as usize {
                    CMD_SHOW => TrayEvent::Show,
                    CMD_PLAY => TrayEvent::PlayStop,
                    CMD_QUIT => TrayEvent::Quit,
                    _ => return,
                };
                (self.on_event)(event);
            }
        }
    }

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        unsafe {
            let inner = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Inner;
            if let Some(inner) = inner.as_ref() {
                if msg == WM_TRAY {
                    // NOTIFYICON_VERSION_4: event in LOWORD(lparam), anchor point in wparam.
                    match lparam as u32 & 0xFFFF {
                        NIN_SELECT => inner.select(),
                        e if e == NIN_SELECT | NINF_KEY => inner.select(),
                        WM_MBUTTONUP => (inner.on_event)(TrayEvent::PlayStop),
                        WM_CONTEXTMENU => {
                            let x = (wparam & 0xFFFF) as i16 as i32;
                            let y = ((wparam >> 16) & 0xFFFF) as i16 as i32;
                            inner.menu(x, y);
                        }
                        _ => {}
                    }
                    return 0;
                }
                if msg == inner.taskbar_created {
                    inner.add();
                    return 0;
                }
            }
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    /// The app icon at tray size with the given disc color.
    fn make_icon(size: usize, disc: egui::Color32) -> HICON {
        let mut bgra = theme::icon_rgba(size, disc);
        for px in bgra.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        // The alpha channel defines the shape; the AND mask stays empty.
        let mask = vec![0u8; size.div_ceil(16) * 2 * size];
        let size = size as i32;
        unsafe { CreateIcon(null_mut(), size, size, 1, 32, mask.as_ptr(), bgra.as_ptr()) }
    }

    /// Dark context menus to match the app, via uxtheme's undocumented
    /// `SetPreferredAppMode` (ordinal 135, Windows 10 1809+; there it was
    /// `AllowDarkModeForApp(BOOL)`, which accepts the same argument).
    fn dark_menus() {
        const FORCE_DARK: i32 = 2;
        unsafe {
            let uxtheme = LoadLibraryW(wide("uxtheme.dll").as_ptr());
            if uxtheme.is_null() {
                return;
            }
            if let Some(f) = GetProcAddress(uxtheme, 135usize as _) {
                let set_preferred_app_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
                set_preferred_app_mode(FORCE_DARK);
            }
            if let Some(f) = GetProcAddress(uxtheme, 136usize as _) {
                let flush_menu_themes: unsafe extern "system" fn() = std::mem::transmute(f);
                flush_menu_themes();
            }
        }
    }
}
