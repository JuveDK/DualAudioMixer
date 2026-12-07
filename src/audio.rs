#![allow(non_snake_case)]
#![allow(dead_code)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::core::*;
use windows::Win32::Devices::FunctionDiscovery::{
    PKEY_DeviceInterface_FriendlyName, PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName,
};
use windows::Win32::Foundation::*;
use windows::Win32::Media::Audio::Endpoints::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{
    PropVariantToBSTR, PropVariantToUInt32WithDefault,
};
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};

pub const DUAL_FLOOR_SPK: f32 = 0.015; // ~-36.5 dB: mantiene señal viva en loopback

const REG_APP_KEY_W: PCWSTR = w!("Software\\DualAudioMixer");
const PKEY_AUDIO_ENDPOINT_DEVNODE: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x233164c8_1b2c_4c7d_bc68_b671687a2567),
    pid: 1,
};

const CLSID_POLICY_CONFIG: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);
const PROP_STORE_PATH: &str =
    "Software\\Microsoft\\Internet Explorer\\LowRegistry\\Audio\\PolicyConfig\\PropertyStore";
const PROP_STORE_PATH_W: PCWSTR =
    w!("Software\\Microsoft\\Internet Explorer\\LowRegistry\\Audio\\PolicyConfig\\PropertyStore");
const PROP_GUID_SUBKEY: &str = "{219ED5A0-9CBF-4F3A-B927-37C9E5C5F14F}";

const WAVE_FORMAT_IEEE_FLOAT_TAG: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE_TAG: u16 = 0xFFFE;
const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
    GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

const STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
const STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const STREAMFLAGS_SRC_DEFAULT_QUALITY: u32 = 0x0800_0000;

