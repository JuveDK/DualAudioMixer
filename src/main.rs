#![windows_subsystem = "windows"]
#![allow(non_snake_case)]
#![allow(dead_code)]

mod audio;
use audio::*;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::LibraryLoader::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WINDOW_WIDTH: i32 = 540;
const WINDOW_HEIGHT: i32 = 560;
const MAX_VISIBLE_APPS: usize = 7;

const WM_SHOW_FLYOUT: u32 = WM_USER + 101;
const WM_TRAY_ICON: u32 = WM_USER + 102;
const WM_RELOAD_STATE: u32 = WM_USER + 105;

const TRAY_ICON_ID: u32 = 1001;
const IDM_TRAY_SHOW: usize = 2001;
const IDM_TRAY_EXIT: usize = 2002;
const IDM_TRAY_SWAP: usize = 2003;
const IDM_TRAY_AUTO: usize = 2004;
const IDM_SPK_BASE: usize = 3000;
const IDM_PHN_BASE: usize = 3200;

const EVENT_NAME_W: PCWSTR = w!("Local\\DualAudioMixer_ShowEvent");
const MUTEX_NAME_W: PCWSTR = w!("Local\\DualAudioMixer_Instance_Mutex_v3");

#[derive(Clone, PartialEq, Eq)]
enum DragTarget {
    MasterSpeaker,
    MasterPhone,
    AppSpeaker(String),
    AppPhone(String),
}

struct AppState {
    devices: DevicePair,
    speaker_active: bool,
    phone_active: bool,
    speaker_vol: f32,
    phone_vol: f32,
    sessions: Vec<AppSession>,
    drag_target: Option<DragTarget>,
    active_app_key: Option<String>,
    last_show_tick: u64,
    last_click_tick: u64,
}

struct UiFonts {
    f_title: HFONT,
    f_head: HFONT,
    f_normal: HFONT,
    f_small: HFONT,
    f_col_header: HFONT,
    f_badge: HFONT,
    f_icon_large: HFONT,
    f_icon_med: HFONT,
    f_icon_small: HFONT,
}

unsafe impl Send for UiFonts {}
unsafe impl Sync for UiFonts {}

struct OwnedIcons {
    class_big: HICON,
    class_small: HICON,
    tray: HICON,
    win_big: HICON,
    mmres_mod: HMODULE,
}

unsafe impl Send for OwnedIcons {}
unsafe impl Sync for OwnedIcons {}

static STATE: Mutex<Option<AppState>> = Mutex::new(None);
static ENGINE: OnceLock<AudioEngine> = OnceLock::new();
static FONTS: Mutex<Option<UiFonts>> = Mutex::new(None);
static ICONS: Mutex<Option<OwnedIcons>> = Mutex::new(None);
static SHUTDOWN: AtomicBool = AtomicBool::new(false);
static IN_POPUP_MENU: AtomicBool = AtomicBool::new(false);

fn lock_state() -> std::sync::MutexGuard<'static, Option<AppState>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF((r as u32) | ((g as u32) << 8) | ((b as u32) << 16))
}

#[inline]
fn snap_slider(raw: f32) -> f32 {
    let clamped = raw.clamp(0.0, 1.0);
    if clamped < 0.02 {
        0.0
    } else if clamped > 0.98 {
        1.0
    } else {
        clamped
    }
}

fn is_system_light_theme() -> bool {
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_ok() {
            let mut val: u32 = 0;
            let mut size = std::mem::size_of::<u32>() as u32;
            let _ = RegQueryValueExW(
                hkey,
                w!("SystemUsesLightTheme"),
                None,
                None,
                Some(&mut val as *mut _ as *mut u8),
                Some(&mut size),
            );
            let _ = RegCloseKey(hkey);
            val == 1
        } else {
            false
        }
    }
}

unsafe fn create_fluent_speaker_icon(size: i32) -> HICON {
    let hdc_screen = GetDC(None);
    let mem_dc = CreateCompatibleDC(hdc_screen);

    let mut bi: BITMAPINFO = std::mem::zeroed();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = size;
    bi.bmiHeader.biHeight = -size;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let mut ppv_bits: *mut c_void = std::ptr::null_mut();
    let h_bmp =
        CreateDIBSection(mem_dc, &bi, DIB_RGB_COLORS, &mut ppv_bits, None, 0).unwrap_or_default();
    if h_bmp.0.is_null() || ppv_bits.is_null() {
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, hdc_screen);
        return HICON(std::ptr::null_mut());
    }
    let old_bmp = SelectObject(mem_dc, h_bmp);

    let font_height = -(size * 14 / 16);
    let h_font = CreateFontW(
        font_height,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (VARIABLE_PITCH.0 | FF_SWISS.0) as u32,
        w!("Segoe Fluent Icons"),
    );
    let old_font = SelectObject(mem_dc, h_font);
    let _ = SetBkMode(mem_dc, TRANSPARENT);
    let _ = SetTextColor(mem_dc, rgb(0xFF, 0xFF, 0xFF));

    let mut rc = RECT {
        left: 0,
        top: 0,
        right: size,
        bottom: size,
    };
    let mut text_buf: [u16; 1] = [0xE767];
    let _ = DrawTextW(
        mem_dc,
        &mut text_buf,
        &mut rc,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    let is_light = is_system_light_theme();
    let fg_c: u32 = if is_light { 0x18 } else { 0xF0 };

    // Alfa premultiplicado BGRA requerido por CreateIconIndirect
    let pixels = std::slice::from_raw_parts_mut(ppv_bits as *mut u32, (size * size) as usize);
    for pixel in pixels.iter_mut() {
        let val = *pixel;
        let r = (val >> 16) & 0xFF;
        let g = (val >> 8) & 0xFF;
        let b = val & 0xFF;
        let alpha = r.max(g).max(b);
        if alpha > 20 {
            let pm = (fg_c * alpha) / 255;
            *pixel = (alpha << 24) | (pm << 16) | (pm << 8) | pm;
        } else {
            *pixel = 0;
        }
    }

    // Máscara monocroma inicializada en cero (sin memoria basura)
    let stride_bytes = (((size + 15) / 16) * 2) as usize;
    let mask_bits = vec![0u8; stride_bytes * (size as usize)];
    let h_mask = CreateBitmap(size, size, 1, 1, Some(mask_bits.as_ptr() as *const c_void));

    let ii = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: h_mask,
        hbmColor: h_bmp,
    };
    let h_icon = CreateIconIndirect(&ii).unwrap_or(HICON(std::ptr::null_mut()));

    let _ = SelectObject(mem_dc, old_bmp);
    let _ = SelectObject(mem_dc, old_font);
    let _ = DeleteObject(h_bmp);
    let _ = DeleteObject(h_mask);
    let _ = DeleteObject(h_font);
    let _ = DeleteDC(mem_dc);
    let _ = ReleaseDC(None, hdc_screen);

    h_icon
}

fn load_persisted_state() -> (bool, bool) {
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\DualAudioMixer");
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, 0, KEY_READ, &mut hkey).is_ok() {
            let mut spk: u32 = 1;
            let mut phn: u32 = 0;
            let mut size = std::mem::size_of::<u32>() as u32;
            let _ = RegQueryValueExW(
                hkey,
                w!("SpeakerActive"),
                None,
                None,
                Some(&mut spk as *mut _ as *mut u8),
                Some(&mut size),
            );
            size = std::mem::size_of::<u32>() as u32;
            let _ = RegQueryValueExW(
                hkey,
                w!("PhoneActive"),
                None,
                None,
                Some(&mut phn as *mut _ as *mut u8),
                Some(&mut size),
            );
            let _ = RegCloseKey(hkey);
            let s = spk == 1;
            let p = phn == 1;
            if !s && !p {
                (true, false)
            } else {
                (s, p)
            }
        } else {
            (true, false)
        }
    }
}

