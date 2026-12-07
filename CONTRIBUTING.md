# Guía para Contribuir a DualAudioMixer

¡Gracias por querer mejorar **DualAudioMixer**! Toda contribución de la comunidad es bienvenida: reportes de errores, mejoras en la detección de hardware de audio, optimizaciones DSP, documentación o nuevas funciones.

---

## 1. Requisitos del Entorno

- **Sistema Operativo:** Windows 10 (20H1+) o Windows 11 (x64)
- **Toolchain de Rust:** `stable` (vía [rustup](https://rustup.rs/), recomendado `x86_64-pc-windows-msvc` para compilar recursos `.ico` con `rc.exe`, aunque también compila con `x86_64-pc-windows-gnu`).
- **Git:** 2.30+

---

## 2. Estructura del Proyecto

```text
DualAudioMixer/
├── src/
│   ├── main.rs               # GUI Win32/DWM, bandeja del sistema e IPC
│   ├── audio.rs              # Motor WASAPI, Process Loopback, DSP y PropertyStore
│   ├── dual_cli.rs           # Interfaz de línea de comandos (dual_cli)
│   ├── dispatcher.rs         # Interceptor opcional ms-settings:apps-volume
│   └── list_all_endpoints.rs # Utilidad de diagnóstico de endpoints activos
├── docs/
│   └── ARCHITECTURE.md       # Diseño del pipeline WASAPI y matemáticas DSP
├── install.ps1               # Instalador en una línea para Windows
├── uninstall.ps1             # Desinstalador limpio para Windows
├── build.rs                  # Embedding de app_icon.ico y metadatos Win32
└── Cargo.toml                # Manifiesto y features exactas de `windows` 0.58
```

---

## 3. Flujo de Desarrollo Local

```powershell
# 1. Haz un fork y clona tu copia
git clone https://github.com/TU_USUARIO/DualAudioMixer.git
cd DualAudioMixer

# 2. Ejecuta pruebas unitarias
cargo test --all-targets

# 3. Verifica formato y lint estricto
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings

# 4. Compila binarios optimizados
cargo build --release
```

---

## 4. Reglas de Calidad para Pull Requests

1. **Seguridad en bloques `unsafe`:** Todo nuevo bloque o función `unsafe` (Win32 / COM / WASAPI) debe incluir un comentario `// SAFETY:` explicando qué invariantes de memoria, punteros o ciclos de vida COM garantizan la seguridad.
2. **Sin rutas ni GUIDs personales:** Nunca dejes rutas locales (`C:\Users\...`) ni GUIDs de hardware propios en el código fuente.
3. **Pruebas:** Si modificas lógica de enrutamiento, scoring de endpoints, DSP o parsing en `src/audio.rs` / `src/dual_cli.rs`, agrega pruebas unitarias bajo `#[cfg(test)]`.
4. **PRs enfocados:** Mantén cada Pull Request acotado a un problema o mejora concreta y describe cómo probarlo en Windows.

---

## 5. Reportar Problemas

Si algo falla en tu tarjeta de sonido, DAC USB o auriculares Bluetooth:
1. Ejecuta `dual_cli list-devices` (o `list_all_endpoints.exe`) y copia la salida.
2. Abre un Issue usando la plantilla **Reporte de Error** indicando versión de Windows y modelo de hardware de audio.
