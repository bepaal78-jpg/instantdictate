//! Cloud first; while every API key is rate limited, the local model takes over.

use super::{CancelToken, TranscribeError, TranscriptionProvider};

pub struct Fallback {
    cloud: Box<dyn TranscriptionProvider>,
    local: Box<dyn TranscriptionProvider>,
    limited: Box<dyn Fn() -> bool + Send>,
    use_local: bool,
}

impl Fallback {
    pub fn new(
        cloud: Box<dyn TranscriptionProvider>,
        local: Box<dyn TranscriptionProvider>,
        limited: Box<dyn Fn() -> bool + Send>,
    ) -> Self {
        Self { cloud, local, limited, use_local: false }
    }
}

impl TranscriptionProvider for Fallback {
    fn on_recording_start(&mut self, cancel: &CancelToken) -> Result<(), TranscribeError> {
        self.use_local = (self.limited)();
        if self.use_local {
            self.local.on_recording_start(cancel)
        } else {
            self.cloud.on_recording_start(cancel)
        }
    }

    fn transcribe(&mut self, pcm: &[f32], cancel: &CancelToken) -> Result<String, TranscribeError> {
        if !self.use_local {
            match self.cloud.transcribe(pcm, cancel) {
                Err(TranscribeError::RateLimited) => self.use_local = true,
                other => return other,
            }
        }
        self.local.transcribe(pcm, cancel)
    }

    fn warning(&self) -> Option<&'static str> {
        self.use_local.then_some("Rate limit \u{b7} local model")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Result<&'static str, TranscribeError>);

    impl TranscriptionProvider for Fixed {
        fn on_recording_start(&mut self, _: &CancelToken) -> Result<(), TranscribeError> {
            Ok(())
        }

        fn transcribe(&mut self, _: &[f32], _: &CancelToken) -> Result<String, TranscribeError> {
            self.0.map(String::from)
        }
    }

    fn run(cloud: Result<&'static str, TranscribeError>, limited: bool) -> (Result<String, TranscribeError>, bool) {
        let mut p = Fallback::new(Box::new(Fixed(cloud)), Box::new(Fixed(Ok("local"))), Box::new(move || limited));
        let cancel = CancelToken::default();
        p.on_recording_start(&cancel).unwrap();
        let text = p.transcribe(&[], &cancel);
        (text, p.warning().is_some())
    }

    #[test]
    fn local_model_only_steps_in_for_rate_limits() {
        assert_eq!(run(Ok("cloud"), false), (Ok("cloud".into()), false));
        assert_eq!(run(Err(TranscribeError::RateLimited), false), (Ok("local".into()), true));
        assert_eq!(run(Ok("cloud"), true), (Ok("local".into()), true));
        assert_eq!(run(Err(TranscribeError::Offline), false), (Err(TranscribeError::Offline), false));
    }
}
