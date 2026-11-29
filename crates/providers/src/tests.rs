use super::*;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::oneshot,
};

fn tiny_wav() -> Vec<u8> {
    let mut wav = b"RIFF\x26\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x80\x3e\x00\x00\x00\x7d\x00\x00\x02\x00\x10\x00data\x02\x00\x00\x00".to_vec();
    wav.extend_from_slice(&1234i16.to_le_bytes());
    wav
}

struct Fixture {
    transport: Transport,
    request: oneshot::Receiver<Vec<u8>>,
    closed: oneshot::Receiver<()>,
}

fn fixture(response: Option<String>, timeout: Duration) -> Fixture {
    let (stream, mut socket) = tokio::io::duplex(8192);
    let transport = Transport::local(stream, timeout, 1024);
    let (request_tx, request) = oneshot::channel();
    let (closed_tx, closed) = oneshot::channel();
    tokio::spawn(async move {
        let mut request = Vec::new();
        let mut buf = [0; 4096];
        loop {
            let read = socket.read(&mut buf).await.unwrap();
            assert_ne!(read, 0);
            request.extend_from_slice(&buf[..read]);
            if let Some(header_end) = request.windows(4).position(|chunk| chunk == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
                let length = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length: "))
                    .unwrap_or("0")
                    .parse::<usize>()
                    .unwrap();
                if request.len() >= header_end + 4 + length {
                    break;
                }
            }
        }
        let _ = request_tx.send(request);
        if let Some(response) = response {
            socket.write_all(response.as_bytes()).await.unwrap();
        } else {
            assert_eq!(socket.read(&mut buf).await.unwrap(), 0);
        }
        let _ = closed_tx.send(());
    });
    Fixture {
        transport,
        request,
        closed,
    }
}

fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn adapter(config: SpeechConfig, transport: Transport) -> SpeechAdapter {
    SpeechAdapter::with_transport(config, transport).unwrap()
}

#[tokio::test]
async fn speech_wire_formats_and_response_models() {
    let matrix = [
        (SpeechVendor::Groq, None, "whisper-large-v3-turbo", "Bearer"),
        (
            SpeechVendor::Groq,
            Some("whisper-large-v3"),
            "whisper-large-v3",
            "Bearer",
        ),
        (
            SpeechVendor::Xai,
            None,
            "grok-voice-transcribe-2.0",
            "Bearer",
        ),
        (SpeechVendor::OpenAi, None, "gpt-transcribe", "Bearer"),
        (
            SpeechVendor::OpenAi,
            Some("gpt-4o-mini-transcribe"),
            "gpt-4o-mini-transcribe",
            "Bearer",
        ),
        (SpeechVendor::Deepgram, None, "nova-3", "Token"),
        (
            SpeechVendor::Custom {
                origin: "https://custom.example:8443".into(),
            },
            Some("my-model"),
            "my-model",
            "Bearer",
        ),
    ];
    for (vendor, override_model, model, auth) in matrix {
        let wav = tiny_wav();
        let body = if vendor == SpeechVendor::Deepgram {
            r#"{"results":{"channels":[{"alternatives":[{"transcript":" बहुत अच्छा 🦀 "}]}]}}"#
        } else {
            r#"{"text":" बहुत अच्छा 🦀 "}"#
        };
        let fixture = fixture(Some(response("200 OK", "", body)), Duration::from_secs(1));
        let mut config = SpeechConfig::new(vendor.clone(), "fixture-key".into());
        config.model = override_model.map(str::to_owned);
        config.language = Some("hi".into());
        if matches!(vendor, SpeechVendor::Xai | SpeechVendor::Deepgram) || model == "gpt-transcribe"
        {
            config.keyterms = vec!["Swift Say".into(), "K & R".into()];
        }
        let adapter = adapter(config, fixture.transport);
        assert_eq!(adapter.model(), model);
        assert_eq!(
            adapter.transcribe(wav.clone()).await.unwrap(),
            "बहुत अच्छा 🦀"
        );
        let bytes = fixture.request.await.unwrap();
        let wire = String::from_utf8_lossy(&bytes);
        assert!(wire.contains(&format!("authorization: {auth} fixture-key\r\n")));
        assert!(wire.starts_with(&format!("POST {}", vendor.path())));
        if vendor == SpeechVendor::Deepgram {
            assert!(
                wire.contains("?model=nova-3&language=hi&keyterm=Swift%20Say&keyterm=K%20%26%20R ")
            );
            assert!(wire.contains("content-type: audio/wav"));
            assert!(bytes.ends_with(&wav));
        } else {
            assert!(wire.contains("content-type: multipart/form-data; boundary="));
            assert!(wire.contains(&format!("name=\"model\"\r\n\r\n{model}")));
            assert!(wire.contains("name=\"file\"; filename=\"dictation.wav\""));
            assert!(bytes.windows(wav.len()).any(|chunk| chunk == wav));
            if vendor == SpeechVendor::Xai {
                assert_eq!(wire.matches("name=\"keyterm\"").count(), 2);
                assert!(wire.rfind("name=\"keyterm\"") < wire.find("name=\"file\""));
                assert!(!wire.contains("response_format"));
            } else {
                assert!(wire.contains("name=\"response_format\"\r\n\r\njson"));
            }
            if model == "gpt-transcribe" {
                assert!(wire.contains("name=\"languages[]\"\r\n\r\nhi"));
                assert_eq!(wire.matches("name=\"keywords[]\"").count(), 2);
            } else {
                assert!(wire.contains("name=\"language\"\r\n\r\nhi"));
            }
        }
    }
}

