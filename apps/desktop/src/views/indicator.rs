use gpui::{
    Bounds, ClipboardItem, MouseButton, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, point, size,
};
use swiftsay_platform::{Backend, Overlay, OverlayState};

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    Listening,
    Limit,
    Processing,
    Final,
    Error,
}

impl Phase {
    fn of(status: &Status) -> Self {
        match status {
            Status::Ready => Self::Idle,
            Status::Listening {
                near_limit: true, ..
            } => Self::Limit,
            Status::Listening { .. } => Self::Listening,
            Status::Processing => Self::Processing,
            Status::Final { .. } => Self::Final,
            Status::Error { .. } => Self::Error,
        }
    }
}

#[derive(Default)]
pub(super) struct Indicator {
    native: Option<Overlay>,
    native_initialized: bool,
    popup: Option<WindowHandle<Hud>>,
    notified: Option<Phase>,
    popup_failed: bool,
}

impl Indicator {
    pub fn sync(
        &mut self,
        snapshot: &Snapshot,
        controller: &Controller,
        window: &Window,
        cx: &mut Context<Desktop>,
    ) {
        if !self.native_initialized {
            self.native_initialized = true;
            self.native = Overlay::start();
        }

        let phase = Phase::of(&snapshot.status);
        if let Some(overlay) = &self.native {
            let state = match &snapshot.status {
                Status::Listening {
                    seconds,
                    level,
                    near_limit,
                } => OverlayState::Listening {
                    seconds: *seconds,
                    level: *level,
                    near_limit: *near_limit,
                },
                Status::Processing => OverlayState::Processing,
                // Once transcription finishes and pastes (or returns to Ready),
                // remove the overlay immediately with no lingering "OK" pill or copy notification.
                Status::Ready | Status::Final { .. } | Status::Error { .. } => OverlayState::Hidden,
            };
            overlay.update(state);
            if matches!(
                phase,
                Phase::Idle | Phase::Listening | Phase::Limit | Phase::Processing
            ) {
                self.notified = None;
            } else if !window.is_window_active()
                && phase == Phase::Error
                && self.notified != Some(phase)
            {
                self.notified = Some(phase);
                notify(phase);
            }
            return;
        }

        let show_overlay = match phase {
            Phase::Listening | Phase::Limit | Phase::Processing => true,
            Phase::Final | Phase::Error => !window.is_window_active(),
            Phase::Idle => false,
        };

        let passive_popup = matches!(snapshot.backend, Some(Backend::X11 | Backend::Windows));

        if (!show_overlay || !passive_popup)
            && let Some(popup) = self.popup.take()
        {
            let _ = popup.update(cx, |_, window, _| window.remove_window());
        }
        if !show_overlay {
            self.notified = None;
            self.popup_failed = false;
            return;
        }

        if passive_popup && !self.popup_failed {
            if let Some(popup) = self.popup {
                if popup
                    .update(cx, |hud, _, cx| {
                        hud.refresh(snapshot.status.clone(), cx);
                    })
                    .is_err()
                {
                    self.popup = None;
                    self.popup_failed = true;
                }
                return;
            }
            let hud_size = size(px(348.), px(62.));
            let origin = window
                .display(cx)
                .map(|display| {
                    let display = display.bounds();
                    point(
                        display.center().x - hud_size.width / 2.,
                        display.bottom() - hud_size.height - px(44.),
                    )
                })
                .unwrap_or_else(|| point(px(40.), px(40.)));
            let window_options = WindowOptions {
                app_id: Some(crate::APP_ID.into()),
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, hud_size))),
                window_min_size: Some(hud_size),
                window_background: WindowBackgroundAppearance::Opaque,
                kind: WindowKind::PopUp,
                titlebar: None,
                focus: false,
                show: snapshot.backend != Some(Backend::Windows),
                is_movable: false,
                is_resizable: false,
                ..Default::default()
            };
            let initial_status = snapshot.status.clone();
            let hud_controller = controller.clone();
            match cx.open_window(window_options, |_, cx| {
                cx.new(|_| Hud {
                    status: initial_status,
                    controller: hud_controller,
                    tick: 0,
                })
            }) {
                Ok(popup) => {
                    #[cfg(windows)]
                    if !show_windows(popup, window, cx) {
                        let _ = popup.update(cx, |_, window, _| window.remove_window());
                        self.popup_failed = true;
                        return;
                    }
                    self.popup = Some(popup);
                    return;
                }
                Err(_) => self.popup_failed = true,
            }
        }
        if !window.is_window_active() && self.notified != Some(phase) {
            self.notified = Some(phase);
            notify(phase);
        }
    }
}

