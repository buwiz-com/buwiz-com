"""Tests for copying release installers to the downloads bucket."""

from __future__ import annotations

import hashlib
import importlib.util
import io
import json
import os
from contextlib import redirect_stdout
from pathlib import Path
import subprocess
import unittest
from unittest.mock import patch

SCRIPT_PATH = Path(__file__).resolve().parents[1] / "publish_ebirforms_downloads.py"
SPEC = importlib.util.spec_from_file_location("publish_ebirforms_downloads", SCRIPT_PATH)
publisher = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(publisher)

REPO_ROOT = Path(__file__).resolve().parents[2]
WORKFLOW_PATH = REPO_ROOT / ".github/workflows/publish-ebirforms-downloads.yml"


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def completed(args: list[str], returncode: int = 0, stdout: str = "", stderr: str = "") -> subprocess.CompletedProcess[str]:
    return subprocess.CompletedProcess(args, returncode, stdout, stderr)


def fixture_files() -> dict[str, bytes]:
    names = [
        "eBIRForms-macOS-universal-0.2.0.dmg",
        "eBIRForms-Windows-x64-0.2.0-Setup.exe",
        "eBIRForms-Windows-x64-0.2.0.msi",
        "eBIRForms-Linux-arm64-0.2.0.deb",
        "eBIRForms-Linux-arm64-0.2.0.rpm",
        "eBIRForms-Linux-arm64-0.2.0.tar.gz",
        "eBIRForms-Linux-x64-0.2.0.deb",
        "eBIRForms-Linux-x64-0.2.0.rpm",
        "eBIRForms-Linux-x64-0.2.0.tar.gz",
        "install-linux.sh",
        "eBIRForms-Android-arm64-0.2.0.apk",
        "eBIRForms-Android-1.0.0-33.apk",
        "eBIRForms-Windows-x64-0.2.0.msix",
        "eBIRForms-0.2.0-linux-x86_64.tar.gz",
        "eBIRForms-0.2.0-windows-x86_64.zip",
        "eBIRForms-Linux-x64-0.2.0.pkg.tar.zst",
        "ebirforms-bin.PKGBUILD",
        "latest.json",
        "latest.json.sig",
    ]
    return {name: ("bytes of " + name).encode() for name in names}


def checksum_texts(files: dict[str, bytes]) -> dict[str, bytes]:
    def lines(names: list[str]) -> bytes:
        return "".join(f"{sha256(files[name])}  {name}\n" for name in names).encode()

    return {
        "SHA256SUMS-linux-arm64.txt": lines([
            "eBIRForms-Linux-arm64-0.2.0.deb",
            "eBIRForms-Linux-arm64-0.2.0.rpm",
            "eBIRForms-Linux-arm64-0.2.0.tar.gz",
        ]),
        "SHA256SUMS-linux-x64.txt": lines([
            "eBIRForms-Linux-x64-0.2.0.deb",
            "eBIRForms-Linux-x64-0.2.0.rpm",
            "eBIRForms-Linux-x64-0.2.0.tar.gz",
            "install-linux.sh",
        ]),
        "SHA256SUMS-windows-x64.txt": lines([
            "eBIRForms-Windows-x64-0.2.0-Setup.exe",
            "eBIRForms-Windows-x64-0.2.0.msi",
        ]),
        "eBIRForms-macOS-universal-0.2.0.dmg.sha256": (
            f"{sha256(files['eBIRForms-macOS-universal-0.2.0.dmg'])}  eBIRForms-macOS-universal-0.2.0.dmg\n"
        ).encode(),
    }


class FakeCommands:
    def __init__(self, mutate_release=None, existing: dict[str, bytes] | None = None) -> None:
        self.files = fixture_files()
        self.files.update(checksum_texts(self.files))
        self.release = {
            "tag_name": "v0.2.0",
            "draft": False,
            "prerelease": False,
            "published_at": "2026-01-02T03:04:05Z",
            "assets": [{"name": name} for name in sorted(self.files)],
        }
        if mutate_release is not None:
            mutate_release(self.release)
        self.objects = dict(existing or {})
        self.calls: list[list[str]] = []
        self.puts: list[dict[str, object]] = []

    def __call__(self, args: list[str], check: bool = True) -> subprocess.CompletedProcess[str]:
        args = list(args)
        self.calls.append(args)
        if args[:2] == ["gh", "api"]:
            return completed(args, stdout=json.dumps(self.release))
        if args[:3] == ["gh", "release", "download"]:
            name = args[args.index("--pattern") + 1]
            folder = Path(args[args.index("--dir") + 1])
            data = self.files.get(name)
            if data is None:
                return completed(args, 1, stderr="asset not found")
            (folder / name).write_bytes(data)
            return completed(args)
        if args and args[0] == "aws":
            operation = args[4]
            key = args[args.index("--key") + 1] if "--key" in args else ""
            if operation == "head-object":
                if key in self.objects:
                    return completed(args)
                return completed(args, 255, stderr="An error occurred (404) when calling the HeadObject operation: Not Found")
            if operation == "get-object":
                output = Path(args[-1])
                if key not in self.objects:
                    return completed(args, 255, stderr="NoSuchKey")
                output.write_bytes(self.objects[key])
                return completed(args)
            if operation == "put-object":
                body = Path(args[args.index("--body") + 1])
                record: dict[str, object] = {
                    "key": key,
                    "bytes": body.read_bytes(),
                    "cache_control": args[args.index("--cache-control") + 1] if "--cache-control" in args else None,
                    "content_type": args[args.index("--content-type") + 1],
                }
                self.puts.append(record)
                self.objects[key] = body.read_bytes()
                return completed(args)
        raise AssertionError(f"unexpected command: {args}")

    def aws_calls(self) -> list[list[str]]:
        return [call for call in self.calls if call and call[0] == "aws"]


