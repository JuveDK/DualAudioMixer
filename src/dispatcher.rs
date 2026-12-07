#![windows_subsystem = "windows"]

use std::env;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const EVENT_NAME_W: PCWSTR = w!("Local\\DualAudioMixer_ShowEvent");
const GUARD_ENV: &str = "DUAL_AUDIO_MIXER_DISPATCH_GUARD";

fn main() {
    let args: Vec<String> = env::args().collect();
    let arg = if args.len() > 1 { &args[1] } else { "" };

    if arg.to_lowercase().contains("apps-volume") {
        // SAFETY: EVENT_NAME_W es un literal nulo-terminado constante y el handle abierto se cierra antes de salir.
        unsafe {
            if let Ok(h_event) = OpenEventW(EVENT_MODIFY_STATE, false, EVENT_NAME_W) {
                let _ = SetEvent(h_event);
                let _ = CloseHandle(h_event);
                return;
            }
        }

        if let Ok(exe_dir) =
            env::current_exe().map(|p| p.parent().unwrap_or(&PathBuf::from(".")).to_path_buf())
        {
            let mixer_path = exe_dir.join("DualAudioMixer.exe");
            if mixer_path.exists() {
                let _ = Command::new(mixer_path)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
                return;
            }
        }
        return;
    }

    // Guardia anti-recursión: evita fork-bomb si HKCU\Software\Classes\ms-settings apunta a este binario
    if env::var_os(GUARD_ENV).is_some() {
        return;
    }
    env::set_var(GUARD_ENV, "1");

    // Abrir la app UWP nativa de Configuración directamente sin pasar de nuevo por el protocolo ms-settings
    let _ = Command::new("explorer.exe")
        .arg("shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();

    // Si el argumento no es ms-settings:, passthrough seguro con ShellExecuteW
    if !arg.is_empty() && !arg.to_lowercase().starts_with("ms-settings:") {
        let uri_wide: Vec<u16> = arg.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: uri_wide contiene una cadena UTF-16 terminada en cero válida mientras ShellExecuteW la lee.
        unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(uri_wide.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            );
        }
    }
}
