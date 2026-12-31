//! # audio-engine
//! WASAPI capture: render-device loopback (system/desktop audio) plus **process
//! loopback** (`AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`) for per-app audio, a
//! root-PID resolver for child-process trees, QPC gap filling and a soft-limiter,
//! and a multi-track mixer. Canonical internal format is 48 kHz stereo float32.

mod mic;
mod process_loopback;
mod stream;
mod timeline;

pub use mic::{
    LIMITER_THRESHOLD, MAX_MIC_GAIN, MIN_MIC_GAIN, MicCapture, apply_gain, clamp_gain,
    classify_mic_init_error,
};
pub use process_loopback::{LoopbackMode, ProcessLoopback};
pub use timeline::{BLOCK_FRAMES, GAP_EPS_US, SILENCE_HOLD_US, Timeline, TimelineStats};

use core_types::AudioConfig;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY};
use windows::Win32::Media::Audio::{
    DEVICE_STATE, EDataFlow, ERole, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};
use windows::core::{Interface, PCWSTR, implement, w};

/// CLSID for the MMDeviceEnumerator COM coclass (not exposed as a const by
/// `windows` 0.101): {BCDE0395-E52F-467C-8E3D-C4579291692E}.
fn clsid_mm_device_enumerator() -> windows::core::GUID {
    windows::core::GUID::from_values(
        0xBCDE0395,
        0xE52F,
        0x467C,
        [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    )
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("device unavailable")]
    NoDevice,
    #[error("not implemented yet: {0}")]
    NotImplemented(&'static str),
    /// `ActivateAudioInterfaceAsync` failed to start the activation (HRESULT).
    #[error("audio activation failed (0x{0:08X})")]
    Activation(i32),
    /// The agile activation completion handler did not fire within 5 s.
    #[error("audio activation timed out")]
    ActivationTimeout,
    /// A WASAPI call failed (HRESULT).
    #[error("WASAPI call failed (0x{0:08X})")]
    Wasapi(i32),
    /// The microphone is held by another application in Exclusive Mode
    /// (`AUDCLNT_E_DEVICE_IN_USE`). Warning, not fatal: the other tracks keep recording.
    #[error(
        "microphone is in Exclusive Mode in another application; close it or turn off exclusive control for this device"
    )]
    MicrophoneExclusiveMode,
}

impl AudioError {
    /// True for the graceful Exclusive Mode warning on mic capture.
    pub fn is_exclusive_mode_blocked(&self) -> bool {
        matches!(self, AudioError::MicrophoneExclusiveMode)
    }
}

/// RAII registration of the calling thread with the MMCSS "Pro Audio" task.
/// Enter it at the top of a capture read thread; reverts on drop.
pub struct ProAudio {
    handle: HANDLE,
}

impl ProAudio {
    /// Register the calling thread as MMCSS "Pro Audio". Returns `None` if the
    /// service refused (the thread simply keeps normal priority).
    pub fn enter() -> Option<Self> {
        let mut task_index = 0u32;
        match unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task_index) } {
            Ok(handle) if !handle.is_invalid() => Some(Self { handle }),
            _ => None,
        }
    }
}

impl Drop for ProAudio {
    fn drop(&mut self) {
        unsafe {
            let _ = AvRevertMmThreadCharacteristics(self.handle);
        }
    }
}

/// Which sources to record.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CaptureTargets {
    /// System/desktop render-device loopback.
    pub desktop: bool,
    /// Per-process loopback targets (root PIDs).
    pub processes: Vec<u32>,
    /// Microphone device id, if any.
    pub mic: Option<String>,
}

/// One mixed float32 audio block ready for AAC encoding.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBlock {
    pub samples: Vec<f32>,
    pub config: AudioConfig,
    pub qpc_us: i64,
}

/// Soft limiter coefficient in [-1, 1] to prevent clipping before encode (pure).
pub fn soft_limit(sample: f32, threshold: f32) -> f32 {
    if sample.abs() <= threshold {
        sample
    } else {
        threshold + (sample.abs() - threshold).tanh() * (1.0 - threshold) * sample.signum()
    }
}

/// A live audio session. Slice: WASAPI loopback init + read thread.
pub trait AudioSource: Send {
    fn config(&self) -> &AudioConfig;
    /// Slice: activate loopback and pull the next block.
    fn read_block(&mut self) -> Result<Option<AudioBlock>, AudioError>;
}

