use gpui_component::input::Input;

use super::*;
use crate::controller::{
    ALL_PROVIDERS, ConnectionSource, ProviderStatus, provider_label, provider_monogram,
    provider_tagline, speech_vendor_for,
};

fn labeled(cx: &App, label: &'static str, input: &Entity<InputState>) -> gpui::Div {
    column()
        .gap_1()
        .child(small(cx, label))
        .child(Input::new(input))
}

fn provider_avatar(cx: &App, provider_id: &str, active: bool) -> gpui::Div {
    let (bg, fg) = if active {
        (color(cx, ACCENT), color(cx, SURFACE))
    } else {
        (color(cx, TINT), color(cx, ACCENT))
    };
    div()
        .w(px(36.))
        .h(px(36.))
        .flex_none()
        .rounded_lg()
        .bg(bg)
        .flex()
        .items_center()
        .justify_center()
        .font_weight(gpui::FontWeight::BOLD)
        .text_color(fg)
        .child(provider_monogram(provider_id))
}

impl Desktop {
    fn provider_status(&self, provider_id: &str) -> Option<&ProviderStatus> {
        self.snapshot
            .provider_statuses
            .iter()
            .find(|status| status.id == provider_id)
    }

    fn close_provider_editor(
        &mut self,
        open_catalog: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing_provider = None;
        self.adding_provider = open_catalog;
        self.draft.provider = self.snapshot.settings.provider.clone();
        self.draft.model = self.snapshot.settings.model.clone();
        self.draft.language = self.snapshot.settings.language.clone();
        self.draft.keyterms = self.snapshot.settings.keyterms.clone();
        self.draft.custom_endpoint = self.snapshot.settings.custom_endpoint.clone();
        self.load_fields(window, cx);
        cx.notify();
    }

    fn open_provider_editor(
        &mut self,
        provider_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.adding_provider = false;
        self.editing_provider = Some(provider_id.to_owned());
        self.message = None;
        self.key
            .update(cx, |state, cx| state.set_value("", window, cx));
        if self.draft.provider != provider_id {
            self.draft.provider = provider_id.to_owned();
            if self.snapshot.settings.provider == provider_id {
                self.draft.model = self.snapshot.settings.model.clone();
                self.draft.keyterms = self.snapshot.settings.keyterms.clone();
            } else {
                self.draft.model = None;
                self.draft.keyterms.clear();
            }
            let model = self.draft.model.clone().unwrap_or_default();
            let keyterms = self.draft.keyterms.join("\n");
            self.model
                .update(cx, |state, cx| state.set_value(model, window, cx));
            self.keyterms
                .update(cx, |state, cx| state.set_value(keyterms, window, cx));
        }
        cx.notify();
    }

    pub(super) fn providers(&self, cx: &Context<Self>) -> gpui::Div {
        let connected: Vec<&ProviderStatus> = self
            .snapshot
            .provider_statuses
            .iter()
            .filter(|status| status.connection.is_some())
            .collect();
        let default_provider = self.snapshot.settings.provider.as_str();
        let has_connected = !connected.is_empty();

        let header = div()
            .flex()
            .items_end()
            .justify_between()
            .gap_3()
            .flex_wrap()
            .child(column().gap_1().child(heading("Providers")).child(small(
                cx,
                "Connect speech-to-text providers and choose your default for dictation.",
            )))
            .when(has_connected, |el| {
                el.child(action(
                    "toggle-add-provider",
                    if self.adding_provider {
                        "Done adding"
                    } else {
                        "+ Connect provider"
                    },
                    !self.adding_provider && self.editing_provider.is_none(),
                    cx,
                    |this, _, cx| {
                        this.adding_provider = !this.adding_provider;
                        if this.adding_provider {
                            this.editing_provider = None;
                        }
                        cx.notify();
                    },
                ))
            });

        let mut page = column().gap_4().child(header);

        if !has_connected && !self.adding_provider && self.editing_provider.is_none() {
            page = page.child(
                column()
                    .gap_4()
                    .p_6()
                    .rounded_xl()
                    .bg(color(cx, TINT))
                    .border_1()
                    .border_color(color(cx, LINE))
                    .child(
                        row()
                            .gap_3()
                            .child(provider_avatar(cx, "groq", true))
                            .child(
                                column()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child("Connect a speech provider"),
                                    )
                                    .child(small(
                                        cx,
                                        "No provider is connected yet. Connect one to start dictating — your API keys stay encrypted in your system keyring.",
                                    )),
                            ),
                    )
                    .child(row().child(action(
                        "empty-connect-provider",
                        "Connect a provider",
                        true,
                        cx,
                        |this, _, cx| {
                            this.adding_provider = true;
                            this.editing_provider = None;
                            cx.notify();
                        },
                    ))),
            );
        }

