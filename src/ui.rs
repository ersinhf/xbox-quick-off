use std::sync::{Arc, Mutex};

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreatePen,
    CreateSolidBrush, DeleteDC, DeleteObject, DrawTextW, Ellipse, EndPaint, FillRect,
    InvalidateRect, LineTo, MoveToEx, RoundRect, SelectObject, SetBkMode, SetTextColor,
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK, FF_SWISS,
    FW_MEDIUM, FW_NORMAL, FW_SEMIBOLD, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID, SRCCOPY,
    TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CreateWindowExW, DefWindowProcW, GetClientRect, GetWindowLongPtrW,
    IsWindowVisible, LoadCursorW, RegisterClassW, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW, GWLP_USERDATA,
    HWND_TOPMOST, IDC_ARROW, IDC_HAND, SPI_GETWORKAREA, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SW_HIDE, SW_SHOW, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_CLOSE, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSW, WS_CAPTION,
    WS_EX_TOOLWINDOW, WS_OVERLAPPED, WS_SYSMENU,
};

use crate::config::{format_button_mask, format_hold_ms, AppConfig, TriggerMode};
use crate::controller::to_wide;

const WM_MOUSELEAVE: u32 = 0x02A3;
pub const CLIENT_W: i32 = 356;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

const C_BG: COLORREF = rgb(24, 24, 27); // #18181B
const C_CARD: COLORREF = rgb(36, 36, 40); // #242428
const C_CARD_SUB: COLORREF = rgb(30, 30, 34); // #1E1E22
const C_CARD_HOVER: COLORREF = rgb(48, 48, 54); // #303036
const C_BORDER: COLORREF = rgb(52, 52, 58); // #34343A
const C_DIVIDER: COLORREF = rgb(46, 46, 52); // #2E2E34
const C_TEXT: COLORREF = rgb(244, 244, 245); // #F4F4F5
const C_MUTED: COLORREF = rgb(161, 161, 170); // #A1A1AA
const C_GREEN: COLORREF = rgb(22, 163, 74); // #16A34A
const C_GREEN_BRIGHT: COLORREF = rgb(34, 197, 94); // #22C55E
const C_GREEN_HOVER: COLORREF = rgb(21, 128, 61); // #15803D
const C_AMBER: COLORREF = rgb(245, 158, 11); // #F59E0B
const C_AMBER_TEXT: COLORREF = rgb(252, 211, 77); // #FCD34D
const C_AMBER_BG: COLORREF = rgb(46, 34, 16); // #2E2210
const C_AMBER_BORDER: COLORREF = rgb(146, 64, 14); // #92400E
const C_INFO_BG: COLORREF = rgb(26, 36, 52); // #1A2434
const C_INFO_BORDER: COLORREF = rgb(46, 72, 108); // #2E486C
const C_INFO_TEXT: COLORREF = rgb(147, 197, 253); // #93C5FD
const C_RED_BG: COLORREF = rgb(127, 29, 29); // #7F1D1D
const C_RED_HOVER: COLORREF = rgb(153, 27, 27); // #991B1B
const C_GRAY_DOT: COLORREF = rgb(113, 113, 122); // #71717A
const C_TOGGLE_OFF: COLORREF = rgb(63, 63, 70); // #3F3F46
const C_WHITE: COLORREF = rgb(255, 255, 255);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HitId {
    None,
    DismissNotice,
    HoldGuide,
    DoubleTap,
    CustomCombo,
    GuideDurationMinus,
    GuideDurationPlus,
    RecordCombo,
    ComboDurationMinus,
    ComboDurationPlus,
    ClickIconOff,
    Haptic,
    GameBarGuide,
    SteamGuide,
    Autostart,
    PowerOffNow,
    Icons8Credit,
    Uninstall,
}

#[derive(Clone)]
pub struct SharedState {
    pub config: AppConfig,
    pub connected: bool,
    pub battery_pct: Option<u8>,
    pub busy: bool,
    pub autostart: bool,
    pub gamebar_guide_disabled: bool,
    pub steam_guide_disabled: bool,
    pub recording_combo: bool,
    pub recording_live_mask: u32,
    pub status_note: String,
}

pub struct UiCallbacks {
    pub on_config_changed: Box<dyn Fn(AppConfig)>,
    pub on_toggle_autostart: Box<dyn Fn(bool)>,
    pub on_toggle_gamebar_guide: Box<dyn Fn(bool)>,
    pub on_toggle_steam_guide: Box<dyn Fn(bool)>,
    pub on_power_off_now: Box<dyn Fn()>,
    pub on_uninstall: Box<dyn Fn()>,
}

struct SettingsWindowData {
    state: Arc<Mutex<SharedState>>,
    callbacks: UiCallbacks,
    hover: HitId,
    tracking_mouse: bool,
    last_client_h: i32,
}

struct GuideHoldLayout {
    panel: RECT,
    label: RECT,
    btn_minus: RECT,
    value: RECT,
    btn_plus: RECT,
}

struct ComboLayout {
    panel: RECT,
    combo_pill: RECT,
    btn_record: RECT,
    dur_label: RECT,
    btn_minus: RECT,
    dur_value: RECT,
    btn_plus: RECT,
}

struct NoticeLayout {
    box_r: RECT,
    dismiss_r: RECT,
}

