//! Taskbar widget: a small layered window showing the controller icon + battery, living INSIDE
//! the Windows taskbar, just left of the notification area (and left of any other third-party
//! taskbar widgets such as BatteryHub).
//!
//! The widget is a real `WS_CHILD` window of `Shell_TrayWnd` (the same technique BatteryHub and
//! TrafficMonitor use) instead of a free-floating TOPMOST popup. Because it is part of the
//! taskbar window tree, Windows itself takes care of visibility:
//! - fullscreen / borderless games cover the taskbar, so they cover the widget too;
//! - Alt-Tab, Task View, Start, auto-hide: the widget moves and hides together with the taskbar;
//! - it can never float above other applications.
//!
//! Layered child windows require the Windows 8+ `supportedOS` entry in the application manifest
//! (see `assets/XboxQuickOff.manifest`, embedded by `build.rs`). Without it `CreateWindowExW` fails.
//!
//! When Explorer restarts, the taskbar (and with it our child window) is destroyed; a hidden
//! message-only "host" window owns all state and recreates the child on the new taskbar.

use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{s, w};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HMODULE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject,
    DrawTextW, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER,
    ANTIALIASED_QUALITY, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION,
    CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DRAW_TEXT_FORMAT,
    DT_LEFT, DT_NOCLIP, DT_NOPREFIX, DT_SINGLELINE, DT_TOP, FF_SWISS, FW_BOLD, HBITMAP,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, EnumWindows,
    FindWindowExW, FindWindowW, GetParent, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowThreadProcessId, IsWindow, IsWindowVisible, KillTimer, LoadCursorW, RegisterClassW,
    SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow, UpdateLayeredWindow,
    GWLP_USERDATA, GW_HWNDPREV, HWND_MESSAGE, HWND_TOP, IDC_HAND, SWP_NOACTIVATE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SW_HIDE, ULW_ALPHA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_DESTROY,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCDESTROY, WM_RBUTTONUP, WM_SETCURSOR,
    WM_TIMER, WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
};

use crate::controller::to_wide;
use crate::icon::render_icon_bgra_sized;
use crate::ui::SharedState;

const WM_MOUSELEAVE: u32 = 0x02A3;
const MA_NOACTIVATE: isize = 3;
const TIMER_SYNC: usize = 1;
const LOGICAL_W: f32 = 38.0;
const LOGICAL_H: f32 = 38.0;
const SETTLE_DELAY_MS: u64 = 550;
const FADE_IN_DURATION_MS: f32 = 180.0;
const FADE_OUT_DURATION_MS: f32 = 300.0;
/// While fading in/out.
const TIMER_ANIM_MS: u32 = 16;
/// While shown: follow tray width changes and neighbouring widgets quickly.
const TIMER_VISIBLE_MS: u32 = 50;
/// While hidden (controller off): state changes also trigger an immediate sync from main.rs.
const TIMER_IDLE_MS: u32 = 500;
/// Minimum delay between two attempts to (re)create the child window.
const RECREATE_THROTTLE_MS: u64 = 1000;
/// A neighbouring widget that suddenly disappears keeps its spot reserved this long, so a
/// short glitch (or a neighbour re-creating its window) never makes our widget jump around.
const NEIGHBOR_HOLD_MS: u64 = 2000;

const WIDGET_CLASS: windows::core::PCWSTR = w!("XboxQuickOffTaskbarWidget");
const HOST_CLASS: windows::core::PCWSTR = w!("XboxQuickOffTaskbarWidgetHost");

/// Runs `f` with the current thread temporarily switched to `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` (-4)
/// so the layered taskbar widget is created, positioned, and rendered in true native physical pixels
/// (the same DPI mode as Explorer's taskbar, which is required for a child window of it).
unsafe fn with_per_monitor_v2_dpi<T, F: FnOnce() -> T>(f: F) -> T {
    let set_ctx: Option<unsafe extern "system" fn(isize) -> isize> = LoadLibraryW(w!("user32.dll"))
        .ok()
        .and_then(|u32_mod| GetProcAddress(u32_mod, s!("SetThreadDpiAwarenessContext")))
        .map(|p| std::mem::transmute(p));

    let prev = set_ctx.map(|func| func(-4)); // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2
    let res = f();
    if let (Some(func), Some(p)) = (set_ctx, prev) {
        if p != 0 {
            let _ = func(p);
        }
    }
    res
}

