//! Native GitHub Releases auto-updater over WinHTTP (zero idle RAM).

use crate::app;
use crate::settings_store::local_dir;
use std::ffi::c_void;
use std::fs;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use windows::core::{w, Error, Result as WinResult, HSTRING, PCWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::System::Threading::CREATE_NO_WINDOW;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

pub const REPO: &str = "bepaal78-jpg/instantdictate";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    pub url: String,
    pub asset: String,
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
    )
    .map_err(|e| format!("Netzwerkfehler: {e}"))?;
    if status == 404 {
        return Ok(None);
    }
    if !(200..=299).contains(&status) {
        return Err(format!("GitHub HTTP {status}"));
    }
    let v: serde_json::Value = serde_json::from_slice(&body).map_err(|_| "Ungültige Antwort".to_string())?;
    let tag = v.get("tag_name").and_then(|t| t.as_str()).unwrap_or_default();
    if !is_newer(tag, VERSION) {
        return Ok(None);
    }
    let assets = v.get("assets").and_then(|a| a.as_array()).ok_or("Keine Release-Dateien")?;
    let pick = |name: &str| {
        assets.iter().find_map(|a| {
            let n = a.get("name")?.as_str()?;
            let url = a.get("browser_download_url")?.as_str()?;
            n.eq_ignore_ascii_case(name).then(|| (n.to_string(), url.to_string()))
        })
    };
    let (asset, url) = pick("InstantDictate-win64.zip")
        .or_else(|| pick("InstantDictate.exe"))
        .ok_or("Kein Windows-Paket im Release")?;
    Ok(Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        url,
        asset,
    }))
}

/// Downloads the release asset and launches a hidden swap script that restarts InstantDictate.
pub fn download_and_install(release: &Release, relaunch_settings: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let install_dir = exe.parent().ok_or("Installationsordner nicht gefunden")?;
    // Swap whatever this process is called, so a renamed exe keeps updating.
    let name = exe.file_name().ok_or("Dateiname nicht gefunden")?.to_string_lossy().into_owned();
    let stage = local_dir().join("update");
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage).map_err(|e| e.to_string())?;

    let (host, path) = split_https_url(&release.url).ok_or("Ungültige Download-URL")?;
    let (status, bytes) = https_get(&host, &path, "").map_err(|e| format!("Download fehlgeschlagen: {e}"))?;
    if !(200..=299).contains(&status) || bytes.len() < 200_000 {
        return Err(format!("Download ungültig (HTTP {status})"));
    }

    let pkg = stage.join(&release.asset);
    fs::write(&pkg, &bytes).map_err(|e| e.to_string())?;

    let script = stage.join("apply.cmd");
    let is_zip = release.asset.to_ascii_lowercase().ends_with(".zip");
    let dst = install_dir.to_string_lossy();
    let src = pkg.to_string_lossy();
    let stage_s = stage.to_string_lossy();
    let copy_step = if is_zip {
        format!(
            "mkdir \"{stage_s}\\extracted\" >nul 2>&1\r\n\
             tar -xf \"{src}\" -C \"{stage_s}\\extracted\" >nul 2>&1\r\n\
             xcopy /E /Y /I /Q \"{stage_s}\\extracted\\*\" \"{dst}\\\" >nul 2>&1"
        )
    } else {
        format!("copy /Y \"{src}\" \"{dst}\\{name}\" >nul 2>&1")
    };
    let extra_launch = if relaunch_settings {
        format!("start \"\" \"{dst}\\{name}\" --settings\r\n")
    } else {
        String::new()
    };
    let cmd = format!(
        "@echo off\r\n\
         setlocal\r\n\
         for /L %%i in (1,1,40) do (\r\n\
           {copy_step} && goto :ok\r\n\
           if %%i EQU 6 taskkill /F /IM \"{name}\" >nul 2>&1\r\n\
           ping -n 1 -w 250 127.0.0.1 >nul\r\n\
         )\r\n\
         :ok\r\n\
         start \"\" \"{dst}\\{name}\" --autostart\r\n\
         {extra_launch}\
         ping -n 3 127.0.0.1 >nul\r\n\
         rmdir /S /Q \"{stage_s}\" >nul 2>&1\r\n"
    );
    fs::write(&script, cmd).map_err(|e| e.to_string())?;

    Command::new("cmd.exe")
        .args(["/C", &script.to_string_lossy()])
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

fn split_https_url(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    Some((host.to_string(), format!("/{path}")))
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

fn https_get(host: &str, path: &str, extra_headers: &str) -> WinResult<(u32, Vec<u8>)> {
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
            body.extend_from_slice(&chunk[..n as usize]);
        }
        Ok((status, body))
    }
}

/// Keeps `PathBuf` imported cleanly if needed later.
#[allow(dead_code)]
fn _stage_dir() -> PathBuf {
    local_dir().join("update")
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
    fn splits_https_urls() {
        assert_eq!(
            split_https_url("https://github.com/bepaal78-jpg/instantdictate/releases/download/v2.1.0/InstantDictate-win64.zip"),
            Some((
                "github.com".into(),
                "/bepaal78-jpg/instantdictate/releases/download/v2.1.0/InstantDictate-win64.zip".into()
            ))
        );
        assert_eq!(split_https_url("http://example.com/a"), None);
    }
}
