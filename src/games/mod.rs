pub mod helper;
pub mod install;
pub mod list;
mod panel;
mod ping;

use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, RegisterWaitForSingleObject, UnregisterWait, WT_EXECUTEONLYONCE,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND,
    FindWindowW, GetCursorPos, GetForegroundWindow, GetWindowRect, HWND_TOPMOST, IDC_ARROW,
    IDC_SIZEALL, LoadCursorW, MA_NOACTIVATE, OBJID_WINDOW, PostMessageW, SW_HIDE, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetCursor, SetWindowPos, ShowWindow,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_CAPTURECHANGED, WM_COPYDATA, WM_HOTKEY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN,
    WM_SETCURSOR,
};

use windows::core::{PCWSTR, w};

use crate::config::GamesConfig;
use crate::foreign;
use crate::lang::tr;
use list::Place;
use panel::{Kind, Look};

const WM_GAME_EXIT: u32 = WM_APP + 10;

const HOTKEY_PANEL: i32 = 1;
const HOTKEY_MOVE: i32 = 2;

const GAP: f32 = 16.0;

struct Session {
    pid: u32,
    exe: String,
    hwnd: HWND,
    started: Instant,
    title: String,
    process: HANDLE,
    wait: HANDLE,
}

impl Drop for Session {
    fn drop(&mut self) {
        unsafe {
            if !self.wait.is_invalid() {
                let _ = UnregisterWait(self.wait);
            }
            let _ = CloseHandle(self.process);
        }
    }
}

struct Games {
    config: GamesConfig,
    own_pid: u32,
    panel: HWND,
    hint: HWND,
    dim: HWND,
    foreground_hook: HWINEVENTHOOK,
    watch: Option<(HWND, HWINEVENTHOOK)>,
    windows_list: Vec<String>,
    places: Vec<(String, Place)>,
    session: Option<Session>,
    front: bool,
    hidden_by_user: bool,
    hotkeys: bool,
    moving: bool,
    move_bounds: RECT,
    drag: Option<(i32, i32)>,
    move_scale: u32,
    fps: Option<u32>,
    ping: Option<(u32, bool)>,
    loss: Option<u32>,
    report: Option<helper::Report>,
    pinger: Option<ping::Pinger>,
    outdated: bool,
}

thread_local! {
    static GAMES: RefCell<Option<Games>> = const { RefCell::new(None) };
}

pub const WM_GAMES: u32 = WM_APP + 13;
pub const HELPER_OUTDATED: usize = 1;
static SUMMARY: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn take_summary() -> Option<String> {
    SUMMARY.lock().ok()?.take()
}

fn game_title(hwnd: HWND, exe: &str) -> String {
    short_title(&foreign::title_of(hwnd), exe)
}

fn short_title(title: &str, exe: &str) -> String {
    let head = title
        .split([':', '|'])
        .next()
        .unwrap_or("")
        .split(" - ")
        .next()
        .unwrap_or("")
        .split(" — ")
        .next()
        .unwrap_or("")
        .split(" – ")
        .next()
        .unwrap_or("");
    let mut words: Vec<&str> = head.split_whitespace().collect();
    while words.len() > 1
        && words.last().is_some_and(|w| {
            let w = w.trim_start_matches(['v', 'V']);
            w.starts_with(|c: char| c.is_ascii_digit()) && w.contains('.')
        })
    {
        words.pop();
    }
    let mut name = words.join(" ");
    if name.is_empty() {
        let file = exe.trim_end_matches(".exe");
        let mut chars = file.chars();
        name = chars
            .next()
            .map(|c| c.to_uppercase().collect::<String>() + chars.as_str())
            .unwrap_or_default();
    }
    if name.chars().count() > 16 {
        let cut: String = name.chars().take(15).collect();
        name = format!("{}…", cut.trim_end());
    }
    name
}

fn summary_text(title: &str, minutes: u64, average_x10: u32, low_x10: u32) -> String {
    let time = if minutes < 60 {
        format!("{minutes} {}", tr("мин", "min"))
    } else {
        format!(
            "{} {} {:02} {}",
            minutes / 60,
            tr("ч", "h"),
            minutes % 60,
            tr("мин", "min")
        )
    };
    format!(
        "{title} · {} FPS · 1% low {} · {time}",
        (average_x10 + 5) / 10,
        (low_x10 + 5) / 10
    )
}

