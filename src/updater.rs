//! Native GitHub Releases auto-updater over WinHTTP (zero idle RAM).
//!
//! Security properties:
//! - Download hosts are restricted to `github.com` and `objects.githubusercontent.com`.
//! - Every downloaded asset MUST match its SHA-256 digest from `SHA256SUMS.txt` in the same release.
//! - Response bodies are strictly size-bounded.
//! - `apply.cmd` receives all paths via process environment variables (no shell interpolation)
//!   and invokes `%SystemRoot%\System32\*` tools targeting only our exact PID.

use crate::app;
use crate::settings_store::local_dir;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows::core::{w, Error, Result as WinResult, HSTRING, PCWSTR};
use windows::Win32::Foundation::{E_FAIL, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

pub const REPO: &str = "bepaal78-jpg/instantdictate";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

const MAX_META_BYTES: usize = 1024 * 1024;
const MAX_ASSET_BYTES: usize = 150 * 1024 * 1024;
const ALLOWED_HOSTS: &[&str] = &["github.com", "objects.githubusercontent.com"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub asset: String,
    pub checksums_url: Option<String>,
}

fn parse_semver(s: &str) -> Option<(u32, u32, u32)> {
    let clean = s.trim().trim_start_matches(['v', 'V']);
    let core = clean.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

pub fn is_newer(remote: &str, local: &str) -> bool {
    match (parse_semver(remote), parse_semver(local)) {
        (Some(r), Some(l)) => r > l,
        _ => false,
    }
}

pub fn check_latest() -> Result<Option<Release>, String> {
    let path = format!("/repos/{REPO}/releases/latest");
    let (status, body) = https_get(
        "api.github.com",
        &path,
        "Accept: application/vnd.github+json\r\nX-GitHub-Api-Version: 2022-11-28\r\n",
        MAX_META_BYTES,
    )
    .map_err(|e| format!("Network error: {e}"))?;
    if status == 404 {
        return Ok(None);
    }
    if !(200..=299).contains(&status) {
        return Err(format!("GitHub HTTP {status}"));
    }
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|_| "Invalid response".to_string())?;
    let tag = v.get("tag_name").and_then(|t| t.as_str()).unwrap_or_default();
    if !is_newer(tag, VERSION) {
        return Ok(None);
    }
    let assets = v.get("assets").and_then(|a| a.as_array()).ok_or("No release assets")?;
    let pick = |name: &str| {
        assets.iter().find_map(|a| {
            let n = a.get("name")?.as_str()?;
            let url = a.get("browser_download_url")?.as_str()?;
            n.eq_ignore_ascii_case(name).then(|| (n.to_string(), url.to_string()))
        })
    };
    let (asset, url) = pick("InstantDictate-win64.zip")
        .or_else(|| pick("InstantDictate.exe"))
        .ok_or("No Windows asset in release")?;
    let checksums_url = pick("SHA256SUMS.txt").map(|(_, u)| u);
    Ok(Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        url,
        asset,
        checksums_url,
    }))
}

fn is_safe_asset_name(name: &str) -> bool {
    matches!(name, "InstantDictate-win64.zip" | "InstantDictate.exe")
}

