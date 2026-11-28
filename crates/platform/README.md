# Desktop integration

| Environment | Shortcut | Text delivery |
| --- | --- | --- |
| Windows 11 | The keyboard hook follows the registered chord and emits one press and release. Registered hotkeys detect conflicts. | Standard Edit and RichEdit controls can receive UTF-16 input when their foreground window and focused control still match. Other controls need confirmation or manual paste. Windows integrity restrictions can block input delivery to elevated applications. |
| X11 | Passive grabs account for Caps Lock, Num Lock and Scroll Lock. Detectable repeat and mapping change handling protect the hold sequence. | X11 window focus is insufficient to identify a text field. A caller can request XTEST paste after the user confirms the field, with a second window and modifier check immediately before paste. Known terminals use manual paste. The clipboard offers UTF8_STRING and UTF-8 text and stays owned until another application takes it or SwiftSay exits. Copy and XTEST paste replace the clipboard. |
| GNOME Wayland and KDE Wayland | GlobalShortcuts portal registration and permission are requested asynchronously. If unavailable or declined, assign a compositor shortcut to run `swiftsay --toggle`. The command routes to the running app in the same user session. | Select Copy in SwiftSay, then paste in the editor. The desktop Copy action uses the application clipboard. The standalone platform clipboard helper uses `wl-copy` from `wl-clipboard`. |

For the fallback shortcut, GNOME exposes custom shortcuts in Keyboard settings and KDE exposes command shortcuts in System Settings. Use the full path to the running application binary if the desktop environment cannot find it on PATH.

## Wayland feasibility

| Route | Status |
| --- | --- |
| GlobalShortcuts portal | Probed through session creation. The compositor chooses the final binding after approval. Registration failure and session revocation surface a fallback status. |
| IBus or Fcitx5 text commit | Requires a selected input engine and stable focus identity through the recording and upload. Needs native GTK, Qt and Chromium checks, including coexistence with an existing engine. |
| RemoteDesktop/EIS | Requires consent, plus a reliable target identity and evidence of successful native paste. Needs separate verification on GNOME and KDE. |
| Manual paste | Available through Copy when the compositor supports the installed clipboard client. The user selects the target. |

The implementation environment has GNOME 51, xdg-desktop-portal 1.22.1 and IBus 1.5.35. Its execution sandbox denied access to the user bus and denied binding a replacement Unix socket. KDE and Fcitx5 were unavailable. Consent, revocation, compositor restart, existing input method coexistence, native GTK/Qt commits, and clipboard transfer need live desktop tests.

## Verification

`cargo test -p swiftsay-platform` checks shortcut formatting. On an unrestricted Linux session, also run `cargo test -p swiftsay-platform -- --ignored` to exercise local socket dispatch and instance locking. Check editor insertion with a fixed transcript containing emoji, punctuation and newlines before testing with speech. On Windows, compare native Edit/RichEdit controls and Chromium, including an elevated target. On X11, exercise Caps Lock, modifier release, clipboard competition, focus changes, and terminal recovery. Treat a simulated key sequence or a completed clipboard transfer as evidence of delivery activity. Verify the text in the target editor to establish application coverage.
