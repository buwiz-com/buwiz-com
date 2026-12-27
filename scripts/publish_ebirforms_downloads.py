#!/usr/bin/env python3
"""Copy a GitHub release's public installers to the downloads R2 bucket."""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from datetime import datetime, timezone
from typing import Any, Sequence

BUCKET = "buwiz-releases"
TAG_PATTERN = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
PLAIN_FILE_NAME = re.compile(r"^[A-Za-z0-9._+-]+$")
SHA256_LINE = re.compile(r"^([0-9a-fA-F]{64})[ \t]+\*?(.+?)\s*$")
SHA256_ONLY = re.compile(r"^[0-9a-fA-F]{64}$")
R2_SECRET_NAMES = ("R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY")
R2_ACCOUNT_MESSAGE = "R2_ACCOUNT_ID is not set (Settings, Secrets and variables, Actions, Variables)"
DEFAULT_REPO = "BuwizForms/BuwizForms"
REQUIRED_DEFAULTS = {
    "macos": ("universal", "dmg"),
    "windows": ("x64", "exe"),
    "linux": ("x64", "deb"),
}


class PublishError(RuntimeError):
    """A refusal or inconsistent input in the publish process."""


def execute(args: Sequence[str], check: bool = True) -> subprocess.CompletedProcess[str]:
    """Run one command; tests replace this seam instead of touching GitHub or R2."""
    return subprocess.run(
        list(args),
        check=check,
        capture_output=True,
        text=True,
    )


def execute_gh(args: Sequence[str], action: str) -> subprocess.CompletedProcess[str]:
    """Run one gh command, turning its failure into a clear publish refusal."""
    try:
        result = execute(["gh", *args], check=False)
    except OSError as error:
        raise PublishError(f"{action} failed: could not run gh: {error}") from error
    if result.returncode != 0:
        detail = (result.stderr or result.stdout).strip()
        if detail:
            raise PublishError(f"{action} failed: {detail}")
        raise PublishError(f"{action} failed: gh exited with status {result.returncode}")
    return result


def validate_tag(tag: str) -> str:
    if TAG_PATTERN.fullmatch(tag) is None:
        raise PublishError("tag must be exactly vMAJOR.MINOR.PATCH")
    return tag[1:]


def validate_plain_file_name(name: str) -> None:
    """The file-name rule the site's manifest reader uses."""
    if (
        not (1 <= len(name) <= 200)
        or name.startswith(".")
        or ".." in name
        or PLAIN_FILE_NAME.fullmatch(name) is None
    ):
        raise PublishError(f"installer file name is not a plain safe name: {name!r}")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def classify_installer(name: str, version: str) -> dict[str, str] | None:
    """Return manifest metadata for a public installer asset, or None for other assets."""
    escaped = re.escape(version)
    # Release APKs are never copied automatically; an approved APK is added with --extra-file.
    if name.lower().endswith(".apk"):
        return None
    if re.fullmatch(rf"eBIRForms-macOS-universal-{escaped}\.dmg", name):
        return {"platform": "macos", "arch": "universal", "kind": "dmg", "file": name}
    if re.fullmatch(rf"eBIRForms-Windows-x64-{escaped}-Setup\.exe", name):
        return {"platform": "windows", "arch": "x64", "kind": "exe", "file": name}
    if re.fullmatch(rf"eBIRForms-Windows-x64-{escaped}\.msi", name):
        return {"platform": "windows", "arch": "x64", "kind": "msi", "file": name}
    linux = re.fullmatch(
        rf"eBIRForms-Linux-(x64|arm64)-{escaped}\.(deb|rpm|tar\.gz|AppImage|appimage)",
        name,
    )
    if linux:
        extension = linux.group(2)
        kind = {
            "tar.gz": "targz",
            "AppImage": "appimage",
            "appimage": "appimage",
        }.get(extension, extension)
        return {
            "platform": "linux",
            "arch": linux.group(1),
            "kind": kind,
            "file": name,
        }
    if name == "install-linux.sh":
        return {"platform": "linux", "arch": "universal", "kind": "sh", "file": name}
    return None


