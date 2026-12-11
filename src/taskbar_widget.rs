use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{s, w};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
    SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, DT_LEFT, DT_NOCLIP, DT_NOPREFIX,
    DT_SINGLELINE, DT_TOP, FF_SWISS, FW_BOLD, HBITMAP, OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows::Win32::UI::Shell::{
    SHQueryUserNotificationState, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, EnumChildWindows, EnumWindows, FindWindowExW, FindWindowW,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsWindowVisible, LoadCursorW,
    RegisterClassW, SetCursor, SetTimer, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    UpdateLayeredWindow, GWLP_HWNDPARENT, GWLP_USERDATA, HWND_TOPMOST, IDC_HAND, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SW_HIDE, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::controller::to_wide;
use crate::icon::render_icon_bgra_sized;
use crate::ui::SharedState;

const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_POSITION_SYNC: usize = 1;
const LOGICAL_W: f32 = 38.0;
const LOGICAL_H: f32 = 38.0;
const SETTLE_DELAY_MS: u64 = 550;
const FADE_IN_DURATION_MS: f32 = 180.0;
const FADE_OUT_DURATION_MS: f32 = 300.0;
const TIMER_IDLE_MS: u32 = 50;
const TIMER_ANIM_MS: u32 = 16;

/// Runs `f` with the current thread temporarily switched to `DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2` (-4)
/// so the layered taskbar widget is created, positioned, and rendered in true native physical pixels
/// with ZERO blurry DWM bitmap stretching on 125% / 150% / 200% DPI monitors.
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

struct WidgetData {
    state: Arc<Mutex<SharedState>>,
    callbacks: TaskbarWidgetCallbacks,
    owner_taskbar: HWND,
    hover: bool,
    tracking_mouse: bool,
    visible_now: bool,
    animating_timer: bool,
    connected_since: Option<Instant>,
    fade_in: Option<(Instant, u8)>,
    fade_out: Option<(Instant, u8)>,
    last_alpha: u8,
    last_busy: bool,
    last_battery: Option<u8>,
    last_dpi: u32,
    last_rect: RECT,
}

pub fn create_taskbar_widget(
    state: Arc<Mutex<SharedState>>,
    callbacks: TaskbarWidgetCallbacks,
) -> Option<HWND> {
    let class_name = w!("XboxQuickOffTaskbarWidget");
    let hinstance = unsafe { GetModuleHandleW(None).ok()? };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(widget_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let (owner_taskbar, hwnd, dpi) = unsafe {
        with_per_monitor_v2_dpi(|| {
            let owner = FindWindowW(w!("Shell_TrayWnd"), None).unwrap_or_default();
            let h = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
                class_name,
                w!("Xbox Quick Off Widget"),
                WS_POPUP,
                0,
                0,
                38,
                38,
                owner,
                None,
                hinstance,
                None,
            )
            .ok();
            let d = h.map(|w| get_window_dpi(w)).unwrap_or(96);
            (owner, h, d)
        })
    };
    let hwnd = hwnd?;

    let data = Box::new(WidgetData {
        state,
        callbacks,
        owner_taskbar,
        hover: false,
        tracking_mouse: false,
        visible_now: false,
        animating_timer: false,
        connected_since: None,
        fade_in: None,
        fade_out: None,
        last_alpha: 0,
        last_busy: false,
        last_battery: None,
        last_dpi: dpi,
        last_rect: RECT::default(),
    });

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(data) as isize);
        let _ = SetTimer(hwnd, TIMER_POSITION_SYNC, TIMER_IDLE_MS, None);
    }

    sync_taskbar_widget(hwnd);
    Some(hwnd)
}

pub fn sync_taskbar_widget(hwnd: HWND) {
    unsafe {
        let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WidgetData;
        if data_ptr.is_null() {
            return;
        }
        let data = &mut *data_ptr;
        sync_inner(hwnd, data, true);
    }
}

