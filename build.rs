fn has_tool_in_path(tool: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| dir.join(tool).is_file()))
        .unwrap_or(false)
}

fn main() {
    println!("cargo:rerun-if-changed=app_icon.ico");
    let is_windows = std::env::var("CARGO_CFG_TARGET_OS")
        .map(|os| os == "windows")
        .unwrap_or(false);
    if !is_windows {
        return;
    }

    let is_msvc = std::env::var("CARGO_CFG_TARGET_ENV")
        .map(|env| env == "msvc")
        .unwrap_or(false);
    let can_compile_res = is_msvc
        || has_tool_in_path("windres.exe")
        || has_tool_in_path("x86_64-w64-mingw32-windres.exe");
    if !can_compile_res {
        return;
    }

    let mut res = winres::WindowsResource::new();
    if std::path::Path::new("app_icon.ico").exists() {
        res.set_icon("app_icon.ico");
    }
    res.set("FileDescription", "DualAudioMixer - Panel Divisor de Audio");
    res.set("ProductName", "DualAudioMixer Suite");
    if let Err(e) = res.compile() {
        println!("cargo:warning=could not compile windows resource: {}", e);
    }
}
