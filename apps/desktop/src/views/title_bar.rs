use gpui::{AnyElement, Context, IntoElement, MouseButton, Window};
use gpui_component::InteractiveElementExt as _;

use super::*;

impl Desktop {
    pub(super) fn title_bar(&self, window: &Window, cx: &Context<Self>) -> Option<AnyElement> {
        if cx.compositor_name() != "Wayland"
            || !matches!(
                window.window_decorations(),
                gpui::Decorations::Client { .. }
            )
        {
            return None;
        }

        let controls = window.window_controls();
        let drag_region = div()
            .id("title-drag-region")
            .flex_1()
            .h_full()
            .flex()
            .items_center()
            .px_4()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .child("SwiftSay")
            .when(controls.maximize, |region| {
                region.on_double_click(cx.listener(|this, _, window, cx| {
                    this.title_drag_pending = false;
                    cx.stop_propagation();
                    window.zoom_window();
                    window.refresh();
                }))
            })
            .when(controls.window_menu, |region| {
                region.on_mouse_down(MouseButton::Right, |event, window, cx| {
                    cx.stop_propagation();
                    window.show_window_menu(event.position);
                })
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.title_drag_pending = true;
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down_out(cx.listener(|this, _, _, _| {
                this.title_drag_pending = false;
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.title_drag_pending = false;
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, window, _| {
                    if std::mem::take(&mut this.title_drag_pending)
                        && event.pressed_button == Some(MouseButton::Left)
                    {
                        window.start_window_move();
                    }
                }),
            );

        let maximize_symbol = if window.is_maximized() { "❐" } else { "□" };
        let hover_bg = color(cx, TINT);
        let active_bg = color(cx, LINE);
        let close_hover_bg = color(cx, ERROR);
        let close_hover_fg = color(cx, SURFACE);

        let control = |id: &'static str,
                       symbol: &'static str,
                       danger: bool,
                       on_click: fn(&mut Window, &mut App)| {
            div()
                .id(id)
                .w(px(40.))
                .h_full()
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_sm()
                .text_color(color(cx, INK))
                .hover(move |style| {
                    if danger {
                        style.bg(close_hover_bg).text_color(close_hover_fg)
                    } else {
                        style.bg(hover_bg)
                    }
                })
                .active(move |style| {
                    if danger {
                        style.bg(close_hover_bg).text_color(close_hover_fg)
                    } else {
                        style.bg(active_bg)
                    }
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        this.title_drag_pending = false;
                        window.prevent_default();
                        cx.stop_propagation();
                    }),
                )
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_click(window, cx);
                })
                .child(symbol)
        };

        Some(
            div()
                .h(px(38.))
                .w_full()
                .flex()
                .flex_none()
                .items_center()
                .text_sm()
                .text_color(color(cx, INK))
                .bg(color(cx, SIDEBAR))
                .border_b_1()
                .border_color(color(cx, LINE))
                .child(drag_region)
                .when(controls.minimize, |bar| {
                    bar.child(control("window-minimize", "−", false, |window, _| {
                        window.minimize_window();
                        window.refresh();
                    }))
                })
                .when(controls.maximize, |bar| {
                    bar.child(control(
                        "window-maximize",
                        maximize_symbol,
                        false,
                        |window, _| {
                            window.zoom_window();
                            window.refresh();
                        },
                    ))
                })
                .child(control("window-close", "×", true, |window, cx| {
                    window.remove_window();
                    cx.quit();
                }))
                .into_any_element(),
        )
    }
}
