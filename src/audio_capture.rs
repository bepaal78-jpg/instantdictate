//! Microphone capture. The WASAPI stream exists only while a `Recorder` runs.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const SAMPLE_RATE: u32 = 16_000;
const MAX_SECONDS: usize = 600;
/// Keeps the last syllable when the key is released slightly early.
const TAIL: Duration = Duration::from_millis(120);
const SPEECH_DB: f32 = -52.0;

/// Smoothed-by-the-UI microphone level, 0..1, shared without locks.
#[derive(Clone, Default)]
pub struct Level(Arc<AtomicU32>);

impl Level {
    pub fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
    pub fn get(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
}

fn rms_db(samples: &[f32]) -> f32 {
    let sum: f32 = samples.iter().map(|s| s * s).sum();
    10.0 * (sum / samples.len().max(1) as f32).max(1e-12).log10()
}

/// Maps loudness to bar height: -50 dBFS is silence, -14 dBFS is loud speech.
pub fn level_from(samples: &[f32]) -> f32 {
    ((rms_db(samples) + 50.0) / 36.0).clamp(0.0, 1.0)
}

/// Whisper invents sentences for silent audio, so silence never reaches it.
pub fn has_speech(samples: &[f32]) -> bool {
    samples.chunks(480).filter(|c| rms_db(c) > SPEECH_DB).count() >= 3
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::AtomicU8;
    use std::thread::JoinHandle;
    use std::time::Instant;
    use windows::core::{Interface, Result, HSTRING};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    fn render_volume() -> Result<IAudioEndpointVolume> {
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = e.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
        }
    }

    fn set_render_mute(muted: bool) -> bool {
        unsafe {
            render_volume().ok().is_some_and(|vol| {
                let was_muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                if muted && !was_muted {
                    vol.SetMute(true, std::ptr::null()).is_ok()
                } else if !muted {
                    let _ = vol.SetMute(false, std::ptr::null());
                    true
                } else {
                    false
                }
            })
        }
    }