unsafe fn get_window_dpi(hwnd: HWND) -> u32 {
    let get_dpi: Option<unsafe extern "system" fn(HWND) -> u32> = LoadLibraryW(w!("user32.dll"))
        .ok()
        .and_then(|u32_mod| GetProcAddress(u32_mod, s!("GetDpiForWindow")))
        .map(|p| std::mem::transmute(p));
    get_dpi.map(|f| f(hwnd)).filter(|&d| d >= 72).unwrap_or(96)
}

fn physical_widget_size(dpi: u32) -> (i32, i32) {
    let scale = dpi as f32 / 96.0;
    (
        (LOGICAL_W * scale).round() as i32,
        (LOGICAL_H * scale).round() as i32,
    )
}

pub struct TaskbarWidgetCallbacks {
    pub on_left_click: Box<dyn Fn()>,
    pub on_right_click: Box<dyn Fn()>,
}

/// All widget state. Owned by the (never re-created) host window; the taskbar child window only
/// borrows a pointer to it, so state survives Explorer restarts.
struct Widget {
    state: Arc<Mutex<SharedState>>,
    callbacks: TaskbarWidgetCallbacks,
    hinstance: HMODULE,
    host: HWND,
    /// The `WS_CHILD` window inside `Shell_TrayWnd` (null when it does not exist).
    child: HWND,
    last_create_attempt: Option<Instant>,
    timer_ms: u32,
    hover: bool,
    tracking_mouse: bool,
    visible_now: bool,
    /// Child was visible when it got destroyed (Explorer restart): show it again without fade.
    restore_instantly: bool,
    connected_since: Option<Instant>,
    fade_in: Option<(Instant, u8)>,
    fade_out: Option<(Instant, u8)>,
    last_alpha: u8,
    last_busy: bool,
    last_battery: Option<u8>,
    last_dpi: u32,
    /// Last position, in `Shell_TrayWnd` client coordinates.
    last_pos: RECT,
    /// Other apps' taskbar widgets seen recently: (window, screen rect, last time seen).
    neighbors: Vec<(HWND, RECT, Instant)>,
}

