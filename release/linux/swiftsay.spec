Name:           swiftsay
Version:        0.1.1
Release:        1%{?dist}
Summary:        Native desktop voice dictation with user-selected speech providers

License:        MIT
ExclusiveArch:  x86_64

BuildRequires:  cargo
BuildRequires:  alsa-lib-devel
BuildRequires:  fontconfig-devel
BuildRequires:  freetype-devel
BuildRequires:  wayland-devel
BuildRequires:  libxkbcommon-devel
BuildRequires:  libxkbcommon-x11-devel
BuildRequires:  libxcb-devel
BuildRequires:  openssl-devel
BuildRequires:  vulkan-loader-devel

Requires:       libwayland-client%{?_isa}
Requires:       fontconfig%{?_isa}
Requires:       freetype%{?_isa}
Requires:       vulkan-loader%{?_isa}
Recommends:     libsecret
Recommends:     libnotify
Recommends:     xdg-desktop-portal
Recommends:     wl-clipboard

%description
SwiftSay is a native GPUI desktop voice dictation app for Linux. Hold a
configurable global shortcut while speaking (or switch to toggle mode) to
transcribe audio with your chosen provider (Groq, OpenAI, Deepgram, xAI, or
custom) using a lightweight floating waveform overlay.

%build
cargo build --locked --release -p swiftsay

%install
install -Dm755 target/release/swiftsay %{buildroot}%{_bindir}/swiftsay
install -Dm644 release/linux/in.bitmask.SwiftSay.desktop \
  %{buildroot}%{_datadir}/applications/in.bitmask.SwiftSay.desktop
for size in 16 24 32 48 64 128 256 512; do
  install -Dm644 "release/icons/hicolor/${size}x${size}/apps/in.bitmask.SwiftSay.png" \
    "%{buildroot}%{_datadir}/icons/hicolor/${size}x${size}/apps/in.bitmask.SwiftSay.png"
done
install -Dm644 release/icons/hicolor/256x256/apps/in.bitmask.SwiftSay.png \
  %{buildroot}%{_datadir}/pixmaps/in.bitmask.SwiftSay.png

%files
%{_bindir}/swiftsay
%{_datadir}/applications/in.bitmask.SwiftSay.desktop
%{_datadir}/icons/hicolor/*/apps/in.bitmask.SwiftSay.png
%{_datadir}/pixmaps/in.bitmask.SwiftSay.png

%changelog
* Thu Dec 03 2026 SwiftSay Maintainers - 0.1.1-1
- Use Shift+Insert with dual CLIPBOARD/PRIMARY selections for Wayland/X11 and Windows terminal auto-paste compatibility (fixes Codex CLI Ctrl+V image paste conflict)

* Sat Nov 28 2026 SwiftSay Maintainers - 0.1.0-1
- Initial Fedora RPM package with Wayland GlobalShortcuts, floating overlay, and performance optimizations