/// A discovered audio-emitting application, resolved to its root process.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AudioAppInfo {
    /// Session display name (WASAPI), if any.
    pub name: String,
    /// Root process image name (e.g. `Discord.exe`).
    pub process_name: String,
    /// A session's own PID (a child renderer for Electron apps).
    pub pid: u32,
    /// Root ancestor PID — the loopback target for the whole app tree.
    pub root_pid: u32,
    pub is_system_sounds: bool,
}

/// Snapshot every live process: pid -> (parent pid, image name).
fn process_table() -> HashMap<u32, (u32, String)> {
    let mut map = HashMap::new();
    unsafe {
        let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
            Ok(h) => h,
            Err(_) => return map,
        };
        if snap == HANDLE::default() {
            return map;
        }
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut entry).is_ok() {
            loop {
                map.insert(
                    entry.th32ProcessID,
                    (entry.th32ParentProcessID, exe_to_string(&entry.szExeFile)),
                );
                if Process32NextW(snap, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
    map
}

fn exe_to_string(a: &[u16]) -> String {
    let end = a.iter().position(|&c| c == 0).unwrap_or(a.len());
    String::from_utf16_lossy(&a[..end])
}

/// Read a null-terminated wide string from a (possibly null) `PWSTR`.
fn pwstr_to_string(pw: windows::core::PWSTR) -> String {
    if pw.0.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    unsafe {
        while *pw.0.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(pw.0, len))
    }
}

/// Walk the parent chain up while each ancestor shares the same image name —
/// the root of a Chromium/Electron process tree (Discord/Spotify/etc). Falls
/// back to `pid` if it is unknown.
pub fn resolve_root_pid(pid: u32, table: &HashMap<u32, (u32, String)>) -> u32 {
    let Some((_, exe)) = table.get(&pid) else {
        return pid;
    };
    let exe = exe.clone();
    let mut cur = pid;
    // Guard against cycles / pathological depth.
    for _ in 0..64 {
        // `table.get(cur)` yields (parent_of_cur, name_of_cur).
        let Some((ppid, _)) = table.get(&cur) else {
            break;
        };
        if *ppid == cur {
            break;
        }
        // Move up only while the PARENT shares the same image name.
        match table.get(ppid) {
            Some((_, pexe)) if *pexe == exe => cur = *ppid,
            _ => break,
        }
    }
    cur
}

/// Enumerate active audio sessions on the default render endpoint and resolve
/// each to its root process. Groups multiple sessions belonging to one app.
pub fn discover_audio_sessions() -> Result<Vec<AudioAppInfo>, AudioError> {
    unsafe {
        // MTA for the whole call; harmless if the thread is already initialized.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let result = discover_inner();
        CoUninitialize();
        result
    }
}

unsafe fn discover_inner() -> Result<Vec<AudioAppInfo>, AudioError> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&clsid_mm_device_enumerator(), None, CLSCTX_INPROC_SERVER)
                .map_err(|_| AudioError::NoDevice)?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|_| AudioError::NoDevice)?;
        let manager: IAudioSessionManager2 = device
            .Activate(CLSCTX_INPROC_SERVER, None)
            .map_err(|_| AudioError::NoDevice)?;
        let sessions = manager
            .GetSessionEnumerator()
            .map_err(|_| AudioError::NoDevice)?;
        let count = sessions.GetCount().map_err(|_| AudioError::NoDevice)?;

        let table = process_table();
        let mut out: Vec<AudioAppInfo> = Vec::new();
        for i in 0..count {
            let Ok(ctrl) = sessions.GetSession(i) else {
                continue;
            };
            let Ok(c2) = ctrl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let pid = c2.GetProcessId().unwrap_or(0);
            let is_sys = c2.IsSystemSoundsSession() == windows::core::HRESULT(0);
            let name = match c2.GetDisplayName() {
                Ok(pw) => {
                    let s = pwstr_to_string(pw);
                    CoTaskMemFree(Some(pw.0 as *const core::ffi::c_void));
                    s
                }
                Err(_) => String::new(),
            };
            let root = resolve_root_pid(pid, &table);
            let process_name = table
                .get(&root)
                .map(|(_, e)| e.clone())
                .unwrap_or_else(|| format!("pid:{root}"));
            // Dedup by (root_pid, is_system_sounds): keep the first named session.
            if let Some(existing) = out
                .iter_mut()
                .find(|a| a.root_pid == root && a.is_system_sounds == is_sys)
            {
                if existing.name.is_empty() && !name.is_empty() {
                    existing.name = name;
                }
            } else {
                out.push(AudioAppInfo {
                    name,
                    process_name,
                    pid,
                    root_pid: root,
                    is_system_sounds: is_sys,
                });
            }
        }
        Ok(out)
    }
}

