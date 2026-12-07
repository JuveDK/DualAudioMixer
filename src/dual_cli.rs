#![allow(non_snake_case)]
#![allow(dead_code)]

mod audio;

use audio::{AudioEngine, DevicePair, EndpointInfo, DUAL_FLOOR_SPK};
use std::env;
use std::ffi::c_void;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Registry::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_RELOAD_STATE: u32 = WM_USER + 105;

fn main() -> Result<()> {
    // SAFETY: Inicialización COM en hilo principal y balanceo con CoUninitialize al salir.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let res = run_cli();

    // SAFETY: CoUninitialize emparejado con CoInitializeEx anterior.
    unsafe {
        CoUninitialize();
    }
    res
}

fn run_cli() -> Result<()> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        print_usage();
        return Ok(());
    }

    match args[1].to_lowercase().as_str() {
        "status" => cmd_status()?,
        "list-devices" | "devices" => cmd_list_devices(),
        "set-devices" => {
            if args.len() < 4 {
                println!(
                    "Error: uso: dual_cli set-devices <spk_id|index|name> <phn_id|index|name>"
                );
                return Ok(());
            }
            cmd_set_devices(&args[2], &args[3]);
        }
        "auto-devices" => cmd_auto_devices(),
        "set-mode" => {
            if args.len() < 3 {
                println!("Error: falta modo (dual, spk, phn)");
                return Ok(());
            }
            cmd_set_mode(&args[2])?;
        }
        "set-app" => {
            if args.len() < 5 {
                println!("Error: uso: dual_cli set-app <app_name> <spk|phn> <0-100>");
                return Ok(());
            }
            let vol: f32 = match args[4].parse::<f32>() {
                Ok(v) => (v / 100.0).clamp(0.0, 1.0),
                Err(_) => {
                    println!(
                        "Error: volumen inválido '{}'. Usa un número entre 0 y 100.",
                        args[4]
                    );
                    return Ok(());
                }
            };
            cmd_set_app(&args[2], &args[3], vol)?;
        }
        "mute-app" => {
            if args.len() < 5 {
                println!("Error: uso: dual_cli mute-app <app_name> <spk|phn> <1|0>");
                return Ok(());
            }
            let muted = args[4] == "1" || args[4].eq_ignore_ascii_case("true");
            cmd_mute_app(&args[2], &args[3], muted)?;
        }
        "set-master" => {
            if args.len() < 4 {
                println!("Error: uso: dual_cli set-master <spk|phn> <0-100>");
                return Ok(());
            }
            let vol: f32 = match args[3].parse::<f32>() {
                Ok(v) => (v / 100.0).clamp(0.0, 1.0),
                Err(_) => {
                    println!(
                        "Error: volumen inválido '{}'. Usa un número entre 0 y 100.",
                        args[3]
                    );
                    return Ok(());
                }
            };
            cmd_set_master(&args[2], vol)?;
        }
        _ => print_usage(),
    }

    Ok(())
}

fn print_usage() {
    println!("=== DUAL AUDIO MIXER CLI ===");
    println!("Uso:");
    println!("  dual_cli status");
    println!("  dual_cli list-devices");
    println!("  dual_cli set-devices <spk_id|index|name> <phn_id|index|name>");
    println!("  dual_cli auto-devices");
    println!("  dual_cli set-mode <dual | spk | phn>");
    println!("  dual_cli set-app <app_name> <spk | phn> <0-100>");
    println!("  dual_cli mute-app <app_name> <spk | phn> <1 | 0>");
    println!("  dual_cli set-master <spk | phn> <0-100>");
}

fn parse_device_target(dev_name: &str, pair: &DevicePair) -> Option<(bool, String)> {
    match dev_name.to_lowercase().as_str() {
        "spk" | "speaker" | "a" => Some((true, pair.speaker_id.clone())),
        "phn" | "phone" | "headphones" | "b" => Some((false, pair.phone_id.clone())),
        _ => None,
    }
}

