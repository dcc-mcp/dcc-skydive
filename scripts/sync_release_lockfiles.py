#!/usr/bin/env python3
"""Validate release-please config and keep Cargo/npm lockfiles in lockstep."""

from __future__ import annotations

import argparse
import json
import plistlib
import re
import sys
import tomllib
from pathlib import Path

SEMVER_RE = re.compile(r"^\d+\.\d+\.\d+$")
CARGO_LOCK_PKG_RE = re.compile(
    r"(?ms)(^\[\[package\]\]\r?\n)(.*?)(?=^\[\[package\]\]\r?\n|\Z)"
)
CARGO_NAME_RE = re.compile(r'^name\s*=\s*"([^"]+)"\s*$', re.MULTILINE)
CARGO_VERSION_RE = re.compile(r'^(version\s*=\s*")([^"]+)("\s*)$', re.MULTILINE)
CARGO_SOURCE_RE = re.compile(r"^source\s*=", re.MULTILINE)

LOCKFILE_TARGETS: dict[str, tuple[str, ...]] = {
    "Cargo.lock": ("dcc-skydive",),
    "hud/Cargo.lock": ("dcc-buddy-voice", "dcc-skydive"),
}


def read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def read_toml(path: Path) -> dict:
    return tomllib.loads(path.read_text(encoding="utf-8"))


def validate_release_config(root: Path) -> str:
    config_path = root / "release-please-config.json"
    manifest_path = root / ".release-please-manifest.json"
    config = read_json(config_path)
    manifest = read_json(manifest_path)

    version = manifest.get(".")
    if not isinstance(version, str) or not SEMVER_RE.match(version):
        raise ValueError(f".release-please-manifest.json '.' version is invalid: {version!r}")

    if config.get("release-type") != "rust":
        raise ValueError("release-please-config.json must set release-type='rust'")
    if config.get("draft") is not True:
        raise ValueError("release-please-config.json must set draft=true to prevent empty Latest releases")
    if config.get("force-tag-creation") is not True:
        raise ValueError("release-please-config.json must set force-tag-creation=true")
    if config.get("include-component-in-tag") is not False:
        raise ValueError("release-please-config.json must set include-component-in-tag=false")
    if config.get("bump-minor-pre-major") is not True:
        raise ValueError("release-please-config.json must set bump-minor-pre-major=true")
    if config.get("bump-patch-for-minor-pre-major") is not True:
        raise ValueError("release-please-config.json must set bump-patch-for-minor-pre-major=true")

    root_pkg = config.get("packages", {}).get(".")
    if not isinstance(root_pkg, dict):
        raise ValueError("release-please-config.json must define packages['.']")

    extra_paths = set()
    for entry in root_pkg.get("extra-files", []):
        if isinstance(entry, str):
            extra_paths.add(entry)
        elif isinstance(entry, dict) and isinstance(entry.get("path"), str):
            extra_paths.add(entry["path"])

    required_extras = {"hud/Cargo.toml", "hud/web/package.json", "scripts/Info.plist"}
    missing_extras = sorted(required_extras - extra_paths)
    if missing_extras:
        raise ValueError(f"release-please-config.json extra-files missing: {', '.join(missing_extras)}")

    return version


def validate_manifest_sources(root: Path, expected_version: str) -> None:
    root_cargo = read_toml(root / "Cargo.toml")
    root_version = root_cargo.get("package", {}).get("version")
    if root_version != expected_version:
        raise ValueError(f"Cargo.toml version {root_version!r} != manifest {expected_version!r}")

    hud_cargo = read_toml(root / "hud/Cargo.toml")
    hud_version = hud_cargo.get("package", {}).get("version")
    if hud_version != expected_version:
        raise ValueError(f"hud/Cargo.toml version {hud_version!r} != manifest {expected_version!r}")

    web_pkg = read_json(root / "hud/web/package.json")
    web_version = web_pkg.get("version")
    if web_version != expected_version:
        raise ValueError(f"hud/web/package.json version {web_version!r} != manifest {expected_version!r}")

    plist_path = root / "scripts/Info.plist"
    plist_text = plist_path.read_text(encoding="utf-8")
    if "x-release-please-version" not in plist_text:
        raise ValueError("scripts/Info.plist must carry an x-release-please-version marker")
    plist_data = plistlib.loads(plist_text.encode("utf-8"))
    plist_version = plist_data.get("CFBundleShortVersionString")
    if plist_version != expected_version:
        raise ValueError(
            f"scripts/Info.plist CFBundleShortVersionString {plist_version!r} != manifest {expected_version!r}"
        )