static PANEL: AtomicIsize = AtomicIsize::new(0);

fn with<R>(f: impl FnOnce(&mut Games) -> R) -> Option<R> {
    GAMES.with(|cell| {
        let mut slot = cell.try_borrow_mut().ok()?;
        slot.as_mut().map(f)
    })
}

pub fn start(config: &GamesConfig) {
    if with(|g| g.set_config(config.clone())).is_some() {
        return;
    }
    panel::register(Some(window_proc));
    let (Some(panel_hwnd), Some(hint), Some(dim)) = (
        panel::create(Kind::Panel),
        panel::create(Kind::Hint),
        panel::create(Kind::Dim),
    ) else {
        return;
    };
    PANEL.store(panel_hwnd.0 as isize, Ordering::Relaxed);
    let foreground_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(on_event),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    GAMES.with(|cell| {
        *cell.borrow_mut() = Some(Games {
            config: config.clone(),
            own_pid: unsafe { GetCurrentProcessId() },
            panel: panel_hwnd,
            hint,
            dim,
            foreground_hook,
            watch: None,
            windows_list: list::windows_games(),
            places: list::load_places(),
            session: None,
            front: false,
            hidden_by_user: false,
            hotkeys: false,
            moving: false,
            move_bounds: RECT::default(),
            drag: None,
            move_scale: 100,
            fps: None,
            ping: None,
            loss: None,
            report: None,
            outdated: false,
            pinger: None,
        })
    });
    let foreground = unsafe { GetForegroundWindow() };
    with(|g| g.check(foreground));
}

pub fn stop() {
    let taken = GAMES.with(|cell| cell.try_borrow_mut().ok().and_then(|mut s| s.take()));
    drop(taken);
    PANEL.store(0, Ordering::Relaxed);
}

impl Drop for Games {
    fn drop(&mut self) {
        self.set_hotkeys(false);
        self.unwatch();
        unsafe {
            let _ = UnhookWinEvent(self.foreground_hook);
            for hwnd in [self.panel, self.hint, self.dim] {
                panel::forget(hwnd);
                let _ = DestroyWindow(hwnd);
            }
            panel::release();
        }
    }
}

unsafe extern "system" fn on_event(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    if event == EVENT_SYSTEM_FOREGROUND {
        with(|g| g.check(hwnd));
    } else if event == EVENT_OBJECT_LOCATIONCHANGE && object == OBJID_WINDOW.0 {
        with(|g| g.location_changed(hwnd));
    }
}

