mod common;

use std::{fmt::Write, time::Duration};

use hyper::{Uri, header::HeaderValue};
use serde::Deserialize;
use zeroize::Zeroizing;

pub use common::{ServiceError, Transport, authorization, https_endpoint};

const AUDIO_LIMIT: usize = 120 * 16_000 * 2 + 44;
const SPEECH_TIMEOUT: Duration = Duration::from_secs(30);
const SPEECH_RESPONSE_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechVendor {
    Groq,
    Xai,
    OpenAi,
    Deepgram,
    Custom { origin: String },
}

impl SpeechVendor {
    pub fn origin(&self) -> &str {
        match self {
            Self::Groq => "https://api.groq.com",
            Self::Xai => "https://api.x.ai",
            Self::OpenAi => "https://api.openai.com",
            Self::Deepgram => "https://api.deepgram.com",
            Self::Custom { origin } => origin,
        }
    }

    /// Models whose response format is supported by the application.
    pub fn models(&self) -> &'static [&'static str] {
        match self {
            Self::Groq => &["whisper-large-v3-turbo", "whisper-large-v3"],
            Self::Xai => &["grok-voice-transcribe-2.0"],
            Self::OpenAi => &[
                "gpt-transcribe",
                "gpt-4o-mini-transcribe",
                "gpt-4o-mini-transcribe-2025-12-15",
                "gpt-4o-transcribe",
                "whisper-1",
            ],
            Self::Deepgram => &["nova-3", "nova-3-medical"],
            Self::Custom { .. } => &[],
        }
    }

    pub fn default_model(&self) -> Option<&'static str> {
        self.models().first().copied()
    }

    fn path(&self) -> &'static str {
        match self {
            Self::Groq => "/openai/v1/audio/transcriptions",
            Self::Xai => "/v1/stt",
            Self::Deepgram => "/v1/listen",
            Self::OpenAi | Self::Custom { .. } => "/v1/audio/transcriptions",
        }
    }
}

pub struct SpeechConfig {
    vendor: SpeechVendor,
    api_key: Zeroizing<String>,
    pub model: Option<String>,
    pub language: Option<String>,
    pub keyterms: Vec<String>,
}

impl SpeechConfig {
    pub fn new(vendor: SpeechVendor, api_key: String) -> Self {
        Self {
            vendor,
            api_key: Zeroizing::new(api_key),
            model: None,
            language: None,
            keyterms: Vec::new(),
        }
    }
}

pub struct SpeechAdapter {
    transport: Transport,
    endpoint: Uri,
    auth: HeaderValue,
    vendor: SpeechVendor,
    model: String,
    language: Option<String>,
    keyterms: Vec<String>,
}

impl SpeechAdapter {
    pub fn new(config: SpeechConfig) -> Result<Self, ServiceError> {
        Self::with_transport(
            config,
            Transport::new(SPEECH_TIMEOUT, SPEECH_RESPONSE_LIMIT)?,
        )
    }

    fn with_transport(config: SpeechConfig, transport: Transport) -> Result<Self, ServiceError> {
        let SpeechConfig {
            vendor,
            api_key,
            model,
            language,
            keyterms,
        } = config;
        let model = model
            .or_else(|| vendor.default_model().map(str::to_owned))
            .filter(|value| {
                !value.trim().is_empty()
                    && value.len() <= 256
                    && !value.chars().any(char::is_control)
            })
            .ok_or(ServiceError::UnsupportedModel)?;
        if !matches!(vendor, SpeechVendor::Custom { .. })
            && !vendor.models().contains(&model.as_str())
        {
            return Err(ServiceError::UnsupportedModel);
        }
        let keyterms_supported = matches!(vendor, SpeechVendor::Xai | SpeechVendor::Deepgram)
            || vendor == SpeechVendor::OpenAi && model == "gpt-transcribe";
        if (!keyterms_supported && !keyterms.is_empty())
            || keyterms.len() > 100
            || keyterms.iter().any(|term| {
                term.trim().is_empty()
                    || term.chars().count() > 50
                    || term.chars().any(char::is_control)
                    || (vendor == SpeechVendor::OpenAi && term.contains(['<', '>']))
            })
            || language
                .as_deref()
                .is_some_and(|language| !valid_language(&vendor, &model, language))
        {
            return Err(ServiceError::UnsupportedOptions);
        }

        let endpoint = https_endpoint(vendor.origin(), vendor.path())?;
        let scheme = if vendor == SpeechVendor::Deepgram {
            "Token"
        } else {
            "Bearer"
        };
        let auth = authorization(scheme, &api_key)?;
        Ok(Self {
            transport,
            endpoint,
            auth,
            vendor,
            model,
            language,
            keyterms,
        })
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Check credentials without uploading audio. Transcription permissions
    /// and compatibility are determined separately by a transcription request.
    pub async fn test_credentials(&self) -> Result<(), ServiceError> {
        let (path, list_field) = match self.vendor {
            SpeechVendor::Groq => ("/openai/v1/models", "data"),
            SpeechVendor::Deepgram => ("/v1/projects", "projects"),
            _ => ("/v1/models", "data"),
        };
        let endpoint = https_endpoint(self.vendor.origin(), path)?;
        let bytes = self.transport.get(endpoint, self.auth.clone()).await?;
        let value: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| ServiceError::InvalidResponse)?;
        if value[list_field].is_array() {
            Ok(())
        } else {
            Err(ServiceError::InvalidResponse)
        }
    }

