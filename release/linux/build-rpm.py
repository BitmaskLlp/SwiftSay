#!/usr/bin/env python3
"""Create a Fedora x86_64 RPM package from an already-built Linux executable."""

import argparse
import hashlib
import os
import re
import socket
import stat
import struct
import subprocess
import time
from pathlib import Path

# RPM header data types
RPM_INT16_TYPE = 3
RPM_INT32_TYPE = 4
RPM_STRING_TYPE = 6
RPM_BIN_TYPE = 7
RPM_STRING_ARRAY_TYPE = 8
RPM_I18NSTRING_TYPE = 9

# RPM dependency flags
RPMSENSE_LESS = 1 << 1
RPMSENSE_GREATER = 1 << 2
RPMSENSE_EQUAL = 1 << 3
RPMSENSE_RPMLIB = 1 << 24

# Signature tags
RPMSIGTAG_HEADERSIGNATURES = 62
RPMSIGTAG_SHA1 = 269
RPMSIGTAG_SHA256 = 273
RPMSIGTAG_SIZE = 1000
RPMSIGTAG_MD5 = 1004
RPMSIGTAG_PAYLOADSIZE = 1007

# Header tags
RPMTAG_HEADERIMMUTABLE = 63
RPMTAG_HEADERI18NTABLE = 100
RPMTAG_NAME = 1000
RPMTAG_VERSION = 1001
RPMTAG_RELEASE = 1002
RPMTAG_SUMMARY = 1004
RPMTAG_DESCRIPTION = 1005
RPMTAG_BUILDTIME = 1006
RPMTAG_BUILDHOST = 1007
RPMTAG_SIZE = 1009
RPMTAG_LICENSE = 1014
RPMTAG_GROUP = 1016
RPMTAG_OS = 1021
RPMTAG_ARCH = 1022
RPMTAG_POSTIN = 1024
RPMTAG_POSTUN = 1026
RPMTAG_FILESIZES = 1028
RPMTAG_FILEMODES = 1030
RPMTAG_FILERDEVS = 1033
RPMTAG_FILEMTIMES = 1034
RPMTAG_FILEDIGESTS = 1035
RPMTAG_FILELINKTOS = 1036
RPMTAG_FILEFLAGS = 1037
RPMTAG_FILEUSERNAME = 1039
RPMTAG_FILEGROUPNAME = 1040
RPMTAG_FILEVERIFYFLAGS = 1045
RPMTAG_PROVIDENAME = 1047
RPMTAG_REQUIREFLAGS = 1048
RPMTAG_REQUIRENAME = 1049
RPMTAG_REQUIREVERSION = 1050
RPMTAG_POSTINPROG = 1086
RPMTAG_POSTUNPROG = 1088
RPMTAG_PROVIDEFLAGS = 1112
RPMTAG_PROVIDEVERSION = 1113
RPMTAG_DIRINDEXES = 1116
RPMTAG_BASENAMES = 1117
RPMTAG_DIRNAMES = 1118
RPMTAG_PAYLOADFORMAT = 1124
RPMTAG_PAYLOADCOMPRESSOR = 1125
RPMTAG_PAYLOADFLAGS = 1126
RPMTAG_FILEDIGESTALGO = 5011
RPMTAG_RECOMMENDNAME = 5046
RPMTAG_RECOMMENDVERSION = 5047
RPMTAG_RECOMMENDFLAGS = 5048
RPMTAG_ENCODING = 5062
RPMTAG_PAYLOADSHA256 = 5092
RPMTAG_PAYLOADSHA256ALGO = 5093
RPMTAG_PAYLOADSHA256ALT = 5097


def detect_dist_tag() -> str:
    os_release = Path("/etc/os-release")
    if os_release.is_file():
        text = os_release.read_text(encoding="utf-8", errors="ignore")
        id_match = re.search(r'^ID="?([^"\n]+)"?', text, re.MULTILINE)
        ver_match = re.search(r'^VERSION_ID="?([^"\n]+)"?', text, re.MULTILINE)
        if id_match and ver_match and id_match.group(1) == "fedora":
            return f"fc{ver_match.group(1)}"
    return "fc45"


