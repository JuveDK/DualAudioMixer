# DualAudioMixer

**Panel Divisor de Audio y Mezclador por Aplicación en tiempo real para Windows 10/11**, escrito en Rust nativo (`Win32` + `DWM` + `WASAPI Process Loopback`).

Permite enviar audio simultáneamente a **dos salidas independientes** (por ejemplo **Parlantes + Audífonos**, **USB DAC + Bluetooth**, etc.), controlar el volumen y muteo de cada aplicación por separado en ambas salidas e incluso bajar o mutear una salida al **0%** sin silenciar la otra.

![Vista del panel DualAudioMixer](docs/preview.png)

---

## Características Principales

- **Audio simultáneo real por aplicación (`WASAPI Process Loopback`)**: Duplica cada flujo por PID con latencia ultrabaja y sin duplicar apps que ya suenan en ambos dispositivos.
- **Desacoplamiento físico completo (0% / Mute independiente)**: Mantiene un piso digital de `-36.5 dB` (`0.015`) en la sesión origen cuando se silencia la salida espejo, compensado en tiempo real con ganancia inversa (`V_dst / live_src`) y limitador suave sin clics.
- **Autodetección universal de dispositivos**: Funciona en cualquier PC con Windows sin configuración previa; permite elegir, intercambiar o autodetectar **Salida A** y **Salida B** con clic derecho en las tarjetas o desde el icono de la bandeja.
- **Interfaz nativa Win32/DWM + CLI**: Flyout estilo Windows 11 con persistencia en `PropertyStore`, además de `dual_cli.exe` para automatización y atajos.
- **Cero dependencias pesadas**: Binarios nativos en Rust puro, sin Electron, sin GC y sin procesos innecesarios.

---

## Descarga e Instalación en Una Línea (Windows 10/11)

Abre **PowerShell** y ejecuta:

```powershell
irm https://raw.githubusercontent.com/JuveDK/DualAudioMixer/main/install.ps1 | iex
```

El instalador descarga el último release para Windows x64, lo instala en `%LOCALAPPDATA%\DualAudioMixer`, agrega `dual_cli` a tu `PATH` de usuario, crea el acceso directo en el Menú Inicio y abre el panel en la bandeja del sistema.

### Opciones avanzadas de instalación

```powershell
# Iniciar minimizado automáticamente con Windows:
$env:DAM_STARTUP = "1"; irm https://raw.githubusercontent.com/JuveDK/DualAudioMixer/main/install.ps1 | iex

# Compilar directamente desde el código fuente (requiere Rust/Cargo y Git):
$env:DAM_FROM_SOURCE = "1"; irm https://raw.githubusercontent.com/JuveDK/DualAudioMixer/main/install.ps1 | iex
```

### Desinstalación en una línea

```powershell
irm https://raw.githubusercontent.com/JuveDK/DualAudioMixer/main/uninstall.ps1 | iex
```

---

## Uso Rápido

### Panel Gráfico (`DualAudioMixer.exe`)
- **Clic izquierdo en Salida A / Salida B**: Activa salida única o **Modo Simultáneo (A + B)**.
- **Clic derecho en Salida A / Salida B** (o en el **icono de la bandeja**): Permite seleccionar cualquier dispositivo de audio activo, intercambiar `A ↔ B` o autodetectar salidas.
- **Sliders y Mute por aplicación**: Ajustan el volumen independiente en cada salida y persisten en Windows `PolicyConfig\PropertyStore`.

### Línea de Comandos (`dual_cli.exe`)

```powershell
dual_cli status
dual_cli list-devices
dual_cli set-devices 0 1
dual_cli auto-devices
dual_cli set-mode dual       # dual | spk | phn
dual_cli set-master spk 75   # spk | phn (0..100)
dual_cli set-app opera phn 50
dual_cli mute-app spotify spk 1
```

---

## Compilar desde el Código Fuente

Requisitos: Windows 10/11 (x64) y [Rust stable](https://rustup.rs/).

```powershell
git clone https://github.com/JuveDK/DualAudioMixer.git
cd DualAudioMixer
cargo test --all-targets
cargo build --release
```

Los binarios generados quedan en `target\release\`:
- `DualAudioMixer.exe` — Panel y demonio de audio en bandeja.
- `dual_cli.exe` — Control y diagnóstico desde consola.
- `VolumeDispatcher.exe` — Despachador opcional para `ms-settings:apps-volume`.
- `list_all_endpoints.exe` — Listado rápido de endpoints WASAPI activos.

---

## Documentación Técnica y Comunidad

- [Arquitectura WASAPI y DSP](docs/ARCHITECTURE.md)
- [Guía para Contribuir](CONTRIBUTING.md)
- [Código de Conducta](CODE_OF_CONDUCT.md)
- [Reportar un bug o sugerir una mejora](https://github.com/JuveDK/DualAudioMixer/issues)

---

## Licencia

Distribuido bajo licencia [MIT](LICENSE).
