use gpui_component::{Sizable as _, Theme, ThemeMode};

use super::*;
use crate::controller::ThemePreference;

pub(super) fn apply_theme(preference: ThemePreference, window: &mut Window, cx: &mut App) {
    let mode = match preference {
        ThemePreference::System => ThemeMode::from(window.appearance()),
        ThemePreference::Light => ThemeMode::Light,
        ThemePreference::Dark => ThemeMode::Dark,
    };
    if Theme::global(cx).mode != mode {
        Theme::change(mode, Some(window), cx);
        cx.refresh_windows();
    }
}

impl Desktop {
    pub(super) fn appearance_toggle(&self, cx: &Context<Self>) -> gpui::Div {
        let dark = Theme::global(cx).is_dark();
        let thumb = div()
            .size(px(12.))
            .rounded_full()
            .bg(color(cx, if dark { BACKGROUND } else { MUTED }));
        let track = div()
            .w(px(30.))
            .h(px(18.))
            .p(px(2.))
            .flex()
            .items_center()
            .when(dark, |el| el.justify_end())
            .bg(color(cx, if dark { ACCENT } else { SURFACE }))
            .border_1()
            .border_color(color(cx, if dark { ACCENT } else { LINE }))
            .rounded_full()
            .child(thumb);
        let next = if dark {
            ThemePreference::Light
        } else {
            ThemePreference::Dark
        };
        let system = ThemePreference::from_setting(self.snapshot.settings.theme.as_deref())
            == ThemePreference::System;
        column()
            .flex_none()
            .gap_1()
            .pt_3()
            .border_t_1()
            .border_color(color(cx, LINE))
            .child(
                action(
                    "toggle-dark-mode",
                    "Dark mode",
                    false,
                    cx,
                    move |this, _, cx| {
                        this.command(Command::SetTheme(next), cx);
                    },
                )
                .tooltip(if dark {
                    "Switch to light mode"
                } else {
                    "Switch to dark mode"
                })
                .ghost()
                .w_full()
                .child(track),
            )
            .child(
                action(
                    "system-theme",
                    if system {
                        "Using system theme"
                    } else {
                        "Use system theme"
                    },
                    false,
                    cx,
                    |this, _, cx| {
                        this.command(Command::SetTheme(ThemePreference::System), cx);
                    },
                )
                .ghost()
                .small(),
            )
    }
}
