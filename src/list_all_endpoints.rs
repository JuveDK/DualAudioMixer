#![allow(non_snake_case)]
#![allow(dead_code)]

mod audio;

use audio::AudioEngine;
use windows::core::*;
use windows::Win32::System::Com::*;

fn main() -> Result<()> {
    // SAFETY: Inicialización COM en hilo principal y balanceo con CoUninitialize.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }

    let endpoints = AudioEngine::list_render_endpoints();
    println!("Active Render Endpoints (count={}):", endpoints.len());
    for (i, ep) in endpoints.iter().enumerate() {
        let def_tag = if ep.is_default { " [DEFAULT]" } else { "" };
        println!(
            "  [{}] {} ({}){}\n      ID: {}",
            i,
            ep.friendly_name,
            AudioEngine::format_form_factor(ep.form_factor),
            def_tag,
            ep.id
        );
    }

    // SAFETY: CoUninitialize emparejado con CoInitializeEx anterior.
    unsafe {
        CoUninitialize();
    }
    Ok(())
}
