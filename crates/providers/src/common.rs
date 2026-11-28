use std::{
    sync::{Arc, OnceLock},
    time::{Duration, SystemTime},
};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{HeaderMap, Request, StatusCode, Uri, header};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ServiceError {
    #[error("The provider endpoint must be an HTTPS origin without a path or credentials.")]
    InvalidOrigin,
    #[error("Enter a valid API key for the selected service.")]
    Authentication,
    #[error("The service reported a billing or quota limit.")]
    Quota,
    #[error("{}", throttle_message(*.retry_after))]
    Throttled { retry_after: Option<Duration> },
    #[error("The service rejected the selected model.")]
    UnsupportedModel,
    #[error("The language or keyterm setting is unsupported or invalid for this model.")]
    UnsupportedOptions,
    #[error("The service rejected the audio, or the recording is empty or too large.")]
    BadAudio,
    #[error("The service returned no speech.")]
    EmptyTranscript,
    #[error("The service request timed out. The upload may already have been processed.")]
    Timeout,
    #[error("Could not reach the service or finish receiving its response.")]
    Transport,
    #[error("The service redirected the request.")]
    Redirect,
    #[error("The service returned an unexpected response.")]
    InvalidResponse,
    #[error("The service response exceeded the size limit.")]
    ResponseTooLarge,
    #[error("The service returned HTTP {0}.")]
    Http(u16),
}

fn throttle_message(delay: Option<Duration>) -> String {
    match delay {
        Some(delay) => format!(
            "The service is rate-limited. Try again in {} seconds.",
            delay.as_secs().max(1)
        ),
        None => "The service is rate-limited. Try again later.".into(),
    }
}

type HttpClient = Client<HttpsConnector<HttpConnector>, Full<Bytes>>;

static SHARED_CLIENT: OnceLock<Result<Arc<HttpClient>, ()>> = OnceLock::new();

fn shared_client() -> Result<Arc<HttpClient>, ServiceError> {
    SHARED_CLIENT
        .get_or_init(|| {
            let connector = HttpsConnectorBuilder::new()
                .with_native_roots()
                .map_err(|_| ())?
                .https_only()
                .enable_http1()
                .build();
            let client = Client::builder(TokioExecutor::new())
                .retry_canceled_requests(false)
                .pool_idle_timeout(Duration::from_secs(90))
                .pool_max_idle_per_host(4)
                .build(connector);
            Ok(Arc::new(client))
        })
        .as_ref()
        .map(Arc::clone)
        .map_err(|_| ServiceError::Transport)
}

enum Connection {
    Https(Arc<HttpClient>),
    #[cfg(test)]
    Fixture(std::sync::Mutex<Option<tokio::io::DuplexStream>>),
}

/// Shared bounded HTTPS transport. Requests execute once and never follow redirects.
pub struct Transport {
    connection: Connection,
    timeout: Duration,
    response_limit: usize,
}

impl Transport {
    pub fn new(timeout: Duration, response_limit: usize) -> Result<Self, ServiceError> {
        Ok(Self {
            connection: Connection::Https(shared_client()?),
            timeout,
            response_limit,
        })
    }

    pub async fn post(
        &self,
        endpoint: Uri,
        auth: header::HeaderValue,
        content_type: &str,
        body: impl Into<Bytes>,
    ) -> Result<Vec<u8>, ServiceError> {
        let request = Request::post(endpoint)
            .header(header::AUTHORIZATION, auth)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::ACCEPT, "application/json")
            .body(Full::new(body.into()))
            .map_err(|_| ServiceError::InvalidOrigin)?;