fn resolve_endpoint_arg<'a>(
    endpoints: &'a [EndpointInfo],
    query: &str,
) -> Option<&'a EndpointInfo> {
    if let Ok(idx) = query.parse::<usize>() {
        if let Some(ep) = endpoints.get(idx) {
            return Some(ep);
        }
    }
    let q_lower = query.to_lowercase();
    endpoints
        .iter()
        .find(|e| e.id.eq_ignore_ascii_case(query))
        .or_else(|| {
            endpoints
                .iter()
                .find(|e| e.friendly_name.to_lowercase().contains(&q_lower))
        })
}

fn cmd_list_devices() {
    let engine = AudioEngine::new();
    let pair = engine.device_pair();
    let endpoints = AudioEngine::list_render_endpoints();
    println!(
        "=== DISPOSITIVOS DE SALIDA ACTIVOS ({}) ===",
        endpoints.len()
    );
    for (idx, ep) in endpoints.iter().enumerate() {
        let mut tags = Vec::new();
        if ep.is_default {
            tags.push("DEFAULT");
        }
        if ep.id.eq_ignore_ascii_case(&pair.speaker_id) {
            tags.push("SALIDA_A");
        }
        if ep.id.eq_ignore_ascii_case(&pair.phone_id) {
            tags.push("SALIDA_B");
        }
        let tag_str = if tags.is_empty() {
            String::new()
        } else {
            format!(" [{}]", tags.join(", "))
        };
        println!(
            "  [{}] {} ({}){}\n      ID: {}",
            idx,
            ep.friendly_name,
            AudioEngine::format_form_factor(ep.form_factor),
            tag_str,
            ep.id
        );
    }
}

fn cmd_set_devices(spk_query: &str, phn_query: &str) {
    let endpoints = AudioEngine::list_render_endpoints();
    let Some(spk) = resolve_endpoint_arg(&endpoints, spk_query) else {
        println!(
            "Error: no se encontró dispositivo Salida A para '{}'. Usa `dual_cli list-devices`.",
            spk_query
        );
        return;
    };
    let Some(phn) = resolve_endpoint_arg(&endpoints, phn_query) else {
        println!(
            "Error: no se encontró dispositivo Salida B para '{}'. Usa `dual_cli list-devices`.",
            phn_query
        );
        return;
    };
    if spk.id.eq_ignore_ascii_case(&phn.id) {
        println!("Error: Salida A y Salida B deben ser dispositivos distintos.");
        return;
    }

    let engine = AudioEngine::new();
    if let Some(pair) = engine.set_device_pair(&spk.id, &phn.id) {
        println!("Dispositivos actualizados:");
        println!("  Salida A: {} [{}]", pair.speaker_name, pair.speaker_id);
        println!("  Salida B: {} [{}]", pair.phone_name, pair.phone_id);
        notify_gui_reload();
    }
}

fn cmd_auto_devices() {
    let engine = AudioEngine::new();
    let pair = engine.auto_detect_devices();
    println!("Dispositivos autodetectados:");
    println!("  Salida A: {} [{}]", pair.speaker_name, pair.speaker_id);
    println!("  Salida B: {} [{}]", pair.phone_name, pair.phone_id);
    notify_gui_reload();
}

fn is_dual_mode_active() -> bool {
    // SAFETY: Lectura de DWORD en HKCU\Software\DualAudioMixer.
    unsafe {
        let mut hkey = HKEY::default();
        let mut dual: u32 = 0;
        let mut sz = 4u32;
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\DualAudioMixer"),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegQueryValueExW(
                hkey,
                w!("DualMode"),
                None,
                None,
                Some(&mut dual as *mut _ as *mut u8),
                Some(&mut sz),
            );
            let _ = RegCloseKey(hkey);
        }
        dual == 1
    }
}

fn notify_gui_reload() {
    // SAFETY: FindWindowW + PostMessageW asíncrono sobre ventana de la app si existe.
    unsafe {
        if let Ok(hwnd) = FindWindowW(w!("DualAudioMixerRustFlyout"), PCWSTR::null()) {
            if !hwnd.0.is_null() {
                let _ = PostMessageW(hwnd, WM_RELOAD_STATE, WPARAM(0), LPARAM(0));
                println!("  [IPC] Señal enviada a DualAudioMixer (HWND {:?})", hwnd.0);
            }
        }
    }
}

