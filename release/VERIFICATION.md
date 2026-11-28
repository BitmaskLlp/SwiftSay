# Preview verification

Treat these builds as previews until the editor and provider matrix has been exercised on interactive desktops.

| Area | Result |
| --- | --- |
| Workspace | Linux executable built. Formatting, Clippy, and 25 automated tests passed. The Unix socket test requires permission to bind a local socket and was skipped. |
| Provider transport | Mock service tests for authorization, multipart and binary upload, model selection, throttling, redirects, response parsing, timeout and cancellation. |
| Audio and storage | PCM WAV fixtures, capture bounds, settings migration and credential/history handling covered by unit tests. Physical microphone and keyring checks pending. |
| Linux package | x86-64 preview package built from the stripped development executable. Archive extraction, desktop entry, executable version and display-access error reporting verified. This local artifact requires glibc 2.44. |
| Windows | Platform backend cross-checked for Windows x64. The full desktop build requires uncached Windows dependencies. Installer execution and native editor insertion remain pending. |
| X11 | Backend compiles. Keyboard grabs, target confirmation and selection transfer still need live testing. |
| Wayland | GlobalShortcuts client and local-toggle fallback compile. Consent, revocation, GNOME/KDE differences, native focus and IME/EIS still need live testing. |
| Live providers and latency | Pending a real microphone, vendor credentials, interactive desktops and a documented network. No latency figures collected. |

This sandbox denied access to the active Wayland, X11, and D-Bus session sockets. Its visible host reported GNOME 51.0 and xdg-desktop-portal 1.22.1. That identifies the host environment, without certifying portal behavior.

For each target desktop, try a native editor, a Chromium text area, and an Electron editor. Confirm insertion with emoji, accented and non-Latin text, and multiline content. Exercise focus changes, cancellation, rapid presses, system lock, suspend and clipboard contention. Record whether each Linux application is native Wayland or XWayland. Before promoting an insertion path, verify zero wrong-target and duplicate inserts. Measure press-to-capture and release-to-insert median and p95 over 30 five-second microphone clips per provider. See the [full acceptance matrix](../plans/README.md).

Set `SWIFTSAY_TIMINGS=1` to print elapsed milliseconds for activation-to-capture and release-to-transcript or release-to-input-sent. Compare the latter with the time the text actually appears in the target editor. The diagnostic output excludes transcript, recording, credentials, and window identity.

The local Linux checks ran with `cargo fmt --all --check`, `cargo clippy --offline --locked --workspace --all-targets -- -D warnings`, `cargo test --offline --locked --workspace`, and `cargo build --offline --locked -p swiftsay`. The host had the xkbcommon X11 runtime library without its development linker name. The build used a temporary linker path for the installed SONAME and a writable temporary C compiler cache. The native build instructions list the development package for a standard setup.