/// Creates the widget. Returns the host window handle, which main.rs passes to
/// `sync_taskbar_widget` and destroys on exit. Never fails just because the taskbar is not
/// there yet (e.g. at logon): the child is created as soon as `Shell_TrayWnd` exists.
pub fn create_taskbar_widget(
    state: Arc<Mutex<SharedState>>,
    callbacks: TaskbarWidgetCallbacks,
) -> Option<HWND> {
    unsafe {
        let hinstance = GetModuleHandleW(None).ok()?;

        let wc_widget = WNDCLASSW {
            lpfnWndProc: Some(widget_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: WIDGET_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc_widget);
        let wc_host = WNDCLASSW {
            lpfnWndProc: Some(host_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: HOST_CLASS,
            ..Default::default()
        };
        RegisterClassW(&wc_host);

        let host = with_per_monitor_v2_dpi(|| {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                HOST_CLASS,
                w!("Xbox Quick Off Widget Host"),
                WINDOW_STYLE::default(),
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                None,
                hinstance,
                None,
            )
        })
        .ok()?;

        let widget = Box::new(Widget {
            state,
            callbacks,
            hinstance,
            host,
            child: HWND::default(),
            last_create_attempt: None,
            timer_ms: 0,
            hover: false,
            tracking_mouse: false,
            visible_now: false,
            restore_instantly: false,
            connected_since: None,
            fade_in: None,
            fade_out: None,
            last_alpha: 0,
            last_busy: false,
            last_battery: None,
            last_dpi: 96,
            last_pos: RECT::default(),
            neighbors: Vec::new(),
        });
        let ptr = Box::into_raw(widget);
        SetWindowLongPtrW(host, GWLP_USERDATA, ptr as isize);
        with_per_monitor_v2_dpi(|| sync_inner(&mut *ptr, true));
        Some(host)
    }
}

/// Re-evaluates visibility / position / content now (call after any state change).
pub fn sync_taskbar_widget(host: HWND) {
    if host.0.is_null() {
        return;
    }
    unsafe {
        let ptr = GetWindowLongPtrW(host, GWLP_USERDATA) as *mut Widget;
        if !ptr.is_null() {
            with_per_monitor_v2_dpi(|| sync_inner(&mut *ptr, true));
        }
    }
}

unsafe fn set_timer(w: &mut Widget, ms: u32) {
    if w.timer_ms != ms {
        w.timer_ms = ms;
        let _ = SetTimer(w.host, TIMER_SYNC, ms, None);
    }
}

/// Forgets the child window after it was (or is being) destroyed.
fn forget_child(w: &mut Widget) {
    w.child = HWND::default();
    w.restore_instantly = w.restore_instantly || w.visible_now;
    w.visible_now = false;
    w.hover = false;
    w.tracking_mouse = false;
    w.last_pos = RECT::default();
}

unsafe fn find_taskbar() -> Option<HWND> {
    FindWindowW(w!("Shell_TrayWnd"), None)
        .ok()
        .filter(|h| !h.0.is_null())
}

/// Makes sure our child window exists inside the CURRENT `Shell_TrayWnd`.
/// Returns the taskbar handle on success.
unsafe fn ensure_child(w: &mut Widget, dpi: u32) -> Option<HWND> {
    let taskbar = find_taskbar()?;

    if !w.child.0.is_null() {
        if IsWindow(w.child).as_bool() && GetParent(w.child).ok() == Some(taskbar) {
            return Some(taskbar);
        }
        // Explorer restarted (new taskbar) or the child died with the old one.
        let stale = w.child;
        forget_child(w);
        if IsWindow(stale).as_bool() {
            SetWindowLongPtrW(stale, GWLP_USERDATA, 0);
            let _ = DestroyWindow(stale);
        }
    }

    if let Some(t) = w.last_create_attempt {
        if t.elapsed() < Duration::from_millis(RECREATE_THROTTLE_MS) {
            return None;
        }
    }
    w.last_create_attempt = Some(Instant::now());

    let (pw, ph) = physical_widget_size(dpi);
    let child = CreateWindowExW(
        WS_EX_LAYERED | WS_EX_NOACTIVATE,
        WIDGET_CLASS,
        w!("Xbox Quick Off Widget"),
        WS_CHILD | WS_CLIPSIBLINGS,
        0,
        0,
        pw,
        ph,
        taskbar,
        None,
        w.hinstance,
        None,
    )
    .ok()
    .filter(|h| !h.0.is_null())?;

    SetWindowLongPtrW(child, GWLP_USERDATA, w as *mut Widget as isize);
    w.child = child;
    w.last_create_attempt = None;
    w.last_pos = RECT::default();
    Some(taskbar)
}

struct NeighborSearch {
    self_hwnd: HWND,
    self_pid: u32,
    explorer_pid: u32,
    taskbar_rect: RECT,
    tray_left: i32,
    dpi_scale: f32,
    found: Vec<(HWND, RECT)>,
}

/// Collects windows of OTHER applications that sit in the taskbar band left of the tray
/// (BatteryHub strips, TrafficMonitor, ...), both top-level and taskbar children.
unsafe extern "system" fn collect_taskbar_widgets(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam.0 as *mut NeighborSearch);
    if hwnd == ctx.self_hwnd || !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }

    let mut pid: u32 = 0;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == ctx.self_pid || pid == ctx.explorer_pid {
        return true.into();
    }

    let mut r = RECT::default();
    if GetWindowRect(hwnd, &mut r).is_err() {
        return true.into();
    }
    let w = r.right - r.left;
    let h = r.bottom - r.top;
    let tb_h = ctx.taskbar_rect.bottom - ctx.taskbar_rect.top;
    let s = ctx.dpi_scale;

    let in_band = r.top >= ctx.taskbar_rect.top - (8.0 * s) as i32
        && r.bottom <= ctx.taskbar_rect.bottom + (8.0 * s) as i32
        && h >= (14.0 * s) as i32
        && h <= tb_h + (12.0 * s) as i32;
    let widget_width = w >= (16.0 * s) as i32 && w <= (700.0 * s) as i32;
    let left_of_tray = r.right <= ctx.tray_left + (20.0 * s) as i32
        && r.left >= ctx.taskbar_rect.left + (120.0 * s) as i32;

    if in_band && widget_width && left_of_tray {
        ctx.found.push((hwnd, r));
    }
    true.into()
}