struct Layout {
    status: RECT,
    first_notice: Option<NoticeLayout>,
    sec_trigger: RECT,
    opt_hold_guide: RECT,
    opt_double_tap: RECT,
    opt_combo: RECT,
    guide_hold_panel: Option<GuideHoldLayout>,
    double_tap_warn: Option<RECT>,
    combo_panel: Option<ComboLayout>,
    sec_settings: RECT,
    btn_uninstall: RECT,
    settings_card: RECT,
    row_click_icon_off: RECT,
    row_haptic: RECT,
    row_gamebar: RECT,
    row_steam: RECT,
    row_autostart: RECT,
    btn_power_off: RECT,
    link_icons8: RECT,
    total_h: i32,
}

impl Layout {
    fn compute(st: &SharedState) -> Self {
        let pad = 16;
        let right = CLIENT_W - pad;
        let full_w = right - pad;
        let col_gap = 6;
        let col_w = (full_w - col_gap * 2) / 3;
        let col2_l = pad + col_w + col_gap;
        let col3_l = col2_l + col_w + col_gap;

        let mut y = 12;

        // Compact status bar
        let status = RECT {
            left: pad,
            top: y,
            right,
            bottom: y + 34,
        };
        y += 40;

        // First-time dismissible notice about shared Bluetooth adapter
        let first_notice = if !st.config.bt_notice_dismissed {
            let box_r = RECT {
                left: pad,
                top: y,
                right,
                bottom: y + 40,
            };
            let dismiss_r = RECT {
                left: right - 26,
                top: y + 8,
                right: right - 6,
                bottom: y + 30,
            };
            y += 46;
            Some(NoticeLayout { box_r, dismiss_r })
        } else {
            None
        };

        // Section: POWER-OFF TRIGGER (3-column compact row)
        let sec_trigger = RECT {
            left: pad + 2,
            top: y,
            right,
            bottom: y + 16,
        };
        y += 20;

        let opt_hold_guide = RECT {
            left: pad,
            top: y,
            right: pad + col_w,
            bottom: y + 44,
        };
        let opt_double_tap = RECT {
            left: col2_l,
            top: y,
            right: col2_l + col_w,
            bottom: y + 44,
        };
        let opt_combo = RECT {
            left: col3_l,
            top: y,
            right,
            bottom: y + 44,
        };
        y += 50;

        // Contextual panel below the 3-column trigger selector
        let guide_hold_panel = if st.config.trigger == TriggerMode::HoldGuide {
            let top = y;
            let panel = RECT {
                left: pad,
                top,
                right,
                bottom: top + 36,
            };
            let label = RECT {
                left: pad + 10,
                top: top + 4,
                right: right - 120,
                bottom: top + 32,
            };
            let btn_minus = RECT {
                left: right - 114,
                top: top + 6,
                right: right - 88,
                bottom: top + 30,
            };
            let value = RECT {
                left: right - 86,
                top: top + 6,
                right: right - 36,
                bottom: top + 30,
            };
            let btn_plus = RECT {
                left: right - 34,
                top: top + 6,
                right: right - 8,
                bottom: top + 30,
            };
            y += 42;
            Some(GuideHoldLayout {
                panel,
                label,
                btn_minus,
                value,
                btn_plus,
            })
        } else {
            None
        };

        let double_tap_warn = if st.config.trigger == TriggerMode::DoubleTap {
            let r = RECT {
                left: pad,
                top: y,
                right,
                bottom: y + 42,
            };
            y += 48;
            Some(r)
        } else {
            None
        };

        let combo_panel = if st.config.trigger == TriggerMode::CustomCombo {
            let top = y;
            let panel = RECT {
                left: pad,
                top,
                right,
                bottom: top + 68,
            };
            let combo_pill = RECT {
                left: pad + 8,
                top: top + 7,
                right: right - 78,
                bottom: top + 31,
            };
            let btn_record = RECT {
                left: right - 72,
                top: top + 7,
                right: right - 8,
                bottom: top + 31,
            };
            let dur_label = RECT {
                left: pad + 10,
                top: top + 37,
                right: right - 120,
                bottom: top + 62,
            };
            let btn_minus = RECT {
                left: right - 114,
                top: top + 38,
                right: right - 88,
                bottom: top + 61,
            };
            let dur_value = RECT {
                left: right - 86,
                top: top + 38,
                right: right - 36,
                bottom: top + 61,
            };
            let btn_plus = RECT {
                left: right - 34,
                top: top + 38,
                right: right - 8,
                bottom: top + 61,
            };
            y += 74;
            Some(ComboLayout {
                panel,
                combo_pill,
                btn_record,
                dur_label,
                btn_minus,
                dur_value,
                btn_plus,
            })
        } else {
            None
        };

        // Section: SETTINGS (single compact grouped card with hairline dividers)
        y += 4;
        let sec_settings = RECT {
            left: pad + 2,
            top: y,
            right: right - 84,
            bottom: y + 18,
        };
        let btn_uninstall = RECT {
            left: right - 78,
            top: y - 1,
            right,
            bottom: y + 19,
        };
        y += 22;

        let row_h = 32;
        let card_top = y;
        let row_click_icon_off = RECT {
            left: pad,
            top: y,
            right,
            bottom: y + row_h,
        };
        y += row_h;

        let row_haptic = RECT {
            left: pad,
            top: y,
            right,
            bottom: y + row_h,
        };
        y += row_h;

        let row_gamebar = RECT {
            left: pad,
            top: y,
            right,
            bottom: y + row_h,
        };
        y += row_h;

        let row_steam = RECT {
            left: pad,
            top: y,
            right,
            bottom: y + row_h,
        };
        y += row_h;

        let row_autostart = RECT {
            left: pad,
            top: y,
            right,
            bottom: y + row_h,
        };
        y += row_h;

        let settings_card = RECT {
            left: pad,
            top: card_top,
            right,
            bottom: y,
        };

        y += 10;
        let btn_power_off = RECT {
            left: pad,
            top: y,
            right,
            bottom: y + 34,
        };
        y += 40;

        let link_icons8 = RECT {
            left: CLIENT_W / 2 - 58,
            top: y,
            right: CLIENT_W / 2 + 58,
            bottom: y + 18,
        };
        y += 24;

        Self {
            status,
            first_notice,
            sec_trigger,
            opt_hold_guide,
            opt_double_tap,
            opt_combo,
            guide_hold_panel,
            double_tap_warn,
            combo_panel,
            sec_settings,
            btn_uninstall,
            settings_card,
            row_click_icon_off,
            row_haptic,
            row_gamebar,
            row_steam,
            row_autostart,
            btn_power_off,
            link_icons8,
            total_h: y,
        }
    }

