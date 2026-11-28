use std::time::Instant;
use swiftsay_audio::AudioError;
use swiftsay_providers::ServiceError;

pub(super) fn audio_message(error: AudioError) -> String {
    let recovery = match error {
        AudioError::NoDevice | AudioError::Disconnected => {
            "Reconnect your microphone or choose another in Dictation."
        }
        AudioError::PermissionDenied => {
            "Allow microphone access in system settings, then try again."
        }
        AudioError::Silence => {
            "Speak closer to the microphone, or use Test microphone to check the level."
        }
        _ => "Try Test microphone or select another input in Dictation.",
    };
    format!("{error}. {recovery}")
}

pub(super) fn service_message(error: ServiceError) -> String {
    let recovery = match error {
        ServiceError::Authentication => " Update the API key in Providers.",
        ServiceError::Quota => " Check your provider balance or plan.",
        ServiceError::UnsupportedModel | ServiceError::UnsupportedOptions => {
            " Check the model and language in Providers."
        }
        ServiceError::BadAudio | ServiceError::EmptyTranscript => {
            " Try recording a short, clearly spoken sentence."
        }
        ServiceError::Transport => " Check your internet connection.",
        _ => "",
    };
    format!("{error}{recovery}")
}

pub(super) fn timing(label: &str, start: Instant) {
    if std::env::var_os("SWIFTSAY_TIMINGS").as_deref() == Some(std::ffi::OsStr::new("1")) {
        eprintln!("{label}={}", start.elapsed().as_millis());
    }
}
