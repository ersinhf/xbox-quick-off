#![windows_subsystem = "windows"]

mod config;
mod controller;
mod handles;
mod icon;
mod taskbar_widget;
mod ui;

use std::env;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos,
    GetMessageW, GetWindowLongPtrW, MessageBoxW, PostMessageW, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenu,
    TranslateMessage, GWLP_USERDATA, HICON, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_TOPMOST,
    MB_YESNO, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED, MSG, MSGFLT_ALLOW,
    SW_SHOWNORMAL, TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, WM_APP, WM_COMMAND, WM_DESTROY,
    WM_LBUTTONUP, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW,
};

use config::{
    ensure_start_menu_shortcut, format_button_mask, format_hold_ms, is_autostart_enabled,
    is_gamebar_guide_disabled, is_steam_guide_disabled, set_autostart, set_gamebar_guide_disabled,
    set_steam_guide_disabled, uninstall_traces, AppConfig, TriggerMode,
};
use controller::{to_wide, CfgMgr, TriggerDetector, XInput};
use taskbar_widget::{create_taskbar_widget, sync_taskbar_widget, TaskbarWidgetCallbacks};
use ui::{
    create_settings_window, refresh_settings_window, show_settings_window, toggle_settings_window,
    SharedState, UiCallbacks,
};

const WM_TRAY_MAIN: u32 = WM_APP + 1;
const WM_STATE_CHANGED: u32 = WM_APP + 2;
const WM_SHOW_CONTEXT_MENU: u32 = WM_APP + 3;
const WM_SHOW_SETTINGS: u32 = WM_APP + 4;
const WM_REQUEST_UNINSTALL: u32 = WM_APP + 5;

const ID_TRAY_MAIN: u32 = 1;
const IDM_POWER_OFF: usize = 1001;
const IDM_HOLD_GUIDE: usize = 1002;
const IDM_DOUBLE_TAP: usize = 1003;
const IDM_CUSTOM_COMBO: usize = 1004;
const IDM_TOGGLE_TASKBAR_ICON: usize = 1005;
const IDM_SETTINGS: usize = 1006;
const IDM_UNINSTALL: usize = 1007;
const IDM_EXIT: usize = 1008;

#[link(name = "shell32")]
extern "system" {
    fn IsUserAnAdmin() -> i32;
}

fn enable_gdi_scaled_dpi() {
    unsafe {
        if let Ok(user32) = LoadLibraryW(w!("user32.dll")) {
            if let Some(proc) =
                GetProcAddress(user32, windows::core::s!("SetProcessDpiAwarenessContext"))
            {
                let f: unsafe extern "system" fn(isize) -> i32 = std::mem::transmute(proc);
                // DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED = -5
                let _ = f(-5);
            }
        }
    }
}

fn enable_dark_menus() {
    unsafe {
        if let Ok(uxtheme) = LoadLibraryW(w!("uxtheme.dll")) {
            let p135 = GetProcAddress(uxtheme, windows::core::PCSTR(135usize as *const u8));
            if let Some(proc) = p135 {
                let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(proc);
                let _ = set_mode(1);
            }
            let p136 = GetProcAddress(uxtheme, windows::core::PCSTR(136usize as *const u8));
            if let Some(proc) = p136 {
                let flush: unsafe extern "system" fn() = std::mem::transmute(proc);
                flush();
            }
        }
    }
}

fn ensure_elevated() -> bool {
    let no_elevate = env::args().any(|a| a == "--no-elevate");
    if no_elevate || unsafe { IsUserAnAdmin() != 0 } {
        return true;
    }

    if let Ok(exe) = env::current_exe() {
        let exe_w = to_wide(&exe.to_string_lossy());
        let verb = to_wide("runas");
        let args: Vec<String> = env::args().skip(1).collect();
        let params_w = to_wide(&args.join(" "));
        unsafe {
            let res = ShellExecuteW(
                None,
                PCWSTR(verb.as_ptr()),
                PCWSTR(exe_w.as_ptr()),
                if args.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(params_w.as_ptr())
                },
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
            if res.0 as isize > 32 {
                return false;
            }
        }
    }
    false
}

