use std::ffi::c_void;
use std::ptr;
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{AppConfig, TriggerMode, BTN_GUIDE, BTN_LT, BTN_RT};

type HModule = *mut c_void;
type FarProc = *const c_void;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> HModule;
    fn GetProcAddress(h_module: HModule, lp_proc_name: *const u8) -> FarProc;
    fn FreeLibrary(h_lib_module: HModule) -> i32;
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

// --- XInput ---

const ERROR_SUCCESS: u32 = 0;
const TRIGGER_THRESHOLD: u8 = 140;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputGamepad {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputState {
    dw_packet_number: u32,
    gamepad: XInputGamepad,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct XInputVibration {
    w_left_motor_speed: u16,
    w_right_motor_speed: u16,
}

type XInputGetStateExFn = unsafe extern "system" fn(u32, *mut XInputState) -> u32;
type XInputSetStateFn = unsafe extern "system" fn(u32, *const XInputVibration) -> u32;

pub struct XInput {
    module: HModule,
    get_state_ex: XInputGetStateExFn,
    set_state: Option<XInputSetStateFn>,
}

unsafe impl Send for XInput {}

impl XInput {
    pub fn load() -> Result<Self, String> {
        for dll in ["xinput1_4.dll", "xinput1_3.dll"] {
            let wide = to_wide(dll);
            let module = unsafe { LoadLibraryW(wide.as_ptr()) };
            if !module.is_null() {
                let proc = unsafe { GetProcAddress(module, 100usize as *const u8) };
                if !proc.is_null() {
                    let get_state_ex: XInputGetStateExFn = unsafe { std::mem::transmute(proc) };
                    let set_proc = unsafe { GetProcAddress(module, b"XInputSetState\0".as_ptr()) };
                    let set_state = if !set_proc.is_null() {
                        Some(unsafe { std::mem::transmute::<FarProc, XInputSetStateFn>(set_proc) })
                    } else {
                        None
                    };
                    return Ok(Self {
                        module,
                        get_state_ex,
                        set_state,
                    });
                }
                unsafe { FreeLibrary(module) };
            }
        }
        Err("Failed to load xinput1_4.dll.".to_string())
    }

    /// Returns `(any_connected, active_slot_and_buttons_mask)`.
    /// Buttons mask combines `w_buttons` (bits 0..15) with `BTN_LT` and `BTN_RT`.
    pub fn poll(&self) -> (bool, Option<(u32, u32)>) {
        let mut connected = false;
        let mut first_slot: Option<(u32, u32)> = None;
        let mut active: Option<(u32, u32)> = None;
        for slot in 0..4u32 {
            let mut state = XInputState::default();
            let res = unsafe { (self.get_state_ex)(slot, &mut state) };
            if res == ERROR_SUCCESS {
                connected = true;
                let mut mask = state.gamepad.w_buttons as u32;
                if state.gamepad.b_left_trigger >= TRIGGER_THRESHOLD {
                    mask |= BTN_LT;
                }
                if state.gamepad.b_right_trigger >= TRIGGER_THRESHOLD {
                    mask |= BTN_RT;
                }
                if first_slot.is_none() {
                    first_slot = Some((slot, mask));
                }
                if active.is_none() && mask != 0 {
                    active = Some((slot, mask));
                }
            }
        }
        (connected, active.or(first_slot))
    }

    pub fn pulse_rumble(&self, slot: u32, duration_ms: u64) {
        if let Some(set_state) = self.set_state {
            let on = XInputVibration {
                w_left_motor_speed: 24_000,
                w_right_motor_speed: 24_000,
            };
            let off = XInputVibration::default();
            unsafe {
                let _ = set_state(slot, &on);
            }
            thread::sleep(Duration::from_millis(duration_ms));
            unsafe {
                let _ = set_state(slot, &off);
            }
        }
    }
}

impl Drop for XInput {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe { FreeLibrary(self.module) };
        }
    }
}

// --- Configuration Manager (cfgmgr32.dll) ---