fn cmd_set_master(dev_name: &str, vol: f32) -> Result<()> {
    let engine = AudioEngine::new();
    let pair = engine.device_pair();
    let Some((_, dev_id)) = parse_device_target(dev_name, &pair) else {
        println!(
            "Error: dispositivo desconocido '{}'. Usa spk o phn.",
            dev_name
        );
        return Ok(());
    };
    if dev_id.is_empty() {
        println!("Error: no hay dispositivo configurado para '{}'.", dev_name);
        return Ok(());
    }
    engine.set_master_volume(&dev_id, vol);
    println!("Master {} establecido a {:.1}%", dev_name, vol * 100.0);
    notify_gui_reload();
    Ok(())
}

fn cmd_set_mode(mode: &str) -> Result<()> {
    let engine = AudioEngine::new();
    let pair = engine.device_pair();
    let (spk, phn, dual, dev_target) = match mode.to_lowercase().as_str() {
        "dual" | "both" => {
            if !pair.has_dual_devices() {
                println!("Error: se necesitan al menos 2 salidas activas para Modo Dual.");
                return Ok(());
            }
            (1u32, 1u32, 1u32, pair.speaker_id.as_str())
        }
        "spk" | "speaker" => (1, 0, 0, pair.speaker_id.as_str()),
        "phn" | "phone" => {
            if pair.phone_id.is_empty() {
                println!("Error: no hay Salida B configurada.");
                return Ok(());
            }
            (0, 1, 0, pair.phone_id.as_str())
        }
        _ => {
            println!("Modo desconocido '{}'. Usa dual, spk o phn.", mode);
            return Ok(());
        }
    };

    // SAFETY: Escritura de DWORDs en HKCU\Software\DualAudioMixer.
    unsafe {
        let mut hkey = HKEY::default();
        if RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\DualAudioMixer"),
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
            let _ = RegSetValueExW(
                hkey,
                w!("SpeakerActive"),
                0,
                REG_DWORD,
                Some(&spk.to_le_bytes()),
            );
            let _ = RegSetValueExW(
                hkey,
                w!("PhoneActive"),
                0,
                REG_DWORD,
                Some(&phn.to_le_bytes()),
            );
            let _ = RegSetValueExW(
                hkey,
                w!("DualMode"),
                0,
                REG_DWORD,
                Some(&dual.to_le_bytes()),
            );
            let _ = RegCloseKey(hkey);
            println!(
                "Modo guardado en registro: SPK={} PHN={} DUAL={}",
                spk, phn, dual
            );
        }
    }

    let _ = engine.set_default_device(dev_target);
    println!(
        "Endpoint predeterminado cambiado a: {}",
        if dev_target.eq_ignore_ascii_case(&pair.speaker_id) {
            format!("{} (Salida A)", pair.speaker_name)
        } else {
            format!("{} (Salida B)", pair.phone_name)
        }
    );
    notify_gui_reload();
    Ok(())
}

