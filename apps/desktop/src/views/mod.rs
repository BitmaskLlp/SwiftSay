mod appearance;
mod dictation;
mod indicator;
mod settings;
mod title_bar;
use dictation::waveform;

use gpui::{
    App, AppContext, ClipboardItem, Context, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, Modifiers, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    rgb,
};
use gpui_component::{
    button::{Button, ButtonVariants as _},
    input::InputState,
};
use swiftsay_storage::Settings;

use crate::controller::{
    Command, Controller, SettingsGroup, Snapshot, Status, ThemePreference, format_shortcut,
    parse_shortcut,
};

const BACKGROUND: u32 = 0xf6f7f2;
const SIDEBAR: u32 = 0xecefe5;
const SURFACE: u32 = 0xffffff;
const INK: u32 = 0x1c2820;
const MUTED: u32 = 0x536155;
const LINE: u32 = 0xdadfd4;
const ACCENT: u32 = 0x365f43;
const TINT: u32 = 0xe3eddd;
const ERROR: u32 = 0x8e3525;

fn color(cx: &App, light: u32) -> gpui::Rgba {
    rgb(if gpui_component::Theme::global(cx).mode.is_dark() {
        match light {
            BACKGROUND => 0x1a211b,
            SIDEBAR => 0x222c23,
            SURFACE => 0x26312a,
            INK => 0xf1f4eb,
            MUTED => 0xb5c4b6,
            LINE => 0x425247,
            ACCENT => 0x9dc8a3,
            TINT => 0x304535,
            ERROR => 0xffaf9d,
            _ => light,
        }
    } else {
        light
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Dictation,
    Providers,
    Vocabulary,
    History,
}

pub struct Desktop {
    controller: Controller,
    snapshot: Snapshot,
    draft: Settings,
    page: Page,
    message: Option<String>,
    initialized: bool,
    capturing_shortcut: bool,
    held_modifiers: Modifiers,
    shortcut_capture_error: Option<String>,
    shortcut_focus: FocusHandle,
    title_drag_pending: bool,
    indicator: indicator::Indicator,
    selected_history: Option<i64>,
    confirm_clear: bool,
    confirm_reset: bool,
    adding_provider: bool,
    editing_provider: Option<String>,
    model: Entity<InputState>,
    endpoint: Entity<InputState>,
    language: Entity<InputState>,
    keyterms: Entity<InputState>,
    key: Entity<InputState>,
    cleanup_model: Entity<InputState>,
    cleanup_key: Entity<InputState>,
    sample: Entity<InputState>,
    phrase: Entity<InputState>,
    replacement: Entity<InputState>,
}

impl Desktop {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut input = |placeholder: &'static str| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let inputs = [
            input("Use the provider default"),
            input("https://speech.example.com"),
            input("Auto-detect"),
            input("Cleanup model ID"),
            input("Spoken phrase"),
        ];
        let [model, endpoint, language, cleanup_model, phrase] = inputs;
        let this = Self {
            controller: Controller::spawn(),
            snapshot: Snapshot::default(),
            draft: Settings::default(),
            page: Page::Dictation,
            message: None,
            initialized: false,
            capturing_shortcut: false,
            held_modifiers: Modifiers::default(),
            shortcut_capture_error: None,
            shortcut_focus: cx.focus_handle(),
            title_drag_pending: false,
            indicator: indicator::Indicator::default(),
            selected_history: None,
            confirm_clear: false,
            confirm_reset: false,
            adding_provider: false,
            editing_provider: None,
            model,
            endpoint,
            language,
            keyterms: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("One name or phrase per line")
                    .multi_line(true)
                    .rows(3)
            }),
            key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste a provider API key")
                    .masked(true)
            }),
            cleanup_model,
            cleanup_key: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste a cleanup API key")
                    .masked(true)
            }),
            sample: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Click here and press your shortcut to test dictation")
                    .multi_line(true)
                    .rows(3)
            }),
            phrase,
            replacement: cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Replacement text")
                    .multi_line(true)
                    .rows(3)
            }),
        };
        appearance::apply_theme(ThemePreference::System, window, cx);
        cx.observe_window_appearance(window, |this, window, cx| {
            let theme = ThemePreference::from_setting(this.snapshot.settings.theme.as_deref());
            if theme == ThemePreference::System {
                appearance::apply_theme(theme, window, cx);
            }
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            this.indicator
                .sync(&this.snapshot, &this.controller, window, cx);
        })
        .detach();
        let mut revisions = this.controller.subscribe();
        cx.spawn_in(window, async move |view, window| {
            loop {
                if window
                    .update(|window, cx| view.update(cx, |this, cx| this.sync(window, cx)))
                    .ok()
                    .and_then(Result::ok)
                    .is_none()
                {
                    break;
                }
                if revisions.changed().await.is_err() {
                    break;
                }
            }
        })
        .detach();
        this
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let snapshot = self.controller.snapshot();
        if snapshot.revision == self.snapshot.revision {
            self.indicator.sync(&snapshot, &self.controller, window, cx);
            return;
        }
        if !self.initialized || self.snapshot.settings_resets != snapshot.settings_resets {
            self.draft = snapshot.settings.clone();
            self.load_fields(window, cx);
            self.initialized = true;
        } else {
            if self.snapshot.settings.shortcut != snapshot.settings.shortcut {
                self.draft.shortcut = snapshot.settings.shortcut.clone();
            }
            if self.snapshot.settings.setup_complete != snapshot.settings.setup_complete {
                self.draft.setup_complete = snapshot.settings.setup_complete;
            }
            if self.snapshot.settings.device != snapshot.settings.device {
                self.draft.device = snapshot.settings.device.clone();
            }
            if self.snapshot.settings.toggle != snapshot.settings.toggle {
                self.draft.toggle = snapshot.settings.toggle;
            }
            if self.snapshot.settings.history_retention_days
                != snapshot.settings.history_retention_days
            {
                self.draft.history_retention_days = snapshot.settings.history_retention_days;
            }
            if self.snapshot.settings.dictionary != snapshot.settings.dictionary {
                self.draft.dictionary = snapshot.settings.dictionary.clone();
            }
            if self.snapshot.settings.snippets != snapshot.settings.snippets {
                self.draft.snippets = snapshot.settings.snippets.clone();
            }
            if self.snapshot.settings.cleanup_enabled != snapshot.settings.cleanup_enabled {
                self.draft.cleanup_enabled = snapshot.settings.cleanup_enabled;
            }
            if self.snapshot.settings.cleanup_vendor != snapshot.settings.cleanup_vendor {
                self.draft.cleanup_vendor = snapshot.settings.cleanup_vendor.clone();
            }
            if self.snapshot.settings.cleanup_model != snapshot.settings.cleanup_model {
                self.draft.cleanup_model = snapshot.settings.cleanup_model.clone();
                let cleanup_model = self.draft.cleanup_model.clone().unwrap_or_default();
                self.cleanup_model
                    .update(cx, |input, cx| input.set_value(cleanup_model, window, cx));
            }
            if self.snapshot.settings.provider != snapshot.settings.provider {
                self.draft.provider = snapshot.settings.provider.clone();
                self.draft.model = snapshot.settings.model.clone();
                self.draft.language = snapshot.settings.language.clone();
                self.draft.keyterms = snapshot.settings.keyterms.clone();
                let model = self.draft.model.clone().unwrap_or_default();
                let language = self.draft.language.clone().unwrap_or_default();
                let keyterms = self.draft.keyterms.join("\n");
                self.model
                    .update(cx, |input, cx| input.set_value(model, window, cx));
                self.language
                    .update(cx, |input, cx| input.set_value(language, window, cx));
                self.keyterms
                    .update(cx, |input, cx| input.set_value(keyterms, window, cx));
            }
            if self.snapshot.settings.custom_endpoint != snapshot.settings.custom_endpoint {
                self.draft.custom_endpoint = snapshot.settings.custom_endpoint.clone();
                let endpoint = self.draft.custom_endpoint.clone().unwrap_or_default();
                self.endpoint
                    .update(cx, |input, cx| input.set_value(endpoint, window, cx));
            }
        }
        if self.snapshot.settings.theme != snapshot.settings.theme {
            appearance::apply_theme(
                ThemePreference::from_setting(snapshot.settings.theme.as_deref()),
                window,
                cx,
            );
        }
        self.indicator.sync(&snapshot, &self.controller, window, cx);
        self.snapshot = snapshot;
        cx.notify();
    }

    fn load_fields(&self, window: &mut Window, cx: &mut App) {
        self.keyterms.update(cx, |input, cx| {
            input.set_value(self.draft.keyterms.join("\n"), window, cx)
        });
        for (input, value) in [
            (&self.model, self.draft.model.as_deref()),
            (&self.language, self.draft.language.as_deref()),
            (&self.endpoint, self.draft.custom_endpoint.as_deref()),
            (&self.cleanup_model, self.draft.cleanup_model.as_deref()),
        ] {
            input.update(cx, |input, cx| {
                input.set_value(value.unwrap_or_default().to_owned(), window, cx)
            });
        }
    }

    fn command(&mut self, command: Command, cx: &mut Context<Self>) {
        self.message = self.controller.send(command).err().map(str::to_owned);
        cx.notify();
    }

    fn copy(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.message = Some("Copied. Paste into your text field when you’re ready.".into());
        cx.notify();
    }

    fn supports_keyterms(&self, cx: &App) -> bool {
        match self.draft.provider.as_str() {
            "xai" | "deepgram" => true,
            "openai" => optional(&self.model, cx).is_none_or(|model| model == "gpt-transcribe"),
            _ => false,
        }
    }

    fn read_fields(&mut self, cx: &App) {
        self.draft.model = optional(&self.model, cx);
        self.draft.language = optional(&self.language, cx);
        self.draft.keyterms = if self.supports_keyterms(cx) {
            self.keyterms
                .read(cx)
                .value()
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .map(str::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        self.draft.custom_endpoint = optional(&self.endpoint, cx);
        self.draft.cleanup_model = optional(&self.cleanup_model, cx);
    }

    fn start_shortcut_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.capturing_shortcut = true;
        self.held_modifiers = Modifiers::default();
        self.shortcut_capture_error = None;
        self.message = None;
        window.focus(&self.shortcut_focus);
        cx.notify();
    }

    fn stop_shortcut_capture(&mut self, cx: &mut Context<Self>) {
        self.capturing_shortcut = false;
        self.held_modifiers = Modifiers::default();
        self.shortcut_capture_error = None;
        cx.notify();
    }

    fn apply_shortcut(&mut self, shortcut: String, cx: &mut Context<Self>) {
        self.capturing_shortcut = false;
        self.held_modifiers = Modifiers::default();
        self.shortcut_capture_error = None;
        self.draft.shortcut = shortcut.clone();
        self.command(Command::SetShortcut(shortcut), cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        self.read_fields(cx);
        let group = match self.page {
            Page::Dictation => SettingsGroup::Dictation,
            Page::Providers => SettingsGroup::Providers,
            Page::Vocabulary => SettingsGroup::Vocabulary,
            Page::History => SettingsGroup::History,
        };
        self.command(Command::Save(self.draft.clone(), group), cx);
    }

    fn save_group(&mut self, group: SettingsGroup, cx: &mut Context<Self>) {
        self.read_fields(cx);
        self.command(Command::Save(self.draft.clone(), group), cx);
    }
}

fn optional(input: &Entity<InputState>, cx: &App) -> Option<String> {
    let value = input.read(cx).value().trim().to_owned();
    (!value.is_empty()).then_some(value)
}

fn column() -> gpui::Div {
    div().flex().flex_col()
}

fn row() -> gpui::Div {
    div().flex().items_center().gap_2().flex_wrap()
}

fn heading(text: &'static str) -> gpui::Div {
    div()
        .text_size(px(36.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .child(text)
}

fn small(cx: &App, text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_sm()
        .text_color(color(cx, MUTED))
        .child(text.into())
}

fn pill_badge(cx: &App, text: impl Into<SharedString>, filled: bool) -> gpui::Div {
    let (bg, fg) = if filled {
        (color(cx, ACCENT), color(cx, SURFACE))
    } else {
        (color(cx, TINT), color(cx, ACCENT))
    };
    div()
        .px_2()
        .py(px(2.))
        .rounded_full()
        .bg(bg)
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .child(text.into())
}

fn is_modifier_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "ctrl"
            | "control"
            | "control_l"
            | "control_r"
            | "shift"
            | "shift_l"
            | "shift_r"
            | "alt"
            | "alt_l"
            | "alt_r"
            | "altgr"
            | "iso_level3_shift"
            | "super"
            | "super_l"
            | "super_r"
            | "meta"
            | "meta_l"
            | "meta_r"
            | "hyper_l"
            | "hyper_r"
            | "caps_lock"
            | "num_lock"
            | "scroll_lock"
    )
}

fn unshift_captured_key(key: &str, shift: bool) -> &str {
    if !shift {
        return key;
    }
    match key {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        "~" => "`",
        "_" => "-",
        "+" => "=",
        "{" => "[",
        "}" => "]",
        "|" => "\\",
        ":" => ";",
        "\"" => "'",
        "<" => ",",
        ">" => ".",
        "?" => "/",
        other => other,
    }
}

fn card(cx: &App) -> gpui::Div {
    column()
        .gap_3()
        .p_5()
        .bg(color(cx, SURFACE))
        .border_1()
        .border_color(color(cx, LINE))
        .rounded_xl()
}

fn action(
    id: impl Into<gpui::ElementId>,
    title: impl Into<SharedString>,
    primary: bool,
    cx: &Context<Desktop>,
    click: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + 'static,
) -> Button {
    let button = Button::new(id).label(title).tab_stop(true);
    let button = if primary {
        button.primary()
    } else {
        button.outline()
    };
    let listener =
        cx.listener(move |this, _: &gpui::ClickEvent, window, cx| click(this, window, cx));
    button.on_click(move |event, window, cx| listener(event, window, cx))
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut nav = column()
            .id("sidebar")
            .overflow_y_scroll()
            .w(px(183.))
            .flex_none()
            .h_full()
            .p_4()
            .gap_3()
            .bg(color(cx, SIDEBAR))
            .border_r_1()
            .border_color(color(cx, LINE))
            .child(
                row().gap_2().py_3().child(waveform(cx, 0.8, 19.)).child(
                    div()
                        .text_lg()
                        .font_weight(gpui::FontWeight::BOLD)
                        .child("SwiftSay"),
                ),
            );
        for (page, title) in [
            (Page::Dictation, "Dictation"),
            (Page::Providers, "Providers"),
            (Page::Vocabulary, "Vocabulary"),
            (Page::History, "History"),
        ] {
            nav = nav.child(action(
                title,
                title,
                self.page == page,
                cx,
                move |this, _, cx| {
                    this.page = page;
                    this.message = None;
                    this.stop_shortcut_capture(cx);
                },
            ));
        }
        let busy = matches!(
            self.snapshot.status,
            Status::Listening { .. } | Status::Processing
        );
        nav = nav
            .child(div().flex_1())
            .when(busy, |nav| {
                nav.child(small(
                    cx,
                    if matches!(self.snapshot.status, Status::Processing) {
                        "● Transcribing"
                    } else {
                        "● Microphone active"
                    },
                ))
            })
            .child(small(
                cx,
                if self.snapshot.settings.history_retention_days.is_some() {
                    "History on · Stored locally"
                } else {
                    "History off"
                },
            ))
            .child(self.appearance_toggle(cx));

        let body = match self.page {
            Page::Dictation => self.dictation(cx),
            Page::Providers => self.providers(cx),
            Page::Vocabulary => self.vocabulary(cx),
            Page::History => self.history(cx),
        };
        let message = self.message.as_ref().or(self.snapshot.notice.as_ref());
        div()
            .id("desktop")
            .track_focus(&self.shortcut_focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(color(cx, BACKGROUND))
            .text_color(color(cx, INK))
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                // Keep clicks inside window content from bubbling up to
                // gpui_component::WindowBorder's edge-resize handler (which
                // compares against unmaximized bounds when maximized).
                cx.stop_propagation();
            })
            .on_modifiers_changed(cx.listener(
                |this, event: &gpui::ModifiersChangedEvent, _, cx| {
                    if this.capturing_shortcut {
                        this.held_modifiers = event.modifiers;
                        cx.notify();
                    }
                },
            ))
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                if this.capturing_shortcut {
                    if key.key == "escape" {
                        this.stop_shortcut_capture(cx);
                    } else if is_modifier_key(key.key.as_str()) {
                        this.held_modifiers = key.modifiers;
                        cx.notify();
                    } else {
                        let mut parts = Vec::new();
                        if key.modifiers.control {
                            parts.push("Ctrl");
                        }
                        if key.modifiers.alt {
                            parts.push("Alt");
                        }
                        if key.modifiers.shift {
                            parts.push("Shift");
                        }
                        if key.modifiers.platform {
                            parts.push("Super");
                        }
                        parts.push(unshift_captured_key(key.key.as_str(), key.modifiers.shift));
                        let raw = parts.join("+");
                        match parse_shortcut(&raw) {
                            Ok(parsed) => {
                                let formatted = format_shortcut(&parsed);
                                this.apply_shortcut(formatted, cx);
                            }
                            Err(error) => {
                                this.shortcut_capture_error = Some(error);
                                cx.notify();
                            }
                        }
                    }
                    cx.stop_propagation();
                } else if key.key == "escape" {
                    this.command(Command::Cancel, cx);
                }
            }))
            .children(self.title_bar(window, cx))
            .child(
                div().flex().flex_1().min_h_0().child(nav).child(
                    column()
                        .id("main-scroll")
                        .flex_1()
                        .h_full()
                        .min_w_0()
                        .overflow_y_scroll()
                        .child(
                            column()
                                .max_w(px(810.))
                                .w_full()
                                .mx_auto()
                                .p_8()
                                .gap_4()
                                .when_some(message, |el, message| {
                                    el.child(
                                        div()
                                            .bg(color(cx, TINT))
                                            .rounded_lg()
                                            .p_3()
                                            .text_sm()
                                            .child(message.clone()),
                                    )
                                })
                                .when(
                                    !matches!(self.snapshot.status, Status::Ready)
                                        && self.page != Page::Dictation,
                                    |el| el.child(self.status_card(cx)),
                                )
                                .child(body),
                        ),
                ),
            )
    }
}