struct Layout {
    dpi: u32,
    explorer_pid: u32,
    /// Target rect in `Shell_TrayWnd` client coordinates.
    rect: RECT,
}

/// Computes where the widget goes: vertically centred in the taskbar, right-aligned to the
/// notification area, shifted left past any other app's taskbar widget so nothing overlaps.
///
/// Returns `None` (= keep the current position) when the taskbar cannot be inspected reliably.
unsafe fn compute_layout(
    self_hwnd: HWND,
    taskbar: HWND,
    neighbors: &mut Vec<(HWND, RECT, Instant)>,
) -> Option<Layout> {
    let mut tb_rect = RECT::default();
    GetWindowRect(taskbar, &mut tb_rect).ok()?;

    let tray_notify = FindWindowExW(taskbar, None, w!("TrayNotifyWnd"), None).ok()?;
    let mut tn_rect = RECT::default();
    GetWindowRect(tray_notify, &mut tn_rect).ok()?;

    let dpi = get_window_dpi(taskbar);
    let dpi_scale = dpi as f32 / 96.0;
    let (pw, ph) = physical_widget_size(dpi);

    let mut explorer_pid: u32 = 0;
    GetWindowThreadProcessId(taskbar, Some(&mut explorer_pid));

    let mut search = NeighborSearch {
        self_hwnd,
        self_pid: GetCurrentProcessId(),
        explorer_pid,
        taskbar_rect: tb_rect,
        tray_left: tn_rect.left,
        dpi_scale,
        found: Vec::new(),
    };
    let sp = &mut search as *mut NeighborSearch as isize;

    // Taskbar children (BatteryHub etc.). Walk them with FindWindowExW: EnumChildWindows returns
    // NOTHING while Task View / Alt-Tab is open (the taskbar is moved to another Z-order band),
    // which used to make the widget jump onto the neighbour's spot.
    let mut saw_tray_notify = false;
    let mut cursor = HWND::default();
    for _ in 0..256 {
        let Ok(next) = FindWindowExW(taskbar, cursor, None, None) else {
            break;
        };
        if next.0.is_null() {
            break;
        }
        if next == tray_notify {
            saw_tray_notify = true;
        }
        let _ = collect_taskbar_widgets(next, LPARAM(sp));
        cursor = next;
    }
    if !saw_tray_notify {
        // Could not walk the taskbar's children: do not move on incomplete information.
        return None;
    }
    // Free-floating top-level taskbar widgets (e.g. TrafficMonitor on Windows 11).
    let _ = EnumWindows(Some(collect_taskbar_widgets), LPARAM(sp));

    // Remember neighbours; one that vanished keeps its spot for NEIGHBOR_HOLD_MS.
    let now = Instant::now();
    for (h, r) in &search.found {
        match neighbors.iter_mut().find(|n| n.0 == *h) {
            Some(n) => {
                n.1 = *r;
                n.2 = now;
            }
            None => neighbors.push((*h, *r, now)),
        }
    }
    neighbors.retain(|n| now.duration_since(n.2) < Duration::from_millis(NEIGHBOR_HOLD_MS));

    let gap = (6.0 * dpi_scale).round() as i32;
    let mut anchor_right = tn_rect.left - gap;
    loop {
        let mut shifted = false;
        for (_, r, _) in neighbors.iter() {
            if anchor_right > (r.left - gap) && (anchor_right - pw) < (r.right + gap) {
                anchor_right = r.left - gap;
                shifted = true;
            }
        }
        if !shifted {
            break;
        }
    }

    let tb_h = (tb_rect.bottom - tb_rect.top).max(ph);
    let screen_y = tb_rect.top + (tb_h - ph) / 2;
    let screen_x = (anchor_right - pw).max(tb_rect.left + (8.0 * dpi_scale) as i32);

    // Screen -> taskbar client coordinates (child windows are positioned relative to the parent).
    let mut origin = POINT { x: 0, y: 0 };
    if !ClientToScreen(taskbar, &mut origin).as_bool() {
        origin = POINT {
            x: tb_rect.left,
            y: tb_rect.top,
        };
    }
    let x = screen_x - origin.x;
    let y = screen_y - origin.y;

    Some(Layout {
        dpi,
        explorer_pid,
        rect: RECT {
            left: x,
            top: y,
            right: x + pw,
            bottom: y + ph,
        },
    })
}

