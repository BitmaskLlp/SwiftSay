use gpui_component::input::Input;
use swiftsay_platform::{AutoPasteStatus, Backend, ShortcutStatus};

use super::*;
use crate::controller::{
    provider_label, shortcut_can_leak_text_on_hold, shortcut_keycaps, speech_vendor_for,
};

const SHORTCUT_PRESETS: [&str; 4] = ["Ctrl+Shift+Space", "Ctrl+Alt+Space", "Ctrl+Space", "F8"];

pub(super) fn waveform(cx: &App, level: f32, height: f32) -> gpui::Div {
    const PROFILE: [f32; 13] = [
        0.24, 0.48, 0.32, 0.66, 0.50, 0.87, 1.0, 0.58, 0.78, 0.45, 0.63, 0.31, 0.20,
    ];
    div()
        .flex()
        .items_center()
        .gap(px(3.))
        .h(px(height))
        .children(PROFILE.into_iter().map(|bar| {
            div()
                .w(px(3.))
                .h(px(2. + (height - 2.) * bar * level.clamp(0., 1.)))
                .rounded_full()
                .bg(color(cx, ACCENT))
        }))
}

fn keycap(cx: &App, label: impl Into<SharedString>, highlighted: bool) -> gpui::Div {
    let (bg, border, text) = if highlighted {
        (color(cx, TINT), color(cx, ACCENT), color(cx, ACCENT))
    } else {
        (color(cx, SURFACE), color(cx, LINE), color(cx, INK))
    };
    div()
        .px(px(8.))
        .py(px(3.))
        .rounded_md()
        .bg(bg)
        .border_1()
        .border_color(border)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(text)
        .child(label.into())
}

fn keycap_chord(cx: &App, keys: &[String], highlighted: bool) -> gpui::Div {
    let mut el = div().flex().items_center().gap_1().flex_wrap();
    for (index, key) in keys.iter().enumerate() {
        if index > 0 {
            el = el.child(div().text_xs().text_color(color(cx, MUTED)).child("+"));
        }
        el = el.child(keycap(cx, key.clone(), highlighted));
    }
    el
}

impl Desktop {
    fn active_shortcut_label(&self) -> String {
        self.snapshot
            .active_shortcut
            .as_deref()
            .unwrap_or(self.snapshot.settings.shortcut.as_str())
            .to_owned()
    }

    fn default_provider_connected(&self) -> bool {
        self.snapshot
            .provider_statuses
            .iter()
            .find(|status| status.id == self.snapshot.settings.provider)
            .is_some_and(|status| status.connection.is_some())
    }

    fn has_any_connected_provider(&self) -> bool {
        self.snapshot
            .provider_statuses
            .iter()
            .any(|status| status.connection.is_some())
    }

    fn selected_microphone_label(&self) -> String {
        match self.snapshot.settings.device.as_deref() {
            None => "System default".into(),
            Some(id) => self
                .snapshot
                .devices
                .iter()
                .find(|device| device.id == id)
                .map(|device| device.name.clone())
                .unwrap_or_else(|| "System default".into()),
        }
    }

    fn default_provider_summary(&self) -> String {
        let settings = &self.snapshot.settings;
        let label = provider_label(&settings.provider);
        let model = settings
            .model
            .clone()
            .or_else(|| {
                speech_vendor_for(&settings.provider, settings.custom_endpoint.as_deref())
                    .ok()
                    .and_then(|vendor| vendor.default_model().map(str::to_owned))
            })
            .unwrap_or_default();
        if model.is_empty() {
            label.into()
        } else {
            format!("{label} · {model}")
        }
    }

