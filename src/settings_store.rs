//! User settings (JSON in %APPDATA%) and the API key (Windows Credential Manager only).

use crate::animations::Preset;
use crate::hotkey_manager::Hotkey;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Groq,
    Local,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Hold,
    Toggle,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
    System,
}

impl ThemeMode {
    pub fn is_dark(self) -> bool {
        match self {
            Self::Light => false,
            Self::Dark => true,
            Self::System => system_is_dark(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OverlayPosition {
    #[default]
    Bottom,
    Top,
    Right,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub engine: Engine,
    pub groq_model: String,
    /// ISO code or "auto".
    pub language: String,
    /// Empty: first `*.bin` in the models folder.
    pub local_model: String,
    pub preset: Preset,
    pub theme: ThemeMode,
    pub position: OverlayPosition,
    pub hotkey: Hotkey,
    pub mode: Mode,
    /// Empty: system default device.
    pub microphone: String,
    pub mute_output: bool,
    pub auto_mute_mic: bool,
    pub auto_update: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            engine: Engine::Groq,
            groq_model: "whisper-large-v3-turbo".into(),
            language: "auto".into(),
            local_model: String::new(),
            preset: Preset::default(),
            theme: ThemeMode::default(),
            position: OverlayPosition::default(),
            hotkey: Hotkey::default(),
            mode: Mode::Hold,
            microphone: String::new(),
            mute_output: true,
            auto_mute_mic: false,
            auto_update: true,
        }
    }
}

/// Masks a key for UI display without exposing the secret.
pub fn mask_key(key: &str) -> String {
    let k = key.trim();
    let chars: Vec<char> = k.chars().collect();
    if chars.len() <= 8 {
        return "••••".into();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

fn parse_keys(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let k = line.trim();
        if !k.is_empty() && !out.iter().any(|existing: &String| existing == k) {
            out.push(k.to_string());
        }
    }
    out
}

fn env_dir(var: &str) -> PathBuf {
    PathBuf::from(std::env::var_os(var).unwrap_or_default()).join("InstantDictate")
}

pub fn config_path() -> PathBuf {
    env_dir("APPDATA").join("config.json")
}

pub fn local_dir() -> PathBuf {
    env_dir("LOCALAPPDATA")
}

impl Settings {
    pub fn load() -> Self {
        Self::load_from(&config_path())
    }

    fn load_from(path: &Path) -> Self {
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&config_path())
    }

    fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Write-then-rename: a crash never leaves a half-written file.
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(tmp, path)
    }

    pub fn model_path(&self) -> Option<PathBuf> {
        if !self.local_model.is_empty() {
            return Some(PathBuf::from(&self.local_model)).filter(|p| p.is_file());
        }
        let mut found: Vec<_> = std::fs::read_dir(local_dir().join("models"))
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("bin")))
            .collect();
        found.sort();
        found.into_iter().next()
    }
}

#[cfg(windows)]
pub use win::*;

#[cfg(not(windows))]
fn system_is_dark() -> bool {
    false
}

#[cfg(windows)]
mod win {
    use windows::core::{w, HSTRING, PCWSTR, PWSTR};
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::Security::Credentials::*;
    use windows::Win32::System::Registry::*;

    const TARGET: PCWSTR = w!("InstantDictate/GroqApiKey");
    const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
    const RUN_NAME: PCWSTR = w!("InstantDictate");
    const OLD_TARGET: PCWSTR = w!("Blitztext/GroqApiKey");
    const OLD_RUN_NAME: PCWSTR = w!("Blitztext");

    pub fn api_keys() -> Vec<String> {
        read_keys(TARGET)
    }

    /// Moves the key list stored under the former name; the old entry goes only after a verified copy.
    pub fn adopt_api_keys() {
        let old = read_keys(OLD_TARGET);
        if !old.is_empty() && api_keys().is_empty() && set_api_keys(&old).is_ok() && api_keys() == old {
            unsafe {
                let _ = CredDeleteW(OLD_TARGET, CRED_TYPE_GENERIC, None);
            }
        }
    }

