"""Unit tests for release-please configuration and lockfile synchronization."""

from __future__ import annotations

import json
import shutil
import tempfile
import unittest
from pathlib import Path

import sync_release_lockfiles as sync

REPO_ROOT = Path(__file__).resolve().parent.parent


class ReleaseConfigTests(unittest.TestCase):
    def test_repo_release_configuration_and_lockfiles_are_in_sync(self) -> None:
        version = sync.validate_release_config(REPO_ROOT)
        sync.validate_manifest_sources(REPO_ROOT, version)
        sync.verify_lockfiles(REPO_ROOT, version)

    def test_write_updates_all_lockfiles_after_release_please_bump(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for rel in (
                "release-please-config.json",
                ".release-please-manifest.json",
                "Cargo.toml",
                "Cargo.lock",
                "hud/Cargo.toml",
                "hud/Cargo.lock",
                "hud/web/package.json",
                "hud/web/package-lock.json",
                "scripts/Info.plist",
            ):
                dst = root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(REPO_ROOT / rel, dst)

            old_version = sync.validate_release_config(root)
            new_version = "0.1.99"

            def external_packages(lock_path: Path) -> list[tuple[str, str, str]]:
                lock = sync.read_toml(lock_path)
                return sorted(
                    (pkg["name"], pkg["version"], pkg["source"])
                    for pkg in lock["package"]
                    if "source" in pkg
                )

            root_external_before = external_packages(root / "Cargo.lock")
            hud_external_before = external_packages(root / "hud/Cargo.lock")
            self.assertTrue(root_external_before)
            self.assertTrue(hud_external_before)

            (root / ".release-please-manifest.json").write_text(
                json.dumps({".": new_version}, indent=2) + "\n", encoding="utf-8"
            )
            for rel in ("Cargo.toml", "hud/Cargo.toml"):
                path = root / rel
                path.write_text(
                    path.read_text(encoding="utf-8").replace(
                        f'version = "{old_version}"', f'version = "{new_version}"', 1
                    ),
                    encoding="utf-8",
                )
            web_pkg_path = root / "hud/web/package.json"
            web_pkg = json.loads(web_pkg_path.read_text(encoding="utf-8"))
            web_pkg["version"] = new_version
            web_pkg_path.write_text(json.dumps(web_pkg, indent=2) + "\n", encoding="utf-8")

            plist_path = root / "scripts/Info.plist"
            plist_path.write_text(
                plist_path.read_text(encoding="utf-8").replace(
                    f"<string>{old_version}</string>", f"<string>{new_version}</string>", 1
                ),
                encoding="utf-8",
            )

            with self.assertRaises(ValueError):
                sync.verify_lockfiles(root, new_version)

            changed = sync.write_lockfiles(root, new_version)
            self.assertEqual(
                set(changed),
                {"Cargo.lock", "hud/Cargo.lock", "hud/web/package-lock.json"},
            )
            sync.verify_lockfiles(root, new_version)

            # Second pass must be a clean no-op.
            self.assertEqual(sync.write_lockfiles(root, new_version), [])

            # Third-party crates in both lockfiles must remain completely untouched.
            self.assertEqual(external_packages(root / "Cargo.lock"), root_external_before)
            self.assertEqual(external_packages(root / "hud/Cargo.lock"), hud_external_before)

    def test_cuemesh_release_pins_are_consistent(self) -> None:
        import re

        script = (REPO_ROOT / "scripts/build-cuemesh.ps1").read_text(encoding="utf-8")
        pin = re.search(r"\$revision='([0-9a-f]{40})'", script)
        self.assertIsNotNone(pin)
        revision = pin.group(1)
        for filename in (
            ".github/workflows/checks.yml",
            ".github/workflows/native-linux.yml",
            ".github/workflows/native-mac.yml",
            "scripts/linux.sh",
            "scripts/macos.sh",
            "docs/release.md",
            "README.md",
            "notices/Sources.txt",
        ):
            with self.subTest(filename=filename):
                text = (REPO_ROOT / filename).read_text(encoding="utf-8")
                self.assertIn(revision, text)

    def test_publish_workflow_uses_release_inputs_not_workflow_call_event_name(self) -> None:
        checks = (REPO_ROOT / ".github/workflows/checks.yml").read_text(encoding="utf-8")
        self.assertNotIn("github.event_name == 'workflow_call'", checks)
        self.assertIn("inputs.release_tag != '' && inputs.release_sha != ''", checks)


if __name__ == "__main__":
    unittest.main()