def parse_sha256_text(text: str, sidecar_name: str | None = None) -> dict[str, str]:
    """Parse sha256sum-format text, including a bare one-line .sha256 sidecar."""
    hashes: dict[str, str] = {}
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    if len(lines) == 1 and SHA256_ONLY.fullmatch(lines[0]) and sidecar_name:
        return {sidecar_name: lines[0].lower()}
    for line in lines:
        match = SHA256_LINE.fullmatch(line)
        if match is None:
            continue
        digest, name = match.groups()
        name = name.strip()
        old = hashes.get(name)
        digest = digest.lower()
        if old is not None and old != digest:
            raise PublishError(f"conflicting published SHA-256 entries for {name}")
        hashes[name] = digest
    return hashes


def release_assets(tag: str, repo: str) -> dict[str, Any]:
    result = execute_gh(["api", f"repos/{repo}/releases/tags/{tag}"], f"reading release {tag} from {repo}")
    try:
        release = json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise PublishError(f"gh api did not return release JSON: {error}") from error
    if release.get("draft") is True:
        raise PublishError("refusing to publish installers from a draft release")
    if release.get("prerelease") is True:
        raise PublishError("refusing to publish installers from a prerelease")
    if not isinstance(release.get("assets"), list):
        raise PublishError("release JSON does not contain an assets list")
    return release


def download_release_asset(tag: str, repo: str, name: str, folder: Path) -> Path:
    folder.mkdir(parents=True, exist_ok=True)
    execute_gh([
        "release", "download", tag,
        "--repo", repo,
        "--pattern", name,
        "--dir", str(folder),
        "--clobber",
    ], f"downloading release asset {name} from {repo} at {tag}")
    path = folder / name
    if not path.is_file():
        raise PublishError(f"release asset did not download as one file: {name}")
    return path


def checksum_assets(assets: list[dict[str, Any]]) -> list[str]:
    return sorted(
        asset["name"]
        for asset in assets
        if isinstance(asset.get("name"), str)
        and (
            re.fullmatch(r"SHA256SUMS-.+\.txt", asset["name"]) is not None
            or asset["name"].endswith(".sha256")
        )
    )


def load_release_checksums(tag: str, repo: str, assets: list[dict[str, Any]], folder: Path) -> dict[str, str]:
    checksums: dict[str, str] = {}
    for name in checksum_assets(assets):
        path = download_release_asset(tag, repo, name, folder)
        default = name.removesuffix(".sha256") if name.endswith(".sha256") else None
        entries = parse_sha256_text(path.read_text(encoding="utf-8"), default)
        if not entries:
            raise PublishError(f"published checksum file has no usable SHA-256 entries: {name}")
        for file_name, digest in entries.items():
            old = checksums.get(file_name)
            if old is not None and old != digest:
                raise PublishError(f"conflicting published SHA-256 entries for {file_name}")
            checksums[file_name] = digest
    return checksums