fn save_persisted_state(spk: bool, phn: bool) {
    unsafe {
        let mut hkey = HKEY::default();
        let subkey = w!("Software\\DualAudioMixer");
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey,
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut hkey,
            None,
        )
        .is_ok()
        {
            let s_val: u32 = if spk { 1 } else { 0 };
            let p_val: u32 = if phn { 1 } else { 0 };
            let d_val: u32 = if spk && phn { 1 } else { 0 };
            let _ = RegSetValueExW(
                hkey,
                w!("SpeakerActive"),
                0,
                REG_DWORD,
                Some(&s_val.to_le_bytes()),
            );
            let _ = RegSetValueExW(
                hkey,
                w!("PhoneActive"),
                0,
                REG_DWORD,
                Some(&p_val.to_le_bytes()),
            );
            let _ = RegSetValueExW(
                hkey,
                w!("DualMode"),
                0,
                REG_DWORD,
                Some(&d_val.to_le_bytes()),
            );
            let _ = RegCloseKey(hkey);
        }
    }
}

fn apply_routing(engine: &AudioEngine, spk: bool, phn: bool, sessions: &[AppSession]) {
    let pair = engine.device_pair();
    if !pair.has_dual_devices() {
        engine.stop_all_mirrors();
        engine.reconcile_sessions_for_mode(sessions, false);
        if !pair.speaker_id.is_empty() {
            let _ = engine.set_default_device(&pair.speaker_id);
        }
        save_persisted_state(true, false);
        return;
    }

    if spk && phn {
        let _ = engine.set_default_device(&pair.speaker_id);
        engine.reconcile_sessions_for_mode(sessions, true);
        let routes =
            AudioEngine::compute_mirror_routes(sessions, true, &pair.speaker_id, &pair.phone_id);
        engine.sync_mirror_routes(&routes);
    } else if spk {
        engine.stop_all_mirrors();
        engine.reconcile_sessions_for_mode(sessions, false);
        let _ = engine.set_default_device(&pair.speaker_id);
    } else if phn {
        engine.stop_all_mirrors();
        engine.reconcile_sessions_for_mode(sessions, false);
        let _ = engine.set_default_device(&pair.phone_id);
    }
    save_persisted_state(spk, phn);
}

/// Sincroniza los workers de Process Loopback per-app SIN retener `STATE.lock()`
/// y SIN sobreescribir los volúmenes nativos de Windows WASAPI.
fn sync_mirrors_unlocked(sessions: &[AppSession], is_dual: bool, eng: &AudioEngine) {
    let pair = eng.device_pair();
    if !is_dual || !pair.has_dual_devices() {
        eng.stop_all_mirrors();
        return;
    }
    let routes =
        AudioEngine::compute_mirror_routes(sessions, true, &pair.speaker_id, &pair.phone_id);
    eng.sync_mirror_routes(&routes);
}

fn main() {
    let _ = real_main();
}

fn real_main() -> Result<()> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Win32 UI + Shell requieren STA (COINIT_APARTMENTTHREADED)
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let h_mutex = CreateMutexW(None, true, MUTEX_NAME_W)?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            if let Ok(h_evt) = OpenEventW(EVENT_MODIFY_STATE, false, EVENT_NAME_W) {
                let _ = SetEvent(h_evt);
                let _ = CloseHandle(h_evt);
            }
            let _ = CloseHandle(h_mutex);
            CoUninitialize();
            return Ok(());
        }

        let h_event = CreateEventW(None, false, false, EVENT_NAME_W)?;
        let is_silent = std::env::args().any(|a| a.eq_ignore_ascii_case("--silent"));

        let engine = AudioEngine::new();
        let pair = engine.device_pair();
        let (mut spk_active, mut phn_active) = load_persisted_state();
        if !pair.has_dual_devices() {
            spk_active = true;
            phn_active = false;
        }

        let spk_vol = engine.get_master_volume(&pair.speaker_id);
        let phn_vol = engine.get_master_volume(&pair.phone_id);
        let sessions = engine.get_app_sessions();
        apply_routing(&engine, spk_active, phn_active, &sessions);

        let initial_state = AppState {
            devices: pair,
            speaker_active: spk_active,
            phone_active: phn_active,
            speaker_vol: spk_vol,
            phone_vol: phn_vol,
            sessions,
            drag_target: None,
            active_app_key: None,
            last_show_tick: GetTickCount64(),
            last_click_tick: 0,
        };
        *lock_state() = Some(initial_state);
        let _ = ENGINE.set(engine);

        // Cachear fuentes GDI una sola vez
        *FONTS.lock().unwrap_or_else(|e| e.into_inner()) = Some(UiFonts {
            f_title: create_font(15, true, false),
            f_head: create_font(13, true, false),
            f_normal: create_font(11, false, false),
            f_small: create_font(10, false, false),
            f_col_header: create_font(10, true, false),
            f_badge: create_font(11, true, false),
            f_icon_large: create_font(24, false, true),
            f_icon_med: create_font(14, false, true),
            f_icon_small: create_font(12, false, true),
        });

        let hinstance = GetModuleHandleW(None)?;
        let class_name = w!("DualAudioMixerRustFlyout");

        let h_icon_class = create_fluent_speaker_icon(32);
        let h_icon_small_class = create_fluent_speaker_icon(16);

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            hIcon: h_icon_class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: HBRUSH(std::ptr::null_mut()),
            lpszClassName: class_name,
            hIconSm: h_icon_small_class,
            ..Default::default()
        };
        RegisterClassExW(&wc);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            w!("DualAudioMixer"),
            WS_POPUP,
            100,
            100,
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
            None,
            None,
            hinstance,
            None,
        )?;

        let corner_pref = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const _ as *const c_void,
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let mut h_icon = create_fluent_speaker_icon(16);
        let mut mmres_mod = HMODULE(std::ptr::null_mut());
        if h_icon.0.is_null() {
            if let Ok(h_lib) = LoadLibraryExW(w!("mmres.dll"), None, LOAD_LIBRARY_AS_DATAFILE) {
                if !h_lib.0.is_null() {
                    mmres_mod = h_lib;
                    if let Ok(icon) = LoadImageW(
                        h_lib,
                        PCWSTR(3004 as *const u16),
                        IMAGE_ICON,
                        16,
                        16,
                        LR_SHARED,
                    ) {
                        h_icon = HICON(icon.0);
                    }
                }
            }
        }
        if h_icon.0.is_null() {
            h_icon = ExtractIconW(hinstance, w!("shell32.dll"), 168);
        }
        if h_icon.0.is_null() {
            h_icon = LoadIconW(None, IDI_APPLICATION).unwrap_or(HICON(std::ptr::null_mut()));
        }

        let h_icon_big = create_fluent_speaker_icon(32);
        let icon_to_set_big = if !h_icon_big.0.is_null() {
            h_icon_big
        } else {
            h_icon
        };
        SendMessageW(
            hwnd,
            WM_SETICON,
            WPARAM(ICON_BIG as usize),
            LPARAM(icon_to_set_big.0 as isize),
        );
        SendMessageW(
            hwnd,
            WM_SETICON,
            WPARAM(ICON_SMALL as usize),
            LPARAM(h_icon.0 as isize),
        );

        *ICONS.lock().unwrap_or_else(|e| e.into_inner()) = Some(OwnedIcons {
            class_big: h_icon_class,
            class_small: h_icon_small_class,
            tray: h_icon,
            win_big: h_icon_big,
            mmres_mod,
        });

        let tip_str = "DualAudioMixer — Panel Divisor de Audio";
        let mut tip_buf = [0u16; 128];
        for (i, c) in tip_str.encode_utf16().take(127).enumerate() {
            tip_buf[i] = c;
        }
        let nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: TRAY_ICON_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: WM_TRAY_ICON,
            hIcon: h_icon,
            szTip: tip_buf,
            ..Default::default()
        };
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);

        // Hilo IPC para despertar el panel desde VolumeDispatcher u otra instancia
        let event_raw = h_event.0 as usize;
        let hwnd_raw = hwnd.0 as usize;
        let ipc_thread = thread::spawn(move || {
            let ev = HANDLE(event_raw as *mut _);
            let target_hwnd = HWND(hwnd_raw as *mut _);
            while !SHUTDOWN.load(Ordering::Acquire) {
                let res = WaitForSingleObject(ev, 250);
                if SHUTDOWN.load(Ordering::Acquire) {
                    break;
                }
                if res == WAIT_OBJECT_0 {
                    let _ = PostMessageW(target_hwnd, WM_SHOW_FLYOUT, WPARAM(0), LPARAM(0));
                }
            }
        });

        // Hilo ligero de sincronización Process Loopback per-app en modo simultáneo
        // (lee estado real de Windows WASAPI sin sobreescribir cambios del usuario en Windows)
        let dsp_thread = thread::spawn(move || {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            while !SHUTDOWN.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(300));
                if SHUTDOWN.load(Ordering::Acquire) {
                    break;
                }
                let should_poll = {
                    let guard = lock_state();
                    match guard.as_ref() {
                        Some(s) => s.speaker_active && s.phone_active && s.drag_target.is_none(),
                        None => false,
                    }
                };
                if should_poll {
                    if let Some(eng) = ENGINE.get() {
                        let live_sessions = eng.get_app_sessions();
                        sync_mirrors_unlocked(&live_sessions, true, eng);
                        let mut guard = lock_state();
                        if let Some(s) = guard.as_mut() {
                            if s.drag_target.is_none() {
                                s.sessions = live_sessions;
                            }
                        }
                    }
                }
            }
            CoUninitialize();
        });

        if !is_silent {
            show_near_taskbar(hwnd);
        }

        let mut msg = MSG::default();
        loop {
            let ret = GetMessageW(&mut msg, None, 0, 0);
            if ret.0 == 0 || ret.0 == -1 {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        // Apagado limpio de hilos, repetidor, handles y COM
        SHUTDOWN.store(true, Ordering::Release);
        let _ = SetEvent(h_event);
        if let Some(eng) = ENGINE.get() {
            eng.stop_repeater();
        }
        let _ = ipc_thread.join();
        let _ = dsp_thread.join();
        let _ = CloseHandle(h_event);
        let _ = ReleaseMutex(h_mutex);
        let _ = CloseHandle(h_mutex);
        CoUninitialize();
    }
    Ok(())
}