#[cfg(windows)]
fn show_windows(popup: WindowHandle<Hud>, main: &Window, cx: &mut App) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    fn hwnd(window: &Window) -> Option<isize> {
        match HasWindowHandle::window_handle(window).ok()?.as_raw() {
            RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
            _ => None,
        }
    }
    let Some(main_handle) = hwnd(main) else {
        return false;
    };
    let scale = main.scale_factor();
    popup
        .update(cx, |_, window, _| {
            hwnd(window).is_some_and(|popup| {
                swiftsay_platform::show_passive_popup(
                    popup,
                    main_handle,
                    (348. * scale) as i32,
                    (62. * scale) as i32,
                )
                .is_ok()
            })
        })
        .unwrap_or_default()
}

fn notify(phase: Phase) {
    #[cfg(target_os = "linux")]
    {
        let message = match phase {
            Phase::Idle => return,
            Phase::Listening => "Listening",
            Phase::Limit => "Recording ends at two minutes",
            Phase::Processing => "Transcribing · Microphone off",
            Phase::Final => "Transcript ready · Open SwiftSay to copy it",
            Phase::Error => "Dictation needs attention · Open SwiftSay for details",
        };
        std::thread::spawn(move || {
            let _ = std::process::Command::new("notify-send")
                .args([
                    "--app-name=SwiftSay",
                    "--icon=in.bitmask.SwiftSay",
                    "--expire-time=3000",
                    "SwiftSay",
                    message,
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        });
    }
    #[cfg(not(target_os = "linux"))]
    let _ = phase;
}

struct Hud {
    status: Status,
    controller: Controller,
    tick: u64,
}

impl Hud {
    fn refresh(&mut self, status: Status, cx: &mut Context<Self>) {
        let animating = matches!(status, Status::Listening { .. } | Status::Processing);
        if self.status != status || animating {
            self.status = status;
            if animating {
                self.tick = self.tick.wrapping_add(1);
            }
            cx.notify();
        }
    }
}

fn hud_waveform(level: f32, tick: u64, processing: bool, bar_color: u32) -> gpui::Div {
    const BARS: usize = 13;
    const ENVELOPE: [f32; BARS] = [
        0.30, 0.48, 0.68, 0.84, 0.95, 1.0, 0.92, 1.0, 0.95, 0.84, 0.68, 0.48, 0.30,
    ];
    let phase = tick as f32 * 0.48;
    let voice = level.clamp(0.0, 1.0).sqrt();

    div().flex().items_center().gap(px(3.)).h(px(26.)).children(
        ENVELOPE.into_iter().enumerate().map(|(index, envelope)| {
            let wave = (phase + index as f32 * 0.65).sin() * 0.5 + 0.5;
            let height = if processing {
                4. + 10. * envelope * wave
            } else {
                // Keep a gentle breathing floor so the user knows the mic is live,
                // and expand dynamically with real microphone input.
                let energy = (0.14 + 0.12 * wave + voice * (0.58 + 0.42 * wave)).clamp(0.0, 1.0);
                3. + 22. * envelope * energy
            };
            div()
                .w(px(3.))
                .h(px(height))
                .rounded_full()
                .bg(rgb(bar_color))
        }),
    )
}

fn status_dot(core: u32, halo: u32, pulse: bool) -> gpui::Div {
    let halo_size = if pulse { px(16.) } else { px(13.) };
    div()
        .w(px(18.))
        .h(px(18.))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(halo_size)
                .h(halo_size)
                .rounded_full()
                .bg(rgb(halo))
                .flex()
                .items_center()
                .justify_center()
                .child(div().w(px(8.)).h(px(8.)).rounded_full().bg(rgb(core))),
        )
}

fn hud_button(
    id: &'static str,
    label: &'static str,
    accent: bool,
    cx: &Context<Hud>,
    on_click: impl Fn(&mut Hud, &mut Window, &mut Context<Hud>) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let (bg, fg, border) = if accent {
        (0x365f43, 0xf4f7f1, 0x4b7f5b)
    } else {
        (0x232d26, 0xcbd6ce, 0x334237)
    };
    let listener =
        cx.listener(move |this, _: &gpui::ClickEvent, window, cx| on_click(this, window, cx));
    div()
        .id(id)
        .px(px(10.))
        .py_1()
        .rounded_full()
        .bg(rgb(bg))
        .border_1()
        .border_color(rgb(border))
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(fg))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            listener(event, window, cx);
        })
        .child(label)
}