def run_publish(
    fake: FakeCommands,
    *,
    dry_run: bool = True,
    make_latest: bool = False,
    require: str = "",
    extra_file: str = "",
    replace_in_latest: bool = False,
    r2_env: bool = False,
):
    env = {}
    if not dry_run or r2_env:
        env = {
            "R2_ACCOUNT_ID": "account",
            "R2_ACCESS_KEY_ID": "access",
            "R2_SECRET_ACCESS_KEY": "secret",
        }
    with patch.dict(os.environ, env, clear=True), patch.object(publisher, "execute", fake):
        return publisher.publish_downloads(
            "v0.2.0",
            "owner/repo",
            make_latest=make_latest,
            dry_run=dry_run,
            require=require,
            extra_file=extra_file,
            replace_in_latest=replace_in_latest,
        )



APK_NAME = "eBIRForms-Android-1.0.0-33.apk"


def extra_spec(**overrides) -> str:
    fake_files = fixture_files()
    spec = {
        "repo": "buwiz-com/buwiz-com",
        "tag": "android-apk-1.0.0-33",
        "asset": APK_NAME,
        "file": APK_NAME,
        "platform": "android",
        "arch": "universal",
        "kind": "apk",
        "version": "1.0.0 (33)",
        "size": len(fake_files[APK_NAME]),
        "sha256": sha256(fake_files[APK_NAME]),
    }
    spec.update(overrides)
    return json.dumps(spec)


