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

/// Auto-ranging level meter: bar height follows the speaker's own voice, so a
/// quiet laptop mic fills the bars just like a loud headset.
pub struct Meter {
    floor: f32,
    ceil: f32,
}

impl Meter {
    pub fn new() -> Self {
        Self { floor: -60.0, ceil: -36.0 }
    }

    /// `dt` is the time since the previous call in seconds.
    pub fn level(&mut self, samples: &[f32], dt: f32) -> f32 {
        let db = rms_db(samples);
        if db < -90.0 {
            return 0.0; // empty or digital silence
        }
        // Floor follows the pauses, ceiling follows the speech; both drift back slowly.
        self.floor = db.min(self.floor + 3.0 * dt).clamp(-72.0, -50.0);
        self.ceil = db.max(self.ceil - 4.0 * dt).clamp(-36.0, -10.0);
        let gate = self.floor + 6.0;
        ((db - gate) / (self.ceil - gate)).clamp(0.0, 1.0).powf(0.6)
    }
}

/// Noise floor and speech level in dBFS: 10th and 95th percentile of 30 ms blocks,
/// ignoring digital silence.
pub fn loudness(samples: &[f32]) -> (f32, f32) {
    let mut db: Vec<f32> = samples.chunks(480).map(rms_db).filter(|d| *d > -100.0).collect();
    if db.is_empty() {
        return (-120.0, -120.0);
    }
    db.sort_by(f32::total_cmp);
    (db[(db.len() - 1) / 10], db[(db.len() - 1) * 95 / 100])
}

/// Exclusive Mode bypasses the Windows mic boost/AGC, so laptop arrays and dynamic
/// mics can arrive far below speech level. Boosts speech to about -20 dBFS, at most
/// +50 dB. Very quiet input only counts as speech if it stands out from its own
/// noise floor, so plain room noise is left alone.
pub fn normalize(samples: &mut [f32]) {
    let (noise, speech) = loudness(samples);
    if speech < -78.0 || (speech < SPEECH_DB && speech - noise < 10.0) {
        return;
    }
    // Clip instead of limiting the gain by the peak: one key click must not keep speech quiet.
    let gain = 10f32.powf((-20.0 - speech).clamp(0.0, 50.0) / 20.0);
    samples.iter_mut().for_each(|s| *s = (*s * gain).clamp(-0.97, 0.97));
}

/// Appends the levels of one recording (numbers only, no audio) for troubleshooting.
fn log_levels(exclusive: bool, samples: usize, noise: f32, speech: f32, after: f32) {
    let Some(dir) = std::env::var_os("LOCALAPPDATA") else { return };
    let path = std::path::Path::new(&dir).join("InstantDictate").join("audio.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let secs = samples as f32 / SAMPLE_RATE as f32;
        let _ = std::io::Write::write_fmt(
            &mut f,
            format_args!("exclusive={exclusive} secs={secs:.1} noise={noise:.1} speech={speech:.1} after={after:.1}\n"),
        );
    }
}

/// Whisper invents sentences for silent audio, so silence never reaches it.
pub fn has_speech(samples: &[f32]) -> bool {
    samples.chunks(480).filter(|c| rms_db(c) > SPEECH_DB).count() >= 3
}

#[cfg(test)]
mod gain_tests {
    use super::*;

    fn tone(amp: f32) -> Vec<f32> {
        (0..SAMPLE_RATE).map(|i| amp * (i as f32 * 0.1).sin()).collect()
    }

    #[test]
    fn quiet_speech_is_boosted_and_noise_is_not() {
        let mut quiet = tone(0.01);
        assert!(!has_speech(&tone(0.002)));
        normalize(&mut quiet);
        assert!(rms_db(&quiet) > -22.0 && quiet.iter().all(|s| s.abs() <= 0.97));
        let mut noise = tone(0.0005);
        normalize(&mut noise);
        assert_eq!(noise, tone(0.0005));
        // Very quiet laptop array: pauses, speech around -67 dBFS and one key click.
        let mut array: Vec<f32> = [tone(0.0001), tone(0.0006)].concat();
        array[100] = 0.5;
        normalize(&mut array);
        assert!(has_speech(&array) && loudness(&array).1 > -24.0);
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(windows)]
mod win {
    use super::*;
    use std::sync::atomic::AtomicU8;
    use std::thread::JoinHandle;
    use std::time::Instant;
    use windows::core::{GUID, Result, HSTRING};
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::Foundation::{CloseHandle, E_FAIL, HANDLE, PROPERTYKEY};
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::*;
    use windows::Win32::Media::KernelStreaming::KSDATAFORMAT_SUBTYPE_PCM;
    use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
    use windows::Win32::System::Com::*;
    use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};