def sync_cargo_lock_text(content: str, package_names: tuple[str, ...], target_version: str) -> tuple[str, set[str]]:
    found: set[str] = set()

    def replace_block(match: re.Match[str]) -> str:
        header, body = match.group(1), match.group(2)
        name_match = CARGO_NAME_RE.search(body)
        if not name_match:
            return match.group(0)
        name = name_match.group(1)
        if name not in package_names or CARGO_SOURCE_RE.search(body):
            return match.group(0)
        found.add(name)
        new_body, count = CARGO_VERSION_RE.subn(
            lambda vm: f"{vm.group(1)}{target_version}{vm.group(3)}",
            body,
            count=1,
        )
        if count != 1:
            raise ValueError(f"Could not find version line for local package {name!r}")
        return header + new_body

    updated = CARGO_LOCK_PKG_RE.sub(replace_block, content)
    missing = set(package_names) - found
    if missing:
        raise ValueError(f"Missing local packages in Cargo.lock: {', '.join(sorted(missing))}")
    return updated, found


def sync_npm_lock_text(content: str, target_version: str) -> str:
    data = json.loads(content)
    data["version"] = target_version
    packages = data.get("packages")
    if not isinstance(packages, dict) or "" not in packages or not isinstance(packages[""], dict):
        raise ValueError("hud/web/package-lock.json must contain packages['']")
    packages[""]["version"] = target_version
    newline = "\r\n" if "\r\n" in content else "\n"
    trailing = newline if content.endswith("\n") else ""
    serialized = json.dumps(data, indent=2, ensure_ascii=False)
    if newline != "\n":
        serialized = serialized.replace("\n", newline)
    return serialized + trailing


def verify_lockfiles(root: Path, expected_version: str) -> None:
    for rel_path, names in LOCKFILE_TARGETS.items():
        lock_data = read_toml(root / rel_path)
        local_versions = {
            pkg["name"]: pkg["version"]
            for pkg in lock_data.get("package", [])
            if pkg.get("name") in names and "source" not in pkg
        }
        for name in names:
            actual = local_versions.get(name)
            if actual != expected_version:
                raise ValueError(
                    f"{rel_path} local package {name!r} version {actual!r} != expected {expected_version!r}"
                )

    npm_lock = read_json(root / "hud/web/package-lock.json")
    if npm_lock.get("version") != expected_version:
        raise ValueError(
            f"hud/web/package-lock.json version {npm_lock.get('version')!r} != expected {expected_version!r}"
        )
    root_pkg_version = npm_lock.get("packages", {}).get("", {}).get("version")
    if root_pkg_version != expected_version:
        raise ValueError(
            f"hud/web/package-lock.json packages[''].version {root_pkg_version!r} != expected {expected_version!r}"
        )


def write_lockfiles(root: Path, target_version: str) -> list[str]:
    changed: list[str] = []
    for rel_path, names in LOCKFILE_TARGETS.items():
        path = root / rel_path
        original = path.read_text(encoding="utf-8")
        updated, _ = sync_cargo_lock_text(original, names, target_version)
        if updated != original:
            path.write_text(updated, encoding="utf-8", newline="")
            changed.append(rel_path)

    npm_path = root / "hud/web/package-lock.json"
    npm_original = npm_path.read_text(encoding="utf-8")
    npm_updated = sync_npm_lock_text(npm_original, target_version)
    if npm_updated != npm_original:
        npm_path.write_text(npm_updated, encoding="utf-8", newline="")
        changed.append("hud/web/package-lock.json")

    return changed


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--check", action="store_true", help="Validate config, manifests, and lockfiles")
    mode.add_argument("--write", action="store_true", help="Sync lockfiles to match manifest version and verify")
    mode.add_argument("--print-version", action="store_true", help="Print validated manifest version")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    version = validate_release_config(root)
    validate_manifest_sources(root, version)

    if args.print_version:
        print(version)
        return 0

    if args.write:
        write_lockfiles(root, version)

    verify_lockfiles(root, version)
    return 0


if __name__ == "__main__":
    sys.exit(main())
