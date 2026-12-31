//! Shared WASAPI capture plumbing used by process loopback and microphone capture.
//!
//! Everything here works on the canonical internal format **48 kHz stereo
//! float32**: `Initialize` is called with
//! `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY`
//! so WASAPI (not us) converts the endpoint / process mix into that format.
//! On a process-loopback client we NEVER call `GetMixFormat`,
//! `IsFormatSupported`, `GetDevicePeriod`, `GetCurrentPadding` or `GetBufferSize`
//! (they return `E_NOTIMPL`): we only use `Initialize`, `GetService`,
//! `SetEventHandle`, `Start`, `Stop` and the `IAudioCaptureClient` methods.

use core_types::AudioConfig;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Performance::QueryPerformanceCounter;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, IUnknown, Interface, PCWSTR, Ref, implement};

use crate::timeline::Timeline;
use crate::{AudioBlock, AudioError};

/// `WAVE_FORMAT_IEEE_FLOAT` (not exported by `windows` 0.101 under that name).
pub(crate) const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

/// Canonical internal format: 48 kHz, stereo, float32.
pub(crate) const CANONICAL_RATE: u32 = 48_000;
pub(crate) const CANONICAL_CHANNELS: u16 = 2;

/// The canonical 48 kHz stereo float32 `WAVEFORMATEX` handed to `Initialize`.
pub(crate) fn canonical_wave_format() -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CANONICAL_CHANNELS,
        nSamplesPerSec: CANONICAL_RATE,
        nAvgBytesPerSec: CANONICAL_RATE * (CANONICAL_CHANNELS as u32) * 4,
        nBlockAlign: CANONICAL_CHANNELS * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// QPC frequency in ticks/second (cached; 10 MHz on every shipping Windows).
fn qpc_frequency() -> i64 {
    static FREQ: OnceLock<i64> = OnceLock::new();
    *FREQ.get_or_init(|| {
        let mut f = 0i64;
        if unsafe { windows::Win32::System::Performance::QueryPerformanceFrequency(&mut f) }.is_ok()
            && f > 0
        {
            f
        } else {
            10_000_000
        }
    })
}

/// QPC ticks -> microseconds.
pub(crate) fn ticks_to_us(ticks: i64) -> i64 {
    ticks.saturating_mul(1_000_000) / qpc_frequency()
}

/// Current QPC time in microseconds.
pub(crate) fn qpc_now_us() -> i64 {
    let mut t = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut t);
    }
    ticks_to_us(t)
}

/// MTA COM init paired with `CoUninitialize` on drop. `owned` is false when
/// the thread was already in a different apartment (`RPC_E_CHANGED_MODE`) —
/// in that case we must not uninitialize someone else's apartment.
pub(crate) struct ComGuard {
    owned: bool,
}

impl ComGuard {
    pub(crate) fn mta() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self { owned: hr.is_ok() }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.owned {
            unsafe { CoUninitialize() };
        }
    }
}

fn wasapi_err(e: &windows::core::Error) -> AudioError {
    AudioError::Wasapi(e.code().0)
}

/// Completion handler for `ActivateAudioInterfaceAsync`. `#[implement]` in
/// `windows-implement` 0.101 is agile by default (`IAgileObject` + `IMarshal`
/// free-threaded tear-off), which is required because the callback fires on a
/// WASAPI worker thread. It must be `Send + Sync`: the shared
/// `(Mutex, Condvar)` pair qualifies.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct ActivationHandler {
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for ActivationHandler_Impl {
    fn ActivateCompleted(
        &self,
        _operation: Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let (lock, cv) = &*self.done;
        if let Ok(mut done) = lock.lock() {
            *done = true;
        }
        cv.notify_all();
        Ok(())
    }
}

