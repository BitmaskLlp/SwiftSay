use super::*;
use crate::controller::{
    ConnectionSource, ProviderStatus,
    choices::{BUILTIN_PROVIDERS, provider_label, speech_vendor, speech_vendor_for},
};
use swiftsay_formatting::{Cleanup, CleanupVendor};
use swiftsay_providers::{SpeechConfig, SpeechVendor};
use swiftsay_storage::{CredentialStatus, Settings};

impl Worker {
    pub(super) fn refresh_provider_statuses(&mut self) {
        let mut specs: Vec<(&'static str, String)> =
            Vec::with_capacity(BUILTIN_PROVIDERS.len() + 1);
        for id in BUILTIN_PROVIDERS {
            if let Ok(vendor) = speech_vendor_for(id, None) {
                specs.push((id, vendor.origin().to_owned()));
            }
        }
        let custom_origin = self
            .view
            .settings
            .custom_endpoint
            .as_deref()
            .and_then(|endpoint| speech_vendor_for("custom", Some(endpoint)).ok())
            .map(|vendor| vendor.origin().to_owned())
            .unwrap_or_default();
        specs.push(("custom", custom_origin));

        // Probe keyring entries concurrently so startup doesn't pay N sequential secret-tool waits.
        let credentials = &self.credentials;
        let statuses: Vec<ProviderStatus> = std::thread::scope(|scope| {
            let handles: Vec<_> = specs
                .into_iter()
                .map(|(id, origin)| {
                    scope.spawn(move || {
                        let connection = if origin.is_empty() {
                            None
                        } else {
                            match credentials.status(&origin) {
                                CredentialStatus::Saved => Some(ConnectionSource::Saved),
                                CredentialStatus::Session => Some(ConnectionSource::Session),
                                CredentialStatus::Missing => None,
                            }
                        };
                        ProviderStatus {
                            id: id.into(),
                            label: provider_label(id).into(),
                            origin,
                            connection,
                        }
                    })
                })
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| handle.join().ok())
                .collect()
        });
        self.view.provider_statuses = statuses.into();
    }

    pub(super) fn connect_provider(
        &mut self,
        provider: String,
        custom_endpoint: Option<String>,
        key: String,
        persistent: bool,
    ) {
        let vendor = match speech_vendor_for(&provider, custom_endpoint.as_deref()) {
            Ok(vendor) => vendor,
            Err(error) => {
                self.view.notice = Some(error);
                return;
            }
        };
        let origin = vendor.origin().to_owned();
        let store_result = if persistent {
            self.credentials.set(&origin, &key)
        } else {
            self.credentials.set_for_session(&origin, &key)
        };
        if let Err(error) = store_result {
            self.view.notice = Some(format!(
                "{error} You can use the key for this session instead."
            ));
            return;
        }

        let current_default_connected = self
            .view
            .provider_statuses
            .iter()
            .find(|status| status.id == self.view.settings.provider)
            .is_some_and(|status| status.connection.is_some());

        let mut settings = self.view.settings.clone();
        let mut settings_changed = false;
        if provider == "custom" && settings.custom_endpoint != custom_endpoint {
            settings.custom_endpoint = custom_endpoint;
            settings_changed = true;
        }
        let became_default = !current_default_connected && settings.provider != provider;
        if became_default {
            apply_provider_switch(&mut settings, &provider, &vendor);
            settings_changed = true;
        }
        if !settings.setup_complete {
            settings.setup_complete = true;
            settings_changed = true;
        }
        let mut save_warning = None;
        if settings_changed {
            if self.settings_readable
                && !self.already_running
                && let Some(store) = &self.store
                && let Err(error) = store.save(&settings)
            {
                save_warning = Some(error.to_string());
            }
            self.view.settings = settings;
        }

        self.refresh_provider_statuses();
        let label = provider_label(&provider);
        let mut notice = match (persistent, became_default) {
            (true, true) => format!("Connected {label} and set it as your default provider."),
            (true, false) => format!("Connected {label} and saved the key in your system keyring."),
            (false, true) => {
                format!("Connected {label} for this session and set it as your default provider.")
            }
            (false, false) => format!("Connected {label} for this session."),
        };
        if let Some(warning) = save_warning {
            notice.push_str(&format!(" Preferences could not be saved: {warning}"));
        }
        self.view.notice = Some(notice);
    }

