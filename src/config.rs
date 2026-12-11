use std::env;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, SystemTime};

use windows::core::w;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const TASK_NAME: &str = "XboxQuickOff";

// Bitmask constants matching XInput wButtons (bits 0..15) + LT/RT (bits 16..17)
pub const BTN_DPAD_UP: u32 = 0x0001;
pub const BTN_DPAD_DOWN: u32 = 0x0002;
pub const BTN_DPAD_LEFT: u32 = 0x0004;
pub const BTN_DPAD_RIGHT: u32 = 0x0008;
pub const BTN_MENU: u32 = 0x0010; // XINPUT_GAMEPAD_START
pub const BTN_VIEW: u32 = 0x0020; // XINPUT_GAMEPAD_BACK
pub const BTN_LS: u32 = 0x0040;
pub const BTN_RS: u32 = 0x0080;
pub const BTN_LB: u32 = 0x0100;
pub const BTN_RB: u32 = 0x0200;
pub const BTN_GUIDE: u32 = 0x0400;
pub const BTN_A: u32 = 0x1000;
pub const BTN_B: u32 = 0x2000;
pub const BTN_X: u32 = 0x4000;
pub const BTN_Y: u32 = 0x8000;
pub const BTN_LT: u32 = 0x0001_0000;
pub const BTN_RT: u32 = 0x0002_0000;

pub const DEFAULT_COMBO_MASK: u32 = BTN_VIEW | BTN_MENU;

pub fn format_button_mask(mask: u32) -> String {
    if mask == 0 {
        return "Not set".to_string();
    }
    let table: [(u32, &str); 17] = [
        (BTN_LB, "LB"),
        (BTN_RB, "RB"),
        (BTN_LT, "LT"),
        (BTN_RT, "RT"),
        (BTN_VIEW, "View"),
        (BTN_MENU, "Menu"),
        (BTN_GUIDE, "Guide"),
        (BTN_LS, "LS"),
        (BTN_RS, "RS"),
        (BTN_A, "A"),
        (BTN_B, "B"),
        (BTN_X, "X"),
        (BTN_Y, "Y"),
        (BTN_DPAD_UP, "↑"),
        (BTN_DPAD_DOWN, "↓"),
        (BTN_DPAD_LEFT, "←"),
        (BTN_DPAD_RIGHT, "→"),
    ];
    let mut parts = Vec::new();
    for (bit, name) in table {
        if (mask & bit) != 0 {
            parts.push(name);
        }
    }
    if parts.is_empty() {
        format!("0x{mask:X}")
    } else {
        parts.join(" + ")
    }
}