    /// Upload a completed WAV. Dropping this future cancels local processing of the request.
    pub async fn transcribe(&self, wav: Vec<u8>) -> Result<String, ServiceError> {
        self.transcribe_inner(std::borrow::Cow::Owned(wav)).await
    }

    /// Upload a completed WAV without requiring callers to clone the buffer upfront.
    pub async fn transcribe_ref(&self, wav: &[u8]) -> Result<String, ServiceError> {
        self.transcribe_inner(std::borrow::Cow::Borrowed(wav)).await
    }

    async fn transcribe_inner(
        &self,
        wav: std::borrow::Cow<'_, [u8]>,
    ) -> Result<String, ServiceError> {
        if !(45..=AUDIO_LIMIT).contains(&wav.len())
            || &wav[..4] != b"RIFF"
            || &wav[8..12] != b"WAVE"
        {
            return Err(ServiceError::BadAudio);
        }
        let response = if self.vendor == SpeechVendor::Deepgram {
            let mut path = format!("{}?model={}", self.endpoint.path(), self.model);
            if let Some(language) = &self.language {
                append_query(&mut path, "language", language);
            } else if self.model == "nova-3" {
                append_query(&mut path, "language", "multi");
            }
            for term in &self.keyterms {
                append_query(&mut path, "keyterm", term);
            }
            let mut parts = self.endpoint.clone().into_parts();
            parts.path_and_query = Some(path.parse().map_err(|_| ServiceError::InvalidOrigin)?);
            let endpoint = Uri::from_parts(parts).map_err(|_| ServiceError::InvalidOrigin)?;
            self.transport
                .post(endpoint, self.auth.clone(), "audio/wav", wav.into_owned())
                .await?
        } else {
            let mut fields = vec![("model", self.model.as_str())];
            if self.vendor != SpeechVendor::Xai {
                fields.push(("response_format", "json"));
            }
            let modern_openai =
                self.vendor == SpeechVendor::OpenAi && self.model == "gpt-transcribe";
            if let Some(language) = &self.language {
                fields.push((
                    if modern_openai {
                        "languages[]"
                    } else {
                        "language"
                    },
                    language,
                ));
            }
            for term in &self.keyterms {
                fields.push((
                    if modern_openai {
                        "keywords[]"
                    } else {
                        "keyterm"
                    },
                    term,
                ));
            }
            let (content_type, body) = multipart(&fields, &wav);
            self.transport
                .post(
                    self.endpoint.clone(),
                    self.auth.clone(),
                    &content_type,
                    body,
                )
                .await?
        };
        self.parse(&response)
    }

    fn parse(&self, body: &[u8]) -> Result<String, ServiceError> {
        let text = if self.vendor == SpeechVendor::Deepgram {
            let response: DeepgramResponse =
                serde_json::from_slice(body).map_err(|_| ServiceError::InvalidResponse)?;
            response
                .results
                .channels
                .into_iter()
                .next()
                .and_then(|channel| channel.alternatives.into_iter().next())
                .map(|alternative| alternative.transcript)
                .ok_or(ServiceError::EmptyTranscript)?
        } else {
            let response: TextResponse =
                serde_json::from_slice(body).map_err(|_| ServiceError::InvalidResponse)?;
            response.text
        };
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(ServiceError::EmptyTranscript);
        }
        Ok(trimmed.to_owned())
    }
}

fn valid_language(vendor: &SpeechVendor, model: &str, code: &str) -> bool {
    if matches!(vendor, SpeechVendor::Deepgram | SpeechVendor::Custom { .. })
        || (*vendor == SpeechVendor::OpenAi && model == "gpt-transcribe")
    {
        (2..=32).contains(&code.len())
            && code.split('-').all(|part| {
                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
    } else {
        let length = if *vendor == SpeechVendor::Xai {
            2..=3
        } else {
            2..=2
        };
        length.contains(&code.len()) && code.bytes().all(|byte| byte.is_ascii_lowercase())
    }
}

fn append_query(path: &mut String, name: &str, value: &str) {
    path.push('&');
    path.push_str(name);
    path.push('=');
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            path.push(char::from(byte));
        } else {
            write!(path, "%{byte:02X}").expect("writing to String cannot fail");
        }
    }
}

fn multipart(fields: &[(&str, &str)], wav: &[u8]) -> (String, Vec<u8>) {
    let boundary = format!("swiftsay-{:032x}", rand::random::<u128>());
    let mut body = Vec::with_capacity(wav.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"dictation.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
    ).as_bytes());
    body.extend_from_slice(wav);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[derive(Deserialize)]
struct TextResponse {
    text: String,
}

#[derive(Deserialize)]
struct DeepgramResponse {
    results: DeepgramResults,
}

#[derive(Deserialize)]
struct DeepgramResults {
    channels: Vec<DeepgramChannel>,
}

#[derive(Deserialize)]
struct DeepgramChannel {
    alternatives: Vec<DeepgramAlternative>,
}

#[derive(Deserialize)]
struct DeepgramAlternative {
    transcript: String,
}

impl swiftsay_core::SpeechProvider for SpeechAdapter {
    type Error = ServiceError;

    async fn transcribe(&self, wav: Vec<u8>) -> Result<String, Self::Error> {
        SpeechAdapter::transcribe(self, wav).await
    }
}

#[cfg(test)]
mod tests;
