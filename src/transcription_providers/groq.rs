//! Groq cloud transcription over WinHTTP. Audio is encoded and sent from RAM.

use super::{CancelToken, TranscribeError, TranscriptionProvider};
use crate::audio_capture::SAMPLE_RATE;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, Error, Result as WinResult, HSTRING, PCWSTR};
use windows::Win32::Networking::WinHttp::*;

const BOUNDARY: &str = "----InstantDictateFormBoundary7d91c2";
const RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(300);
const INVALID_KEY_COOLDOWN: Duration = Duration::from_secs(600);

type Cooldowns = HashMap<String, (Instant, TranscribeError)>;

fn cooldowns() -> &'static Mutex<Cooldowns> {
    static MAP: OnceLock<Mutex<Cooldowns>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mark_cooldown(key: &str, d: Duration, why: TranscribeError) {
    if let Ok(mut map) = cooldowns().lock() {
        map.insert(key.to_owned(), (Instant::now() + d, why));
    }
}

fn clear_cooldown(key: &str) {
    if let Ok(mut map) = cooldowns().lock() {
        map.remove(key);
    }
}

/// No key is usable right now and at least one of them because of its rate limit.
pub(super) fn rate_limited(keys: &[String]) -> bool {
    let now = Instant::now();
    let Ok(map) = cooldowns().lock() else { return false };
    let mut limited = false;
    for k in keys {
        match map.get(k) {
            Some(&(until, why)) if until > now => limited |= why == TranscribeError::RateLimited,
            _ => return false,
        }
    }
    limited
}

/// Ready keys first (preserving user order), cooled-down keys last (earliest expiry first).
fn ordered_keys(keys: &[String]) -> Vec<String> {
    let now = Instant::now();
    let map = cooldowns().lock().ok();
    let mut ready = Vec::with_capacity(keys.len());
    let mut cooling: Vec<(Instant, String)> = Vec::new();
    for k in keys {
        match map.as_ref().and_then(|m| m.get(k).map(|c| c.0)) {
            Some(until) if until > now => cooling.push((until, k.clone())),
            _ => ready.push(k.clone()),
        }
    }
    cooling.sort_by_key(|(until, _)| *until);
    ready.extend(cooling.into_iter().map(|(_, k)| k));
    ready
}

/// Trims leading and trailing silence to conserve Groq free-tier audio seconds.
fn trim_silence(pcm: &[f32]) -> &[f32] {
    const CHUNK: usize = 320; // 20 ms at 16 kHz
    const THRESHOLD: f32 = 0.008;
    const LEAD_PAD: usize = 2_880; // 180 ms
    const TRAIL_PAD: usize = 3_520; // 220 ms
    if pcm.len() <= CHUNK * 4 {
        return pcm;
    }
    let active = |c: &[f32]| -> bool {
        let rms = (c.iter().map(|&s| s * s).sum::<f32>() / c.len() as f32).sqrt();
        rms >= THRESHOLD
    };
    let first = pcm.chunks(CHUNK).position(active);
    let last = pcm.chunks(CHUNK).rposition(active);
    match (first, last) {
        (Some(a), Some(b)) => {
            let start = (a * CHUNK).saturating_sub(LEAD_PAD);
            let end = ((b + 1) * CHUNK + TRAIL_PAD).min(pcm.len());
            &pcm[start..end]
        }
        _ => pcm,
    }
}

#[derive(Clone)]
struct Endpoint {
    host: String,
    port: u16,
    tls: bool,
}

impl Endpoint {
    fn groq() -> Self {
        Self { host: "api.groq.com".into(), port: 443, tls: true }
    }
}

pub struct Groq {
    keys: Vec<String>,
    model: String,
    language: String,
    endpoint: Endpoint,
    http: Option<Http>,
}

impl Groq {
    pub fn new(keys: Vec<String>, model: String, language: String) -> Self {
        Self { keys, model, language, endpoint: Endpoint::groq(), http: None }
    }
}

impl TranscriptionProvider for Groq {
    fn on_recording_start(&mut self, _: &CancelToken) -> Result<(), TranscribeError> {
        // Opens a keep-alive TLS connection now, so the upload skips the handshake later.
        let http = Http::open(&self.endpoint).map_err(classify)?;
        let _ = http.request("HEAD", "/", "", &[]);
        self.http = Some(http);
        Ok(())
    }