struct TrayAppData {
    state: Arc<Mutex<SharedState>>,
    tray_hwnd: HWND,
    settings_hwnd: HWND,
    widget_hwnd: HWND,
    icon_connected: HICON,
    icon_disconnected: HICON,
    taskbar_created_msg: u32,
    running: Arc<AtomicBool>,
    manual_off_requested: Arc<AtomicBool>,
}

impl TrayAppData {
    fn current_icon(&self, connected: bool) -> HICON {
        if connected {
            self.icon_connected
        } else {
            self.icon_disconnected
        }
    }

    fn build_main_tooltip(st: &SharedState) -> String {
        let mode_lbl = st.config.trigger.short_label(&st.config);
        if st.busy {
            "Xbox Quick Off - Powering off...".to_string()
        } else if st.connected {
            if let Some(pct) = st.battery_pct {
                format!("Xbox Quick Off - Connected ({pct}%, {mode_lbl})")
            } else {
                format!("Xbox Quick Off - Connected ({mode_lbl})")
            }
        } else {
            format!("Xbox Quick Off - Waiting ({mode_lbl})")
        }
    }

    fn make_nid(&self, uid: u32, callback_msg: u32, icon: HICON, tip: &str) -> NOTIFYICONDATAW {
        let tip_w: Vec<u16> = tip.encode_utf16().take(127).collect();
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.tray_hwnd,
            uID: uid,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: callback_msg,
            hIcon: icon,
            ..Default::default()
        };
        for (dst, &src) in nid.szTip.iter_mut().zip(tip_w.iter()) {
            *dst = src;
        }
        nid
    }

    fn update_tray_icons(&self, force_add: bool) {
        let st = self.state.lock().unwrap().clone();

        // Main overflow icon (always present inside the "^" hidden icons menu)
        let main_tip = Self::build_main_tooltip(&st);
        let main_nid = self.make_nid(
            ID_TRAY_MAIN,
            WM_TRAY_MAIN,
            self.current_icon(st.connected),
            &main_tip,
        );
        unsafe {
            let _ = Shell_NotifyIconW(if force_add { NIM_ADD } else { NIM_MODIFY }, &main_nid);
        }

        // Sync left-of-chevron taskbar widget (visible ONLY when controller is ON)
        sync_taskbar_widget(self.widget_hwnd);
    }

    fn remove_tray_icons(&self) {
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.tray_hwnd,
            uID: ID_TRAY_MAIN,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }

    fn show_context_menu(&self) {
        let st = self.state.lock().unwrap().clone();
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };

            let status_label = if st.busy {
                "Status: Powering off...".to_string()
            } else if st.connected {
                if let Some(pct) = st.battery_pct {
                    format!("Xbox Controller: Connected ({pct}%)")
                } else {
                    "Xbox Controller: Connected".to_string()
                }
            } else {
                "Xbox Controller: Waiting".to_string()
            };
            let status_w = to_wide(&status_label);
            let _ = AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, PCWSTR(status_w.as_ptr()));
            let _ = AppendMenuW(
                menu,
                if st.busy || !st.connected {
                    MF_STRING | MF_GRAYED
                } else {
                    MF_STRING
                },
                IDM_POWER_OFF,
                w!("Power Off Controller Now"),
            );
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());

            let flag = |m: TriggerMode| {
                if st.config.trigger == m {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING | MF_UNCHECKED
                }
            };
            let hold_label = format!("Hold Guide ({})", format_hold_ms(st.config.guide_hold_ms));
            let hold_w = to_wide(&hold_label);
            let _ = AppendMenuW(
                menu,
                flag(TriggerMode::HoldGuide),
                IDM_HOLD_GUIDE,
                PCWSTR(hold_w.as_ptr()),
            );
            let _ = AppendMenuW(
                menu,
                flag(TriggerMode::DoubleTap),
                IDM_DOUBLE_TAP,
                w!("Double-tap Guide"),
            );
            let combo_label = format!(
                "Custom: {} ({})",
                format_button_mask(st.config.combo_mask),
                format_hold_ms(st.config.combo_hold_ms)
            );
            let combo_w = to_wide(&combo_label);
            let _ = AppendMenuW(
                menu,
                flag(TriggerMode::CustomCombo),
                IDM_CUSTOM_COMBO,
                PCWSTR(combo_w.as_ptr()),
            );

            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let toggle_icon_label = if st.config.show_taskbar_widget {
                w!("Hide taskbar icon")
            } else {
                w!("Show taskbar icon")
            };
            let _ = AppendMenuW(menu, MF_STRING, IDM_TOGGLE_TASKBAR_ICON, toggle_icon_label);
            let _ = AppendMenuW(menu, MF_STRING, IDM_SETTINGS, w!("Settings..."));
            let _ = AppendMenuW(menu, MF_STRING, IDM_UNINSTALL, w!("Uninstall..."));
            let _ = AppendMenuW(menu, MF_STRING, IDM_EXIT, w!("Exit"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(self.tray_hwnd);
            let _ = TrackPopupMenu(
                menu,
                TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
                pt.x,
                pt.y,
                0,
                self.tray_hwnd,
                None,
            );
            let _ = PostMessageW(self.tray_hwnd, 0, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let data_ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayAppData;

    if !data_ptr.is_null() {
        let data = &*data_ptr;

        if msg == data.taskbar_created_msg && data.taskbar_created_msg != 0 {
            data.update_tray_icons(true);
            return LRESULT(0);
        }

        match msg {
            WM_TRAY_MAIN => {
                let mouse_msg = (lparam.0 & 0xFFFF) as u32;
                match mouse_msg {
                    WM_LBUTTONUP => {
                        toggle_settings_window(data.settings_hwnd);
                    }
                    WM_RBUTTONUP => {
                        data.show_context_menu();
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_SHOW_CONTEXT_MENU => {
                data.show_context_menu();
                return LRESULT(0);
            }
            WM_SHOW_SETTINGS => {
                show_settings_window(data.settings_hwnd);
                return LRESULT(0);
            }
            WM_REQUEST_UNINSTALL => {
                prompt_and_uninstall(hwnd, data);
                return LRESULT(0);
            }
            WM_STATE_CHANGED => {
                data.update_tray_icons(false);
                refresh_settings_window(data.settings_hwnd);
                return LRESULT(0);
            }
            WM_COMMAND => {
                let id = wparam.0 & 0xFFFF;
                match id {
                    IDM_POWER_OFF => {
                        data.manual_off_requested.store(true, Ordering::SeqCst);
                    }
                    IDM_HOLD_GUIDE => set_trigger(data, TriggerMode::HoldGuide),
                    IDM_DOUBLE_TAP => set_trigger(data, TriggerMode::DoubleTap),
                    IDM_CUSTOM_COMBO => set_trigger(data, TriggerMode::CustomCombo),
                    IDM_TOGGLE_TASKBAR_ICON => {
                        {
                            let mut st = data.state.lock().unwrap();
                            st.config.show_taskbar_widget = !st.config.show_taskbar_widget;
                            st.config.save();
                        }
                        data.update_tray_icons(false);
                        refresh_settings_window(data.settings_hwnd);
                    }
                    IDM_SETTINGS => show_settings_window(data.settings_hwnd),
                    IDM_UNINSTALL => {
                        prompt_and_uninstall(hwnd, data);
                    }
                    IDM_EXIT => {
                        data.running.store(false, Ordering::SeqCst);
                        data.remove_tray_icons();
                        let _ = DestroyWindow(data.widget_hwnd);
                        let _ = DestroyWindow(data.settings_hwnd);
                        let _ = DestroyWindow(hwnd);
                        PostQuitMessage(0);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                data.running.store(false, Ordering::SeqCst);
                data.remove_tray_icons();
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
    }

    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn prompt_and_uninstall(tray_hwnd: HWND, data: &TrayAppData) {
    let answer = unsafe {
        MessageBoxW(
            data.settings_hwnd,
            w!("Remove Xbox Quick Off from Windows startup, Windows Search, and delete saved settings?\n\nYou can delete XboxQuickOff.exe afterwards."),
            w!("Uninstall Xbox Quick Off"),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_TOPMOST,
        )
    };
    if answer == IDYES {
        uninstall_traces();
        data.running.store(false, Ordering::SeqCst);
        data.remove_tray_icons();
        unsafe {
            let _ = DestroyWindow(data.widget_hwnd);
            let _ = DestroyWindow(data.settings_hwnd);
            let _ = DestroyWindow(tray_hwnd);
            PostQuitMessage(0);
        }
    }
}

fn set_trigger(data: &TrayAppData, mode: TriggerMode) {
    {
        let mut st = data.state.lock().unwrap();
        st.recording_combo = false;
        st.recording_live_mask = 0;
        st.config.trigger = mode;
        st.config.save();
    }
    data.update_tray_icons(false);
    refresh_settings_window(data.settings_hwnd);
}

fn notify_ui(tray_hwnd_raw: usize) {
    unsafe {
        let _ = PostMessageW(
            HWND(tray_hwnd_raw as *mut c_void),
            WM_STATE_CHANGED,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

fn spawn_worker(
    state: Arc<Mutex<SharedState>>,
    running: Arc<AtomicBool>,
    manual_off: Arc<AtomicBool>,
    tray_hwnd_raw: usize,
) {
    thread::spawn(move || {
        let mut xinput = XInput::load().ok();
        let cfgmgr = CfgMgr::load().ok();
        let mut detector = TriggerDetector::default();
        let mut last_connected: Option<bool> = None;
        let mut last_battery: Option<u8> = None;
        let mut last_trigger_mode: Option<TriggerMode> = None;
        let mut bt_connected_cache: Option<bool> = None;
        let mut bt_battery_cache: Option<u8> = None;
        let mut rec_peak_mask: u32 = 0;
        let mut rec_slot: u32 = 0;
        let mut tick: u32 = 0;

        while running.load(Ordering::Relaxed) {
            let (cfg, recording) = {
                let st = state.lock().unwrap();
                (st.config, st.recording_combo)
            };

            if last_trigger_mode != Some(cfg.trigger) {
                detector.reset();
                last_trigger_mode = Some(cfg.trigger);
            }

            if tick % 10 == 0 {
                let (c, b) = cfgmgr
                    .as_ref()
                    .map(|cm| cm.xbox_bt_status())
                    .unwrap_or((None, None));
                bt_connected_cache = c;
                bt_battery_cache = b;
            }
            tick = tick.wrapping_add(1);

            let (xinput_connected, raw_input) = match &xinput {
                Some(xi) => xi.poll(),
                None => (false, None),
            };

            let connected = bt_connected_cache.unwrap_or(xinput_connected);
            let battery_pct = if connected { bt_battery_cache } else { None };
            let active_input = if connected { raw_input } else { None };

            if last_connected != Some(connected) || last_battery != battery_pct {
                let conn_changed = last_connected != Some(connected);
                last_connected = Some(connected);
                last_battery = battery_pct;
                if !connected {
                    detector.reset();
                    rec_peak_mask = 0;
                }
                {
                    let mut st = state.lock().unwrap();
                    st.connected = connected;
                    st.battery_pct = battery_pct;
                    if !connected {
                        st.recording_combo = false;
                        st.recording_live_mask = 0;
                    } else if conn_changed {
                        st.status_note.clear();
                    }
                }
                notify_ui(tray_hwnd_raw);
            }

            // Interactive combo recording mode
            if recording {
                let (slot, buttons) = active_input.unwrap_or((0, 0));
                if buttons != 0 {
                    rec_slot = slot;
                    let new_peak = rec_peak_mask | buttons;
                    if new_peak != rec_peak_mask {
                        rec_peak_mask = new_peak;
                        {
                            let mut st = state.lock().unwrap();
                            st.recording_live_mask = rec_peak_mask;
                        }
                        notify_ui(tray_hwnd_raw);
                    }
                } else if rec_peak_mask != 0 {
                    // User released all buttons -> commit recorded combo!
                    let saved_mask = rec_peak_mask;
                    rec_peak_mask = 0;
                    {
                        let mut st = state.lock().unwrap();
                        st.config.combo_mask = saved_mask;
                        st.config.save();
                        st.recording_combo = false;
                        st.recording_live_mask = 0;
                        st.status_note.clear();
                    }
                    if cfg.haptic {
                        if let Some(xi) = &xinput {
                            xi.pulse_rumble(rec_slot, 80);
                        }
                    }
                    detector.reset();
                    notify_ui(tray_hwnd_raw);
                    thread::sleep(Duration::from_millis(300));
                }
                thread::sleep(Duration::from_millis(30));
                continue;
            } else {
                rec_peak_mask = 0;
            }

            let manual = manual_off.swap(false, Ordering::SeqCst);
            if manual && !connected {
                {
                    let mut st = state.lock().unwrap();
                    st.status_note = "Controller is already off".to_string();
                }
                notify_ui(tray_hwnd_raw);
                thread::sleep(Duration::from_millis(30));
                continue;
            }

            let triggered_slot = if manual {
                Some(0u32)
            } else {
                detector.update(active_input, &cfg)
            };

            if let Some(slot) = triggered_slot {
                {
                    let mut st = state.lock().unwrap();
                    st.busy = true;
                    st.status_note.clear();
                }
                notify_ui(tray_hwnd_raw);

                if !manual && cfg.haptic {
                    if let Some(xi) = &xinput {
                        xi.pulse_rumble(slot, 140);
                    }
                }

                // Release xinput1_4.dll before disabling the BT adapter so our own process
                // never holds an open HID handle that could veto PnP removal.
                drop(xinput.take());

                let res = match &cfgmgr {
                    Some(cm) => cm.power_off(Duration::from_millis(cfg.reenable_delay_ms)),
                    None => Err("Failed to load cfgmgr32.dll.".to_string()),
                };

                xinput = XInput::load().ok();

                let (c_now, b_now) = cfgmgr
                    .as_ref()
                    .map(|cm| cm.xbox_bt_status())
                    .unwrap_or((None, None));
                bt_connected_cache = c_now;
                bt_battery_cache = b_now;
                let now_connected = match &res {
                    Ok(()) => bt_connected_cache.unwrap_or(false),
                    Err(_) => bt_connected_cache.unwrap_or(connected),
                };
                let now_battery = if now_connected { bt_battery_cache } else { None };
                last_connected = Some(now_connected);
                last_battery = now_battery;

                let failed = res.is_err();
                {
                    let mut st = state.lock().unwrap();
                    st.busy = false;
                    st.connected = now_connected;
                    st.battery_pct = now_battery;
                    if let Err(e) = res {
                        st.status_note = e;
                    } else {
                        st.status_note.clear();
                    }
                }
                detector.reset();
                notify_ui(tray_hwnd_raw);
                if failed {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(tray_hwnd_raw as *mut c_void),
                            WM_SHOW_SETTINGS,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }

                thread::sleep(Duration::from_secs(2));
                tick = 0;
            }

            thread::sleep(Duration::from_millis(30));
        }
    });
}

fn main() {
    // Utility mode: write high-res multi-size ICO and exit immediately
    let args: Vec<String> = env::args().collect();
    if args.len() >= 3 && args[1] == "--write-ico" {
        let _ = icon::write_ico_file(std::path::Path::new(&args[2]), true);
        return;
    }

    enable_gdi_scaled_dpi();
    enable_dark_menus();

    // If an instance is already running, bring its Settings window to front immediately
    // with ZERO UAC prompt (works seamlessly when launching from Windows Search!).
    if let Ok(existing) = unsafe { FindWindowW(w!("XboxQuickOffTrayHiddenWnd"), None) } {
        if !existing.0.is_null() {
            unsafe {
                let _ = PostMessageW(existing, WM_SHOW_SETTINGS, WPARAM(0), LPARAM(0));
            }
            return;
        }
    }

    if !ensure_elevated() {
        return;
    }

    let _mutex = unsafe { CreateMutexW(None, false, w!("Local\\XboxQuickOff_SingleInstance")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if let Ok(existing) = unsafe { FindWindowW(w!("XboxQuickOffTrayHiddenWnd"), None) } {
            if !existing.0.is_null() {
                unsafe {
                    let _ = PostMessageW(existing, WM_SHOW_SETTINGS, WPARAM(0), LPARAM(0));
                }
            }
        }
        return;
    }

    // Keep portable exe folder clean: store HD icon in %APPDATA%\XboxQuickOff\XboxQuickOff.ico
    // and ensure the Start Menu / Windows Search shortcut points to this executable.
    if let Some(app_dir) = AppConfig::app_dir() {
        let _ = std::fs::create_dir_all(&app_dir);
        let ico_path = app_dir.join("XboxQuickOff.ico");
        let _ = icon::write_ico_file(&ico_path, true);
        thread::spawn(move || {
            ensure_start_menu_shortcut(&ico_path);
        });
    }

    let first_run = !AppConfig::exists();
    let cfg = AppConfig::load();
    if first_run {
        cfg.save();
    }
    let autostart = is_autostart_enabled();
    let gamebar_guide_disabled = is_gamebar_guide_disabled();
    let steam_guide_disabled = is_steam_guide_disabled();

    let state = Arc::new(Mutex::new(SharedState {
        config: cfg,
        connected: false,
        battery_pct: None,
        busy: false,
        autostart,
        gamebar_guide_disabled,
        steam_guide_disabled,
        recording_combo: false,
        recording_live_mask: 0,
        status_note: String::new(),
    }));

    let icon_connected = icon::create_tray_icon(true).unwrap_or_default();
    let icon_disconnected = icon::create_tray_icon(false).unwrap_or_default();

    let hinstance = match unsafe { GetModuleHandleW(None) } {
        Ok(h) => h,
        Err(_) => return,
    };

    let tray_class = w!("XboxQuickOffTrayHiddenWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: tray_class,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let tray_hwnd = match unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            tray_class,
            w!("XboxQuickOffTray"),
            Default::default(),
            0,
            0,
            0,
            0,
            None,
            None,
            hinstance,
            None,
        )
    } {
        Ok(h) => h,
        Err(_) => return,
    };

    let tray_hwnd_raw = tray_hwnd.0 as usize;
    let running = Arc::new(AtomicBool::new(true));
    let manual_off = Arc::new(AtomicBool::new(false));

    let state_cb_auto = Arc::clone(&state);
    let state_cb_gb = Arc::clone(&state);
    let state_cb_steam = Arc::clone(&state);
    let manual_cb = Arc::clone(&manual_off);

    let callbacks = UiCallbacks {
        on_config_changed: Box::new(move |_new_cfg| {
            notify_ui(tray_hwnd_raw);
        }),
        on_toggle_autostart: Box::new(move |enable| {
            let st_clone = Arc::clone(&state_cb_auto);
            thread::spawn(move || {
                let res = set_autostart(enable);
                {
                    let mut st = st_clone.lock().unwrap();
                    match res {
                        Ok(()) => {
                            st.autostart = enable;
                            st.status_note.clear();
                        }
                        Err(e) => {
                            st.status_note = if e.is_empty() {
                                "Failed to update startup task".to_string()
                            } else {
                                e
                            };
                        }
                    }
                }
                notify_ui(tray_hwnd_raw);
            });
        }),
        on_toggle_gamebar_guide: Box::new(move |disable| {
            let res = set_gamebar_guide_disabled(disable);
            {
                let mut st = state_cb_gb.lock().unwrap();
                match res {
                    Ok(()) => {
                        st.gamebar_guide_disabled = disable;
                        st.status_note.clear();
                    }
                    Err(e) => {
                        st.status_note = e;
                    }
                }
            }
            notify_ui(tray_hwnd_raw);
        }),
        on_toggle_steam_guide: Box::new(move |disable| {
            let st_clone = Arc::clone(&state_cb_steam);
            {
                let mut st = st_clone.lock().unwrap();
                st.status_note = "Updating Steam settings...".to_string();
            }
            notify_ui(tray_hwnd_raw);
            thread::spawn(move || {
                let res = set_steam_guide_disabled(disable);
                {
                    let mut st = st_clone.lock().unwrap();
                    match res {
                        Ok(()) => {
                            st.steam_guide_disabled = disable;
                            st.status_note.clear();
                        }
                        Err(e) => {
                            st.status_note = e;
                        }
                    }
                }
                notify_ui(tray_hwnd_raw);
            });
        }),
        on_power_off_now: Box::new(move || {
            manual_cb.store(true, Ordering::SeqCst);
        }),
        on_uninstall: Box::new(move || unsafe {
            let _ = PostMessageW(
                HWND(tray_hwnd_raw as *mut c_void),
                WM_REQUEST_UNINSTALL,
                WPARAM(0),
                LPARAM(0),
            );
        }),
    };

    let settings_hwnd =
        match create_settings_window(Arc::clone(&state), callbacks, Some(icon_connected)) {
            Some(h) => h,
            None => return,
        };

    let settings_hwnd_raw = settings_hwnd.0 as usize;
    let state_w_left = Arc::clone(&state);
    let manual_w_left = Arc::clone(&manual_off);

    let widget_callbacks = TaskbarWidgetCallbacks {
        on_left_click: Box::new(move || {
            let (click_off, can_off) = {
                let st = state_w_left.lock().unwrap();
                (
                    st.config.click_icon_to_power_off,
                    st.connected && !st.busy && !st.recording_combo,
                )
            };
            if click_off && can_off {
                manual_w_left.store(true, Ordering::SeqCst);
            } else {
                toggle_settings_window(HWND(settings_hwnd_raw as *mut c_void));
            }
        }),
        on_right_click: Box::new(move || unsafe {
            let _ = PostMessageW(
                HWND(tray_hwnd_raw as *mut c_void),
                WM_SHOW_CONTEXT_MENU,
                WPARAM(0),
                LPARAM(0),
            );
        }),
    };

    let widget_hwnd =
        create_taskbar_widget(Arc::clone(&state), widget_callbacks).unwrap_or_default();

    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    let app_data = Box::new(TrayAppData {
        state: Arc::clone(&state),
        tray_hwnd,
        settings_hwnd,
        widget_hwnd,
        icon_connected,
        icon_disconnected,
        taskbar_created_msg,
        running: Arc::clone(&running),
        manual_off_requested: Arc::clone(&manual_off),
    });

    let app_data_ptr = Box::into_raw(app_data);
    unsafe {
        // Allow non-elevated launches (e.g. from Windows Search) to wake this elevated instance's Settings window
        let _ = ChangeWindowMessageFilterEx(tray_hwnd, WM_SHOW_SETTINGS, MSGFLT_ALLOW, None);
        SetWindowLongPtrW(tray_hwnd, GWLP_USERDATA, app_data_ptr as isize);
        (*app_data_ptr).update_tray_icons(true);
    }

    // Open Settings automatically on first launch or when launched with --show (e.g. Windows Search)
    if first_run || env::args().any(|a| a == "--show") {
        show_settings_window(settings_hwnd);
    }

    spawn_worker(
        Arc::clone(&state),
        Arc::clone(&running),
        Arc::clone(&manual_off),
        tray_hwnd_raw,
    );

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let data = Box::from_raw(app_data_ptr);
        data.remove_tray_icons();
        if !data.icon_connected.is_invalid() {
            let _ = DestroyIcon(data.icon_connected);
        }
        if !data.icon_disconnected.is_invalid() {
            let _ = DestroyIcon(data.icon_disconnected);
        }
    }
}