#[tokio::test]
async fn credential_check_sends_no_audio_and_checks_for_expected_schema() {
    let fixture = fixture(
        Some(response("200 OK", "", r#"{"projects":[]}"#)),
        Duration::from_secs(1),
    );
    let config = SpeechConfig::new(SpeechVendor::Deepgram, "fixture-key".into());
    assert_eq!(
        adapter(config, fixture.transport).test_credentials().await,
        Ok(())
    );
    let request = fixture.request.await.unwrap();
    let wire = String::from_utf8(request).unwrap();
    assert!(wire.starts_with("GET /v1/projects HTTP/1.1\r\n"));
    assert!(wire.contains("authorization: Token fixture-key\r\n"));
    assert!(wire.ends_with("\r\n\r\n"));
    assert!(!wire.contains("Content-Type"));
}

#[tokio::test]
async fn billing_throttling_model_and_audio_errors() {
    let matrix = [
        (
            "401 Unauthorized",
            "",
            "secret",
            ServiceError::Authentication,
        ),
        (
            "429 Too Many Requests",
            "retry-after: 14\r\n",
            "secret",
            ServiceError::Throttled {
                retry_after: Some(Duration::from_secs(14)),
            },
        ),
        (
            "429 Too Many Requests",
            "",
            r#"{"error":{"code":"insufficient_quota"}}"#,
            ServiceError::Quota,
        ),
        (
            "400 Bad Request",
            "",
            r#"{"code":"invalid_model"}"#,
            ServiceError::UnsupportedModel,
        ),
        (
            "415 Unsupported Media Type",
            "",
            "secret",
            ServiceError::BadAudio,
        ),
        (
            "200 OK",
            "",
            r#"{"text":"  "}"#,
            ServiceError::EmptyTranscript,
        ),
        ("200 OK", "", "secret", ServiceError::InvalidResponse),
        (
            "200 OK",
            "",
            &"x".repeat(1025),
            ServiceError::ResponseTooLarge,
        ),
    ];
    for (status, headers, body, error) in matrix {
        let fixture = fixture(
            Some(response(status, headers, body)),
            Duration::from_secs(1),
        );
        let config = SpeechConfig::new(SpeechVendor::Xai, "fixture-key".into());
        let adapter = adapter(config, fixture.transport);
        assert_eq!(adapter.transcribe(tiny_wav()).await, Err(error));
    }
}

#[tokio::test]
async fn redirects_never_forward_credentials() {
    let fixture = fixture(
        Some(response(
            "307 Temporary Redirect",
            "location: https://other.example/never\r\n",
            "",
        )),
        Duration::from_secs(1),
    );
    let config = SpeechConfig::new(SpeechVendor::OpenAi, "fixture-key".into());
    let adapter = adapter(config, fixture.transport);
    assert_eq!(
        adapter.transcribe(tiny_wav()).await,
        Err(ServiceError::Redirect)
    );
    assert!(
        String::from_utf8_lossy(&fixture.request.await.unwrap())
            .starts_with("POST /v1/audio/transcriptions ")
    );
}

#[tokio::test]
async fn request_timeout_closes_connection() {
    let fixture = fixture(None, Duration::from_millis(100));
    let config = SpeechConfig::new(SpeechVendor::Groq, "fixture-key".into());
    let adapter = adapter(config, fixture.transport);
    assert_eq!(
        adapter.transcribe(tiny_wav()).await,
        Err(ServiceError::Timeout)
    );
    tokio::time::timeout(Duration::from_secs(1), fixture.closed)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn cancellation_closes_inflight_connection() {
    let fixture = fixture(None, Duration::from_secs(5));
    let config = SpeechConfig::new(SpeechVendor::Groq, "fixture-key".into());
    let adapter = adapter(config, fixture.transport);
    let work = tokio::spawn(async move { adapter.transcribe(tiny_wav()).await });
    fixture.request.await.unwrap();
    work.abort();
    assert!(work.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Duration::from_secs(1), fixture.closed)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn does_not_upload_unsupported_model_or_bad_audio() {
    let config = SpeechConfig::new(SpeechVendor::Groq, "fixture-key".into());
    let mut override_config = config;
    override_config.model = Some("vendor typo".into());
    assert!(matches!(
        SpeechAdapter::new(override_config),
        Err(ServiceError::UnsupportedModel)
    ));
    let config = SpeechConfig::new(SpeechVendor::Groq, "fixture-key".into());
    assert_eq!(
        SpeechAdapter::new(config)
            .unwrap()
            .transcribe(vec![0; 46])
            .await,
        Err(ServiceError::BadAudio)
    );
}

#[test]
fn only_explicit_https_origins_and_valid_credentials_are_accepted() {
    assert!(https_endpoint("https://custom.example:444/", "/v1/audio/transcriptions").is_ok());
    for origin in [
        "http://custom.example",
        "/custom.example",
        "custom.example",
        "https://custom.example/v1",
        "https://origin@custom.example",
        "https://custom.example/?q=y",
        "https://custom.example/#fragment",
    ] {
        assert_eq!(
            https_endpoint(origin, "/v1/audio/transcriptions"),
            Err(ServiceError::InvalidOrigin),
            "{origin}"
        );
    }
    assert!(matches!(
        authorization("Bearer", "  "),
        Err(ServiceError::Authentication)
    ));
    let auth = authorization("Bearer", "do-not-log").unwrap();
    assert!(!format!("{auth:?}").contains("do-not-log"));
}