def release_published_at(release: dict[str, Any]) -> str:
    value = release.get("published_at")
    if not isinstance(value, str) or not value:
        raise PublishError("release JSON does not contain published_at")
    try:
        parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
    except ValueError as error:
        raise PublishError("release published_at is not RFC3339") from error
    return parsed.astimezone(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")

def require_r2_environment() -> str:
    if not os.environ.get("R2_ACCOUNT_ID"):
        raise PublishError(R2_ACCOUNT_MESSAGE)
    missing = [name for name in R2_SECRET_NAMES if not os.environ.get(name)]
    if missing:
        raise PublishError(f"Missing required secret: {missing[0]}")
    os.environ["AWS_ACCESS_KEY_ID"] = os.environ["R2_ACCESS_KEY_ID"]
    os.environ["AWS_SECRET_ACCESS_KEY"] = os.environ["R2_SECRET_ACCESS_KEY"]
    os.environ.setdefault("AWS_DEFAULT_REGION", "auto")
    account = os.environ["R2_ACCOUNT_ID"]
    return f"https://{account}.r2.cloudflarestorage.com"


def aws_args(endpoint: str, *args: str) -> list[str]:
    return ["aws", "--endpoint-url", endpoint, "s3api", *args]


def download_existing_object(endpoint: str, key: str, folder: Path) -> Path | None:
    """Download one existing object for inspection, or return None when absent."""
    head = execute(
        aws_args(endpoint, "head-object", "--bucket", BUCKET, "--key", key),
        check=False,
    )
    if head.returncode != 0:
        diagnostic = f"{head.stderr}\n{head.stdout}".lower()
        if "nosuchkey" in diagnostic or "not found" in diagnostic or "404" in diagnostic:
            return None
        raise PublishError(f"could not inspect existing R2 object {key}: {head.stderr.strip()}")
    folder.mkdir(parents=True, exist_ok=True)
    target = folder / ("existing-" + hashlib.sha256(key.encode()).hexdigest())
    execute(aws_args(endpoint, "get-object", "--bucket", BUCKET, "--key", key, str(target)))
    if not target.is_file():
        raise PublishError(f"existing R2 object did not download for comparison: {key}")
    return target


def existing_object_bytes(endpoint: str, key: str, folder: Path) -> bytes | None:
    path = download_existing_object(endpoint, key, folder)
    return None if path is None else path.read_bytes()


def put_object(endpoint: str, key: str, body: Path, content_type: str, sha256: str, cache_control: str | None = None) -> None:
    args = aws_args(
        endpoint,
        "put-object",
        "--bucket", BUCKET,
        "--key", key,
        "--body", str(body),
        "--content-type", content_type,
        "--metadata", f"sha256={sha256}",
    )
    if cache_control is not None:
        args.extend(["--cache-control", cache_control])
    execute(args)


def parse_required_platforms(raw: str) -> set[str]:
    if not raw:
        return set()
    required = set()
    for name in raw.split(","):
        name = name.strip()
        if name not in REQUIRED_DEFAULTS:
            raise PublishError("--require names only macos, windows and linux, comma-separated")
        required.add(name)
    return required



EXTRA_PLATFORMS = {"macos", "windows", "linux", "android", "ios"}
EXTRA_KINDS = {"dmg", "msi", "exe", "appimage", "deb", "rpm", "targz", "sh", "apk"}
EXTRA_KIND_PLATFORMS = {
    "dmg": {"macos"},
    "msi": {"windows"},
    "exe": {"windows"},
    "appimage": {"linux"},
    "deb": {"linux"},
    "rpm": {"linux"},
    "targz": {"linux"},
    "sh": {"linux"},
    "apk": {"android"},
}
EXTRA_ARCHES = {"arm64", "x64", "universal"}
EXTRA_REQUIRED_KEYS = ("repo", "tag", "asset", "file", "platform", "arch", "kind", "size", "sha256")
VERSION_LABEL_PATTERN = re.compile(r"^[\x20-\x7e]{1,40}$")
SHA256_EXACT = re.compile(r"^[0-9a-f]{64}$")
EXTRA_TAG_PATTERN = re.compile(r"^(?!-)[A-Za-z0-9._+-]{1,200}$")
APK_CONTENT_TYPE = "application/vnd.android.package-archive"


def parse_extra_file(raw: str) -> dict[str, Any]:
    """One extra file for the version's folder, as a JSON object naming its
    source release asset and its manifest facts. Size and SHA-256 are
    required: the copy is refused unless the downloaded bytes match both."""
    if not raw:
        return {}
    try:
        spec = json.loads(raw)
    except json.JSONDecodeError as error:
        raise PublishError(f"--extra-file is not a JSON object: {error}") from error
    if not isinstance(spec, dict):
        raise PublishError("--extra-file is not a JSON object")
    for key in EXTRA_REQUIRED_KEYS:
        if key not in spec:
            raise PublishError(f"--extra-file misses required key: {key}")
    unknown = sorted(set(spec) - set(EXTRA_REQUIRED_KEYS) - {"version"})
    if unknown:
        raise PublishError("--extra-file has unknown keys: " + ", ".join(unknown))
    for key in ("repo", "tag", "asset", "file", "platform", "arch", "kind"):
        if not isinstance(spec[key], str) or not spec[key]:
            raise PublishError(f"--extra-file {key} must be a non-empty string")
    if not re.fullmatch(r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+", spec["repo"]):
        raise PublishError("--extra-file repo must be in owner/name form")
    if EXTRA_TAG_PATTERN.fullmatch(spec["tag"]) is None:
        raise PublishError("--extra-file tag must be a plain release tag, never an option or empty")
    validate_plain_file_name(spec["asset"])
    validate_plain_file_name(spec["file"])
    if spec["platform"] not in EXTRA_PLATFORMS:
        raise PublishError("--extra-file platform is not one this server knows")
    if spec["kind"] not in EXTRA_KINDS:
        raise PublishError("--extra-file kind is not one this server knows")
    if spec["platform"] not in EXTRA_KIND_PLATFORMS[spec["kind"]]:
        raise PublishError(f"--extra-file kind {spec['kind']} does not install on {spec['platform']}")
    if spec["arch"] not in EXTRA_ARCHES:
        raise PublishError("--extra-file arch is not arm64, x64 or universal")
    if spec["kind"] == "sh" and spec["arch"] != "universal":
        raise PublishError("--extra-file kind sh is always universal")
    if not isinstance(spec["size"], int) or isinstance(spec["size"], bool) or spec["size"] <= 0:
        raise PublishError("--extra-file size must be a positive integer")
    if not SHA256_EXACT.fullmatch(spec["sha256"]):
        raise PublishError("--extra-file sha256 must be 64 lowercase hex digits")
    if "version" in spec and (not isinstance(spec["version"], str) or not VERSION_LABEL_PATTERN.fullmatch(spec["version"])):
        raise PublishError("--extra-file version must be one short line of printable ASCII")
    return spec


def missing_required_defaults(files: list[dict[str, Any]], required: set[str]) -> list[str]:
    missing = []
    for platform in sorted(required):
        arch, kind = REQUIRED_DEFAULTS[platform]
        if not any(
            entry["platform"] == platform and entry["arch"] == arch and entry["kind"] == kind
            for entry in files
        ):
            missing.append(platform)
    return missing


def installer_content_type(entry: dict[str, Any]) -> str:
    if entry["kind"] == "apk":
        return APK_CONTENT_TYPE
    return "application/octet-stream"


def entries_have_android_apk(files: Any) -> bool:
    return isinstance(files, list) and any(
        isinstance(entry, dict) and entry.get("platform") == "android" and entry.get("kind") == "apk"
        for entry in files
    )


def manifest_bytes_have_android_apk(data: bytes) -> bool:
    try:
        manifest = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError):
        return False
    return isinstance(manifest, dict) and entries_have_android_apk(manifest.get("files"))


def json_identical(left: Any, right: Any) -> bool:
    """Exact JSON equality, including each value's type."""
    if type(left) is not type(right):
        return False
    if isinstance(left, dict):
        if set(left) != set(right):
            return False
        return all(json_identical(left[key], right[key]) for key in left)
    if isinstance(left, list):
        return len(left) == len(right) and all(json_identical(old, new) for old, new in zip(left, right))
    return left == right


def manifest_files_by_name(files: Any) -> dict[str, dict[str, Any]] | None:
    if not isinstance(files, list):
        return None
    by_name: dict[str, dict[str, Any]] = {}
    for entry in files:
        if not isinstance(entry, dict):
            return None
        name = entry.get("file")
        if not isinstance(name, str) or name in by_name:
            return None
        by_name[name] = entry
    return by_name


def file_slot(entry: dict[str, Any]) -> tuple[str, str, str]:
    return (entry["platform"], entry["kind"], entry["arch"])


def ensure_file_slot_available(files: list[dict[str, Any]], entry: dict[str, Any]) -> None:
    """Refuse a second file the downloads site cannot tell from the first."""
    slot = file_slot(entry)
    for existing in files:
        if file_slot(existing) == slot:
            raise PublishError(
                "refusing duplicate platform/kind/arch "
                + "/".join(slot)
                + f": {entry['file']} would duplicate {existing['file']}"
            )


def replace_file_slot(files: list[dict[str, Any]], entry: dict[str, Any]) -> list[dict[str, Any]]:
    """`files` with `entry` in the place of the one file of its platform, kind and arch."""
    if any(existing["file"] == entry["file"] for existing in files):
        raise PublishError(f"refusing to replace {entry['file']} with a file of the same name")
    if not any(file_slot(existing) == file_slot(entry) for existing in files):
        raise PublishError("nothing to replace: the version has no " + "/".join(file_slot(entry)) + " file")
    return [entry if file_slot(existing) == file_slot(entry) else existing for existing in files]


def stored_manifest_files(data: bytes, key: str) -> tuple[list[dict[str, Any]], dict[str, dict[str, Any]]]:
    """The stored manifest's file entries, or a refusal when they are not usable."""
    try:
        manifest = json.loads(data)
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise PublishError(f"stored manifest is not usable for carry-forward: {key}") from error
    files = manifest.get("files") if isinstance(manifest, dict) else None
    by_name = manifest_files_by_name(files)
    if by_name is None:
        raise PublishError(f"stored manifest is not usable for carry-forward: {key}")
    for entry in by_name.values():
        if (
            not isinstance(entry.get("platform"), str)
            or not isinstance(entry.get("arch"), str)
            or not isinstance(entry.get("kind"), str)
            or not isinstance(entry.get("size"), int)
            or isinstance(entry.get("size"), bool)
            or not isinstance(entry.get("sha256"), str)
            or SHA256_EXACT.fullmatch(entry["sha256"]) is None
            or ("version" in entry and not isinstance(entry["version"], str))
        ):
            raise PublishError(f"stored manifest is not usable for carry-forward: {key}")
    slots = set()
    for entry in files:
        slot = file_slot(entry)
        if slot in slots:
            raise PublishError(f"stored manifest is not usable for carry-forward: {key}")
        slots.add(slot)
    return files, by_name


def manifest_is_strict_superset(stored_bytes: bytes, new_bytes: bytes) -> bool:
    """Whether the new manifest only adds files to the stored one.

    `files` is the superset. Of the other top-level fields, only
    `published_at` may differ; the key set itself must be the same.
    """
    try:
        stored = json.loads(stored_bytes)
        new = json.loads(new_bytes)
    except (UnicodeDecodeError, json.JSONDecodeError):
        return False
    if not isinstance(stored, dict) or not isinstance(new, dict) or set(stored) != set(new) or "files" not in stored:
        return False
    for key in stored:
        if key not in {"files", "published_at"} and not json_identical(stored[key], new[key]):
            return False
    stored_files = manifest_files_by_name(stored["files"])
    new_files = manifest_files_by_name(new["files"])
    if stored_files is None or new_files is None or len(new["files"]) <= len(stored["files"]):
        return False
    return all(
        name in new_files and json_identical(entry, new_files[name])
        for name, entry in stored_files.items()
    )


def publish_downloads(
    tag: str,
    repo: str = DEFAULT_REPO,
    make_latest: bool = False,
    dry_run: bool = False,
    require: str = "",
    extra_file: str = "",
    replace_in_latest: bool = False,
) -> dict[str, Any]:
    version = validate_tag(tag)
    extra = parse_extra_file(extra_file)
    if replace_in_latest and not (extra and make_latest):
        raise PublishError("--replace-in-latest needs --extra-file and --make-latest")
    try:
        endpoint = require_r2_environment()
    except PublishError:
        if not dry_run:
            raise
        endpoint = None
    release = release_assets(tag, repo)
    assets = release["assets"]
    selected: list[dict[str, str]] = []
    for asset in assets:
        name = asset.get("name")
        if not isinstance(name, str):
            continue
        installer = classify_installer(name, version)
        if installer is not None:
            validate_plain_file_name(name)
            selected.append(installer)
    selected.sort(key=lambda item: item["file"])
    if not selected:
        raise PublishError("release has no public installer assets")
    required = parse_required_platforms(require)
    if make_latest and required:
        missing = missing_required_defaults(selected, required)
        if missing:
            raise PublishError("refusing to make latest: missing required default installers: " + ", ".join(missing))

    prefix = f"ebirforms/releases/v{version}"
    manifest_key = f"{prefix}/manifest.json"

    with tempfile.TemporaryDirectory(prefix="ebirforms-downloads-") as temporary:
        root = Path(temporary)
        stored_bytes = None
        stored_files: list[dict[str, Any]] = []
        stored_by_file: dict[str, dict[str, Any]] = {}
        if endpoint is not None:
            stored_bytes = existing_object_bytes(endpoint, manifest_key, root / "probe")
            if stored_bytes is not None:
                stored_files, stored_by_file = stored_manifest_files(stored_bytes, manifest_key)
        already_published = stored_bytes is not None
        if replace_in_latest and not already_published:
            raise PublishError(f"--replace-in-latest needs the stored manifest of v{version}")
        if already_published:
            for installer in selected:
                name = installer["file"]
                if name not in stored_by_file:
                    raise PublishError(
                        f"refusing to add installer {name} to already-published v{version}: only extra_file may add files"
                    )

        checksums = load_release_checksums(tag, repo, assets, root / "checksums")
        files: list[dict[str, Any]] = list(stored_files)
        latest_files = None
        local_files: list[dict[str, Any]] = []
        for installer in selected:
            name = installer["file"]
            path = download_release_asset(tag, repo, name, root / "release")
            size = path.stat().st_size
            digest = sha256_file(path)
            published = checksums.get(name)
            if published is not None and published != digest:
                raise PublishError(f"SHA-256 mismatch for {name}: release says {published}, downloaded bytes have {digest}")
            entry = {
                "platform": installer["platform"],
                "arch": installer["arch"],
                "kind": installer["kind"],
                "file": name,
                "size": size,
                "sha256": digest,
            }
            stored_entry = stored_by_file.get(name)
            if stored_entry is None:
                ensure_file_slot_available(files, entry)
                files.append(entry)
            elif not json_identical(entry, stored_entry):
                raise PublishError(f"release asset {name} does not match the stored manifest entry")
            local_files.append({"entry": entry, "path": path})

        if extra:
            extra_path = download_release_asset(extra["tag"], extra["repo"], extra["asset"], root / "extra")
            size = extra_path.stat().st_size
            if size != extra["size"]:
                raise PublishError(f"extra file {extra['asset']} is {size} bytes, not the expected {extra['size']}")
            digest = sha256_file(extra_path)
            if digest != extra["sha256"]:
                raise PublishError(f"extra file {extra['asset']} has SHA-256 {digest}, not the expected {extra['sha256']}")
            extra_entry = {
                "platform": extra["platform"],
                "arch": extra["arch"],
                "kind": extra["kind"],
                "file": extra["file"],
                "size": size,
                "sha256": digest,
            }
            if "version" in extra:
                extra_entry["version"] = extra["version"]
            stored_entry = stored_by_file.get(extra["file"])
            if replace_in_latest:
                # The version's own manifest keeps its file; only latest.json names this one.
                latest_files = replace_file_slot(files, extra_entry)
            elif stored_entry is None:
                ensure_file_slot_available(files, extra_entry)
                files.append(extra_entry)
            elif not json_identical(extra_entry, stored_entry):
                raise PublishError(f"extra file {extra['file']} does not match the stored manifest entry")
            local_files.append({"entry": extra_entry, "path": extra_path})

        local_names = {item["entry"]["file"] for item in local_files}
        carried_only = [entry for entry in stored_files if entry["file"] not in local_names]
        manifest = {
            "version": version,
            "published_at": release_published_at(release),
            "files": files,
        }
        manifest_path = root / "manifest.json"
        manifest_bytes = (json.dumps(manifest, indent=2) + "\n").encode("utf-8")
        manifest_path.write_bytes(manifest_bytes)
        latest_path = manifest_path
        latest_bytes = manifest_bytes
        if latest_files is not None:
            latest_path = root / "latest.json"
            latest_bytes = (json.dumps({**manifest, "files": latest_files}, indent=2) + "\n").encode("utf-8")
            latest_path.write_bytes(latest_bytes)
        upload_plan: list[dict[str, Any]] = []
        for item in local_files:
            entry = item["entry"]
            upload_plan.append({
                "key": f"{prefix}/{entry['file']}",
                "path": item["path"],
                "content_type": installer_content_type(entry),
                "sha256": entry["sha256"],
                "immutable": True,
            })
        upload_plan.append({
            "key": manifest_key,
            "path": manifest_path,
            "content_type": "application/json",
            "sha256": hashlib.sha256(manifest_bytes).hexdigest(),
            "immutable": True,
        })
        key_counts: dict[str, int] = {}
        for item in upload_plan:
            key_counts[item["key"]] = key_counts.get(item["key"], 0) + 1
        duplicated = sorted(key for key, count in key_counts.items() if count > 1)
        if duplicated:
            raise PublishError("refusing duplicate R2 object keys: " + ", ".join(duplicated))
        planned_keys = [item["key"] for item in upload_plan]
        if make_latest:
            planned_keys.append("ebirforms/latest.json")
        result: dict[str, Any] = {
            "manifest": manifest,
            "planned_keys": planned_keys,
            "uploaded_keys": [],
            "skipped_keys": [],
        }
        if latest_files is not None:
            result["latest_manifest"] = json.loads(latest_bytes)
        if dry_run:
            result["stored_manifest_read"] = endpoint is not None
            if endpoint is None:
                result["stored_manifest_note"] = "stored manifest not read; carried entries are not shown"
            return result

        assert endpoint is not None
        compare_root = root / "existing"
        compare_root.mkdir(exist_ok=True)
        for entry in carried_only:
            key = f"{prefix}/{entry['file']}"
            object_bytes = existing_object_bytes(endpoint, key, compare_root)
            if object_bytes is None:
                raise PublishError(f"stored manifest entry has no R2 object: {key}")
            if hashlib.sha256(object_bytes).hexdigest() != entry["sha256"]:
                raise PublishError(f"refusing to overwrite immutable R2 object with different bytes: {key}")

        if make_latest and not entries_have_android_apk(files):
            latest = existing_object_bytes(endpoint, "ebirforms/latest.json", root / "probe")
            if latest is not None and manifest_bytes_have_android_apk(latest):
                raise PublishError(
                    "refusing to make latest: latest.json has an Android APK but this publish does not; pass --extra-file for it"
                )
        for item in upload_plan:
            existing_bytes = existing_object_bytes(endpoint, item["key"], compare_root)
            if existing_bytes is None:
                item["needs_upload"] = True
                continue
            if hashlib.sha256(existing_bytes).hexdigest() != item["sha256"]:
                is_manifest_superset = (
                    item["key"] == manifest_key
                    and manifest_is_strict_superset(existing_bytes, item["path"].read_bytes())
                )
                if not is_manifest_superset:
                    raise PublishError(f"refusing to overwrite immutable R2 object with different bytes: {item['key']}")
                item["needs_upload"] = True
                continue
            item["needs_upload"] = False

        for item in upload_plan:
            if item["needs_upload"]:
                put_object(endpoint, item["key"], item["path"], item["content_type"], item["sha256"])
                result["uploaded_keys"].append(item["key"])
            else:
                result["skipped_keys"].append(item["key"])
        if make_latest:
            put_object(
                endpoint,
                "ebirforms/latest.json",
                latest_path,
                "application/json",
                hashlib.sha256(latest_bytes).hexdigest(),
                cache_control="max-age=60",
            )
            result["uploaded_keys"].append("ebirforms/latest.json")
        return result


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True, help="exact release tag vMAJOR.MINOR.PATCH")
    parser.add_argument("--repo", default=DEFAULT_REPO, help="GitHub repository in owner/name form")
    parser.add_argument("--make-latest", action="store_true", help="copy the manifest to ebirforms/latest.json")
    parser.add_argument("--require", default="", help="comma-separated platforms whose default installers are required before make-latest")
    parser.add_argument("--dry-run", action="store_true", help="print the manifest and planned keys without uploading")
    parser.add_argument(
        "--extra-file",
        default="",
        help="JSON object: one extra file for the version's folder, copied from a named release asset "
        "(keys repo, tag, asset, file, platform, arch, kind, size, sha256, optional version)",
    )
    parser.add_argument(
        "--replace-in-latest",
        action="store_true",
        help="latest.json names the extra file in place of the version's file of the same platform, kind and arch; "
        "the version's manifest and its files stay as they are",
    )
    args = parser.parse_args(argv)
    try:
        result = publish_downloads(
            args.tag,
            args.repo,
            make_latest=args.make_latest,
            dry_run=args.dry_run,
            require=args.require,
            extra_file=args.extra_file,
            replace_in_latest=args.replace_in_latest,
        )
    except PublishError as error:
        print(str(error), file=sys.stderr)
        return 1
    print(json.dumps(result["manifest"], indent=2))
    if "latest_manifest" in result:
        print("latest.json:")
        print(json.dumps(result["latest_manifest"], indent=2))
    print("planned keys:")
    for key in result["planned_keys"]:
        print(key)
    if args.dry_run:
        if not result["stored_manifest_read"]:
            print("dry run: stored manifest not read; carried entries are not shown")
        print("dry run: nothing uploaded")
    else:
        print("uploaded keys:")
        for key in result["uploaded_keys"]:
            print(key)
        if result["skipped_keys"]:
            print("unchanged keys:")
            for key in result["skipped_keys"]:
                print(key)
    return 0


if __name__ == "__main__":
    sys.exit(main())