/// Downloads the release asset, verifies its SHA-256 against `SHA256SUMS.txt`,
/// and launches a hidden swap script with environment-passed paths (no shell interpolation).
pub fn download_and_install(release: &Release, relaunch_settings: bool) -> Result<(), String> {
    if !is_safe_asset_name(&release.asset) {
        return Err("Unexpected release asset name".into());
    }
    let checksums_url = release
        .checksums_url
        .as_deref()
        .ok_or("Release is missing SHA256SUMS.txt — refusing unverified update")?;
    let (cs_host, cs_path) = split_allowed_https_url(checksums_url).ok_or("Invalid checksum URL")?;
    let (cs_status, cs_body) =
        https_get(&cs_host, &cs_path, "", MAX_META_BYTES).map_err(|e| format!("Checksum fetch failed: {e}"))?;
    if !(200..=299).contains(&cs_status) {
        return Err(format!("Checksum download failed (HTTP {cs_status})"));
    }
    let cs_text = std::str::from_utf8(&cs_body).map_err(|_| "Invalid SHA256SUMS.txt encoding")?;
    let expected = find_expected_sha256(cs_text, &release.asset)
        .ok_or("Release asset missing from SHA256SUMS.txt")?;

    let (host, path) = split_allowed_https_url(&release.url).ok_or("Invalid download URL")?;
    let (status, bytes) =
        https_get(&host, &path, "", MAX_ASSET_BYTES).map_err(|e| format!("Download failed: {e}"))?;
    if !(200..=299).contains(&status) || bytes.len() < 200_000 {
        return Err(format!("Download invalid (HTTP {status})"));
    }
    let actual = sha256_hex(&bytes);
    if !actual.eq_ignore_ascii_case(&expected) {
        return Err("SHA-256 checksum mismatch — update aborted".into());
    }

    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let install_dir = exe.parent().ok_or("Install directory not found")?;
    let name = exe.file_name().ok_or("Executable name not found")?.to_string_lossy().into_owned();
    let stage = local_dir().join("update");
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| e.to_string())?;

    let pkg = stage.join(&release.asset);
    fs::write(&pkg, &bytes).map_err(|e| e.to_string())?;

    let sys = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join("System32");
    let cmd_exe = sys.join("cmd.exe");
    let script = stage.join("apply.cmd");
    let is_zip = release.asset.eq_ignore_ascii_case("InstantDictate-win64.zip");

    // All dynamic values are read strictly from environment variables inside cmd.exe.
    let cmd = "@echo off\r\n\
setlocal DisableDelayedExpansion\r\n\
set \"SYS=%SystemRoot%\\System32\"\r\n\
for /L %%i in (1,1,40) do (\r\n\
  if \"%ID_IS_ZIP%\"==\"1\" (\r\n\
    mkdir \"%ID_STAGE%\\extracted\" >nul 2>&1\r\n\
    \"%SYS%\\tar.exe\" -xf \"%ID_SRC%\" -C \"%ID_STAGE%\\extracted\" >nul 2>&1 && \"%SYS%\\xcopy.exe\" /E /Y /I /Q \"%ID_STAGE%\\extracted\\*\" \"%ID_DST%\\\" >nul 2>&1 && goto :ok\r\n\
  ) else (\r\n\
    copy /Y \"%ID_SRC%\" \"%ID_DST%\\%ID_NAME%\" >nul 2>&1 && goto :ok\r\n\
  )\r\n\
  if %%i EQU 6 \"%SYS%\\taskkill.exe\" /F /PID %ID_PID% >nul 2>&1\r\n\
  \"%SYS%\\ping.exe\" -n 1 -w 250 127.0.0.1 >nul\r\n\
)\r\n\
:ok\r\n\
start \"\" \"%ID_DST%\\%ID_NAME%\" --autostart\r\n\
if \"%ID_OPEN_SETTINGS%\"==\"1\" start \"\" \"%ID_DST%\\%ID_NAME%\" --settings\r\n\
\"%SYS%\\ping.exe\" -n 3 127.0.0.1 >nul\r\n\
rmdir /S /Q \"%ID_STAGE%\" >nul 2>&1\r\n";
    fs::write(&script, cmd).map_err(|e| e.to_string())?;

    Command::new(cmd_exe)
        .args(["/D", "/C"])
        .arg(&script)
        .env("ID_SRC", &pkg)
        .env("ID_DST", install_dir)
        .env("ID_NAME", &name)
        .env("ID_STAGE", &stage)
        .env("ID_PID", std::process::id().to_string())
        .env("ID_IS_ZIP", if is_zip { "1" } else { "0" })
        .env("ID_OPEN_SETTINGS", if relaunch_settings { "1" } else { "0" })
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|e| e.to_string())?;

    // Ask the running main process to close cleanly so InstantDictate.exe unlocks immediately.
    unsafe {
        if let Ok(h) = FindWindowW(app::CLASS, None) {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    Ok(())
}

fn split_allowed_https_url(url: &str) -> Option<(String, String)> {
    if url.bytes().any(|b| b.is_ascii_control() || b == b'\\') {
        return None;
    }
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if host.contains('@') || host.contains(':') {
        return None;
    }
    let lower = host.to_ascii_lowercase();
    if !ALLOWED_HOSTS.contains(&lower.as_str()) {
        return None;
    }
    Some((lower, format!("/{path}")))
}

fn find_expected_sha256(sums: &str, asset: &str) -> Option<String> {
    for line in sums.lines() {
        let mut parts = line.split_whitespace();
        let digest = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        if digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()) && file.eq_ignore_ascii_case(asset) {
            return Some(digest.to_ascii_lowercase());
        }
    }
    None
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero dependencies, zero unsafe).
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let bit_len = (data.len() as u64) * 8;
    let mut msg = Vec::with_capacity((data.len() + 72) & !63);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() + 8) % 64 != 0 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 64];
    for chunk in msg.chunks_exact(64) {
        for i in 0..16 {
            w[i] = u32::from_be_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

struct Handle(*mut c_void);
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

fn https_get(host: &str, path: &str, extra_headers: &str, max_bytes: usize) -> WinResult<(u32, Vec<u8>)> {
    unsafe {
        let ua = HSTRING::from(format!("InstantDictate/{VERSION}"));
        let session = Handle::new(WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 8_000, 8_000, 15_000, 60_000)?;
        let conn = Handle::new(WinHttpConnect(session.0, &HSTRING::from(host), 443, 0))?;
        let req = Handle::new(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        let _ = WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy as *const u32 as *const c_void),
            std::mem::size_of::<u32>() as u32,
        );
        let wide: Vec<u16> = extra_headers.encode_utf16().collect();
        WinHttpSendRequest(
            req.0,
            (!wide.is_empty()).then_some(&wide[..]),
            None,
            0,
            0,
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
        let mut body = Vec::new();
        let mut chunk = [0u8; 16384];
        loop {
            let mut n = 0u32;
            WinHttpReadData(req.0, chunk.as_mut_ptr() as *mut c_void, chunk.len() as u32, &mut n)?;
            if n == 0 {
                break;
            }
            if body.len().saturating_add(n as usize) > max_bytes {
                return Err(Error::from(E_FAIL));
            }
            body.extend_from_slice(&chunk[..n as usize]);
        }
        Ok((status, body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_semver_tags() {
        assert!(is_newer("v2.1.1", "2.1.0"));
        assert!(is_newer("2.2.0", "2.1.9"));
        assert!(is_newer("v3.0.0", "2.9.9"));
        assert!(!is_newer("v2.1.0", "2.1.0"));
        assert!(!is_newer("v2.0.9", "2.1.0"));
    }

    #[test]
    fn splits_and_allowlists_https_urls() {
        assert_eq!(
            split_allowed_https_url(
                "https://github.com/bepaal78-jpg/instantdictate/releases/download/v2.3.0/InstantDictate-win64.zip"
            ),
            Some((
                "github.com".into(),
                "/bepaal78-jpg/instantdictate/releases/download/v2.3.0/InstantDictate-win64.zip".into()
            ))
        );
        assert!(split_allowed_https_url("https://objects.githubusercontent.com/a/b").is_some());
        assert_eq!(split_allowed_https_url("https://evil.example.com/a"), None);
        assert_eq!(split_allowed_https_url(concat!("https://user", "@github.com/a")), None);
        assert_eq!(split_allowed_https_url("http://github.com/a"), None);
    }

    #[test]
    fn verifies_fips_sha256_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_sha256sums_lines() {
        let s = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  InstantDictate.exe\n";
        assert_eq!(
            find_expected_sha256(s, "InstantDictate.exe").as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(find_expected_sha256(s, "Other.exe"), None);
    }
}