def encode_header(entries: list[tuple[int, int, object]], region_tag: int) -> bytes:
    """Encode an RPM header with an immutable region trailer."""
    entries = sorted(entries, key=lambda item: item[0])
    index_records: list[tuple[int, int, int, int]] = []
    store = bytearray()

    for tag, dtype, value in entries:
        if dtype == RPM_INT16_TYPE:
            while len(store) % 2:
                store.append(0)
            offset = len(store)
            items = value if isinstance(value, (list, tuple)) else [value]
            for item in items:
                store.extend(struct.pack(">H", item & 0xFFFF))
            count = len(items)
        elif dtype == RPM_INT32_TYPE:
            while len(store) % 4:
                store.append(0)
            offset = len(store)
            items = value if isinstance(value, (list, tuple)) else [value]
            for item in items:
                store.extend(struct.pack(">I", item & 0xFFFFFFFF))
            count = len(items)
        elif dtype == RPM_STRING_TYPE:
            offset = len(store)
            store.extend(value.encode("utf-8") + b"\x00")
            count = 1
        elif dtype in (RPM_STRING_ARRAY_TYPE, RPM_I18NSTRING_TYPE):
            offset = len(store)
            items = value if isinstance(value, (list, tuple)) else [value]
            for item in items:
                store.extend(item.encode("utf-8") + b"\x00")
            count = len(items)
        elif dtype == RPM_BIN_TYPE:
            offset = len(store)
            store.extend(value)
            count = len(value)
        else:
            raise ValueError(f"Unsupported RPM header type: {dtype}")

        index_records.append((tag, dtype, offset, count))

    total_entries = len(index_records) + 1
    region_offset = len(store)
    # Immutable region trailer points backward across all entries (including itself).
    store.extend(struct.pack(">iiiI", region_tag, RPM_BIN_TYPE, -(total_entries * 16), 16))

    header = bytearray(b"\x8e\xad\xe8\x01\x00\x00\x00\x00")
    header.extend(struct.pack(">II", total_entries, len(store)))
    header.extend(struct.pack(">IIII", region_tag, RPM_BIN_TYPE, region_offset, 16))
    for tag, dtype, offset, count in index_records:
        header.extend(struct.pack(">IIII", tag, dtype, offset, count))
    header.extend(store)
    return bytes(header)


def build_cpio_newc(files: list[tuple[str, bytes, int, int]]) -> bytes:
    """Build an SVR4 newc (070701) CPIO archive."""
    out = bytearray()
    for ino, (path, data, mode, mtime) in enumerate(files, start=1):
        cpio_name = ("." + path).encode("utf-8") + b"\x00"
        header = (
            f"070701"
            f"{ino:08x}"
            f"{mode:08x}"
            f"{0:08x}"  # uid
            f"{0:08x}"  # gid
            f"{1:08x}"  # nlink
            f"{mtime:08x}"
            f"{len(data):08x}"
            f"{0:08x}"  # devmajor
            f"{0:08x}"  # devminor
            f"{0:08x}"  # rdevmajor
            f"{0:08x}"  # rdevminor
            f"{len(cpio_name):08x}"
            f"{0:08x}"  # check
        ).encode("ascii")
        out.extend(header)
        out.extend(cpio_name)
        while len(out) % 4:
            out.append(0)
        out.extend(data)
        while len(out) % 4:
            out.append(0)

    trailer_name = b"TRAILER!!!\x00"
    trailer = (
        f"070701"
        f"{0:08x}{0:08x}{0:08x}{0:08x}{1:08x}{0:08x}{0:08x}"
        f"{0:08x}{0:08x}{0:08x}{0:08x}{len(trailer_name):08x}{0:08x}"
    ).encode("ascii")
    out.extend(trailer)
    out.extend(trailer_name)
    while len(out) % 4:
        out.append(0)
    return bytes(out)


def detect_elf_requires(binary: Path) -> list[tuple[str, int, str]]:
    """Inspect ELF DT_NEEDED and GLIBC symbol versions for accurate RPM Requires."""
    requires: list[tuple[str, int, str]] = []
    seen: set[str] = set()

    dynamic = subprocess.check_output(["readelf", "-d", str(binary)], text=True)
    needed = re.findall(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]", dynamic)

    versions = subprocess.check_output(["readelf", "--version-info", str(binary)], text=True)
    glibc_versions = sorted(
        {tuple(map(int, m)) for m in re.findall(r"\bGLIBC_(\d+)\.(\d+)\b", versions)}
    )

    for soname in needed:
        if soname.startswith("ld-linux"):
            continue
        cap = f"{soname}()(64bit)"
        if cap not in seen:
            seen.add(cap)
            requires.append((cap, 0, ""))
        if soname == "libc.so.6" and glibc_versions:
            max_ver = ".".join(map(str, glibc_versions[-1]))
            ver_cap = f"libc.so.6(GLIBC_{max_ver})(64bit)"
            if ver_cap not in seen:
                seen.add(ver_cap)
                requires.append((ver_cap, 0, ""))

    # Libraries loaded dynamically at runtime by GPUI / Wayland / Vulkan / font-kit.
    for dlopen_soname in (
        "libwayland-client.so.0",
        "libfontconfig.so.1",
        "libfreetype.so.6",
        "libvulkan.so.1",
    ):
        cap = f"{dlopen_soname}()(64bit)"
        if cap not in seen:
            seen.add(cap)
            requires.append((cap, 0, ""))

    return requires