    pub(super) fn dictation(&self, cx: &Context<Self>) -> gpui::Div {
        let settings = &self.snapshot.settings;
        let display_shortcut = self.active_shortcut_label();
        let manual = settings.toggle;
        let default_connected = self.default_provider_connected();
        let has_any_connected = self.has_any_connected_provider();
        let is_ready = matches!(self.snapshot.status, Status::Ready);

        let subtitle = if !default_connected {
            "Connect a speech provider to start dictating anywhere on your desktop.".to_owned()
        } else if manual {
            format!("Press {display_shortcut} to start dictating, then press it again to finish.")
        } else {
            format!("Hold {display_shortcut} while you speak and release when you’re done.")
        };

        let header = div()
            .flex()
            .items_end()
            .justify_between()
            .gap_3()
            .flex_wrap()
            .child(
                column()
                    .gap_1()
                    .child(heading("Dictation"))
                    .child(small(cx, subtitle)),
            )
            .when(is_ready && default_connected, |el| {
                el.child(action(
                    "header-record",
                    "Start recording",
                    true,
                    cx,
                    |this, _, cx| this.command(Command::Start, cx),
                ))
            })
            .when(is_ready && !default_connected, |el| {
                el.child(action(
                    "header-connect-provider",
                    if has_any_connected {
                        "Choose default provider"
                    } else {
                        "Connect a provider"
                    },
                    true,
                    cx,
                    move |this, _, cx| {
                        this.stop_shortcut_capture(cx);
                        this.page = Page::Providers;
                        this.adding_provider = !has_any_connected;
                        this.editing_provider = None;
                        cx.notify();
                    },
                ))
            });

        let practice = card(cx)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Practice field"),
                    )
                    .child(small(cx, "Test dictation right here")),
            )
            .child(Input::new(&self.sample))
            .child(small(
                cx,
                "Try a short sentence here or in any other app. If auto-insertion isn’t available on your desktop, copy the transcript and paste it.",
            ));

        let reset_footer = div()
            .pt_1()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .flex_wrap()
            .when(self.confirm_reset, |el| {
                el.child(small(
                    cx,
                    "Reset microphone, shortcut, provider selection, vocabulary, and history? Saved API keys stay in your keyring.",
                ))
                .child(
                    row()
                        .child(action(
                            "reset",
                            "Reset preferences",
                            true,
                            cx,
                            |this, _, cx| {
                                this.confirm_reset = false;
                                this.stop_shortcut_capture(cx);
                                this.command(Command::ResetSettings, cx);
                            },
                        ))
                        .child(action(
                            "keep-preferences",
                            "Cancel",
                            false,
                            cx,
                            |this, _, cx| {
                                this.confirm_reset = false;
                                cx.notify();
                            },
                        )),
                )
            })
            .when(!self.confirm_reset, |el| {
                el.child(small(cx, "Need a fresh start? API keys and saved history are kept."))
                    .child(action(
                        "confirm-reset",
                        "Reset preferences",
                        false,
                        cx,
                        |this, _, cx| {
                            this.confirm_reset = true;
                            cx.notify();
                        },
                    ))
            });

        column()
            .gap_4()
            .child(header)
            .child(self.status_card(cx))
            .child(self.shortcut_card(cx))
            .child(self.microphone_card(cx))
            .child(practice)
            .child(reset_footer)
    }

    fn shortcut_card(&self, cx: &Context<Self>) -> gpui::Div {
        let settings = &self.snapshot.settings;
        let display_shortcut = self.active_shortcut_label();
        let wayland = self.snapshot.backend == Some(Backend::Wayland);
        let status = self.snapshot.shortcut_status;
        let default_shortcut = Settings::default().shortcut;
        let is_default = settings.shortcut.eq_ignore_ascii_case(&default_shortcut);
        let keys = shortcut_keycaps(&display_shortcut);
        let switching_wayland = wayland
            && status == ShortcutStatus::PendingConfirmation
            && self
                .snapshot
                .active_shortcut
                .as_deref()
                .is_some_and(|active| !active.eq_ignore_ascii_case(&settings.shortcut));

        let badge = if self.capturing_shortcut {
            pill_badge(cx, "● Listening for keys", true)
        } else {
            match status {
                ShortcutStatus::Active => pill_badge(cx, "● Active", false),
                ShortcutStatus::NeedsApproval => div()
                    .px_2()
                    .py(px(2.))
                    .rounded_full()
                    .bg(color(cx, BACKGROUND))
                    .border_1()
                    .border_color(color(cx, LINE))
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(color(cx, MUTED))
                    .child("Not enabled yet"),
                ShortcutStatus::PendingConfirmation => {
                    pill_badge(cx, "● Waiting for desktop…", false)
                }
                ShortcutStatus::Unavailable => div()
                    .px_2()
                    .py(px(2.))
                    .rounded_full()
                    .bg(color(cx, BACKGROUND))
                    .border_1()
                    .border_color(color(cx, ERROR))
                    .text_xs()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(color(cx, ERROR))
                    .child("Unavailable"),
            }
        };

        let mut held = Vec::new();
        if self.held_modifiers.control {
            held.push("Ctrl".to_owned());
        }
        if self.held_modifiers.alt {
            held.push("Alt".to_owned());
        }
        if self.held_modifiers.shift {
            held.push("Shift".to_owned());
        }
        if self.held_modifiers.platform {
            held.push("Super".to_owned());
        }

        let recorder_inner = if self.capturing_shortcut {
            if held.is_empty() {
                row()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(color(cx, ACCENT))
                            .child("Press your new shortcut…"),
                    )
                    .child(small(cx, "Esc to cancel"))
            } else {
                let mut preview = held;
                preview.push("…".to_owned());
                row()
                    .gap_2()
                    .child(keycap_chord(cx, &preview, true))
                    .child(small(cx, "Press a key · Esc to cancel"))
            }
        } else {
            row()
                .gap_3()
                .child(keycap_chord(cx, &keys, false))
                .child(small(
                    cx,
                    if status == ShortcutStatus::NeedsApproval {
                        "Preferred · Click to change"
                    } else {
                        "Click to change"
                    },
                ))
        };

        let recorder_box = div()
            .id("shortcut-recorder")
            .flex_1()
            .min_w(px(220.))
            .px_4()
            .py_3()
            .rounded_xl()
            .cursor_pointer()
            .bg(if self.capturing_shortcut {
                color(cx, TINT)
            } else {
                color(cx, BACKGROUND)
            })
            .when(self.capturing_shortcut, |el| {
                el.border_2().border_color(color(cx, ACCENT))
            })
            .when(!self.capturing_shortcut, |el| {
                el.border_1().border_color(color(cx, LINE))
            })
            .on_click(cx.listener(|this, _, window, cx| {
                if this.capturing_shortcut {
                    this.stop_shortcut_capture(cx);
                } else {
                    this.start_shortcut_capture(window, cx);
                }
            }))
            .child(recorder_inner);

        let recorder_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .flex_wrap()
            .child(recorder_box)
            .child(
                row()
                    .child(action(
                        "capture-shortcut",
                        if self.capturing_shortcut {
                            "Cancel"
                        } else {
                            "Record"
                        },
                        self.capturing_shortcut,
                        cx,
                        |this, window, cx| {
                            if this.capturing_shortcut {
                                this.stop_shortcut_capture(cx);
                            } else {
                                this.start_shortcut_capture(window, cx);
                            }
                        },
                    ))
                    .when(wayland && status != ShortcutStatus::NeedsApproval, |el| {
                        el.child(action(
                            "system-shortcut",
                            "System dialog…",
                            false,
                            cx,
                            |this, _, cx| {
                                this.stop_shortcut_capture(cx);
                                this.command(Command::ConfigureShortcut, cx);
                            },
                        ))
                    })
                    .when(!is_default, |el| {
                        el.child(action(
                            "reset-shortcut",
                            "Reset",
                            false,
                            cx,
                            |this, _, cx| {
                                this.apply_shortcut(Settings::default().shortcut, cx);
                            },
                        ))
                    }),
            );

        let presets = row().child(small(cx, "Quick picks")).children(
            SHORTCUT_PRESETS
                .into_iter()
                .enumerate()
                .map(|(index, preset)| {
                    let selected = settings.shortcut.eq_ignore_ascii_case(preset);
                    action(
                        ("preset-shortcut", index),
                        preset,
                        selected,
                        cx,
                        move |this, _, cx| {
                            this.apply_shortcut(preset.to_owned(), cx);
                        },
                    )
                }),
        );

        let wayland_callout = if wayland && status == ShortcutStatus::NeedsApproval {
            let preferred = settings.shortcut.clone();
            let detail = self.snapshot.shortcut_notice.clone().unwrap_or_else(|| {
                format!(
                    "To trigger dictation with {preferred} from other apps (like Text Editor or your browser), enable global shortcuts in your desktop’s Global Shortcuts dialog."
                )
            });
            Some(
                div()
                    .p_4()
                    .rounded_xl()
                    .bg(color(cx, TINT))
                    .border_1()
                    .border_color(color(cx, ACCENT))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        column()
                            .gap_1()
                            .flex_1()
                            .min_w(px(240.))
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Enable global shortcut in your desktop"),
                            )
                            .child(small(cx, detail)),
                    )
                    .child(action(
                        "enable-global-shortcut",
                        "Enable global shortcut",
                        true,
                        cx,
                        |this, _, cx| {
                            this.stop_shortcut_capture(cx);
                            this.command(Command::ConfigureShortcut, cx);
                        },
                    )),
            )
        } else if wayland && switching_wayland {
            let active_now = self.snapshot.active_shortcut.clone().unwrap_or_default();
            let keep_active = active_now.clone();
            let target = settings.shortcut.clone();
            let detail = self.snapshot.shortcut_notice.clone().unwrap_or_else(|| {
                format!(
                    "In your desktop’s Global Shortcuts dialog, replace {active_now} with {target}. Updating it there automatically removes the old hotkey."
                )
            });
            Some(
                div()
                    .p_4()
                    .rounded_xl()
                    .bg(color(cx, TINT))
                    .border_1()
                    .border_color(color(cx, ACCENT))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        column()
                            .gap_1()
                            .flex_1()
                            .min_w(px(240.))
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(format!("Switch hotkey: {active_now} → {target}")),
                            )
                            .child(small(cx, detail)),
                    )
                    .child(
                        row()
                            .child(action(
                                "open-switch-dialog",
                                "Open desktop dialog…",
                                true,
                                cx,
                                |this, _, cx| {
                                    this.stop_shortcut_capture(cx);
                                    this.command(Command::ConfigureShortcut, cx);
                                },
                            ))
                            .child(action(
                                "keep-old-shortcut",
                                format!("Keep {active_now}"),
                                false,
                                cx,
                                move |this, _, cx| {
                                    this.apply_shortcut(keep_active.clone(), cx);
                                },
                            )),
                    ),
            )
        } else {
            self.snapshot.shortcut_notice.as_ref().map(|notice| {
                div()
                    .p_3()
                    .rounded_lg()
                    .bg(color(cx, TINT))
                    .border_1()
                    .border_color(color(cx, LINE))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(div().text_sm().flex_1().child(notice.clone()))
                    .when(wayland, |el| {
                        el.child(action(
                            "retry-system-shortcut",
                            "Open desktop dialog…",
                            false,
                            cx,
                            |this, _, cx| {
                                this.stop_shortcut_capture(cx);
                                this.command(Command::ConfigureShortcut, cx);
                            },
                        ))
                    })
            })
        };

        let mode_card = |id: &'static str,
                         title: &'static str,
                         description: &'static str,
                         selected: bool,
                         toggle_value: bool| {
            div()
                .id(id)
                .flex_1()
                .min_w(px(230.))
                .p_4()
                .rounded_xl()
                .cursor_pointer()
                .bg(if selected {
                    color(cx, TINT)
                } else {
                    color(cx, BACKGROUND)
                })
                .when(selected, |el| el.border_2().border_color(color(cx, ACCENT)))
                .when(!selected, |el| el.border_1().border_color(color(cx, LINE)))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.stop_shortcut_capture(cx);
                    if this.snapshot.settings.toggle != toggle_value {
                        let mut updated = this.snapshot.settings.clone();
                        updated.toggle = toggle_value;
                        this.command(Command::Save(updated, SettingsGroup::Dictation), cx);
                    }
                }))
                .child(
                    column()
                        .gap_1()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(title))
                                .when(selected, |el| el.child(pill_badge(cx, "Active", true))),
                        )
                        .child(small(cx, description)),
                )
        };

        let modes = div()
            .flex()
            .gap_3()
            .flex_wrap()
            .child(mode_card(
                "mode-hold",
                "Hold to dictate",
                "Hold the shortcut while speaking; release to transcribe.",
                !settings.toggle,
                false,
            ))
            .child(mode_card(
                "mode-toggle",
                "Press to toggle",
                "Press once to start listening; press again to finish.",
                settings.toggle,
                true,
            ));

        let hold_repeat_warning = (wayland
            && !settings.toggle
            && shortcut_can_leak_text_on_hold(&display_shortcut))
        .then(|| {
            let current = display_shortcut.clone();
            div()
                .p_3()
                .rounded_lg()
                .bg(color(cx, TINT))
                .border_1()
                .border_color(color(cx, LINE))
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .flex_wrap()
                .child(
                    column()
                        .gap_1()
                        .flex_1()
                        .min_w(px(240.))
                        .child(
                            div()
                                .text_sm()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(format!(
                                    "Holding {current} on Wayland can type extra spaces/characters"
                                )),
                        )
                        .child(small(
                            cx,
                            "When a modifier lifts slightly before a typing key like Space, your desktop repeats that key into the active editor. Use a non-typing key like F8 for Hold to dictate, or switch to Press to toggle.",
                        )),
                )
                .child(
                    row()
                        .child(action(
                            "hold-use-f8",
                            "Use F8",
                            true,
                            cx,
                            |this, _, cx| {
                                this.apply_shortcut("F8".to_owned(), cx);
                            },
                        ))
                        .child(action(
                            "hold-switch-toggle",
                            "Switch to Press to toggle",
                            false,
                            cx,
                            |this, _, cx| {
                                this.stop_shortcut_capture(cx);
                                let mut updated = this.snapshot.settings.clone();
                                updated.toggle = true;
                                this.command(
                                    Command::Save(updated, SettingsGroup::Dictation),
                                    cx,
                                );
                            },
                        )),
                )
        });

        let footer_hint = if wayland {
            "On Wayland, switching hotkeys opens your desktop’s Global Shortcuts dialog so the old hotkey is cleanly replaced."
        } else {
            "Keep SwiftSay running to dictate into any application."
        };

        let auto_paste_callout = if wayland {
            match self.snapshot.auto_paste_status {
                AutoPasteStatus::NeedsApproval | AutoPasteStatus::PendingConfirmation => {
                    let pending =
                        self.snapshot.auto_paste_status == AutoPasteStatus::PendingConfirmation;
                    let detail = self.snapshot.auto_paste_notice.clone().unwrap_or_else(|| {
                        "Allow SwiftSay to paste transcribed text directly at your cursor in any app (one-time Fedora keyboard permission)."
                            .into()
                    });
                    Some(
                        div()
                            .p_4()
                            .rounded_xl()
                            .bg(color(cx, TINT))
                            .border_1()
                            .border_color(color(cx, ACCENT))
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                column()
                                    .gap_1()
                                    .flex_1()
                                    .min_w(px(240.))
                                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(
                                        if pending {
                                            "Waiting for Fedora auto-paste approval…"
                                        } else {
                                            "Enable auto-paste at your cursor"
                                        },
                                    ))
                                    .child(small(cx, detail)),
                            )
                            .child(action(
                                "enable-auto-paste",
                                if pending {
                                    "Open permission dialog…"
                                } else {
                                    "Enable auto-paste"
                                },
                                true,
                                cx,
                                |this, _, cx| {
                                    this.stop_shortcut_capture(cx);
                                    this.command(Command::EnableAutoPaste, cx);
                                },
                            )),
                    )
                }
                AutoPasteStatus::Active | AutoPasteStatus::Unavailable => None,
            }
        } else {
            None
        };

        card(cx)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        column()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Dictation shortcut"),
                            )
                            .child(small(
                                cx,
                                "Choose a hotkey and how you want to trigger dictation.",
                            )),
                    )
                    .child(badge),
            )
            .when_some(wayland_callout, |el, callout| el.child(callout))
            .when_some(auto_paste_callout, |el, callout| el.child(callout))
            .child(recorder_row)
            .when_some(self.shortcut_capture_error.as_ref(), |el, error| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(color(cx, ERROR))
                        .child(error.clone()),
                )
            })
            .child(presets)
            .child(
                div()
                    .border_t_1()
                    .border_color(color(cx, LINE))
                    .pt_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(small(cx, "Activation mode"))
                    .child(modes)
                    .when_some(hold_repeat_warning, |el, warning| el.child(warning)),
            )
            .child(small(cx, footer_hint))
    }

    fn microphone_card(&self, cx: &Context<Self>) -> gpui::Div {
        let selected_device = self.snapshot.settings.device.as_deref();
        card(cx)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        column()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Microphone"),
                            )
                            .child(small(cx, self.selected_microphone_label())),
                    )
                    .child(
                        row()
                            .child(action(
                                "meter",
                                if self.snapshot.mic_level.is_some() {
                                    "Stop test"
                                } else {
                                    "Test mic"
                                },
                                self.snapshot.mic_level.is_some(),
                                cx,
                                |this, _, cx| this.command(Command::TestMic, cx),
                            ))
                            .child(action(
                                "refresh-mics",
                                "Refresh",
                                false,
                                cx,
                                |this, _, cx| this.command(Command::Refresh, cx),
                            )),
                    ),
            )
            .when_some(self.snapshot.mic_level, |el, level| {
                el.child(
                    div()
                        .px_4()
                        .py_3()
                        .rounded_lg()
                        .bg(color(cx, TINT))
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(waveform(cx, level.sqrt().max(0.08), 22.))
                        .child(small(
                            cx,
                            if level < 0.003 {
                                "Waiting for sound…"
                            } else {
                                "Sound detected"
                            },
                        )),
                )
            })
            .child(
                row()
                    .child(action(
                        "default-device",
                        "System default",
                        selected_device.is_none(),
                        cx,
                        |this, _, cx| {
                            let mut updated = this.snapshot.settings.clone();
                            updated.device = None;
                            this.command(Command::Save(updated, SettingsGroup::Dictation), cx);
                        },
                    ))
                    .children(
                        self.snapshot
                            .devices
                            .iter()
                            .enumerate()
                            .map(|(index, device)| {
                                let id = device.id.clone();
                                action(
                                    ("device", index),
                                    device.name.clone(),
                                    selected_device == Some(id.as_str()),
                                    cx,
                                    move |this, _, cx| {
                                        let mut updated = this.snapshot.settings.clone();
                                        updated.device = Some(id.clone());
                                        this.command(
                                            Command::Save(updated, SettingsGroup::Dictation),
                                            cx,
                                        );
                                    },
                                )
                            }),
                    ),
            )
    }

    pub(super) fn status_card(&self, cx: &Context<Self>) -> gpui::Div {
        let recipient = if self.snapshot.settings.provider == "custom" {
            self.snapshot
                .settings
                .custom_endpoint
                .clone()
                .unwrap_or_else(|| "your custom provider".into())
        } else {
            provider_label(&self.snapshot.settings.provider).into()
        };
        let cleanup_recipient = if self.snapshot.settings.cleanup_enabled {
            let vendor = provider_label(&self.snapshot.settings.cleanup_vendor);
            format!(" Cleanup runs on {vendor}.")
        } else {
            String::new()
        };
        let default_connected = self.default_provider_connected();
        let has_any_connected = self.has_any_connected_provider();

        match &self.snapshot.status {
            Status::Ready if !default_connected => {
                let mic_ready = !self.snapshot.devices.is_empty();
                let shortcut_ready = self.snapshot.shortcut_status == ShortcutStatus::Active;
                column()
                    .gap_4()
                    .p_5()
                    .rounded_xl()
                    .bg(color(cx, TINT))
                    .border_1()
                    .border_color(color(cx, LINE))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                column()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(if has_any_connected {
                                                "Select a default speech provider"
                                            } else {
                                                "Connect a provider to start dictating"
                                            }),
                                    )
                                    .child(small(
                                        cx,
                                        if has_any_connected {
                                            "Your current default provider isn’t connected. Pick one of your connected providers in Providers."
                                        } else {
                                            "Add an API key for Groq, OpenAI, Deepgram, xAI, or a custom endpoint. Keys stay encrypted in your keyring."
                                        },
                                    )),
                            )
                            .child(action(
                                "setup-providers",
                                if has_any_connected {
                                    "Open Providers"
                                } else {
                                    "Connect a provider"
                                },
                                true,
                                cx,
                                move |this, _, cx| {
                                    this.stop_shortcut_capture(cx);
                                    this.page = Page::Providers;
                                    this.adding_provider = !has_any_connected;
                                    this.editing_provider = None;
                                    cx.notify();
                                },
                            )),
                    )
                    .child(
                        row()
                            .child(pill_badge(cx, "○ Provider needed", false))
                            .child(pill_badge(
                                cx,
                                if mic_ready {
                                    "● Microphone ready"
                                } else {
                                    "○ No microphone"
                                },
                                false,
                            ))
                            .child(pill_badge(
                                cx,
                                if shortcut_ready {
                                    format!("● Shortcut: {}", self.active_shortcut_label())
                                } else {
                                    "○ Global shortcut not enabled".to_owned()
                                },
                                false,
                            )),
                    )
            }
            Status::Ready => {
                let keys = shortcut_keycaps(&self.active_shortcut_label());
                let provider_summary = self.default_provider_summary();
                let mic_summary = self.selected_microphone_label();
                let mode_label = if self.snapshot.settings.toggle {
                    "Toggle"
                } else {
                    "Hold"
                };
                card(cx)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .flex_wrap()
                            .child(
                                row()
                                    .gap_2()
                                    .child(pill_badge(cx, "● Ready", true))
                                    .child(pill_badge(cx, provider_summary, false))
                                    .when(
                                        self.snapshot.backend == Some(Backend::Wayland)
                                            && self.snapshot.auto_paste_status
                                                == AutoPasteStatus::Active,
                                        |el| el.child(pill_badge(cx, "● Auto-paste", false)),
                                    )
                                    .child(small(cx, format!("· {mic_summary} · {mode_label}"))),
                            )
                            .child(
                                row()
                                    .gap_2()
                                    .when(
                                        self.snapshot.shortcut_status == ShortcutStatus::Active,
                                        |el| el.child(keycap_chord(cx, &keys, false)),
                                    )
                                    .when(
                                        self.snapshot.shortcut_status
                                            == ShortcutStatus::NeedsApproval,
                                        |el| {
                                            el.child(small(cx, "Global hotkey not enabled"))
                                        },
                                    )
                                    .child(action(
                                        "switch-provider",
                                        "Providers",
                                        false,
                                        cx,
                                        |this, _, cx| {
                                            this.stop_shortcut_capture(cx);
                                            this.page = Page::Providers;
                                            cx.notify();
                                        },
                                    )),
                            ),
                    )
                    .child(small(
                        cx,
                        format!(
                            "Audio is sent to {recipient} only after you finish recording.{cleanup_recipient}"
                        ),
                    ))
            }
            Status::Listening {
                seconds,
                level,
                near_limit,
            } => card(cx)
                .border_2()
                .border_color(color(cx, ACCENT))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .flex_wrap()
                        .child(
                            row()
                                .gap_3()
                                .child(pill_badge(cx, "● Listening", true))
                                .child(waveform(cx, level.sqrt().max(0.08), 24.))
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(format!("{:02}:{:02}", seconds / 60, seconds % 60)),
                                ),
                        )
                        .child(
                            row()
                                .child(action(
                                    "stop",
                                    "Finish",
                                    true,
                                    cx,
                                    |this, _, cx| this.command(Command::Stop, cx),
                                ))
                                .child(action(
                                    "cancel-record",
                                    "Cancel",
                                    false,
                                    cx,
                                    |this, _, cx| this.command(Command::Cancel, cx),
                                )),
                        ),
                )
                .when(*near_limit, |el| {
                    el.child(small(cx, "Recording will finish automatically at two minutes."))
                }),
            Status::Processing => card(cx).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        row()
                            .gap_2()
                            .child(pill_badge(cx, "● Transcribing", true))
                            .child(small(
                                cx,
                                format!("Microphone is off · waiting for {recipient}…"),
                            )),
                    )
                    .child(action("cancel-upload", "Cancel", false, cx, |this, _, cx| {
                        this.command(Command::Cancel, cx)
                    })),
            ),
            Status::Final {
                text, raw, message, ..
            } => {
                let clipboard = text.clone();
                let original = raw.clone();
                let practice = text.clone();
                card(cx)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                row()
                                    .gap_2()
                                    .child(pill_badge(cx, "● Transcript ready", false))
                                    .child(small(cx, message.clone())),
                            ),
                    )
                    .child(
                        div()
                            .bg(color(cx, BACKGROUND))
                            .border_1()
                            .border_color(color(cx, LINE))
                            .rounded_lg()
                            .p_3()
                            .child(text.clone()),
                    )
                    .child(
                        row()
                            .child(action(
                                "copy-final",
                                "Copy transcript",
                                true,
                                cx,
                                move |this, _, cx| {
                                    this.command(Command::Dismiss, cx);
                                    this.copy(clipboard.clone(), cx);
                                },
                            ))
                            .when(text != raw, |el| {
                                el.child(action(
                                    "copy-raw",
                                    "Copy raw",
                                    false,
                                    cx,
                                    move |this, _, cx| this.copy(original.clone(), cx),
                                ))
                            })
                            .child(action(
                                "practice",
                                "Insert in practice field",
                                false,
                                cx,
                                move |this, window, cx| {
                                    this.sample.update(cx, |sample, cx| {
                                        sample.set_value(practice.clone(), window, cx)
                                    });
                                    this.page = Page::Dictation;
                                    this.command(Command::Dismiss, cx);
                                },
                            ))
                            .child(action("dismiss-final", "Dismiss", false, cx, |this, _, cx| {
                                this.command(Command::Dismiss, cx)
                            })),
                    )
            }
            Status::Error { message, retry } => card(cx)
                .child(
                    div()
                        .text_color(color(cx, ERROR))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child("Dictation needs attention"),
                )
                .child(small(cx, message.clone()))
                .when(*retry, |el| {
                    el.child(small(
                        cx,
                        "Retry sends the recording again and may use provider credits. Kept in memory for two minutes.",
                    ))
                })
                .child(
                    row()
                        .when(*retry, |el| {
                            el.child(action(
                                "retry",
                                "Retry upload",
                                true,
                                cx,
                                |this, _, cx| this.command(Command::Retry, cx),
                            ))
                        })
                        .child(action("error-dismiss", "Dismiss", false, cx, |this, _, cx| {
                            this.command(Command::Dismiss, cx)
                        })),
                ),
        }
    }
}