// SAFETY: Interfaz COM interna PolicyConfig; el caller garantiza punteros válidos en cada llamada.
#[windows::core::interface("F8679F50-850A-41CF-9C72-430F290290C8")]
pub unsafe trait IPolicyConfig: windows::core::IUnknown {
    // SAFETY: Requiere pwstrdevid NUL-terminado y ppformat no nulo.
    unsafe fn GetMixFormat(&self, pwstrdevid: PCWSTR, ppformat: *mut *mut c_void) -> HRESULT;
    // SAFETY: Requiere pwstrdevid NUL-terminado y ppformat no nulo.
    unsafe fn GetDeviceFormat(
        &self,
        pwstrdevid: PCWSTR,
        bdefault: i32,
        ppformat: *mut *mut c_void,
    ) -> HRESULT;
    // SAFETY: Requiere pwstrdevid NUL-terminado válido.
    unsafe fn ResetDeviceFormat(&self, pwstrdevid: PCWSTR) -> HRESULT;
    // SAFETY: Requiere pwstrdevid y formatos WAVEFORMATEX válidos o nulos según contrato COM.
    unsafe fn SetDeviceFormat(
        &self,
        pwstrdevid: PCWSTR,
        pendpointformat: *const c_void,
        pmixformat: *const c_void,
    ) -> HRESULT;
    // SAFETY: Requiere pwstrdevid válido y punteros de salida válidos.
    unsafe fn GetProcessingPeriod(
        &self,
        pwstrdevid: PCWSTR,
        bdefault: i32,
        pmftdefaultperiod: *mut i64,
        pmftminimumperiod: *mut i64,
    ) -> HRESULT;
    // SAFETY: Requiere pwstrdevid válido y pmftperiod legible.
    unsafe fn SetProcessingPeriod(&self, pwstrdevid: PCWSTR, pmftperiod: *const i64) -> HRESULT;
    // SAFETY: Requiere pwstrdevid y pmode válidos.
    unsafe fn GetShareMode(&self, pwstrdevid: PCWSTR, pmode: *mut i32) -> HRESULT;
    // SAFETY: Requiere pwstrdevid NUL-terminado válido.
    unsafe fn SetShareMode(&self, pwstrdevid: PCWSTR, mode: i32) -> HRESULT;
    // SAFETY: Requiere pwstrdevid, key y pv válidos.
    unsafe fn GetPropertyValue(
        &self,
        pwstrdevid: PCWSTR,
        key: *const GUID,
        pv: *mut *mut c_void,
    ) -> HRESULT;
    // SAFETY: Requiere pwstrdevid, key y pv válidos.
    unsafe fn SetPropertyValue(
        &self,
        pwstrdevid: PCWSTR,
        key: *const GUID,
        pv: *const c_void,
    ) -> HRESULT;
    // SAFETY: Requiere pwstrdevid NUL-terminado válido y role válido.
    unsafe fn SetDefaultEndpoint(&self, pwstrdevid: PCWSTR, role: ERole) -> HRESULT;
    // SAFETY: Requiere pwstrdevid NUL-terminado válido.
    unsafe fn SetEndpointVisibility(&self, pwstrdevid: PCWSTR, bvisible: i32) -> HRESULT;
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppSession {
    pub key: String,
    pub exe_name: String,
    pub name: String,
    pub pid: u32,
    pub spk_pids: Vec<u32>,
    pub phn_pids: Vec<u32>,
    pub live_on_spk: bool,
    pub live_on_phn: bool,
    pub has_spk_session: bool,
    pub has_phn_session: bool,
    pub spk_volume: f32,
    pub spk_muted: bool,
    pub spk_subkeys: Vec<String>,
    pub phn_volume: f32,
    pub phn_muted: bool,
    pub phn_subkeys: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointInfo {
    pub id: String,
    pub friendly_name: String,
    pub short_name: String,
    pub adapter_name: String,
    pub form_factor: u32,
    pub devnode_hint: String,
    pub is_default: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DevicePair {
    pub speaker_id: String,
    pub speaker_name: String,
    pub speaker_adapter: String,
    pub speaker_hint: String,
    pub phone_id: String,
    pub phone_name: String,
    pub phone_adapter: String,
    pub phone_hint: String,
}

impl DevicePair {
    pub fn has_dual_devices(&self) -> bool {
        !self.speaker_id.is_empty()
            && !self.phone_id.is_empty()
            && !self.speaker_id.eq_ignore_ascii_case(&self.phone_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PropertyStoreMatcher {
    pub dev_id_lower: String,
    pub bus_sig_lower: String,
    pub pin_stem_lower: String,
}

impl PropertyStoreMatcher {
    pub fn from_endpoint(dev_id: &str, devnode_hint: &str) -> Self {
        let dev_id_lower = dev_id.trim().to_lowercase();
        let hint_lower = devnode_hint.trim().to_lowercase();
        let mut bus_sig_lower = String::new();
        let mut pin_stem_lower = String::new();

        if !hint_lower.is_empty() {
            let parts: Vec<&str> = hint_lower.split('#').collect();
            if parts.len() >= 2 && !parts[1].is_empty() {
                bus_sig_lower = parts[1].to_string();
            }
            if let Some(last_seg) = hint_lower.rsplit('\\').next() {
                let clean_seg = last_seg.split('/').next().unwrap_or(last_seg).trim();
                let stem = clean_seg
                    .strip_suffix("wave")
                    .or_else(|| clean_seg.strip_suffix("topo"))
                    .unwrap_or(clean_seg);
                if !stem.is_empty() {
                    pin_stem_lower = stem.to_string();
                }
            }
        }

        Self {
            dev_id_lower,
            bus_sig_lower,
            pin_stem_lower,
        }
    }

    pub fn matches_dev_part(&self, dev_part_lower: &str) -> bool {
        if !self.dev_id_lower.is_empty() && dev_part_lower.contains(&self.dev_id_lower) {
            return true;
        }
        if self.pin_stem_lower.is_empty() {
            return false;
        }
        let topo_pin = format!("{}topo", self.pin_stem_lower);
        let pin_match = dev_part_lower.contains(&topo_pin)
            || dev_part_lower.contains(&format!("\\{}", self.pin_stem_lower));
        if !pin_match {
            return false;
        }
        self.bus_sig_lower.is_empty() || dev_part_lower.contains(&self.bus_sig_lower)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MirrorRoute {
    pub app_key: String,
    pub pid: u32,
    pub target_device_id: String,
    pub gain: f32,
}

#[repr(C)]
struct RawPropVariantBlob {
    vt: u16,
    w_reserved1: u16,
    w_reserved2: u16,
    w_reserved3: u16,
    cb_size: u32,
    _pad: u32,
    p_blob_data: *mut u8,
}

const _: () = assert!(
    std::mem::size_of::<RawPropVariantBlob>() == std::mem::size_of::<windows::core::PROPVARIANT>()
);

#[windows::core::implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct LoopbackActivationHandler {
    event: HANDLE,
    result_client: Mutex<Option<IAudioClient>>,
}

impl IAgileObject_Impl for LoopbackActivationHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for LoopbackActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        activateoperation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> Result<()> {
        if let Some(op) = activateoperation {
            let mut hr = HRESULT(0);
            let mut unk: Option<IUnknown> = None;
            // SAFETY: Windows entrega una instancia COM válida en activateoperation mientras dura el callback.
            let ok = unsafe { op.GetActivateResult(&mut hr, &mut unk).is_ok() };
            if ok && hr.is_ok() {
                if let Some(client) = unk.and_then(|u| u.cast::<IAudioClient>().ok()) {
                    if let Ok(mut guard) = self.result_client.lock() {
                        *guard = Some(client);
                    }
                }
            }
        }
        // SAFETY: `self.event` es un handle de evento válido mientras no se complete WaitForSingleObject.
        unsafe {
            let _ = SetEvent(self.event);
        }
        Ok(())
    }
}

struct MirrorWorkerHandle {
    running: Arc<AtomicBool>,
    gain: Arc<AtomicU32>,
    thread: Option<JoinHandle<()>>,
}

impl MirrorWorkerHandle {
    fn stop_and_join(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

#[derive(Clone, Debug)]
pub struct PropStoreEntry {
    pub subkey: String,
    pub exe_name: String,
    pub is_spk: bool,
    pub is_phn: bool,
    pub volume: f32,
    pub muted: bool,
}

#[inline]
fn device_id_to_pcwstr(dev_id: &str, scratch: &mut Vec<u16>) -> PCWSTR {
    scratch.clear();
    scratch.extend(dev_id.encode_utf16());
    scratch.push(0);
    PCWSTR(scratch.as_ptr())
}

fn split_friendly_name(friendly: &str) -> (String, String) {
    if let Some(open) = friendly.rfind(" (") {
        let short = friendly[..open].trim().to_string();
        let adapter = friendly[open + 2..]
            .trim_end_matches(')')
            .trim()
            .to_string();
        if !short.is_empty() {
            return (short, adapter);
        }
    }
    (friendly.to_string(), String::new())
}

fn score_speaker_candidate(ep: &EndpointInfo) -> i32 {
    let text = format!("{} {}", ep.short_name, ep.friendly_name).to_lowercase();
    let mut score = 0i32;

    if [
        "speaker",
        "altavoz",
        "altavoces",
        "parlante",
        "line out",
        "line-out",
        "lautsprecher",
        "haut-parleur",
    ]
    .iter()
    .any(|kw| text.contains(kw))
    {
        score += 55;
    }
    if [
        "headphone",
        "headset",
        "audifono",
        "audífono",
        "auricular",
        "earphone",
        "earbud",
        "airpods",
        "buds",
        "kopfhörer",
        "casque",
    ]
    .iter()
    .any(|kw| text.contains(kw))
    {
        score -= 65;
    }
    if [
        "hdmi", "display", "monitor", "nvidia", "virtual", "cable", "steam", "oculus",
    ]
    .iter()
    .any(|kw| text.contains(kw))
    {
        score -= 15;
    }

    match ep.form_factor {
        1 | 2 => score += 25, // Speakers / LineLevel
        3 | 5 => score -= 35, // Headphones / Headset
        9 => score -= 10,     // DigitalAudioDisplayDevice
        _ => {}
    }

    if ep.is_default {
        score += 15;
    }
    score
}

fn score_phone_candidate(ep: &EndpointInfo) -> i32 {
    let text = format!("{} {}", ep.short_name, ep.friendly_name).to_lowercase();
    let mut score = 0i32;

    if [
        "headphone",
        "headset",
        "audifono",
        "audífono",
        "auricular",
        "earphone",
        "earbud",
        "airpods",
        "buds",
        "kopfhörer",
        "casque",
        "jack",
    ]
    .iter()
    .any(|kw| text.contains(kw))
    {
        score += 65;
    }
    if ["speaker", "altavoz", "altavoces", "parlante"]
        .iter()
        .any(|kw| text.contains(kw))
    {
        score -= 25;
    }

    match ep.form_factor {
        3 | 5 => score += 45, // Headphones / Headset
        1 | 2 => score -= 10, // Speakers / LineLevel
        _ => {}
    }
    score
}

fn pair_from_endpoints(spk: &EndpointInfo, phn: Option<&EndpointInfo>) -> DevicePair {
    DevicePair {
        speaker_id: spk.id.clone(),
        speaker_name: spk.short_name.clone(),
        speaker_adapter: if spk.adapter_name.is_empty() {
            "Salida A".to_string()
        } else {
            spk.adapter_name.clone()
        },
        speaker_hint: spk.devnode_hint.clone(),
        phone_id: phn.map(|p| p.id.clone()).unwrap_or_default(),
        phone_name: phn
            .map(|p| p.short_name.clone())
            .unwrap_or_else(|| "Sin 2.ª salida".to_string()),
        phone_adapter: phn
            .map(|p| {
                if p.adapter_name.is_empty() {
                    "Salida B".to_string()
                } else {
                    p.adapter_name.clone()
                }
            })
            .unwrap_or_else(|| "Conecta otro dispositivo".to_string()),
        phone_hint: phn.map(|p| p.devnode_hint.clone()).unwrap_or_default(),
    }
}

pub fn pick_default_device_pair(endpoints: &[EndpointInfo]) -> DevicePair {
    if endpoints.is_empty() {
        return DevicePair::default();
    }
    if endpoints.len() == 1 {
        return pair_from_endpoints(&endpoints[0], None);
    }

    let spk_idx = endpoints
        .iter()
        .enumerate()
        .max_by_key(|(idx, ep)| (score_speaker_candidate(ep), std::cmp::Reverse(*idx)))
        .map(|(idx, _)| idx)
        .unwrap_or(0);

    let phn_idx = endpoints
        .iter()
        .enumerate()
        .filter(|(idx, _)| *idx != spk_idx)
        .max_by_key(|(idx, ep)| (score_phone_candidate(ep), std::cmp::Reverse(*idx)))
        .map(|(idx, _)| idx);

    pair_from_endpoints(&endpoints[spk_idx], phn_idx.map(|i| &endpoints[i]))
}

pub fn resolve_device_pair_from_list(
    endpoints: &[EndpointInfo],
    saved_spk_id: Option<&str>,
    saved_phn_id: Option<&str>,
) -> DevicePair {
    if endpoints.is_empty() {
        return DevicePair::default();
    }
    if let Some(spk_id) = saved_spk_id.filter(|s| !s.is_empty()) {
        if let Some(spk) = endpoints.iter().find(|e| e.id.eq_ignore_ascii_case(spk_id)) {
            if endpoints.len() == 1 {
                return pair_from_endpoints(spk, None);
            }
            if let Some(phn_id) =
                saved_phn_id.filter(|p| !p.is_empty() && !p.eq_ignore_ascii_case(spk_id))
            {
                if let Some(phn) = endpoints.iter().find(|e| e.id.eq_ignore_ascii_case(phn_id)) {
                    return pair_from_endpoints(spk, Some(phn));
                }
            }
            let fallback_phn = endpoints
                .iter()
                .filter(|e| !e.id.eq_ignore_ascii_case(&spk.id))
                .max_by_key(|ep| score_phone_candidate(ep));
            return pair_from_endpoints(spk, fallback_phn);
        }
    }
    pick_default_device_pair(endpoints)
}

#[inline]
fn normalize_app_key(filename: &str) -> String {
    let lower = filename.to_lowercase();
    if let Some(stripped) = lower.strip_suffix(".exe") {
        stripped.to_string()
    } else {
        lower
    }
}

#[inline]
fn sanitize_unit_float(v: f32, fallback: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        fallback
    }
}

// SAFETY: `pwstr` debe ser un puntero devuelto por CoTaskMemAlloc que aún no ha sido liberado.
unsafe fn pwstr_to_string_and_free(pwstr: PWSTR) -> String {
    if pwstr.is_null() {
        return String::new();
    }
    let s = pwstr.to_string().unwrap_or_default();
    CoTaskMemFree(Some(pwstr.0 as *const c_void));
    s
}

struct ResetBoolOnDrop(Arc<AtomicBool>);
impl Drop for ResetBoolOnDrop {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub struct AudioEngine {
    devices: RwLock<DevicePair>,
    mirrors: Mutex<HashMap<(u32, String), MirrorWorkerHandle>>,
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.stop_all_mirrors();
    }
}

impl AudioEngine {
    pub fn new() -> Self {
        let endpoints = Self::list_render_endpoints();
        let (saved_spk, saved_phn) = Self::load_saved_device_ids();
        let resolved =
            resolve_device_pair_from_list(&endpoints, saved_spk.as_deref(), saved_phn.as_deref());
        if !resolved.speaker_id.is_empty()
            && (saved_spk.as_deref() != Some(resolved.speaker_id.as_str())
                || saved_phn.as_deref() != Some(resolved.phone_id.as_str()))
        {
            Self::save_device_ids(&resolved.speaker_id, &resolved.phone_id);
        }
        Self {
            devices: RwLock::new(resolved),
            mirrors: Mutex::new(HashMap::new()),
        }
    }

    pub fn device_pair(&self) -> DevicePair {
        self.devices
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn refresh_device_pair(&self) -> DevicePair {
        let endpoints = Self::list_render_endpoints();
        let (saved_spk, saved_phn) = Self::load_saved_device_ids();
        let resolved =
            resolve_device_pair_from_list(&endpoints, saved_spk.as_deref(), saved_phn.as_deref());
        let prev = self.device_pair();
        if prev != resolved {
            self.stop_all_mirrors();
            *self.devices.write().unwrap_or_else(|e| e.into_inner()) = resolved.clone();
        }
        resolved
    }

    pub fn set_device_pair(&self, spk_id: &str, phn_id: &str) -> Option<DevicePair> {
        let endpoints = Self::list_render_endpoints();
        let spk = endpoints
            .iter()
            .find(|e| e.id.eq_ignore_ascii_case(spk_id))?;
        let phn = if phn_id.is_empty() || phn_id.eq_ignore_ascii_case(spk_id) {
            endpoints
                .iter()
                .find(|e| !e.id.eq_ignore_ascii_case(&spk.id))
        } else {
            endpoints
                .iter()
                .find(|e| e.id.eq_ignore_ascii_case(phn_id))
                .or_else(|| {
                    endpoints
                        .iter()
                        .find(|e| !e.id.eq_ignore_ascii_case(&spk.id))
                })
        };
        let next = pair_from_endpoints(spk, phn);
        Self::save_device_ids(&next.speaker_id, &next.phone_id);
        self.stop_all_mirrors();
        *self.devices.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
        Some(next)
    }

    pub fn swap_devices(&self) -> DevicePair {
        let cur = self.device_pair();
        if !cur.has_dual_devices() {
            return cur;
        }
        self.set_device_pair(&cur.phone_id, &cur.speaker_id)
            .unwrap_or(cur)
    }

    pub fn auto_detect_devices(&self) -> DevicePair {
        let endpoints = Self::list_render_endpoints();
        let next = pick_default_device_pair(&endpoints);
        if !next.speaker_id.is_empty() {
            Self::save_device_ids(&next.speaker_id, &next.phone_id);
        }
        self.stop_all_mirrors();
        *self.devices.write().unwrap_or_else(|e| e.into_inner()) = next.clone();
        next
    }

    pub fn format_form_factor(ff: u32) -> &'static str {
        match ff {
            1 => "Speakers",
            2 => "LineLevel",
            3 => "Headphones",
            4 => "Microphone",
            5 => "Headset",
            6 => "Handset",
            9 => "HDMI/Display",
            10 => "SPDIF",
            _ => "AudioEndpoint",
        }
    }

    pub fn list_render_endpoints() -> Vec<EndpointInfo> {
        let mut result = Vec::new();
        // SAFETY: Llamadas COM MMDevice de solo lectura con inicialización válida en el hilo.
        unsafe {
            let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return result;
            };
            let default_id = enumerator
                .GetDefaultAudioEndpoint(eRender, eMultimedia)
                .ok()
                .and_then(|d| d.GetId().ok())
                .map(|pw| pwstr_to_string_and_free(pw))
                .unwrap_or_default();

            let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
                return result;
            };
            let Ok(count) = collection.GetCount() else {
                return result;
            };

            for i in 0..count {
                if let Ok(dev) = collection.Item(i) {
                    if let Some(info) = Self::read_endpoint_info(&dev, i, &default_id) {
                        result.push(info);
                    }
                }
            }
        }
        result
    }

    // SAFETY: `dev` debe ser un IMMDevice válido inicializado en el hilo COM actual.
    unsafe fn read_endpoint_info(
        dev: &IMMDevice,
        index: u32,
        default_id: &str,
    ) -> Option<EndpointInfo> {
        let pw = dev.GetId().ok()?;
        let id = pwstr_to_string_and_free(pw);
        let is_default = !default_id.is_empty() && id.eq_ignore_ascii_case(default_id);

        let mut friendly = String::new();
        let mut desc = String::new();
        let mut adapter = String::new();
        let mut form_factor = 0u32;
        let mut devnode_hint = String::new();

        if let Ok(store) = dev.OpenPropertyStore(STGM_READ) {
            friendly =
                Self::read_prop_string(&store, &PKEY_Device_FriendlyName).unwrap_or_default();
            desc = Self::read_prop_string(&store, &PKEY_Device_DeviceDesc).unwrap_or_default();
            adapter = Self::read_prop_string(&store, &PKEY_DeviceInterface_FriendlyName)
                .unwrap_or_default();
            form_factor = Self::read_prop_u32(&store, &PKEY_AudioEndpoint_FormFactor, 0);
            devnode_hint =
                Self::read_prop_string(&store, &PKEY_AUDIO_ENDPOINT_DEVNODE).unwrap_or_default();
        }

        if friendly.is_empty() {
            friendly = if !desc.is_empty() {
                desc.clone()
            } else {
                format!("Dispositivo {}", index + 1)
            };
        }
        let (parsed_short, parsed_adapter) = split_friendly_name(&friendly);
        let short_name = if !desc.is_empty() { desc } else { parsed_short };
        let adapter_name = if !adapter.is_empty() {
            adapter
        } else {
            parsed_adapter
        };

        Some(EndpointInfo {
            id,
            friendly_name: friendly,
            short_name,
            adapter_name,
            form_factor,
            devnode_hint,
            is_default,
        })
    }

    /// SAFETY: `store` debe ser una instancia válida de `IPropertyStore` abierta en lectura.
    unsafe fn read_prop_string(store: &IPropertyStore, key: &PROPERTYKEY) -> Option<String> {
        let pv = store.GetValue(key).ok()?;
        let bstr = PropVariantToBSTR(&pv).ok()?;
        let trimmed = bstr.to_string().trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }

    /// SAFETY: `store` debe ser una instancia válida de `IPropertyStore` abierta en lectura.
    unsafe fn read_prop_u32(store: &IPropertyStore, key: &PROPERTYKEY, default: u32) -> u32 {
        match store.GetValue(key) {
            Ok(pv) => PropVariantToUInt32WithDefault(&pv, default),
            Err(_) => default,
        }
    }

    pub fn load_saved_device_ids() -> (Option<String>, Option<String>) {
        // SAFETY: Lectura de strings REG_SZ en HKCU\Software\DualAudioMixer con buffers acotados.
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, REG_APP_KEY_W, 0, KEY_READ, &mut hkey).is_err() {
                return (None, None);
            }
            let read_sz = |val_name: PCWSTR| -> Option<String> {
                let mut buf = [0u16; 256];
                let mut bytes = (buf.len() * 2) as u32;
                if RegQueryValueExW(
                    hkey,
                    val_name,
                    None,
                    None,
                    Some(buf.as_mut_ptr() as *mut u8),
                    Some(&mut bytes),
                )
                .is_ok()
                    && bytes >= 2
                {
                    let len = ((bytes as usize) / 2).min(buf.len());
                    let s = String::from_utf16_lossy(&buf[..len])
                        .trim_matches('\0')
                        .trim()
                        .to_string();
                    if !s.is_empty() {
                        return Some(s);
                    }
                }
                None
            };
            let spk = read_sz(w!("SpeakerDeviceId"));
            let phn = read_sz(w!("PhoneDeviceId"));
            let _ = RegCloseKey(hkey);
            (spk, phn)
        }
    }

    pub fn save_device_ids(spk_id: &str, phn_id: &str) {
        // SAFETY: Escritura de valores REG_SZ válidos terminados en NUL bajo HKCU\Software\DualAudioMixer.
        unsafe {
            let mut hkey = HKEY::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                REG_APP_KEY_W,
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
                let write_sz = |val_name: PCWSTR, text: &str| {
                    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                    let bytes = std::slice::from_raw_parts(
                        wide.as_ptr() as *const u8,
                        wide.len() * std::mem::size_of::<u16>(),
                    );
                    let _ = RegSetValueExW(hkey, val_name, 0, REG_SZ, Some(bytes));
                };
                write_sz(w!("SpeakerDeviceId"), spk_id);
                write_sz(w!("PhoneDeviceId"), phn_id);
                let _ = RegCloseKey(hkey);
            }
        }
    }

    pub fn stop_all_mirrors(&self) {
        let mut old_handles: Vec<MirrorWorkerHandle> = Vec::new();
        {
            let mut map = self.mirrors.lock().unwrap_or_else(|e| e.into_inner());
            for (_, h) in map.drain() {
                h.running.store(false, Ordering::SeqCst);
                old_handles.push(h);
            }
        }
        for mut h in old_handles {
            h.stop_and_join();
        }
    }

    pub fn stop_repeater(&self) {
        self.stop_all_mirrors();
    }

    pub fn set_default_device(&self, dev_id: &str) -> Result<()> {
        if dev_id.is_empty() {
            return Ok(());
        }
        // SAFETY: Invocación COM de IPolicyConfig sobre CLSID_POLICY_CONFIG con string UTF-16 NUL-terminado.
        unsafe {
            let policy: IPolicyConfig = CoCreateInstance(&CLSID_POLICY_CONFIG, None, CLSCTX_ALL)?;
            let mut scratch = Vec::new();
            let pcwstr = device_id_to_pcwstr(dev_id, &mut scratch);
            let _ = policy.SetDefaultEndpoint(pcwstr, eConsole);
            let _ = policy.SetDefaultEndpoint(pcwstr, eMultimedia);
            let _ = policy.SetDefaultEndpoint(pcwstr, eCommunications);
        }
        Ok(())
    }

    pub fn get_master_volume(&self, dev_id: &str) -> f32 {
        if dev_id.is_empty() {
            return 0.0;
        }
        // SAFETY: Consulta COM de IAudioEndpointVolume sobre un endpoint de audio válido.
        unsafe {
            if let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            {
                let mut scratch = Vec::new();
                let pcwstr = device_id_to_pcwstr(dev_id, &mut scratch);
                if let Ok(dev) = enumerator.GetDevice(pcwstr) {
                    if let Ok(ep_vol) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        if let Ok(vol) = ep_vol.GetMasterVolumeLevelScalar() {
                            return sanitize_unit_float(vol, 0.5);
                        }
                    }
                }
            }
        }
        0.5
    }

    pub fn set_master_volume(&self, dev_id: &str, level: f32) {
        if dev_id.is_empty() {
            return;
        }
        let level = sanitize_unit_float(level, 0.5);
        // SAFETY: Llamada COM de control maestro sobre endpoint de renderizado.
        unsafe {
            if let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            {
                let mut scratch = Vec::new();
                let pcwstr = device_id_to_pcwstr(dev_id, &mut scratch);
                if let Ok(dev) = enumerator.GetDevice(pcwstr) {
                    if let Ok(ep_vol) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        let _ = ep_vol.SetMasterVolumeLevelScalar(level, std::ptr::null());
                    }
                }
            }
        }
    }