        self.execute(request).await
    }

    pub(crate) async fn get(
        &self,
        endpoint: Uri,
        auth: header::HeaderValue,
    ) -> Result<Vec<u8>, ServiceError> {
        let request = Request::get(endpoint)
            .header(header::AUTHORIZATION, auth)
            .header(header::ACCEPT, "application/json")
            .body(Full::default())
            .map_err(|_| ServiceError::InvalidOrigin)?;
        self.execute(request).await
    }

    async fn execute(&self, request: Request<Full<Bytes>>) -> Result<Vec<u8>, ServiceError> {
        tokio::time::timeout(self.timeout, self.send(request))
            .await
            .map_err(|_| ServiceError::Timeout)?
    }

    async fn send(&self, request: Request<Full<Bytes>>) -> Result<Vec<u8>, ServiceError> {
        let response = match &self.connection {
            Connection::Https(client) => client
                .request(request)
                .await
                .map_err(|_| ServiceError::Transport)?,
            #[cfg(test)]
            Connection::Fixture(stream) => {
                use hyper_util::rt::TokioIo;
                let stream = stream
                    .lock()
                    .unwrap()
                    .take()
                    .ok_or(ServiceError::Transport)?;
                let (mut sender, driver) =
                    hyper::client::conn::http1::handshake(TokioIo::new(stream))
                        .await
                        .map_err(|_| ServiceError::Transport)?;
                tokio::spawn(driver);
                let mut request = request;
                *request.uri_mut() = request
                    .uri()
                    .path_and_query()
                    .unwrap()
                    .as_str()
                    .parse()
                    .unwrap();
                sender
                    .send_request(request)
                    .await
                    .map_err(|_| ServiceError::Transport)?
            }
        };
        let (parts, mut body) = response.into_parts();
        if parts.status.is_redirection() {
            return Err(ServiceError::Redirect);
        }
        if matches!(parts.status.as_u16(), 401 | 403) {
            return Err(ServiceError::Authentication);
        }
        if parts.status == StatusCode::PAYMENT_REQUIRED {
            return Err(ServiceError::Quota);
        }

        let limit = if parts.status.is_success() {
            self.response_limit
        } else {
            self.response_limit.min(8 * 1024)
        };
        let mut bytes = Vec::new();
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(|_| ServiceError::Transport)?;
            if let Ok(chunk) = frame.into_data() {
                if chunk.len() > limit.saturating_sub(bytes.len()) {
                    return if parts.status.is_success() {
                        Err(ServiceError::ResponseTooLarge)
                    } else {
                        Err(classify(parts.status, &parts.headers, &bytes))
                    };
                }
                bytes.extend_from_slice(&chunk);
            }
        }
        if parts.status.is_success() {
            Ok(bytes)
        } else {
            Err(classify(parts.status, &parts.headers, &bytes))
        }
    }

    #[cfg(test)]
    pub(crate) fn local(
        stream: tokio::io::DuplexStream,
        timeout: Duration,
        response_limit: usize,
    ) -> Self {
        Self {
            connection: Connection::Fixture(std::sync::Mutex::new(Some(stream))),
            timeout,
            response_limit,
        }
    }
}

pub fn authorization(scheme: &str, key: &str) -> Result<header::HeaderValue, ServiceError> {
    if key.is_empty() || key.bytes().any(|byte| !byte.is_ascii_graphic()) {
        return Err(ServiceError::Authentication);
    }
    let bytes = zeroize::Zeroizing::new(format!("{scheme} {key}"));
    let mut value =
        header::HeaderValue::from_str(&bytes).map_err(|_| ServiceError::Authentication)?;
    value.set_sensitive(true);
    Ok(value)
}

pub fn https_endpoint(origin: &str, path: &str) -> Result<Uri, ServiceError> {
    if origin.contains('#') {
        return Err(ServiceError::InvalidOrigin);
    }
    let origin: Uri = origin.parse().map_err(|_| ServiceError::InvalidOrigin)?;
    let authority = origin.authority().ok_or(ServiceError::InvalidOrigin)?;
    if origin.scheme_str() != Some("https")
        || authority.host().is_empty()
        || authority.as_str().contains('@')
        || origin.query().is_some()
        || origin.path() != "/"
    {
        return Err(ServiceError::InvalidOrigin);
    }
    Uri::builder()
        .scheme("https")
        .authority(authority.clone())
        .path_and_query(path)
        .build()
        .map_err(|_| ServiceError::InvalidOrigin)
}

fn classify(status: StatusCode, headers: &HeaderMap, body: &[u8]) -> ServiceError {
    let value: serde_json::Value = serde_json::from_slice(body).unwrap_or_default();
    let code = [
        &value["error"]["code"],
        &value["error"]["type"],
        &value["code"],
        &value["err_code"],
    ]
    .into_iter()
    .filter_map(serde_json::Value::as_str)
    .find(|code| !code.is_empty())
    .unwrap_or_default()
    .to_ascii_lowercase();
    if matches!(
        code.as_str(),
        "insufficient_quota" | "billing_hard_limit_reached" | "insufficient_credits"
    ) {
        return ServiceError::Quota;
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        let retry_after = headers
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| {
                value
                    .parse::<u64>()
                    .ok()
                    .map(Duration::from_secs)
                    .or_else(|| {
                        httpdate::parse_http_date(value)
                            .ok()
                            .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
                    })
            });
        return ServiceError::Throttled { retry_after };
    }
    if matches!(
        code.as_str(),
        "invalid_model"
            | "unsupported_model"
            | "model_not_found"
            | "model_decommissioned"
            | "model_not_available"
    ) {
        return ServiceError::UnsupportedModel;
    }
    match status.as_u16() {
        413 | 415 => ServiceError::BadAudio,
        408 | 504 => ServiceError::Timeout,
        _ if matches!(
            code.as_str(),
            "bad_audio" | "invalid_audio" | "audio_too_short" | "unprocessable_audio"
        ) =>
        {
            ServiceError::BadAudio
        }
        _ => ServiceError::Http(status.as_u16()),
    }
}