    /// `PKEY_AudioEngine_DeviceFormat` (`{f19f064d-082c-4e27-bc73-6882a1bb8e4c}, 0`) —
    /// the exact hardware PCM format required for WASAPI Exclusive Mode (e.g. Intel SST 24-in-32).
    const PKEY_AUDIOENGINE_DEVICEFORMAT: PROPERTYKEY = PROPERTYKEY {
        fmtid: GUID::from_u128(0xf19f064d_082c_4e27_bc73_6882a1bb8e4c),
        pid: 0,
    };

    #[repr(C)]
    struct PropBlob {
        vt: u16,
        _r: [u16; 3],
        cb_size: u32,
        p_data: *const u8,
    }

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

    /// RAII guard: mutes Windows speaker output while recording and restores it on drop.
    pub struct AudioMuteGuard {
        restore_output: bool,
        com_init: bool,
    }

    impl AudioMuteGuard {
        pub fn enter(mute_output: bool) -> Self {
            let com_init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
            let restore_output = mute_output && set_render_mute(true);
            Self { restore_output, com_init }
        }
    }

    impl Drop for AudioMuteGuard {
        fn drop(&mut self) {
            unsafe {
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
        pub fn start(
            device: String,
            exclusive: bool,
            level: Level,
            notify: impl Fn(Notice) + Send + 'static,
        ) -> Result<Self> {
            let ctl = Arc::new(AtomicU8::new(RUN));
            let wake = Arc::new(Event(unsafe { CreateEventW(None, false, false, None)? }));
            let (c, w) = (ctl.clone(), wake.clone());
            let thread = std::thread::Builder::new().name("audio".into()).stack_size(256 * 1024).spawn(move || {
                let mut pcm = Vec::new();
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    let r = record(&device, exclusive, &level, &c, w.0, &mut pcm, &notify);
                    if r.is_err() && pcm.is_empty() {
                        notify(Notice::Failed);
                    }
                    CoUninitialize();
                }
                level.set(0.0);
                let (noise, speech) = loudness(&pcm);
                normalize(&mut pcm);
                log_levels(exclusive, pcm.len(), noise, speech, loudness(&pcm).1);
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

    #[derive(Clone, Copy)]
    struct StreamFmt {
        rate: u32,
        channels: usize,
        bits: u16,
        is_float: bool,
    }

    unsafe fn parse_fmt(wf: *const WAVEFORMATEX, buf_len: usize) -> Option<StreamFmt> {
        if buf_len < std::mem::size_of::<WAVEFORMATEX>() {
            return None;
        }
        let f = &*wf;
        let (is_float, valid_bits) = if f.wFormatTag == 3 {
            (true, f.wBitsPerSample)
        } else if f.wFormatTag == 1 {
            (false, f.wBitsPerSample)
        } else if f.wFormatTag == 0xFFFE
            && f.cbSize >= 22
            && buf_len >= std::mem::size_of::<WAVEFORMATEXTENSIBLE>()
        {
            let ext = &*(wf as *const WAVEFORMATEXTENSIBLE);
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                (true, f.wBitsPerSample)
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                (false, f.wBitsPerSample)
            } else {
                return None;
            }
        } else {
            return None;
        };
        if !matches!((is_float, valid_bits), (true, 32) | (false, 16) | (false, 24) | (false, 32)) {
            return None;
        }
        Some(StreamFmt { rate: f.nSamplesPerSec, channels: f.nChannels.max(1) as usize, bits: valid_bits, is_float })
    }

    /// Tries WASAPI Exclusive Mode so ONLY InstantDictate receives microphone audio while
    /// all other apps (Discord, Teams, Chrome, etc.) receive silence during recording.
    unsafe fn init_exclusive(dev: &IMMDevice) -> Result<(IAudioClient, StreamFmt)> {
        let try_fmt = |wf: *const WAVEFORMATEX, buf_len: usize| -> Result<(IAudioClient, StreamFmt)> {
            let parsed = parse_fmt(wf, buf_len).ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
            let (mut period, mut _min) = (0i64, 0i64);
            client.GetDevicePeriod(Some(&mut period), Some(&mut _min))?;
            if period <= 0 {
                period = 100_000; // 10 ms
            }
            match client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                period,
                period,
                wf,
                None,
            ) {
                Ok(()) => Ok((client, parsed)),
                Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                    let frames = client.GetBufferSize()?;
                    let aligned = ((10_000_000.0 * frames as f64 / parsed.rate as f64) + 0.5) as i64;
                    drop(client);
                    let client2: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
                    client2.Initialize(
                        AUDCLNT_SHAREMODE_EXCLUSIVE,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        aligned,
                        aligned,
                        wf,
                        None,
                    )?;
                    Ok((client2, parsed))
                }
                Err(e) => Err(e),
            }
        };

        // 0. Try the hardware's exact PKEY_AudioEngine_DeviceFormat first (required by Intel SST etc.).
        if let Ok(store) = dev.OpenPropertyStore(STGM_READ) {
            if let Ok(pv) = store.GetValue(&PKEY_AUDIOENGINE_DEVICEFORMAT) {
                let raw = &*(&pv as *const _ as *const PropBlob);
                if raw.vt == 65 // VT_BLOB
                    && !raw.p_data.is_null()
                    && raw.cb_size as usize >= std::mem::size_of::<WAVEFORMATEX>()
                {
                    if let Ok(ok) = try_fmt(raw.p_data as *const WAVEFORMATEX, raw.cb_size as usize) {
                        return Ok(ok);
                    }
                }
            }
        }

        // 1. Try mix format next (hardware native rate/channels).
        if let Ok(probe) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None) {
            if let Ok(mix) = probe.GetMixFormat() {
                let mix_len = std::mem::size_of::<WAVEFORMATEX>() + (*mix).cbSize as usize;
                let res = try_fmt(mix, mix_len);
                let rate = (*mix).nSamplesPerSec;
                let ch = (*mix).nChannels;
                CoTaskMemFree(Some(mix as *const _));
                if res.is_ok() {
                    return res;
                }
                // 2. Same rate/channels as 16-bit PCM (most hardware drivers accept this in exclusive mode).
                for channels in [ch, 2, 1] {
                    let pcm16 = WAVEFORMATEX {
                        wFormatTag: 1,
                        nChannels: channels,
                        nSamplesPerSec: rate,
                        nAvgBytesPerSec: rate * channels as u32 * 2,
                        nBlockAlign: channels * 2,
                        wBitsPerSample: 16,
                        cbSize: 0,
                    };
                    if let Ok(ok) = try_fmt(&pcm16, std::mem::size_of::<WAVEFORMATEX>()) {
                        return Ok(ok);
                    }
                }
            }
        }

        // 3. Common hardware PCM fallbacks.
        for &(rate, ch) in &[(48_000u32, 2u16), (48_000, 1), (44_100, 2), (44_100, 1), (16_000, 1)] {
            let pcm16 = WAVEFORMATEX {
                wFormatTag: 1,
                nChannels: ch,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * ch as u32 * 2,
                nBlockAlign: ch * 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            if let Ok(ok) = try_fmt(&pcm16, std::mem::size_of::<WAVEFORMATEX>()) {
                return Ok(ok);
            }
        }
        Err(windows::core::Error::from(E_FAIL))
    }

    unsafe fn init_shared(dev: &IMMDevice) -> Result<(IAudioClient, StreamFmt)> {
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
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
        Ok((client, StreamFmt { rate: SAMPLE_RATE, channels: 1, bits: 32, is_float: true }))
    }

    struct Resampler {
        step: f64,
        pos: f64,
        prev: f32,
        has_prev: bool,
    }

    impl Resampler {
        fn new(src_rate: u32) -> Self {
            Self { step: src_rate as f64 / SAMPLE_RATE as f64, pos: 0.0, prev: 0.0, has_prev: false }
        }

        fn push(&mut self, mono: &[f32], out: &mut Vec<f32>) {
            if (self.step - 1.0).abs() < 1e-6 {
                out.extend_from_slice(mono);
                return;
            }
            for &s in mono {
                if !self.has_prev {
                    self.prev = s;
                    self.has_prev = true;
                    continue;
                }
                while self.pos < 1.0 {
                    let frac = self.pos as f32;
                    out.push(self.prev + (s - self.prev) * frac);
                    self.pos += self.step;
                }
                self.pos -= 1.0;
                self.prev = s;
            }
        }
    }

    unsafe fn record(
        device: &str,
        exclusive: bool,
        level: &Level,
        ctl: &AtomicU8,
        event: HANDLE,
        pcm: &mut Vec<f32>,
        notify: &impl Fn(Notice),
    ) -> Result<()> {
        let dev = open(device)?;
        let raw = if exclusive { init_exclusive(&dev).ok() } else { None };
        let meter_gain = if raw.is_some() { 4.0 } else { 1.0 }; // +12 dB
        let (client, fmt) = match raw {
            Some(r) => r,
            None => init_shared(&dev)?,
        };
        client.SetEventHandle(event)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        pcm.reserve(SAMPLE_RATE as usize * 30);
        let mut resampler = Resampler::new(fmt.rate);
        let mut scratch = Vec::with_capacity(2048);

        let mut stop_at: Option<Instant> = None;
        let mut limit_sent = false;
        let mut meter = Meter::new();
        let mut metered = Instant::now();
        let result = loop {
            WaitForSingleObject(event, 50);
            if let Err(e) = drain(&capture, fmt, &mut resampler, &mut scratch, pcm) {
                break Err(e);
            }
            let window = &pcm[pcm.len().saturating_sub(SAMPLE_RATE as usize * 24 / 1000)..];
            let boosted: Vec<f32> = window.iter().map(|s| s * meter_gain).collect();
            level.set(meter.level(&boosted, metered.elapsed().as_secs_f32()));
            metered = Instant::now();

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

    unsafe fn drain(
        capture: &IAudioCaptureClient,
        fmt: StreamFmt,
        resampler: &mut Resampler,
        scratch: &mut Vec<f32>,
        pcm: &mut Vec<f32>,
    ) -> Result<()> {
        while capture.GetNextPacketSize()? > 0 {
            let (mut data, mut frames, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
            capture.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
            let n = frames as usize;
            scratch.clear();
            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || n == 0 || data.is_null() {
                scratch.resize(n, 0.0);
            } else {
                let ch = fmt.channels;
                let inv_ch = 1.0 / ch as f32;
                match (fmt.is_float, fmt.bits) {
                    (true, 32) => {
                        let slice = std::slice::from_raw_parts(data as *const f32, n * ch);
                        for frame in slice.chunks_exact(ch) {
                            scratch.push(frame.iter().sum::<f32>() * inv_ch);
                        }
                    }
                    (false, 16) => {
                        let slice = std::slice::from_raw_parts(data as *const i16, n * ch);
                        for frame in slice.chunks_exact(ch) {
                            let sum: f32 = frame.iter().map(|&s| s as f32 / 32768.0).sum();
                            scratch.push(sum * inv_ch);
                        }
                    }
                    (false, 24) => {
                        let slice = std::slice::from_raw_parts(data as *const u8, n * ch * 3);
                        for frame in slice.chunks_exact(ch * 3) {
                            let mut sum = 0.0f32;
                            for c in frame.chunks_exact(3) {
                                let v = ((c[0] as i32) | ((c[1] as i32) << 8) | ((c[2] as i32) << 16)) << 8 >> 8;
                                sum += v as f32 / 8_388_608.0;
                            }
                            scratch.push(sum * inv_ch);
                        }
                    }
                    (false, 32) => {
                        let slice = std::slice::from_raw_parts(data as *const i32, n * ch);
                        for frame in slice.chunks_exact(ch) {
                            let sum: f32 = frame.iter().map(|&s| s as f32 / 2_147_483_648.0).sum();
                            scratch.push(sum * inv_ch);
                        }
                    }
                    _ => scratch.resize(n, 0.0),
                }
            }
            capture.ReleaseBuffer(frames)?;
            resampler.push(scratch, pcm);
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
        let level = |s: &[f32]| Meter::new().level(s, 0.0);
        assert_eq!(level(&[0.0; 400]), 0.0);
        assert_eq!(level(&tone(0.0008)), 0.0); // room noise
        assert!(level(&tone(0.5)) > 0.95);
        assert!(level(&tone(0.03)) > 0.75, "normal speech must fill the bars");
        assert!(level(&tone(0.006)) > 0.45, "quiet laptop mic must be visible");
        assert!(!has_speech(&[0.0; 16_000]));
        assert!(!has_speech(&tone(0.001)));
        assert!(has_speech(&tone(0.02)));
    }
}