    pub fn scan_property_store(&self) -> Vec<PropStoreEntry> {
        let pair = self.device_pair();
        let spk_m = PropertyStoreMatcher::from_endpoint(&pair.speaker_id, &pair.speaker_hint);
        let phn_m = PropertyStoreMatcher::from_endpoint(&pair.phone_id, &pair.phone_hint);
        Self::scan_property_store_for(&spk_m, &phn_m)
    }

    // SAFETY: `hkey` debe ser una clave abierta de PropertyStore con KEY_READ; los buffers quedan contenidos en el scope.
    unsafe fn read_prop_store_entry(
        hkey: HKEY,
        sub_slice: &[u16],
        name_ptr: PCWSTR,
        spk_matcher: &PropertyStoreMatcher,
        phn_matcher: &PropertyStoreMatcher,
        data_u16: &mut [u16; 512],
        child_wide: &mut Vec<u16>,
    ) -> Option<PropStoreEntry> {
        let mut sub_hkey = HKEY::default();
        if RegOpenKeyExW(hkey, name_ptr, 0, KEY_READ, &mut sub_hkey).is_err() {
            return None;
        }
        let mut data_bytes = (data_u16.len() * 2) as u32;
        let query_ok = RegQueryValueExW(
            sub_hkey,
            PCWSTR::null(),
            None,
            None,
            Some(data_u16.as_mut_ptr() as *mut u8),
            Some(&mut data_bytes),
        )
        .is_ok();
        let _ = RegCloseKey(sub_hkey);
        if !query_ok {
            return None;
        }

        let u16_count = ((data_bytes as usize) / 2).min(data_u16.len());
        let def_str = String::from_utf16_lossy(&data_u16[..u16_count]);
        let clean = def_str.trim_matches('\0');
        let pipe_pos = clean.find('|')?;
        let dev_part = clean[..pipe_pos].to_lowercase();
        let exe_part = &clean[pipe_pos + 1..];
        let is_spk = spk_matcher.matches_dev_part(&dev_part);
        let is_phn = !is_spk && phn_matcher.matches_dev_part(&dev_part);
        if !is_spk && !is_phn {
            return None;
        }

        let raw_exe = match exe_part.rfind('\\') {
            Some(slash_pos) => &exe_part[slash_pos + 1..],
            None => exe_part,
        };
        let exe_trimmed = raw_exe.split('%').next().unwrap_or(raw_exe).trim();
        if exe_trimmed.is_empty() || exe_trimmed.starts_with('#') {
            return None;
        }

        child_wide.clear();
        child_wide.extend_from_slice(sub_slice);
        child_wide.push(b'\\' as u16);
        child_wide.extend(PROP_GUID_SUBKEY.encode_utf16());
        child_wide.push(0);

        let mut child_hkey = HKEY::default();
        if RegOpenKeyExW(
            hkey,
            PCWSTR(child_wide.as_ptr()),
            0,
            KEY_READ,
            &mut child_hkey,
        )
        .is_err()
        {
            return None;
        }

        let vol = Self::read_prop_store_dword_raw(child_hkey, w!("3"))
            .map(|b| sanitize_unit_float(f32::from_le_bytes(b), 1.0))
            .unwrap_or(1.0);
        let muted = Self::read_prop_store_dword_raw(child_hkey, w!("5"))
            .map(|b| u32::from_le_bytes(b) != 0)
            .unwrap_or(false);
        let _ = RegCloseKey(child_hkey);

        Some(PropStoreEntry {
            subkey: String::from_utf16_lossy(sub_slice),
            exe_name: exe_trimmed.to_string(),
            is_spk,
            is_phn,
            volume: vol,
            muted,
        })
    }

    // SAFETY: `child_hkey` debe ser una subclave válida abierta con KEY_READ.
    unsafe fn read_prop_store_dword_raw(child_hkey: HKEY, value_name: PCWSTR) -> Option<[u8; 4]> {
        let mut buf = [0u8; 128];
        let mut len = buf.len() as u32;
        if RegQueryValueExW(
            child_hkey,
            value_name,
            None,
            None,
            Some(buf.as_mut_ptr()),
            Some(&mut len),
        )
        .is_ok()
            && len >= 12
        {
            return buf[8..12].try_into().ok();
        }
        None
    }