fn cmd_set_app(app_name: &str, dev_type: &str, vol: f32) -> Result<()> {
    let engine = AudioEngine::new();
    let pair = engine.device_pair();
    let Some((is_spk, dev_id)) = parse_device_target(dev_type, &pair) else {
        println!(
            "Error: dispositivo desconocido '{}'. Usa spk o phn.",
            dev_type
        );
        return Ok(());
    };
    let vol = vol.clamp(0.0, 1.0);
    let key = app_name
        .to_lowercase()
        .strip_suffix(".exe")
        .unwrap_or(&app_name.to_lowercase())
        .to_string();

    let app_lower = app_name.to_lowercase();
    let entries = engine.scan_property_store();
    let mut updated = false;
    for e in entries {
        let e_key = e.exe_name.to_lowercase();
        let e_clean = e_key.strip_suffix(".exe").unwrap_or(&e_key);
        if (e_clean == key || e_key == app_lower) && ((is_spk && e.is_spk) || (!is_spk && e.is_phn))
        {
            AudioEngine::set_property_store_volume(&e.subkey, vol);
            println!(
                "  Actualizado PropertyStore [{}] {} -> {:.1}%",
                e.subkey,
                if is_spk { "SPK" } else { "PHN" },
                vol * 100.0
            );
            updated = true;
        }
    }
    if !updated {
        println!(
            "  No se encontró subkey existente en PropertyStore para '{}' en {}.",
            app_name, dev_type
        );
    }

    let is_dual = is_dual_mode_active();
    let (s_v, s_m, p_v, p_m) =
        AudioEngine::load_app_persisted_state(&key).unwrap_or((1.0, false, 1.0, false));

    if is_spk {
        let live_vol = if is_dual && (s_m || vol < 0.02) {
            DUAL_FLOOR_SPK
        } else {
            vol
        };
        engine.set_live_session_volume_and_mute(&key, &dev_id, Some(live_vol), None);
        AudioEngine::save_app_persisted_state(&key, vol, s_m, p_v, p_m);
    } else {
        if !is_dual {
            engine.set_live_session_volume_and_mute(&key, &dev_id, Some(vol), None);
        }
        AudioEngine::save_app_persisted_state(&key, s_v, s_m, vol, p_m);
    }

    notify_gui_reload();
    Ok(())
}

fn cmd_mute_app(app_name: &str, dev_type: &str, muted: bool) -> Result<()> {
    let engine = AudioEngine::new();
    let pair = engine.device_pair();
    let Some((is_spk, dev_id)) = parse_device_target(dev_type, &pair) else {
        println!(
            "Error: dispositivo desconocido '{}'. Usa spk o phn.",
            dev_type
        );
        return Ok(());
    };
    let key = app_name
        .to_lowercase()
        .strip_suffix(".exe")
        .unwrap_or(&app_name.to_lowercase())
        .to_string();

    let app_lower = app_name.to_lowercase();
    let entries = engine.scan_property_store();
    for e in entries {
        let e_key = e.exe_name.to_lowercase();
        let e_clean = e_key.strip_suffix(".exe").unwrap_or(&e_key);
        if (e_clean == key || e_key == app_lower) && ((is_spk && e.is_spk) || (!is_spk && e.is_phn))
        {
            AudioEngine::set_property_store_mute(&e.subkey, muted);
            println!(
                "  Mute PropertyStore [{}] {} -> {}",
                e.subkey,
                if is_spk { "SPK" } else { "PHN" },
                muted
            );
        }
    }

    let is_dual = is_dual_mode_active();
    let (s_v, s_m, p_v, p_m) =
        AudioEngine::load_app_persisted_state(&key).unwrap_or((1.0, false, 1.0, false));

    if is_spk {
        if is_dual {
            let live_vol = if muted || s_v < 0.02 {
                DUAL_FLOOR_SPK
            } else {
                s_v
            };
            engine.set_live_session_volume_and_mute(&key, &dev_id, Some(live_vol), Some(false));
        } else {
            engine.set_live_session_volume_and_mute(&key, &dev_id, Some(s_v), Some(muted));
        }
        AudioEngine::save_app_persisted_state(&key, s_v, muted, p_v, p_m);
    } else {
        if !is_dual {
            engine.set_live_session_volume_and_mute(&key, &dev_id, None, Some(muted));
        }
        AudioEngine::save_app_persisted_state(&key, s_v, s_m, p_v, muted);
    }

    notify_gui_reload();
    Ok(())
}

