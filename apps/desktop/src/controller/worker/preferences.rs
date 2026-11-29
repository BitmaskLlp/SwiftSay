use super::*;
use crate::controller::{
    SettingsGroup, ThemePreference,
    choices::{format_shortcut, speech_vendor},
    feedback::audio_message,
};
use swiftsay_platform::Backend;
use swiftsay_storage::Settings;

impl Worker {
    pub(super) fn refresh(&mut self) {
        match Microphone::devices() {
            Ok(devices) => self.view.devices = devices.into(),
            Err(error) => self.view.notice = Some(audio_message(error)),
        }
        self.refresh_provider_statuses();
        self.refresh_history();
    }

    pub(super) fn refresh_history(&mut self) {
        self.view.history = Arc::from([]);
        if let Some(days) = self.view.settings.history_retention_days {
            match self.history_db().and_then(|history| history.list(days)) {
                Ok(entries) => self.view.history = entries.into(),
                Err(error) => self.view.notice = Some(error.to_string()),
            }
        }
    }

    pub(super) fn reset_settings(&mut self) {
        if self.already_running || self.session.phase() != Phase::Idle {
            self.view.notice = Some(
                "Finish dictation in the active SwiftSay window before resetting preferences."
                    .into(),
            );
            return;
        }
        let Some(store) = &self.store else {
            self.view.notice = Some("The settings folder is unavailable.".into());
            return;
        };
        match store.reset() {
            Ok(settings) => {
                if settings.shortcut != self.view.settings.shortcut
                    && let Some(platform) = &self.platform
                    && let Ok(shortcut) = parse_shortcut(&settings.shortcut)
                    && let Err(error) = platform.rebind(shortcut)
                {
                    self.view.shortcut_notice = Some(error.to_string());
                }
                self.settings_readable = true;
                if let Some(platform) = &self.platform {
                    platform.set_toggle_mode(settings.toggle);
                }
                self.view.settings = settings;
                self.rebuild_vocabulary();
                self.view.settings_resets = self.view.settings_resets.wrapping_add(1);
                self.view.notice = Some(
                    "Preferences reset. Reopen SwiftSay if your old shortcut is still active."
                        .into(),
                );
                self.retry = None;
                self.clear_confirmation();
                self.refresh_provider_statuses();
                self.refresh_history();
            }
            Err(error) => self.view.notice = Some(error.to_string()),
        }
    }

    pub(super) fn set_theme(&mut self, theme: ThemePreference) {
        let setting = theme.setting();
        if self.view.settings.theme == setting {
            return;
        }
        self.view.settings.theme = setting;
        let store = self
            .store
            .as_ref()
            .filter(|_| self.settings_readable && !self.already_running);
        self.view.notice = match store.map(|store| store.save(&self.view.settings)) {
            Some(Ok(())) => None,
            Some(Err(error)) => Some(format!("Theme applied for this session. {error}")),
            None => Some("Theme applied for this session. Preferences are unavailable.".into()),
        };
    }

    pub(super) fn set_shortcut(&mut self, raw: String) {
        if !self.settings_readable {
            self.view.notice = Some(
                "Preferences could not be loaded. Reset preferences in Dictation to start again."
                    .into(),
            );
            return;
        }
        if self.already_running || self.session.phase() != Phase::Idle {
            self.view.notice =
                Some("Finish or cancel dictation before changing the shortcut.".into());
            return;
        }
        let parsed = match parse_shortcut(&raw) {
            Ok(shortcut) => shortcut,
            Err(error) => {
                self.view.notice = Some(error);
                return;
            }
        };
        let formatted = format_shortcut(&parsed);
        let Some(store) = &self.store else {
            self.view.notice = Some("The settings folder is unavailable.".into());
            return;
        };
        let old_shortcut = self.view.settings.shortcut.clone();
        let rebind = old_shortcut != formatted
            || self.view.active_shortcut.as_deref() != Some(formatted.as_str());
        let wayland_needs_approval = self.view.backend == Some(Backend::Wayland)
            && self.view.shortcut_status == ShortcutStatus::NeedsApproval;
        let wayland_matches_active = self.view.backend == Some(Backend::Wayland)
            && self.view.active_shortcut.as_deref() == Some(formatted.as_str());
        if rebind
            && let Some(platform) = &self.platform
            && let Err(error) = platform.rebind(parsed)
        {
            self.view.notice = Some(error.to_string());
            return;
        }
        let mut settings = self.view.settings.clone();
        settings.shortcut = formatted.clone();
        if let Err(error) = store.save(&settings) {
            if rebind
                && let Some(platform) = &self.platform
                && let Ok(previous) = parse_shortcut(&old_shortcut)
                && let Err(rebind_error) = platform.rebind(previous)
            {
                self.view.shortcut_notice = Some(rebind_error.to_string());
            }
            self.view.notice = Some(error.to_string());
            return;
        }
        self.view.settings = settings;
        self.view.notice = Some(if wayland_needs_approval {
            format!(
                "Preferred shortcut set to {formatted}. Click Enable global shortcut when you’re ready to approve it in your desktop."
            )
        } else if wayland_matches_active {
            format!("Kept active desktop shortcut {formatted}.")
        } else if self.view.backend == Some(Backend::Wayland) {
            format!(
                "Opened your desktop’s Global Shortcuts dialog. Replace the existing binding with {formatted} to switch hotkeys."
            )
        } else {
            format!("Shortcut updated to {formatted}.")
        });
    }

    pub(super) fn save(&mut self, draft: Settings, group: SettingsGroup) {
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
        let mut settings = self.view.settings.clone();
        match group {
            SettingsGroup::Dictation => {
                settings.device = draft.device;
                settings.toggle = draft.toggle;
                settings.setup_complete = draft.setup_complete;
            }
            SettingsGroup::Providers => {
                settings.provider = draft.provider;
                settings.model = draft.model;
                settings.language = draft.language;
                settings.keyterms = draft.keyterms;
                settings.custom_endpoint = draft.custom_endpoint;
                if let Err(error) = speech_vendor(&settings) {
                    self.view.notice = Some(error);
                    return;
                }
            }
            SettingsGroup::Cleanup => {
                settings.cleanup_enabled = draft.cleanup_enabled;
                settings.cleanup_vendor = draft.cleanup_vendor;
                settings.cleanup_model = draft.cleanup_model;
                if settings.cleanup_enabled && settings.cleanup_model.is_none() {
                    self.view.notice =
                        Some("Enter an optional cleanup model or turn cleanup off.".into());
                    return;
                }
            }
            SettingsGroup::Vocabulary => {
                settings.dictionary = draft.dictionary;
                settings.snippets = draft.snippets;
            }
            SettingsGroup::History => {
                settings.history_retention_days = draft.history_retention_days
            }
        }
        let Some(store) = &self.store else {
            self.view.notice = Some("The settings folder is unavailable.".into());
            return;
        };
        if let Err(error) = store.save(&settings) {
            self.view.notice = Some(error.to_string());
            return;
        }
        let endpoint_changed = self.view.settings.custom_endpoint != settings.custom_endpoint;
        let toggle_changed = self.view.settings.toggle != settings.toggle;
        self.view.settings = settings;
        if toggle_changed && let Some(platform) = &self.platform {
            platform.set_toggle_mode(self.view.settings.toggle);
        }
        self.retry = None;
        self.view.notice = Some("Settings saved.".into());
        match group {
            SettingsGroup::Providers if endpoint_changed => self.refresh_provider_statuses(),
            SettingsGroup::Vocabulary => self.rebuild_vocabulary(),
            SettingsGroup::History => self.refresh_history(),
            _ => {}
        }
    }
}