    fn hit_test(&self, x: i32, y: i32) -> HitId {
        let in_r = |r: RECT| x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
        if let Some(n) = &self.first_notice {
            if in_r(n.box_r) {
                return HitId::DismissNotice;
            }
        }
        if in_r(self.opt_hold_guide) {
            return HitId::HoldGuide;
        }
        if in_r(self.opt_double_tap) {
            return HitId::DoubleTap;
        }
        if in_r(self.opt_combo) {
            return HitId::CustomCombo;
        }
        if let Some(gp) = &self.guide_hold_panel {
            if in_r(gp.btn_minus) {
                return HitId::GuideDurationMinus;
            }
            if in_r(gp.btn_plus) {
                return HitId::GuideDurationPlus;
            }
        }
        if let Some(cp) = &self.combo_panel {
            if in_r(cp.btn_record) {
                return HitId::RecordCombo;
            }
            if in_r(cp.btn_minus) {
                return HitId::ComboDurationMinus;
            }
            if in_r(cp.btn_plus) {
                return HitId::ComboDurationPlus;
            }
        }
        if in_r(self.btn_uninstall) {
            return HitId::Uninstall;
        }
        if in_r(self.row_click_icon_off) {
            return HitId::ClickIconOff;
        }
        if in_r(self.row_haptic) {
            return HitId::Haptic;
        }
        if in_r(self.row_gamebar) {
            return HitId::GameBarGuide;
        }
        if in_r(self.row_steam) {
            return HitId::SteamGuide;
        }
        if in_r(self.row_autostart) {
            return HitId::Autostart;
        }
        if in_r(self.btn_power_off) {
            return HitId::PowerOffNow;
        }
        if in_r(self.link_icons8) {
            return HitId::Icons8Credit;
        }
        HitId::None
    }
}

fn calc_window_size(client_h: i32) -> (i32, i32) {
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
    let ex_style = WS_EX_TOOLWINDOW;
    let mut wr = RECT {
        left: 0,
        top: 0,
        right: CLIENT_W,
        bottom: client_h,
    };
    unsafe {
        let _ = AdjustWindowRectEx(&mut wr, style, false, ex_style);
    }
    (wr.right - wr.left, wr.bottom - wr.top)
}

fn position_and_size_near_tray(hwnd: HWND, client_h: i32) {
    let (win_w, win_h) = calc_window_size(client_h);
    let mut work = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work as *mut RECT as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok {
        let margin = 12;
        let x = (work.right - win_w - margin).max(work.left + margin);
        let y = (work.bottom - win_h - margin).max(work.top + margin);
        unsafe {
            let _ = SetWindowPos(hwnd, HWND_TOPMOST, x, y, win_w, win_h, Default::default());
        }
    }
}

pub fn create_settings_window(
    state: Arc<Mutex<SharedState>>,
    callbacks: UiCallbacks,
    icon: Option<windows::Win32::UI::WindowsAndMessaging::HICON>,
) -> Option<HWND> {
    let class_name = w!("XboxQuickOffSettingsWnd");
    let hinstance = unsafe { GetModuleHandleW(None).ok()? };

    let wc = WNDCLASSW {
        lpfnWndProc: Some(settings_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        hIcon: icon.unwrap_or_default(),
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let init_h = {
        let st = state.lock().unwrap();
        Layout::compute(&st).total_h
    };
    let (win_w, win_h) = calc_window_size(init_h);

    let data = Box::new(SettingsWindowData {
        state,
        callbacks,
        hover: HitId::None,
        tracking_mouse: false,
        last_client_h: init_h,
    });

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class_name,
            w!("Xbox Quick Off"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            0,
            0,
            win_w,
            win_h,
            None,
            None,
            hinstance,
            None,
        )
        .ok()?
    };

    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(data) as isize);

        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
    }

    position_and_size_near_tray(hwnd, init_h);
    Some(hwnd)
}

fn sync_height_if_needed(hwnd: HWND, data: &mut SettingsWindowData) {
    let desired_h = {
        let st = data.state.lock().unwrap();
        Layout::compute(&st).total_h
    };
    if desired_h != data.last_client_h {
        data.last_client_h = desired_h;
        position_and_size_near_tray(hwnd, desired_h);
    }
}

