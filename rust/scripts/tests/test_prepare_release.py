"""Offline release fixtures. Apple signing and GitHub are exercised separately on release builds."""
import hashlib
import json
from pathlib import Path
import shutil
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import prepare_release as release


class ReleaseTests(unittest.TestCase):
    def setUp(self):
        self.version, self.build = release.source_version()
        self.commit = "a" * 40
        self.ci = dict(databaseId=123, number=61, workflowName="rust", event="push", headSha=self.commit,
                       status="completed", conclusion="success",
                       jobs=[dict(name=name, conclusion="success") for name in ("test", "macos", "windows")])
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder = Path(temp.name) / "candidate with spaces"
        self.work = Path(temp.name) / "work"
        self.windows = Path(temp.name) / "ci"
        self.windows.mkdir()
        for channel, name in (("app-store", release.PKG), ("direct", release.DIRECT)):
            file = self.work / channel / name
            file.parent.mkdir(parents=True)
            file.write_bytes(b"Mac fixture")
            release.checksum(file, create=True)
        self.win_version = self.version + ".61"
        self.exe = f"lailaisay-Setup-{self.win_version}-x64.exe"
        (self.windows / self.exe).write_bytes(b"MZsetup")
        release.checksum(self.windows / self.exe, create=True)
        digest = patch.object(release, "BUNDLED_WHISPER_SHA256", hashlib.sha256(b"backup fixture").hexdigest())
        self.addCleanup(digest.stop)
        digest.start()
        self.portable()
        signer = patch.object(release, "check_macs")
        self.addCleanup(signer.stop)
        self.signer = signer.start()

    def portable(self, omit=None, files=None, **overrides):
        info = dict(version=self.win_version, commit=self.commit, runtimeSourceVersion="14.44.35211.0")
        info.update(overrides)
        payload = {name: b"MZpayload" for name in release.WINDOWS_FILES}
        payload["build-info.json"] = json.dumps(info)
        payload[release.BUNDLED_WHISPER] = b"backup fixture"
        payload["WHISPER-LICENSE.txt"] = (release.ROOT / "windows/WHISPER-LICENSE.txt").read_bytes()
        payload.update(files or {})
        path = self.windows / release.PORTABLE
        with zipfile.ZipFile(path, "w") as z:
            for name, body in payload.items():
                if name != omit:
                    z.writestr("lailaisay/" + name, body)
        release.checksum(path, create=True)

    def gh(self, *args, **kwargs):
        self.assertEqual(args[:2], ("gh", "run"))
        self.assertEqual(args[3:6], ("123", "-R", release.REPO))
        if args[2] == "view":
            return json.dumps(self.ci)
        self.assertEqual(args[2], "download")
        name = args[args.index("-n") + 1]
        self.assertTrue(name.endswith(self.commit))
        binary = self.exe if "-Installer-" in name else release.PORTABLE
        for suffix in ("", ".sha256"):
            shutil.copyfile(self.windows / (binary + suffix), args[-1] / (binary + suffix))

    def assemble(self):
        with patch.object(release, "run", self.gh), patch.object(release, "clean_commit", return_value=self.commit):
            release.assemble(self.work, self.folder, self.version, self.build, self.commit, 123)

    def verify(self):
        return release.verify(self.folder, self.version, self.build, self.commit, self.ci)

    def test_all_three_channels_one_commit(self):
        self.assemble()
        manifest = self.verify()
        self.assertEqual(json.loads((self.folder / "manifest.json").read_text()), manifest)
        self.assertEqual(manifest["windows_version"], self.win_version)
        self.assertEqual(len(manifest["sha256"]), 4)
        self.assertIn(self.exe, (self.folder / "release-notes.md").read_text())
        self.assertNotIn("<run>", (self.folder / "release-notes.md").read_text())
        self.signer.assert_called_with(self.folder / "app-store" / release.PKG,
                                       self.folder / "github" / release.DIRECT)
        with self.assertRaisesRegex(ValueError, "Existing release"):
            self.assemble()

    def test_each_channel_is_mandatory(self):
        self.assemble()
        for name in ("app-store", "windows", "github"):
            with self.subTest(name=name):
                path = self.folder / name
                moved = path.rename(self.folder / "missing")
                with self.assertRaises((ValueError, FileNotFoundError)):
                    self.verify()
                moved.rename(path)

    def test_stale_or_incomplete_ci(self):
        for field, bad in (("headSha", "old"), ("conclusion", "failure"), ("status", "in_progress"),
                           ("event", "pull_request"), ("workflowName", "other"), ("number", 65536),
                           ("jobs", self.ci["jobs"][1:]), ("jobs", self.ci["jobs"][:-1])):
            with self.subTest(field=field), self.assertRaises(ValueError):
                release.check_ci(dict(self.ci, **{field: bad}), self.commit)

    def test_bad_portable_never_creates_a_candidate(self):
        for change in (dict(version="1.0.0.2"), dict(commit="old"), dict(omit="lailaisay-whisper-avx2.exe"),
                       dict(runtimeSourceVersion=None), dict(runtimeSourceVersion=" ")):
            self.portable(**change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.assemble()
            self.assertFalse(self.folder.exists())

    def test_windows_corrupt_even_if_same_filename(self):
        (self.windows / self.exe).write_bytes(b"MZother")
        with self.assertRaisesRegex(ValueError, "Checksum mismatch"):
            self.assemble()
        self.assertFalse(self.folder.exists())

    def test_windows_requires_all_cohere_workers_and_offline_fallback(self):
        for name in ("lailaisay-cohere-cpu.exe", "lailaisay-cohere-vulkan.exe", "lailaisay-cohere-avx2.exe",
                     "ggml-small-q5_1.bin", "WHISPER-LICENSE.txt", "msvcp140.dll",
                     "vcruntime140.dll", "vcruntime140_1.dll", "THIRD-PARTY-NOTICES.txt"):
            self.portable(omit=name)
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "Missing Windows file"):
                self.assemble()
            self.assertFalse(self.folder.exists())

    def test_new_outer_checksum_cannot_hide_a_bad_windows_payload(self):
        for name, message in ((release.BUNDLED_WHISPER, "Incorrect bundled Whisper model"),
                              ("WHISPER-LICENSE.txt", "Incorrect bundled Whisper license"),
                              ("vcruntime140.dll", "Invalid Windows executable"),
                              ("unexpected.GGUF", "downloaded separately")):
            self.portable(files={name: b"substituted"})
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, message):
                self.assemble()
            self.assertFalse(self.folder.exists())

    def test_reject_windows_crlf_that_breaks_macos_shasum(self):
        for name in (self.exe, release.PORTABLE):
            sidecar = self.windows / (name + ".sha256")
            original = sidecar.read_bytes()
            sidecar.write_bytes(original.rstrip(b"\r\n") + b"\r\n")
            with self.subTest(name=name), self.assertRaisesRegex(ValueError, "Checksum mismatch"):
                release.check_windows(self.windows, self.win_version, self.commit)
            sidecar.write_bytes(original)

    def test_extra_or_substituted_public_assets(self):
        self.assemble()
        extra = self.folder / "github" / release.PKG
        extra.write_bytes(b"must stay private")
        with self.assertRaisesRegex(ValueError, "unexpected release file"):
            self.verify()
        extra.unlink()
        setup = self.folder / "github" / self.exe
        setup.write_bytes(b"MZother")
        release.checksum(setup, create=True)
        with self.assertRaisesRegex(ValueError, "Different Windows assets"):
            self.verify()

    def test_failed_apple_check_never_creates_a_candidate(self):
        self.signer.side_effect = ValueError("No staple")
        with self.assertRaisesRegex(ValueError, "No staple"):
            self.assemble()
        self.assertFalse(self.folder.exists())
