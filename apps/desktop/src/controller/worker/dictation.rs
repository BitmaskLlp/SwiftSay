use super::*;
use crate::controller::feedback::{audio_message, service_message, timing};
use swiftsay_audio::CaptureStatus;
use swiftsay_core::Cleaner;
use swiftsay_platform::Delivery;

const RETRY_WINDOW: Duration = Duration::from_secs(120);

impl Worker {
    pub(super) fn test_mic(&mut self) {
        if self.already_running || self.session.phase() != Phase::Idle {
            return;
        }
        if self.test_mic.take().is_some() {
            self.view.mic_level = None;
            return;
        }
        match Microphone::start(self.view.settings.device.as_deref()) {
            Ok(mic) => {
                self.test_mic = Some((mic, Instant::now()));
                self.view.mic_level = Some(0.0);
            }
            Err(error) => self.view.notice = Some(error.to_string()),
        }
    }

    pub(super) fn start(&mut self, capture_target: bool) {
        let activated_at = Instant::now();
        if self.already_running {
            self.error("Use the other SwiftSay window to start dictation.", false);
            return;
        }
        if self.session.phase() != Phase::Idle {
            return;
        }
        if matches!(self.view.status, Status::Final { .. }) {
            self.view.notice =
                Some("Copy or dismiss the previous transcript before recording again.".into());
            return;
        }
        let target = capture_target
            .then(|| self.platform.as_ref().map(Platform::capture_target))
            .flatten();
        let speech = match self.speech(&self.view.settings) {
            Ok(speech) => speech,
            Err(error) => {
                self.error(error, false);
                return;
            }
        };
        self.test_mic = None;
        self.view.mic_level = None;
        self.retry = None;
        match Microphone::start(self.view.settings.device.as_deref()) {
            Ok(mic) => {
                self.session.start();
                timing("activation_to_capture_ms", activated_at);
                self.capture = Some(Capturing {
                    mic,
                    started: Instant::now(),
                    target,
                    speech,
                });
                self.view.status = Status::Listening {
                    seconds: 0,
                    level: 0.0,
                    near_limit: false,
                };
            }
            Err(error) => self.error(audio_message(error), false),
        }
    }

    pub(super) fn stop(&mut self) {
        let released_at = Instant::now();
        let Some(id) = self.session.stop() else {
            return;
        };
        let Some(Capturing {
            mic,
            target,
            speech,
            ..
        }) = self.capture.take()
        else {
            self.error(
                "The microphone closed before it could save the recording.",
                false,
            );
            return;
        };
        match mic.finish() {
            Ok(recording) => self.upload(
                id,
                swiftsay_core::AudioClip {
                    wav: recording.bytes,
                    duration: recording.duration,
                },
                target,
                speech,
                released_at,
            ),
            Err(error) => self.error(audio_message(error), false),
        }
    }

    pub(super) fn retry_upload(&mut self) {
        let now = Instant::now();
        if self.session.phase() != Phase::Idle {
            return;
        }
        let Some(retry) = self.retry.as_ref().filter(|retry| retry.expires > now) else {
            self.error("The recording expired. Start a new dictation.", false);
            return;
        };
        if retry.available > now {
            self.view.notice = Some(format!(
                "Try again in {} seconds.",
                (retry.available - now).as_secs() + 1
            ));
            return;
        }
        let speech = match self.speech(&self.view.settings) {
            Ok(speech) => speech,
            Err(error) => {
                self.error(error, false);
                return;
            }
        };
        let retry = self.retry.take().unwrap();
        if self.session.start().is_some()
            && let Some(id) = self.session.stop()
        {
            self.upload(
                id,
                swiftsay_core::AudioClip {
                    wav: retry.wav,
                    duration: retry.duration,
                },
                None,
                speech,
                Instant::now(),
            );
        }
    }

    fn upload(
        &mut self,
        id: SessionId,
        clip: swiftsay_core::AudioClip,
        target: Option<Target>,
        speech: SpeechAdapter,
        released_at: Instant,
    ) {
        let cleanup = self.cleanup();
        let vocabulary = Arc::clone(&self.vocabulary);
        let (tx, rx) = mpsc::sync_channel(1);
        let wav = clip.wav;
        let task = self.runtime.spawn(async move {
            let result = match speech.transcribe_ref(&wav).await {
                Ok(raw) => {
                    drop(wav);
                    let cleaned = match cleanup {
                        Some(cleanup) => Cleaner::clean(&cleanup, &raw).await,
                        None => raw.clone(),
                    };
                    Ok((vocabulary.apply(&cleaned), raw))
                }
                Err(error) => Err((error, wav)),
            };
            let _ = tx.send(result);
        });
        self.view.status = Status::Processing;
        self.upload = Some(Upload {
            task,
            rx,
            target,
            duration: clip.duration,
            id,
            released_at,
        });
    }