const CR_SUCCESS: u32 = 0x0000_0000;
const CR_ACCESS_DENIED: u32 = 0x0000_0033;
const CM_GETIDLIST_FILTER_ENUMERATOR: u32 = 0x0000_0001;
const CM_GETIDLIST_FILTER_PRESENT: u32 = 0x0000_0100;
const CM_LOCATE_DEVNODE_NORMAL: u32 = 0x0000_0000;
const CM_DRP_DEVICEDESC: u32 = 0x0000_0001;
const CM_DRP_FRIENDLYNAME: u32 = 0x0000_000D;
const CM_DRP_PHYSICAL_DEVICE_OBJECT_NAME: u32 = 0x0000_000F;
const CM_DISABLE_UI_NOT_OK: u32 = 0x0000_0004;
const DEVPROP_TYPE_BYTE: u32 = 0x0000_0003;
const DEVPROP_TYPE_BOOLEAN: u32 = 0x0000_0011;

#[repr(C)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

#[repr(C)]
struct DevPropKey {
    fmtid: Guid,
    pid: u32,
}

// DEVPKEY_Device_IsConnected = {83DA6326-97A6-4088-9453-A1923F573B29}, 15
const DEVPKEY_DEVICE_IS_CONNECTED: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0x83DA_6326,
        data2: 0x97A6,
        data3: 0x4088,
        data4: [0x94, 0x53, 0xA1, 0x92, 0x3F, 0x57, 0x3B, 0x29],
    },
    pid: 15,
};

// DEVPKEY_Bluetooth_Battery = {104EA319-6EE2-4701-BD47-8DDBF425BBE5}, 2
const DEVPKEY_BLUETOOTH_BATTERY: DevPropKey = DevPropKey {
    fmtid: Guid {
        data1: 0x104E_A319,
        data2: 0x6EE2,
        data3: 0x4701,
        data4: [0xBD, 0x47, 0x8D, 0xDB, 0xF4, 0x25, 0xBB, 0xE5],
    },
    pid: 2,
};

type CmGetDeviceIdListSizeWFn = unsafe extern "system" fn(*mut u32, *const u16, u32) -> u32;
type CmGetDeviceIdListWFn = unsafe extern "system" fn(*const u16, *mut u16, u32, u32) -> u32;
type CmLocateDevNodeWFn = unsafe extern "system" fn(*mut u32, *const u16, u32) -> u32;
type CmGetParentFn = unsafe extern "system" fn(*mut u32, u32, u32) -> u32;
type CmGetDeviceIdWFn = unsafe extern "system" fn(u32, *mut u16, u32, u32) -> u32;
type CmGetDevNodeRegistryPropertyWFn =
    unsafe extern "system" fn(u32, u32, *mut u32, *mut c_void, *mut u32, u32) -> u32;
type CmGetDevNodePropertyWFn =
    unsafe extern "system" fn(u32, *const DevPropKey, *mut u32, *mut u8, *mut u32, u32) -> u32;
type CmDisableDevNodeFn = unsafe extern "system" fn(u32, u32) -> u32;
type CmEnableDevNodeFn = unsafe extern "system" fn(u32, u32) -> u32;
type CmGetChildFn = unsafe extern "system" fn(*mut u32, u32, u32) -> u32;
type CmGetSiblingFn = unsafe extern "system" fn(*mut u32, u32, u32) -> u32;

pub struct CfgMgr {
    module: HModule,
    get_id_list_size: CmGetDeviceIdListSizeWFn,
    get_id_list: CmGetDeviceIdListWFn,
    locate_devnode: CmLocateDevNodeWFn,
    get_parent: CmGetParentFn,
    get_device_id: CmGetDeviceIdWFn,
    get_reg_prop: CmGetDevNodeRegistryPropertyWFn,
    get_devnode_prop: Option<CmGetDevNodePropertyWFn>,
    disable_devnode: CmDisableDevNodeFn,
    enable_devnode: CmEnableDevNodeFn,
    get_child: CmGetChildFn,
    get_sibling: CmGetSiblingFn,
}

unsafe impl Send for CfgMgr {}