pub fn format_hold_ms(ms: u64) -> String {
    if ms == 0 {
        "Instant".to_string()
    } else if ms % 1000 == 0 {
        format!("{}s", ms / 1000)
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TriggerMode {
    HoldGuide,
    DoubleTap,
    CustomCombo,
}

impl TriggerMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TriggerMode::HoldGuide => "hold_guide",
            TriggerMode::DoubleTap => "double_tap",
            TriggerMode::CustomCombo => "combo",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s.trim() {
            "double_tap" => TriggerMode::DoubleTap,
            "combo" => TriggerMode::CustomCombo,
            _ => TriggerMode::HoldGuide,
        }
    }

    pub fn short_label(self, cfg: &AppConfig) -> String {
        match self {
            TriggerMode::HoldGuide => format!("Hold Guide {}", format_hold_ms(cfg.guide_hold_ms)),
            TriggerMode::DoubleTap => "Double-tap Guide".to_string(),
            TriggerMode::CustomCombo => format!(
                "{} ({})",
                format_button_mask(cfg.combo_mask),
                format_hold_ms(cfg.combo_hold_ms)
            ),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AppConfig {
    pub trigger: TriggerMode,
    pub guide_hold_ms: u64,
    pub combo_mask: u32,
    pub combo_hold_ms: u64,
    pub haptic: bool,
    pub click_icon_to_power_off: bool,
    pub show_taskbar_widget: bool,
    pub bt_notice_dismissed: bool,
    pub reenable_delay_ms: u64,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            trigger: TriggerMode::HoldGuide,
            guide_hold_ms: 3000,
            combo_mask: DEFAULT_COMBO_MASK,
            combo_hold_ms: 2000,
            haptic: true,
            click_icon_to_power_off: false,
            show_taskbar_widget: true,
            bt_notice_dismissed: false,
            reenable_delay_ms: 3000,
        }
    }
}

impl AppConfig {
    pub fn app_dir() -> Option<PathBuf> {
        let appdata = env::var_os("APPDATA")?;
        Some(PathBuf::from(appdata).join("XboxQuickOff"))
    }

    fn config_path() -> Option<PathBuf> {
        Some(Self::app_dir()?.join("config.ini"))
    }

    pub fn exists() -> bool {
        Self::config_path().map(|p| p.is_file()).unwrap_or(false)
    }

    pub fn load() -> Self {
        let mut cfg = Self::default();
        let Some(path) = Self::config_path() else {
            return cfg;
        };
        let Ok(text) = fs::read_to_string(path) else {
            return cfg;
        };
        let mut has_explicit_guide_hold = false;
        let mut legacy_trigger: Option<String> = None;

        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "trigger" => {
                    legacy_trigger = Some(v.trim().to_string());
                    cfg.trigger = TriggerMode::from_str(v);
                }
                "guide_hold_ms" => {
                    if let Ok(ms) = v.trim().parse::<u64>() {
                        if (1000..=10_000).contains(&ms) {
                            cfg.guide_hold_ms = ms;
                            has_explicit_guide_hold = true;
                        }
                    }
                }
                "combo_mask" => {
                    if let Ok(m) = v.trim().parse::<u32>() {
                        if m != 0 {
                            cfg.combo_mask = m;
                        }
                    }
                }
                "combo_hold_ms" => {
                    if let Ok(ms) = v.trim().parse::<u64>() {
                        if ms <= 15_000 {
                            cfg.combo_hold_ms = ms;
                        }
                    }
                }
                "haptic" => cfg.haptic = v.trim() != "false" && v.trim() != "0",
                "click_icon_to_power_off" => {
                    cfg.click_icon_to_power_off = v.trim() == "true" || v.trim() == "1";
                }
                "show_taskbar_widget" => {
                    cfg.show_taskbar_widget = v.trim() != "false" && v.trim() != "0";
                }
                "bt_notice_dismissed" => {
                    cfg.bt_notice_dismissed = v.trim() == "true" || v.trim() == "1";
                }
                "reenable_delay_ms" => {
                    if let Ok(ms) = v.trim().parse::<u64>() {
                        if (500..=60_000).contains(&ms) {
                            cfg.reenable_delay_ms = ms;
                        }
                    }
                }
                _ => {}
            }
        }

        // Backward compatibility with legacy hold5 setting
        if !has_explicit_guide_hold && legacy_trigger.as_deref() == Some("hold5") {
            cfg.guide_hold_ms = 5000;
        }

        cfg
    }

    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let body = format!(
            "trigger={}\nguide_hold_ms={}\ncombo_mask={}\ncombo_hold_ms={}\nhaptic={}\nclick_icon_to_power_off={}\nshow_taskbar_widget={}\nbt_notice_dismissed={}\nreenable_delay_ms={}\n",
            self.trigger.as_str(),
            self.guide_hold_ms,
            self.combo_mask,
            self.combo_hold_ms,
            self.haptic,
            self.click_icon_to_power_off,
            self.show_taskbar_widget,
            self.bt_notice_dismissed,
            self.reenable_delay_ms,
        );
        let _ = fs::write(path, body);
    }
}