    pub(super) fn set_default_provider(&mut self, provider: String) {
        if !self.settings_readable {
            self.view.notice = Some(
                "Preferences could not be loaded. Reset preferences in Dictation to start again."
                    .into(),
            );
            return;
        }
        if self.already_running || self.session.phase() != Phase::Idle {
            self.view.notice = Some("Finish or cancel dictation before changing settings.".into());
            return;
        }
        let vendor =
            match speech_vendor_for(&provider, self.view.settings.custom_endpoint.as_deref()) {
                Ok(vendor) => vendor,
                Err(error) => {
                    self.view.notice = Some(error);
                    return;
                }
            };
        let mut settings = self.view.settings.clone();
        apply_provider_switch(&mut settings, &provider, &vendor);
        let Some(store) = &self.store else {
            self.view.notice = Some("The settings folder is unavailable.".into());
            return;
        };
        if let Err(error) = store.save(&settings) {
            self.view.notice = Some(error.to_string());
            return;
        }
        self.view.settings = settings;
        self.retry = None;
        self.view.notice = Some(format!(
            "Default provider set to {}.",
            provider_label(&provider)
        ));
    }

    pub(super) fn speech(&self, settings: &Settings) -> Result<SpeechAdapter, String> {
        let vendor = speech_vendor(settings)?;
        let key = self
            .credentials
            .get(vendor.origin())
            .map_err(|err| err.to_string())?
            .ok_or_else(|| {
                format!(
                    "Add a {} API key in Providers before recording.",
                    provider_label(&settings.provider)
                )
            })?;
        let mut config = SpeechConfig::new(vendor, key);
        config.model = settings.model.clone();
        config.language = settings.language.clone();
        config.keyterms = settings.keyterms.clone();
        SpeechAdapter::new(config).map_err(|err| err.to_string())
    }

    pub(super) fn test_provider(&mut self, settings: Settings) {
        if self.session.phase() != Phase::Idle || self.test_provider.is_some() {
            return;
        }
        let speech = match self.speech(&settings) {
            Ok(speech) => speech,
            Err(error) => {
                self.view.notice = Some(error);
                return;
            }
        };
        let (tx, rx) = mpsc::sync_channel(1);
        self.runtime.spawn(async move {
            let _ = tx.send(speech.test_credentials().await);
        });
        self.view.notice = Some("Checking your provider connection…".into());
        self.test_provider = Some(rx);
    }

    pub(super) fn cleanup(&self) -> Option<Cleanup> {
        let settings = &self.view.settings;
        if !settings.cleanup_enabled {
            return None;
        }
        let (vendor, origin) = if settings.cleanup_vendor == "xai" {
            (CleanupVendor::Xai, "https://api.x.ai")
        } else {
            (CleanupVendor::Groq, "https://api.groq.com")
        };
        let model = settings.cleanup_model.clone()?;
        let key = self.credentials.get(origin).ok().flatten()?;
        Cleanup::new(vendor, model, key).ok()
    }
}

fn apply_provider_switch(settings: &mut Settings, provider: &str, vendor: &SpeechVendor) {
    settings.provider = provider.to_owned();
    let models = vendor.models();
    if !models.is_empty()
        && settings
            .model
            .as_deref()
            .is_some_and(|model| !models.contains(&model))
    {
        settings.model = None;
    }
    let effective_model = settings
        .model
        .as_deref()
        .or_else(|| vendor.default_model())
        .unwrap_or_default();
    let supports_keyterms = matches!(vendor, SpeechVendor::Xai | SpeechVendor::Deepgram)
        || (*vendor == SpeechVendor::OpenAi && effective_model == "gpt-transcribe");
    if !supports_keyterms {
        settings.keyterms.clear();
    }
    if let Some(language) = settings.language.clone() {
        let supports_bcp47 = matches!(vendor, SpeechVendor::Deepgram | SpeechVendor::Custom { .. })
            || (*vendor == SpeechVendor::OpenAi && effective_model == "gpt-transcribe");
        if !supports_bcp47 {
            let base = language
                .split('-')
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let valid_len = if *vendor == SpeechVendor::Xai {
                2..=3
            } else {
                2..=2
            };
            if valid_len.contains(&base.len()) && base.bytes().all(|b| b.is_ascii_lowercase()) {
                settings.language = Some(base);
            } else {
                settings.language = None;
            }
        }
    }
}
