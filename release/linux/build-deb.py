#!/usr/bin/env python3
"""Create a Debian preview package from an already-built Linux executable."""

import argparse
import io
import re
import stat
import subprocess
import tarfile
from pathlib import Path


def archive(files):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:xz") as tar:
        for name, contents, mode in files:
            info = tarfile.TarInfo(name)
            info.size = len(contents)
            info.mode = mode
            tar.addfile(info, io.BytesIO(contents))
    return buffer.getvalue()


def deb_member(name, data):
    header = f"{name + '/':16}{0:<12}{0:<6}{0:<6}{'100644':<8}{len(data):<10}`\n"
    return header.encode("ascii") + data + (b"\n" if len(data) % 2 else b"")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftsay"))
    parser.add_argument("--version", default="0.1.0~preview1")
    parser.add_argument("--output", type=Path, default=Path("release/dist"))
    arguments = parser.parse_args()
    if not re.fullmatch(r"[0-9][A-Za-z0-9.+~:-]*", arguments.version):
        parser.error("Enter a valid Debian version.")
    if not arguments.binary.is_file() or not arguments.binary.stat().st_mode & stat.S_IXUSR:
        parser.error("Build the Linux executable or point --binary to an executable file.")
    executable = arguments.binary.read_bytes()
    if executable[:6] != b"\x7fELF\x02\x01" or executable[18:20] != b"\x3e\x00":
        parser.error("The package requires a Linux x86-64 ELF executable.")

    versions = subprocess.check_output(["readelf", "--version-info", arguments.binary], text=True)
    glibc_versions = re.findall(r"\bGLIBC_(\d+)\.(\d+)\b", versions)
    glibc = max((tuple(map(int, v)) for v in glibc_versions), default=(2, 39))
    minimum_glibc = ".".join(map(str, glibc))
    root = Path(__file__).parent
    control = (
        "Package: swiftsay\n"
        f"Version: {arguments.version}\n"
        "Architecture: amd64\n"
        "Section: utils\n"
        "Priority: optional\n"
        "Maintainer: SwiftSay maintainers\n"
        f"Depends: libc6 (>= {minimum_glibc}), libgcc-s1, libasound2t64 | libasound2, libxkbcommon0, libxkbcommon-x11-0, libxcb1, "
        "libwayland-client0, libfontconfig1, libfreetype6, libvulkan1\n"
        "Recommends: libsecret-tools, libnotify-bin, xdg-desktop-portal\n"
        "Description: Desktop dictation with a user-selected speech provider\n"
        " Preview build. Dictate with a microphone and paste the finished transcript.\n"
    ).encode()
    icons_root = root.parent / "icons" / "hicolor"
    data_files = [
        ("./usr/bin/swiftsay", executable, 0o755),
        (
            "./usr/share/applications/in.bitmask.SwiftSay.desktop",
            (root / "in.bitmask.SwiftSay.desktop").read_bytes(),
            0o644,
        ),
        (
            "./usr/share/pixmaps/in.bitmask.SwiftSay.png",
            (icons_root / "256x256" / "apps" / "in.bitmask.SwiftSay.png").read_bytes(),
            0o644,
        ),
    ]
    for size in (16, 24, 32, 48, 64, 128, 256, 512):
        data_files.append((
            f"./usr/share/icons/hicolor/{size}x{size}/apps/in.bitmask.SwiftSay.png",
            (icons_root / f"{size}x{size}" / "apps" / "in.bitmask.SwiftSay.png").read_bytes(),
            0o644,
        ))
    members = [
        ("debian-binary", b"2.0\n"),
        ("control.tar.xz", archive([("./control", control, 0o644)])),
        ("data.tar.xz", archive(data_files)),
    ]
    arguments.output.mkdir(parents=True, exist_ok=True)
    target = arguments.output / f"swiftsay_{arguments.version.replace(':', '%3a')}_amd64.deb"
    with target.open("wb") as output:
        output.write(b"!<arch>\n")
        for name, data in members:
            output.write(deb_member(name, data))
    print(target)


if __name__ == "__main__":
    main()
