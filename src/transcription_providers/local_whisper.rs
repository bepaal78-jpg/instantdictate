//! On-demand whisper.cpp. The sidecar process exists only from hotkey press to
//! transcript; a job object guarantees it dies with us, on cancel and on error.

use super::{CancelToken, TranscribeError, TranscriptionProvider};
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::*;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

pub struct LocalWhisper {
    model: PathBuf,
    language: String,
    sidecar: Option<Sidecar>,
}

struct Sidecar {
    child: Child,
    job: Arc<Job>,
}

struct Job(HANDLE);
unsafe impl Send for Job {}
unsafe impl Sync for Job {}

impl Job {
    fn new() -> windows::core::Result<Self> {
        unsafe {
            let job = Self(CreateJobObjectW(None, None)?);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of_val(&info) as u32,
            )?;
            Ok(job)
        }
    }

    fn kill(&self) {
        unsafe {
            let _ = TerminateJobObject(self.0, 1);
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        self.job.kill();
        let _ = self.child.wait();
    }
}

impl LocalWhisper {
    pub fn new(model: PathBuf, language: String) -> Self {
        Self { model, language, sidecar: None }
    }

    fn spawn(&mut self, cancel: &CancelToken) -> Result<(), TranscribeError> {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("whisper")))
            .ok_or(TranscribeError::Failed)?;
        let job = Arc::new(Job::new().map_err(|_| TranscribeError::Failed)?);
        // An install that could not be renamed still has the former sidecar name.
        let mut sidecar = dir.join("instantdictate-whisper.exe");
        if !sidecar.is_file() {
            sidecar = dir.join("blitztext-whisper.exe");
        }
        let child = Command::new(sidecar)
            .arg(&self.model)
            .arg(&self.language)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()
            .map_err(|_| TranscribeError::Failed)?;
        unsafe {
            let _ = AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()));
        }
        let kill = job.clone();
        self.sidecar = Some(Sidecar { child, job });
        cancel.on_cancel(move || kill.kill());
        Ok(())
    }
}

impl TranscriptionProvider for LocalWhisper {
    fn on_recording_start(&mut self, cancel: &CancelToken) -> Result<(), TranscribeError> {
        self.spawn(cancel) // returns at once; the model loads while the user speaks
    }

    fn transcribe(&mut self, pcm: &[f32], cancel: &CancelToken) -> Result<String, TranscribeError> {
        if self.sidecar.is_none() {
            self.spawn(cancel)?;
        }
        let mut sidecar = self.sidecar.take().ok_or(TranscribeError::Failed)?;
        let result = exchange(&mut sidecar.child, pcm);
        if cancel.is_cancelled() {
            return Err(TranscribeError::Cancelled);
        }
        result
    }
}

fn exchange(child: &mut Child, pcm: &[f32]) -> Result<String, TranscribeError> {
    let mut stdin = child.stdin.take().ok_or(TranscribeError::Failed)?;
    let mut stdout = child.stdout.take().ok_or(TranscribeError::Failed)?;
    let (tag, _) = read_frame(&mut stdout)?;
    if tag != b'R' {
        return Err(TranscribeError::BadModel);
    }
    let bytes = unsafe { std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 4) };
    stdin
        .write_all(&(pcm.len() as u32).to_le_bytes())
        .and_then(|_| stdin.write_all(bytes))
        .and_then(|_| stdin.flush())
        .map_err(|_| TranscribeError::Failed)?;
    match read_frame(&mut stdout)? {
        (b'T', text) => Ok(String::from_utf8_lossy(&text).trim().to_owned()),
        _ => Err(TranscribeError::Failed),
    }
}

fn read_frame(r: &mut impl Read) -> Result<(u8, Vec<u8>), TranscribeError> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head).map_err(|_| TranscribeError::Failed)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > 16 << 20 {
        return Err(TranscribeError::Failed);
    }
    let mut body = vec![0; len];
    r.read_exact(&mut body).map_err(|_| TranscribeError::Failed)?;
    Ok((head[0], body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// Needs the sidecar in `whisper\` next to the test binary, `INSTANTDICTATE_MODEL`
    /// and `INSTANTDICTATE_WAV` (16 kHz mono PCM16, 46-byte header at most).
    #[test]
    #[ignore]
    fn transcribes_with_prewarmed_sidecar_and_cancels() {
        let model = PathBuf::from(std::env::var("INSTANTDICTATE_MODEL").unwrap());
        let wav = std::fs::read(std::env::var("INSTANTDICTATE_WAV").unwrap()).unwrap();
        let pcm: Vec<f32> = wav[46..].chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0).collect();

        for language in ["de", "auto"] {
            let mut p = LocalWhisper::new(model.clone(), language.into());
            let cancel = CancelToken::default();
            p.on_recording_start(&cancel).unwrap();
            std::thread::sleep(Duration::from_secs(4)); // the user is speaking
            let t = Instant::now();
            let text = p.transcribe(&pcm, &cancel).unwrap();
            println!("RESULT {language} {:?}: {text}", t.elapsed());
            assert!(text.to_lowercase().contains("guten morgen"), "{text}");
        }

        let mut p = LocalWhisper::new(model, "de".into());
        let cancel = CancelToken::default();
        p.on_recording_start(&cancel).unwrap();
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            c.cancel();
        });
        let t = Instant::now();
        assert!(matches!(p.transcribe(&pcm, &cancel), Err(TranscribeError::Cancelled)));
        assert!(t.elapsed() < Duration::from_millis(900), "{:?}", t.elapsed());

        let mut p = LocalWhisper::new("missing.bin".into(), "de".into());
        assert!(matches!(p.transcribe(&pcm, &CancelToken::default()), Err(TranscribeError::BadModel)));
    }
}
