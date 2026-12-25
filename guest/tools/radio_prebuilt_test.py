#!/usr/bin/env python3
"""Offline packaging guards, using synthetic kexts rather than guest binaries."""

import contextlib
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import plistlib
import struct
import subprocess
import tempfile
import unittest
import uuid

SPEC = importlib.util.spec_from_file_location(
    "radio_prebuilt", Path(__file__).with_name("radio_prebuilt.py"))
checker = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(checker)


class RadioPrebuiltTests(unittest.TestCase):
    def setUp(self):
        scratch = Path("/tmp/opencode")
        self.temp = tempfile.TemporaryDirectory(
            prefix="radio-prebuilt-", dir=scratch if scratch.is_dir() else None)
        self.addCleanup(self.temp.cleanup)
        self.top = Path(self.temp.name)
        self.bundle = "Example.kext"
        self.exe = f"{self.bundle}/Contents/MacOS/Example"
        self.plist = f"{self.bundle}/Contents/Info.plist"
        self.identity = "01234567-89AB-CDEF-0123-456789ABCDEF"
        self.write(self.exe, struct.pack("<8I", 0xFEEDFACF, 0x01000007, 3, 11, 1, 24, 0, 0)
                   + struct.pack("<II", 0x1B, 24) + uuid.UUID(self.identity).bytes)
        self.write(self.plist, plistlib.dumps({
            "CFBundleExecutable": "Example",
            "CFBundleIdentifier": "local.Example",
            "CFBundleVersion": "1.0",
            "CFBundlePackageType": "KEXT",
        }))
        self.manifest = (
            'format = 1\nMinKernel = "21.0.0"\nMaxKernel = ""\n'
            '[[kext]]\nBundlePath = "Example.kext"\n'
            'ExecutablePath = "Contents/MacOS/Example"\n'
            'PlistPath = "Contents/Info.plist"\nArch = "x86_64"\n'
            'MinKernel = "21.0.0"\nMaxKernel = ""\n'
            f'sha256 = "{self.digest(self.exe)}"\n')
        self.write("set.toml", self.manifest)
        self.record()

    def write(self, name, content):
        path = self.top / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(content.encode() if isinstance(content, str) else content)

    def digest(self, name):
        return hashlib.sha256((self.top / name).read_bytes()).hexdigest()

    def record(self):
        text = (
            '[built]\nrepository = "https://example.org/driver"\n'
            f'commit = "{"a" * 40}"\npath = "."\n'
            'toolchain = "fixture"\nsdk = "fixture"\ncommand = "make"\n'
            '[artifact]\nbundle = "Example.kext"\nidentifier = "local.Example"\n'
            f'version = "1.0"\nuuid = "{self.identity}"\n[outputs]\n')
        for name in ("set.toml", self.plist, self.exe):
            text += f'{json.dumps(name)} = "{self.digest(name)}"\n'
        self.write("sources.toml", text)

    def replace(self, name, old, new):
        path = self.top / name
        text = path.read_text()
        self.assertIn(old, text)
        path.write_text(text.replace(old, new))

    def refused(self, reason):
        with self.assertRaisesRegex((checker.Invalid, OSError), reason):
            checker.validate(self.top)

    def test_valid_synthetic_set(self):
        self.assertEqual(checker.validate(self.top), 3)

    def test_committed_sets(self):
        for name in checker.SETS:
            with self.subTest(name=name):
                self.assertEqual(checker.validate(checker.ROOT / "guest" / name), 3)

    def test_missing_required_files(self):
        for name in ("set.toml", "sources.toml", self.plist, self.exe):
            path = self.top / name
            saved = path.read_bytes()
            with self.subTest(name=name):
                path.unlink()
                self.refused("missing|No such file")
                path.write_bytes(saved)

    def test_altered_outputs(self):
        for name in ("set.toml", self.plist, self.exe):
            path = self.top / name
            saved = path.read_bytes()
            with self.subTest(name=name):
                path.write_bytes(saved + b"x")
                self.refused("SHA-256 mismatch")
                path.write_bytes(saved)

    def test_unrecorded_file(self):
        self.write(f"{self.bundle}/Contents/extra", "extra")
        self.refused("unrecorded")

    def test_incomplete_output_record(self):
        self.replace("sources.toml", f'"{self.plist}" = "{self.digest(self.plist)}"\n', "")
        self.refused("unrecorded")

    def test_required_files_cannot_be_removed_from_both_record_and_disk(self):
        self.replace("sources.toml", f'"{self.exe}" = "{self.digest(self.exe)}"\n', "")
        (self.top / self.exe).unlink()
        self.refused("outputs must include")

    def test_symlink_refused(self):
        path = self.top / self.exe
        path.unlink()
        try:
            path.symlink_to(self.top / "set.toml")
        except OSError as error:
            self.skipTest(f"host cannot create symlinks: {error}")
        self.refused("symlinks")

    def test_short_source_commit_refused(self):
        self.replace("sources.toml", "a" * 40, "a" * 7)
        self.refused("full Git object ID")

    def test_missing_build_command(self):
        self.replace("sources.toml", 'command = "make"\n', "")
        self.refused("command")

    def test_duplicate_record_key(self):
        self.replace("sources.toml", '[built]', '[built]\ncommand = "again"')
        self.refused("duplicate key")

    def test_duplicate_record_table(self):
        with (self.top / "sources.toml").open("a") as stream:
            stream.write("[built]\n")
        self.refused("duplicate table")

    def test_malformed_record(self):
        self.write("sources.toml", "not toml")
        self.refused("unsupported record line")

    def test_wrong_table_type(self):
        self.write("sources.toml", 'built = "not a table"')
        self.refused("must be tables")

    def test_bad_output_digest(self):
        self.replace("sources.toml", self.digest(self.exe), "not-a-hash")
        self.refused("invalid SHA-256")

    def test_unsafe_output_paths(self):
        for name in ("../outside", "/outside", "x/../outside", "x\\outside", "C:/outside"):
            with self.subTest(name=name):
                self.record()
                self.replace("sources.toml", json.dumps(self.exe), json.dumps(name))
                self.refused("relative path")

    def test_manifest_hash_disagrees(self):
        self.replace("set.toml", self.digest(self.exe), "b" * 64)
        self.record()
        self.refused("executable SHA-256 differs")

    def test_manifest_bundle_disagrees(self):
        self.replace("set.toml", "Example.kext", "Other.kext")
        self.record()
        self.refused("BundlePath differs")

    def test_manifest_executable_disagrees(self):
        self.replace("set.toml", "Contents/MacOS/Example", "../Other")
        self.record()
        self.refused("ExecutablePath differs")

    def test_wrong_architecture(self):
        self.replace("set.toml", "x86_64", "arm64e")
        self.record()
        self.refused("target x86_64")

    def test_wrong_plist_path(self):
        self.replace("set.toml", "Contents/Info.plist", "../Info.plist")
        self.record()
        self.refused("PlistPath")

    def test_wrong_kernel_bound(self):
        self.replace("set.toml", "21.0.0", "Tahoe")
        self.record()
        self.refused("X.Y.Z")

    def test_multiple_kexts(self):
        with (self.top / "set.toml").open("a") as stream:
            stream.write('[[kext]]\nBundlePath = "Other.kext"\n')
        self.record()
        self.refused("exactly one")

    def test_bundle_identity_mismatch(self):
        for old, new, reason in (("local.Example", "other.Example", "identifier"),
                                 ('version = "1.0"', 'version = "2.0"', "version"),
                                 (self.identity, "F" * 36, "UUID")):
            with self.subTest(reason=reason):
                self.record()
                self.replace("sources.toml", old, new)
                self.refused(reason)

    def test_macho_shape(self):
        original = (self.top / self.exe).read_bytes()
        for data in (b"short", b"\0" * 56, original[:40],
                     original[:36] + struct.pack("<I", 0) + original[40:]):
            with self.subTest(data=data[:8]):
                self.write(self.exe, data)
                self.write("set.toml", self.manifest.replace(
                    hashlib.sha256(original).hexdigest(), self.digest(self.exe)))
                self.record()
                self.refused("Mach-O")

    def test_cli_diagnostics_without_traceback(self):
        self.write(self.plist, "not a plist")
        self.record()
        with contextlib.redirect_stderr(io.StringIO()) as error:
            self.assertEqual(checker.main([self.top]), 1)
        self.assertIn("radio-prebuilt:", error.getvalue())
        self.assertNotIn("Traceback", error.getvalue())

    def test_installer_pre_embedding_guard(self):
        script = checker.ROOT / "scripts/install-ctl.sh"
        subprocess.run(["bash", "-n", str(script)], check=True)
        source = script.read_text()
        invocation = 'python3 -I -B "$ROOT/guest/tools/radio_prebuilt.py"'
        self.assertEqual(source.count(invocation), 1)
        self.assertLess(source.index(invocation),
                        source.index('say "Installing reims-ctl and '
                                     'reims-ctl-gui, its desktop interface '
                                     '(cargo install)"'))
        # Run the actual preflight stanza, not the installer or its host changes.
        start = source.index('say "Checking the guest radio sets"')
        stop = source.index("\n\n", start)
        stanza = source[start:stop]
        command = (
            'say() { :; }; die() { echo "$*" >&2; exit 1; }; ROOT="$1";\n' + stanza)
        result = subprocess.run(
            ["bash", "-c", command, "guard-test", str(checker.ROOT)],
            capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("outputs verified", result.stdout)

    def test_installer_stops_on_bad_set(self):
        script = (checker.ROOT / "scripts/install-ctl.sh").read_text()
        start = script.index('say "Checking the guest radio sets"')
        stanza = script[start:script.index("\n\n", start)]
        tools = self.top / "guest/tools"
        tools.mkdir(parents=True)
        (tools / "radio_prebuilt.py").write_text("raise SystemExit(1)\n")
        result = subprocess.run(
            ["bash", "-c",
             'say() { :; }; die() { echo "$*" >&2; exit 1; }; ROOT="$1";\n'
             + stanza + '\necho "must not continue"\n', "guard-test", str(self.top)],
            capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("validation failed", result.stderr)
        self.assertNotIn("must not continue", result.stdout)


if __name__ == "__main__":
    unittest.main()
