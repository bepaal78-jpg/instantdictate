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
use windows::Win32::System::Threading::{CREATE_NO_WINDOW, DETACHED_PROCESS};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

pub const REPO: &str = "bepaal78-jpg/blitztext";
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
    let (asset, url) = pick("Blitztext-win64.zip")
        .or_else(|| pick("Blitztext.exe"))
        .ok_or("Kein Windows-Paket im Release")?;
    Ok(Some(Release {
        version: tag.trim_start_matches(['v', 'V']).to_string(),
        url,
        asset,
    }))
}

/// Downloads the release asset and launches a hidden swap script that restarts Blitztext.
pub fn download_and_install(release: &Release, relaunch_settings: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let install_dir = exe.parent().ok_or("Installationsordner nicht gefunden")?;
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

    let script = stage.join("apply.ps1");
    let is_zip = release.asset.to_ascii_lowercase().ends_with(".zip");
    let dst = ps_escape(&install_dir.to_string_lossy());
    let src = ps_escape(&pkg.to_string_lossy());
    let stage_s = ps_escape(&stage.to_string_lossy());
    let extra_launch = if relaunch_settings {
        format!("Start-Process -FilePath '{dst}\\Blitztext.exe' -ArgumentList '--settings'\n")
    } else {
        String::new()
    };
    let copy_step = if is_zip {
        format!(
            "$ex = '{stage_s}\\extracted'\n\
             Expand-Archive -Path '{src}' -DestinationPath $ex -Force\n\
             Copy-Item -Path \"$ex\\*\" -Destination '{dst}' -Recurse -Force\n"
        )
    } else {
        format!("Copy-Item -Path '{src}' -Destination '{dst}\\Blitztext.exe' -Force\n")
    };
    let ps = format!(
        "$ErrorActionPreference = 'SilentlyContinue'\n\
         for ($i = 0; $i -lt 30; $i++) {{\n\
           $p = Get-Process -Name 'Blitztext','blitztext' | Where-Object {{ $_.Path -like '{dst}*' }}\n\
           if (-not $p) {{ break }}\n\
           if ($i -ge 8) {{ $p | Stop-Process -Force }}\n\
           Start-Sleep -Milliseconds 250\n\
         }}\n\
         {copy_step}\
         Start-Process -FilePath '{dst}\\Blitztext.exe' -ArgumentList '--autostart'\n\
         {extra_launch}\
         Start-Sleep -Seconds 2\n\
         Remove-Item -Path '{stage_s}' -Recurse -Force\n"
    );
    fs::write(&script, ps).map_err(|e| e.to_string())?;

    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
            &script.to_string_lossy(),
        ])
        .creation_flags((CREATE_NO_WINDOW | DETACHED_PROCESS).0)
        .spawn()
        .map_err(|e| e.to_string())?;

    // Ask the running main process to close cleanly so Blitztext.exe unlocks immediately.
    unsafe {
        if let Ok(h) = FindWindowW(app::CLASS, None) {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    Ok(())
}

fn ps_escape(s: &str) -> String {
    s.replace('\'', "''")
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
        let ua = HSTRING::from(format!("Blitztext/{VERSION}"));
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
            split_https_url("https://github.com/bepaal78-jpg/blitztext/releases/download/v2.1.0/Blitztext-win64.zip"),
            Some((
                "github.com".into(),
                "/bepaal78-jpg/blitztext/releases/download/v2.1.0/Blitztext-win64.zip".into()
            ))
        );
        assert_eq!(split_https_url("http://example.com/a"), None);
    }
}
