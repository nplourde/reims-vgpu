#!/usr/bin/env python3
"""Check externally built radio sets without Xcode, network access or rebuilding.

    python3 -I -B guest/tools/radio_prebuilt.py [DIR ...]

With no directories, check both committed radio sets. Records describe a
reviewed build, not the latest upstream source. Matching hashes cannot prove
that a binary was built from the recorded commit.
"""

import hashlib
import json
from pathlib import Path, PurePosixPath
import plistlib
import re
import struct
import sys
import uuid
from xml.parsers.expat import ExpatError

ROOT = Path(__file__).resolve().parents[2]
SETS = ("prebuilt-wlan", "prebuilt-bluetooth")


class Invalid(ValueError):
    """A set or its record does not satisfy the packaging contract."""


def require(condition, message):
    if not condition:
        raise Invalid(message)


def read_record(path):
    """Read the records' deliberately small TOML subset, rejecting duplicates.

    String assignments, integer format, plain tables and [[kext]] entries only.
    This also works with the Python 3.9 shipped by older build hosts.
    """
    result = {}
    table = result
    for number, line in enumerate(path.read_text().splitlines(), 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        if line == "[[kext]]":
            entries = result.setdefault("kext", [])
            require(isinstance(entries, list), f"{path}:{number}: duplicate kext table")
            table = {}
            entries.append(table)
        elif re.fullmatch(r"\[[a-z_]+\]", line):
            name = line[1:-1]
            require(name not in result, f"{path}:{number}: duplicate table {name}")
            table = {}
            result[name] = table
        else:
            match = re.fullmatch(r'([A-Za-z_]\w*|"(?:[^"\\]|\\.)*")\s*=\s*(.*)', line)
            require(match is not None, f"{path}:{number}: unsupported record line")
            key, value = match.groups()
            key = json.loads(key) if key.startswith('"') else key
            require(key not in table, f"{path}:{number}: duplicate key {key}")
            require(value.startswith('"') or (key == "format" and value == "1"),
                    f"{path}:{number}: expected a string (or format = 1)")
            value = json.loads(value)
            require(isinstance(value, str) or (key == "format" and type(value) is int),
                    f"{path}:{number}: invalid value")
            table[key] = value
    return result


def relative(path):
    require(isinstance(path, str) and path and "\\" not in path,
            f"invalid relative path: {path!r}")
    parsed = PurePosixPath(path)
    require(not parsed.is_absolute() and all(p not in ("", ".", "..") for p in path.split("/"))
            and ":" not in path, f"unsafe relative path: {path!r}")
    return path


def inventory(top):
    files = set()
    for path in top.rglob("*"):
        require(not path.is_symlink(), f"{path}: symlinks are not part of a radio set")
        if path.is_file():
            files.add(path.relative_to(top).as_posix())
        else:
            require(path.is_dir(), f"{path}: not a regular file or directory")
    return files


def text(table, key):
    value = table.get(key)
    require(isinstance(value, str) and value.strip(), f"missing or empty {key}")
    return value


def macho_identity(data):
    """The thin x86-64 kext's LC_UUID, without invoking Apple's tools."""
    require(len(data) >= 32, "truncated Mach-O header")
    magic, cpu, _, kind, count, size = struct.unpack_from("<6I", data)
    require(magic == 0xFEEDFACF and cpu == 0x01000007 and kind == 11,
            "executable must be a thin x86_64 Mach-O kext")
    end, at, found = 32 + size, 32, []
    require(end <= len(data), "truncated Mach-O load commands")
    for _ in range(count):
        require(at + 8 <= end, "truncated Mach-O load command")
        command, length = struct.unpack_from("<II", data, at)
        require(length >= 8 and length % 8 == 0 and at + length <= end,
                "invalid Mach-O load command size")
        if command == 0x1B:
            require(length == 24, "invalid LC_UUID size")
            found.append(str(uuid.UUID(bytes=data[at + 8:at + 24])).upper())
        at += length
    require(at == end and len(found) == 1, "Mach-O must contain exactly one LC_UUID")
    return found[0]


def validate(top):
    """Validate one set; raise Invalid with a useful diagnostic on failure."""
    require(top.is_dir() and not top.is_symlink(), f"{top}: missing directory or symlink")
    present = inventory(top)
    record = read_record(top / "sources.toml")
    built, artifact = record.get("built", {}), record.get("artifact", {})
    require(isinstance(built, dict) and isinstance(artifact, dict),
            "built and artifact must be tables")
    for key in ("repository", "commit", "path", "toolchain", "sdk", "command"):
        text(built, key)
    require(re.fullmatch(r"https://[^/\s]+/\S+", built["repository"]),
            "repository must be an HTTPS source URL")
    require(re.fullmatch(r"[0-9a-f]{40}", built["commit"]), "commit must be a full Git object ID")
    if built["path"] != ".":
        relative(built["path"])
    for key in ("bundle", "identifier", "version", "uuid"):
        text(artifact, key)
    bundle = relative(artifact["bundle"])
    require("/" not in bundle and bundle.endswith(".kext"), "artifact bundle must name one kext")
    outputs = record.get("outputs", {})
    require(isinstance(outputs, dict) and outputs, "sources.toml records no outputs table")
    for name, digest in outputs.items():
        relative(name)
        require(re.fullmatch(r"[0-9a-f]{64}", digest), f"{name}: invalid SHA-256")
    expected = set(outputs) | {"sources.toml"}
    require(expected == present,
            f"inventory mismatch: missing {sorted(expected - present)}, "
            f"unrecorded {sorted(present - expected)}")
    for name, digest in outputs.items():
        require(hashlib.sha256((top / name).read_bytes()).hexdigest() == digest,
                f"{name}: SHA-256 mismatch")

    manifest = read_record(top / "set.toml")
    require(manifest.get("format") == 1, "set.toml: expected format = 1")
    entries = manifest.get("kext", [])
    require(isinstance(entries, list) and len(entries) == 1 and isinstance(entries[0], dict),
            "set.toml: expected exactly one radio kext")
    entry = entries[0]
    require(entry.get("BundlePath") == bundle, "BundlePath differs from artifact bundle")
    require(entry.get("Arch") == "x86_64", "radio set must target x86_64")
    require(entry.get("PlistPath") == "Contents/Info.plist", "unexpected PlistPath")
    info = plistlib.loads((top / bundle / "Contents/Info.plist").read_bytes())
    require(isinstance(info, dict), "Info.plist must be a dictionary")
    executable = relative(text(info, "CFBundleExecutable"))
    require("/" not in executable, "CFBundleExecutable must be a filename")
    exe = f"{bundle}/Contents/MacOS/{executable}"
    require(entry.get("ExecutablePath") == f"Contents/MacOS/{executable}",
            "ExecutablePath differs from Info.plist")
    require({exe, f"{bundle}/Contents/Info.plist", "set.toml"} <= set(outputs),
            "outputs must include the executable, Info.plist and set.toml")
    require(all(p == "set.toml" or p.startswith(bundle + "/") for p in outputs),
            "outputs contain files outside the radio bundle")
    require(entry.get("sha256") == outputs[exe], "set.toml executable SHA-256 differs from record")
    require(info.get("CFBundleIdentifier") == artifact["identifier"], "bundle identifier mismatch")
    require(info.get("CFBundleVersion") == artifact["version"], "bundle version mismatch")
    require(info.get("CFBundlePackageType") == "KEXT", "bundle is not a KEXT")
    require(macho_identity((top / exe).read_bytes()) == artifact["uuid"], "Mach-O UUID mismatch")
    for table in (manifest, entry):
        for key in ("MinKernel", "MaxKernel"):
            bound = table.get(key)
            require(isinstance(bound, str) and
                    (not bound or re.fullmatch(r"\d+\.\d+\.\d+", bound)),
                    f"{key}: expected an empty string or X.Y.Z")
    return len(outputs)


def main(args):
    failed = False
    for top in map(Path, args or [ROOT / "guest" / name for name in SETS]):
        try:
            count = validate(top)
            print(f"radio-prebuilt: {top}: {count} outputs verified (not source freshness)")
        except (OSError, ValueError, TypeError, KeyError, struct.error,
                plistlib.InvalidFileException, ExpatError) as error:
            print(f"radio-prebuilt: {top}: {error}", file=sys.stderr)
            failed = True
    return int(failed)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