/// `ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, IAudioClient, ...)`
/// with `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS` (INCLUDE or EXCLUDE the target
/// process tree). Blocks until the agile completion handler fires (5 s timeout).
pub(crate) unsafe fn activate_process_loopback(
    target_pid: u32,
    include_tree: bool,
) -> Result<IAudioClient, AudioError> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: target_pid,
                ProcessLoopbackMode: if include_tree {
                    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE
                } else {
                    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE
                },
            },
        },
    };

    // CRITICAL: the activation params PROPVARIANT must be a `VT_BLOB` pointing
    // at `AUDIOCLIENT_ACTIVATION_PARAMS`. Two traps in `windows` 0.101:
    //  1. `InitPropVariantFromBuffer` builds VT_VECTOR|VT_UI1 (0x1011), which
    //     `ActivateAudioInterfaceAsync` rejects with E_INVALIDARG (0x80070057)
    //     — build the VT_BLOB by hand.
    //  2. `PROPVARIANT` implements `Drop` as `PropVariantClear`, which frees
    //     `blob.pBlobData` with CoTaskMemFree. Our blob points at the stack
    //     `params` above, so a normal drop corrupts the heap
    //     (STATUS_HEAP_CORRUPTION 0xC0000374 right after activation; verified
    //     on Win10 19045). Wrap it in `ManuallyDrop`: the API deep-copies the
    //     params and we allocated nothing, so there is nothing to clear.
    let mut prop = PROPVARIANT::default();
    unsafe {
        let pv = &mut *prop.Anonymous.Anonymous;
        pv.vt = VT_BLOB;
        pv.Anonymous.blob = BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: &params as *const AUDIOCLIENT_ACTIVATION_PARAMS as *mut u8,
        };
    }
    let prop = std::mem::ManuallyDrop::new(prop);

    let signal = Arc::new((Mutex::new(false), Condvar::new()));
    let handler: IActivateAudioInterfaceCompletionHandler = ActivationHandler {
        done: signal.clone(),
    }
    .into();

    let op: IActivateAudioInterfaceAsyncOperation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &handler,
        )
    }
    .map_err(|e| AudioError::Activation(e.code().0))?;

    // Wait for ActivateCompleted on the WASAPI callback thread.
    {
        let (lock, cv) = &*signal;
        let guard = lock.lock().map_err(|_| AudioError::ActivationTimeout)?;
        let (guard, _timed_out) = cv
            .wait_timeout_while(guard, Duration::from_secs(5), |done| !*done)
            .map_err(|_| AudioError::ActivationTimeout)?;
        let completed = *guard;
        drop(guard);
        if !completed {
            return Err(AudioError::ActivationTimeout);
        }
    }

    let mut activate_hr = HRESULT(0);
    let mut activated: Option<IUnknown> = None;
    unsafe { op.GetActivateResult(&mut activate_hr, &mut activated) }
        .map_err(|e| AudioError::Activation(e.code().0))?;
    activate_hr
        .ok()
        .map_err(|e| AudioError::Activation(e.code().0))?;
    let activated = activated.ok_or(AudioError::Activation(activate_hr.0))?;
    activated
        .cast::<IAudioClient>()
        .map_err(|e| AudioError::Activation(e.code().0))
}

/// A started WASAPI capture client producing canonical 48 kHz stereo float32
/// blocks on a QPC timeline. Shared by `ProcessLoopback` and `MicCapture`.
pub(crate) struct CaptureStream {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
    timeline: Timeline,
    started: bool,
}

// SAFETY: the stream is created in an MTA apartment and WASAPI's `IAudioClient`
// / `IAudioCaptureClient` are free-threaded (agile) objects; the event HANDLE is
// a kernel handle usable from any thread. `&mut self` guarantees a single
// caller at a time, so moving the stream to a capture thread is sound.
unsafe impl Send for CaptureStream {}

