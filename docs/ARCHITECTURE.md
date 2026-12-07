# DualAudioMixer: Arquitectura de Desacoplamiento y Optimización DSP

Este documento describe la arquitectura técnica, el análisis del pipeline de audio en Windows 10/11 (WASAPI) y la solución de ingeniería implementada para lograr el **desacoplamiento físico total e independiente** entre dos salidas de audio (Salida A / Principal y Salida B / Secundaria) en modo simultáneo.

---

## 1. Topología del Pipeline de Audio en Windows (WASAPI)

Para entender cómo resolver el desacoplamiento, es fundamental comprender la posición exacta de cada componente dentro de la pila de audio de Windows (`audioeng.dll`):

```text
[ Aplicación (ej. Opera / Spotify) ]
            │
            ▼
┌───────────────────────────┐
│   ISimpleAudioVolume      │  <-- Control de volumen por aplicación en software
└───────────────────────────┘
            │
            ▼
┌───────────────────────────┐
│ Endpoint Audio Engine Mix │  <-- Mezcla digital de todas las sesiones
└───────────────────────────┘
            │
            ├───► [ AUDCLNT_STREAMFLAGS_LOOPBACK ] (Captura Process Loopback per-PID)
            │
            ▼
┌───────────────────────────┐
│   IAudioEndpointVolume    │  <-- Control maestro de hardware / DAC
└───────────────────────────┘
            │
            ▼
[ Transductor Físico (Salida A / Salida B) ]
```

### Hallazgos Clave de la Arquitectura
1. **`ISimpleAudioVolume` está ANTES del punto de captura Loopback**:
   Cualquier atenuación por aplicación en el dispositivo fuente reduce la amplitud de las muestras PCM capturadas por el repetidor.
2. **`IAudioEndpointVolume` está DESPUÉS del punto de captura Loopback**:
   Modificar el volumen maestro o mutear el hardware del endpoint fuente **no afecta** la captura digital de Loopback (las muestras continúan llegando con amplitud íntegra).
3. **El problema del cero matemático**:
   Si una aplicación en el dispositivo fuente se baja a `0.0` o se mutea mediante `ISimpleAudioVolume`, las muestras PCM se convierten en ceros binarios absolutos ($0.000000$). Ningún multiplicador de software aguas abajo puede amplificar el silencio ($0 \times g = 0$).

---

## 2. Solución de Ingeniería Implementada

### A. Flujo Dinámico con Process Loopback por Aplicación
- Al iniciar (o desde el menú contextual / CLI), `AudioEngine` enumera todos los endpoints de renderizado activos (`IMMDeviceEnumerator::EnumAudioEndpoints`) y selecciona automáticamente el par principal/secundario (o usa los guardados en `HKCU\Software\DualAudioMixer\SpeakerDeviceId` y `PhoneDeviceId`).
- En **Modo Simultáneo**, el endpoint predeterminado del sistema operativo se fija en **Salida A**.
- Hilos dedicados en Rust (`AudioEngine::sync_mirror_routes`) capturan por proceso mediante `AUDCLNT_ACTIVATION_TYPE_PROCESS_LOOPBACK` el audio PCM flotante de 32 bits y lo renderizan en la salida opuesta con ganancia atómica libre de bloqueos (`AtomicU32`).
- Si una aplicación ya reproduce de forma nativa en ambos endpoints, el motor omite el espejo para evitar eco.

### B. Técnica del "Piso de Señal Viva" (Noise Floor Digital)
Para permitir que el usuario baje la salida fuente de una app a `0%` o la mutee sin matar la señal que necesita la segunda salida:
- Cuando el slider de la salida origen baja de `< 2%` o se presiona **Mute** (mientras la salida espejo está activa con volumen `> 1.5%`):
  - En la interfaz gráfica y en `PropertyStore` / registro propio, el valor se guarda como `0.0%` o `Muted`.
  - En la sesión física WASAPI activa en Windows, el volumen se fija en el piso digital seguro:
    $$\text{live\_src} = 0.015 \quad (\approx -36.5\text{ dB})$$
  - A $-36.5\text{ dB}$, la señal en el transductor origen queda prácticamente inaudible, pero las muestras flotantes de 32 bits se mantienen vivas en memoria para el repetidor.

### C. Compensación Inversa de Ganancia DSP en Tiempo Real
El repetidor calcula dinámicamente la ganancia $g$ aplicada a cada frame enviado al destino:

$$g_{\text{dst}} = \frac{V_{\text{dst}}}{\max(V_{\text{src}}, 0.015)}$$

De este modo:

$$\text{Muestra Destino} = (\text{Audio Original} \times \text{live\_src}) \times \left(\frac{V_{\text{dst}}}{\text{live\_src}}\right) = \text{Audio Original} \times V_{\text{dst}}$$

Además, el worker DSP aplica suavizado de subida/bajada por frame y limitación suave (`0.92` peak limiter / `clamp(-0.95, 0.95)`) para evitar clics o saturación al mover sliders en tiempo real.

---

## 3. Persistencia Nivel Sistema (Windows PolicyConfig PropertyStore)

Para conservar el volumen por aplicación al reiniciar o abrir pestañas en navegadores multiproceso (Opera, Chrome, Edge):
- `PropertyStoreMatcher` correlaciona dinámicamente el identificador hardware/pin del endpoint (`PKEY_AudioEndpoint_DevNode` / GUID del dispositivo) con las subkeys de:
  `HKCU\Software\Microsoft\Internet Explorer\LowRegistry\Audio\PolicyConfig\PropertyStore`
- Cada cambio persiste:
  - Valor `3`: Nivel de volumen escalar flotante de 32 bits (offset `8..12`).
  - Valor `5`: Flag booleano de muteo (`u32`, offset `8..12`).
- Adicionalmente, la app persiste sus preferencias y dispositivos seleccionados en `HKCU\Software\DualAudioMixer`.

---

## 4. Binarios de la Suite

- **`DualAudioMixer.exe`**: Interfaz gráfica Win32 GDI con bordes redondeados DWM de Windows 11, icono en bandeja del sistema, selección dinámica de salidas, IPC (`Local\DualAudioMixer_ShowEvent`) y motor WASAPI integrado.
- **`dual_cli.exe`**: Herramienta CLI (`status`, `list-devices`, `set-devices`, `auto-devices`, `set-mode`, `set-app`, `mute-app`, `set-master`).
- **`VolumeDispatcher.exe`**: Despachador opcional de URI `ms-settings:apps-volume` para invocar el panel al abrir el mezclador desde el sistema, con guardia anti-recursión hacia el panel UWP nativo.
- **`list_all_endpoints.exe`**: Utilidad ligera de diagnóstico que lista los endpoints activos de Windows junto a su `FormFactor` y GUID.