def build_lead(nvra_label: str) -> bytes:
    name_bytes = nvra_label.encode("utf-8")[:65]
    name_padded = name_bytes + b"\x00" * (66 - len(name_bytes))
    return struct.pack(
        ">4sBBHH66sHH16s",
        b"\xed\xab\xee\xdb",
        3,  # major
        0,  # minor
        0,  # type: binary
        1,  # archnum: x86_64
        name_padded,
        1,  # osnum: Linux
        5,  # signature_type: RPMSIGTYPE_HEADERSIG
        b"\x00" * 16,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=Path("target/release/swiftsay"))
    parser.add_argument("--version", default="0.1.1")
    parser.add_argument("--release", default=f"1.{detect_dist_tag()}")
    parser.add_argument("--output", type=Path, default=Path("release/dist"))
    args = parser.parse_args()

    if not re.fullmatch(r"[0-9][A-Za-z0-9._~]*", args.version):
        parser.error("Enter a valid RPM version.")
    if not re.fullmatch(r"[A-Za-z0-9._~]+", args.release):
        parser.error("Enter a valid RPM release.")
    if not args.binary.is_file() or not (args.binary.stat().st_mode & stat.S_IXUSR):
        parser.error("Build the Linux release executable or point --binary to an executable file.")

    executable = args.binary.read_bytes()
    if executable[:6] != b"\x7fELF\x02\x01" or executable[18:20] != b"\x3e\x00":
        parser.error("The package requires a Linux x86-64 ELF executable.")

    root = Path(__file__).parent
    icons_root = root.parent / "icons" / "hicolor"
    now = int(time.time())
    arch = "x86_64"
    name = "swiftsay"

    desktop_bytes = (root / "in.bitmask.SwiftSay.desktop").read_bytes()

    files = [
        ("/usr/bin/swiftsay", executable, stat.S_IFREG | 0o755, now),
        (
            "/usr/share/applications/in.bitmask.SwiftSay.desktop",
            desktop_bytes,
            stat.S_IFREG | 0o644,
            now,
        ),
    ]
    for size in (16, 24, 32, 48, 64, 128, 256, 512):
        icon_file = icons_root / f"{size}x{size}" / "apps" / "in.bitmask.SwiftSay.png"
        if not icon_file.is_file():
            parser.error(f"Missing required icon file: {icon_file}")
        files.append(
            (
                f"/usr/share/icons/hicolor/{size}x{size}/apps/in.bitmask.SwiftSay.png",
                icon_file.read_bytes(),
                stat.S_IFREG | 0o644,
                now,
            )
        )
    pixmap_icon = icons_root / "256x256" / "apps" / "in.bitmask.SwiftSay.png"
    files.append(
        (
            "/usr/share/pixmaps/in.bitmask.SwiftSay.png",
            pixmap_icon.read_bytes(),
            stat.S_IFREG | 0o644,
            now,
        )
    )
    files.sort(key=lambda item: item[0])

    # Build CPIO payload and compress with zstd.
    cpio_raw = build_cpio_newc(files)
    payload_compressed = subprocess.check_output(
        ["zstd", "-19", "-T0", "--stdout"],
        input=cpio_raw,
    )

    dirnames: list[str] = []
    dir_lookup: dict[str, int] = {}
    dirindexes: list[int] = []
    basenames: list[str] = []
    filesizes: list[int] = []
    filemodes: list[int] = []
    filerdevs: list[int] = []
    filemtimes: list[int] = []
    filedigests: list[str] = []
    filelinktos: list[str] = []
    fileflags: list[int] = []
    fileusernames: list[str] = []
    filegroupnames: list[str] = []
    fileverifyflags: list[int] = []

    for full_path, data, mode, mtime in files:
        parent = os.path.dirname(full_path) + "/"
        base = os.path.basename(full_path)
        if parent not in dir_lookup:
            dir_lookup[parent] = len(dirnames)
            dirnames.append(parent)
        dirindexes.append(dir_lookup[parent])
        basenames.append(base)
        filesizes.append(len(data))
        filemodes.append(mode)
        filerdevs.append(0)
        filemtimes.append(mtime)
        filedigests.append(hashlib.sha256(data).hexdigest())
        filelinktos.append("")
        fileflags.append(0)
        fileusernames.append("root")
        filegroupnames.append("root")
        fileverifyflags.append(0xFFFFFFFF)

    provides = [
        (name, RPMSENSE_EQUAL, f"{args.version}-{args.release}"),
        (f"{name}(x86-64)", RPMSENSE_EQUAL, f"{args.version}-{args.release}"),
        ("application()", 0, ""),
        ("application(in.bitmask.SwiftSay.desktop)", 0, ""),
    ]

    requires = [
        ("rpmlib(CompressedFileNames)", RPMSENSE_RPMLIB | RPMSENSE_LESS | RPMSENSE_EQUAL, "3.0.4-1"),
        ("rpmlib(FileDigests)", RPMSENSE_RPMLIB | RPMSENSE_LESS | RPMSENSE_EQUAL, "4.6.0-1"),
        ("rpmlib(PayloadFilesHavePrefix)", RPMSENSE_RPMLIB | RPMSENSE_LESS | RPMSENSE_EQUAL, "4.0-1"),
        ("rpmlib(PayloadIsZstd)", RPMSENSE_RPMLIB | RPMSENSE_LESS | RPMSENSE_EQUAL, "5.4.18-1"),
        ("/bin/sh", 0, ""),
    ] + detect_elf_requires(args.binary)

    recommends = [
        ("libsecret", 0, ""),
        ("libnotify", 0, ""),
        ("xdg-desktop-portal", 0, ""),
        ("wl-clipboard", 0, ""),
    ]

    desktop_refresh_script = (
        "touch --no-create /usr/share/icons/hicolor 2>/dev/null || :\n"
        "if [ -x /usr/bin/update-desktop-database ]; then "
        "/usr/bin/update-desktop-database -q /usr/share/applications || :; fi\n"
        "if [ -x /usr/bin/gtk-update-icon-cache ]; then "
        "/usr/bin/gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || :; fi\n"
        "if [ -x /usr/bin/gtk4-update-icon-cache ]; then "
        "/usr/bin/gtk4-update-icon-cache -q -t -f /usr/share/icons/hicolor || :; fi\n"
    )

    header_entries = [
        (RPMTAG_HEADERI18NTABLE, RPM_STRING_ARRAY_TYPE, ["C"]),
        (RPMTAG_NAME, RPM_STRING_TYPE, name),
        (RPMTAG_VERSION, RPM_STRING_TYPE, args.version),
        (RPMTAG_RELEASE, RPM_STRING_TYPE, args.release),
        (
            RPMTAG_SUMMARY,
            RPM_I18NSTRING_TYPE,
            ["Native desktop voice dictation with user-selected speech providers"],
        ),
        (
            RPMTAG_DESCRIPTION,
            RPM_I18NSTRING_TYPE,
            [
                "SwiftSay is a native GPUI desktop voice dictation app for Linux. "
                "Hold a configurable global shortcut while speaking (or switch to toggle mode) "
                "to transcribe audio with your chosen provider (Groq, OpenAI, Deepgram, xAI, or custom) "
                "using a lightweight floating waveform overlay."
            ],
        ),
        (RPMTAG_BUILDTIME, RPM_INT32_TYPE, now),
        (RPMTAG_BUILDHOST, RPM_STRING_TYPE, socket.gethostname()),
        (RPMTAG_SIZE, RPM_INT32_TYPE, sum(filesizes)),
        (RPMTAG_LICENSE, RPM_STRING_TYPE, "MIT"),
        (RPMTAG_GROUP, RPM_I18NSTRING_TYPE, ["Applications/Productivity"]),
        (RPMTAG_OS, RPM_STRING_TYPE, "linux"),
        (RPMTAG_ARCH, RPM_STRING_TYPE, arch),
        (RPMTAG_POSTIN, RPM_STRING_TYPE, desktop_refresh_script),
        (RPMTAG_POSTUN, RPM_STRING_TYPE, desktop_refresh_script),
        (RPMTAG_FILESIZES, RPM_INT32_TYPE, filesizes),
        (RPMTAG_FILEMODES, RPM_INT16_TYPE, filemodes),
        (RPMTAG_FILERDEVS, RPM_INT16_TYPE, filerdevs),
        (RPMTAG_FILEMTIMES, RPM_INT32_TYPE, filemtimes),
        (RPMTAG_FILEDIGESTS, RPM_STRING_ARRAY_TYPE, filedigests),
        (RPMTAG_FILELINKTOS, RPM_STRING_ARRAY_TYPE, filelinktos),
        (RPMTAG_FILEFLAGS, RPM_INT32_TYPE, fileflags),
        (RPMTAG_FILEUSERNAME, RPM_STRING_ARRAY_TYPE, fileusernames),
        (RPMTAG_FILEGROUPNAME, RPM_STRING_ARRAY_TYPE, filegroupnames),
        (RPMTAG_FILEVERIFYFLAGS, RPM_INT32_TYPE, fileverifyflags),
        (RPMTAG_PROVIDENAME, RPM_STRING_ARRAY_TYPE, [p[0] for p in provides]),
        (RPMTAG_PROVIDEFLAGS, RPM_INT32_TYPE, [p[1] for p in provides]),
        (RPMTAG_PROVIDEVERSION, RPM_STRING_ARRAY_TYPE, [p[2] for p in provides]),
        (RPMTAG_REQUIRENAME, RPM_STRING_ARRAY_TYPE, [r[0] for r in requires]),
        (RPMTAG_REQUIREFLAGS, RPM_INT32_TYPE, [r[1] for r in requires]),
        (RPMTAG_REQUIREVERSION, RPM_STRING_ARRAY_TYPE, [r[2] for r in requires]),
        (RPMTAG_POSTINPROG, RPM_STRING_TYPE, "/bin/sh"),
        (RPMTAG_POSTUNPROG, RPM_STRING_TYPE, "/bin/sh"),
        (RPMTAG_DIRINDEXES, RPM_INT32_TYPE, dirindexes),
        (RPMTAG_BASENAMES, RPM_STRING_ARRAY_TYPE, basenames),
        (RPMTAG_DIRNAMES, RPM_STRING_ARRAY_TYPE, dirnames),
        (RPMTAG_PAYLOADFORMAT, RPM_STRING_TYPE, "cpio"),
        (RPMTAG_PAYLOADCOMPRESSOR, RPM_STRING_TYPE, "zstd"),
        (RPMTAG_PAYLOADFLAGS, RPM_STRING_TYPE, "19"),
        (RPMTAG_FILEDIGESTALGO, RPM_INT32_TYPE, 8),  # SHA-256
        (RPMTAG_RECOMMENDNAME, RPM_STRING_ARRAY_TYPE, [r[0] for r in recommends]),
        (RPMTAG_RECOMMENDVERSION, RPM_STRING_ARRAY_TYPE, [r[2] for r in recommends]),
        (RPMTAG_RECOMMENDFLAGS, RPM_INT32_TYPE, [r[1] for r in recommends]),
        (RPMTAG_ENCODING, RPM_STRING_TYPE, "utf-8"),
        (
            RPMTAG_PAYLOADSHA256,
            RPM_STRING_ARRAY_TYPE,
            [hashlib.sha256(payload_compressed).hexdigest()],
        ),
        (RPMTAG_PAYLOADSHA256ALGO, RPM_INT32_TYPE, 8),
        (
            RPMTAG_PAYLOADSHA256ALT,
            RPM_STRING_ARRAY_TYPE,
            [hashlib.sha256(cpio_raw).hexdigest()],
        ),
    ]
    main_header = encode_header(header_entries, RPMTAG_HEADERIMMUTABLE)

    sig_entries = [
        (RPMSIGTAG_SHA1, RPM_STRING_TYPE, hashlib.sha1(main_header).hexdigest()),
        (RPMSIGTAG_SHA256, RPM_STRING_TYPE, hashlib.sha256(main_header).hexdigest()),
        (RPMSIGTAG_SIZE, RPM_INT32_TYPE, len(main_header) + len(payload_compressed)),
        (RPMSIGTAG_MD5, RPM_BIN_TYPE, hashlib.md5(main_header + payload_compressed).digest()),
        (RPMSIGTAG_PAYLOADSIZE, RPM_INT32_TYPE, len(cpio_raw)),
    ]
    sig_header = encode_header(sig_entries, RPMSIGTAG_HEADERSIGNATURES)
    sig_pad = b"\x00" * ((8 - (len(sig_header) % 8)) % 8)

    nvra = f"{name}-{args.version}-{args.release}.{arch}"
    lead = build_lead(f"{name}-{args.version}-{args.release}")

    args.output.mkdir(parents=True, exist_ok=True)
    target = args.output / f"{nvra}.rpm"
    target.write_bytes(lead + sig_header + sig_pad + main_header + payload_compressed)
    print(target)


if __name__ == "__main__":
    main()