    fn read_keys(target: PCWSTR) -> Vec<String> {
        unsafe {
            let mut cred = std::ptr::null_mut();
            if CredReadW(target, CRED_TYPE_GENERIC, None, &mut cred).is_err() {
                return Vec::new();
            }
            let c = &*cred;
            let raw = if c.CredentialBlobSize == 0 {
                String::new()
            } else {
                let blob = std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize);
                String::from_utf8(blob.to_vec()).unwrap_or_default()
            };
            CredFree(cred as *const _);
            super::parse_keys(&raw)
        }
    }

    #[allow(dead_code)]
    pub fn api_key() -> Option<String> {
        api_keys().into_iter().next()
    }

    /// Replaces the stored key list; an empty list removes the credential.
    pub fn set_api_keys(keys: &[String]) -> windows::core::Result<()> {
        let joined = keys.iter().map(|k| k.trim()).filter(|k| !k.is_empty()).collect::<Vec<_>>().join("\n");
        unsafe {
            if joined.is_empty() {
                let _ = CredDeleteW(TARGET, CRED_TYPE_GENERIC, None);
                return Ok(());
            }
            let mut blob = joined.into_bytes();
            let cred = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(TARGET.0 as *mut _),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                UserName: PWSTR(w!("Groq").0 as *mut _),
                ..Default::default()
            };
            CredWriteW(&cred, 0)
        }
    }

    pub fn add_api_key(key: &str) -> windows::core::Result<Vec<String>> {
        let k = key.trim();
        let mut keys = api_keys();
        if !k.is_empty() && !keys.iter().any(|x| x == k) {
            keys.push(k.to_string());
            set_api_keys(&keys)?;
        }
        Ok(keys)
    }

    pub fn remove_api_key(index: usize) -> windows::core::Result<Vec<String>> {
        let mut keys = api_keys();
        if index < keys.len() {
            keys.remove(index);
            set_api_keys(&keys)?;
        }
        Ok(keys)
    }

    pub fn system_is_dark() -> bool {
        let (mut light, mut size) = (1u32, 4u32);
        unsafe {
            let _ = RegGetValueW(
                HKEY_CURRENT_USER,
                w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some(&mut light as *mut u32 as *mut _),
                Some(&mut size),
            );
        }
        light == 0
    }

    pub fn autostart() -> bool {
        unsafe {
            RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS
        }
    }

    /// Repoints an autostart entry of the former name to `exe`.
    pub fn adopt_autostart(exe: &std::path::Path) {
        unsafe {
            if RegGetValueW(HKEY_CURRENT_USER, RUN_KEY, OLD_RUN_NAME, RRF_RT_REG_SZ, None, None, None) == ERROR_SUCCESS
                && write_autostart(exe)
            {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, OLD_RUN_NAME);
            }
        }
    }

    fn write_autostart(exe: &std::path::Path) -> bool {
        let cmd = HSTRING::from(format!("\"{}\" --autostart", exe.display()));
        let bytes = (cmd.len() as u32 + 1) * 2;
        unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME, REG_SZ.0, Some(cmd.as_ptr() as *const _), bytes)
                == ERROR_SUCCESS
        }
    }

    pub fn set_autostart(on: bool) {
        unsafe {
            if on {
                let Ok(exe) = std::env::current_exe() else { return };
                write_autostart(&exe);
            } else {
                let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, RUN_NAME);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_partial_and_broken_files() {
        let path = std::env::temp_dir().join(format!("instantdictate-test-{}", std::process::id())).join("c.json");
        let s = Settings { language: "de".into(), mode: Mode::Toggle, ..Default::default() };
        s.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), s);
        std::fs::write(&path, r#"{"language":"en","unknown":1}"#).unwrap();
        let p = Settings::load_from(&path);
        assert_eq!((p.language.as_str(), p.groq_model.as_str()), ("en", "whisper-large-v3-turbo"));
        std::fs::write(&path, "{broken").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn settings_file_never_contains_a_key_field() {
        let json = serde_json::to_string(&Settings::default()).unwrap().to_lowercase();
        assert!(!json.contains("api"));
    }
}
