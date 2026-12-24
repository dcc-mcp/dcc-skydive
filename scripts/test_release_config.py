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

            # Third-party crates at old_version must remain untouched.
            hud_lock = sync.read_toml(root / "hud/Cargo.lock")
            external_013 = [
                pkg
                for pkg in hud_lock["package"]
                if "source" in pkg and pkg.get("version") == old_version
            ]
            self.assertTrue(external_013, "expected external crates with old_version to remain intact")


if __name__ == "__main__":
    unittest.main()
