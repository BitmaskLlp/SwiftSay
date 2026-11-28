mod controller;
mod views;

use gpui::{App, AppContext, Application, Bounds, WindowBounds, WindowOptions, px, size};
use gpui_component::Root;

const APP_ID: &str = "in.bitmask.SwiftSay";

fn main() -> std::process::ExitCode {
    if let Some(argument) = std::env::args().nth(1) {
        return match argument.as_str() {
            "--toggle" => toggle(),
            "--version" => {
                println!("SwiftSay {}", env!("CARGO_PKG_VERSION"));
                std::process::ExitCode::SUCCESS
            }
            _ => {
                eprintln!("Usage: swiftsay [--toggle | --version]");
                std::process::ExitCode::FAILURE
            }
        };
    }

    #[cfg(target_os = "linux")]
    if let Err(message) = check_display() {
        eprintln!("{message}");
        return std::process::ExitCode::FAILURE;
    }

    let exit_code = std::rc::Rc::new(std::cell::Cell::new(std::process::ExitCode::SUCCESS));
    let startup_result = exit_code.clone();
    Application::new().run(move |cx: &mut App| {
        gpui_component::init(cx);
        let bounds = Bounds::centered(None, size(px(990.), px(720.)), cx);
        let wayland = cx.compositor_name() == "Wayland";
        let result = cx.open_window(
            WindowOptions {
                app_id: Some(APP_ID.into()),
                window_decorations: wayland.then_some(gpui::WindowDecorations::Client),
                window_background: if wayland {
                    gpui::WindowBackgroundAppearance::Transparent
                } else {
                    gpui::WindowBackgroundAppearance::Opaque
                },
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(660.), px(470.))),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("SwiftSay".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |window, cx| {
                let desktop = cx.new(|cx| views::Desktop::new(window, cx));
                cx.new(|cx| Root::new(desktop, window, cx))
            },
        );
        match result {
            Ok(main) => cx
                .on_window_closed(move |cx| {
                    if main.read(cx).is_err() {
                        cx.quit();
                    }
                })
                .detach(),
            Err(error) => {
                eprintln!("SwiftSay could not open its window: {error}");
                startup_result.set(std::process::ExitCode::FAILURE);
                cx.quit();
                return;
            }
        }
        cx.activate(true);
    });
    exit_code.get()
}

#[cfg(target_os = "linux")]
fn check_display() -> Result<(), &'static str> {
    use std::{env, os::unix::net::UnixStream, path::PathBuf};

    if env::var_os("WAYLAND_SOCKET").is_some() {
        return Ok(());
    }
    if let Some(display) = env::var_os("WAYLAND_DISPLAY").filter(|name| !name.is_empty()) {
        let display = PathBuf::from(display);
        let socket = if display.is_absolute() {
            display
        } else {
            let runtime = env::var_os("XDG_RUNTIME_DIR").ok_or(
                "SwiftSay could not locate your Wayland session. Open it from your desktop.",
            )?;
            PathBuf::from(runtime).join(display)
        };
        return UnixStream::connect(socket).map(|_| ()).map_err(|_| {
            "SwiftSay could not connect to your Wayland session. Open it from your desktop and check display access."
        });
    }
    if env::var_os("DISPLAY").is_none_or(|value| value.is_empty()) {
        return Err("SwiftSay needs an active Wayland or X11 desktop. Open it from your desktop.");
    }
    Ok(())
}

fn toggle() -> std::process::ExitCode {
    match swiftsay_platform::send_toggle() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}