/// Reads `HKCU\Software\Microsoft\GameBar\UseNexusForGameBarEnabled`.
/// Returns `true` when Game Bar is DISABLED on the Xbox Guide button (value == 0).
pub fn is_gamebar_guide_disabled() -> bool {
    let mut val: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let res = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\GameBar"),
            w!("UseNexusForGameBarEnabled"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    res.is_ok() && val == 0
}

/// Sets `HKCU\Software\Microsoft\GameBar\UseNexusForGameBarEnabled` to 0 (disabled) or 1 (enabled).
pub fn set_gamebar_guide_disabled(disable: bool) -> Result<(), String> {
    let mut hkey = HKEY::default();
    let res = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\GameBar"),
            0,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
    };
    if res.is_err() {
        return Err("Failed to open Game Bar registry key.".to_string());
    }
    let val: u32 = if disable { 0 } else { 1 };
    let bytes = val.to_le_bytes();
    let set_res = unsafe {
        RegSetValueExW(
            hkey,
            w!("UseNexusForGameBarEnabled"),
            0,
            REG_DWORD,
            Some(&bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(hkey);
    }
    if set_res.is_err() {
        return Err("Failed to save Game Bar setting.".to_string());
    }
    Ok(())
}

// --- Steam Guide Button & Chord Settings (userdata/*/config/localconfig.vdf) ---

fn reg_get_steam_string(value_name: windows::core::PCWSTR) -> Option<String> {
    let mut buf = [0u16; 512];
    let mut bytes = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            value_name,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..end]);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn steam_running_app_id() -> u32 {
    let mut val: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    let ok = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Valve\\Steam"),
            w!("RunningAppID"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut val as *mut u32 as *mut _),
            Some(&mut size),
        )
        .is_ok()
    };
    if ok { val } else { 0 }
}

fn find_steam_path() -> Option<PathBuf> {
    if let Some(p) = reg_get_steam_string(w!("SteamPath")) {
        let pb = PathBuf::from(p.replace('/', "\\"));
        if pb.exists() {
            return Some(pb);
        }
    }
    let fallback = PathBuf::from(r"C:\Program Files (x86)\Steam");
    if fallback.exists() {
        Some(fallback)
    } else {
        None
    }
}

fn find_steam_localconfigs(steam_path: &Path) -> Vec<PathBuf> {
    let userdata = steam_path.join("userdata");
    let Ok(entries) = fs::read_dir(userdata) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path().join("config").join("localconfig.vdf");
        if p.is_file() {
            files.push(p);
        }
    }
    files.sort_by_key(|p| {
        std::cmp::Reverse(
            fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH),
        )
    });
    files
}

fn extract_vdf_value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let quoted_key = format!("\"{key}\"");
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix(&quoted_key) {
            let rest = rest.trim_start();
            if let Some(after_open) = rest.strip_prefix('"') {
                if let Some(end_idx) = after_open.find('"') {
                    return Some(&after_open[..end_idx]);
                }
            }
        }
    }
    None
}

pub fn patch_steam_localconfig_vdf(text: &str, disable: bool) -> String {
    let val = if disable { "0" } else { "1" };
    let line_ending = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let keys = ["Controller_CheckGuideButton", "SteamController_Enable_Chord"];
    let mut found = [false; 2];

    let mut lines: Vec<String> = text.lines().map(|l| l.to_string()).collect();

    for line in &mut lines {
        let matched_idx = {
            let trimmed = line.trim();
            keys.iter()
                .position(|key| trimmed.starts_with(&format!("\"{key}\"")))
        };
        if let Some(idx) = matched_idx {
            let key = keys[idx];
            let indent: String = line.chars().take_while(|c| *c == '\t' || *c == ' ').collect();
            *line = format!("{indent}\"{key}\"\t\t\"{val}\"");
            found[idx] = true;
        }
    }

    if found.iter().any(|&f| !f) {
        if let Some(last_brace_idx) = lines.iter().rposition(|l| l.trim() == "}") {
            let mut to_insert = Vec::new();
            for (idx, key) in keys.iter().enumerate() {
                if !found[idx] {
                    to_insert.push(format!("\t\"{key}\"\t\t\"{val}\""));
                }
            }
            for (offset, new_line) in to_insert.into_iter().enumerate() {
                lines.insert(last_brace_idx + offset, new_line);
            }
        }
    }

    let mut out = lines.join(line_ending);
    if text.ends_with('\n') {
        out.push_str(line_ending);
    }
    out
}

