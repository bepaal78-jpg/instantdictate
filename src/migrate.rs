//! One-time takeover from the former name "Blitztext": settings, models, API keys,
//! install folder, autostart and Start menu entry. Every step is safe to repeat.

use crate::settings_store::{self, config_path, local_dir, Settings};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;
use windows::core::{w, Interface, HSTRING};
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

const OLD: &str = "Blitztext";
const OLD_EXE: &str = "Blitztext.exe";
const NEW: &str = "InstantDictate";
const NEW_EXE: &str = "InstantDictate.exe";
const OLD_SIDECAR: &str = "blitztext-whisper.exe";
const NEW_SIDECAR: &str = "instantdictate-whisper.exe";

/// Returns true when the installed copy under the new name took over and this process must exit.
pub fn run(args: &[String]) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    let name = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // Two starts at once (app and settings window) must not copy over each other.
    let lock = unsafe { CreateMutexW(None, false, w!("Local\\InstantDictateMigrate")) }.ok();
    if let Some(m) = lock {
        unsafe { WaitForSingleObject(m, 15_000) };
    }
    adopt_data();
    let mut handed_over = false;
    if name.eq_ignore_ascii_case(OLD_EXE) {
        handed_over = relocate(&exe, args);
    } else if name.eq_ignore_ascii_case(NEW_EXE) {
        settings_store::adopt_autostart(&exe);
        adopt_shortcut(&exe);
        std::thread::spawn(move || remove_old_install(&exe));
    }
    if let Some(m) = lock {
        unsafe {
            let _ = ReleaseMutex(m);
            let _ = CloseHandle(m);
        }
    }
    handed_over
}

fn env_path(var: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_default())
}

fn adopt_data() {
    let old_config = env_path("APPDATA").join(OLD).join("config.json");
    let new_config = config_path();
    if !new_config.exists() && old_config.is_file() {
        if let Some(dir) = new_config.parent() {
            let _ = fs::create_dir_all(dir);
        }
        let _ = fs::copy(&old_config, &new_config);
    }

    let old_models = env_path("LOCALAPPDATA").join(OLD).join("models");
    let new_models = local_dir().join("models");
    for entry in fs::read_dir(&old_models).into_iter().flatten().flatten() {
        let from = entry.path();
        let to = new_models.join(entry.file_name());
        if from.is_file() && from.extension().is_some_and(|e| e.eq_ignore_ascii_case("bin")) && !to.exists() {
            let _ = fs::create_dir_all(&new_models);
            let _ = fs::rename(&from, &to);
        }
    }
    let mut settings = Settings::load();
    let chosen = PathBuf::from(&settings.local_model);
    if chosen.starts_with(&old_models) && !chosen.is_file() {
        if let Some(file) = chosen.file_name() {
            settings.local_model = new_models.join(file).to_string_lossy().into_owned();
            let _ = settings.save();
        }
    }

    settings_store::adopt_api_keys();
}

/// Copies the app and its whisper folder under the new name and starts that copy.
fn relocate(exe: &Path, args: &[String]) -> bool {
    let Some(dir) = exe.parent() else { return false };
    let in_old_dir = dir.file_name().is_some_and(|n| n.eq_ignore_ascii_case(OLD));
    let target = if in_old_dir { dir.with_file_name(NEW) } else { dir.to_path_buf() };
    if fs::create_dir_all(&target).is_err() {
        return false;
    }
    let new_exe = target.join(NEW_EXE);
    for entry in fs::read_dir(dir.join("whisper")).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let new_name = if name.eq_ignore_ascii_case(OLD_SIDECAR) { NEW_SIDECAR.into() } else { name };
        let to = target.join("whisper").join(new_name);
        // Copying a file onto itself would truncate it.
        if to == entry.path() {
            continue;
        }
        let _ = fs::create_dir_all(target.join("whisper"));
        if fs::copy(entry.path(), &to).is_err() && !to.is_file() {
            return false;
        }
    }
    if fs::copy(exe, &new_exe).is_err() && !same_size(exe, &new_exe) {
        return false;
    }
    Command::new(&new_exe).args(args).spawn().is_ok()
}

fn same_size(a: &Path, b: &Path) -> bool {
    matches!((fs::metadata(a), fs::metadata(b)), (Ok(a), Ok(b)) if a.len() == b.len())
}

fn adopt_shortcut(exe: &Path) {
    let programs = env_path("APPDATA").join(r"Microsoft\Windows\Start Menu\Programs");
    let old: Vec<PathBuf> = ["Blitztext Windows.lnk", "Blitztext.lnk"]
        .iter()
        .map(|n| programs.join(n))
        .filter(|p| p.is_file())
        .collect();
    if !old.is_empty() && write_shortcut(exe, &programs.join("InstantDictate.lnk")).is_ok() {
        for link in old {
            let _ = fs::remove_file(link);
        }
    }
}

fn write_shortcut(exe: &Path, link: &Path) -> windows::core::Result<()> {
    unsafe {
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(&HSTRING::from(exe.as_os_str()))?;
            shell.cast::<IPersistFile>()?.Save(&HSTRING::from(link.as_os_str()), true)
        })();
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// Removes the former program files; settings and other data folders stay untouched.
fn remove_old_install(exe: &Path) {
    let Some(dir) = exe.parent() else { return };
    for old_dir in [dir.to_path_buf(), dir.with_file_name(OLD)] {
        let old_exe = old_dir.join(OLD_EXE);
        if !old_exe.is_file() {
            continue;
        }
        // The former process may still be closing.
        for _ in 0..40 {
            if fs::remove_file(&old_exe).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if old_exe.exists() {
            continue;
        }
        let old_whisper = old_dir.join("whisper");
        if old_dir == dir {
            if old_whisper.join(NEW_SIDECAR).is_file() {
                let _ = fs::remove_file(old_whisper.join(OLD_SIDECAR));
            }
        } else if !old_whisper.join(OLD_SIDECAR).is_file() || dir.join("whisper").join(NEW_SIDECAR).is_file() {
            let _ = fs::remove_dir_all(&old_whisper);
            let _ = fs::remove_dir(&old_dir);
        }
    }
}