impl CfgMgr {
    pub fn load() -> Result<Self, String> {
        let wide = to_wide("cfgmgr32.dll");
        let module = unsafe { LoadLibraryW(wide.as_ptr()) };
        if module.is_null() {
            return Err("Failed to load cfgmgr32.dll.".to_string());
        }

        macro_rules! load_fn {
            ($name:expr, $ty:ty) => {{
                let p = unsafe { GetProcAddress(module, concat!($name, "\0").as_ptr()) };
                if p.is_null() {
                    unsafe { FreeLibrary(module) };
                    return Err(format!("Function {} not found in cfgmgr32.dll.", $name));
                }
                unsafe { std::mem::transmute::<FarProc, $ty>(p) }
            }};
        }

        let prop_p = unsafe { GetProcAddress(module, b"CM_Get_DevNode_PropertyW\0".as_ptr()) };
        let get_devnode_prop = if !prop_p.is_null() {
            Some(unsafe { std::mem::transmute::<FarProc, CmGetDevNodePropertyWFn>(prop_p) })
        } else {
            None
        };

        Ok(Self {
            module,
            get_id_list_size: load_fn!("CM_Get_Device_ID_List_SizeW", CmGetDeviceIdListSizeWFn),
            get_id_list: load_fn!("CM_Get_Device_ID_ListW", CmGetDeviceIdListWFn),
            locate_devnode: load_fn!("CM_Locate_DevNodeW", CmLocateDevNodeWFn),
            get_parent: load_fn!("CM_Get_Parent", CmGetParentFn),
            get_device_id: load_fn!("CM_Get_Device_IDW", CmGetDeviceIdWFn),
            get_reg_prop: load_fn!(
                "CM_Get_DevNode_Registry_PropertyW",
                CmGetDevNodeRegistryPropertyWFn
            ),
            get_devnode_prop,
            disable_devnode: load_fn!("CM_Disable_DevNode", CmDisableDevNodeFn),
            enable_devnode: load_fn!("CM_Enable_DevNode", CmEnableDevNodeFn),
            get_child: load_fn!("CM_Get_Child", CmGetChildFn),
            get_sibling: load_fn!("CM_Get_Sibling", CmGetSiblingFn),
        })
    }

    fn get_string_prop(&self, dev_inst: u32, prop: u32) -> Option<String> {
        let mut len: u32 = 0;
        let _ = unsafe {
            (self.get_reg_prop)(
                dev_inst,
                prop,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut len,
                0,
            )
        };
        if len < 2 {
            return None;
        }
        let mut buf = vec![0u16; (len as usize + 1) / 2];
        let mut out_len = (buf.len() * 2) as u32;
        let cr = unsafe {
            (self.get_reg_prop)(
                dev_inst,
                prop,
                ptr::null_mut(),
                buf.as_mut_ptr() as *mut c_void,
                &mut out_len,
                0,
            )
        };
        if cr == CR_SUCCESS {
            let s = from_wide_nul(&buf);
            if !s.is_empty() {
                return Some(s);
            }
        }
        None
    }

    fn get_dev_id(&self, dev_inst: u32) -> String {
        let mut buf = vec![0u16; 512];
        let cr = unsafe { (self.get_device_id)(dev_inst, buf.as_mut_ptr(), buf.len() as u32, 0) };
        if cr == CR_SUCCESS {
            from_wide_nul(&buf)
        } else {
            String::new()
        }
    }

    fn get_friendly_name(&self, dev_inst: u32) -> String {
        self.get_string_prop(dev_inst, CM_DRP_FRIENDLYNAME)
            .or_else(|| self.get_string_prop(dev_inst, CM_DRP_DEVICEDESC))
            .unwrap_or_default()
    }