/// `IMMNotificationClient` sink; flips a shared flag on any endpoint change.
#[derive(Default)]
#[implement(IMMNotificationClient)]
struct EndpointWatcher {
    changed: Arc<AtomicBool>,
}

impl IMMNotificationClient_Impl for EndpointWatcher_Impl {
    fn OnDeviceStateChanged(
        &self,
        _id: &PCWSTR,
        _state: DEVICE_STATE,
    ) -> windows::core::Result<()> {
        self.changed.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn OnDeviceAdded(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.changed.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn OnDeviceRemoved(&self, _id: &PCWSTR) -> windows::core::Result<()> {
        self.changed.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn OnDefaultDeviceChanged(
        &self,
        _flow: EDataFlow,
        _role: ERole,
        _id: &PCWSTR,
    ) -> windows::core::Result<()> {
        self.changed.store(true, Ordering::Relaxed);
        Ok(())
    }
    fn OnPropertyValueChanged(
        &self,
        _id: &PCWSTR,
        _key: &PROPERTYKEY,
    ) -> windows::core::Result<()> {
        Ok(())
    }
}

/// Registers an `IMMNotificationClient` on the device enumerator so app audio
/// capture can react to default-endpoint / device changes. Call `changed()` to
/// poll (and reset) the flag; unregisters on drop.
pub struct DeviceWatcher {
    client: IMMNotificationClient,
    enumerator: IMMDeviceEnumerator,
    changed: Arc<AtomicBool>,
}

impl DeviceWatcher {
    /// Registers the callback; initializes COM (MTA) itself and balances on drop.
    pub fn register() -> Result<Self, AudioError> {
        let changed = Arc::new(AtomicBool::new(false));
        let client: IMMNotificationClient = EndpointWatcher {
            changed: changed.clone(),
        }
        .into();
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let r = CoCreateInstance::<_, IMMDeviceEnumerator>(
                &clsid_mm_device_enumerator(),
                None,
                CLSCTX_INPROC_SERVER,
            )
            .and_then(|enumerator| {
                enumerator.RegisterEndpointNotificationCallback(&client)?;
                Ok(Self {
                    client,
                    enumerator,
                    changed,
                })
            });
            if r.is_err() {
                CoUninitialize();
            }
            r.map_err(|_| AudioError::NoDevice)
        }
    }

    /// True (once) if any endpoint change fired since the last call.
    pub fn changed(&self) -> bool {
        self.changed.swap(false, Ordering::Relaxed)
    }
}

impl Drop for DeviceWatcher {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .enumerator
                .UnregisterEndpointNotificationCallback(&self.client);
            CoUninitialize();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_root_of_same_exe_tree() {
        // Discord.exe renderer(300) <- worker(200) <- main(100); main's parent is
        // explorer.exe(1). The root of the SAME-exe tree is 100.
        let mut t: HashMap<u32, (u32, String)> = HashMap::new();
        t.insert(300, (200, "Discord.exe".into()));
        t.insert(200, (100, "Discord.exe".into()));
        t.insert(100, (1, "Discord.exe".into()));
        t.insert(1, (0, "explorer.exe".into()));
        assert_eq!(resolve_root_pid(300, &t), 100);
        assert_eq!(resolve_root_pid(100, &t), 100);
        // Unknown pid returns itself.
        assert_eq!(resolve_root_pid(999, &t), 999);
    }

    #[test]
    fn limiter_stays_in_range() {
        for i in -200..200 {
            let s = i as f32 / 100.0;
            let l = soft_limit(s, 0.9);
            assert!(l.abs() <= 1.0 + 1e-6, "out of range: {l}");
        }
    }
}