    pub fn scan_property_store_for(
        spk_matcher: &PropertyStoreMatcher,
        phn_matcher: &PropertyStoreMatcher,
    ) -> Vec<PropStoreEntry> {
        let mut entries = Vec::new();
        // SAFETY: Enumeración de subclaves HKCU\...\PropertyStore con cierre garantizado del handle raíz.
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(HKEY_CURRENT_USER, PROP_STORE_PATH_W, 0, KEY_READ, &mut hkey).is_err()
            {
                return entries;
            }
            let mut idx = 0u32;
            let mut name_buf = [0u16; 256];
            let mut data_u16 = [0u16; 512];
            let mut child_wide: Vec<u16> = Vec::with_capacity(320);

            loop {
                let mut name_len = name_buf.len() as u32;
                if RegEnumKeyExW(
                    hkey,
                    idx,
                    PWSTR(name_buf.as_mut_ptr()),
                    &mut name_len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
                .is_err()
                {
                    break;
                }
                let sub_slice = &name_buf[..name_len as usize];
                if let Some(entry) = Self::read_prop_store_entry(
                    hkey,
                    sub_slice,
                    PCWSTR(name_buf.as_ptr()),
                    spk_matcher,
                    phn_matcher,
                    &mut data_u16,
                    &mut child_wide,
                ) {
                    entries.push(entry);
                }
                idx += 1;
            }
            let _ = RegCloseKey(hkey);
        }
        entries
    }