/// Returns `true` if Steam's active account has BOTH "Guide button focuses Steam"
/// and "Enable guide button chords" disabled (`"0"`).
pub fn is_steam_guide_disabled() -> bool {
    let Some(steam_path) = find_steam_path() else {
        return false;
    };
    let configs = find_steam_localconfigs(&steam_path);
    let Some(active) = configs.first() else {
        return false;
    };
    let Ok(text) = fs::read_to_string(active) else {
        return false;
    };
    let focus = extract_vdf_value(&text, "Controller_CheckGuideButton");
    let chord = extract_vdf_value(&text, "SteamController_Enable_Chord");
    focus == Some("0") && chord == Some("0")
}

fn is_steam_process_running() -> bool {
    Command::new("tasklist.exe")
        .args(["/FI", "IMAGENAME eq steam.exe", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .to_ascii_lowercase()
                .contains("steam.exe")
        })
        .unwrap_or(false)
}

/// Disables or re-enables Steam's "Guide button focuses Steam" and "Enable guide button chords".
/// If Steam is running (and no game is active), cleanly restarts Steam in silent tray mode so the
/// updated `localconfig.vdf` takes effect immediately and is not overwritten by Steam on exit.
pub fn set_steam_guide_disabled(disable: bool) -> Result<(), String> {
    let steam_path = find_steam_path().ok_or_else(|| "Steam installation not found.".to_string())?;
    let steam_exe = reg_get_steam_string(w!("SteamExe"))
        .map(|s| PathBuf::from(s.replace('/', "\\")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| steam_path.join("steam.exe"));

    if steam_running_app_id() != 0 {
        return Err("Close your active Steam game first.".to_string());
    }

    let was_running = is_steam_process_running();
    if was_running && steam_exe.is_file() {
        let _ = Command::new(&steam_exe)
            .arg("-shutdown")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();

        let mut exited = false;
        for _ in 0..32 {
            thread::sleep(Duration::from_millis(250));
            if !is_steam_process_running() {
                exited = true;
                break;
            }
        }
        if !exited {
            return Err("Steam did not close; close it manually.".to_string());
        }
        thread::sleep(Duration::from_millis(300));
    }

    let configs = find_steam_localconfigs(&steam_path);
    if configs.is_empty() {
        return Err("Steam user config not found.".to_string());
    }

    for cfg_path in &configs {
        let text = fs::read_to_string(cfg_path)
            .map_err(|e| format!("Failed to read localconfig.vdf: {e}"))?;
        let patched = patch_steam_localconfig_vdf(&text, disable);
        fs::write(cfg_path, patched)
            .map_err(|e| format!("Failed to write localconfig.vdf: {e}"))?;
    }

    if was_running && steam_exe.is_file() {
        let _ = Command::new(&steam_exe)
            .arg("-silent")
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }

    Ok(())
}

/// Creates or updates the Start Menu / Windows Search shortcut (`Xbox Quick Off.lnk`)
/// pointing to the running executable with our HD `.ico` file stored in `%APPDATA%\XboxQuickOff`.
pub fn ensure_start_menu_shortcut(ico_path: &Path) {
    let Ok(exe) = env::current_exe() else {
        return;
    };
    let Some(appdata) = env::var_os("APPDATA") else {
        return;
    };
    let lnk_path = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Windows")
        .join("Start Menu")
        .join("Programs")
        .join("Xbox Quick Off.lnk");

    let exe_s = exe.to_string_lossy().replace('\'', "''");
    let dir_s = exe
        .parent()
        .map(|p| p.to_string_lossy().replace('\'', "''"))
        .unwrap_or_default();
    let ico_s = ico_path.to_string_lossy().replace('\'', "''");
    let lnk_s = lnk_path.to_string_lossy().replace('\'', "''");

    let ps = format!(
        "$w = New-Object -ComObject WScript.Shell; \
         $s = $w.CreateShortcut('{lnk_s}'); \
         $s.TargetPath = '{exe_s}'; \
         $s.Arguments = '--show'; \
         $s.WorkingDirectory = '{dir_s}'; \
         $s.Description = 'Quickly power off a Bluetooth Xbox Wireless Controller'; \
         $s.IconLocation = '{ico_s},0'; \
         $s.Save()"
    );

    let _ = Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

/// Removes all Windows traces created by Xbox Quick Off:
/// 1. Scheduled Task (`XboxQuickOff`)
/// 2. Start Menu / Windows Search shortcut (`Xbox Quick Off.lnk`)
/// 3. Config & icon directory (`%APPDATA%\XboxQuickOff`)
pub fn uninstall_traces() {
    let _ = set_autostart(false);

    if let Some(appdata) = env::var_os("APPDATA") {
        let lnk_path = PathBuf::from(&appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Start Menu")
            .join("Programs")
            .join("Xbox Quick Off.lnk");
        let _ = fs::remove_file(lnk_path);
    }

    if let Some(app_dir) = AppConfig::app_dir() {
        let _ = fs::remove_dir_all(app_dir);
    }
}

pub fn is_autostart_enabled() -> bool {
    Command::new("schtasks.exe")
        .args(["/Query", "/TN", TASK_NAME])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

pub fn set_autostart(enable: bool) -> Result<(), String> {
    if enable {
        let exe = env::current_exe().map_err(|e| format!("Could not resolve exe path: {e}"))?;
        let exe_str = exe.to_string_lossy().replace('\'', "''");
        let ps = format!(
            "$a = New-ScheduledTaskAction -Execute '{exe_str}'; \
             $t = New-ScheduledTaskTrigger -AtLogOn; \
             $p = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest; \
             $s = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1); \
             Register-ScheduledTask -TaskName '{TASK_NAME}' -Action $a -Trigger $t -Principal $p -Settings $s -Force | Out-Null"
        );
        let out = Command::new("powershell.exe")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to launch PowerShell: {e}"))?;
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
    } else {
        let out = Command::new("schtasks.exe")
            .args(["/Delete", "/TN", TASK_NAME, "/F"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("Failed to launch schtasks: {e}"))?;
        if !out.status.success() && is_autostart_enabled() {
            return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_existing_and_missing_steam_vdf_keys() {
        let sample_existing = "\"UserLocalConfigStore\"\n{\n\t\"Controller_CheckGuideButton\"\t\t\"1\"\n\t\"SteamController_Enable_Chord\"\t\t\"1\"\n}\n";
        let disabled = patch_steam_localconfig_vdf(sample_existing, true);
        assert_eq!(extract_vdf_value(&disabled, "Controller_CheckGuideButton"), Some("0"));
        assert_eq!(extract_vdf_value(&disabled, "SteamController_Enable_Chord"), Some("0"));

        let sample_missing = "\"UserLocalConfigStore\"\r\n{\r\n\t\"ControllerTypesUsed\"\t\t\"controller_xboxone,\"\r\n}\r\n";
        let inserted = patch_steam_localconfig_vdf(sample_missing, true);
        assert_eq!(extract_vdf_value(&inserted, "Controller_CheckGuideButton"), Some("0"));
        assert_eq!(extract_vdf_value(&inserted, "SteamController_Enable_Chord"), Some("0"));
        assert!(inserted.contains("\r\n}\r\n"));
    }
}