impl CaptureStream {
    /// Initialize `client` in shared mode with the canonical format,
    /// `AUTOCONVERTPCM | SRC_DEFAULT_QUALITY | EVENTCALLBACK` plus
    /// `extra_flags` (e.g. `AUDCLNT_STREAMFLAGS_LOOPBACK`), register the event
    /// and `Start` the stream. On error the client is left stopped/untouched.
    pub(crate) unsafe fn start(
        client: IAudioClient,
        extra_flags: u32,
        config: AudioConfig,
    ) -> windows::core::Result<Self> {
        let format = canonical_wave_format();
        let flags = extra_flags
            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        unsafe {
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 0, 0, &format, None)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            let event = CreateEventW(None, false, false, PCWSTR::null())?;
            if let Err(e) = client.SetEventHandle(event) {
                let _ = CloseHandle(event);
                return Err(e);
            }
            if let Err(e) = client.Start() {
                let _ = CloseHandle(event);
                return Err(e);
            }
            Ok(Self {
                client,
                capture,
                event,
                timeline: Timeline::new(config),
                started: true,
            })
        }
    }

    pub(crate) fn timeline(&self) -> &Timeline {
        &self.timeline
    }

    /// Pull every complete canonical 10 ms block currently available.
    #[allow(dead_code)]
    pub(crate) fn drain_blocks(&mut self, out: &mut Vec<AudioBlock>) -> Result<(), AudioError> {
        self.pull_packets()?;
        while let Some(b) = self.timeline.pop_block() {
            out.push(b);
        }
        Ok(())
    }

    /// Next canonical block, blocking at most `timeout_ms` while the timeline
    /// has no due block (returns `Ok(None)` only when the stream has not
    /// produced its first packet yet). Once started, silence blocks are
    /// synthesized on the QPC grid so this returns a block for every 10 ms slot.
    pub(crate) fn read_block_timeout(
        &mut self,
        timeout_ms: u32,
    ) -> Result<Option<AudioBlock>, AudioError> {
        let deadline_us = qpc_now_us() + timeout_ms as i64 * 1_000;
        loop {
            if let Some(b) = self.timeline.pop_block() {
                return Ok(Some(b));
            }
            self.pull_packets()?;
            if let Some(b) = self.timeline.pop_block() {
                return Ok(Some(b));
            }
            let now_us = qpc_now_us();
            if self.timeline.silence_due(now_us) {
                self.timeline.complete_block_with_silence();
                continue;
            }
            if now_us >= deadline_us {
                return Ok(None);
            }
            // Wake on the next packet, or at the deadline / the moment a
            // block becomes due for silence completion, whichever is first.
            let mut wake_us = deadline_us.min(now_us + 50_000);
            if let Some(next) = self.timeline.next_block_qpc_us() {
                let due_us = next + 10_000 + crate::timeline::SILENCE_HOLD_US;
                if due_us > now_us {
                    wake_us = wake_us.min(due_us);
                }
            }
            let wait_ms = (((wake_us - now_us).max(1) + 999) / 1_000).min(u32::MAX as i64) as u32;
            unsafe {
                let _ = WaitForSingleObject(self.event, wait_ms);
            }
        }
    }

    /// Move every packet currently queued in the capture client into the
    /// timeline (QPC-stamped; SILENT packets become zeros without reading `data`).
    fn pull_packets(&mut self) -> Result<(), AudioError> {
        loop {
            let next = unsafe { self.capture.GetNextPacketSize() }.map_err(|e| wasapi_err(&e))?;
            if next == 0 {
                return Ok(());
            }
            let mut data: *mut u8 = std::ptr::null_mut();
            let mut frames: u32 = 0;
            let mut flags: u32 = 0;
            let mut device_pos: u64 = 0;
            let mut qpc_pos: u64 = 0;
            unsafe {
                self.capture.GetBuffer(
                    &mut data,
                    &mut frames,
                    &mut flags,
                    Some(&mut device_pos),
                    Some(&mut qpc_pos),
                )
            }
            .map_err(|e| wasapi_err(&e))?;

            if frames > 0 {
                let qpc_us = ticks_to_us(qpc_pos as i64);
                let ts_valid = flags & (AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) == 0;
                let silent = flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0;
                let channels = self.timeline.config().channels.max(1) as usize;
                if silent || data.is_null() {
                    self.timeline
                        .push_silence_packet(qpc_us, ts_valid, frames as usize);
                } else {
                    let n = frames as usize * channels;
                    let samples = unsafe { std::slice::from_raw_parts(data as *const f32, n) };
                    self.timeline.push_packet(qpc_us, ts_valid, samples);
                }
            }
            unsafe { self.capture.ReleaseBuffer(frames) }.map_err(|e| wasapi_err(&e))?;
        }
    }
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        unsafe {
            if self.started {
                let _ = self.client.Stop();
                self.started = false;
            }
            if !self.event.is_invalid() {
                let _ = CloseHandle(self.event);
            }
        }
    }
}