    fn enum_ids(&self, enumerator: &str) -> Vec<String> {
        let flags = CM_GETIDLIST_FILTER_ENUMERATOR | CM_GETIDLIST_FILTER_PRESENT;
        let filter = to_wide(enumerator);
        let mut len: u32 = 0;
        let cr = unsafe { (self.get_id_list_size)(&mut len, filter.as_ptr(), flags) };
        if cr != CR_SUCCESS || len <= 1 {
            return Vec::new();
        }
        let mut buf = vec![0u16; len as usize];
        let cr = unsafe { (self.get_id_list)(filter.as_ptr(), buf.as_mut_ptr(), len, flags) };
        if cr != CR_SUCCESS {
            return Vec::new();
        }
        buf.split(|&c| c == 0)
            .filter(|s| !s.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }

    /// Queries live Windows PnP `DEVPKEY_Device_IsConnected` and `DEVPKEY_Bluetooth_Battery`
    /// for any paired Bluetooth LE Xbox controller.
    /// Returns `(connected_opt, battery_pct_opt)`:
    /// - `connected_opt`: `Some(true)` if connected, `Some(false)` if paired & disconnected, `None` if no BLE Xbox device.
    /// - `battery_pct_opt`: `Some(0..=100)` when connected and Windows reports battery percentage.
    pub fn xbox_bt_status(&self) -> (Option<bool>, Option<u8>) {
        let Some(get_prop) = self.get_devnode_prop else {
            return (None, None);
        };
        let mut found_any = false;
        for id in self.enum_ids("BTHLE") {
            if !id.to_ascii_uppercase().starts_with("BTHLE\\DEV_") {
                continue;
            }
            let wide = to_wide(&id);
            let mut dev_inst: u32 = 0;
            if unsafe {
                (self.locate_devnode)(&mut dev_inst, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL)
            } != CR_SUCCESS
            {
                continue;
            }
            let name = self.get_friendly_name(dev_inst);
            if !name.to_ascii_lowercase().contains("xbox") {
                continue;
            }
            found_any = true;
            let mut prop_type: u32 = 0;
            let mut val: u8 = 0;
            let mut buf_size: u32 = 1;
            let cr = unsafe {
                get_prop(
                    dev_inst,
                    &DEVPKEY_DEVICE_IS_CONNECTED,
                    &mut prop_type,
                    &mut val,
                    &mut buf_size,
                    0,
                )
            };
            if cr == CR_SUCCESS && prop_type == DEVPROP_TYPE_BOOLEAN && val != 0 {
                // Also read live Bluetooth battery percentage (0..=100)
                let mut b_type: u32 = 0;
                let mut b_val: u8 = 0;
                let mut b_size: u32 = 1;
                let b_cr = unsafe {
                    get_prop(
                        dev_inst,
                        &DEVPKEY_BLUETOOTH_BATTERY,
                        &mut b_type,
                        &mut b_val,
                        &mut b_size,
                        0,
                    )
                };
                let bat = if b_cr == CR_SUCCESS && b_type == DEVPROP_TYPE_BYTE && b_val <= 100 {
                    Some(b_val)
                } else {
                    None
                };
                return (Some(true), bat);
            }
        }
        if found_any {
            (Some(false), None)
        } else {
            (None, None)
        }
    }

    pub fn is_xbox_bt_connected(&self) -> Option<bool> {
        self.xbox_bt_status().0
    }

    fn find_xbox_bthle_dev(&self) -> Option<(u32, String)> {
        let mut fallback: Option<(u32, String)> = None;
        for id in self.enum_ids("BTHLE") {
            if !id.to_ascii_uppercase().starts_with("BTHLE\\DEV_") {
                continue;
            }
            let wide = to_wide(&id);
            let mut dev_inst: u32 = 0;
            if unsafe {
                (self.locate_devnode)(&mut dev_inst, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL)
            } != CR_SUCCESS
            {
                continue;
            }
            let name = self.get_friendly_name(dev_inst);
            if !name.to_ascii_lowercase().contains("xbox") {
                continue;
            }
            // Prefer the connected controller when several Xbox controllers are paired.
            if self.is_dev_connected(dev_inst) {
                return Some((dev_inst, id));
            }
            if fallback.is_none() {
                fallback = Some((dev_inst, id));
            }
        }
        fallback
    }

    fn is_dev_connected(&self, dev_inst: u32) -> bool {
        let Some(get_prop) = self.get_devnode_prop else {
            return false;
        };
        let mut prop_type: u32 = 0;
        let mut val: u8 = 0;
        let mut buf_size: u32 = 1;
        let cr = unsafe {
            get_prop(
                dev_inst,
                &DEVPKEY_DEVICE_IS_CONNECTED,
                &mut prop_type,
                &mut val,
                &mut buf_size,
                0,
            )
        };
        cr == CR_SUCCESS && prop_type == DEVPROP_TYPE_BOOLEAN && val != 0
    }

    /// Kernel device object names (`\Device\000000xx`) of the Xbox controller's BLE device node
    /// and all of its descendants (GATT services, HID gamepad, ...). Apps hold their handles on these.
    fn xbox_device_object_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let Some((root, _)) = self.find_xbox_bthle_dev() else {
            return names;
        };
        let mut stack = vec![root];
        while let Some(dev) = stack.pop() {
            if let Some(n) = self.get_string_prop(dev, CM_DRP_PHYSICAL_DEVICE_OBJECT_NAME) {
                names.push(n);
            }
            let mut child: u32 = 0;
            if unsafe { (self.get_child)(&mut child, dev, 0) } != CR_SUCCESS {
                continue;
            }
            loop {
                stack.push(child);
                let mut next: u32 = 0;
                if unsafe { (self.get_sibling)(&mut next, child, 0) } != CR_SUCCESS {
                    break;
                }
                child = next;
            }
        }
        names
    }