fn hide_flyout(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(hwnd, 1);
        let _ = ReleaseCapture();
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

fn show_near_taskbar(hwnd: HWND) {
    unsafe {
        let mut work_area = RECT::default();
        let got_wa = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some(&mut work_area as *mut _ as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();

        let (x, y) =
            if got_wa && work_area.right > work_area.left && work_area.bottom > work_area.top {
                (
                    work_area.right - WINDOW_WIDTH - 12,
                    work_area.bottom - WINDOW_HEIGHT - 8,
                )
            } else {
                let screen_w = GetSystemMetrics(SM_CXSCREEN);
                let screen_h = GetSystemMetrics(SM_CYSCREEN);
                (screen_w - WINDOW_WIDTH - 16, screen_h - WINDOW_HEIGHT - 56)
            };

        // Refrescar estado antes de mostrar (sin retener el lock durante COM)
        if let Some(engine) = ENGINE.get() {
            let pair = engine.refresh_device_pair();
            let spk_vol = engine.get_master_volume(&pair.speaker_id);
            let phn_vol = engine.get_master_volume(&pair.phone_id);
            let sessions = engine.get_app_sessions();
            let (is_dual, sess_snap) = {
                let mut guard = lock_state();
                if let Some(state) = guard.as_mut() {
                    state.devices = pair;
                    if !state.devices.has_dual_devices() {
                        state.speaker_active = true;
                        state.phone_active = false;
                    }
                    state.speaker_vol = spk_vol;
                    state.phone_vol = phn_vol;
                    state.sessions = sessions;
                    state.last_show_tick = GetTickCount64();
                    (
                        state.speaker_active && state.phone_active,
                        state.sessions.clone(),
                    )
                } else {
                    (false, Vec::new())
                }
            };
            sync_mirrors_unlocked(&sess_snap, is_dual, engine);
        }

        let _ = SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            x,
            y,
            WINDOW_WIDTH,
            WINDOW_HEIGHT,
            SWP_SHOWWINDOW,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetTimer(hwnd, 1, 500, None);
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn reload_engine_and_ui(hwnd: HWND) {
    let Some(engine) = ENGINE.get() else {
        return;
    };
    let pair = engine.refresh_device_pair();
    let (mut spk, mut phn) = load_persisted_state();
    if !pair.has_dual_devices() {
        spk = true;
        phn = false;
    }
    let spk_vol = engine.get_master_volume(&pair.speaker_id);
    let phn_vol = engine.get_master_volume(&pair.phone_id);
    let sessions = engine.get_app_sessions();
    apply_routing(engine, spk, phn, &sessions);
    {
        let mut guard = lock_state();
        if let Some(state) = guard.as_mut() {
            state.devices = pair;
            state.speaker_active = spk;
            state.phone_active = phn;
            state.speaker_vol = spk_vol;
            state.phone_vol = phn_vol;
            state.sessions = sessions;
        }
    }
    // SAFETY: `hwnd` es un handle válido de la ventana principal.
    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

/// SAFETY: `hmenu` debe ser un HMENU válido y `endpoints` tener longitud acotada (< 100).
unsafe fn append_device_menu_items(
    hmenu: HMENU,
    endpoints: &[EndpointInfo],
    current_id: &str,
    base_cmd: usize,
) {
    for (idx, ep) in endpoints.iter().take(100).enumerate() {
        let mut label_w: Vec<u16> = ep.friendly_name.encode_utf16().collect();
        label_w.push(0);
        let flags = if ep.id.eq_ignore_ascii_case(current_id) {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING | MF_UNCHECKED
        };
        let _ = AppendMenuW(hmenu, flags, base_cmd + idx, PCWSTR(label_w.as_ptr()));
    }
}

unsafe fn handle_device_menu_command(hwnd: HWND, cmd_id: usize, endpoints: &[EndpointInfo]) {
    let Some(engine) = ENGINE.get() else {
        return;
    };
    let cur = engine.device_pair();
    if cmd_id == IDM_TRAY_SWAP {
        let _ = engine.swap_devices();
        reload_engine_and_ui(hwnd);
        return;
    }
    if cmd_id == IDM_TRAY_AUTO {
        let _ = engine.auto_detect_devices();
        reload_engine_and_ui(hwnd);
        return;
    }
    if (IDM_SPK_BASE..IDM_SPK_BASE + 100).contains(&cmd_id) {
        if let Some(ep) = endpoints.get(cmd_id - IDM_SPK_BASE) {
            let other = if ep.id.eq_ignore_ascii_case(&cur.phone_id) {
                &cur.speaker_id
            } else {
                &cur.phone_id
            };
            let _ = engine.set_device_pair(&ep.id, other);
            reload_engine_and_ui(hwnd);
        }
    } else if (IDM_PHN_BASE..IDM_PHN_BASE + 100).contains(&cmd_id) {
        if let Some(ep) = endpoints.get(cmd_id - IDM_PHN_BASE) {
            let other = if ep.id.eq_ignore_ascii_case(&cur.speaker_id) {
                &cur.phone_id
            } else {
                &cur.speaker_id
            };
            let _ = engine.set_device_pair(other, &ep.id);
            reload_engine_and_ui(hwnd);
        }
    }
}

unsafe fn show_card_device_menu(hwnd: HWND, is_speaker_card: bool) {
    let endpoints = AudioEngine::list_render_endpoints();
    if endpoints.is_empty() {
        return;
    }
    let cur = ENGINE.get().map(|e| e.device_pair()).unwrap_or_default();
    let (title, current_id, base_cmd) = if is_speaker_card {
        (
            w!("Seleccionar Salida A"),
            cur.speaker_id.as_str(),
            IDM_SPK_BASE,
        )
    } else {
        (
            w!("Seleccionar Salida B"),
            cur.phone_id.as_str(),
            IDM_PHN_BASE,
        )
    };

    if let Ok(hmenu) = CreatePopupMenu() {
        let _ = AppendMenuW(hmenu, MF_STRING | MF_GRAYED, 0, title);
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        append_device_menu_items(hmenu, &endpoints, current_id, base_cmd);
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_TRAY_SWAP,
            w!("Intercambiar Salidas (A ↔ B)"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_TRAY_AUTO,
            w!("Autodetectar dispositivos"),
        );

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        IN_POPUP_MENU.store(true, Ordering::Release);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        IN_POPUP_MENU.store(false, Ordering::Release);
        let _ = DestroyMenu(hmenu);

        if cmd.0 > 0 {
            handle_device_menu_command(hwnd, cmd.0 as usize, &endpoints);
        }
    }
}

unsafe fn show_tray_context_menu(hwnd: HWND) {
    let endpoints = AudioEngine::list_render_endpoints();
    let cur = ENGINE.get().map(|e| e.device_pair()).unwrap_or_default();

    if let Ok(hmenu) = CreatePopupMenu() {
        let _ = AppendMenuW(hmenu, MF_STRING, IDM_TRAY_SHOW, w!("Mostrar panel"));
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());

        if let Ok(sub_spk) = CreatePopupMenu() {
            append_device_menu_items(sub_spk, &endpoints, &cur.speaker_id, IDM_SPK_BASE);
            let _ = AppendMenuW(
                hmenu,
                MF_STRING | MF_POPUP,
                sub_spk.0 as usize,
                w!("Cambiar Salida A"),
            );
        }
        if let Ok(sub_phn) = CreatePopupMenu() {
            append_device_menu_items(sub_phn, &endpoints, &cur.phone_id, IDM_PHN_BASE);
            let _ = AppendMenuW(
                hmenu,
                MF_STRING | MF_POPUP,
                sub_phn.0 as usize,
                w!("Cambiar Salida B"),
            );
        }
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_TRAY_SWAP,
            w!("Intercambiar Salidas (A ↔ B)"),
        );
        let _ = AppendMenuW(
            hmenu,
            MF_STRING,
            IDM_TRAY_AUTO,
            w!("Autodetectar dispositivos"),
        );
        let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(hmenu, MF_STRING, IDM_TRAY_EXIT, w!("Salir"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        IN_POPUP_MENU.store(true, Ordering::Release);
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            hmenu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_BOTTOMALIGN | TPM_RIGHTALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            None,
        );
        IN_POPUP_MENU.store(false, Ordering::Release);
        let _ = DestroyMenu(hmenu);
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));

        match cmd.0 as usize {
            IDM_TRAY_SHOW => show_near_taskbar(hwnd),
            IDM_TRAY_EXIT => {
                let _ = DestroyWindow(hwnd);
            }
            id if id > 0 => handle_device_menu_command(hwnd, id, &endpoints),
            _ => {}
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY_ICON => {
            let event = (lparam.0 & 0xffff) as u32;
            if event == WM_LBUTTONUP {
                if IsWindowVisible(hwnd).as_bool() {
                    hide_flyout(hwnd);
                } else {
                    show_near_taskbar(hwnd);
                }
            } else if event == WM_RBUTTONUP {
                show_tray_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_SHOW_FLYOUT => {
            show_near_taskbar(hwnd);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == 1 {
                let dragging = lock_state()
                    .as_ref()
                    .map(|s| s.drag_target.is_some())
                    .unwrap_or(false);
                if !dragging {
                    if let Some(engine) = ENGINE.get() {
                        let pair = engine.device_pair();
                        let spk_vol = engine.get_master_volume(&pair.speaker_id);
                        let phn_vol = engine.get_master_volume(&pair.phone_id);
                        let sessions = engine.get_app_sessions();
                        let (changed, is_dual, sess_snap) = {
                            let mut guard = lock_state();
                            if let Some(state) = guard.as_mut() {
                                let diff = state.devices != pair
                                    || (state.speaker_vol - spk_vol).abs() > 0.004
                                    || (state.phone_vol - phn_vol).abs() > 0.004
                                    || state.sessions != sessions;
                                if diff {
                                    state.devices = pair;
                                    state.speaker_vol = spk_vol;
                                    state.phone_vol = phn_vol;
                                    state.sessions = sessions;
                                }
                                (
                                    diff,
                                    state.speaker_active && state.phone_active,
                                    state.sessions.clone(),
                                )
                            } else {
                                (false, false, Vec::new())
                            }
                        };
                        sync_mirrors_unlocked(&sess_snap, is_dual, engine);
                        if changed {
                            let _ = InvalidateRect(hwnd, None, false);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_RELOAD_STATE => {
            reload_engine_and_ui(hwnd);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            paint_ui(hwnd, hdc);
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = SetCapture(hwnd);
            let x = (lparam.0 & 0xffff) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
            handle_mouse_down(hwnd, x, y);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if (wparam.0 & 0x0001) != 0 {
                let x = (lparam.0 & 0xffff) as i16 as i32;
                handle_mouse_drag(hwnd, x);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // Persistir en Registro una sola vez al soltar el slider
            let finished = {
                let mut guard = lock_state();
                if let Some(state) = guard.as_mut() {
                    let target = state.drag_target.take();
                    match target {
                        Some(DragTarget::AppSpeaker(key)) => state
                            .sessions
                            .iter()
                            .find(|s| s.key == key)
                            .cloned()
                            .map(|s| (s, true, false)),
                        Some(DragTarget::AppPhone(key)) => state
                            .sessions
                            .iter()
                            .find(|s| s.key == key)
                            .cloned()
                            .map(|s| (s, false, true)),
                        _ => None,
                    }
                } else {
                    None
                }
            };
            if let (Some((sess, upd_spk, upd_phn)), Some(eng)) = (finished, ENGINE.get()) {
                eng.persist_app_state(&sess, upd_spk, upd_phn);
            }
            let _ = ReleaseCapture();
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let x = (lparam.0 & 0xffff) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xffff) as i16 as i32;
            if (46..=116).contains(&y) && (16..=262).contains(&x) {
                show_card_device_menu(hwnd, true);
            } else if (46..=116).contains(&y) && (278..=524).contains(&x) {
                show_card_device_menu(hwnd, false);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active_type = (wparam.0 & 0xffff) as u32;
            if active_type == WA_INACTIVE && !IN_POPUP_MENU.load(Ordering::Acquire) {
                let last_tick = lock_state().as_ref().map(|s| s.last_show_tick).unwrap_or(0);
                if GetTickCount64().saturating_sub(last_tick) > 600 {
                    hide_flyout(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 == VK_ESCAPE.0 as usize {
                hide_flyout(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            hide_flyout(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = KillTimer(hwnd, 1);
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: hwnd,
                uID: TRAY_ICON_ID,
                ..Default::default()
            };
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);

            if let Some(fonts) = FONTS.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = DeleteObject(fonts.f_title);
                let _ = DeleteObject(fonts.f_head);
                let _ = DeleteObject(fonts.f_normal);
                let _ = DeleteObject(fonts.f_small);
                let _ = DeleteObject(fonts.f_col_header);
                let _ = DeleteObject(fonts.f_badge);
                let _ = DeleteObject(fonts.f_icon_large);
                let _ = DeleteObject(fonts.f_icon_med);
                let _ = DeleteObject(fonts.f_icon_small);
            }

            if let Some(icons) = ICONS.lock().unwrap_or_else(|e| e.into_inner()).take() {
                if !icons.class_big.0.is_null() {
                    let _ = DestroyIcon(icons.class_big);
                }
                if !icons.class_small.0.is_null() {
                    let _ = DestroyIcon(icons.class_small);
                }
                if !icons.tray.0.is_null() {
                    let _ = DestroyIcon(icons.tray);
                }
                if !icons.win_big.0.is_null() {
                    let _ = DestroyIcon(icons.win_big);
                }
                if !icons.mmres_mod.0.is_null() {
                    let _ = FreeLibrary(icons.mmres_mod);
                }
            }

            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn handle_mouse_down(hwnd: HWND, x: i32, y: i32) {
    // Botón Cerrar "✕" (X: 495..530, Y: 10..34)
    if (495..=530).contains(&x) && (10..=34).contains(&y) {
        hide_flyout(hwnd);
        return;
    }

    // Botón Reloj (X: 460..494, Y: 10..34)
    if (460..=494).contains(&x) && (10..=34).contains(&y) {
        hide_flyout(hwnd);
        unsafe {
            ShellExecuteW(
                HWND::default(),
                w!("open"),
                w!("ms-settings:dateandtime"),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
        return;
    }

    // Botón Maestro: Parlantes (X: 16..262, Y: 46..116)
    if (46..=116).contains(&y) && (16..=262).contains(&x) {
        let routing = {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            let now = unsafe { GetTickCount64() };
            if now.saturating_sub(state.last_click_tick) < 250 {
                return;
            }
            state.last_click_tick = now;
            if state.speaker_active && !state.phone_active {
                return;
            }
            state.speaker_active = !state.speaker_active;
            (
                state.speaker_active,
                state.phone_active,
                state.sessions.clone(),
            )
        };
        if let Some(eng) = ENGINE.get() {
            apply_routing(eng, routing.0, routing.1, &routing.2);
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    // Botón Maestro: Audífonos (X: 278..524, Y: 46..116)
    if (46..=116).contains(&y) && (278..=524).contains(&x) {
        let routing = {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            if !state.devices.has_dual_devices() {
                return;
            }
            let now = unsafe { GetTickCount64() };
            if now.saturating_sub(state.last_click_tick) < 250 {
                return;
            }
            state.last_click_tick = now;
            if state.phone_active && !state.speaker_active {
                return;
            }
            state.phone_active = !state.phone_active;
            (
                state.speaker_active,
                state.phone_active,
                state.sessions.clone(),
            )
        };
        if let Some(eng) = ENGINE.get() {
            apply_routing(eng, routing.0, routing.1, &routing.2);
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    // Slider Maestro Parlantes (X: 100..225, Y: 154..178)
    if (154..=178).contains(&y) && (100..=225).contains(&x) {
        let pct = snap_slider((x - 105) as f32 / 115.0);
        {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            state.drag_target = Some(DragTarget::MasterSpeaker);
            state.speaker_vol = pct;
        }
        if let Some(eng) = ENGINE.get() {
            let spk_id = eng.device_pair().speaker_id;
            eng.set_master_volume(&spk_id, pct);
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    // Slider Maestro Audífonos (X: 362..487, Y: 154..178)
    if (154..=178).contains(&y) && (362..=487).contains(&x) {
        let pct = snap_slider((x - 367) as f32 / 115.0);
        {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            if !state.devices.has_dual_devices() {
                return;
            }
            state.drag_target = Some(DragTarget::MasterPhone);
            state.phone_vol = pct;
        }
        if let Some(eng) = ENGINE.get() {
            let phn_id = eng.device_pair().phone_id;
            eng.set_master_volume(&phn_id, pct);
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    // Filas por App en O(1), acotadas estrictamente a MAX_VISIBLE_APPS (7)
    if y < 248 {
        return;
    }
    let rel_y = y - 248;
    let row_idx = (rel_y / 38) as usize;
    let within_row = rel_y % 38;
    if row_idx >= MAX_VISIBLE_APPS || within_row > 34 {
        return;
    }

    // Slider Parlantes de App (X: 195..295)
    if (195..=295).contains(&x) {
        let pct = snap_slider((x - 200) as f32 / 90.0);
        let action = {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            if row_idx >= state.sessions.len() {
                return;
            }
            let mut need_routing = None;
            if !state.speaker_active {
                state.speaker_active = true;
                need_routing = Some((state.speaker_active, state.phone_active));
            }
            let is_dual = state.speaker_active && state.phone_active;
            let key = state.sessions[row_idx].key.clone();
            let old_spk = state.sessions[row_idx].spk_volume;
            state.sessions[row_idx].spk_volume = pct;
            let sess = state.sessions[row_idx].clone();
            state.drag_target = Some(DragTarget::AppSpeaker(key.clone()));
            state.active_app_key = Some(key);
            let all_sessions = state.sessions.clone();
            (need_routing, sess, old_spk, is_dual, all_sessions)
        };
        if let Some(eng) = ENGINE.get() {
            if let Some((spk, phn)) = action.0 {
                apply_routing(eng, spk, phn, &action.4);
            }
            if pct > action.2 {
                sync_mirrors_unlocked(&action.4, action.3, eng);
                eng.set_app_volume_live(&action.1, true, pct, action.3);
            } else {
                eng.set_app_volume_live(&action.1, true, pct, action.3);
                sync_mirrors_unlocked(&action.4, action.3, eng);
            }
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    // Botón Mute Parlantes de App (X: 324..352)
    if (324..=352).contains(&x) {
        let action = {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            if row_idx >= state.sessions.len() {
                return;
            }
            let now = unsafe { GetTickCount64() };
            if now.saturating_sub(state.last_click_tick) < 250 {
                return;
            }
            state.last_click_tick = now;
            let mut need_routing = None;
            if !state.speaker_active {
                state.speaker_active = true;
                need_routing = Some((state.speaker_active, state.phone_active));
            }
            let is_dual = state.speaker_active && state.phone_active;
            state.sessions[row_idx].spk_muted = !state.sessions[row_idx].spk_muted;
            let muted = state.sessions[row_idx].spk_muted;
            let sess = state.sessions[row_idx].clone();
            state.active_app_key = Some(sess.key.clone());
            let all_sessions = state.sessions.clone();
            (need_routing, sess, muted, is_dual, all_sessions)
        };
        if let Some(eng) = ENGINE.get() {
            if let Some((spk, phn)) = action.0 {
                apply_routing(eng, spk, phn, &action.4);
            }
            if !action.2 {
                sync_mirrors_unlocked(&action.4, action.3, eng);
                eng.set_app_mute_fast(&action.1, true, action.2, action.3);
            } else {
                eng.set_app_mute_fast(&action.1, true, action.2, action.3);
                sync_mirrors_unlocked(&action.4, action.3, eng);
            }
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    // Slider Audífonos de App (X: 360..460)
    if (360..=460).contains(&x) {
        let pct = snap_slider((x - 365) as f32 / 90.0);
        let action = {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            if row_idx >= state.sessions.len() {
                return;
            }
            let mut need_routing = None;
            if !state.phone_active {
                state.phone_active = true;
                need_routing = Some((state.speaker_active, state.phone_active));
            }
            let is_dual = state.speaker_active && state.phone_active;
            let key = state.sessions[row_idx].key.clone();
            state.sessions[row_idx].phn_volume = pct;
            let sess = state.sessions[row_idx].clone();
            state.drag_target = Some(DragTarget::AppPhone(key.clone()));
            state.active_app_key = Some(key);
            let all_sessions = state.sessions.clone();
            (need_routing, sess, is_dual, all_sessions)
        };
        if let Some(eng) = ENGINE.get() {
            if let Some((spk, phn)) = action.0 {
                apply_routing(eng, spk, phn, &action.3);
            }
            eng.set_app_volume_live(&action.1, false, pct, action.2);
            sync_mirrors_unlocked(&action.3, action.2, eng);
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        return;
    }

    // Botón Mute Audífonos de App (X: 489..517)
    if (489..=517).contains(&x) {
        let action = {
            let mut guard = lock_state();
            let Some(state) = guard.as_mut() else { return };
            if row_idx >= state.sessions.len() {
                return;
            }
            let now = unsafe { GetTickCount64() };
            if now.saturating_sub(state.last_click_tick) < 250 {
                return;
            }
            state.last_click_tick = now;
            let mut need_routing = None;
            if !state.phone_active {
                state.phone_active = true;
                need_routing = Some((state.speaker_active, state.phone_active));
            }
            let is_dual = state.speaker_active && state.phone_active;
            state.sessions[row_idx].phn_muted = !state.sessions[row_idx].phn_muted;
            let muted = state.sessions[row_idx].phn_muted;
            let sess = state.sessions[row_idx].clone();
            state.active_app_key = Some(sess.key.clone());
            let all_sessions = state.sessions.clone();
            (need_routing, sess, muted, is_dual, all_sessions)
        };
        if let Some(eng) = ENGINE.get() {
            if let Some((spk, phn)) = action.0 {
                apply_routing(eng, spk, phn, &action.4);
            }
            eng.set_app_mute_fast(&action.1, false, action.2, action.3);
            sync_mirrors_unlocked(&action.4, action.3, eng);
        }
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    }
}

enum DragAction {
    None,
    MasterSpeaker(f32),
    MasterPhone(f32),
    AppSpeaker {
        sess: AppSession,
        pct: f32,
        old_spk: f32,
        is_dual: bool,
        all_sessions: Vec<AppSession>,
    },
    AppPhone {
        sess: AppSession,
        pct: f32,
        is_dual: bool,
        all_sessions: Vec<AppSession>,
    },
}

fn handle_mouse_drag(hwnd: HWND, x: i32) {
    let action = {
        let mut guard = lock_state();
        let Some(state) = guard.as_mut() else { return };
        let Some(target) = state.drag_target.clone() else {
            return;
        };

        match target {
            DragTarget::MasterSpeaker => {
                let pct = snap_slider((x - 105) as f32 / 115.0);
                if (pct - state.speaker_vol).abs() < 0.005 {
                    DragAction::None
                } else {
                    state.speaker_vol = pct;
                    DragAction::MasterSpeaker(pct)
                }
            }
            DragTarget::MasterPhone => {
                let pct = snap_slider((x - 367) as f32 / 115.0);
                if (pct - state.phone_vol).abs() < 0.005 {
                    DragAction::None
                } else {
                    state.phone_vol = pct;
                    DragAction::MasterPhone(pct)
                }
            }
            DragTarget::AppSpeaker(key) => {
                let pct = snap_slider((x - 200) as f32 / 90.0);
                let is_dual = state.speaker_active && state.phone_active;
                if let Some(sess) = state.sessions.iter_mut().find(|s| s.key == key) {
                    let old_spk = sess.spk_volume;
                    if (pct - old_spk).abs() < 0.005 {
                        DragAction::None
                    } else {
                        sess.spk_volume = pct;
                        let sess_clone = sess.clone();
                        let all_sessions = state.sessions.clone();
                        DragAction::AppSpeaker {
                            sess: sess_clone,
                            pct,
                            old_spk,
                            is_dual,
                            all_sessions,
                        }
                    }
                } else {
                    DragAction::None
                }
            }
            DragTarget::AppPhone(key) => {
                let pct = snap_slider((x - 365) as f32 / 90.0);
                let is_dual = state.speaker_active && state.phone_active;
                if let Some(sess) = state.sessions.iter_mut().find(|s| s.key == key) {
                    let old_phn = sess.phn_volume;
                    if (pct - old_phn).abs() < 0.005 {
                        DragAction::None
                    } else {
                        sess.phn_volume = pct;
                        let sess_clone = sess.clone();
                        let all_sessions = state.sessions.clone();
                        DragAction::AppPhone {
                            sess: sess_clone,
                            pct,
                            is_dual,
                            all_sessions,
                        }
                    }
                } else {
                    DragAction::None
                }
            }
        }
    };

    if matches!(action, DragAction::None) {
        return;
    }

    if let Some(eng) = ENGINE.get() {
        let pair = eng.device_pair();
        match action {
            DragAction::MasterSpeaker(pct) => eng.set_master_volume(&pair.speaker_id, pct),
            DragAction::MasterPhone(pct) => eng.set_master_volume(&pair.phone_id, pct),
            DragAction::AppSpeaker {
                sess,
                pct,
                old_spk,
                is_dual,
                all_sessions,
            } => {
                if pct > old_spk {
                    sync_mirrors_unlocked(&all_sessions, is_dual, eng);
                    eng.set_app_volume_live(&sess, true, pct, is_dual);
                } else {
                    eng.set_app_volume_live(&sess, true, pct, is_dual);
                    sync_mirrors_unlocked(&all_sessions, is_dual, eng);
                }
            }
            DragAction::AppPhone {
                sess,
                pct,
                is_dual,
                all_sessions,
            } => {
                eng.set_app_volume_live(&sess, false, pct, is_dual);
                sync_mirrors_unlocked(&all_sessions, is_dual, eng);
            }
            DragAction::None => {}
        }
    }

    unsafe {
        let _ = InvalidateRect(hwnd, None, false);
    }
}

fn paint_ui(hwnd: HWND, hdc: HDC) {
    // Adquirir locks ANTES de crear recursos GDI para evitar fugas si hay contención
    let state_guard = match STATE.try_lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let fonts_guard = match FONTS.try_lock() {
        Ok(g) => g,
        Err(_) => return,
    };
    let Some(fonts) = fonts_guard.as_ref() else {
        return;
    };

    unsafe {
        let mut client_rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut client_rc);
        let w = client_rc.right - client_rc.left;
        let h = client_rc.bottom - client_rc.top;
        if w <= 0 || h <= 0 {
            return;
        }

        let mem_dc = CreateCompatibleDC(hdc);
        let mem_bm = CreateCompatibleBitmap(hdc, w, h);
        let old_bm = SelectObject(mem_dc, mem_bm);
        let old_font = SelectObject(mem_dc, fonts.f_title);

        let bg_brush = CreateSolidBrush(rgb(0x1E, 0x1E, 0x1E));
        FillRect(mem_dc, &client_rc, bg_brush);
        let _ = DeleteObject(bg_brush);

        let _ = SetBkMode(mem_dc, TRANSPARENT);

        if let Some(state) = state_guard.as_ref() {
            // Header
            let _ = SelectObject(mem_dc, fonts.f_title);
            let _ = SetTextColor(mem_dc, rgb(0xFF, 0xFF, 0xFF));
            draw_text(
                mem_dc,
                "Salidas y Mezclador de Audio",
                16,
                14,
                400,
                24,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            // Clock button
            let _ = SelectObject(mem_dc, fonts.f_icon_med);
            let _ = SetTextColor(mem_dc, rgb(0x00, 0xD2, 0xFF));
            draw_text(
                mem_dc,
                "\u{E823}",
                460,
                10,
                34,
                24,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            // Close button
            let _ = SelectObject(mem_dc, fonts.f_icon_med);
            let _ = SetTextColor(mem_dc, rgb(0x9E, 0x9E, 0x9E));
            draw_text(
                mem_dc,
                "\u{E711}",
                496,
                10,
                34,
                24,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            draw_card_button(
                mem_dc,
                16,
                46,
                246,
                70,
                state.speaker_active,
                "\u{E767}",
                &state.devices.speaker_name,
                &state.devices.speaker_adapter,
                fonts.f_icon_large,
                fonts.f_head,
                fonts.f_small,
            );

            draw_card_button(
                mem_dc,
                278,
                46,
                246,
                70,
                state.phone_active,
                "\u{E7F6}",
                &state.devices.phone_name,
                &state.devices.phone_adapter,
                fonts.f_icon_large,
                fonts.f_head,
                fonts.f_small,
            );

            let badge_label;
            let (b_bg, b_fg, b_text) = if state.speaker_active && state.phone_active {
                (
                    rgb(0x0E, 0x47, 0x26),
                    rgb(0x57, 0xD9, 0x82),
                    "● Modo Simultáneo Activo (Salida A + Salida B)",
                )
            } else if state.speaker_active {
                badge_label = format!("Salida activa: {}", state.devices.speaker_name);
                (
                    rgb(0x28, 0x28, 0x28),
                    rgb(0xD0, 0xD0, 0xD0),
                    badge_label.as_str(),
                )
            } else {
                badge_label = format!("Salida activa: {}", state.devices.phone_name);
                (
                    rgb(0x28, 0x28, 0x28),
                    rgb(0xD0, 0xD0, 0xD0),
                    badge_label.as_str(),
                )
            };

            draw_rounded_badge(mem_dc, 110, 124, 320, 24, b_bg, b_fg, b_text, fonts.f_badge);

            draw_master_slider(
                mem_dc,
                16,
                156,
                "\u{E767}",
                "Salida A",
                state.speaker_vol,
                fonts.f_icon_med,
                fonts.f_normal,
                fonts.f_small,
            );
            draw_master_slider(
                mem_dc,
                278,
                156,
                "\u{E7F6}",
                "Salida B",
                state.phone_vol,
                fonts.f_icon_med,
                fonts.f_normal,
                fonts.f_small,
            );

            // Separador horizontal
            let sep_brush = CreateSolidBrush(rgb(0x33, 0x33, 0x33));
            let sep_rc = RECT {
                left: 16,
                top: 192,
                right: 524,
                bottom: 193,
            };
            FillRect(mem_dc, &sep_rc, sep_brush);
            let _ = DeleteObject(sep_brush);

            let _ = SelectObject(mem_dc, fonts.f_col_header);
            let _ = SetTextColor(mem_dc, rgb(0x8A, 0x8A, 0x8A));
            draw_text(
                mem_dc,
                "CONTROL DE APLICACIONES POR PERIFÉRICO",
                16,
                200,
                350,
                16,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            let _ = SetTextColor(mem_dc, rgb(0x9E, 0x9E, 0x9E));
            draw_text(
                mem_dc,
                "APLICACIÓN",
                20,
                224,
                150,
                16,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            draw_text(
                mem_dc,
                "SALIDA A",
                195,
                224,
                155,
                16,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            draw_text(
                mem_dc,
                "SALIDA B",
                360,
                224,
                155,
                16,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );

            let vline_brush = CreateSolidBrush(rgb(0x35, 0x35, 0x35));
            let vline_rc = RECT {
                left: 185,
                top: 222,
                right: 186,
                bottom: 516,
            };
            FillRect(mem_dc, &vline_rc, vline_brush);
            let sub_rc = RECT {
                left: 355,
                top: 222,
                right: 356,
                bottom: 516,
            };
            FillRect(mem_dc, &sub_rc, vline_brush);
            let _ = DeleteObject(vline_brush);

            if state.sessions.is_empty() {
                let _ = SelectObject(mem_dc, fonts.f_normal);
                let _ = SetTextColor(mem_dc, rgb(0x6A, 0x6A, 0x6A));
                draw_text(
                    mem_dc,
                    "No hay aplicaciones reproduciendo audio actualmente.",
                    16,
                    320,
                    508,
                    24,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
            } else {
                for (i, session) in state.sessions.iter().enumerate().take(MAX_VISIBLE_APPS) {
                    let top = 248 + (i as i32) * 38;
                    draw_split_app_row(
                        mem_dc,
                        top,
                        &session.name,
                        session.spk_volume,
                        session.spk_muted,
                        session.phn_volume,
                        session.phn_muted,
                        fonts.f_icon_small,
                        fonts.f_normal,
                        fonts.f_small,
                    );
                }
            }

            let _ = SelectObject(mem_dc, fonts.f_small);
            let _ = SetTextColor(mem_dc, rgb(0x60, 0x60, 0x60));
            draw_text(
                mem_dc,
                "Clic der. en Salida A/B o bandeja para cambiar dispositivos.",
                16,
                532,
                508,
                16,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }

        let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);

        let _ = SelectObject(mem_dc, old_font);
        let _ = SelectObject(mem_dc, old_bm);
        let _ = DeleteObject(mem_bm);
        let _ = DeleteDC(mem_dc);
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_card_button(
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    is_active: bool,
    icon: &str,
    title: &str,
    sub: &str,
    f_icon: HFONT,
    f_title: HFONT,
    f_sub: HFONT,
) {
    let (bg_col, border_col, title_col, icon_col) = if is_active {
        (
            rgb(0x1B, 0x36, 0x5D),
            rgb(0x00, 0x78, 0xD4),
            rgb(0xFF, 0xFF, 0xFF),
            rgb(0x60, 0xCD, 0xFF),
        )
    } else {
        (
            rgb(0x26, 0x26, 0x26),
            rgb(0x38, 0x38, 0x38),
            rgb(0x88, 0x88, 0x88),
            rgb(0x68, 0x68, 0x68),
        )
    };

    let bg_brush = CreateSolidBrush(bg_col);
    let border_pen = CreatePen(PS_SOLID, 2, border_col);
    let old_brush = SelectObject(hdc, bg_brush);
    let old_pen = SelectObject(hdc, border_pen);

    let _ = RoundRect(hdc, x, y, x + w, y + h, 14, 14);

    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(bg_brush);
    let _ = DeleteObject(border_pen);

    let _ = SelectObject(hdc, f_icon);
    let _ = SetTextColor(hdc, icon_col);
    draw_text(
        hdc,
        icon,
        x,
        y + 6,
        w,
        26,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    let _ = SelectObject(hdc, f_title);
    let _ = SetTextColor(hdc, title_col);
    draw_text(
        hdc,
        title,
        x + 8,
        y + 34,
        w - 16,
        18,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    let _ = SelectObject(hdc, f_sub);
    let _ = SetTextColor(hdc, rgb(0x8A, 0x8A, 0x8A));
    draw_text(
        hdc,
        sub,
        x + 8,
        y + 50,
        w - 16,
        14,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_rounded_badge(
    hdc: HDC,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    bg_col: COLORREF,
    fg_col: COLORREF,
    text: &str,
    f_badge: HFONT,
) {
    let brush = CreateSolidBrush(bg_col);
    let old_brush = SelectObject(hdc, brush);
    let pen = CreatePen(PS_NULL, 0, COLORREF(0));
    let old_pen = SelectObject(hdc, pen);

    let _ = RoundRect(hdc, x, y, x + w, y + h, 10, 10);

    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(brush);
    let _ = DeleteObject(pen);

    let _ = SelectObject(hdc, f_badge);
    let _ = SetTextColor(hdc, fg_col);
    draw_text(
        hdc,
        text,
        x,
        y,
        w,
        h,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_master_slider(
    hdc: HDC,
    x: i32,
    y: i32,
    icon: &str,
    name: &str,
    vol: f32,
    f_icon: HFONT,
    f_normal: HFONT,
    f_small: HFONT,
) {
    let _ = SelectObject(hdc, f_icon);
    let _ = SetTextColor(hdc, rgb(0x60, 0xCD, 0xFF));
    draw_text(
        hdc,
        icon,
        x,
        y,
        22,
        20,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    let _ = SelectObject(hdc, f_normal);
    let _ = SetTextColor(hdc, rgb(0xFF, 0xFF, 0xFF));
    draw_text(
        hdc,
        name,
        x + 26,
        y,
        62,
        20,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    let track_w = 115;
    let track_x = x + 89;
    let track_y = y + 8;
    let track_h = 5;

    let track_brush = CreateSolidBrush(rgb(0x40, 0x40, 0x40));
    let track_rc = RECT {
        left: track_x,
        top: track_y,
        right: track_x + track_w,
        bottom: track_y + track_h,
    };
    FillRect(hdc, &track_rc, track_brush);
    let _ = DeleteObject(track_brush);

    let active_w = ((track_w as f32) * vol).round() as i32;
    if active_w > 0 {
        let active_brush = CreateSolidBrush(rgb(0x00, 0x78, 0xD4));
        let active_rc = RECT {
            left: track_x,
            top: track_y,
            right: track_x + active_w,
            bottom: track_y + track_h,
        };
        FillRect(hdc, &active_rc, active_brush);
        let _ = DeleteObject(active_brush);
    }

    let thumb_x = track_x + active_w;
    let thumb_y = track_y + 2;
    let thumb_brush = CreateSolidBrush(rgb(0xFF, 0xFF, 0xFF));
    let thumb_pen = CreatePen(PS_SOLID, 1, rgb(0x00, 0x78, 0xD4));
    let old_brush = SelectObject(hdc, thumb_brush);
    let old_pen = SelectObject(hdc, thumb_pen);
    let _ = RoundRect(
        hdc,
        thumb_x - 6,
        thumb_y - 6,
        thumb_x + 6,
        thumb_y + 6,
        12,
        12,
    );
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(thumb_brush);
    let _ = DeleteObject(thumb_pen);

    let pct_text = format!("{}%", (vol * 100.0).round() as i32);
    let _ = SelectObject(hdc, f_small);
    let _ = SetTextColor(hdc, rgb(0xAA, 0xAA, 0xAA));
    draw_text(
        hdc,
        &pct_text,
        x + 210,
        y + 2,
        36,
        18,
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
    );
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_split_app_row(
    hdc: HDC,
    y: i32,
    name: &str,
    spk_vol: f32,
    spk_muted: bool,
    phn_vol: f32,
    phn_muted: bool,
    f_icon: HFONT,
    f_normal: HFONT,
    f_small: HFONT,
) {
    let _ = SelectObject(hdc, f_icon);
    let _ = SetTextColor(hdc, rgb(0x8A, 0x8A, 0x8A));
    draw_text(
        hdc,
        "\u{E76B}",
        20,
        y + 8,
        16,
        20,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    let _ = SelectObject(hdc, f_normal);
    let _ = SetTextColor(hdc, rgb(0xEE, 0xEE, 0xEE));
    draw_text(
        hdc,
        name,
        40,
        y + 8,
        140,
        20,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    draw_sub_slider(hdc, 200, y, spk_vol, spk_muted, f_icon, f_small);
    draw_sub_slider(hdc, 365, y, phn_vol, phn_muted, f_icon, f_small);
}

unsafe fn draw_sub_slider(
    hdc: HDC,
    x: i32,
    y: i32,
    vol: f32,
    is_muted: bool,
    f_icon: HFONT,
    f_small: HFONT,
) {
    let track_w = 90;
    let track_x = x;
    let track_y = y + 14;
    let track_h = 5;

    let track_brush = CreateSolidBrush(rgb(0x3E, 0x3E, 0x3E));
    let track_rc = RECT {
        left: track_x,
        top: track_y,
        right: track_x + track_w,
        bottom: track_y + track_h,
    };
    FillRect(hdc, &track_rc, track_brush);
    let _ = DeleteObject(track_brush);

    let active_w = ((track_w as f32) * vol).round() as i32;
    if active_w > 0 {
        let fill_col = if is_muted {
            rgb(0x70, 0x70, 0x70)
        } else {
            rgb(0x00, 0x78, 0xD4)
        };
        let active_brush = CreateSolidBrush(fill_col);
        let active_rc = RECT {
            left: track_x,
            top: track_y,
            right: track_x + active_w,
            bottom: track_y + track_h,
        };
        FillRect(hdc, &active_rc, active_brush);
        let _ = DeleteObject(active_brush);
    }

    let thumb_x = track_x + active_w;
    let thumb_y = track_y + 2;
    let thumb_col = if is_muted {
        rgb(0x88, 0x88, 0x88)
    } else {
        rgb(0xFF, 0xFF, 0xFF)
    };
    let thumb_brush = CreateSolidBrush(thumb_col);
    let thumb_pen = CreatePen(PS_NULL, 0, rgb(0, 0, 0));
    let old_brush = SelectObject(hdc, thumb_brush);
    let old_pen = SelectObject(hdc, thumb_pen);
    let _ = RoundRect(
        hdc,
        thumb_x - 5,
        thumb_y - 5,
        thumb_x + 5,
        thumb_y + 5,
        10,
        10,
    );
    let _ = SelectObject(hdc, old_brush);
    let _ = SelectObject(hdc, old_pen);
    let _ = DeleteObject(thumb_brush);
    let _ = DeleteObject(thumb_pen);

    let pct_text = format!("{}%", (vol * 100.0).round() as i32);
    let _ = SelectObject(hdc, f_small);
    let _ = SetTextColor(hdc, rgb(0xAA, 0xAA, 0xAA));
    draw_text(
        hdc,
        &pct_text,
        x + 95,
        y + 8,
        30,
        18,
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
    );

    let (mute_icon, icon_col) = if is_muted {
        ("\u{E74D}", rgb(0xFF, 0x55, 0x55))
    } else {
        ("\u{E74F}", rgb(0x00, 0x78, 0xD4))
    };
    let _ = SelectObject(hdc, f_icon);
    let _ = SetTextColor(hdc, icon_col);
    draw_text(
        hdc,
        mute_icon,
        x + 128,
        y + 7,
        24,
        20,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );
}

unsafe fn create_font(height: i32, bold: bool, is_icon: bool) -> HFONT {
    let weight = if bold { FW_BOLD } else { FW_NORMAL };
    let font_face = if is_icon {
        w!("Segoe MDL2 Assets")
    } else {
        w!("Segoe UI Variable Text")
    };
    CreateFontW(
        -height,
        0,
        0,
        0,
        weight.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        (VARIABLE_PITCH.0 | FF_SWISS.0) as u32,
        font_face,
    )
}

unsafe fn draw_text(
    hdc: HDC,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    format: DRAW_TEXT_FORMAT,
) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut rc = RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    };
    let _ = DrawTextW(hdc, &mut wide, &mut rc, format);
}