    pub(super) fn cancel(&mut self) {
        let processing = self.session.phase() != Phase::Idle;
        self.session.cancel();
        if self.confirmation.is_some()
            && let Status::Final {
                message, confirm, ..
            } = &mut self.view.status
        {
            *confirm = false;
            *message = "Your transcript is ready. Copy it to choose where to paste.".into();
        }
        self.clear_confirmation();
        self.capture = None;
        self.retry = None;
        self.test_mic = None;
        self.view.mic_level = None;
        if let Some(upload) = self.upload.take() {
            upload.task.abort();
        }
        if processing || matches!(self.view.status, Status::Error { retry: true, .. }) {
            self.view.status = Status::Ready;
            self.view.notice = Some("Dictation cancelled.".into());
        }
    }

    pub(super) fn error(&mut self, message: impl Into<String>, retry: bool) {
        self.session.cancel();
        self.capture = None;
        self.view.status = Status::Error {
            message: message.into(),
            retry,
        };
    }

    pub(super) fn clear_confirmation(&mut self) {
        self.confirmation = None;
        self.confirm_at = None;
        self.confirm_pressed = false;
    }

    #[cfg(windows)]
    fn invalidate_changed_target(&mut self) {
        for target in [
            self.capture.as_mut().map(|capture| &mut capture.target),
            self.upload.as_mut().map(|upload| &mut upload.target),
        ]
        .into_iter()
        .flatten()
        {
            if target
                .as_ref()
                .is_some_and(|target| !swiftsay_platform::windows_target_is_current(target))
            {
                *target = None;
            }
        }
    }