        if has_connected {
            let count_label = if connected.len() == 1 {
                "1 connected".to_owned()
            } else {
                format!("{} connected", connected.len())
            };
            let mut list_card = card(cx).child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child("Connected providers"),
                            )
                            .child(pill_badge(cx, count_label, false)),
                    )
                    .child(small(
                        cx,
                        "Pick which connected provider handles dictation.",
                    )),
            );

            for (index, status) in connected.iter().enumerate() {
                let id = status.id.clone();
                let is_default = default_provider == id;
                let source_label = match status.connection {
                    Some(ConnectionSource::Saved) => "Connected · System keyring",
                    Some(ConnectionSource::Session) => "Connected · This session",
                    None => "Not connected",
                };
                let model_summary = if is_default {
                    self.snapshot
                        .settings
                        .model
                        .clone()
                        .or_else(|| {
                            speech_vendor_for(
                                &id,
                                self.snapshot.settings.custom_endpoint.as_deref(),
                            )
                            .ok()
                            .and_then(|vendor| vendor.default_model().map(str::to_owned))
                        })
                        .unwrap_or_else(|| "Custom model".into())
                } else {
                    speech_vendor_for(&id, self.snapshot.settings.custom_endpoint.as_deref())
                        .ok()
                        .and_then(|vendor| vendor.default_model().map(str::to_owned))
                        .unwrap_or_else(|| status.origin.clone())
                };
                let subtitle = if model_summary.is_empty() {
                    source_label.to_owned()
                } else {
                    format!("{source_label} · {model_summary}")
                };

                let id_default = id.clone();
                let id_config = id.clone();
                let origin_disconnect = status.origin.clone();
                let test_settings = {
                    let mut preview = self.snapshot.settings.clone();
                    preview.provider = id.clone();
                    if preview.provider != self.snapshot.settings.provider {
                        preview.model = None;
                        preview.language = None;
                        preview.keyterms.clear();
                    }
                    preview
                };

                let item = div()
                    .p_4()
                    .rounded_xl()
                    .bg(color(cx, BACKGROUND))
                    .when(is_default, |el| {
                        el.border_2().border_color(color(cx, ACCENT))
                    })
                    .when(!is_default, |el| {
                        el.border_1().border_color(color(cx, LINE))
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .flex_wrap()
                    .child(
                        row()
                            .gap_3()
                            .child(provider_avatar(cx, &id, is_default))
                            .child(
                                column()
                                    .gap_1()
                                    .child(
                                        row()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                                    .child(status.label.clone()),
                                            )
                                            .child(pill_badge(cx, "● Connected", false))
                                            .when(is_default, |el| {
                                                el.child(pill_badge(cx, "Default", true))
                                            }),
                                    )
                                    .child(small(cx, subtitle)),
                            ),
                    )
                    .child(
                        row()
                            .when(!is_default, |el| {
                                el.child(action(
                                    ("set-default-provider", index),
                                    "Set as default",
                                    true,
                                    cx,
                                    move |this, _, cx| {
                                        this.command(
                                            Command::SetDefaultProvider(id_default.clone()),
                                            cx,
                                        );
                                    },
                                ))
                            })
                            .child(action(
                                ("test-connected-provider", index),
                                "Test",
                                false,
                                cx,
                                move |this, _, cx| {
                                    this.command(Command::TestProvider(test_settings.clone()), cx);
                                },
                            ))
                            .child(action(
                                ("configure-provider", index),
                                "Configure",
                                self.editing_provider.as_deref() == Some(id.as_str()),
                                cx,
                                move |this, window, cx| {
                                    this.open_provider_editor(&id_config, window, cx);
                                },
                            ))
                            .child(action(
                                ("disconnect-provider", index),
                                "Disconnect",
                                false,
                                cx,
                                move |this, _, cx| {
                                    if !origin_disconnect.is_empty() {
                                        this.command(
                                            Command::ForgetKey(origin_disconnect.clone()),
                                            cx,
                                        );
                                    }
                                },
                            )),
                    );

                list_card = list_card.child(item);
            }
            page = page.child(list_card);
        }

        if self.adding_provider && self.editing_provider.is_none() {
            page = page.child(self.provider_catalog(cx, has_connected));
        }

        if let Some(editing) = self.editing_provider.clone() {
            page = page.child(self.provider_editor(&editing, cx));
        }

        if has_connected {
            page = page.child(self.cleanup_card(cx));
        }

        page
    }

    fn provider_catalog(&self, cx: &Context<Self>, has_connected: bool) -> gpui::Div {
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                column()
                    .gap_1()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Supported providers"),
                    )
                    .child(small(
                        cx,
                        "Select a provider to enter its API key and connect it to SwiftSay.",
                    )),
            )
            .child(action(
                "close-catalog",
                if has_connected { "Close" } else { "Cancel" },
                false,
                cx,
                |this, _, cx| {
                    this.adding_provider = false;
                    cx.notify();
                },
            ));

        let grid =
            div()
                .flex()
                .flex_wrap()
                .gap_3()
                .children(ALL_PROVIDERS.into_iter().enumerate().map(|(index, id)| {
                    let status = self.provider_status(id);
                    let is_connected = status.is_some_and(|item| item.connection.is_some());
                    let default_model = speech_vendor_for(id, None)
                        .ok()
                        .and_then(|vendor| vendor.default_model())
                        .unwrap_or("Custom HTTPS endpoint");

                    div()
                        .min_w(px(270.))
                        .flex_1()
                        .p_4()
                        .rounded_xl()
                        .bg(color(cx, BACKGROUND))
                        .border_1()
                        .border_color(if is_connected {
                            color(cx, ACCENT)
                        } else {
                            color(cx, LINE)
                        })
                        .flex()
                        .flex_col()
                        .justify_between()
                        .gap_3()
                        .child(
                            row()
                                .justify_between()
                                .child(
                                    row()
                                        .gap_3()
                                        .child(provider_avatar(cx, id, is_connected))
                                        .child(
                                            column()
                                                .child(
                                                    div()
                                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                                        .child(provider_label(id)),
                                                )
                                                .child(small(cx, default_model)),
                                        ),
                                )
                                .when(is_connected, |el| {
                                    el.child(pill_badge(cx, "● Connected", false))
                                }),
                        )
                        .child(small(cx, provider_tagline(id)))
                        .child(row().child(action(
                            ("catalog-select", index),
                            if is_connected { "Manage" } else { "Connect" },
                            !is_connected,
                            cx,
                            move |this, window, cx| {
                                this.open_provider_editor(id, window, cx);
                            },
                        )))
                }));

        card(cx).child(header).child(grid)
    }

    fn provider_editor(&self, provider_id: &str, cx: &Context<Self>) -> gpui::Div {
        let status = self.provider_status(provider_id);
        let connection = status.and_then(|item| item.connection);
        let is_connected = connection.is_some();
        let is_default = self.snapshot.settings.provider == provider_id;
        let label = provider_label(provider_id);
        let custom_endpoint = optional(&self.endpoint, cx)
            .or_else(|| self.draft.custom_endpoint.clone())
            .or_else(|| self.snapshot.settings.custom_endpoint.clone());
        let vendor = speech_vendor_for(provider_id, custom_endpoint.as_deref()).ok();
        let models = vendor.as_ref().map_or(&[][..], |vendor| vendor.models());
        let current_model = optional(&self.model, cx);
        let default_model = vendor.as_ref().and_then(|vendor| vendor.default_model());

        let provider_for_connect = provider_id.to_owned();
        let connect_action = move |persistent: bool| {
            let provider = provider_for_connect.clone();
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                let endpoint = if provider == "custom" {
                    optional(&this.endpoint, cx)
                } else {
                    None
                };
                match (
                    speech_vendor_for(&provider, endpoint.as_deref()),
                    optional(&this.key, cx),
                ) {
                    (Ok(_), Some(key)) => {
                        if key.len() > 2560 || key.bytes().any(|byte| !byte.is_ascii_graphic()) {
                            this.message = Some(
                                "Enter a valid API key without spaces or control characters."
                                    .into(),
                            );
                            cx.notify();
                            return;
                        }
                        this.command(
                            Command::ConnectProvider {
                                provider: provider.clone(),
                                custom_endpoint: endpoint,
                                key,
                                persistent,
                            },
                            cx,
                        );
                        this.key
                            .update(cx, |state, cx| state.set_value("", window, cx));
                        this.adding_provider = false;
                        if !is_connected {
                            this.editing_provider = None;
                        }
                    }
                    (Err(error), _) => {
                        this.message = Some(error);
                        cx.notify();
                    }
                    (_, None) => {
                        this.message = Some("Enter an API key first.".into());
                        cx.notify();
                    }
                }
            }
        };

        let remove_origin = status
            .map(|item| item.origin.clone())
            .filter(|origin| !origin.is_empty())
            .or_else(|| vendor.as_ref().map(|vendor| vendor.origin().to_owned()));
        let provider_for_default = provider_id.to_owned();
        let provider_for_save = provider_id.to_owned();
        let provider_for_test = provider_id.to_owned();

        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .flex_wrap()
            .child(
                row()
                    .gap_3()
                    .child(provider_avatar(cx, provider_id, is_connected))
                    .child(
                        column()
                            .child(
                                row()
                                    .gap_2()
                                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(
                                        if is_connected {
                                            format!("Configure {label}")
                                        } else {
                                            format!("Connect {label}")
                                        },
                                    ))
                                    .when(is_connected, |el| {
                                        el.child(pill_badge(cx, "● Connected", false))
                                    })
                                    .when(is_default && is_connected, |el| {
                                        el.child(pill_badge(cx, "Default", true))
                                    }),
                            )
                            .child(small(cx, provider_tagline(provider_id))),
                    ),
            )
            .child(
                row()
                    .child(action(
                        "editor-all-providers",
                        "All providers",
                        false,
                        cx,
                        |this, window, cx| {
                            this.close_provider_editor(true, window, cx);
                        },
                    ))
                    .child(action(
                        "editor-close",
                        "Done",
                        false,
                        cx,
                        |this, window, cx| {
                            this.close_provider_editor(false, window, cx);
                        },
                    )),
            );

        let connection_banner = connection.map(|source| {
            let description = match source {
                ConnectionSource::Saved => {
                    "API key connected · Stored securely in your system keyring (••••••••••••)"
                }
                ConnectionSource::Session => {
                    "API key connected · Active for this session (••••••••••••)"
                }
            };
            let remove_origin = remove_origin.clone();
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
                    div()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(color(cx, ACCENT))
                        .child(format!("● {description}")),
                )
                .when_some(remove_origin, |el, origin| {
                    el.child(action(
                        "editor-remove-key",
                        "Remove key",
                        false,
                        cx,
                        move |this, _, cx| {
                            this.command(Command::ForgetKey(origin.clone()), cx);
                        },
                    ))
                })
        });

        let mut panel = card(cx)
            .child(header)
            .when_some(connection_banner, |el, banner| el.child(banner))
            .when(provider_id == "custom", |el| {
                el.child(labeled(cx, "HTTPS origin", &self.endpoint))
            })
            .child(labeled(
                cx,
                if is_connected {
                    "Replace API key"
                } else {
                    "API key"
                },
                &self.key,
            ))
            .child(
                row()
                    .child(action(
                        "connect-save-key",
                        if is_connected {
                            "Update stored key"
                        } else {
                            "Connect & store key"
                        },
                        !is_connected,
                        cx,
                        connect_action(true),
                    ))
                    .child(action(
                        "connect-session-key",
                        "Use for this session",
                        false,
                        cx,
                        connect_action(false),
                    )),
            )
            .child(small(
                cx,
                "Keys are scoped strictly to this provider. Use the session option if your system keyring is unavailable.",
            ));

        if is_connected {
            let model_chips = row().children(models.iter().enumerate().map(|(index, &model)| {
                let selected = current_model.as_deref() == Some(model)
                    || (current_model.is_none() && default_model == Some(model));
                action(
                    ("model-chip", index),
                    model,
                    selected,
                    cx,
                    move |this, window, cx| {
                        this.model
                            .update(cx, |state, cx| state.set_value(model, window, cx));
                        cx.notify();
                    },
                )
            }));

            panel = panel.child(
                div()
                    .border_t_1()
                    .border_color(color(cx, LINE))
                    .pt_3()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Transcription options"),
                    )
                    .when(!models.is_empty(), |el| el.child(model_chips))
                    .child(labeled(cx, "Speech model", &self.model))
                    .child(labeled(cx, "Language code", &self.language))
                    .when(self.supports_keyterms(cx), |el| {
                        el.child(labeled(cx, "Speech keyterms", &self.keyterms))
                    })
                    .child(
                        row()
                            .child(action(
                                "save-provider-options",
                                "Save options",
                                true,
                                cx,
                                move |this, _, cx| {
                                    this.draft.provider = provider_for_save.clone();
                                    this.save(cx);
                                },
                            ))
                            .child(action(
                                "test-provider-options",
                                "Test connection",
                                false,
                                cx,
                                move |this, _, cx| {
                                    this.draft.provider = provider_for_test.clone();
                                    this.read_fields(cx);
                                    this.command(Command::TestProvider(this.draft.clone()), cx);
                                },
                            ))
                            .when(!is_default, |el| {
                                el.child(action(
                                    "editor-set-default",
                                    "Set as default",
                                    false,
                                    cx,
                                    move |this, _, cx| {
                                        this.command(
                                            Command::SetDefaultProvider(
                                                provider_for_default.clone(),
                                            ),
                                            cx,
                                        );
                                    },
                                ))
                            }),
                    ),
            );
        }

        panel
    }

    fn cleanup_card(&self, cx: &Context<Self>) -> gpui::Div {
        let cleanup_connected = self
            .provider_status(&self.draft.cleanup_vendor)
            .is_some_and(|status| status.connection.is_some());
        card(cx)
            .child(
                row()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Transcript cleanup"),
                    )
                    .when(self.draft.cleanup_enabled && cleanup_connected, |el| {
                        el.child(pill_badge(cx, "● Key connected", false))
                    }),
            )
            .child(small(
                cx,
                "Optional text-only formatting. If cleanup fails, dictation keeps the provider’s original transcript.",
            ))
            .child(
                row()
                    .child(action(
                        "cleanup-off",
                        "Off",
                        !self.draft.cleanup_enabled,
                        cx,
                        |this, _, cx| {
                            this.draft.cleanup_enabled = false;
                            this.save_group(SettingsGroup::Cleanup, cx);
                        },
                    ))
                    .children(["groq", "xai"].into_iter().map(|name| {
                        action(
                            SharedString::from(format!("cleanup-{name}")),
                            provider_label(name),
                            self.draft.cleanup_enabled && self.draft.cleanup_vendor == name,
                            cx,
                            move |this, window, cx| {
                                this.draft.cleanup_enabled = true;
                                this.draft.cleanup_vendor = name.into();
                                this.cleanup_key
                                    .update(cx, |state, cx| state.set_value("", window, cx));
                                cx.notify();
                            },
                        )
                    })),
            )
            .when(self.draft.cleanup_enabled, |el| {
                el.child(labeled(cx, "Cleanup model", &self.cleanup_model))
                    .when(!cleanup_connected, |el| {
                        el.child(labeled(cx, "Cleanup API key", &self.cleanup_key))
                            .child(row().children(
                                [(true, "Store cleanup key"), (false, "Use for this session")].map(
                                    |(persistent, label)| {
                                        action(label, label, false, cx, move |this, window, cx| {
                                            let origin = if this.draft.cleanup_vendor == "xai" {
                                                "https://api.x.ai"
                                            } else {
                                                "https://api.groq.com"
                                            };
                                            if let Some(key) = optional(&this.cleanup_key, cx) {
                                                this.command(
                                                    Command::Key {
                                                        origin: origin.into(),
                                                        key,
                                                        persistent,
                                                    },
                                                    cx,
                                                );
                                                this.cleanup_key.update(cx, |state, cx| {
                                                    state.set_value("", window, cx)
                                                });
                                            } else {
                                                this.message =
                                                    Some("Enter a cleanup API key first.".into());
                                                cx.notify();
                                            }
                                        })
                                    },
                                ),
                            ))
                    })
                    .child(row().child(action(
                        "save-cleanup",
                        "Save cleanup settings",
                        true,
                        cx,
                        |this, _, cx| this.save_group(SettingsGroup::Cleanup, cx),
                    )))
            })
    }

    pub(super) fn vocabulary(&self, cx: &Context<Self>) -> gpui::Div {
        let add = |snippet: bool| {
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                let replacement = this.replacement.read(cx).value().to_string();
                let Some(spoken) = optional(&this.phrase, cx).filter(|_| !replacement.is_empty())
                else {
                    this.message = Some("Enter both the phrase and the text to insert.".into());
                    cx.notify();
                    return;
                };
                let mut updated = this.snapshot.settings.clone();
                let list = if snippet {
                    &mut updated.snippets
                } else {
                    &mut updated.dictionary
                };
                list.retain(|(phrase, _)| !phrase.eq_ignore_ascii_case(&spoken));
                list.push((spoken, replacement));
                this.phrase
                    .update(cx, |state, cx| state.set_value("", window, cx));
                this.replacement
                    .update(cx, |state, cx| state.set_value("", window, cx));
                this.command(Command::Save(updated, SettingsGroup::Vocabulary), cx);
            }
        };
        let list = |entries: &[(String, String)], snippet: bool| {
            card(cx)
                .child(if snippet {
                    "Spoken snippets"
                } else {
                    "Dictionary"
                })
                .when(entries.is_empty(), |el| {
                    el.child(small(cx, "No phrases added."))
                })
                .children(entries.iter().enumerate().map(|(index, (spoken, text))| {
                    let group = if snippet { "snippet" } else { "dictionary" };
                    row()
                        .justify_between()
                        .border_t_1()
                        .border_color(color(cx, LINE))
                        .pt_2()
                        .child(
                            column()
                                .child(spoken.clone())
                                .child(small(cx, text.clone())),
                        )
                        .child(action(
                            (group, index),
                            "Remove",
                            false,
                            cx,
                            move |this, _, cx| {
                                let mut updated = this.snapshot.settings.clone();
                                let list = if snippet {
                                    &mut updated.snippets
                                } else {
                                    &mut updated.dictionary
                                };
                                if index < list.len() {
                                    list.remove(index);
                                }
                                this.command(Command::Save(updated, SettingsGroup::Vocabulary), cx);
                            },
                        ))
                }))
        };
        column()
            .gap_4()
            .child(heading("Vocabulary"))
            .child(small(
                cx,
                "Replace whole phrases and give frequently used text a spoken shortcut.",
            ))
            .child(
                card(cx)
                    .child(labeled(cx, "When I say", &self.phrase))
                    .child(labeled(cx, "Insert", &self.replacement))
                    .child(
                        row()
                            .child(action(
                                "add-dictionary",
                                "Add replacement",
                                true,
                                cx,
                                add(false),
                            ))
                            .child(action("add-snippet", "Add snippet", false, cx, add(true))),
                    ),
            )
            .child(list(&self.snapshot.settings.dictionary, false))
            .child(list(&self.snapshot.settings.snippets, true))
    }

    pub(super) fn history(&self, cx: &Context<Self>) -> gpui::Div {
        let retention = self.snapshot.settings.history_retention_days;
        let mut body = column()
            .gap_4()
            .child(heading("History"))
            .child(small(
                cx,
                "Keep a local copy of your completed transcripts. History is off by default.",
            ))
            .child(
                card(cx).child("Retention").child(
                    row().children(
                        [
                            (None, "Off"),
                            (Some(7), "7 days"),
                            (Some(30), "30 days"),
                            (Some(90), "90 days"),
                        ]
                        .into_iter()
                        .map(|(days, title)| {
                            action(title, title, days == retention, cx, move |this, _, cx| {
                                let mut updated = this.snapshot.settings.clone();
                                updated.history_retention_days = days;
                                this.command(Command::Save(updated, SettingsGroup::History), cx);
                            })
                        }),
                    ),
                ),
            );
        if self.confirm_clear {
            body = body.child(
                card(cx).child("Delete all saved transcripts?").child(
                    row()
                        .child(action(
                            "delete-all",
                            "Delete all transcripts",
                            true,
                            cx,
                            |this, _, cx| {
                                this.confirm_clear = false;
                                this.command(Command::ClearHistory, cx);
                            },
                        ))
                        .child(action(
                            "keep-all",
                            "Keep transcripts",
                            false,
                            cx,
                            |this, _, cx| {
                                this.confirm_clear = false;
                                cx.notify();
                            },
                        )),
                ),
            );
        } else {
            body = body.child(action(
                "clear-history",
                "Clear saved history",
                false,
                cx,
                |this, _, cx| {
                    this.confirm_clear = true;
                    cx.notify();
                },
            ));
        }
        if self.snapshot.history.is_empty() {
            return body.child(card(cx).child("No transcripts to show").child(small(
                cx,
                if retention.is_some() {
                    "Completed dictations will appear here."
                } else {
                    "Choose a retention period to keep new transcripts."
                },
            )));
        }
        body.children(
            self.snapshot
                .history
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    let id = entry.id;
                    let expanded = self.selected_history == Some(id);
                    let text = entry.transcript.clone();
                    let mut chars = entry.transcript.chars();
                    let excerpt: String = chars.by_ref().take(120).collect();
                    let preview = if chars.next().is_some() {
                        format!("{excerpt}…")
                    } else {
                        excerpt
                    };
                    let date = chrono::DateTime::from_timestamp(entry.created_at, 0)
                        .map(|time| {
                            time.with_timezone(&chrono::Local)
                                .format("%b %e, %Y · %H:%M")
                                .to_string()
                        })
                        .unwrap_or_else(|| "Date unavailable".into());
                    card(cx)
                        .child(small(
                            cx,
                            format!("{date} · {} s", entry.duration.as_secs()),
                        ))
                        .child(if expanded { text.clone() } else { preview })
                        .child(
                            row()
                                .child(action(
                                    ("open", index),
                                    if expanded { "Collapse" } else { "Transcript" },
                                    false,
                                    cx,
                                    move |this, _, cx| {
                                        this.selected_history =
                                            if expanded { None } else { Some(id) };
                                        cx.notify();
                                    },
                                ))
                                .child(action(
                                    ("copy", index),
                                    "Copy",
                                    false,
                                    cx,
                                    move |this, _, cx| this.copy(text.clone(), cx),
                                ))
                                .child(action(
                                    ("delete", index),
                                    "Delete",
                                    false,
                                    cx,
                                    move |this, _, cx| this.command(Command::DeleteHistory(id), cx),
                                )),
                        )
                }),
        )
    }
}