pub fn toggle_settings_window(hwnd: HWND) {
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            cancel_recording_if_active(hwnd);
            let _ = ShowWindow(hwnd, SW_HIDE);
        } else {
            show_settings_window(hwnd);
        }
    }
}

pub fn show_settings_window(hwnd: HWND) {
    unsafe {
        let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWindowData;
        if !data_ptr.is_null() {
            let data = &mut *data_ptr;
            let desired_h = {
                let st = data.state.lock().unwrap();
                Layout::compute(&st).total_h
            };
            data.last_client_h = desired_h;
            position_and_size_near_tray(hwnd, desired_h);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOZORDER | SWP_NOMOVE | SWP_NOSIZE,
        );
        let _ = SetForegroundWindow(hwnd);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

pub fn refresh_settings_window(hwnd: HWND) {
    unsafe {
        let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWindowData;
        if !data_ptr.is_null() {
            let data = &mut *data_ptr;
            sync_height_if_needed(hwnd, data);
        }
        if IsWindowVisible(hwnd).as_bool() {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

unsafe fn cancel_recording_if_active(hwnd: HWND) {
    let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWindowData;
    if !data_ptr.is_null() {
        let data = &*data_ptr;
        let mut st = data.state.lock().unwrap();
        st.recording_combo = false;
        st.recording_live_mask = 0;
    }
}

unsafe extern "system" fn settings_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut SettingsWindowData;

    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_CLOSE => {
            cancel_recording_if_active(hwnd);
            let _ = ShowWindow(hwnd, SW_HIDE);
            return LRESULT(0);
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                if !data_ptr.is_null() {
                    let data = &*data_ptr;
                    let was_rec = {
                        let mut st = data.state.lock().unwrap();
                        if st.recording_combo {
                            st.recording_combo = false;
                            st.recording_live_mask = 0;
                            true
                        } else {
                            false
                        }
                    };
                    if was_rec {
                        let _ = InvalidateRect(hwnd, None, false);
                        return LRESULT(0);
                    }
                }
                let _ = ShowWindow(hwnd, SW_HIDE);
                return LRESULT(0);
            }
        }
        WM_SETCURSOR => {
            if !data_ptr.is_null() {
                let data = &*data_ptr;
                let cur_id = if data.hover != HitId::None {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(cur) = LoadCursorW(None, cur_id) {
                    SetCursor(cur);
                    return LRESULT(1);
                }
            }
        }
        WM_MOUSEMOVE => {
            if !data_ptr.is_null() {
                let data = &mut *data_ptr;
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
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let layout = {
                    let st = data.state.lock().unwrap();
                    Layout::compute(&st)
                };
                let new_hover = layout.hit_test(x, y);
                if new_hover != data.hover {
                    data.hover = new_hover;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_MOUSELEAVE => {
            if !data_ptr.is_null() {
                let data = &mut *data_ptr;
                data.tracking_mouse = false;
                if data.hover != HitId::None {
                    data.hover = HitId::None;
                    let _ = InvalidateRect(hwnd, None, false);
                }
            }
            return LRESULT(0);
        }
        WM_LBUTTONUP => {
            if !data_ptr.is_null() {
                let data = &mut *data_ptr;
                let x = (lparam.0 & 0xFFFF) as i16 as i32;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                let layout = {
                    let st = data.state.lock().unwrap();
                    Layout::compute(&st)
                };
                let hit = layout.hit_test(x, y);
                handle_click(data, hit);
                sync_height_if_needed(hwnd, data);
                let _ = InvalidateRect(hwnd, None, false);
            }
            return LRESULT(0);
        }
        WM_PAINT => {
            if !data_ptr.is_null() {
                let data = &*data_ptr;
                paint_settings(hwnd, data);
                return LRESULT(0);
            }
        }
        _ => {}
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn handle_click(data: &SettingsWindowData, hit: HitId) {
    match hit {
        HitId::DismissNotice => update_cfg(data, |st| {
            st.config.bt_notice_dismissed = true;
        }),
        HitId::HoldGuide => update_cfg(data, |st| {
            st.recording_combo = false;
            st.recording_live_mask = 0;
            st.config.trigger = TriggerMode::HoldGuide;
        }),
        HitId::DoubleTap => update_cfg(data, |st| {
            st.recording_combo = false;
            st.recording_live_mask = 0;
            st.config.trigger = TriggerMode::DoubleTap;
        }),
        HitId::CustomCombo => update_cfg(data, |st| {
            st.config.trigger = TriggerMode::CustomCombo;
        }),
        HitId::GuideDurationMinus => update_cfg(data, |st| {
            st.config.guide_hold_ms = st.config.guide_hold_ms.saturating_sub(500).max(1000);
        }),
        HitId::GuideDurationPlus => update_cfg(data, |st| {
            st.config.guide_hold_ms = (st.config.guide_hold_ms + 500).min(10_000);
        }),
        HitId::RecordCombo => {
            let mut st = data.state.lock().unwrap();
            if st.recording_combo {
                st.recording_combo = false;
                st.recording_live_mask = 0;
                st.status_note.clear();
            } else if !st.connected {
                st.status_note = "Connect controller first to record".to_string();
            } else if !st.busy {
                st.recording_combo = true;
                st.recording_live_mask = 0;
                st.status_note.clear();
            }
        }
        HitId::ComboDurationMinus => update_cfg(data, |st| {
            st.config.combo_hold_ms = st.config.combo_hold_ms.saturating_sub(500);
        }),
        HitId::ComboDurationPlus => update_cfg(data, |st| {
            st.config.combo_hold_ms = (st.config.combo_hold_ms + 500).min(10_000);
        }),
        HitId::ClickIconOff => update_cfg(data, |st| {
            st.config.click_icon_to_power_off = !st.config.click_icon_to_power_off;
        }),
        HitId::Haptic => update_cfg(data, |st| st.config.haptic = !st.config.haptic),
        HitId::GameBarGuide => {
            let next = {
                let st = data.state.lock().unwrap();
                !st.gamebar_guide_disabled
            };
            (data.callbacks.on_toggle_gamebar_guide)(next);
        }
        HitId::SteamGuide => {
            let next = {
                let st = data.state.lock().unwrap();
                !st.steam_guide_disabled
            };
            (data.callbacks.on_toggle_steam_guide)(next);
        }
        HitId::Autostart => {
            let next = {
                let st = data.state.lock().unwrap();
                !st.autostart
            };
            (data.callbacks.on_toggle_autostart)(next);
        }
        HitId::PowerOffNow => {
            let can_off = {
                let st = data.state.lock().unwrap();
                st.connected && !st.busy && !st.recording_combo
            };
            if can_off {
                (data.callbacks.on_power_off_now)();
            }
        }
        HitId::Icons8Credit => unsafe {
            let _ = ShellExecuteW(
                None,
                w!("open"),
                w!("https://icons8.com"),
                None,
                None,
                SW_SHOWNORMAL,
            );
        },
        HitId::Uninstall => {
            (data.callbacks.on_uninstall)();
        }
        HitId::None => {}
    }
}

fn update_cfg<F: FnOnce(&mut SharedState)>(data: &SettingsWindowData, f: F) {
    let new_cfg = {
        let mut st = data.state.lock().unwrap();
        f(&mut st);
        st.config.save();
        st.config
    };
    (data.callbacks.on_config_changed)(new_cfg);
}

unsafe fn make_font(height: i32, weight: i32) -> windows::Win32::Graphics::Gdi::HFONT {
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
        w!("Segoe UI"),
    )
}

unsafe fn draw_rounded_box(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    r: RECT,
    radius: i32,
    fill: COLORREF,
    border: COLORREF,
) {
    let brush = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    let _ = DeleteObject(brush);
    let _ = DeleteObject(pen);
}

unsafe fn draw_hline(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x1: i32,
    x2: i32,
    y: i32,
    color: COLORREF,
) {
    let pen = CreatePen(PS_SOLID, 1, color);
    let old_p = SelectObject(hdc, pen);
    let _ = MoveToEx(hdc, x1, y, None);
    let _ = LineTo(hdc, x2, y);
    SelectObject(hdc, old_p);
    let _ = DeleteObject(pen);
}

unsafe fn draw_text(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    text: &str,
    mut r: RECT,
    color: COLORREF,
    flags: u32,
) {
    let mut wide = to_wide(text);
    wide.pop();
    SetTextColor(hdc, color);
    let extra = if (flags & DT_WORDBREAK.0) != 0 {
        DT_NOPREFIX.0
    } else {
        DT_NOPREFIX.0 | DT_END_ELLIPSIS.0
    };
    DrawTextW(
        hdc,
        &mut wide,
        &mut r,
        windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT(flags | extra),
    );
}

unsafe fn draw_trash_icon(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    x: i32,
    y: i32,
    color: COLORREF,
) {
    let pen = CreatePen(PS_SOLID, 1, color);
    let old_p = SelectObject(hdc, pen);

    // Top handle (4px wide centered)
    let _ = MoveToEx(hdc, x + 4, y + 2, None);
    let _ = LineTo(hdc, x + 4, y);
    let _ = LineTo(hdc, x + 8, y);
    let _ = LineTo(hdc, x + 8, y + 2);

    // Lid bar
    let _ = MoveToEx(hdc, x + 1, y + 2, None);
    let _ = LineTo(hdc, x + 12, y + 2);

    // Tapered bin outline
    let _ = MoveToEx(hdc, x + 2, y + 3, None);
    let _ = LineTo(hdc, x + 3, y + 12);
    let _ = LineTo(hdc, x + 9, y + 12);
    let _ = LineTo(hdc, x + 10, y + 2);

    // Two vertical inner slats
    let _ = MoveToEx(hdc, x + 5, y + 5, None);
    let _ = LineTo(hdc, x + 5, y + 10);
    let _ = MoveToEx(hdc, x + 7, y + 5, None);
    let _ = LineTo(hdc, x + 7, y + 10);

    SelectObject(hdc, old_p);
    let _ = DeleteObject(pen);
}

unsafe fn draw_toggle(hdc: windows::Win32::Graphics::Gdi::HDC, x: i32, y: i32, on: bool) {
    let w = 34;
    let h = 18;
    let bg = if on { C_GREEN } else { C_TOGGLE_OFF };
    draw_rounded_box(
        hdc,
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        },
        h,
        bg,
        bg,
    );
    let knob_x = if on { x + w - 15 } else { x + 3 };
    let brush = CreateSolidBrush(C_WHITE);
    let pen = CreatePen(PS_SOLID, 1, C_WHITE);
    let old_b = SelectObject(hdc, brush);
    let old_p = SelectObject(hdc, pen);
    let _ = Ellipse(hdc, knob_x, y + 3, knob_x + 12, y + 15);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    let _ = DeleteObject(brush);
    let _ = DeleteObject(pen);
}

unsafe fn paint_settings(hwnd: HWND, data: &SettingsWindowData) {
    let st = data.state.lock().unwrap().clone();
    let layout = Layout::compute(&st);

    let mut ps = PAINTSTRUCT::default();
    let hdc_win = BeginPaint(hwnd, &mut ps);

    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;

    let hdc = CreateCompatibleDC(hdc_win);
    let bmp = CreateCompatibleBitmap(hdc_win, w, h);
    let old_bmp = SelectObject(hdc, bmp);

    let bg_brush = CreateSolidBrush(C_BG);
    FillRect(hdc, &rc, bg_brush);
    let _ = DeleteObject(bg_brush);

    SetBkMode(hdc, TRANSPARENT);

    let font_section = make_font(10, FW_SEMIBOLD.0 as i32);
    let font_title = make_font(13, FW_MEDIUM.0 as i32);
    let font_sub = make_font(11, FW_NORMAL.0 as i32);
    let font_btn = make_font(13, FW_SEMIBOLD.0 as i32);

    // --- 1. Compact Status Bar ---
    draw_rounded_box(hdc, layout.status, 9, C_CARD, C_BORDER);

    let dot_color = if st.busy || st.recording_combo {
        C_AMBER
    } else if st.connected {
        C_GREEN_BRIGHT
    } else {
        C_GRAY_DOT
    };
    let dot_b = CreateSolidBrush(dot_color);
    let dot_p = CreatePen(PS_SOLID, 1, dot_color);
    let ob = SelectObject(hdc, dot_b);
    let op = SelectObject(hdc, dot_p);
    let cy_s = (layout.status.top + layout.status.bottom) / 2;
    let _ = Ellipse(
        hdc,
        layout.status.left + 12,
        cy_s - 4,
        layout.status.left + 20,
        cy_s + 4,
    );
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    let _ = DeleteObject(dot_b);
    let _ = DeleteObject(dot_p);

    let status_text = if st.busy {
        "Powering off controller..."
    } else if st.recording_combo {
        "Press and release combo buttons..."
    } else if !st.status_note.is_empty() {
        st.status_note.as_str()
    } else if st.connected {
        "Xbox Controller Connected"
    } else {
        "Waiting for Controller"
    };
    let show_bat = st.connected && !st.busy && !st.recording_combo && st.status_note.is_empty();
    let bat_right_reserve = if show_bat && st.battery_pct.is_some() { 54 } else { 10 };

    SelectObject(hdc, font_title);
    draw_text(
        hdc,
        status_text,
        RECT {
            left: layout.status.left + 28,
            top: layout.status.top,
            right: layout.status.right - bat_right_reserve,
            bottom: layout.status.bottom,
        },
        C_TEXT,
        (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
    );

    if show_bat {
        if let Some(pct) = st.battery_pct {
            let bat_r = RECT {
                left: layout.status.right - 48,
                top: layout.status.top + 6,
                right: layout.status.right - 8,
                bottom: layout.status.bottom - 6,
            };
            draw_rounded_box(hdc, bat_r, 6, C_BG, C_BORDER);
            let bat_color = if pct <= 15 {
                rgb(248, 113, 113) // red
            } else if pct <= 30 {
                C_AMBER_TEXT
            } else {
                C_GREEN_BRIGHT
            };
            let bat_txt = format!("{pct}%");
            SelectObject(hdc, font_sub);
            draw_text(
                hdc,
                &bat_txt,
                bat_r,
                bat_color,
                (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
            );
        }
    }

    // --- 1b. First-Time Dismissible Notice ---
    if let Some(n) = &layout.first_notice {
        let fill = if data.hover == HitId::DismissNotice {
            rgb(32, 44, 64)
        } else {
            C_INFO_BG
        };
        draw_rounded_box(hdc, n.box_r, 8, fill, C_INFO_BORDER);
        SelectObject(hdc, font_sub);
        draw_text(
            hdc,
            "i Other devices on the same Bluetooth adapter may briefly disconnect during power-off.",
            RECT {
                left: n.box_r.left + 9,
                top: n.box_r.top + 6,
                right: n.dismiss_r.left - 4,
                bottom: n.box_r.bottom - 4,
            },
            C_INFO_TEXT,
            (DT_LEFT | DT_WORDBREAK).0,
        );
        SelectObject(hdc, font_title);
        draw_text(
            hdc,
            "×",
            n.dismiss_r,
            C_INFO_TEXT,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );
    }

    // --- 2. Section: POWER-OFF TRIGGER (3-column selector) ---
    SelectObject(hdc, font_section);
    draw_text(
        hdc,
        "POWER-OFF TRIGGER",
        layout.sec_trigger,
        C_MUTED,
        (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
    );

    let guide_sub = format!("{} hold", format_hold_ms(st.config.guide_hold_ms));
    let combo_sub = format_button_mask(st.config.combo_mask);

    let cards: [(HitId, RECT, TriggerMode, &str, &str); 3] = [
        (
            HitId::HoldGuide,
            layout.opt_hold_guide,
            TriggerMode::HoldGuide,
            "Hold Guide",
            &guide_sub,
        ),
        (
            HitId::DoubleTap,
            layout.opt_double_tap,
            TriggerMode::DoubleTap,
            "Double-tap",
            "Guide × 2",
        ),
        (
            HitId::CustomCombo,
            layout.opt_combo,
            TriggerMode::CustomCombo,
            "Custom",
            &combo_sub,
        ),
    ];

    for (id, r, mode, title, sub) in cards {
        let selected = st.config.trigger == mode;
        let fill = if data.hover == id { C_CARD_HOVER } else { C_CARD };
        let border = if selected { C_GREEN } else { C_BORDER };
        draw_rounded_box(hdc, r, 9, fill, border);

        SelectObject(hdc, font_title);
        draw_text(
            hdc,
            title,
            RECT {
                left: r.left + 6,
                top: r.top + 5,
                right: r.right - 6,
                bottom: r.top + 23,
            },
            if selected { C_GREEN_BRIGHT } else { C_TEXT },
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );
        SelectObject(hdc, font_sub);
        draw_text(
            hdc,
            sub,
            RECT {
                left: r.left + 6,
                top: r.top + 22,
                right: r.right - 6,
                bottom: r.bottom - 4,
            },
            C_MUTED,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );
    }

    // --- 2a. Hold Guide Duration Panel ---
    if let Some(gp) = &layout.guide_hold_panel {
        draw_rounded_box(hdc, gp.panel, 9, C_CARD_SUB, C_BORDER);
        SelectObject(hdc, font_sub);
        draw_text(
            hdc,
            "Hold duration",
            gp.label,
            C_MUTED,
            (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
        );

        let minus_bg = if data.hover == HitId::GuideDurationMinus {
            C_CARD_HOVER
        } else {
            C_CARD
        };
        draw_rounded_box(hdc, gp.btn_minus, 5, minus_bg, C_BORDER);
        draw_text(
            hdc,
            "-",
            gp.btn_minus,
            C_TEXT,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );

        let dur_txt = format_hold_ms(st.config.guide_hold_ms);
        draw_text(
            hdc,
            &dur_txt,
            gp.value,
            C_TEXT,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );

        let plus_bg = if data.hover == HitId::GuideDurationPlus {
            C_CARD_HOVER
        } else {
            C_CARD
        };
        draw_rounded_box(hdc, gp.btn_plus, 5, plus_bg, C_BORDER);
        draw_text(
            hdc,
            "+",
            gp.btn_plus,
            C_TEXT,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );
    }

    // --- 2b. Double-Tap Warning ---
    if let Some(warn_r) = layout.double_tap_warn {
        draw_rounded_box(hdc, warn_r, 8, C_AMBER_BG, C_AMBER_BORDER);
        SelectObject(hdc, font_sub);
        draw_text(
            hdc,
            "! Double-tap may open Steam Big Picture or Game Bar. Enable both toggles below to avoid conflicts.",
            RECT {
                left: warn_r.left + 9,
                top: warn_r.top + 6,
                right: warn_r.right - 9,
                bottom: warn_r.bottom - 4,
            },
            C_AMBER_TEXT,
            (DT_LEFT | DT_WORDBREAK).0,
        );
    }

    // --- 2c. Custom Combo Panel ---
    if let Some(cp) = &layout.combo_panel {
        let panel_border = if st.recording_combo { C_AMBER } else { C_BORDER };
        draw_rounded_box(hdc, cp.panel, 9, C_CARD_SUB, panel_border);

        let pill_border = if st.recording_combo { C_AMBER } else { C_BORDER };
        draw_rounded_box(hdc, cp.combo_pill, 6, C_BG, pill_border);
        let pill_text = if st.recording_combo {
            if st.recording_live_mask == 0 {
                "Press buttons...".to_string()
            } else {
                format_button_mask(st.recording_live_mask)
            }
        } else {
            format_button_mask(st.config.combo_mask)
        };
        let pill_color = if st.recording_combo {
            C_AMBER_TEXT
        } else {
            C_GREEN_BRIGHT
        };
        SelectObject(hdc, font_sub);
        draw_text(
            hdc,
            &pill_text,
            RECT {
                left: cp.combo_pill.left + 8,
                top: cp.combo_pill.top,
                right: cp.combo_pill.right - 8,
                bottom: cp.combo_pill.bottom,
            },
            pill_color,
            (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
        );

        let rec_bg = if st.recording_combo {
            if data.hover == HitId::RecordCombo {
                C_RED_HOVER
            } else {
                C_RED_BG
            }
        } else if data.hover == HitId::RecordCombo {
            C_CARD_HOVER
        } else {
            C_CARD
        };
        draw_rounded_box(hdc, cp.btn_record, 6, rec_bg, C_BORDER);
        draw_text(
            hdc,
            if st.recording_combo { "Cancel" } else { "Record" },
            cp.btn_record,
            C_TEXT,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );

        draw_text(
            hdc,
            "Hold duration",
            cp.dur_label,
            C_MUTED,
            (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
        );

        let minus_bg = if data.hover == HitId::ComboDurationMinus {
            C_CARD_HOVER
        } else {
            C_CARD
        };
        draw_rounded_box(hdc, cp.btn_minus, 5, minus_bg, C_BORDER);
        draw_text(hdc, "-", cp.btn_minus, C_TEXT, (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0);

        let dur_txt = format_hold_ms(st.config.combo_hold_ms);
        draw_text(hdc, &dur_txt, cp.dur_value, C_TEXT, (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0);

        let plus_bg = if data.hover == HitId::ComboDurationPlus {
            C_CARD_HOVER
        } else {
            C_CARD
        };
        draw_rounded_box(hdc, cp.btn_plus, 5, plus_bg, C_BORDER);
        draw_text(hdc, "+", cp.btn_plus, C_TEXT, (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0);
    }

    // --- 3. Section: SETTINGS + Top-Right Uninstall Button ---
    SelectObject(hdc, font_section);
    draw_text(
        hdc,
        "SETTINGS",
        layout.sec_settings,
        C_MUTED,
        (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
    );

    {
        let r = layout.btn_uninstall;
        let hovered = data.hover == HitId::Uninstall;
        if hovered {
            let danger_hover = rgb(58, 28, 32);
            draw_rounded_box(hdc, r, 6, danger_hover, rgb(120, 46, 52));
        }
        let icon_col = if hovered {
            rgb(248, 113, 113)
        } else {
            rgb(239, 68, 68)
        };
        let text_col = if hovered {
            rgb(252, 165, 165)
        } else {
            rgb(248, 113, 113)
        };
        draw_trash_icon(hdc, r.left + 6, (r.top + r.bottom) / 2 - 6, icon_col);
        SelectObject(hdc, font_sub);
        draw_text(
            hdc,
            "Uninstall",
            RECT {
                left: r.left + 22,
                top: r.top,
                right: r.right - 4,
                bottom: r.bottom,
            },
            text_col,
            (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
        );
    }

    draw_rounded_box(hdc, layout.settings_card, 10, C_CARD, C_BORDER);

    let rows: [(HitId, RECT, &str, bool); 5] = [
        (
            HitId::ClickIconOff,
            layout.row_click_icon_off,
            "Click taskbar icon to power off",
            st.config.click_icon_to_power_off,
        ),
        (HitId::Haptic, layout.row_haptic, "Vibration feedback", st.config.haptic),
        (
            HitId::GameBarGuide,
            layout.row_gamebar,
            "Disable Game Bar Guide button",
            st.gamebar_guide_disabled,
        ),
        (
            HitId::SteamGuide,
            layout.row_steam,
            "Disable Steam Guide (restarts Steam)",
            st.steam_guide_disabled,
        ),
        (HitId::Autostart, layout.row_autostart, "Start with Windows", st.autostart),
    ];

    SelectObject(hdc, font_title);
    for (idx, (id, r, label, on)) in rows.iter().enumerate() {
        if data.hover == *id {
            let hr = RECT {
                left: r.left + 2,
                top: r.top + 1,
                right: r.right - 2,
                bottom: r.bottom - 1,
            };
            draw_rounded_box(hdc, hr, 7, C_CARD_HOVER, C_CARD_HOVER);
        }
        if idx > 0 {
            draw_hline(hdc, r.left + 12, r.right - 12, r.top, C_DIVIDER);
        }
        draw_text(
            hdc,
            label,
            RECT {
                left: r.left + 12,
                top: r.top,
                right: r.right - 52,
                bottom: r.bottom,
            },
            C_TEXT,
            (DT_LEFT | DT_VCENTER | DT_SINGLELINE).0,
        );
        draw_toggle(hdc, r.right - 44, (r.top + r.bottom) / 2 - 9, *on);
    }

    // --- 4. Bottom Action Button ---
    {
        let r = layout.btn_power_off;
        let enabled = st.connected && !st.busy && !st.recording_combo;
        let btn_bg = if !enabled {
            C_TOGGLE_OFF
        } else if data.hover == HitId::PowerOffNow {
            C_GREEN_HOVER
        } else {
            C_GREEN
        };
        draw_rounded_box(hdc, r, 9, btn_bg, btn_bg);
        SelectObject(hdc, font_btn);
        let label = if st.busy {
            "Powering Off..."
        } else if st.recording_combo {
            "Recording Combo..."
        } else if !st.connected {
            "Controller Not Connected"
        } else {
            "Power Off Controller Now"
        };
        let text_color = if enabled { C_WHITE } else { C_MUTED };
        draw_text(hdc, label, r, text_color, (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0);
    }

    // --- 5. Subtle Footer Attribution ---
    {
        SelectObject(hdc, font_sub);
        let credit_col = if data.hover == HitId::Icons8Credit {
            C_TEXT
        } else {
            C_GRAY_DOT
        };
        draw_text(
            hdc,
            "Icon by Icons8",
            layout.link_icons8,
            credit_col,
            (DT_CENTER | DT_VCENTER | DT_SINGLELINE).0,
        );
    }

    let _ = DeleteObject(font_section);
    let _ = DeleteObject(font_title);
    let _ = DeleteObject(font_sub);
    let _ = DeleteObject(font_btn);

    let _ = BitBlt(hdc_win, 0, 0, w, h, hdc, 0, 0, SRCCOPY);

    SelectObject(hdc, old_bmp);
    let _ = DeleteObject(bmp);
    let _ = DeleteDC(hdc);

    let _ = EndPaint(hwnd, &mut ps);
}