fn cmd_status() -> Result<()> {
    let engine = AudioEngine::new();
    let pair = engine.device_pair();

    // SAFETY: Consulta COM de solo lectura al endpoint predeterminado.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;

        println!("=== ESTADO DE AUDIO DEL SISTEMA ===");
        if let Ok(def) = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) {
            if let Ok(pw) = def.GetId() {
                let id = pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pw.0 as *const c_void));
                let name = if id.eq_ignore_ascii_case(&pair.speaker_id) {
                    format!("{} (Salida A)", pair.speaker_name)
                } else if id.eq_ignore_ascii_case(&pair.phone_id) {
                    format!("{} (Salida B)", pair.phone_name)
                } else {
                    "Otro".to_string()
                };
                println!("Default Audio Endpoint: {} [{}]", name, id);
            }
        }

        let mut hkey = HKEY::default();
        let (mut s, mut p, mut d) = (0u32, 0u32, 0u32);
        let mut sz = 4u32;
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\DualAudioMixer"),
            0,
            KEY_READ,
            &mut hkey,
        )
        .is_ok()
        {
            let _ = RegQueryValueExW(
                hkey,
                w!("SpeakerActive"),
                None,
                None,
                Some(&mut s as *mut _ as *mut u8),
                Some(&mut sz),
            );
            sz = 4;
            let _ = RegQueryValueExW(
                hkey,
                w!("PhoneActive"),
                None,
                None,
                Some(&mut p as *mut _ as *mut u8),
                Some(&mut sz),
            );
            sz = 4;
            let _ = RegQueryValueExW(
                hkey,
                w!("DualMode"),
                None,
                None,
                Some(&mut d as *mut _ as *mut u8),
                Some(&mut sz),
            );
            let _ = RegCloseKey(hkey);
        }
        println!("\nConfiguración DualAudioMixer:");
        println!(
            "  SpeakerActive: {} | PhoneActive: {} | DualMode: {}",
            s == 1,
            p == 1,
            d == 1
        );
        println!("  Salida A: {} [{}]", pair.speaker_name, pair.speaker_id);
        println!("  Salida B: {} [{}]", pair.phone_name, pair.phone_id);
        println!(
            "  Master Salida A: {:.1}%",
            engine.get_master_volume(&pair.speaker_id) * 100.0
        );
        println!(
            "  Master Salida B: {:.1}%",
            engine.get_master_volume(&pair.phone_id) * 100.0
        );

        println!("\nAplicaciones Detectadas por DualAudioMixer:");
        for sess in engine.get_app_sessions() {
            println!(
                "    {:20} (PID {:5}) | A: {:>5.1}% (mute:{:5}) | B: {:>5.1}% (mute:{:5}) | Subkeys: A={}, B={}",
                sess.name,
                sess.pid,
                sess.spk_volume * 100.0,
                sess.spk_muted,
                sess.phn_volume * 100.0,
                sess.phn_muted,
                sess.spk_subkeys.len(),
                sess.phn_subkeys.len()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_endpoint_by_index_id_and_partial_name() {
        let eps = vec![
            EndpointInfo {
                id: "{0.0.0.00000000}.{1111}".to_string(),
                friendly_name: "Altavoces (Realtek Audio)".to_string(),
                short_name: "Altavoces".to_string(),
                adapter_name: "Realtek Audio".to_string(),
                form_factor: 1,
                devnode_hint: String::new(),
                is_default: true,
            },
            EndpointInfo {
                id: "{0.0.0.00000000}.{2222}".to_string(),
                friendly_name: "Headphones (USB DAC)".to_string(),
                short_name: "Headphones".to_string(),
                adapter_name: "USB DAC".to_string(),
                form_factor: 3,
                devnode_hint: String::new(),
                is_default: false,
            },
        ];

        assert_eq!(
            resolve_endpoint_arg(&eps, "0").unwrap().id,
            "{0.0.0.00000000}.{1111}"
        );
        assert_eq!(
            resolve_endpoint_arg(&eps, "1").unwrap().id,
            "{0.0.0.00000000}.{2222}"
        );
        assert_eq!(
            resolve_endpoint_arg(&eps, "usb dac").unwrap().id,
            "{0.0.0.00000000}.{2222}"
        );
        assert_eq!(
            resolve_endpoint_arg(&eps, "{0.0.0.00000000}.{1111}")
                .unwrap()
                .short_name,
            "Altavoces"
        );
        assert!(resolve_endpoint_arg(&eps, "nonexistent").is_none());
    }
}
