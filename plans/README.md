# SwiftSay — Rust desktop dictation architecture plan

Build a fast, low-friction global dictation experience. Focus any text field, hold a configurable shortcut, speak, release, and keep typing after the final transcript appears at the caret. Offer press-once/start, press-again/stop for users who cannot hold a chord. Target native Windows 11 x64 and Linux x86-64 on X11, GNOME Wayland and KDE Wayland first. Track other compositors separately. Team accounts, mobile clients and cloud sync are outside the first release.

## First milestone

Demonstrate one sentence from a real microphone through Groq into a running text editor. Before polishing the UI, run the same experiment on each target desktop using a fixed transcript to isolate insertion failures from network errors. A successful clipboard copy counts as recovery only. Claim automatic insertion for each desktop and application combination only after a real paste or text commit succeeds there.

## Runtime design

Use a Cargo workspace. Pin a tested GPUI and gpui_platform revision from the same Zed commit. Enable both Linux backends. GPUI owns the settings window and recording indicator. A bounded channel carries session events to its UI thread. A single background controller owns capture, network cancellation and delivery. Keep blocking audio conversion, credential access and HTTP work off the render thread. Use Tokio and reqwest for asynchronous vendor calls. Run one process per desktop session so two instances cannot claim a shortcut. [GPUI source](https://github.com/zed-industries/zed/tree/main/crates/gpui)

1. On shortcut activation, allocate a session ID and capture the best target identity the platform exposes. Start audio, then show Listening only after the input device starts. The indicator must leave keyboard focus with the destination.
2. CPAL captures the selected device at its supported native format. Copy samples into a bounded buffer, downmix and resample on a worker, then encode mono 16 kHz PCM16 WAV for batch upload. Bound a session to two minutes initially (about 3.84 MB). Warn before the cap and finalize visibly. Report unplug, overrun, silence and permission failures distinctly.
3. Release or toggle-stop closes capture exactly once. Transcribe on the selected endpoint. Keep interim text in the indicator if a later streaming adapter supplies it. Only a final transcript can enter the target. Escape or explicit Cancel invalidates the session. Discard late results, including after suspend or lock.
4. Default to the provider transcript. Optional cleanup takes text only, uses a separate user-selected model, and returns the raw transcript on timeout, empty output or failure. Preserve names, language, numbers and meaning. Apply explicit dictionary replacements and spoken snippets with whole-phrase matching. Never execute instructions inside dictated text.
5. Deliver once, checking focus and shortcut-modifier release immediately before insertion. A window ID alone cannot distinguish two fields in the same app. Use focused-element identity when available. For ambiguous targets offer user-confirmed delivery or Copy. Partial or uncertain insertion must never auto-retry. Preserve the result in memory until copied or dismissed.

## Platform implementation decisions

| Desktop | Shortcut | Text delivery and proof |
|---|---|---|
| Windows | RegisterHotKey for toggle. Prototype a narrowly filtered low-level keyboard hook for press/release. Detect collisions and suppress repeats. | Prefer SendInput Unicode for compatible controls. Test surrogate pairs, punctuation and multiline content. Keep the HUD non-activating. Detect foreground changes and report restricted or elevated targets. Do not elevate the app. |
| Linux X11 | Use x11rb passive grabs with lock-modifier variants. Handle release, layout change and rebind conflicts. | Serve UTF8_STRING clipboard selection and synthesize paste with XTEST in tested editors. Wait for selection transfer before releasing ownership. Never claim rich clipboard formats can always be restored. Offer explicit Copy for terminals with different bindings. |
| Linux Wayland | Probe GlobalShortcuts portal at runtime and consume Activated/Deactivated. Offer a compositor-configured shortcut invoking a local toggle command when unavailable. | First prototype an IBus or Fcitx5 input-method bridge that commits Unicode to the active input context. Verify activation, focus transitions and actual GTK/Qt/browser coverage. Separately evaluate authorized RemoteDesktop/EIS keyboard events with clipboard transfer if supported. XWayland success cannot certify native clients. Where neither route works, provide a visible manual paste path. |

An input-method bridge may require the user to select an engine and can interfere with an existing multilingual input method. Test switching and coexistence before choosing the default. The Wayland spike must record backend versions, consent prompts, revocation behavior and whether an overlay can appear without activation. Use tray status or a notification if compositor placement cannot preserve focus. Any local toggle IPC must be restricted to the logged-in user. [Global shortcuts portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html) · [Remote desktop portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.RemoteDesktop.html) · [Windows SendInput](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)

## Remote services

Use bring-your-own API keys for the first release. One selected speech provider receives each recording. No backend account is needed. Separate authentication, encoding, supported languages, response parsing, limits and model choices per adapter. Keep a curated default and allow an explicit supported model override. Revalidate model availability during implementation.

| Adapter | Initial request | Expected result |
|---|---|---|
| Groq | Bearer-authenticated multipart POST to https://api.groq.com/openai/v1/audio/transcriptions with file and whisper-large-v3-turbo. Offer whisper-large-v3. | Parse text. Test both model selections. [Groq speech API](https://console.groq.com/docs/speech-to-text) |
| xAI / Grok | Bearer multipart POST to https://api.x.ai/v1/stt with file and grok-voice-transcribe-2.0. | Parse text. Track WebSocket interim results as a later latency improvement. [xAI speech API](https://docs.x.ai/developers/model-capabilities/audio/speech-to-text) |
| OpenAI | Bearer multipart POST to https://api.openai.com/v1/audio/transcriptions with file and gpt-4o-mini-transcribe. | Parse text. Expose compatible model choices per response format. [OpenAI speech guide](https://platform.openai.com/docs/guides/speech-to-text) |
| Deepgram | POST WAV bytes to https://api.deepgram.com/v1/listen with model=nova-3, Token authorization and audio/wav content type. | Extract results.channels[0].alternatives[0].transcript. [Deepgram prerecorded API](https://developers.deepgram.com/reference/speech-to-text/listen-pre-recorded) |

Add vendors through an adapter registry with separate speech and cleanup capabilities. For optional cleanup, begin with the selected Groq chat-completions or xAI text endpoint and a tested model ID from that account. Store separate credential references per origin. A custom OpenAI-compatible speech endpoint requires explicit HTTPS origin and its own credentials. Test the schema before marking it ready. Never forward authorization across redirects. Show authentication, quota, throttling, transport and bad-audio failures separately. Respect Retry-After. After an ambiguous upload timeout, let the user choose whether to retry a potentially billable request. No silent cross-vendor fallback.

## Desktop UI design

- **Recording.** Compact non-activating floating indicator pairing a live audio waveform/level trace with the active state label, elapsed time, and explicit controls. Release ends hold mode; toggle mode exposes Stop. Show transcribing state once the microphone closes.
- **History.** Each row shows date, duration, a short preview, and Copy in opt-in local history. Selecting an entry expands the full transcript, alongside delete-one and clear-all actions.
- **Settings.** Group microphone and shortcut controls under Dictation, then provider, model, and credential storage under Providers, with inline Test actions next to each setting and a clear reset action.

First-run flow selects microphone with live level, connects a provider, binds a shortcut, then asks the user to dictate into a sample field and an external editor. Name the recipient before the first audio upload. Label capability failures with the specific recovery action. Use keyboard navigation, screen-reader names, scale-aware layouts, reduced motion and state text alongside color.

## Persistence and verification

Store non-secret settings in a versioned per-user configuration with atomic writes. Store secrets in Windows Credential Manager or Linux Secret Service. If locked or unavailable, offer session-only credentials. Default history off and discard raw audio after completion or dismissal. Keep retry audio in memory with an explicit expiry. Optional history uses a local SQLite database with a visible retention setting. Record timings and categorical errors without audio, text, window titles or authorization headers.

Use a mock microphone, deterministic provider and recording target in CI. Exercise actual keyboards, microphones and editors on physical or interactive test machines. For each supported platform try a native editor, Chromium textarea and Electron editor. On Wayland record native versus XWayland explicitly. Cover non-Latin text, emoji, rapid repeat, focus change during upload, clipboard ownership change, revoked permissions, missing keyring, 401, 429, disconnect and slow responses. Gate release on zero duplicate inserts and zero observed wrong-target inserts across this matrix. Measure median and p95 from press to capture and release to insertion over 30 five-second clips per provider. Initial engineering targets are 150 ms to begin capture and 2 s median release-to-insert on a documented network. Publish measurements and supported modes per environment.

## Module breakdown

Each task below owns its listed paths in the workspace. Task 01 establishes workspace members and shared contracts before parallel crate implementation. Mock-based tests run without vendor credentials, while live desktop checks verify hardware, portals, and external editors.

- [01. Workspace and contracts](tasks/01.md) — depends on none.
- [02. Session controller](tasks/02.md) — depends on 01.
- [03. Audio capture](tasks/03.md) — depends on 01.
- [04. Windows integration](tasks/04.md) — depends on 01.
- [05. X11 integration](tasks/05.md) — depends on 01.
- [06. Wayland feasibility and backend](tasks/06.md) — depends on 01.
- [07. Groq vertical slice adapter](tasks/07.md) — depends on 01.
- [08. Credentials and preferences](tasks/08.md) — depends on 01.
- [09. First usable application](tasks/09.md) — depends on 02,03,04,05,07,08.
- [10. xAI speech adapter](tasks/10.md) — depends on 07.
- [11. Additional speech providers](tasks/11.md) — depends on 07.
- [12. Cleanup and vocabulary](tasks/12.md) — depends on 01,07.
- [13. GPUI views and onboarding](tasks/13.md) — depends on 01,08.
- [14. Integration and release](tasks/14.md) — depends on 06,09,10,11,12,13.