    fn find_bt_adapter_dev(&self) -> Option<(u32, String)> {
        let (xbox_dev, _) = self.find_xbox_bthle_dev()?;
        let mut p1: u32 = 0;
        if unsafe { (self.get_parent)(&mut p1, xbox_dev, 0) } != CR_SUCCESS {
            return None;
        }
        let mut p2: u32 = 0;
        if unsafe { (self.get_parent)(&mut p2, p1, 0) } != CR_SUCCESS {
            return None;
        }
        Some((p2, self.get_dev_id(p2)))
    }

    fn disable_adapter(&self, dev_inst: u32) -> u32 {
        unsafe { (self.disable_devnode)(dev_inst, CM_DISABLE_UI_NOT_OK) }
    }

    fn reenable_adapter(&self, dev_inst: u32) -> Result<(), String> {
        let mut last_cr = CR_SUCCESS;
        for _ in 0..4 {
            last_cr = unsafe { (self.enable_devnode)(dev_inst, 0) };
            if last_cr == CR_SUCCESS {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(250));
        }
        Err(format!("Failed to re-enable adapter (0x{last_cr:X})"))
    }

    fn wait_for_disconnect(&self, polls: usize) -> bool {
        for _ in 0..polls {
            thread::sleep(Duration::from_millis(250));
            if self.is_xbox_bt_connected() == Some(false) {
                return true;
            }
        }
        false
    }

    /// Powers the controller off by disabling the Bluetooth adapter: on PnP removal Windows ends
    /// every link with "host powering off", which makes the Xbox controller shut itself down.
    /// (Turning only the radio off, or yanking the USB port, makes it blink and reconnect instead.)
    pub fn power_off(&self, reenable_delay: Duration) -> Result<(), String> {
        let (dev_inst, _id) = self
            .find_bt_adapter_dev()
            .ok_or_else(|| "Bluetooth adapter not found.".to_string())?;

        let mut cr = self.disable_adapter(dev_inst);
        if cr == CR_ACCESS_DENIED {
            return Err("Administrator privileges required.".to_string());
        }
        if cr == CR_SUCCESS {
            thread::sleep(reenable_delay);
            return self.reenable_adapter(dev_inst);
        }

        // CR_REMOVE_VETOED (0x17): sometimes the links are already torn down anyway.
        if self.wait_for_disconnect(3) {
            let _ = self.reenable_adapter(dev_inst);
            return Ok(());
        }

        // Some app (e.g. Ubisoft Connect) keeps the controller's HID device open and ignores
        // PnP query-remove, so it vetoes the removal. Close those handles and try again.
        for _ in 0..3 {
            let names = self.xbox_device_object_names();
            crate::handles::close_device_handles(&names);
            cr = self.disable_adapter(dev_inst);
            if cr == CR_SUCCESS {
                thread::sleep(reenable_delay);
                return self.reenable_adapter(dev_inst);
            }
            if self.wait_for_disconnect(2) {
                let _ = self.reenable_adapter(dev_inst);
                return Ok(());
            }
        }

        let _ = self.reenable_adapter(dev_inst);
        Err(format!("Failed to power off (code: 0x{cr:X})"))
    }
}