    fn write_property_store_dword(subkey_name: &str, value_name: PCWSTR, payload_bytes: [u8; 4]) {
        let path = format!("{}\\{}\\{}", PROP_STORE_PATH, subkey_name, PROP_GUID_SUBKEY);
        let path_wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `path_wide` es UTF-16 NUL-terminado válido en HKCU y el handle se cierra antes de salir.
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path_wide.as_ptr()),
                0,
                KEY_SET_VALUE | KEY_QUERY_VALUE,
                &mut hkey,
            )
            .is_ok()
            {
                let mut data = [0u8; 128];
                let mut data_len = data.len() as u32;
                if RegQueryValueExW(
                    hkey,
                    value_name,
                    None,
                    None,
                    Some(data.as_mut_ptr()),
                    Some(&mut data_len),
                )
                .is_ok()
                    && data_len >= 12
                {
                    data[8..12].copy_from_slice(&payload_bytes);
                    let _ = RegSetValueExW(
                        hkey,
                        value_name,
                        0,
                        REG_BINARY,
                        Some(&data[..data_len as usize]),
                    );
                }
                let _ = RegCloseKey(hkey);
            }
        }
    }

    pub fn set_property_store_volume(subkey_name: &str, volume: f32) {
        let volume = sanitize_unit_float(volume, 1.0);
        Self::write_property_store_dword(subkey_name, w!("3"), volume.to_le_bytes());
    }

    pub fn set_property_store_mute(subkey_name: &str, muted: bool) {
        let val: u32 = if muted { 1 } else { 0 };
        Self::write_property_store_dword(subkey_name, w!("5"), val.to_le_bytes());
    }

    fn record_snapshot_process(
        by_key: &mut HashMap<String, (u32, String)>,
        by_pid: &mut HashMap<u32, String>,
        pid: u32,
        exe_wide: &[u16],
    ) {
        let null_pos = exe_wide
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(exe_wide.len());
        if null_pos == 0 {
            return;
        }
        let filename = String::from_utf16_lossy(&exe_wide[..null_pos]);
        let key = normalize_app_key(&filename);
        if let std::collections::hash_map::Entry::Vacant(e) = by_key.entry(key) {
            by_pid.insert(pid, filename.clone());
            e.insert((pid, filename));
        } else {
            by_pid.insert(pid, filename);
        }
    }

    /// Toma UN único snapshot de procesos y construye ambos mapas (por clave y por PID).
    fn snapshot_running_processes() -> (HashMap<String, (u32, String)>, HashMap<u32, String>) {
        let mut by_key = HashMap::new();
        let mut by_pid = HashMap::new();
        // SAFETY: Snapshot ToolHelp de solo lectura con cierre garantizado del handle.
        unsafe {
            if let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                let mut pe = PROCESSENTRY32W {
                    dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                    ..Default::default()
                };
                if Process32FirstW(snapshot, &mut pe).is_ok() {
                    loop {
                        Self::record_snapshot_process(
                            &mut by_key,
                            &mut by_pid,
                            pe.th32ProcessID,
                            &pe.szExeFile,
                        );
                        if Process32NextW(snapshot, &mut pe).is_err() {
                            break;
                        }
                    }
                }
                let _ = CloseHandle(snapshot);
            }
        }
        (by_key, by_pid)
    }

    fn make_default_app_session(
        key: String,
        exe_name: String,
        name: String,
        pid: u32,
        persisted: Option<(f32, bool, f32, bool)>,
    ) -> AppSession {
        let (saved_spk, saved_spk_m, saved_phn, saved_phn_m) =
            persisted.unwrap_or((1.0, false, 1.0, false));
        AppSession {
            key,
            exe_name,
            name,
            pid,
            spk_pids: Vec::new(),
            phn_pids: Vec::new(),
            live_on_spk: false,
            live_on_phn: false,
            has_spk_session: false,
            has_phn_session: false,
            spk_volume: saved_spk,
            spk_muted: saved_spk_m,
            spk_subkeys: Vec::new(),
            phn_volume: saved_phn,
            phn_muted: saved_phn_m,
            phn_subkeys: Vec::new(),
        }
    }

    fn cached_persisted_state(
        cache: &mut HashMap<String, Option<(f32, bool, f32, bool)>>,
        app_key: &str,
    ) -> Option<(f32, bool, f32, bool)> {
        if let Some(&cached) = cache.get(app_key) {
            return cached;
        }
        let loaded = Self::load_app_persisted_state(app_key);
        cache.insert(app_key.to_string(), loaded);
        loaded
    }

    fn update_endpoint_session_state(
        entry: &mut AppSession,
        is_speaker: bool,
        pid: u32,
        is_active_stream: bool,
        level: f32,
        is_muted: bool,
        saved: (f32, bool),
    ) {
        let (saved_vol, saved_muted) = saved;
        let (pids, has_session, live_on, vol_field, mute_field) = if is_speaker {
            (
                &mut entry.spk_pids,
                &mut entry.has_spk_session,
                &mut entry.live_on_spk,
                &mut entry.spk_volume,
                &mut entry.spk_muted,
            )
        } else {
            (
                &mut entry.phn_pids,
                &mut entry.has_phn_session,
                &mut entry.live_on_phn,
                &mut entry.phn_volume,
                &mut entry.phn_muted,
            )
        };
        let prev_live = *live_on;
        *has_session = true;
        if pid != 0 && !pids.contains(&pid) {
            pids.push(pid);
        }
        if is_active_stream {
            *live_on = true;
        }
        if is_active_stream || !prev_live {
            let is_artificial_floor = !is_muted
                && (level - DUAL_FLOOR_SPK).abs() <= 0.005
                && (saved_muted || saved_vol < 0.02);
            if !is_artificial_floor {
                *vol_field = level;
                *mute_field = is_muted;
            }
        }
    }

    // SAFETY: `session` debe ser un IAudioSessionControl válido obtenido dentro del hilo COM actual.
    #[allow(clippy::too_many_arguments)]
    unsafe fn process_wasapi_audio_session(
        session: &IAudioSessionControl,
        my_pid: u32,
        is_speaker: bool,
        is_phone: bool,
        pid_to_name: &HashMap<u32, String>,
        map: &mut HashMap<String, AppSession>,
        active_wasapi_seen: &mut HashMap<String, bool>,
        persisted_cache: &mut HashMap<String, Option<(f32, bool, f32, bool)>>,
    ) {
        let Ok(ctrl2) = session.cast::<IAudioSessionControl2>() else {
            return;
        };
        let Ok(vol) = session.cast::<ISimpleAudioVolume>() else {
            return;
        };
        let Ok(pid) = ctrl2.GetProcessId() else {
            return;
        };
        if pid == my_pid {
            return;
        }
        let (app_key, exe_name, display_name) = Self::get_process_info_with_map(pid, pid_to_name);
        if Self::is_ignored_app(&app_key) {
            return;
        }
        let is_active_stream = ctrl2
            .GetState()
            .map(|st| st == AudioSessionStateActive)
            .unwrap_or(false);
        let level = sanitize_unit_float(vol.GetMasterVolume().unwrap_or(1.0), 1.0);
        let is_muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);

        let persisted = Self::cached_persisted_state(persisted_cache, &app_key);
        let (saved_spk, saved_spk_m, saved_phn, saved_phn_m) =
            persisted.unwrap_or((1.0, false, 1.0, false));
        let prev_active = active_wasapi_seen.get(&app_key).copied().unwrap_or(false);

        let entry = map.entry(app_key.clone()).or_insert_with(|| {
            Self::make_default_app_session(app_key.clone(), exe_name, display_name, pid, persisted)
        });
        if is_active_stream && !prev_active {
            entry.pid = pid;
            active_wasapi_seen.insert(app_key, true);
        }

        if is_speaker || is_phone {
            let saved = if is_speaker {
                (saved_spk, saved_spk_m)
            } else {
                (saved_phn, saved_phn_m)
            };
            Self::update_endpoint_session_state(
                entry,
                is_speaker,
                pid,
                is_active_stream,
                level,
                is_muted,
                saved,
            );
        }
    }

    fn collect_wasapi_sessions(
        pair: &DevicePair,
        my_pid: u32,
        pid_to_name: &HashMap<u32, String>,
        map: &mut HashMap<String, AppSession>,
        active_wasapi_seen: &mut HashMap<String, bool>,
        persisted_cache: &mut HashMap<String, Option<(f32, bool, f32, bool)>>,
    ) {
        // SAFETY: Enumeración COM de sesiones de audio activas en los dos endpoints configurados.
        unsafe {
            let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return;
            };
            let Ok(collection) = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) else {
                return;
            };
            let Ok(count) = collection.GetCount() else {
                return;
            };

            for i in 0..count {
                let Ok(dev) = collection.Item(i) else {
                    continue;
                };
                let Ok(pw) = dev.GetId() else {
                    continue;
                };
                let dev_id = pwstr_to_string_and_free(pw);
                let is_speaker =
                    !pair.speaker_id.is_empty() && dev_id.eq_ignore_ascii_case(&pair.speaker_id);
                let is_phone = !is_speaker
                    && !pair.phone_id.is_empty()
                    && dev_id.eq_ignore_ascii_case(&pair.phone_id);
                if !is_speaker && !is_phone {
                    continue;
                }
                let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                    continue;
                };
                let Ok(session_enum) = mgr.GetSessionEnumerator() else {
                    continue;
                };
                let Ok(sc) = session_enum.GetCount() else {
                    continue;
                };
                for s in 0..sc {
                    if let Ok(session) = session_enum.GetSession(s) {
                        Self::process_wasapi_audio_session(
                            &session,
                            my_pid,
                            is_speaker,
                            is_phone,
                            pid_to_name,
                            map,
                            active_wasapi_seen,
                            persisted_cache,
                        );
                    }
                }
            }
        }
    }

    fn merge_property_store_entry(
        pe: PropStoreEntry,
        known_apps: &[&str],
        my_pid: u32,
        running_procs: &HashMap<String, (u32, String)>,
        map: &mut HashMap<String, AppSession>,
        persisted_cache: &mut HashMap<String, Option<(f32, bool, f32, bool)>>,
    ) {
        let key = normalize_app_key(&pe.exe_name);
        if Self::is_ignored_app(&key) {
            return;
        }
        let persisted = Self::cached_persisted_state(persisted_cache, &key);

        if !map.contains_key(&key) {
            let is_known = known_apps.contains(&key.as_str());
            if is_known || persisted.is_some() {
                if let Some(&(pid, ref full_exe)) = running_procs.get(&key) {
                    if pid != my_pid {
                        let clean_key = normalize_app_key(full_exe);
                        let display_name = Self::format_app_name(&clean_key);
                        map.insert(
                            key.clone(),
                            Self::make_default_app_session(
                                key.clone(),
                                full_exe.clone(),
                                display_name,
                                pid,
                                persisted,
                            ),
                        );
                    }
                }
            }
        }

        if let Some(session) = map.get_mut(&key) {
            if pe.is_spk {
                if !session.spk_subkeys.contains(&pe.subkey) {
                    session.spk_subkeys.push(pe.subkey);
                }
                if persisted.is_none() {
                    session.spk_volume = pe.volume;
                    session.spk_muted = pe.muted;
                }
            } else if pe.is_phn {
                if !session.phn_subkeys.contains(&pe.subkey) {
                    session.phn_subkeys.push(pe.subkey);
                }
                if persisted.is_none() {
                    session.phn_volume = pe.volume;
                    session.phn_muted = pe.muted;
                }
            }
        }
    }

    fn merge_known_audio_app(
        app: &str,
        my_pid: u32,
        running_procs: &HashMap<String, (u32, String)>,
        map: &mut HashMap<String, AppSession>,
        persisted_cache: &mut HashMap<String, Option<(f32, bool, f32, bool)>>,
    ) {
        if map.contains_key(app) {
            return;
        }
        let Some(&(pid, ref full_exe)) = running_procs.get(app) else {
            return;
        };
        if pid == my_pid {
            return;
        }
        let persisted = Self::cached_persisted_state(persisted_cache, app);
        let display_name = Self::format_app_name(app);
        map.insert(
            app.to_string(),
            Self::make_default_app_session(
                app.to_string(),
                full_exe.clone(),
                display_name,
                pid,
                persisted,
            ),
        );
    }

    pub fn get_app_sessions(&self) -> Vec<AppSession> {
        const KNOWN_AUDIO_APPS: &[&str] = &[
            "opera",
            "opera_gx",
            "chrome",
            "msedge",
            "firefox",
            "brave",
            "vivaldi",
            "spotify",
            "discord",
            "vlc",
            "mpv",
            "wmplayer",
            "foobar2000",
            "aimp",
            "steam",
            "itunes",
        ];

        let pair = self.device_pair();
        let mut map: HashMap<String, AppSession> = HashMap::new();
        let mut active_wasapi_seen: HashMap<String, bool> = HashMap::new();
        let mut persisted_cache: HashMap<String, Option<(f32, bool, f32, bool)>> = HashMap::new();
        let my_pid = std::process::id();
        let (running_procs, pid_to_name) = Self::snapshot_running_processes();

        Self::collect_wasapi_sessions(
            &pair,
            my_pid,
            &pid_to_name,
            &mut map,
            &mut active_wasapi_seen,
            &mut persisted_cache,
        );

        for pe in self.scan_property_store() {
            Self::merge_property_store_entry(
                pe,
                KNOWN_AUDIO_APPS,
                my_pid,
                &running_procs,
                &mut map,
                &mut persisted_cache,
            );
        }

        for &app in KNOWN_AUDIO_APPS {
            Self::merge_known_audio_app(
                app,
                my_pid,
                &running_procs,
                &mut map,
                &mut persisted_cache,
            );
        }

        let mut list: Vec<AppSession> = map.into_values().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    #[inline]
    fn mirror_needs_floor(
        is_dual_mode: bool,
        src_live: bool,
        dst_live: bool,
        dst_muted: bool,
        dst_vol: f32,
    ) -> bool {
        is_dual_mode && src_live && !dst_live && !dst_muted && dst_vol > 0.015
    }

    /// Aplica volumen vivo en WASAPI sin escribir en Registro (ideal durante WM_MOUSEMOVE).
    /// Respeta las sesiones nativas de Windows tanto en SPK como en PHN.
    pub fn set_app_volume_live(
        &self,
        session: &AppSession,
        is_spk: bool,
        level: f32,
        is_dual_mode: bool,
    ) {
        let pair = self.device_pair();
        let level = sanitize_unit_float(level, 1.0);
        if is_spk {
            let needs_floor = Self::mirror_needs_floor(
                is_dual_mode,
                session.live_on_spk,
                session.live_on_phn,
                session.phn_muted,
                session.phn_volume,
            );
            let (vol_opt, mute_opt) = if needs_floor && (session.spk_muted || level < 0.02) {
                (Some(DUAL_FLOOR_SPK), Some(false))
            } else {
                (Some(level), None)
            };
            self.set_live_session_volume_and_mute(
                &session.key,
                &pair.speaker_id,
                vol_opt,
                mute_opt,
            );
            return;
        }

        if pair.phone_id.is_empty() {
            return;
        }
        let needs_floor = Self::mirror_needs_floor(
            is_dual_mode,
            session.live_on_phn,
            session.live_on_spk,
            session.spk_muted,
            session.spk_volume,
        );
        if needs_floor && (session.phn_muted || level < 0.02) {
            self.set_live_session_volume_and_mute(
                &session.key,
                &pair.phone_id,
                Some(DUAL_FLOOR_SPK),
                Some(false),
            );
        } else if !is_dual_mode || session.has_phn_session {
            self.set_live_session_volume_and_mute(&session.key, &pair.phone_id, Some(level), None);
        }
    }

    /// Persiste volumen y mute en PropertyStore + Registro propio (llamar en WM_LBUTTONUP / click).
    pub fn persist_app_state(&self, session: &AppSession, update_spk: bool, update_phn: bool) {
        if update_spk {
            for sub in &session.spk_subkeys {
                Self::set_property_store_volume(sub, session.spk_volume);
                Self::set_property_store_mute(sub, session.spk_muted);
            }
        }
        if update_phn {
            for sub in &session.phn_subkeys {
                Self::set_property_store_volume(sub, session.phn_volume);
                Self::set_property_store_mute(sub, session.phn_muted);
            }
        }
        Self::save_app_persisted_state(
            &session.key,
            session.spk_volume,
            session.spk_muted,
            session.phn_volume,
            session.phn_muted,
        );
    }

    fn apply_live_mute_for_phone(
        &self,
        session: &AppSession,
        pair: &DevicePair,
        muted: bool,
        is_dual_mode: bool,
    ) {
        if !pair.phone_id.is_empty() {
            let needs_floor = Self::mirror_needs_floor(
                is_dual_mode,
                session.live_on_phn,
                session.live_on_spk,
                session.spk_muted,
                session.spk_volume,
            );
            if needs_floor && (muted || session.phn_volume < 0.02) {
                self.set_live_session_volume_and_mute(
                    &session.key,
                    &pair.phone_id,
                    Some(DUAL_FLOOR_SPK),
                    Some(false),
                );
            } else if !is_dual_mode || session.has_phn_session {
                self.set_live_session_volume_and_mute(
                    &session.key,
                    &pair.phone_id,
                    Some(session.phn_volume),
                    Some(muted),
                );
            }
        }
        if is_dual_mode
            && muted
            && session.live_on_spk
            && (session.spk_muted || session.spk_volume < 0.02)
        {
            self.set_live_session_volume_and_mute(
                &session.key,
                &pair.speaker_id,
                Some(session.spk_volume),
                Some(session.spk_muted),
            );
        }
    }

    pub fn set_app_mute_fast(
        &self,
        session: &AppSession,
        is_spk: bool,
        muted: bool,
        is_dual_mode: bool,
    ) {
        let pair = self.device_pair();
        let (subkeys, spk_m, phn_m) = if is_spk {
            (&session.spk_subkeys, muted, session.phn_muted)
        } else {
            (&session.phn_subkeys, session.spk_muted, muted)
        };
        for sub in subkeys {
            Self::set_property_store_mute(sub, muted);
        }
        Self::save_app_persisted_state(
            &session.key,
            session.spk_volume,
            spk_m,
            session.phn_volume,
            phn_m,
        );

        if is_spk {
            let needs_floor = Self::mirror_needs_floor(
                is_dual_mode,
                session.live_on_spk,
                session.live_on_phn,
                session.phn_muted,
                session.phn_volume,
            );
            let (lvl, mute_arg) = if needs_floor && (muted || session.spk_volume < 0.02) {
                (Some(DUAL_FLOOR_SPK), Some(false))
            } else {
                (Some(session.spk_volume), Some(muted))
            };
            self.set_live_session_volume_and_mute(&session.key, &pair.speaker_id, lvl, mute_arg);
        } else {
            self.apply_live_mute_for_phone(session, &pair, muted, is_dual_mode);
        }
    }

    fn push_mirror_route(
        routes: &mut Vec<MirrorRoute>,
        app_key: &str,
        pid: u32,
        target_device_id: &str,
        gain: f32,
    ) {
        routes.push(MirrorRoute {
            app_key: app_key.to_string(),
            pid,
            target_device_id: target_device_id.to_string(),
            gain,
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn push_directional_mirror_routes(
        routes: &mut Vec<MirrorRoute>,
        app_key: &str,
        src_pids: &[u32],
        src_vol: f32,
        src_muted: bool,
        dst_vol: f32,
        dst_muted: bool,
        dst_id: &str,
    ) {
        if dst_muted || dst_vol <= 0.015 {
            return;
        }
        let eff_src = if src_muted || src_vol < 0.02 {
            DUAL_FLOOR_SPK
        } else {
            src_vol
        };
        let gain = (dst_vol / eff_src.max(DUAL_FLOOR_SPK)).clamp(0.0, 68.0);
        for &pid in src_pids {
            if pid != 0 {
                Self::push_mirror_route(routes, app_key, pid, dst_id, gain);
            }
        }
    }

    /// Calcula las rutas de duplicación per-app activas (Process Loopback) para Modo Dual.
    /// Respeta en qué periférico decidió Windows o cada app reproducir nativamente.
    pub fn compute_mirror_routes(
        sessions: &[AppSession],
        is_dual_mode: bool,
        spk_id: &str,
        phn_id: &str,
    ) -> Vec<MirrorRoute> {
        if !is_dual_mode
            || spk_id.is_empty()
            || phn_id.is_empty()
            || spk_id.eq_ignore_ascii_case(phn_id)
        {
            return Vec::new();
        }
        let mut routes = Vec::new();
        for s in sessions {
            if s.live_on_spk && s.live_on_phn {
                continue;
            }
            if s.live_on_spk {
                Self::push_directional_mirror_routes(
                    &mut routes,
                    &s.key,
                    &s.spk_pids,
                    s.spk_volume,
                    s.spk_muted,
                    s.phn_volume,
                    s.phn_muted,
                    phn_id,
                );
            } else if s.live_on_phn {
                Self::push_directional_mirror_routes(
                    &mut routes,
                    &s.key,
                    &s.phn_pids,
                    s.phn_volume,
                    s.phn_muted,
                    s.spk_volume,
                    s.spk_muted,
                    spk_id,
                );
            }
        }
        routes
    }

    /// Al salir de Modo Dual (o al entrar), sincroniza únicamente las sesiones que tenían
    /// piso artificial `DUAL_FLOOR_SPK` o necesitan ser restauradas, sin pisar volúmenes de Windows.
    pub fn reconcile_sessions_for_mode(&self, sessions: &[AppSession], is_dual_mode: bool) {
        let pair = self.device_pair();
        for s in sessions {
            if is_dual_mode {
                let spk_floor = Self::mirror_needs_floor(
                    true,
                    s.live_on_spk,
                    s.live_on_phn,
                    s.phn_muted,
                    s.phn_volume,
                );
                if spk_floor && (s.spk_muted || s.spk_volume < 0.02) {
                    self.set_live_session_volume_and_mute(
                        &s.key,
                        &pair.speaker_id,
                        Some(DUAL_FLOOR_SPK),
                        Some(false),
                    );
                }
                let phn_floor = !pair.phone_id.is_empty()
                    && Self::mirror_needs_floor(
                        true,
                        s.live_on_phn,
                        s.live_on_spk,
                        s.spk_muted,
                        s.spk_volume,
                    );
                if phn_floor && (s.phn_muted || s.phn_volume < 0.02) {
                    self.set_live_session_volume_and_mute(
                        &s.key,
                        &pair.phone_id,
                        Some(DUAL_FLOOR_SPK),
                        Some(false),
                    );
                }
            } else {
                if s.has_spk_session && (s.spk_muted || s.spk_volume < 0.02) {
                    self.set_live_session_volume_and_mute(
                        &s.key,
                        &pair.speaker_id,
                        Some(s.spk_volume),
                        Some(s.spk_muted),
                    );
                }
                if !pair.phone_id.is_empty()
                    && s.has_phn_session
                    && (s.phn_muted || s.phn_volume < 0.02)
                {
                    self.set_live_session_volume_and_mute(
                        &s.key,
                        &pair.phone_id,
                        Some(s.phn_volume),
                        Some(s.phn_muted),
                    );
                }
            }
        }
    }

    fn visit_app_device_sessions<F>(app_key: &str, device_id: &str, mut visitor: F)
    where
        F: FnMut(&IAudioSessionControl2, &ISimpleAudioVolume) -> bool,
    {
        if device_id.is_empty() {
            return;
        }
        let my_pid = std::process::id();
        // SAFETY: Inicializa enumerador WASAPI COM y accede a interfaces de sesión del dispositivo especificado.
        unsafe {
            let Ok(enumerator) =
                CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
            else {
                return;
            };
            let mut scratch = Vec::new();
            let pcwstr = device_id_to_pcwstr(device_id, &mut scratch);
            let Ok(dev) = enumerator.GetDevice(pcwstr) else {
                return;
            };
            let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else {
                return;
            };
            let Ok(session_enum) = mgr.GetSessionEnumerator() else {
                return;
            };
            let Ok(sc) = session_enum.GetCount() else {
                return;
            };
            let mut pid_fallback: Option<HashMap<u32, String>> = None;
            for s in 0..sc {
                let Ok(session) = session_enum.GetSession(s) else {
                    continue;
                };
                let (Ok(ctrl2), Ok(vol)) = (
                    session.cast::<IAudioSessionControl2>(),
                    session.cast::<ISimpleAudioVolume>(),
                ) else {
                    continue;
                };
                let Ok(pid) = ctrl2.GetProcessId() else {
                    continue;
                };
                if pid == my_pid {
                    continue;
                }
                let key = Self::get_process_key_lazy(pid, &mut pid_fallback);
                if key.eq_ignore_ascii_case(app_key) && visitor(&ctrl2, &vol) {
                    break;
                }
            }
        }
    }

    /// Aplica volumen y/o mute en una sola pasada COM sobre las sesiones WASAPI del dispositivo.
    pub fn set_live_session_volume_and_mute(
        &self,
        app_key: &str,
        device_id: &str,
        level: Option<f32>,
        muted: Option<bool>,
    ) {
        if device_id.is_empty() || (level.is_none() && muted.is_none()) {
            return;
        }
        Self::visit_app_device_sessions(app_key, device_id, |_ctrl2, vol| {
            // SAFETY: `vol` es una interfaz COM ISimpleAudioVolume válida dentro del alcance de enumeración.
            unsafe {
                if let Some(lvl) = level {
                    let _ = vol.SetMasterVolume(sanitize_unit_float(lvl, 1.0), std::ptr::null());
                }
                if let Some(m) = muted {
                    let _ = vol.SetMute(m, std::ptr::null());
                }
            }
            false
        });
    }

    pub fn set_live_session_volume(&self, app_key: &str, device_id: &str, level: f32) {
        self.set_live_session_volume_and_mute(app_key, device_id, Some(level), None);
    }

    /// Prioriza sesiones activas (`AudioSessionStateActive`) sobre sesiones inactivas.
    pub fn get_live_session_volume(&self, app_key: &str, device_id: &str) -> Option<f32> {
        let mut active_vol: Option<f32> = None;
        let mut fallback_vol: Option<f32> = None;
        Self::visit_app_device_sessions(app_key, device_id, |ctrl2, vol| {
            // SAFETY: `ctrl2` y `vol` son interfaces COM válidas mientras se ejecuta el callback.
            unsafe {
                if let Ok(v) = vol.GetMasterVolume() {
                    let safe_v = sanitize_unit_float(v, 1.0);
                    let is_active = ctrl2
                        .GetState()
                        .map(|st| st == AudioSessionStateActive)
                        .unwrap_or(false);
                    if is_active {
                        active_vol = Some(safe_v);
                        return true;
                    }
                    if fallback_vol.is_none() {
                        fallback_vol = Some(safe_v);
                    }
                }
            }
            false
        });
        active_vol.or(fallback_vol)
    }

    pub fn save_app_persisted_state(
        key: &str,
        spk_vol: f32,
        spk_m: bool,
        phn_vol: f32,
        phn_m: bool,
    ) {
        let subkey = format!("Software\\DualAudioMixer\\Apps\\{}", key);
        let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `subkey_wide` es una cadena UTF-16 NUL-terminada bajo HKCU y `hkey` se cierra al terminar.
        unsafe {
            let mut hkey = HKEY::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_wide.as_ptr()),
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
                let sv: u32 = (sanitize_unit_float(spk_vol, 1.0) * 1000.0).round() as u32;
                let sm: u32 = if spk_m { 1 } else { 0 };
                let pv: u32 = (sanitize_unit_float(phn_vol, 1.0) * 1000.0).round() as u32;
                let pm: u32 = if phn_m { 1 } else { 0 };

                let _ = RegSetValueExW(hkey, w!("SpkVol"), 0, REG_DWORD, Some(&sv.to_le_bytes()));
                let _ = RegSetValueExW(hkey, w!("SpkMute"), 0, REG_DWORD, Some(&sm.to_le_bytes()));
                let _ = RegSetValueExW(hkey, w!("PhnVol"), 0, REG_DWORD, Some(&pv.to_le_bytes()));
                let _ = RegSetValueExW(hkey, w!("PhnMute"), 0, REG_DWORD, Some(&pm.to_le_bytes()));
                let _ = RegCloseKey(hkey);
            }
        }
    }

    // SAFETY: `hkey` debe ser una clave de Registro válida abierta con KEY_READ.
    unsafe fn read_reg_dword_or(hkey: HKEY, name: PCWSTR, default: u32) -> u32 {
        let mut val = default;
        let mut sz = 4u32;
        if RegQueryValueExW(
            hkey,
            name,
            None,
            None,
            Some(&mut val as *mut u32 as *mut u8),
            Some(&mut sz),
        )
        .is_ok()
        {
            val
        } else {
            default
        }
    }

    pub fn load_app_persisted_state(key: &str) -> Option<(f32, bool, f32, bool)> {
        let subkey = format!("Software\\DualAudioMixer\\Apps\\{}", key);
        let subkey_wide: Vec<u16> = subkey.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `subkey_wide` es UTF-16 NUL-terminado bajo HKCU y `hkey` se cierra antes de retornar.
        unsafe {
            let mut hkey = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(subkey_wide.as_ptr()),
                0,
                KEY_READ,
                &mut hkey,
            )
            .is_ok()
            {
                let sv = Self::read_reg_dword_or(hkey, w!("SpkVol"), 1000);
                let sm = Self::read_reg_dword_or(hkey, w!("SpkMute"), 0);
                let pv = Self::read_reg_dword_or(hkey, w!("PhnVol"), 1000);
                let pm = Self::read_reg_dword_or(hkey, w!("PhnMute"), 0);
                let _ = RegCloseKey(hkey);

                return Some((
                    sanitize_unit_float((sv as f32) / 1000.0, 1.0),
                    sm == 1,
                    sanitize_unit_float((pv as f32) / 1000.0, 1.0),
                    pm == 1,
                ));
            }
        }
        None
    }

    fn get_process_key_lazy(pid: u32, fallback_map: &mut Option<HashMap<u32, String>>) -> String {
        if pid == 0 {
            return "system_sounds".to_string();
        }
        if let Some(filename) = Self::query_process_filename(pid) {
            return normalize_app_key(&filename);
        }
        let map = fallback_map.get_or_insert_with(|| Self::snapshot_running_processes().1);
        if let Some(filename) = map.get(&pid) {
            return normalize_app_key(filename);
        }
        format!("pid_{}", pid)
    }

    fn query_process_filename(pid: u32) -> Option<String> {
        // SAFETY: `OpenProcess` abre solo consulta de ruta y cierra el handle inmediatamente después.
        unsafe {
            if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut name_buf = [0u16; 1024];
                let len = GetProcessImageFileNameW(handle, &mut name_buf);
                let _ = CloseHandle(handle);
                if len > 0 {
                    let full_path = String::from_utf16_lossy(&name_buf[..len as usize]);
                    if let Some(pos) = full_path.rfind('\\') {
                        return Some(full_path[pos + 1..].to_string());
                    }
                }
            }
        }
        None
    }

    fn get_process_info_with_map(
        pid: u32,
        pid_to_name: &HashMap<u32, String>,
    ) -> (String, String, String) {
        if pid == 0 {
            return (
                "system_sounds".to_string(),
                "SystemSounds".to_string(),
                "Sonidos del sistema".to_string(),
            );
        }
        if let Some(filename) = Self::query_process_filename(pid) {
            let key = normalize_app_key(&filename);
            let display = Self::format_app_name(&key);
            return (key, filename, display);
        }
        if let Some(filename) = pid_to_name.get(&pid) {
            let key = normalize_app_key(filename);
            let display = Self::format_app_name(&key);
            return (key, filename.clone(), display);
        }
        (
            format!("pid_{}", pid),
            format!("pid_{}.exe", pid),
            format!("PID {}", pid),
        )
    }

    pub fn format_app_name(raw: &str) -> String {
        if raw.eq_ignore_ascii_case("opera") {
            return "Opera".to_string();
        }
        if raw.eq_ignore_ascii_case("chrome") {
            return "Chrome".to_string();
        }
        if raw.eq_ignore_ascii_case("msedge") {
            return "Edge".to_string();
        }
        if raw.eq_ignore_ascii_case("spotify") {
            return "Spotify".to_string();
        }
        if raw.eq_ignore_ascii_case("discord") {
            return "Discord".to_string();
        }
        if raw.eq_ignore_ascii_case("antigravityf9") {
            return "Antigravity F9".to_string();
        }
        if raw.eq_ignore_ascii_case("antigravity") {
            return "Antigravity".to_string();
        }
        if raw.is_empty() {
            return "App".to_string();
        }
        let mut c = raw.chars();
        match c.next() {
            None => String::new(),
            Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        }
    }

    pub fn is_ignored_app(key: &str) -> bool {
        matches!(
            key,
            "dualaudiomixer"
                | "volumedispatcher"
                | "dual_cli"
                | "conhost"
                | "pwsh"
                | "powershell"
                | "cmd"
                | "simplewall"
                | "explorer"
                | "shellexperiencehost"
                | "searchhost"
                | "startmenuexperiencehost"
                | "taskhostw"
                | "svchost"
                | "sdiagnhost"
        )
    }

    fn spawn_mirror_worker_handle(
        pid: u32,
        target_device_id: String,
        gain_val: f32,
    ) -> MirrorWorkerHandle {
        let running = Arc::new(AtomicBool::new(true));
        let gain = Arc::new(AtomicU32::new(gain_val.to_bits()));
        let flag_c = Arc::clone(&running);
        let gain_c = Arc::clone(&gain);
        let handle = thread::spawn(move || {
            let _guard = ResetBoolOnDrop(Arc::clone(&flag_c));
            // SAFETY: El hilo worker inicializa su propio departamento COM MTA antes de activar WASAPI y lo cierra al salir.
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                Self::process_loopback_worker(pid, target_device_id, flag_c, gain_c);
                CoUninitialize();
            }
        });
        MirrorWorkerHandle {
            running,
            gain,
            thread: Some(handle),
        }
    }

    fn insert_spawned_mirror_worker(
        map: &mut HashMap<(u32, String), MirrorWorkerHandle>,
        pid: u32,
        target_id: &str,
        gain_val: f32,
    ) {
        let key_str = target_id.to_string();
        let handle = Self::spawn_mirror_worker_handle(pid, key_str.clone(), gain_val);
        map.insert((pid, key_str), handle);
    }

    /// Sincroniza los workers de Process Loopback per-app con la lista de rutas activas.
    /// - Detiene workers que ya no corresponden (ej. app muteada en destino o salida de Modo Dual).
    /// - Actualiza atómicamente la ganancia de workers ya activos (lock-free).
    /// - Crea un worker nuevo solo para `(pid, target_device_id)` nuevos.
    pub fn sync_mirror_routes(&self, routes: &[MirrorRoute]) {
        let mut desired: HashMap<(u32, &str), f32> = HashMap::with_capacity(routes.len());
        for r in routes {
            if r.target_device_id.is_empty() {
                continue;
            }
            let safe_gain = if r.gain.is_finite() {
                r.gain.clamp(0.0, 70.0)
            } else {
                1.0
            };
            desired.insert((r.pid, r.target_device_id.as_str()), safe_gain);
        }

        let mut to_join: Vec<MirrorWorkerHandle> = Vec::new();
        {
            let mut map = self.mirrors.lock().unwrap_or_else(|e| e.into_inner());
            let mut keep: HashMap<(u32, String), MirrorWorkerHandle> =
                HashMap::with_capacity(map.len());
            for (k, h) in map.drain() {
                if desired.contains_key(&(k.0, k.1.as_str())) && h.running.load(Ordering::SeqCst) {
                    keep.insert(k, h);
                } else {
                    h.running.store(false, Ordering::SeqCst);
                    to_join.push(h);
                }
            }
            *map = keep;

            for ((pid, target_id), gain_val) in desired {
                let mut updated = false;
                for (k, existing) in map.iter() {
                    if k.0 == pid && k.1 == target_id {
                        existing.gain.store(gain_val.to_bits(), Ordering::Release);
                        updated = true;
                        break;
                    }
                }
                if !updated {
                    Self::insert_spawned_mirror_worker(&mut map, pid, target_id, gain_val);
                }
            }
        }

        for mut h in to_join {
            h.stop_and_join();
        }
    }

    // SAFETY: Requiere COM inicializado en el hilo; los parámetros `AUDIOCLIENT_ACTIVATION_PARAMS` viven hasta `WaitForSingleObject`.
    unsafe fn activate_process_loopback_client(pid: u32) -> Option<IAudioClient> {
        let ev = CreateEventW(None, false, false, PCWSTR::null()).ok()?;
        let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };
        let raw_pv = RawPropVariantBlob {
            vt: 65, // VT_BLOB
            w_reserved1: 0,
            w_reserved2: 0,
            w_reserved3: 0,
            cb_size: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            _pad: 0,
            p_blob_data: (&mut params as *mut AUDIOCLIENT_ACTIVATION_PARAMS) as *mut u8,
        };
        let pv_ptr = (&raw_pv as *const RawPropVariantBlob) as *const windows::core::PROPVARIANT;

        let handler_obj = LoopbackActivationHandler {
            event: ev,
            result_client: Mutex::new(None),
        };
        let handler: IActivateAudioInterfaceCompletionHandler = handler_obj.into();
        let handler_impl: &LoopbackActivationHandler = handler.as_impl();

        let _op = match ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(pv_ptr),
            &handler,
        ) {
            Ok(op) => op,
            Err(_) => {
                let _ = CloseHandle(ev);
                return None;
            }
        };

        let _ = WaitForSingleObject(ev, 2000);
        let _ = CloseHandle(ev);

        handler_impl
            .result_client
            .lock()
            .ok()
            .and_then(|mut g| g.take())
    }

    // SAFETY: `p_format` debe ser nulo o apuntar a una estructura WAVEFORMATEX asignada por WASAPI válida.
    unsafe fn is_ieee_float_32(p_format: *const WAVEFORMATEX) -> bool {
        if p_format.is_null() {
            return false;
        }
        let fmt = std::ptr::read_unaligned(p_format);
        if fmt.wBitsPerSample != 32 {
            return false;
        }
        if fmt.wFormatTag == WAVE_FORMAT_IEEE_FLOAT_TAG {
            return true;
        }
        if fmt.wFormatTag == WAVE_FORMAT_EXTENSIBLE_TAG && fmt.cbSize >= 22 {
            let ext = std::ptr::read_unaligned(p_format as *const WAVEFORMATEXTENSIBLE);
            let sub = ext.SubFormat;
            return sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
        }
        false
    }

    // SAFETY: Requiere COM inicializado en el hilo worker actual.
    unsafe fn process_loopback_worker(
        pid: u32,
        target_device_id: String,
        running: Arc<AtomicBool>,
        gain: Arc<AtomicU32>,
    ) {
        let mut retries = 0u32;
        while running.load(Ordering::SeqCst) {
            let should_retry =
                Self::run_process_loopback_session(pid, &target_device_id, &running, &gain);
            if !should_retry || !running.load(Ordering::SeqCst) {
                break;
            }
            retries = retries.saturating_add(1);
            if retries > 10 {
                break;
            }
            thread::sleep(Duration::from_millis(400));
        }
    }

    // SAFETY: `p_format` debe apuntar a un WAVEFORMATEX válido mientras se inicializan ambos clientes WASAPI.
    unsafe fn init_loopback_capture_client(
        pid: u32,
        p_format: *const WAVEFORMATEX,
        buffer_hns: i64,
    ) -> Option<(IAudioClient, Option<HANDLE>)> {
        let client_cap = Self::activate_process_loopback_client(pid)?;
        if let Ok(ev) = CreateEventW(None, false, false, PCWSTR::null()) {
            let init_ok = client_cap
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    STREAMFLAGS_LOOPBACK | STREAMFLAGS_EVENTCALLBACK,
                    buffer_hns,
                    0,
                    p_format,
                    None,
                )
                .is_ok();
            if init_ok && client_cap.SetEventHandle(ev).is_ok() {
                return Some((client_cap, Some(ev)));
            }
            let _ = CloseHandle(ev);
        }

        let fallback_cap = Self::activate_process_loopback_client(pid)?;
        if fallback_cap
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                STREAMFLAGS_LOOPBACK,
                buffer_hns,
                0,
                p_format,
                None,
            )
            .is_ok()
        {
            return Some((fallback_cap, None));
        }
        None
    }

    fn apply_float32_gain_with_limiter(
        src: &[f32],
        dst: &mut [f32],
        channels: usize,
        target_gain: f32,
        current_gain: &mut f32,
    ) {
        let total_frames = (src.len() / channels).max(1);
        let max_rise_per_frame = 0.5f32 / (total_frames as f32);
        let fall_per_frame = if target_gain < *current_gain {
            (*current_gain - target_gain) / (total_frames as f32)
        } else {
            0.0
        };

        for frame_idx in 0..total_frames {
            let base = frame_idx * channels;
            let mut frame_peak = 0.0f32;
            for ch in 0..channels {
                frame_peak = frame_peak.max(src[base + ch].abs());
            }

            if target_gain < *current_gain {
                *current_gain = (*current_gain - fall_per_frame).max(target_gain);
            } else if target_gain > *current_gain {
                *current_gain = (*current_gain + max_rise_per_frame).min(target_gain);
            }

            if frame_peak * *current_gain > 0.92 {
                *current_gain = (0.92 / frame_peak.max(0.0001)).min(*current_gain);
            }

            for ch in 0..channels {
                dst[base + ch] = (src[base + ch] * *current_gain).clamp(-0.95, 0.95);
            }
        }
    }

    // SAFETY: `capture`, `client_ren` y `render` deben estar iniciados; los punteros de buffer son exclusivos hasta ReleaseBuffer.
    #[allow(clippy::too_many_arguments)]
    unsafe fn drain_loopback_packets(
        capture: &IAudioCaptureClient,
        client_ren: &IAudioClient,
        render: &IAudioRenderClient,
        ren_buf_frames: u32,
        block_align: usize,
        channels: usize,
        is_float32: bool,
        silent_flag: u32,
        running: &Arc<AtomicBool>,
        gain: &Arc<AtomicU32>,
        current_gain: &mut f32,
        mut packet_size: u32,
    ) -> bool {
        while packet_size > 0 && running.load(Ordering::SeqCst) {
            let mut p_data = std::ptr::null_mut();
            let mut num_frames = 0u32;
            let mut flags = 0u32;

            if capture
                .GetBuffer(&mut p_data, &mut num_frames, &mut flags, None, None)
                .is_err()
            {
                return true;
            }

            let padding = client_ren.GetCurrentPadding().unwrap_or(0);
            let available = ren_buf_frames.saturating_sub(padding);
            if num_frames > 0 && available >= num_frames {
                if let Ok(p_render_data) = render.GetBuffer(num_frames) {
                    let bytes_to_copy = (num_frames as usize) * block_align;
                    let target_gain = f32::from_bits(gain.load(Ordering::Acquire));
                    let is_silent = (flags & silent_flag) != 0;

                    if is_silent || target_gain <= 0.001 {
                        std::ptr::write_bytes(p_render_data, 0, bytes_to_copy);
                        *current_gain = target_gain;
                    } else if is_float32 {
                        let num_floats = bytes_to_copy / std::mem::size_of::<f32>();
                        let src = std::slice::from_raw_parts(p_data as *const f32, num_floats);
                        let dst =
                            std::slice::from_raw_parts_mut(p_render_data as *mut f32, num_floats);
                        Self::apply_float32_gain_with_limiter(
                            src,
                            dst,
                            channels,
                            target_gain,
                            current_gain,
                        );
                    } else {
                        std::ptr::copy_nonoverlapping(p_data, p_render_data, bytes_to_copy);
                    }
                    let _ = render.ReleaseBuffer(num_frames, 0);
                }
            }
            let _ = capture.ReleaseBuffer(num_frames);

            match capture.GetNextPacketSize() {
                Ok(next) => packet_size = next,
                Err(_) => return true,
            }
        }
        false
    }

    // SAFETY: Requiere COM inicializado en el hilo worker; libera `p_format` y `h_event` antes de salir.
    unsafe fn run_process_loopback_session(
        pid: u32,
        target_device_id: &str,
        running: &Arc<AtomicBool>,
        gain: &Arc<AtomicU32>,
    ) -> bool {
        if target_device_id.is_empty() {
            return false;
        }
        let Ok(enumerator) =
            CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return false;
        };

        let mut scratch = Vec::new();
        let target_w = device_id_to_pcwstr(target_device_id, &mut scratch);
        let Ok(dev_ren) = enumerator.GetDevice(target_w) else {
            return true;
        };
        let Ok(client_ren) = dev_ren.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
            return true;
        };

        // VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK no implementa GetMixFormat();
        // usamos el MixFormat del dispositivo destino para coincidir 1:1 en canales y Hz.
        let Ok(p_format) = client_ren.GetMixFormat() else {
            return true;
        };
        let is_float32 = Self::is_ieee_float_32(p_format);
        let fmt = std::ptr::read_unaligned(p_format);
        let block_align = fmt.nBlockAlign as usize;
        let channels = (fmt.nChannels as usize).max(1);
        let buffer_hns: i64 = 500_000;

        let cap_opt = Self::init_loopback_capture_client(pid, p_format, buffer_hns);
        let ren_ok = cap_opt.is_some()
            && client_ren
                .Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    STREAMFLAGS_AUTOCONVERTPCM | STREAMFLAGS_SRC_DEFAULT_QUALITY,
                    buffer_hns,
                    0,
                    p_format,
                    None,
                )
                .is_ok();
        CoTaskMemFree(Some(p_format as *const c_void));

        let Some((client_cap, h_event)) = cap_opt else {
            return true;
        };
        if !ren_ok {
            if let Some(ev) = h_event {
                let _ = CloseHandle(ev);
            }
            return true;
        }

        let ren_buf_frames = client_ren.GetBufferSize().unwrap_or(0);
        let (Ok(capture), Ok(render)) = (
            client_cap.GetService::<IAudioCaptureClient>(),
            client_ren.GetService::<IAudioRenderClient>(),
        ) else {
            if let Some(ev) = h_event {
                let _ = CloseHandle(ev);
            }
            return true;
        };

        let _ = client_cap.Start();
        let _ = client_ren.Start();

        let mut current_gain = 1.0f32;
        let mut device_lost = false;
        let silent_flag = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;

        while running.load(Ordering::SeqCst) {
            let Ok(packet_size) = capture.GetNextPacketSize() else {
                device_lost = true;
                break;
            };
            if packet_size == 0 {
                if let Some(ev) = h_event {
                    let _ = WaitForSingleObject(ev, 15);
                } else {
                    thread::sleep(Duration::from_millis(5));
                }
                continue;
            }
            device_lost = Self::drain_loopback_packets(
                &capture,
                &client_ren,
                &render,
                ren_buf_frames,
                block_align,
                channels,
                is_float32,
                silent_flag,
                running,
                gain,
                &mut current_gain,
                packet_size,
            );
            if device_lost {
                break;
            }
        }

        let _ = client_cap.Stop();
        let _ = client_ren.Stop();
        if let Some(ev) = h_event {
            let _ = CloseHandle(ev);
        }
        device_lost
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_ep(
        id: &str,
        short_name: &str,
        adapter: &str,
        form_factor: u32,
        is_default: bool,
        hint: &str,
    ) -> EndpointInfo {
        let friendly_name = if adapter.is_empty() {
            short_name.to_string()
        } else {
            format!("{} ({})", short_name, adapter)
        };
        EndpointInfo {
            id: id.to_string(),
            friendly_name,
            short_name: short_name.to_string(),
            adapter_name: adapter.to_string(),
            form_factor,
            devnode_hint: hint.to_string(),
            is_default,
        }
    }

    #[test]
    fn normalize_and_sanitize_edge_cases() {
        assert_eq!(normalize_app_key("Opera.EXE"), "opera");
        assert_eq!(normalize_app_key("spotify"), "spotify");
        assert_eq!(normalize_app_key(""), "");

        assert_eq!(sanitize_unit_float(f32::NAN, 0.5), 0.5);
        assert_eq!(sanitize_unit_float(f32::INFINITY, 0.7), 0.7);
        assert_eq!(sanitize_unit_float(-0.4, 0.5), 0.0);
        assert_eq!(sanitize_unit_float(1.6, 0.5), 1.0);
        assert!((sanitize_unit_float(0.42, 0.5) - 0.42).abs() < 1e-6);
    }

    #[test]
    fn property_store_matcher_distinguishes_realtek_and_usb_endpoints() {
        let spk_hint = r"{2}.\\?\hdaudio#func_01&ven_10ec&dev_0280&subsys_102805a4&rev_1000#4&51c6720&0&0001#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\elineoutwave";
        let phn_hint = r"{2}.\\?\hdaudio#func_01&ven_10ec&dev_0280&subsys_102805a4&rev_1000#4&51c6720&0&0001#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\eduplicatedhpspeakerwave";

        let spk_m = PropertyStoreMatcher::from_endpoint("{0.0.0.00000000}.{1111}", spk_hint);
        let phn_m = PropertyStoreMatcher::from_endpoint("{0.0.0.00000000}.{2222}", phn_hint);

        let reg_spk = r"{2}.\\?\hdaudio#func_01&ven_10ec&dev_0280&subsys_102805a4&rev_1000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\elineouttopo/00010001";
        let reg_phn = r"{2}.\\?\hdaudio#func_01&ven_10ec&dev_0280&subsys_102805a4&rev_1000#{6994ad04-93ef-11d0-a3cc-00a0c9223196}\eduplicatedhpspeakertopo/00010001";

        assert!(spk_m.matches_dev_part(reg_spk));
        assert!(!spk_m.matches_dev_part(reg_phn));
        assert!(phn_m.matches_dev_part(reg_phn));
        assert!(!phn_m.matches_dev_part(reg_spk));

        let guid_matcher = PropertyStoreMatcher::from_endpoint("{0.0.0.00000000}.{abcd-ef}", "");
        assert!(guid_matcher.matches_dev_part("{0.0.0.00000000}.{abcd-ef}"));
        assert!(!guid_matcher.matches_dev_part(reg_spk));
    }

    #[test]
    fn auto_detect_picks_speakers_and_headphones_even_with_same_form_factor() {
        let eps = vec![
            mk_ep(
                "{phn}",
                "Audifonos",
                "High Definition Audio Device",
                1,
                true,
                "",
            ),
            mk_ep(
                "{spk}",
                "Altavoces",
                "High Definition Audio Device",
                1,
                false,
                "",
            ),
        ];
        let pair = pick_default_device_pair(&eps);
        assert_eq!(pair.speaker_id, "{spk}");
        assert_eq!(pair.phone_id, "{phn}");
        assert!(pair.has_dual_devices());
    }

    #[test]
    fn auto_detect_prefers_physical_speakers_over_hdmi_and_picks_usb_headset() {
        let eps = vec![
            mk_ep(
                "{hdmi}",
                "DELL U2720Q",
                "NVIDIA High Definition Audio",
                9,
                false,
                "",
            ),
            mk_ep("{spk}", "Speakers", "Realtek(R) Audio", 1, false, ""),
            mk_ep("{usb}", "Headset Earphone", "HyperX Cloud II", 5, true, ""),
        ];
        let pair = pick_default_device_pair(&eps);
        assert_eq!(pair.speaker_id, "{spk}");
        assert_eq!(pair.phone_id, "{usb}");
    }

    #[test]
    fn resolve_saved_pair_handles_stale_or_single_device_gracefully() {
        let eps = vec![
            mk_ep("{spk}", "Speakers", "Realtek", 1, true, ""),
            mk_ep("{phn}", "Headphones", "USB DAC", 3, false, ""),
        ];
        let custom = resolve_device_pair_from_list(&eps, Some("{phn}"), Some("{spk}"));
        assert_eq!(custom.speaker_id, "{phn}");
        assert_eq!(custom.phone_id, "{spk}");

        let stale = resolve_device_pair_from_list(&eps, Some("{missing}"), Some("{phn}"));
        assert_eq!(stale.speaker_id, "{spk}");
        assert_eq!(stale.phone_id, "{phn}");

        let single = resolve_device_pair_from_list(&eps[..1], Some("{spk}"), Some("{missing}"));
        assert_eq!(single.speaker_id, "{spk}");
        assert_eq!(single.phone_id, "");
        assert!(!single.has_dual_devices());
    }

    #[test]
    fn compute_mirror_routes_applies_inverse_floor_compensation() {
        let sess = AppSession {
            key: "opera".to_string(),
            exe_name: "opera.exe".to_string(),
            name: "Opera".to_string(),
            pid: 4242,
            spk_pids: vec![4242],
            phn_pids: vec![],
            live_on_spk: true,
            live_on_phn: false,
            has_spk_session: true,
            has_phn_session: false,
            spk_volume: 0.0,
            spk_muted: true,
            spk_subkeys: vec![],
            phn_volume: 1.0,
            phn_muted: false,
            phn_subkeys: vec![],
        };

        assert!(AudioEngine::compute_mirror_routes(
            std::slice::from_ref(&sess),
            false,
            "{spk}",
            "{phn}"
        )
        .is_empty());
        assert!(
            AudioEngine::compute_mirror_routes(std::slice::from_ref(&sess), true, "{spk}", "")
                .is_empty()
        );

        let routes =
            AudioEngine::compute_mirror_routes(std::slice::from_ref(&sess), true, "{spk}", "{phn}");
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].target_device_id, "{phn}");
        assert!((routes[0].gain - (1.0 / DUAL_FLOOR_SPK)).abs() < 0.01);

        let mut both_live = sess;
        both_live.live_on_phn = true;
        assert!(
            AudioEngine::compute_mirror_routes(&[both_live], true, "{spk}", "{phn}").is_empty()
        );
    }
}