/// True if one of Explorer's own taskbar children (e.g. the XAML content bridge that draws the
/// whole Windows 11 taskbar) is above our child in Z-order and could paint over it.
unsafe fn covered_by_explorer_sibling(child: HWND, explorer_pid: u32) -> bool {
    let mut cur = child;
    for _ in 0..64 {
        let Ok(prev) = GetWindow(cur, GW_HWNDPREV) else {
            break;
        };
        if prev.0.is_null() || prev == cur {
            break;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(prev, Some(&mut pid));
        if pid == explorer_pid && IsWindowVisible(prev).as_bool() {
            return true;
        }
        cur = prev;
    }
    false
}

/// Must run with the thread in per-monitor-v2 DPI mode (see `with_per_monitor_v2_dpi`).
unsafe fn sync_inner(w: &mut Widget, force_redraw: bool) {
    let (want_show, busy, battery) = {
        let st = w.state.lock().unwrap();
        (
            st.config.show_taskbar_widget && (st.connected || st.busy),
            st.busy,
            st.battery_pct,
        )
    };

    let now = Instant::now();

    if !w.child.0.is_null() && !IsWindow(w.child).as_bool() {
        forget_child(w);
    }

    if !want_show {
        w.connected_since = None;
        w.fade_in = None;
        w.restore_instantly = false;

        if w.visible_now {
            let (start, from_alpha) = *w.fade_out.get_or_insert((now, w.last_alpha.max(1)));
            let t = (now.duration_since(start).as_secs_f32() * 1000.0 / FADE_OUT_DURATION_MS)
                .clamp(0.0, 1.0);
            // Smooth ease-out curve for graceful disappearance
            let ease = 1.0 - (1.0 - t) * (1.0 - t);
            let target_alpha =
                ((from_alpha as f32) * (1.0 - ease)).round().clamp(0.0, 255.0) as u8;

            if t >= 1.0 || target_alpha == 0 {
                let _ = ShowWindow(w.child, SW_HIDE);
                w.visible_now = false;
                w.hover = false;
                w.fade_out = None;
                w.last_alpha = 0;
                set_timer(w, TIMER_IDLE_MS);
            } else {
                set_timer(w, TIMER_ANIM_MS);
                if target_alpha != w.last_alpha {
                    w.last_alpha = target_alpha;
                    render_layered_widget(
                        w.child,
                        w.last_dpi,
                        false,
                        w.last_busy,
                        w.last_battery,
                        target_alpha,
                    );
                }
            }
        } else {
            w.fade_out = None;
            w.last_alpha = 0;
            set_timer(w, TIMER_IDLE_MS);
        }
        return;
    }

    // Controller is connected / busy: cancel any fade-out in progress
    if w.fade_out.take().is_some() {
        w.fade_in = Some((now, w.last_alpha));
    }

    let since = *w.connected_since.get_or_insert(now);
    if !w.visible_now && now.duration_since(since) < Duration::from_millis(SETTLE_DELAY_MS) {
        set_timer(w, TIMER_VISIBLE_MS);
        return;
    }

    set_timer(w, TIMER_VISIBLE_MS);

    let Some(taskbar) = find_taskbar() else {
        return;
    };
    let Some(taskbar) = ensure_child(w, get_window_dpi(taskbar)) else {
        return;
    };
    let Some(layout) = compute_layout(w.child, taskbar, &mut w.neighbors) else {
        return;
    };
    let dpi = layout.dpi;
    let target_rect = layout.rect;

    let target_alpha = if w.restore_instantly {
        // Coming back after an Explorer restart: no fade.
        w.restore_instantly = false;
        w.fade_in = None;
        255
    } else if !w.visible_now || w.fade_in.is_some() || w.last_alpha < 255 {
        let (fs, from_a) = *w.fade_in.get_or_insert((now, w.last_alpha));
        let t = (now.duration_since(fs).as_secs_f32() * 1000.0 / FADE_IN_DURATION_MS)
            .clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t) * (1.0 - t);
        let a = (from_a as f32 + (255.0 - from_a as f32) * ease)
            .round()
            .clamp(0.0, 255.0) as u8;
        if t >= 1.0 || a == 255 {
            w.fade_in = None;
            255
        } else {
            a
        }
    } else {
        255
    };

    if w.fade_in.is_some() {
        set_timer(w, TIMER_ANIM_MS);
    }

    let moved = target_rect != w.last_pos;
    let dpi_changed = dpi != w.last_dpi;
    let raise = w.visible_now && covered_by_explorer_sibling(w.child, layout.explorer_pid);

    if force_redraw
        || !w.visible_now
        || target_alpha != w.last_alpha
        || battery != w.last_battery
        || busy != w.last_busy
        || dpi_changed
    {
        w.last_alpha = target_alpha;
        w.last_busy = busy;
        w.last_battery = battery;
        w.last_dpi = dpi;
        render_layered_widget(w.child, dpi, w.hover, busy, battery, target_alpha);
    }

    if moved || !w.visible_now || dpi_changed || raise {
        let mut flags = SWP_NOACTIVATE;
        if w.visible_now && !raise {
            flags |= SWP_NOZORDER;
        }
        if !w.visible_now {
            flags |= SWP_SHOWWINDOW;
        }
        let _ = SetWindowPos(
            w.child,
            HWND_TOP,
            target_rect.left,
            target_rect.top,
            target_rect.right - target_rect.left,
            target_rect.bottom - target_rect.top,
            flags,
        );
        w.last_pos = target_rect;
        w.visible_now = true;
    }
}