    /// Mutes microphone capture sessions of all OTHER apps (Discord, Teams, Chrome, etc.)
    /// while leaving Blitztext's own process unmuted.
    fn mute_other_app_mics() -> Vec<ISimpleAudioVolume> {
        let my_pid = std::process::id();
        let mut muted = Vec::new();
        unsafe {
            let Ok(e) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else {
                return muted;
            };
            let Ok(list) = e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
                return muted;
            };
            let count = list.GetCount().unwrap_or(0);
            for i in 0..count {
                let Ok(dev) = list.Item(i) else { continue };
                let Ok(mgr) = dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) else { continue };
                let Ok(sessions) = mgr.GetSessionEnumerator() else { continue };
                let scount = sessions.GetCount().unwrap_or(0);
                for j in 0..scount {
                    let Ok(ctrl) = sessions.GetSession(j) else { continue };
                    let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
                    let pid = ctrl2.GetProcessId().unwrap_or(0);
                    if pid == 0 || pid == my_pid {
                        continue;
                    }
                    let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() else { continue };
                    let already = vol.GetMute().map(|b| b.as_bool()).unwrap_or(true);
                    if !already && vol.SetMute(true, std::ptr::null()).is_ok() {
                        muted.push(vol);
                    }
                }
            }
        }
        muted
    }

    /// RAII guard: during recording only, mutes Windows speaker output and/or other apps'
    /// microphone sessions, then restores everything immediately when recording ends or cancels.
    pub struct AudioMuteGuard {
        restore_output: bool,
        muted_sessions: Vec<ISimpleAudioVolume>,
        com_init: bool,
    }

    impl AudioMuteGuard {
        pub fn enter(mute_output: bool, mute_other_mics: bool) -> Self {
            let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            let restore_output = mute_output && set_render_mute(true);
            let muted_sessions = if mute_other_mics { mute_other_app_mics() } else { Vec::new() };
            Self { restore_output, muted_sessions, com_init }
        }
    }

    impl Drop for AudioMuteGuard {
        fn drop(&mut self) {
            unsafe {
                for vol in self.muted_sessions.drain(..) {
                    let _ = vol.SetMute(false, std::ptr::null());
                }
                if self.restore_output {
                    let _ = set_render_mute(false);
                }
                if self.com_init {
                    CoUninitialize();
                }
            }
        }
    }

    const RUN: u8 = 0;
    const FINISH: u8 = 1;
    const DISCARD: u8 = 2;

    pub enum Notice {
        /// No usable microphone, or it vanished before anything was recorded.
        Failed,
        LimitReached,
    }

    pub struct Recorder {
        ctl: Arc<AtomicU8>,
        wake: Arc<Event>,
        thread: Option<JoinHandle<Vec<f32>>>,
    }

    struct Event(HANDLE);
    unsafe impl Send for Event {}
    unsafe impl Sync for Event {}
    impl Drop for Event {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    impl Recorder {
        pub fn start(device: String, level: Level, notify: impl Fn(Notice) + Send + 'static) -> Result<Self> {
            let ctl = Arc::new(AtomicU8::new(RUN));
            let wake = Arc::new(Event(unsafe { CreateEventW(None, false, false, None)? }));
            let (c, w) = (ctl.clone(), wake.clone());
            let thread = std::thread::Builder::new().name("audio".into()).stack_size(256 * 1024).spawn(move || {
                let mut pcm = Vec::new();
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let r = record(&device, &level, &c, w.0, &mut pcm, &notify);
                    if r.is_err() && pcm.is_empty() {
                        notify(Notice::Failed);
                    }
                    CoUninitialize();
                }
                level.set(0.0);
                pcm
            })?;
            Ok(Self { ctl, wake, thread: Some(thread) })
        }

        fn end(&mut self, how: u8) -> Vec<f32> {
            self.ctl.store(how, Ordering::Release);
            unsafe {
                let _ = SetEvent(self.wake.0);
            }
            self.thread.take().and_then(|t| t.join().ok()).unwrap_or_default()
        }

        /// Records a short tail, closes the stream, returns 16 kHz mono samples.
        pub fn finish(mut self) -> Vec<f32> {
            self.end(FINISH)
        }
    }

    impl Drop for Recorder {
        fn drop(&mut self) {
            if self.thread.is_some() {
                self.end(DISCARD);
            }
        }
    }

    unsafe fn open(device: &str) -> Result<IMMDevice> {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        if !device.is_empty() {
            if let Ok(d) = e.GetDevice(&HSTRING::from(device)) {
                if d.GetState() == Ok(DEVICE_STATE_ACTIVE) {
                    return Ok(d);
                }
            }
        }
        e.GetDefaultAudioEndpoint(eCapture, eConsole)
    }

    unsafe fn record(
        device: &str,
        level: &Level,
        ctl: &AtomicU8,
        event: HANDLE,
        pcm: &mut Vec<f32>,
        notify: &impl Fn(Notice),
    ) -> Result<()> {
        let client: IAudioClient = open(device)?.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: 3, // WAVE_FORMAT_IEEE_FLOAT
            nChannels: 1,
            nSamplesPerSec: SAMPLE_RATE,
            nAvgBytesPerSec: SAMPLE_RATE * 4,
            nBlockAlign: 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            2_000_000, // 200 ms
            0,
            &format,
            None,
        )?;
        client.SetEventHandle(event)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        pcm.reserve(SAMPLE_RATE as usize * 30);

        let mut stop_at: Option<Instant> = None;
        let mut limit_sent = false;
        let result = loop {
            WaitForSingleObject(event, 50);
            if let Err(e) = drain(&capture, pcm) {
                break Err(e);
            }
            let window = &pcm[pcm.len().saturating_sub(SAMPLE_RATE as usize * 24 / 1000)..];
            level.set(if window.is_empty() { 0.0 } else { level_from(window) });

            match ctl.load(Ordering::Acquire) {
                DISCARD => break Ok(()),
                FINISH => {
                    let end = *stop_at.get_or_insert_with(|| Instant::now() + TAIL);
                    if Instant::now() >= end {
                        break Ok(());
                    }
                }
                _ if pcm.len() >= MAX_SECONDS * SAMPLE_RATE as usize && !limit_sent => {
                    limit_sent = true;
                    notify(Notice::LimitReached);
                }
                _ => {}
            }
        };
        let _ = client.Stop();
        result
    }

    unsafe fn drain(capture: &IAudioCaptureClient, pcm: &mut Vec<f32>) -> Result<()> {
        while capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                pcm.resize(pcm.len() + frames as usize, 0.0);
            } else {
                pcm.extend_from_slice(std::slice::from_raw_parts(data as *const f32, frames as usize));
            }
            capture.ReleaseBuffer(frames)?;
        }
        Ok(())
    }

    /// Active microphones as (id, name).
    pub fn microphones() -> Vec<(String, String)> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            list().unwrap_or_default()
        }
    }

    unsafe fn list() -> Result<Vec<(String, String)>> {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        let mut v = vec![];
        for i in 0..all.GetCount()? {
            let d = all.Item(i)?;
            let raw = d.GetId()?;
            let id = raw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(raw.0 as *const _));
            let name = d.OpenPropertyStore(STGM_READ)?.GetValue(&PKEY_Device_FriendlyName)?.to_string();
            v.push((id, name));
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(amp: f32) -> Vec<f32> {
        (0..16_000).map(|i| amp * (i as f32 * 0.17).sin()).collect()
    }

    #[test]
    fn level_and_speech_gate() {
        assert_eq!(level_from(&[0.0; 400]), 0.0);
        assert!(level_from(&tone(0.5)) > 0.95);
        let mid = level_from(&tone(0.03));
        assert!(mid > 0.3 && mid < 0.7, "{mid}");
        assert!(!has_speech(&[0.0; 16_000]));
        assert!(!has_speech(&tone(0.001)));
        assert!(has_speech(&tone(0.02)));
    }
}
