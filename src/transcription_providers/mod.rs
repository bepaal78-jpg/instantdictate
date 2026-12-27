//! `TranscriptionProvider` hides where speech becomes text.

mod fallback;
mod groq;
mod local_whisper;

pub use groq::{verify_key, Groq};
pub use local_whisper::LocalWhisper;

use crate::settings_store::{api_keys, Engine, Settings};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TranscribeError {
    NoApiKey,
    InvalidApiKey,
    RateLimited,
    Offline,
    TimedOut,
    NoModel,
    BadModel,
    Failed,
    Cancelled,
}

impl TranscribeError {
    pub fn short(self) -> &'static str {
        match self {
            Self::NoApiKey => "No API key",
            Self::InvalidApiKey => "Invalid API key",
            Self::RateLimited => "Rate limited",
            Self::Offline => "Offline",
            Self::TimedOut => "Timed out",
            Self::NoModel => "No model",
            Self::BadModel => "Model error",
            Self::Failed | Self::Cancelled => "Failed",
        }
    }
}

type Hook = Box<dyn FnOnce() + Send>;

/// Cancels from any thread; a registered hook tears down blocking work at once.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<Mutex<(bool, Option<Hook>)>>);

impl CancelToken {
    pub fn cancel(&self) {
        let hook = {
            let mut s = self.0.lock().unwrap();
            s.0 = true;
            s.1.take()
        };
        if let Some(h) = hook {
            h()
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.lock().unwrap().0
    }

    pub fn on_cancel(&self, f: impl FnOnce() + Send + 'static) {
        let mut s = self.0.lock().unwrap();
        if s.0 {
            drop(s);
            f()
        } else {
            s.1 = Some(Box::new(f));
        }
    }
}

pub trait TranscriptionProvider: Send {
    /// Runs while the user is already speaking: connect, or load the model.
    fn on_recording_start(&mut self, cancel: &CancelToken) -> Result<(), TranscribeError>;

    /// Consumes the finished recording (16 kHz mono) straight from memory.
    fn transcribe(&mut self, pcm: &[f32], cancel: &CancelToken) -> Result<String, TranscribeError>;

    /// Something the user should know about the last transcript.
    fn warning(&self) -> Option<&'static str> {
        None
    }
}

/// Builds the configured provider, or reports what is missing before recording starts.
pub fn create(s: &Settings) -> Result<Box<dyn TranscriptionProvider>, TranscribeError> {
    match s.engine {
        Engine::Groq => {
            let keys = api_keys();
            if keys.is_empty() {
                return Err(TranscribeError::NoApiKey);
            }
            let cloud = Groq::new(keys.clone(), s.groq_model.clone(), s.language.clone());
            Ok(match s.model_path() {
                Some(model) => {
                    let local = LocalWhisper::new(model, s.language.clone());
                    let limited = move || groq::rate_limited(&keys);
                    Box::new(fallback::Fallback::new(Box::new(cloud), Box::new(local), Box::new(limited)))
                }
                None => Box::new(cloud),
            })
        }
        Engine::Local => {
            let model = s.model_path().ok_or(TranscribeError::NoModel)?;
            Ok(Box::new(LocalWhisper::new(model, s.language.clone())))
        }
    }
}