    fn transcribe(&mut self, pcm: &[f32], cancel: &CancelToken) -> Result<String, TranscribeError> {
        if self.keys.is_empty() {
            return Err(TranscribeError::NoApiKey);
        }
        let body = multipart(&self.model, &self.language, trim_silence(pcm));
        let candidates = ordered_keys(&self.keys);
        let mut last_err = TranscribeError::Failed;
        if !is_safe_field(&self.model) || !is_safe_field(&self.language) {
            return Err(TranscribeError::Failed);
        }

        for key in &candidates {
            if cancel.is_cancelled() {
                return Err(TranscribeError::Cancelled);
            }
            if !is_safe_key(key) {
                last_err = TranscribeError::InvalidApiKey;
                continue;
            }
            let headers = format!(
                "Authorization: Bearer {key}\r\nContent-Type: multipart/form-data; boundary={BOUNDARY}\r\n"
            );
            let http = match self.http.take() {
                Some(h) => h,
                None => Http::open(&self.endpoint).map_err(classify)?,
            };
            let (status, retry_after, reply) = http
                .request("POST", "/openai/v1/audio/transcriptions", &headers, &body)
                .map_err(classify)?;
            if cancel.is_cancelled() {
                return Err(TranscribeError::Cancelled);
            }
            match check(status) {
                Ok(()) => {
                    clear_cooldown(key);
                    self.http = Some(http);
                    return parse(&reply).ok_or(TranscribeError::Failed);
                }
                Err(TranscribeError::RateLimited) => {
                    let wait = retry_after.map(Duration::from_secs).unwrap_or(RATE_LIMIT_COOLDOWN);
                    let wait = wait.clamp(Duration::from_secs(30), Duration::from_secs(3600));
                    mark_cooldown(key, wait, TranscribeError::RateLimited);
                    last_err = TranscribeError::RateLimited;
                }
                Err(TranscribeError::InvalidApiKey) => {
                    mark_cooldown(key, INVALID_KEY_COOLDOWN, TranscribeError::InvalidApiKey);
                    last_err = TranscribeError::InvalidApiKey;
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }
}

/// "Verbindung testen": validates the key without spending audio quota.
pub fn verify_key(key: &str) -> Result<(), TranscribeError> {
    verify_at(&Endpoint::groq(), key)
}

fn is_safe_key(key: &str) -> bool {
    !key.is_empty() && key.bytes().all(|b| b.is_ascii_graphic())
}

fn is_safe_field(val: &str) -> bool {
    !val.is_empty() && val.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn verify_at(ep: &Endpoint, key: &str) -> Result<(), TranscribeError> {
    if !is_safe_key(key) {
        return Err(TranscribeError::InvalidApiKey);
    }
    let http = Http::open(ep).map_err(classify)?;
    let headers = format!("Authorization: Bearer {key}\r\n");
    let (status, _, _) = http.request("GET", "/openai/v1/models", &headers, &[]).map_err(classify)?;
    check(status)
}

fn check(status: u32) -> Result<(), TranscribeError> {
    match status {
        200..=299 => Ok(()),
        401 | 403 => Err(TranscribeError::InvalidApiKey),
        429 => Err(TranscribeError::RateLimited),
        _ => Err(TranscribeError::Failed),
    }
}

fn classify(e: Error) -> TranscribeError {
    match e.code().0 as u32 & 0xFFFF {
        ERROR_WINHTTP_TIMEOUT => TranscribeError::TimedOut,
        _ => TranscribeError::Offline,
    }
}

fn parse(reply: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(reply).ok()?;
    Some(v.get("text")?.as_str()?.trim().to_owned())
}

fn multipart(model: &str, language: &str, pcm: &[f32]) -> Vec<u8> {
    let mut b = Vec::with_capacity(pcm.len() * 2 + 1024);
    let mut field = |name: &str, value: &str| {
        b.extend_from_slice(
            format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    };
    field("model", model);
    field("response_format", "json");
    field("temperature", "0");
    if language != "auto" {
        field("language", language);
    }
    b.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"audio.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    write_wav(&mut b, pcm);
    b.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    b
}

fn write_wav(b: &mut Vec<u8>, pcm: &[f32]) {
    let bytes = pcm.len() as u32 * 2;
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + bytes).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes()); // PCM
    b.extend_from_slice(&1u16.to_le_bytes()); // mono
    b.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    b.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&bytes.to_le_bytes());
    for s in pcm {
        b.extend_from_slice(&((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
}

struct Handle(*mut c_void);
unsafe impl Send for Handle {}

impl Handle {
    fn new(h: *mut c_void) -> WinResult<Self> {
        if h.is_null() { Err(Error::from_thread()) } else { Ok(Self(h)) }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

struct Http {
    tls: bool,
    connection: Handle, // dropped before the session
    _session: Handle,
}

impl Http {
    fn open(ep: &Endpoint) -> WinResult<Self> {
        unsafe {
            let session = Handle::new(WinHttpOpen(
                w!("InstantDictate/2"),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            ))?;
            WinHttpSetTimeouts(session.0, 5_000, 5_000, 30_000, 60_000)?;
            let connection = Handle::new(WinHttpConnect(session.0, &HSTRING::from(&ep.host), ep.port, 0))?;
            Ok(Self { tls: ep.tls, connection, _session: session })
        }
    }

    fn request(&self, verb: &str, path: &str, headers: &str, body: &[u8]) -> WinResult<(u32, Option<u64>, Vec<u8>)> {
        unsafe {
            let req = Handle::new(WinHttpOpenRequest(
                self.connection.0,
                &HSTRING::from(verb),
                &HSTRING::from(path),
                PCWSTR::null(),
                PCWSTR::null(),
                std::ptr::null(),
                if self.tls { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) },
            ))?;
            let wide: Vec<u16> = headers.encode_utf16().collect();
            WinHttpSendRequest(
                req.0,
                (!wide.is_empty()).then_some(&wide[..]),
                (!body.is_empty()).then_some(body.as_ptr() as *const c_void),
                body.len() as u32,
                body.len() as u32,
                0,
            )?;
            WinHttpReceiveResponse(req.0, std::ptr::null_mut())?;

            let (mut status, mut size) = (0u32, 4u32);
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut size,
                std::ptr::null_mut(),
            )?;
            let mut retry_num = 0u32;
            let mut retry_size = 4u32;
            let retry_after = WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_RETRY_AFTER | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut retry_num as *mut u32 as *mut c_void),
                &mut retry_size,
                std::ptr::null_mut(),
            )
            .ok()
            .map(|_| retry_num as u64);
            // Reading to the end returns the connection to the keep-alive pool.
            const MAX_REPLY_BYTES: usize = 2 * 1024 * 1024;
            let mut reply = Vec::new();
            let mut chunk = [0u8; 8192];
            loop {
                let mut n = 0u32;
                WinHttpReadData(req.0, chunk.as_mut_ptr() as *mut c_void, chunk.len() as u32, &mut n)?;
                if n == 0 {
                    break;
                }
                if reply.len().saturating_add(n as usize) > MAX_REPLY_BYTES {
                    return Err(Error::from(windows::Win32::Foundation::E_FAIL));
                }
                reply.extend_from_slice(&chunk[..n as usize]);
            }
            Ok((status, retry_after, reply))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::mpsc;

    /// Minimal keep-alive HTTP server. Returns each request and counts connections.
    fn server(status: &'static str, body: &'static str) -> (Endpoint, mpsc::Receiver<(usize, Vec<u8>)>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for (conn, s) in l.incoming().enumerate() {
                let mut s = s.unwrap();
                let tx = tx.clone();
                std::thread::spawn(move || loop {
                    let (mut buf, mut chunk) = (vec![], [0u8; 65536]);
                    let total = loop {
                        let n = s.read(&mut chunk).unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                            let len = head
                                .lines()
                                .find_map(|l| l.strip_prefix("content-length:"))
                                .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                            break p + 4 + len;
                        }
                    };
                    while buf.len() < total {
                        let n = s.read(&mut chunk).unwrap();
                        buf.extend_from_slice(&chunk[..n]);
                    }
                    let head = buf.starts_with(b"HEAD");
                    let _ = tx.send((conn, buf));
                    let shown = if head { "" } else { body };
                    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Length: {}\r\n\r\n{shown}", body.len());
                });
            }
        });
        (Endpoint { host: "127.0.0.1".into(), port, tls: false }, rx)
    }

    fn groq(ep: Endpoint) -> Groq {
        Groq { endpoint: ep, ..Groq::new(vec!["k-123".into()], "whisper-large-v3-turbo".into(), "de".into()) }
    }

    #[test]
    fn uploads_wav_over_the_prewarmed_connection() {
        let (ep, rx) = server("200 OK", r#"{"text":" Grüße aus Köln. "}"#);
        let mut g = groq(ep);
        let c = CancelToken::default();
        g.on_recording_start(&c).unwrap();
        assert_eq!(g.transcribe(&vec![0.5; 200_000], &c).unwrap(), "Grüße aus Köln.");
        let warm = rx.recv().unwrap();
        let (conn, req) = rx.recv().unwrap();
        assert_eq!(conn, warm.0, "handshake was not reused");
        let text = String::from_utf8_lossy(&req);
        assert!(text.starts_with("POST /openai/v1/audio/transcriptions"));
        assert!(text.contains("Authorization: Bearer k-123"));
        assert!(text.contains("name=\"language\"\r\n\r\nde\r\n"));
        assert!(text.contains("name=\"model\"\r\n\r\nwhisper-large-v3-turbo\r\n"));
        assert!(req.windows(4).any(|w| w == b"RIFF"));
        assert!(req.len() > 400_000);
        assert!(text.ends_with(&format!("--{BOUNDARY}--\r\n")));
    }

    #[test]
    fn maps_http_errors() {
        for (status, want) in [
            ("401 Unauthorized", TranscribeError::InvalidApiKey),
            ("429 Too Many Requests", TranscribeError::RateLimited),
            ("500 Oops", TranscribeError::Failed),
        ] {
            let (ep, _rx) = server(status, "{}");
            assert_eq!(groq(ep.clone()).transcribe(&[0.1; 1600], &CancelToken::default()), Err(want));
            assert_eq!(verify_at(&ep, "x"), Err(want));
        }
        let closed = Endpoint { host: "127.0.0.1".into(), port: 1, tls: false };
        assert_eq!(verify_at(&closed, "x"), Err(TranscribeError::Offline));
    }

    #[test]
    fn auto_language_is_omitted_and_wav_header_is_valid() {
        let b = multipart("m", "auto", &[0.0, 1.0, -1.0]);
        assert!(!String::from_utf8_lossy(&b).contains("name=\"language\""));
        let mut w = vec![];
        write_wav(&mut w, &[0.0, 2.0, -1.0]);
        assert_eq!(w.len(), 44 + 6);
        assert_eq!(&w[4..8], &42u32.to_le_bytes());
        assert_eq!(&w[46..48], &32767i16.to_le_bytes());
    }

    #[test]
    fn trims_leading_and_trailing_silence() {
        let mut pcm = vec![0.0f32; 16_000]; // 1s silence
        pcm.extend(vec![0.3f32; 8_000]); // 0.5s speech
        pcm.extend(vec![0.0f32; 16_000]); // 1s silence
        let trimmed = trim_silence(&pcm);
        assert!(trimmed.len() < pcm.len() / 2);
        assert!(trimmed.len() >= 8_000);
    }

    #[test]
    fn fails_over_to_second_key_on_rate_limit() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for s in l.incoming().take(2) {
                let mut s = s.unwrap();
                let mut buf = vec![];
                let mut chunk = [0u8; 65536];
                let total = loop {
                    let n = s.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .map_or(0, |v| v.trim().parse::<usize>().unwrap());
                        break p + 4 + len;
                    }
                };
                while buf.len() < total {
                    let n = s.read(&mut chunk).unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                }
                let text = String::from_utf8_lossy(&buf);
                if text.contains("Bearer k-empty") {
                    let body = "{}";
                    let _ = write!(s, "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 60\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                } else {
                    let body = r#"{"text":"Backup funktioniert"}"#;
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                }
            }
        });
        let ep = Endpoint { host: "127.0.0.1".into(), port, tls: false };
        let mut g = Groq {
            endpoint: ep,
            ..Groq::new(vec!["k-empty".into(), "k-backup".into()], "whisper-large-v3-turbo".into(), "de".into())
        };
        assert_eq!(g.transcribe(&[0.2; 3200], &CancelToken::default()).unwrap(), "Backup funktioniert");
    }
}