/// Draws smooth 4x4-supersampled anti-aliased Segoe UI Bold battery digits in native physical DPI
/// (pure white with a smooth rounded black outline, no background box) at the bottom-left corner.
unsafe fn draw_battery_overlay(dst: &mut [u8], pw: i32, ph: i32, dpi_scale: f32, pct: u8) {
    const SS: i32 = 4;
    let w4 = pw * SS;
    let h4 = ph * SS;

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w4,
        biHeight: -h4,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    let Ok(bmp): Result<HBITMAP, _> =
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    else {
        return;
    };
    if bits_ptr.is_null() {
        let _ = DeleteObject(bmp);
        return;
    }

    let buf4 = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (w4 * h4 * 4) as usize);
    buf4.fill(0);

    let hdc = CreateCompatibleDC(None);
    let old_bmp = SelectObject(hdc, bmp);

    // ~7.2 logical px cap height rendered natively at 4x physical DPI!
    let font_h4 = -(40.0 * dpi_scale).round() as i32;
    let font = CreateFontW(
        font_h4,
        0,
        0,
        0,
        FW_BOLD.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        ANTIALIASED_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        w!("Segoe UI"),
    );
    let old_font = SelectObject(hdc, font);
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, COLORREF(0x00FF_FFFF));

    let text = pct.min(100).to_string();
    let mut wide = to_wide(&text);
    wide.pop();

    let mut rc = RECT {
        left: (10.0 * dpi_scale).round() as i32,
        top: h4 - (56.0 * dpi_scale).round() as i32,
        right: w4 - 4,
        bottom: h4,
    };
    DrawTextW(
        hdc,
        &mut wide,
        &mut rc,
        DRAW_TEXT_FORMAT((DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_NOCLIP).0),
    );

    SelectObject(hdc, old_font);
    SelectObject(hdc, old_bmp);
    let _ = DeleteObject(font);
    let _ = DeleteDC(hdc);

    let mut fg = vec![0.0_f32; (w4 * h4) as usize];
    let mut min_x = w4;
    let mut max_x = 0;
    let mut min_y = h4;
    let mut max_y = 0;

    for y in 0..h4 {
        for x in 0..w4 {
            let idx = ((y * w4 + x) * 4) as usize;
            let lum = buf4[idx + 2].max(buf4[idx + 1]).max(buf4[idx]);
            if lum > 0 {
                fg[(y * w4 + x) as usize] = lum as f32 / 255.0;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }

    let _ = DeleteObject(bmp);

    if min_x > max_x || min_y > max_y {
        return;
    }

    // Smooth circular black outline scaled to physical DPI (~1.12 logical px)
    let rad_f = (4.5 * dpi_scale).max(4.0);
    let rad_sq = rad_f * rad_f;
    let rad = rad_f.ceil() as i32;
    let bx0 = (min_x - rad).max(0);
    let bx1 = (max_x + rad).min(w4 - 1);
    let by0 = (min_y - rad).max(0);
    let by1 = (max_y + rad).min(h4 - 1);

    let mut outline = vec![0.0_f32; (w4 * h4) as usize];
    for y in by0..=by1 {
        for x in bx0..=bx1 {
            let mut m = 0.0_f32;
            let sy0 = (y - rad).max(min_y);
            let sy1 = (y + rad).min(max_y);
            let sx0 = (x - rad).max(min_x);
            let sx1 = (x + rad).min(max_x);
            for sy in sy0..=sy1 {
                let dy = (sy - y) as f32;
                let dy2 = dy * dy;
                let row = (sy * w4) as usize;
                for sx in sx0..=sx1 {
                    let dx = (sx - x) as f32;
                    if dx * dx + dy2 <= rad_sq {
                        let v = fg[row + sx as usize];
                        if v > m {
                            m = v;
                            if m >= 1.0 {
                                break;
                            }
                        }
                    }
                }
                if m >= 1.0 {
                    break;
                }
            }
            outline[(y * w4 + x) as usize] = m;
        }
    }

    let ux0 = bx0 / SS;
    let ux1 = (bx1 / SS).min(pw - 1);
    let uy0 = by0 / SS;
    let uy1 = (by1 / SS).min(ph - 1);

    for y in uy0..=uy1 {
        for x in ux0..=ux1 {
            let mut sum_white = 0.0_f32;
            let mut sum_alpha = 0.0_f32;
            for sy in 0..SS {
                let y4 = y * SS + sy;
                let row = (y4 * w4) as usize;
                for sx in 0..SS {
                    let x4 = x * SS + sx;
                    let idx4 = row + x4 as usize;
                    let f = fg[idx4];
                    let o = outline[idx4];
                    sum_white += f;
                    sum_alpha += f.max(o);
                }
            }

            let sa = (sum_alpha / 16.0).clamp(0.0, 1.0);
            if sa > 0.004 {
                let sw = (sum_white / 16.0).clamp(0.0, 1.0) * 255.0;
                let sa255 = sa * 255.0;
                let inv = 1.0 - sa;
                let di = ((y * pw + x) * 4) as usize;
                let out_b = sw + (dst[di] as f32) * inv;
                let out_g = sw + (dst[di + 1] as f32) * inv;
                let out_r = sw + (dst[di + 2] as f32) * inv;
                let out_a = sa255 + (dst[di + 3] as f32) * inv;
                dst[di] = out_b.round().clamp(0.0, 255.0) as u8;
                dst[di + 1] = out_g.round().clamp(0.0, 255.0) as u8;
                dst[di + 2] = out_r.round().clamp(0.0, 255.0) as u8;
                dst[di + 3] = out_a.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

unsafe fn render_layered_widget(
    hwnd: HWND,
    dpi: u32,
    hover: bool,
    busy: bool,
    battery_pct: Option<u8>,
    master_alpha: u8,
) {
    let dpi_scale = dpi as f32 / 96.0;
    let (pw, ph) = physical_widget_size(dpi);

    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: pw,
        biHeight: -ph,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        ..Default::default()
    };

    let mut bits_ptr: *mut c_void = ptr::null_mut();
    let Ok(bmp): Result<HBITMAP, _> =
        CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    else {
        return;
    };
    if bits_ptr.is_null() {
        let _ = DeleteObject(bmp);
        return;
    }

    let dst = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, (pw * ph * 4) as usize);
    dst.fill(0);

    let cx = (pw as f32) * 0.5;
    let cy = (ph as f32) * 0.5;
    let half_w = (pw as f32) * 0.5 - (1.5 * dpi_scale);
    let half_h = (ph as f32) * 0.5 - (1.5 * dpi_scale);
    let rad = 5.0 * dpi_scale;

    for y in 0..ph {
        for x in 0..pw {
            let px = x as f32 + 0.5 - cx;
            let py = y as f32 + 0.5 - cy;
            let qx = px.abs() - (half_w - rad);
            let qy = py.abs() - (half_h - rad);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad;
            let idx = ((y * pw + x) * 4) as usize;
            if d <= 0.0 {
                if hover {
                    let a: u8 = 26;
                    dst[idx] = a;
                    dst[idx + 1] = a;
                    dst[idx + 2] = a;
                    dst[idx + 3] = a;
                } else {
                    dst[idx] = 0;
                    dst[idx + 1] = 0;
                    dst[idx + 2] = 0;
                    dst[idx + 3] = 1;
                }
            }
        }
    }

    // Render controller icon directly at native physical DPI size from our 128x128 asset!
    let draw_size = (26.0 * dpi_scale).round() as i32;
    let src_icon = render_icon_bgra_sized(draw_size, !busy);
    let ox = (pw - draw_size) / 2;
    let oy = (ph - draw_size) / 2;

    for dy in 0..draw_size {
        for dx in 0..draw_size {
            let si = ((dy * draw_size + dx) * 4) as usize;
            let a = src_icon[si + 3] as f32 / 255.0;
            if a > 0.004 {
                let pm = [
                    src_icon[si] as f32 * a,
                    src_icon[si + 1] as f32 * a,
                    src_icon[si + 2] as f32 * a,
                    src_icon[si + 3] as f32,
                ];
                let di = (((oy + dy) * pw + (ox + dx)) * 4) as usize;
                let inv_a = 1.0 - a;
                for ch in 0..4 {
                    let out = pm[ch] + (dst[di + ch] as f32) * inv_a;
                    dst[di + ch] = out.round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    if let Some(pct) = battery_pct {
        draw_battery_overlay(dst, pw, ph, dpi_scale, pct);
    }

    let hdc_mem = CreateCompatibleDC(None);
    let old_bmp = SelectObject(hdc_mem, bmp);

    let pt_src = POINT { x: 0, y: 0 };
    let size = SIZE { cx: pw, cy: ph };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: master_alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    with_per_monitor_v2_dpi(|| {
        let _ = UpdateLayeredWindow(
            hwnd,
            None,
            None,
            Some(&size),
            hdc_mem,
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
    });

    SelectObject(hdc_mem, old_bmp);
    let _ = DeleteDC(hdc_mem);
    let _ = DeleteObject(bmp);
}

/// Hidden message-only window: owns the `Widget` state and drives the sync timer.
unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Widget;
    if !ptr.is_null() {
        match msg {
            WM_TIMER if wparam.0 == TIMER_SYNC => {
                with_per_monitor_v2_dpi(|| sync_inner(&mut *ptr, false));
                return LRESULT(0);
            }
            WM_DESTROY => {
                let _ = KillTimer(hwnd, TIMER_SYNC);
                let child = (*ptr).child;
                if !child.0.is_null() && IsWindow(child).as_bool() {
                    SetWindowLongPtrW(child, GWLP_USERDATA, 0);
                    let _ = DestroyWindow(child);
                }
                (*ptr).child = HWND::default();
                return LRESULT(0);
            }
            WM_NCDESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(Box::from_raw(ptr));
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn redraw_hover(w: &mut Widget, hover: bool) {
    w.hover = hover;
    let (busy, bat) = {
        let st = w.state.lock().unwrap();
        (st.busy, st.battery_pct)
    };
    let alpha = if w.last_alpha == 0 { 255 } else { w.last_alpha };
    render_layered_widget(w.child, w.last_dpi, hover, busy, bat, alpha);
}

/// The visible widget: a `WS_CHILD` of `Shell_TrayWnd`.
unsafe extern "system" fn widget_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Widget;

    if !ptr.is_null() {
        let w = &mut *ptr;
        match msg {
            WM_NCDESTROY => {
                // Destroyed together with the taskbar (Explorer restart / crash).
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if w.child == hwnd {
                    forget_child(w);
                }
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            WM_MOUSEACTIVATE => {
                // Never steal focus from the foreground app (e.g. a game) when clicked.
                return LRESULT(MA_NOACTIVATE);
            }
            WM_SETCURSOR => {
                if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(cur);
                    return LRESULT(1);
                }
            }
            WM_MOUSEMOVE => {
                if !w.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    w.tracking_mouse = true;
                }
                if !w.hover && w.fade_out.is_none() && w.child == hwnd {
                    redraw_hover(w, true);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                w.tracking_mouse = false;
                if w.hover && w.fade_out.is_none() && w.child == hwnd {
                    redraw_hover(w, false);
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                (w.callbacks.on_left_click)();
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                (w.callbacks.on_right_click)();
                return LRESULT(0);
            }
            _ => {}
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