class PublishDownloadsTests(unittest.TestCase):
    def test_asset_selection_and_manifest_shape(self) -> None:
        result = run_publish(FakeCommands())
        files = result["manifest"]["files"]
        names = [entry["file"] for entry in files]
        self.assertEqual(
            names,
            [
                "eBIRForms-Linux-arm64-0.2.0.deb",
                "eBIRForms-Linux-arm64-0.2.0.rpm",
                "eBIRForms-Linux-arm64-0.2.0.tar.gz",
                "eBIRForms-Linux-x64-0.2.0.deb",
                "eBIRForms-Linux-x64-0.2.0.rpm",
                "eBIRForms-Linux-x64-0.2.0.tar.gz",
                "eBIRForms-Windows-x64-0.2.0-Setup.exe",
                "eBIRForms-Windows-x64-0.2.0.msi",
                "eBIRForms-macOS-universal-0.2.0.dmg",
                "install-linux.sh",
            ],
        )
        forbidden = {
            "eBIRForms-Android-arm64-0.2.0.apk",
            "eBIRForms-Android-1.0.0-33.apk",
            "eBIRForms-Windows-x64-0.2.0.msix",
            "eBIRForms-0.2.0-linux-x86_64.tar.gz",
            "eBIRForms-0.2.0-windows-x86_64.zip",
            "eBIRForms-Linux-x64-0.2.0.pkg.tar.zst",
            "ebirforms-bin.PKGBUILD",
            "latest.json",
            "latest.json.sig",
            "SHA256SUMS-linux-arm64.txt",
            "SHA256SUMS-linux-x64.txt",
            "SHA256SUMS-windows-x64.txt",
            "eBIRForms-macOS-universal-0.2.0.dmg.sha256",
        }
        self.assertTrue(forbidden.isdisjoint(names))
        self.assertEqual(result["manifest"]["version"], "0.2.0")
        self.assertEqual(result["manifest"]["published_at"], "2026-01-02T03:04:05Z")
        for entry in files:
            self.assertEqual(list(entry), ["platform", "arch", "kind", "file", "size", "sha256"])
            self.assertEqual(entry["size"], len(("bytes of " + entry["file"]).encode()))
            self.assertRegex(entry["sha256"], r"^[0-9a-f]{64}$")
        by_name = {entry["file"]: entry for entry in files}
        self.assertEqual(by_name["eBIRForms-macOS-universal-0.2.0.dmg"]["platform"], "macos")
        self.assertEqual(by_name["eBIRForms-macOS-universal-0.2.0.dmg"]["kind"], "dmg")
        self.assertEqual(by_name["eBIRForms-Windows-x64-0.2.0-Setup.exe"]["kind"], "exe")
        self.assertEqual(by_name["eBIRForms-Linux-x64-0.2.0.tar.gz"]["kind"], "targz")
        self.assertEqual(by_name["install-linux.sh"]["arch"], "universal")
        self.assertEqual(by_name["install-linux.sh"]["kind"], "sh")

    def test_dry_run_uploads_nothing_and_does_not_make_latest(self) -> None:
        fake = FakeCommands()
        result = run_publish(fake, dry_run=True)
        self.assertEqual(fake.aws_calls(), [])
        self.assertNotIn("ebirforms/latest.json", result["planned_keys"])
        self.assertEqual(result["uploaded_keys"], [])
        self.assertFalse(result["stored_manifest_read"])
        self.assertEqual(result["stored_manifest_note"], "stored manifest not read; carried entries are not shown")

    def test_dry_run_output_says_when_the_stored_manifest_is_not_read(self) -> None:
        fake = FakeCommands()
        output = io.StringIO()
        with patch.dict(os.environ, {}, clear=True), patch.object(publisher, "execute", fake), redirect_stdout(output):
            code = publisher.main(["--tag", "v0.2.0", "--repo", "owner/repo", "--dry-run"])
        self.assertEqual(code, 0)
        self.assertIn("dry run: stored manifest not read; carried entries are not shown", output.getvalue())

    def test_dry_run_reads_a_stored_manifest_when_r2_environment_exists(self) -> None:
        first = FakeCommands()
        run_publish(first, dry_run=False, extra_file=extra_spec())

        second = FakeCommands(existing=first.objects)
        result = run_publish(second, dry_run=True, r2_env=True)
        self.assertTrue(result["stored_manifest_read"])
        self.assertNotIn("stored_manifest_note", result)
        self.assertIn(APK_NAME, [entry["file"] for entry in result["manifest"]["files"]])
        self.assertEqual(second.puts, [])

    def test_unusable_checksum_file_stops_before_uploads(self) -> None:
        fake = FakeCommands()
        fake.files["SHA256SUMS-windows-x64.txt"] = b"not a checksum file\n"
        with self.assertRaisesRegex(publisher.PublishError, "no usable SHA-256 entries"):
            run_publish(fake, dry_run=True)
        self.assertEqual(fake.aws_calls(), [])

    def test_hash_mismatch_stops_before_uploads(self) -> None:
        fake = FakeCommands()
        name = "eBIRForms-Windows-x64-0.2.0.msi"
        fake.files[name] = b"tampered installer"
        with self.assertRaisesRegex(publisher.PublishError, "SHA-256 mismatch"):
            run_publish(fake, dry_run=True)
        self.assertEqual(fake.aws_calls(), [])

    def test_immutable_overwrite_refusal_stops_before_any_put(self) -> None:
        key = "ebirforms/releases/v0.2.0/eBIRForms-Linux-arm64-0.2.0.deb"
        fake = FakeCommands(existing={key: b"different bytes already in R2"})
        with self.assertRaisesRegex(publisher.PublishError, "refusing to overwrite immutable R2 object"):
            run_publish(fake, dry_run=False)
        self.assertEqual(fake.puts, [])

    def test_a_version_manifest_may_gain_a_file_as_a_strict_superset(self) -> None:
        manifest_key = "ebirforms/releases/v0.2.0/manifest.json"
        first = FakeCommands()
        run_publish(first, dry_run=False)
        old_manifest = first.objects[manifest_key]

        second = FakeCommands(existing=first.objects)
        result = run_publish(second, dry_run=False, extra_file=extra_spec())
        apk_key = f"ebirforms/releases/v0.2.0/{APK_NAME}"
        self.assertEqual([put["key"] for put in second.puts], [apk_key, manifest_key])
        self.assertIn(manifest_key, result["uploaded_keys"])
        manifest_put = second.puts[-1]
        old = json.loads(old_manifest)
        new = json.loads(manifest_put["bytes"])
        self.assertEqual(new["files"][:-1], old["files"])
        self.assertEqual(len(new["files"]), len(old["files"]) + 1)
        self.assertEqual(new["files"][-1]["file"], APK_NAME)

    def test_an_identical_version_manifest_is_a_no_op(self) -> None:
        manifest_key = "ebirforms/releases/v0.2.0/manifest.json"
        first = FakeCommands()
        run_publish(first, dry_run=False)

        second = FakeCommands(existing=first.objects)
        result = run_publish(second, dry_run=False)
        self.assertEqual(second.puts, [])
        self.assertIn(manifest_key, result["skipped_keys"])

    def test_a_changed_stored_installer_entry_is_refused(self) -> None:
        manifest_key = "ebirforms/releases/v0.2.0/manifest.json"
        first = FakeCommands()
        run_publish(first, dry_run=False, extra_file=extra_spec())

        changed_manifest = json.loads(first.objects[manifest_key])
        changed_manifest["files"][0]["size"] += 1
        changed_objects = dict(first.objects)
        changed_objects[manifest_key] = (json.dumps(changed_manifest, indent=2) + "\n").encode()
        changed = FakeCommands(existing=changed_objects)
        with self.assertRaisesRegex(publisher.PublishError, "does not match the stored manifest entry"):
            run_publish(changed, dry_run=False, extra_file=extra_spec())
        self.assertEqual(changed.puts, [])

    def test_a_second_extra_file_adds_to_a_published_version(self) -> None:
        manifest_key = "ebirforms/releases/v0.2.0/manifest.json"
        first = FakeCommands()
        run_publish(first, dry_run=False, extra_file=extra_spec())
        old_count = len(json.loads(first.objects[manifest_key])["files"])

        second_name = "buwiz-forms-v-1.0.0.apk"
        second = FakeCommands(existing=first.objects)
        result = run_publish(second, dry_run=False, extra_file=extra_spec(file=second_name, arch="arm64"))
        files = result["manifest"]["files"]
        self.assertEqual(len(files), old_count + 1)
        self.assertIn(APK_NAME, [entry["file"] for entry in files])
        self.assertEqual(files[-1]["file"], second_name)
        second_key = f"ebirforms/releases/v0.2.0/{second_name}"
        self.assertEqual([put["key"] for put in second.puts], [second_key, manifest_key])

    def test_a_second_universal_apk_is_refused_as_a_duplicate_slot(self) -> None:
        first = FakeCommands()
        run_publish(first, dry_run=False, extra_file=extra_spec())

        second = FakeCommands(existing=first.objects)
        with self.assertRaisesRegex(publisher.PublishError, "duplicate platform/kind/arch android/apk/universal"):
            run_publish(second, dry_run=False, extra_file=extra_spec(file="buwiz-forms-v-1.0.0.apk"))
        self.assertEqual(second.puts, [])

    def test_a_make_latest_run_without_extra_keeps_a_stored_extra(self) -> None:
        first = FakeCommands()
        run_publish(first, dry_run=False, extra_file=extra_spec())

        second = FakeCommands(existing=first.objects)
        result = run_publish(second, dry_run=False, make_latest=True)
        self.assertIn(APK_NAME, [entry["file"] for entry in result["manifest"]["files"]])
        self.assertEqual([put["key"] for put in second.puts], ["ebirforms/latest.json"])
        latest_put = second.puts[0]
        self.assertIn(APK_NAME.encode(), latest_put["bytes"])

    def test_latest_names_another_apk_and_the_version_keeps_its_own(self) -> None:
        manifest_key = "ebirforms/releases/v0.2.0/manifest.json"
        first = FakeCommands()
        run_publish(first, dry_run=False, make_latest=True, extra_file=extra_spec())
        version_manifest = first.objects[manifest_key]
        before = json.loads(version_manifest)

        newer = b"another apk"
        spec = extra_spec(
            tag="android-apk-0.2.0-36", asset="Newer.apk", file="newer.apk", version="0.2.0 (36)",
            size=len(newer), sha256=sha256(newer),
        )
        second = FakeCommands(existing=first.objects)
        second.files["Newer.apk"] = newer
        run_publish(second, dry_run=False, make_latest=True, extra_file=spec, replace_in_latest=True)
        self.assertEqual(
            [put["key"] for put in second.puts], ["ebirforms/releases/v0.2.0/newer.apk", "ebirforms/latest.json"]
        )
        self.assertEqual(second.puts[0]["bytes"], newer)
        self.assertEqual(second.puts[1]["cache_control"], "max-age=60")
        self.assertEqual(second.objects[manifest_key], version_manifest)
        latest = json.loads(second.objects["ebirforms/latest.json"])
        self.assertEqual({**latest, "files": []}, {**before, "files": []})
        self.assertEqual(latest["files"][:-1], before["files"][:-1])
        self.assertEqual(before["files"][-1]["file"], APK_NAME)
        self.assertEqual(
            latest["files"][-1],
            {"platform": "android", "arch": "universal", "kind": "apk", "file": "newer.apk",
             "size": len(newer), "sha256": sha256(newer), "version": "0.2.0 (36)"},
        )

        # The same run again writes only the same latest.json.
        again = FakeCommands(existing=second.objects)
        again.files["Newer.apk"] = newer
        run_publish(again, dry_run=False, make_latest=True, extra_file=spec, replace_in_latest=True)
        self.assertEqual([put["key"] for put in again.puts], ["ebirforms/latest.json"])
        self.assertEqual(json.loads(again.objects["ebirforms/latest.json"]), latest)

        # The way back: the version's own manifest is offered again.
        back = FakeCommands(existing=again.objects)
        run_publish(back, dry_run=False, make_latest=True)
        self.assertEqual([put["key"] for put in back.puts], ["ebirforms/latest.json"])
        self.assertEqual(back.objects["ebirforms/latest.json"], version_manifest)

    def test_replace_in_latest_refusals_upload_nothing(self) -> None:
        with_apk = FakeCommands()
        run_publish(with_apk, dry_run=False, extra_file=extra_spec())
        without_apk = FakeCommands()
        run_publish(without_apk, dry_run=False)
        newer = extra_spec(file="newer.apk")
        cases = [
            ({}, dict(make_latest=True, extra_file=newer), "needs the stored manifest"),
            (with_apk.objects, dict(make_latest=True), "needs --extra-file and --make-latest"),
            (with_apk.objects, dict(extra_file=newer), "needs --extra-file and --make-latest"),
            (with_apk.objects, dict(make_latest=True, extra_file=extra_spec()), "a file of the same name"),
            (without_apk.objects, dict(make_latest=True, extra_file=newer), "nothing to replace"),
            (with_apk.objects, dict(make_latest=True, extra_file=extra_spec(file="newer.apk", sha256="0" * 64)), "has SHA-256"),
        ]
        for objects, options, refusal in cases:
            with self.subTest(refusal=refusal, options=sorted(options)):
                fake = FakeCommands(existing=objects)
                with self.assertRaisesRegex(publisher.PublishError, refusal):
                    run_publish(fake, dry_run=False, replace_in_latest=True, **options)
                self.assertEqual(fake.puts, [])

    def test_a_carried_extra_object_is_sha_compared(self) -> None:
        first = FakeCommands()
        run_publish(first, dry_run=False, extra_file=extra_spec())
        key = f"ebirforms/releases/v0.2.0/{APK_NAME}"
        objects = dict(first.objects)
        objects[key] = b"tampered apk bytes"

        second = FakeCommands(existing=objects)
        with self.assertRaisesRegex(publisher.PublishError, "refusing to overwrite immutable R2 object"):
            run_publish(second, dry_run=False)
        self.assertEqual(second.puts, [])

    def test_a_new_non_extra_installer_is_refused_on_a_published_version(self) -> None:
        first = FakeCommands()
        run_publish(first, dry_run=False)

        second = FakeCommands(existing=first.objects)
        name = "eBIRForms-Linux-x64-0.2.0.AppImage"
        second.files[name] = b"newly classified installer"
        second.release["assets"].append({"name": name})
        with self.assertRaisesRegex(publisher.PublishError, "only extra_file may add files"):
            run_publish(second, dry_run=False, extra_file=extra_spec())
        self.assertEqual(second.puts, [])

    def test_an_installer_change_alongside_an_accepted_add_is_refused(self) -> None:
        first = FakeCommands()
        run_publish(first, dry_run=False)

        second = FakeCommands(existing=first.objects)
        name = "eBIRForms-Linux-arm64-0.2.0.deb"
        second.files[name] = b"tampered installer bytes"
        second.files.update(checksum_texts(second.files))
        with self.assertRaisesRegex(publisher.PublishError, "does not match the stored manifest entry"):
            run_publish(second, dry_run=False, extra_file=extra_spec())
        self.assertEqual(second.puts, [])

    def test_manifest_files_by_name_refuses_duplicate_file_names(self) -> None:
        entry = {"file": "same.apk"}
        self.assertIsNone(publisher.manifest_files_by_name([entry, dict(entry)]))

    def test_manifest_superset_top_level_rules(self) -> None:
        entry = {"platform": "linux", "arch": "x64", "kind": "deb", "file": "one.deb", "size": 1, "sha256": "0" * 64}
        added = {"platform": "android", "arch": "universal", "kind": "apk", "file": "two.apk", "size": 2, "sha256": "1" * 64}
        stored = {"version": "0.2.0", "published_at": "2026-01-02T03:04:05Z", "files": [entry]}
        new = {"version": "0.2.0", "published_at": "2026-01-03T03:04:05Z", "files": [entry, added]}
        def encode(value):
            return (json.dumps(value, indent=2) + "\n").encode()

        self.assertTrue(publisher.manifest_is_strict_superset(encode(stored), encode(new)))

        changed_version = dict(new, version="0.2.1")
        self.assertFalse(publisher.manifest_is_strict_superset(encode(stored), encode(changed_version)))
        only_time = dict(new, files=[entry])
        self.assertFalse(publisher.manifest_is_strict_superset(encode(stored), encode(only_time)))
        missing_time = dict(new)
        del missing_time["published_at"]
        self.assertFalse(publisher.manifest_is_strict_superset(encode(stored), encode(missing_time)))
        changed_type = dict(new, files=[dict(entry, size=1.0), added])
        self.assertFalse(publisher.manifest_is_strict_superset(encode(stored), encode(changed_type)))

    def test_make_latest_only_with_flag_and_manifest_is_last_versioned_upload(self) -> None:
        plain_fake = FakeCommands()
        plain = run_publish(plain_fake, dry_run=False, make_latest=False)
        self.assertNotIn("ebirforms/latest.json", plain["planned_keys"])
        self.assertNotIn("ebirforms/latest.json", [put["key"] for put in plain_fake.puts])

        latest_fake = FakeCommands()
        latest = run_publish(latest_fake, dry_run=False, make_latest=True)
        self.assertIn("ebirforms/latest.json", latest["planned_keys"])
        put_keys = [put["key"] for put in latest_fake.puts]
        manifest_key = "ebirforms/releases/v0.2.0/manifest.json"
        self.assertIn(manifest_key, put_keys)
        self.assertIn("ebirforms/latest.json", put_keys)
        self.assertLess(put_keys.index(manifest_key), put_keys.index("ebirforms/latest.json"))
        installer_positions = [
            put_keys.index(key) for key in put_keys
            if key.startswith("ebirforms/releases/v0.2.0/") and key != manifest_key
        ]
        self.assertTrue(installer_positions)
        self.assertLess(max(installer_positions), put_keys.index(manifest_key))
        latest_put = next(put for put in latest_fake.puts if put["key"] == "ebirforms/latest.json")
        self.assertEqual(latest_put["cache_control"], "max-age=60")
        self.assertEqual(latest_put["content_type"], "application/json")
        manifest_put = next(put for put in latest_fake.puts if put["key"] == manifest_key)
        self.assertEqual(latest_put["bytes"], manifest_put["bytes"])

    def test_tag_draft_prerelease_and_file_name_refusals(self) -> None:
        for tag in ("0.2.0", "v0.2", "v0.2.0-rc1", "v0.2.0.1"):
            with self.assertRaisesRegex(publisher.PublishError, "vMAJOR.MINOR.PATCH"):
                publisher.validate_tag(tag)
        for name in ("../evil", "bad/name", "space name.exe", "", ".hidden.exe", "a..b.exe", "x" * 201):
            with self.assertRaisesRegex(publisher.PublishError, "plain safe name"):
                publisher.validate_plain_file_name(name)
        for field in ("draft", "prerelease"):
            def mutate(release, field=field):
                release[field] = True
            with self.assertRaisesRegex(publisher.PublishError, field):
                run_publish(FakeCommands(mutate_release=mutate), dry_run=True)

    def test_account_id_and_r2_secret_refusals_are_exact(self) -> None:
        fake = FakeCommands()
        with patch.dict(os.environ, {}, clear=True), patch.object(publisher, "execute", fake):
            with self.assertRaises(publisher.PublishError) as raised:
                publisher.publish_downloads("v0.2.0", "owner/repo", dry_run=False)
            self.assertEqual(str(raised.exception), publisher.R2_ACCOUNT_MESSAGE)
        with patch.dict(os.environ, {"R2_ACCOUNT_ID": "account"}, clear=True), patch.object(publisher, "execute", fake):
            with self.assertRaisesRegex(publisher.PublishError, "Missing required secret: R2_ACCESS_KEY_ID"):
                publisher.publish_downloads("v0.2.0", "owner/repo", dry_run=False)

    def test_make_latest_requires_each_requested_platform_default_installer(self) -> None:
        def without_macos(release):
            release["assets"] = [
                asset for asset in release["assets"]
                if asset["name"] != "eBIRForms-macOS-universal-0.2.0.dmg"
            ]
        fake = FakeCommands(mutate_release=without_macos)
        with self.assertRaisesRegex(publisher.PublishError, "missing required default installers: macos"):
            run_publish(fake, dry_run=False, make_latest=True, require="macos,windows,linux")
        self.assertEqual(fake.aws_calls(), [])

        complete = FakeCommands()
        result = run_publish(complete, dry_run=False, make_latest=True, require="macos,windows,linux")
        self.assertIn("ebirforms/latest.json", result["uploaded_keys"])

        no_latest = FakeCommands(mutate_release=without_macos)
        result = run_publish(no_latest, dry_run=False, make_latest=False, require="macos,windows,linux")
        self.assertNotIn("ebirforms/latest.json", result["planned_keys"])

        with self.assertRaisesRegex(publisher.PublishError, "comma-separated"):
            publisher.parse_required_platforms("macos,android")


    def test_extra_file_joins_the_manifest_before_it_and_lands_in_the_version_folder(self) -> None:
        fake = FakeCommands()
        result = run_publish(fake, dry_run=True, extra_file=extra_spec())
        files = result["manifest"]["files"]
        extra = files[-1]
        self.assertEqual(extra["file"], APK_NAME)
        self.assertEqual(
            (extra["platform"], extra["arch"], extra["kind"], extra["version"]),
            ("android", "universal", "apk", "1.0.0 (33)"),
        )
        key = f"ebirforms/releases/v0.2.0/{APK_NAME}"
        self.assertIn(key, result["planned_keys"])
        manifest_key = "ebirforms/releases/v0.2.0/manifest.json"
        # The manifest is still the last object of the version's folder.
        self.assertLess(result["planned_keys"].index(key), result["planned_keys"].index(manifest_key))
        self.assertEqual(result["planned_keys"][-1], manifest_key)

    def test_extra_file_without_a_version_label_carries_none(self) -> None:
        spec = json.loads(extra_spec())
        del spec["version"]
        result = run_publish(FakeCommands(), dry_run=True, extra_file=json.dumps(spec))
        extra = result["manifest"]["files"][-1]
        self.assertNotIn("version", extra)

    def test_extra_file_size_mismatch_is_refused_before_uploads(self) -> None:
        fake = FakeCommands()
        wrong = len(fake.files[APK_NAME]) + 1
        with self.assertRaisesRegex(publisher.PublishError, "not the expected"):
            run_publish(fake, dry_run=True, extra_file=extra_spec(size=wrong))
        self.assertEqual(fake.aws_calls(), [])

    def test_extra_file_sha256_mismatch_is_refused_before_uploads(self) -> None:
        fake = FakeCommands()
        with self.assertRaisesRegex(publisher.PublishError, "not the expected"):
            run_publish(fake, dry_run=True, extra_file=extra_spec(sha256="0" * 64))
        self.assertEqual(fake.aws_calls(), [])

    def test_extra_file_object_is_immutable_and_uploaded_once(self) -> None:
        key = f"ebirforms/releases/v0.2.0/{APK_NAME}"
        same = FakeCommands(existing={key: fixture_files()[APK_NAME]})
        result = run_publish(same, dry_run=False, extra_file=extra_spec())
        self.assertIn(key, result["skipped_keys"])
        self.assertNotIn(key, [put["key"] for put in same.puts])

        different = FakeCommands(existing={key: b"older bytes"})
        with self.assertRaisesRegex(publisher.PublishError, "refusing to overwrite immutable R2 object"):
            run_publish(different, dry_run=False, extra_file=extra_spec())
        self.assertEqual(different.puts, [])

    def test_extra_file_comes_from_a_draft_release_asset(self) -> None:
        # The extra file's source is a draft release on purpose: only the
        # main release's draft state is refused, never the asset source's.
        fake = FakeCommands()
        result = run_publish(fake, dry_run=True, extra_file=extra_spec())
        downloads = [call for call in fake.calls if call[:3] == ["gh", "release", "download"]]
        apk_downloads = [call for call in downloads if APK_NAME in call]
        self.assertEqual(len(apk_downloads), 1)
        call = apk_downloads[0]
        self.assertEqual(call[call.index("--repo") + 1], "buwiz-com/buwiz-com")
        self.assertEqual(call[3], "android-apk-1.0.0-33")
        self.assertIn(APK_NAME, [entry["file"] for entry in result["manifest"]["files"]])

    def test_extra_file_download_is_isolated_from_release_assets_and_the_compare_folder(self) -> None:
        fake = FakeCommands()
        fake.files["existing"] = b"asset named like the compare folder"
        spec = json.loads(extra_spec(asset="existing"))
        spec["size"] = len(fake.files["existing"])
        spec["sha256"] = sha256(fake.files["existing"])
        result = run_publish(fake, dry_run=False, extra_file=json.dumps(spec))
        key = f"ebirforms/releases/v0.2.0/{APK_NAME}"
        self.assertIn(key, result["uploaded_keys"])
        downloads = [call for call in fake.calls if call[:3] == ["gh", "release", "download"]]
        release_download = next(call for call in downloads if "install-linux.sh" in call)
        extra_download = next(call for call in downloads if "existing" in call)
        self.assertNotEqual(
            release_download[release_download.index("--dir") + 1],
            extra_download[extra_download.index("--dir") + 1],
        )

    def test_duplicate_r2_keys_are_refused_before_uploads(self) -> None:
        fake = FakeCommands()
        with self.assertRaisesRegex(publisher.PublishError, "duplicate R2 object keys"):
            run_publish(fake, dry_run=False, extra_file=extra_spec(file="manifest.json"))
        self.assertEqual(fake.puts, [])

    def test_apk_upload_uses_the_android_package_content_type(self) -> None:
        fake = FakeCommands()
        run_publish(fake, dry_run=False, extra_file=extra_spec())
        key = f"ebirforms/releases/v0.2.0/{APK_NAME}"
        apk = next(put for put in fake.puts if put["key"] == key)
        self.assertEqual(apk["content_type"], "application/vnd.android.package-archive")
        installers = [put for put in fake.puts if put["key"].endswith("install-linux.sh")]
        self.assertEqual(installers[0]["content_type"], "application/octet-stream")

    def test_make_latest_refuses_to_drop_an_existing_apk_entry(self) -> None:
        latest = json.dumps({
            "version": "0.1.0",
            "files": [{"platform": "android", "arch": "universal", "kind": "apk", "file": APK_NAME}],
        }).encode()
        fake = FakeCommands(existing={"ebirforms/latest.json": latest})
        with self.assertRaisesRegex(publisher.PublishError, "latest.json has an Android APK"):
            run_publish(fake, dry_run=False, make_latest=True)
        self.assertEqual(fake.puts, [])

        complete = FakeCommands(existing={"ebirforms/latest.json": latest})
        result = run_publish(complete, dry_run=False, make_latest=True, extra_file=extra_spec())
        self.assertIn("ebirforms/latest.json", result["uploaded_keys"])

    def test_gh_failure_is_a_clear_publish_error(self) -> None:
        def failing(args: list[str], check: bool = True):
            return completed(args, 1, stderr="release not found")

        with patch.object(publisher, "execute", failing):
            with self.assertRaisesRegex(publisher.PublishError, "reading release v0.2.0 from owner/repo failed: release not found"):
                publisher.publish_downloads("v0.2.0", "owner/repo", dry_run=True)

    def test_extra_file_spec_validation_is_exact(self) -> None:
        for raw, message in [
            ("not json", "not a JSON object"),
            ("[]", "not a JSON object"),
            (json.dumps({k: v for k, v in json.loads(extra_spec()).items() if k != "size"}), "misses required key: size"),
            (extra_spec(platform="ios"), "does not install on ios"),
            (extra_spec(kind="flatpak"), "kind is not one"),
            (extra_spec(arch="riscv64"), "arch is not"),
            (extra_spec(size="big"), "positive integer"),
            (extra_spec(sha256="0" * 63), "64 lowercase hex"),
            (extra_spec(sha256="A" + "0" * 63), "64 lowercase hex"),
            (extra_spec(version="1.0.0\n1.0.1"), "printable ASCII"),
            (extra_spec(version="x" * 41), "printable ASCII"),
            (extra_spec(file="../evil.apk"), "plain safe name"),
            (extra_spec(file=".hidden.apk"), "plain safe name"),
            (extra_spec(file="a..b.apk"), "plain safe name"),
            (extra_spec(repo="noproperrepo"), "owner/name"),
            (extra_spec(tag="-v1"), "plain release tag"),
            (extra_spec(tag="bad tag"), "plain release tag"),
            (extra_spec(platform="linux", kind="sh", arch="x64"), "always universal"),
        ]:
            with self.assertRaisesRegex(publisher.PublishError, message, msg=raw[:60]):
                run_publish(FakeCommands(), dry_run=True, extra_file=raw)


    def test_workflow_is_dispatch_only_write_permitted_for_drafts_and_secret_guarded(self) -> None:
        workflow = WORKFLOW_PATH.read_text(encoding="utf-8")
        self.assertIn("workflow_dispatch:", workflow)
        self.assertNotIn("pull_request:", workflow)
        self.assertNotIn("push:", workflow)
        self.assertIn("contents: write", workflow)
        self.assertNotIn("contents: read", workflow)
        for name in ("R2_ACCOUNT_ID", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"):
            self.assertIn(name, workflow)
        self.assertIn("R2_ACCOUNT_ID is not set (Settings, Secrets and variables, Actions, Variables)", workflow)
        self.assertIn("secrets.R2_ACCOUNT_ID || vars.R2_ACCOUNT_ID", workflow)
        for name in ("R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"):
            self.assertIn(f"Missing required secret: {name}", workflow)
        self.assertIn("--require macos,windows,linux", workflow)
        self.assertIn("BuwizForms/BuwizForms", publisher.DEFAULT_REPO)
        self.assertIn("--make-latest", workflow)
        self.assertIn("make_latest", workflow)
        self.assertIn("args+=(--replace-in-latest)", workflow)
        self.assertNotIn("release.yml", workflow)


if __name__ == "__main__":
    unittest.main()