impl Render for Hud {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pulse = (self.tick / 4).is_multiple_of(2);
        let (border_color, body) = match &self.status {
            Status::Listening {
                seconds,
                level,
                near_limit,
            } => {
                let (dot_core, dot_halo, wave_color, border, label) = if *near_limit {
                    (0xf59e0b, 0x4c3511, 0xfbbf24, 0x6b4f1d, "Ending soon")
                } else {
                    (0xf05252, 0x4c1d1d, 0x9dc8a3, 0x304535, "Listening")
                };
                (
                    border,
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .gap_3()
                        .child(status_dot(dot_core, dot_halo, pulse))
                        .child(hud_waveform(*level, self.tick, false, wave_color))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xf4f7f1))
                                        .child(label),
                                )
                                .child(div().text_xs().text_color(rgb(0x9fb0a3)).child(format!(
                                    "{:02}:{:02}",
                                    seconds / 60,
                                    seconds % 60
                                ))),
                        )
                        .child(hud_button("hud-stop", "Stop", true, cx, |this, _, _| {
                            let _ = this.controller.send(Command::Stop);
                        }))
                        .child(hud_button("hud-cancel", "×", false, cx, |this, _, _| {
                            let _ = this.controller.send(Command::Cancel);
                        })),
                )
            }
            Status::Processing => (
                0x304535,
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .gap_3()
                    .child(status_dot(0x86efac, 0x223b2b, pulse))
                    .child(hud_waveform(0.0, self.tick, true, 0x86efac))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xf4f7f1))
                                    .child("Transcribing"),
                            )
                            .child(div().text_xs().text_color(rgb(0x9fb0a3)).child("Mic off")),
                    )
                    .child(hud_button("hud-cancel", "×", false, cx, |this, _, _| {
                        let _ = this.controller.send(Command::Cancel);
                    })),
            ),
            Status::Final { text, confirm, .. } => {
                let transcript = text.clone();
                (
                    0x365f43,
                    div()
                        .flex()
                        .items_center()
                        .w_full()
                        .gap_3()
                        .child(status_dot(0x4ade80, 0x1e3a26, false))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .text_color(rgb(0xf4f7f1))
                                        .child("Transcript ready"),
                                )
                                .child(div().text_xs().text_color(rgb(0x9fb0a3)).child(
                                    if *confirm {
                                        "Repeat shortcut to insert"
                                    } else {
                                        "Click Copy or open SwiftSay"
                                    },
                                )),
                        )
                        .child(hud_button(
                            "hud-copy",
                            "Copy",
                            true,
                            cx,
                            move |this, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    transcript.clone(),
                                ));
                                let _ = this.controller.send(Command::Dismiss);
                            },
                        ))
                        .child(hud_button("hud-dismiss", "×", false, cx, |this, _, _| {
                            let _ = this.controller.send(Command::Dismiss);
                        })),
                )
            }
            Status::Error { .. } => (
                0x6e2e24,
                div()
                    .flex()
                    .items_center()
                    .w_full()
                    .gap_3()
                    .child(status_dot(0xf87171, 0x4c1d1d, false))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(rgb(0xffd7ce))
                                    .child("Dictation needs attention"),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0xd4aba2))
                                    .child("Open SwiftSay for details"),
                            ),
                    )
                    .child(hud_button("hud-dismiss", "×", false, cx, |this, _, _| {
                        let _ = this.controller.send(Command::Dismiss);
                    })),
            ),
            Status::Ready => (
                0x304535,
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w_full()
                    .text_sm()
                    .text_color(rgb(0xf4f7f1))
                    .child("Ready"),
            ),
        };

        div()
            .id("hud-pill")
            .w(px(348.))
            .h(px(62.))
            .px_4()
            .flex()
            .items_center()
            .bg(rgb(0x141b16))
            .border_1()
            .border_color(rgb(border_color))
            .text_color(rgb(0xf4f7f1))
            .child(body)
    }
}