    pub(super) fn tick(&mut self) -> bool {
        #[cfg(windows)]
        self.invalidate_changed_target();
        if let Some(platform) = &self.platform {
            let revision = platform.shortcut_revision();
            if revision == 0 || revision != self.last_shortcut_revision {
                self.last_shortcut_revision = revision;
                let notice = platform.shortcut_error();
                let status = platform.shortcut_status();
                let paste_status = platform.auto_paste_status();
                let paste_notice = platform.auto_paste_notice();
                let active = platform
                    .active_shortcut()
                    .map(|raw| normalize_portal_shortcut(&raw));
                let active_changed = self.view.active_shortcut != active;
                if self.view.shortcut_notice != notice
                    || self.view.shortcut_status != status
                    || self.view.auto_paste_status != paste_status
                    || self.view.auto_paste_notice != paste_notice
                    || active_changed
                {
                    self.view.shortcut_notice = notice;
                    self.view.shortcut_status = status;
                    self.view.auto_paste_status = paste_status;
                    self.view.auto_paste_notice = paste_notice;
                    self.view.active_shortcut = active.clone();
                    if active_changed
                        && status == ShortcutStatus::Active
                        && let Some(bound) = active
                        && parse_shortcut(&bound).is_ok()
                        && self.view.settings.shortcut != bound
                    {
                        self.view.settings.shortcut = bound;
                        if self.settings_readable
                            && !self.already_running
                            && let Some(store) = &self.store
                        {
                            let _ = store.save(&self.view.settings);
                        }
                    }
                    return true;
                }
            }
        }
        if self
            .confirm_at
            .is_some_and(|instant| instant <= Instant::now())
        {
            let confirmation = self.confirmation.take();
            self.clear_confirmation();
            if let (
                Some(target),
                Some(platform),
                Status::Final {
                    text,
                    message,
                    confirm,
                    ..
                },
            ) = (confirmation, &self.platform, &mut self.view.status)
            {
                *confirm = false;
                match platform.deliver(&target, text, true) {
                    Delivery::Inserted => {
                        self.view.status = Status::Ready;
                        self.view.notice = Some("Transcript sent to the confirmed field.".into());
                    }
                    Delivery::Uncertain => {
                        *message = "The paste could not be confirmed. Check the destination before pasting again.".into();
                    }
                    _ => {
                        *message = "The target or shortcut modifiers changed. Copy the transcript and paste it manually.".into();
                    }
                }
            }
            return true;
        }
        if let Some(test) = &self.test_provider {
            let result = test.try_recv();
            if !matches!(result, Err(mpsc::TryRecvError::Empty)) {
                self.test_provider = None;
                self.view.notice = Some(match result {
                    Ok(Ok(())) => "Provider connection verified. Try a short dictation to check speech model access.".into(),
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "The provider test stopped. Try again.".into(),
                });
                return true;
            }
        }
        if let Some((mic, since)) = &self.test_mic {
            if let Err(error) = mic.status() {
                self.view.notice = Some(error.to_string());
                self.test_mic = None;
                self.view.mic_level = None;
            } else if since.elapsed() >= Duration::from_secs(10) {
                self.test_mic = None;
                self.view.mic_level = None;
                self.view.notice = Some("Microphone test ended.".into());
            } else {
                self.view.mic_level = Some(mic.meter());
            }
            return true;
        }
        if let Some(capture) = &self.capture {
            match capture.mic.status() {
                Ok(CaptureStatus::LimitReached) => self.stop(),
                Ok(status) => {
                    self.view.status = Status::Listening {
                        seconds: capture.started.elapsed().as_secs(),
                        level: capture.mic.meter(),
                        near_limit: matches!(status, CaptureStatus::NearingLimit),
                    }
                }
                Err(error) => self.error(audio_message(error), false),
            }
            return true;
        }
        if let Some(upload) = &self.upload {
            let result = match upload.rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return false,
                Err(mpsc::TryRecvError::Disconnected) => Err((ServiceError::Transport, Vec::new())),
            };
            let upload = self.upload.take().unwrap();
            if self.session.complete(upload.id) {
                self.finish_upload(upload, result);
            }
            return true;
        }
        if self
            .retry
            .as_ref()
            .is_some_and(|retry| retry.expires <= Instant::now())
        {
            self.retry = None;
            if let Status::Error { retry, .. } = &mut self.view.status {
                *retry = false;
            }
            return true;
        }
        false
    }

    fn finish_upload(&mut self, upload: Upload, result: UploadResult) {
        let (text, raw) = match result {
            Ok(transcripts) => transcripts,
            Err((error, wav)) => {
                let delay = match &error {
                    ServiceError::Throttled { retry_after } => {
                        Some(retry_after.unwrap_or(Duration::from_secs(10)))
                    }
                    ServiceError::Timeout | ServiceError::Transport => Some(Duration::ZERO),
                    ServiceError::Http(code) if *code >= 500 => Some(Duration::ZERO),
                    _ => None,
                }
                .filter(|delay| *delay < RETRY_WINDOW && !wav.is_empty());
                if let Some(delay) = delay {
                    let now = Instant::now();
                    self.retry = Some(Retry {
                        expires: now + RETRY_WINDOW,
                        available: now + delay,
                        wav,
                        duration: upload.duration,
                    });
                }
                self.error(service_message(error), delay.is_some());
                return;
            }
        };
        let delivery = match (&self.platform, &upload.target) {
            (Some(platform), Some(target)) => platform.deliver(target, &text, false),
            _ => Delivery::ManualPaste,
        };
        timing(
            if delivery == Delivery::Inserted {
                "release_to_input_sent_ms"
            } else {
                "release_to_transcript_ms"
            },
            upload.released_at,
        );
        if delivery == Delivery::NeedsConfirmation {
            self.confirmation = upload.target;
        }
        let message = match delivery {
            Delivery::Inserted => "Pasted transcript at your cursor.",
            Delivery::Copied => {
                "Copied transcript to your clipboard. Press Ctrl+V to paste, or enable Auto-paste in Dictation."
            }
            Delivery::NeedsConfirmation => {
                "With the caret in the intended field, press and release the dictate shortcut again to confirm insertion. You can also copy the transcript."
            }
            Delivery::ManualPaste => {
                "Your transcript is ready. Copy it and paste where you want the text."
            }
            Delivery::Uncertain => {
                "Insertion could not be confirmed. Check the destination before pasting again."
            }
        };
        self.view.status = if matches!(delivery, Delivery::Inserted | Delivery::Copied) {
            self.view.notice = Some(message.into());
            Status::Ready
        } else {
            Status::Final {
                text: text.clone(),
                raw,
                message: message.into(),
                confirm: delivery == Delivery::NeedsConfirmation,
            }
        };
        if let Some(days) = self.view.settings.history_retention_days {
            if let Err(error) = self
                .history_db()
                .and_then(|history| history.record(&text, upload.duration, days))
            {
                self.view.notice = Some(format!(
                    "Transcript ready. History could not be saved. {error}"
                ));
            }
            self.refresh_history();
        }
    }
}