unsafe extern "system" fn on_exit(context: *mut core::ffi::c_void, _timeout: bool) {
    let panel = PANEL.load(Ordering::Relaxed);
    if panel != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(panel as *mut _)),
                WM_GAME_EXIT,
                WPARAM(context as usize),
                LPARAM(0),
            );
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT => {
            panel::paint_dim(hwnd);
            return LRESULT(0);
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            let grab = with(|g| g.moving && hwnd == g.panel).unwrap_or(false);
            unsafe {
                if let Ok(cursor) = LoadCursorW(None, if grab { IDC_SIZEALL } else { IDC_ARROW }) {
                    SetCursor(Some(cursor));
                }
            }
            return LRESULT(1);
        }
        helper::WM_GAME_PID => {
            return LRESULT(
                with(|g| g.session.as_ref().map_or(0, |s| s.pid)).unwrap_or(0) as isize,
            );
        }
        WM_COPYDATA => {
            let data = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if data.dwData == helper::REPORT_TAG
                && data.cbData as usize == size_of::<helper::Report>()
                && !data.lpData.is_null()
            {
                let report = unsafe { *(data.lpData as *const helper::Report) };
                with(|g| g.helper_report(report));
            }
            return LRESULT(1);
        }
        _ => {}
    }
    let handled = with(|g| g.handle(hwnd, msg, wparam, lparam));
    match handled {
        Some(Some(result)) => result,
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn clamp_rect(rect: &mut RECT, bounds: &RECT) {
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    let x = rect
        .left
        .clamp(bounds.left, (bounds.right - w).max(bounds.left));
    let y = rect
        .top
        .clamp(bounds.top, (bounds.bottom - h).max(bounds.top));
    *rect = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
}

fn monitor_of(hwnd: HWND) -> Option<(RECT, u32)> {
    unsafe {
        let monitor: HMONITOR = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let (mut dpi_x, mut dpi_y) = (96, 96);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        Some((info.rcMonitor, dpi_x))
    }
}

fn covers_monitor(hwnd: HWND) -> bool {
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    let Some((m, _)) = monitor_of(hwnd) else {
        return false;
    };
    rect.left <= m.left && rect.top <= m.top && rect.right >= m.right && rect.bottom >= m.bottom
}

enum Verdict {
    Game(String),
    Candidate,
    No,
}

impl Games {
    fn set_config(&mut self, config: GamesConfig) {
        let keys_changed =
            config.panel_key != self.config.panel_key || config.move_key != self.config.move_key;
        let ping_changed = config.ping != self.config.ping || config.server != self.config.server;
        self.config = config;
        if ping_changed && self.session.is_some() {
            self.start_pinger();
        }
        if keys_changed && self.hotkeys {
            self.set_hotkeys(false);
            self.set_hotkeys(true);
        }
        self.refresh_panel();
        let foreground = unsafe { GetForegroundWindow() };
        self.check(foreground);
    }

    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
        let _ = lparam;
        match msg {
            WM_HOTKEY => {
                match wparam.0 as i32 {
                    HOTKEY_PANEL => {
                        self.hidden_by_user = !self.hidden_by_user;
                        self.refresh_panel();
                    }
                    HOTKEY_MOVE => {
                        if self.moving {
                            self.end_move();
                        } else {
                            self.begin_move();
                        }
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            ping::WM_GAME_PING => {
                let (ping, loss) = self
                    .pinger
                    .as_ref()
                    .map_or((None, None), ping::Pinger::result);
                self.ping = ping;
                self.loss = loss;
                if self.front {
                    self.refresh_panel();
                }
                Some(LRESULT(0))
            }
            WM_GAME_EXIT => {
                if self.session.as_ref().map(|s| s.pid) == Some(wparam.0 as u32) {
                    self.publish_summary();
                    self.end_session();
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN if hwnd == self.panel && self.moving => {
                let mut cursor = POINT::default();
                let mut rect = RECT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cursor);
                    let _ = GetWindowRect(self.panel, &mut rect);
                    SetCapture(self.panel);
                }
                self.drag = Some((cursor.x - rect.left, cursor.y - rect.top));
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE if hwnd == self.panel => {
                if let Some((dx, dy)) = self.drag {
                    self.drag_to(dx, dy);
                }
                Some(LRESULT(0))
            }
            WM_LBUTTONUP if hwnd == self.panel && self.drag.is_some() => {
                self.drag = None;
                unsafe {
                    let _ = ReleaseCapture();
                }
                self.end_move();
                Some(LRESULT(0))
            }
            WM_CAPTURECHANGED if hwnd == self.panel => {
                self.drag = None;
                None
            }
            WM_MOUSEWHEEL if self.moving => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as u16 as i16;
                let scale = if delta > 0 {
                    self.move_scale * 110 / 100
                } else {
                    self.move_scale * 100 / 110
                };
                self.move_scale = scale.clamp(list::MIN_SCALE, list::MAX_SCALE);
                self.refresh_panel();
                Some(LRESULT(0))
            }
            WM_LBUTTONDOWN | WM_RBUTTONDOWN if hwnd == self.dim => {
                self.end_move();
                Some(LRESULT(0))
            }
            _ => None,
        }
    }

    fn classify(&mut self, hwnd: HWND, pid: u32) -> Verdict {
        let Some(path) = foreign::exe_path(pid) else {
            return Verdict::No;
        };
        let path = path.to_lowercase();
        let exe = foreign::file_name(&path);
        let own = self.config.apps.iter().any(|app| {
            let app = app.to_lowercase();
            app == path || app == exe
        });
        if own {
            return Verdict::Game(exe);
        }
        let full = covers_monitor(hwnd);
        if full && !self.windows_list.contains(&path) {
            self.windows_list = list::windows_games();
        }
        if !self.windows_list.contains(&path) {
            return Verdict::No;
        }
        if full {
            Verdict::Game(exe)
        } else {
            Verdict::Candidate
        }
    }

    fn check(&mut self, hwnd: HWND) {
        if self.moving || hwnd.is_invalid() {
            return;
        }
        let pid = foreign::pid_of(hwnd);
        if pid == 0 || pid == self.own_pid {
            return;
        }
        if let Some(session) = &mut self.session
            && session.pid == pid
        {
            session.hwnd = hwnd;
            self.unwatch();
            self.set_front(true);
            return;
        }
        self.unwatch();
        match self.classify(hwnd, pid) {
            Verdict::Game(exe) => self.begin_session(hwnd, pid, exe),
            Verdict::Candidate => {
                self.set_front(false);
                self.watch(hwnd, pid);
            }
            Verdict::No => self.set_front(false),
        }
    }

    fn location_changed(&mut self, hwnd: HWND) {
        if self.watch.map(|(w, _)| w) == Some(hwnd) && covers_monitor(hwnd) {
            self.check(hwnd);
        }
    }

    fn watch(&mut self, hwnd: HWND, pid: u32) {
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_LOCATIONCHANGE,
                EVENT_OBJECT_LOCATIONCHANGE,
                None,
                Some(on_event),
                pid,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        self.watch = Some((hwnd, hook));
    }

    fn unwatch(&mut self) {
        if let Some((_, hook)) = self.watch.take() {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
    }

    fn begin_session(&mut self, hwnd: HWND, pid: u32, exe: String) {
        self.end_session();
        let Ok(process) = (unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            )
        }) else {
            return;
        };
        let mut wait = HANDLE::default();
        unsafe {
            let _ = RegisterWaitForSingleObject(
                &mut wait,
                process,
                Some(on_exit),
                Some(pid as usize as *const core::ffi::c_void),
                INFINITE,
                WT_EXECUTEONLYONCE,
            );
        }
        let title = game_title(hwnd, &exe);
        self.session = Some(Session {
            pid,
            exe,
            hwnd,
            started: Instant::now(),
            title,
            process,
            wait,
        });
        self.fps = None;
        self.ping = None;
        self.report = None;
        self.start_pinger();
        self.outdated = false;
        if self.config.fps && install::installed() {
            install::start_helper();
        }
        self.set_front(true);
    }

    fn helper_report(&mut self, report: helper::Report) {
        if report.protocol != helper::PROTOCOL {
            self.outdated = true;
            return;
        }
        if self.session.as_ref().map(|s| s.pid) != Some(report.pid) {
            return;
        }
        self.fps = (report.fps != helper::NO_FRAMES).then_some(report.fps);
        if let Some(pinger) = &self.pinger
            && report.server_v6 == 0
        {
            let found = report.server_port != 0;
            pinger.set_target(found.then(|| {
                [
                    report.server[0],
                    report.server[1],
                    report.server[2],
                    report.server[3],
                ]
            }));
        }
        self.report = Some(report);
        if self.front {
            self.refresh_panel();
        }
    }

    fn publish_summary(&self) {
        let (Some(session), Some(report)) = (&self.session, &self.report) else {
            return;
        };
        let minutes = session.started.elapsed().as_secs() / 60;
        if minutes < 1 || report.average_x10 == 0 {
            return;
        }
        let text = summary_text(&session.title, minutes, report.average_x10, report.low_x10);
        if let Ok(mut slot) = SUMMARY.lock() {
            *slot = Some(text);
        }
        unsafe {
            if let Ok(host) = FindWindowW(w!("MoonletHost"), PCWSTR::null()) {
                let _ = PostMessageW(Some(host), WM_GAMES, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn end_session(&mut self) {
        if self.outdated && self.session.is_some() {
            unsafe {
                if let Ok(host) = FindWindowW(w!("MoonletHost"), PCWSTR::null()) {
                    let _ = PostMessageW(Some(host), WM_GAMES, WPARAM(HELPER_OUTDATED), LPARAM(0));
                }
            }
        }
        if self.moving {
            self.end_move();
        }
        self.set_front(false);
        self.session = None;
        self.pinger = None;
    }

    fn start_pinger(&mut self) {
        self.pinger = None;
        self.ping = None;
        self.loss = None;
        if self.config.ping {
            let fixed = ping::parse_ipv4(&self.config.server);
            self.pinger = Some(ping::Pinger::start(self.panel, fixed));
        }
    }

    fn set_front(&mut self, front: bool) {
        self.front = front && self.session.is_some();
        self.set_hotkeys(self.front);
        self.refresh_panel();
    }

    fn set_hotkeys(&mut self, on: bool) {
        if on == self.hotkeys {
            return;
        }
        unsafe {
            if on {
                for (id, key) in [
                    (HOTKEY_PANEL, self.config.panel_key),
                    (HOTKEY_MOVE, self.config.move_key),
                ] {
                    let modifiers = HOT_KEY_MODIFIERS(key.modifiers) | MOD_NOREPEAT;
                    let _ = RegisterHotKey(Some(self.panel), id, modifiers, key.key);
                }
            } else {
                let _ = UnregisterHotKey(Some(self.panel), HOTKEY_PANEL);
                let _ = UnregisterHotKey(Some(self.panel), HOTKEY_MOVE);
            }
        }
        self.hotkeys = on;
    }

    fn look(&self) -> Look {
        Look::Panel {
            style: self.config.style,
            fps: self.config.fps.then_some(self.fps),
            ping: self.config.ping.then_some(self.ping),
            loss: if self.config.ping { self.loss } else { None },
        }
    }

    fn refresh_panel(&mut self) {
        let look = self.look();
        let visible = self.front && !self.hidden_by_user && !look.is_empty();
        let Some(session) = self.session.as_ref().filter(|_| visible) else {
            unsafe {
                let _ = ShowWindow(self.panel, SW_HIDE);
            }
            return;
        };
        let Some((m, dpi)) = monitor_of(session.hwnd) else {
            return;
        };
        let place = list::place_of(&self.places, &session.exe);
        let scale = if self.moving {
            self.move_scale
        } else {
            place.scale
        };
        let (w, h) = panel::draw(self.panel, &look, dpi * scale / 100);
        if self.moving {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(self.panel, &mut rect) }.is_ok() {
                rect.right = rect.left + w;
                rect.bottom = rect.top + h;
                clamp_rect(&mut rect, &self.move_bounds);
                unsafe {
                    let _ = SetWindowPos(
                        self.panel,
                        None,
                        rect.left,
                        rect.top,
                        0,
                        0,
                        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            return;
        }
        let (x, y) = place_to_point(place, &m, w, h, panel::px(GAP, dpi));
        panel::show_at(self.panel, x, y);
    }

    fn begin_move(&mut self) {
        if !self.front || self.moving {
            return;
        }
        if self.hidden_by_user {
            self.hidden_by_user = false;
            self.refresh_panel();
        }
        let Some(session) = &self.session else {
            return;
        };
        let Some((m, dpi)) = monitor_of(session.hwnd) else {
            return;
        };
        self.moving = true;
        self.move_bounds = m;
        self.move_scale = list::place_of(&self.places, &session.exe).scale;
        unsafe {
            let _ = SetWindowPos(
                self.dim,
                Some(HWND_TOPMOST),
                m.left,
                m.top,
                m.right - m.left,
                m.bottom - m.top,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            );
        }
        let hint = Look::Hint(
            tr("Перетащите панель мышью", "Drag the panel").to_string(),
            tr(
                "   ·   колёсико — размер   ·   мышь у игры? Откройте её меню (Esc)",
                "   ·   wheel to resize   ·   mouse held by the game? Open its menu (Esc)",
            )
            .to_string(),
        );
        let (w, _) = panel::draw(self.hint, &hint, dpi);
        let x = m.left + (m.right - m.left - w) / 2;
        panel::show_at(self.hint, x, m.top + panel::px(48.0, dpi));
        panel::set_click_through(self.panel, false);
        panel::raise(self.panel);
    }

    fn drag_to(&mut self, dx: i32, dy: i32) {
        let mut cursor = POINT::default();
        let mut rect = RECT::default();
        unsafe {
            if GetCursorPos(&mut cursor).is_err() || GetWindowRect(self.panel, &mut rect).is_err() {
                return;
            }
        }
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        let mut to = RECT {
            left: cursor.x - dx,
            top: cursor.y - dy,
            right: cursor.x - dx + w,
            bottom: cursor.y - dy + h,
        };
        clamp_rect(&mut to, &self.move_bounds);
        unsafe {
            let _ = SetWindowPos(
                self.panel,
                None,
                to.left,
                to.top,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    fn end_move(&mut self) {
        if !self.moving {
            return;
        }
        self.moving = false;
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
        panel::set_click_through(self.panel, true);
        unsafe {
            let _ = ShowWindow(self.hint, SW_HIDE);
            let _ = ShowWindow(self.dim, SW_HIDE);
        }
        if let Some(session) = &self.session
            && let Some((m, dpi)) = monitor_of(session.hwnd)
        {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(self.panel, &mut rect) }.is_ok() {
                let mut place = point_to_place(&rect, &m, panel::px(GAP, dpi));
                place.scale = self.move_scale;
                let exe = session.exe.clone();
                self.places.retain(|(e, _)| *e != exe);
                self.places.push((exe.clone(), place));
                list::save_place(&exe, place);
            }
        }
        self.refresh_panel();
    }
}

fn place_to_point(place: Place, m: &RECT, w: i32, h: i32, gap: i32) -> (i32, i32) {
    let free_x = (m.right - m.left - 2 * gap - w).max(0) as f32;
    let free_y = (m.bottom - m.top - 2 * gap - h).max(0) as f32;
    (
        m.left + gap + (place.x * free_x).round() as i32,
        m.top + gap + (place.y * free_y).round() as i32,
    )
}

fn point_to_place(rect: &RECT, m: &RECT, gap: i32) -> Place {
    let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
    let free_x = (m.right - m.left - 2 * gap - w).max(1) as f32;
    let free_y = (m.bottom - m.top - 2 * gap - h).max(1) as f32;
    Place {
        x: ((rect.left - m.left - gap) as f32 / free_x).clamp(0.0, 1.0),
        y: ((rect.top - m.top - gap) as f32 / free_y).clamp(0.0, 1.0),
        scale: 100,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_and_point_round_trip() {
        let m = RECT {
            left: 1920,
            top: 0,
            right: 3840,
            bottom: 1080,
        };
        for place in [
            Place {
                x: 0.0,
                y: 0.0,
                scale: 100,
            },
            Place {
                x: 1.0,
                y: 1.0,
                scale: 100,
            },
            Place {
                x: 0.5,
                y: 0.25,
                scale: 100,
            },
        ] {
            let (x, y) = place_to_point(place, &m, 120, 28, 16);
            let rect = RECT {
                left: x,
                top: y,
                right: x + 120,
                bottom: y + 28,
            };
            let back = point_to_place(&rect, &m, 16);
            assert!((back.x - place.x).abs() < 0.01 && (back.y - place.y).abs() < 0.01);
        }
        assert_eq!(
            place_to_point(list::DEFAULT_PLACE, &m, 120, 28, 16),
            (1936, 16)
        );
    }

    #[test]
    fn summary_reads_well() {
        crate::lang::set(crate::lang::Language::Russian);
        assert_eq!(
            summary_text("Roblox", 34, 584, 312),
            "Roblox · 58 FPS · 1% low 31 · 34 мин"
        );
        assert_eq!(
            summary_text("Dota 2", 125, 600, 400),
            "Dota 2 · 60 FPS · 1% low 40 · 2 ч 05 мин"
        );
        assert_eq!(
            short_title(
                "Minecraft 1.21.11 - Сетевая игра (сторонний сервер)",
                "javaw.exe"
            ),
            "Minecraft"
        );
        assert_eq!(short_title("Dota 2", "dota2.exe"), "Dota 2");
        assert_eq!(short_title("", "robloxplayerbeta.exe"), "Robloxplayerbeta");
        assert_eq!(
            short_title("Counter-Strike 2", "cs2.exe"),
            "Counter-Strike 2"
        );
    }

    #[test]
    fn panel_stays_on_screen_while_dragged() {
        let bounds = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let mut rect = RECT {
            left: 1900,
            top: -30,
            right: 2020,
            bottom: -2,
        };
        clamp_rect(&mut rect, &bounds);
        assert_eq!(
            (rect.left, rect.top, rect.right, rect.bottom),
            (1800, 0, 1920, 28)
        );
    }
}