impl Drop for CfgMgr {
    fn drop(&mut self) {
        if !self.module.is_null() {
            unsafe { FreeLibrary(self.module) };
        }
    }
}

// --- Guide Button Trigger Detector (3s / 5s / Double-Tap) ---

#[derive(Default)]
pub struct TriggerDetector {
    was_pressed: bool,
    press_start: Option<Instant>,
    triggered_while_held: bool,
    last_tap_release: Option<Instant>,
}

impl TriggerDetector {
    pub fn reset(&mut self) {
        self.was_pressed = false;
        self.press_start = None;
        self.triggered_while_held = false;
        self.last_tap_release = None;
    }

    /// Feed current active controller slot and button bitmask.
    /// Returns `Some(slot)` when the configured trigger fires.
    pub fn update(&mut self, input: Option<(u32, u32)>, cfg: &AppConfig) -> Option<u32> {
        let now = Instant::now();
        let (slot, buttons) = match input {
            Some((s, b)) => (Some(s), b),
            None => (None, 0),
        };

        let guide_pressed = (buttons & BTN_GUIDE) != 0;

        let result = match cfg.trigger {
            TriggerMode::HoldGuide => {
                let target = Duration::from_millis(cfg.guide_hold_ms);
                if guide_pressed {
                    let start = *self.press_start.get_or_insert(now);
                    if !self.triggered_while_held && now.duration_since(start) >= target {
                        self.triggered_while_held = true;
                        slot
                    } else {
                        None
                    }
                } else {
                    self.press_start = None;
                    self.triggered_while_held = false;
                    None
                }
            }
            TriggerMode::DoubleTap => {
                let max_tap_duration = Duration::from_millis(400);
                let max_gap_between_taps = Duration::from_millis(480);

                if guide_pressed && !self.was_pressed {
                    if let Some(rel) = self.last_tap_release {
                        if now.duration_since(rel) <= max_gap_between_taps {
                            self.last_tap_release = None;
                            self.press_start = None;
                            self.was_pressed = true;
                            return slot;
                        }
                    }
                    self.last_tap_release = None;
                    self.press_start = Some(now);
                    None
                } else if !guide_pressed && self.was_pressed {
                    if let Some(start) = self.press_start.take() {
                        if now.duration_since(start) <= max_tap_duration {
                            self.last_tap_release = Some(now);
                        } else {
                            self.last_tap_release = None;
                        }
                    }
                    None
                } else {
                    if let Some(rel) = self.last_tap_release {
                        if now.duration_since(rel) > max_gap_between_taps {
                            self.last_tap_release = None;
                        }
                    }
                    None
                }
            }
            TriggerMode::CustomCombo => {
                let mask = cfg.combo_mask;
                let combo_held = mask != 0 && (buttons & mask) == mask;
                let target = Duration::from_millis(cfg.combo_hold_ms);

                if combo_held {
                    let start = *self.press_start.get_or_insert(now);
                    if !self.triggered_while_held && now.duration_since(start) >= target {
                        self.triggered_while_held = true;
                        slot
                    } else {
                        None
                    }
                } else {
                    self.press_start = None;
                    self.triggered_while_held = false;
                    None
                }
            }
        };

        self.was_pressed = match cfg.trigger {
            TriggerMode::CustomCombo => cfg.combo_mask != 0 && (buttons & cfg.combo_mask) == cfg.combo_mask,
            _ => guide_pressed,
        };
        result
    }
}