unsafe fn is_fullscreen_active(taskbar_hwnd: HWND) -> bool {
    if !IsWindowVisible(taskbar_hwnd).as_bool() {
        return true;
    }

    if let Ok(qstate) = SHQueryUserNotificationState() {
        if qstate == QUNS_RUNNING_D3D_FULL_SCREEN || qstate == QUNS_PRESENTATION_MODE {
            return true;
        }
    }

    false
}

struct NeighborSearch {
    self_hwnd: HWND,
    self_pid: u32,
    explorer_pid: u32,
    taskbar_rect: RECT,
    tray_left: i32,
    dpi_scale: f32,
    occupied_rects: Vec<RECT>,
}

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
        ctx.occupied_rects.push(r);
    }
    true.into()
}

unsafe fn compute_widget_rect(self_hwnd: HWND) -> Option<(HWND, u32, RECT)> {
    with_per_monitor_v2_dpi(|| {
        let taskbar = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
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
        let self_pid = GetCurrentProcessId();

        let mut search = NeighborSearch {
            self_hwnd,
            self_pid,
            explorer_pid,
            taskbar_rect: tb_rect,
            tray_left: tn_rect.left,
            dpi_scale,
            occupied_rects: Vec::new(),
        };
        let ptr = &mut search as *mut NeighborSearch as isize;
        let _ = EnumWindows(Some(collect_taskbar_widgets), LPARAM(ptr));
        let _ = EnumChildWindows(taskbar, Some(collect_taskbar_widgets), LPARAM(ptr));

        let gap = (6.0 * dpi_scale).round() as i32;
        let mut anchor_right = tn_rect.left - gap;
        loop {
            let mut shifted = false;
            for r in &search.occupied_rects {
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
        let y = tb_rect.top + (tb_h - ph) / 2;
        let x = (anchor_right - pw).max(tb_rect.left + (8.0 * dpi_scale) as i32);

        let widget_rect = RECT {
            left: x,
            top: y,
            right: x + pw,
            bottom: y + ph,
        };

        Some((taskbar, dpi, widget_rect))
    })
}

unsafe fn set_anim_timer(hwnd: HWND, data: &mut WidgetData, fast: bool) {
    if data.animating_timer != fast {
        data.animating_timer = fast;
        let _ = SetTimer(
            hwnd,
            TIMER_POSITION_SYNC,
            if fast { TIMER_ANIM_MS } else { TIMER_IDLE_MS },
            None,
        );
    }
}

unsafe fn sync_inner(hwnd: HWND, data: &mut WidgetData, force_redraw: bool) {
    let (want_show, busy, battery) = {
        let st = data.state.lock().unwrap();
        (
            st.config.show_taskbar_widget && (st.connected || st.busy),
            st.busy,
            st.battery_pct,
        )
    };

    let now = Instant::now();

    if !want_show {
        data.connected_since = None;
        data.fade_in = None;

        if data.visible_now {
            let (start, from_alpha) = *data.fade_out.get_or_insert((now, data.last_alpha.max(1)));
            let t = (now.duration_since(start).as_secs_f32() * 1000.0 / FADE_OUT_DURATION_MS)
                .clamp(0.0, 1.0);
            // Smooth ease-out curve for graceful disappearance
            let ease = 1.0 - (1.0 - t) * (1.0 - t);
            let target_alpha = ((from_alpha as f32) * (1.0 - ease)).round().clamp(0.0, 255.0) as u8;

            if t >= 1.0 || target_alpha == 0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
                data.visible_now = false;
                data.hover = false;
                data.fade_out = None;
                data.last_alpha = 0;
                set_anim_timer(hwnd, data, false);
            } else {
                set_anim_timer(hwnd, data, true);
                if target_alpha != data.last_alpha {
                    data.last_alpha = target_alpha;
                    render_layered_widget(
                        hwnd,
                        data.last_dpi,
                        false,
                        data.last_busy,
                        data.last_battery,
                        target_alpha,
                    );
                }
            }
        } else {
            data.fade_out = None;
            data.last_alpha = 0;
            set_anim_timer(hwnd, data, false);
        }
        return;
    }

    // Controller is connected / busy: cancel any fade-out in progress
    let was_fading_out = data.fade_out.take().is_some();
    if was_fading_out {
        data.fade_in = Some((now, data.last_alpha));
    }

    let since = *data.connected_since.get_or_insert(now);

    if !data.visible_now && now.duration_since(since) < Duration::from_millis(SETTLE_DELAY_MS) {
        return;
    }

    let Some((taskbar, dpi, target_rect)) = compute_widget_rect(hwnd) else {
        return;
    };

    if taskbar != data.owner_taskbar {
        SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, taskbar.0 as isize);
        data.owner_taskbar = taskbar;
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }

    if is_fullscreen_active(taskbar) {
        if data.visible_now {
            let _ = ShowWindow(hwnd, SW_HIDE);
            data.visible_now = false;
            data.fade_in = None;
            data.fade_out = None;
            data.last_alpha = 0;
            set_anim_timer(hwnd, data, false);
        }
        return;
    }

    let target_alpha = if !data.visible_now || data.fade_in.is_some() || data.last_alpha < 255 {
        let (fs, from_a) = *data.fade_in.get_or_insert((now, data.last_alpha));
        let t = (now.duration_since(fs).as_secs_f32() * 1000.0 / FADE_IN_DURATION_MS)
            .clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t) * (1.0 - t);
        let a = (from_a as f32 + (255.0 - from_a as f32) * ease).round().clamp(0.0, 255.0) as u8;
        if t >= 1.0 || a == 255 {
            data.fade_in = None;
            set_anim_timer(hwnd, data, false);
            255
        } else {
            set_anim_timer(hwnd, data, true);
            a
        }
    } else {
        set_anim_timer(hwnd, data, false);
        255
    };

    let moved = target_rect != data.last_rect;
    let dpi_changed = dpi != data.last_dpi;
    let pw = target_rect.right - target_rect.left;
    let ph = target_rect.bottom - target_rect.top;

    if moved || !data.visible_now || dpi_changed {
        data.last_rect = target_rect;
        with_per_monitor_v2_dpi(|| {
            let _ = SetWindowPos(
                hwnd,
                HWND_TOPMOST,
                target_rect.left,
                target_rect.top,
                pw,
                ph,
                SWP_NOACTIVATE,
            );
        });
    }

    if force_redraw
        || !data.visible_now
        || target_alpha != data.last_alpha
        || battery != data.last_battery
        || busy != data.last_busy
        || dpi_changed
    {
        data.last_alpha = target_alpha;
        data.last_busy = busy;
        data.last_battery = battery;
        data.last_dpi = dpi;
        render_layered_widget(hwnd, dpi, data.hover, busy, battery, target_alpha);
    }

    if !data.visible_now {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        data.visible_now = true;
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

unsafe extern "system" fn widget_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WidgetData;

    if !data_ptr.is_null() {
        let data = &mut *data_ptr;
        match msg {
            WM_TIMER => {
                if wparam.0 == TIMER_POSITION_SYNC {
                    sync_inner(hwnd, data, false);
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                    SetCursor(cur);
                    return LRESULT(1);
                }
            }
            WM_MOUSEMOVE => {
                if !data.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    data.tracking_mouse = true;
                }
                if !data.hover && data.fade_out.is_none() {
                    data.hover = true;
                    let (busy, bat) = {
                        let st = data.state.lock().unwrap();
                        (st.busy, st.battery_pct)
                    };
                    render_layered_widget(
                        hwnd,
                        data.last_dpi,
                        true,
                        busy,
                        bat,
                        data.last_alpha.max(255),
                    );
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                data.tracking_mouse = false;
                if data.hover && data.fade_out.is_none() {
                    data.hover = false;
                    let (busy, bat) = {
                        let st = data.state.lock().unwrap();
                        (st.busy, st.battery_pct)
                    };
                    render_layered_widget(
                        hwnd,
                        data.last_dpi,
                        false,
                        busy,
                        bat,
                        data.last_alpha.max(255),
                    );
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                (data.callbacks.on_left_click)();
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                (data.callbacks.on_right_click)();
                return LRESULT(0);
            }
            _ => {}
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}
