"""Unit tests for scripts/voice_harness.py."""

import io
import json
import os
import sqlite3
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

from scripts import voice_harness


class VoiceHarnessTests(unittest.TestCase):
    def test_classify_script_flags_devanagari_drift_and_allows_zh_en(self):
        nepali = voice_harness.classify_script("सन्देश एडिट जस्तो गरौँ छिटो")
        self.assertEqual(nepali["dominant"], "devanagari")
        self.assertTrue(nepali["likely_drift"])

        hindi = voice_harness.classify_script("हाँ, मैं आफ्रोनेश्च्योर से जुड़ा हूँ")
        self.assertTrue(hindi["likely_drift"])

        zh = voice_harness.classify_script("打开 Blender 创建十个随机小球")
        self.assertEqual(zh["dominant"], "mixed_zh_en")
        self.assertFalse(zh["likely_drift"])

        en = voice_harness.classify_script("set title to blue sky")
        self.assertEqual(en["dominant"], "en")
        self.assertFalse(en["likely_drift"])

        # Parity with Rust diag.rs: Hangul Jamo and Arabic Supplement ranges.
        jamo = voice_harness.classify_script("\u1100\u1102")
        self.assertEqual(jamo["dominant"], "hangul")
        self.assertTrue(jamo["likely_drift"])

        arabic_supp = voice_harness.classify_script("\u0750\u0751")
        self.assertEqual(arabic_supp["dominant"], "arabic")
        self.assertTrue(arabic_supp["likely_drift"])

    def test_resolve_diag_log_precedence(self):
        explicit = Path("/tmp/explicit.jsonl")
        with mock.patch.dict(os.environ, {"DCC_BUDDY_DIAG_PATH": "/tmp/env.jsonl"}, clear=False):
            self.assertEqual(voice_harness.resolve_diag_log(explicit), explicit)
            self.assertEqual(voice_harness.resolve_diag_log(None), Path("/tmp/env.jsonl"))
        with mock.patch.dict(os.environ, {"DCC_BUDDY_DIAG_PATH": "   "}, clear=False):
            self.assertEqual(
                voice_harness.resolve_diag_log(None),
                voice_harness.default_voice_root() / "Logs" / "voice-diag.jsonl",
            )

    def test_default_state_root_uses_xdg_state_home_on_linux(self):
        with mock.patch.object(voice_harness.sys, "platform", "linux"):
            with mock.patch.dict(
                os.environ,
                {"XDG_STATE_HOME": "/custom/state", "XDG_CONFIG_HOME": "/custom/config"},
                clear=False,
            ):
                self.assertEqual(
                    voice_harness.default_state_root(),
                    Path("/custom/state") / "DccBuddy" / "Voice",
                )
            with mock.patch.dict(os.environ, {"XDG_STATE_HOME": ""}, clear=False):
                self.assertEqual(
                    voice_harness.default_state_root(),
                    Path.home() / ".local" / "state" / "DccBuddy" / "Voice",
                )

    def test_audit_strict_fails_when_requested_inputs_are_missing(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing_log = Path(tmp) / "missing.jsonl"
            missing_db = Path(tmp) / "missing.db"
            buf = io.StringIO()
            with redirect_stdout(buf):
                rc = voice_harness.main(
                    [
                        "--audit",
                        "--strict",
                        "--diag-log",
                        str(missing_log),
                        "--cuemesh-db",
                        str(missing_db),
                    ]
                )
            self.assertEqual(rc, 1)
            report = json.loads(buf.getvalue())
            self.assertFalse(report["ok"])
            self.assertEqual(len(report["alerts"]), 2)
            self.assertTrue(any("diagnostic log not found" in a for a in report["alerts"]))
            self.assertTrue(any("cuemesh database not found" in a for a in report["alerts"]))

    def test_audit_diag_jsonl_summarizes_anomalies_and_audio_metrics(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "voice-diag.jsonl"
            entries = [
                {"ts_ms": 1, "event": "audio.open", "data": {"name": "AU05", "channels": 2}},
                {
                    "ts_ms": 2,
                    "event": "audio.health",
                    "data": {"clipped_frames": 25, "downmix": "left_only"},
                },
                {
                    "ts_ms": 3,
                    "event": "rtc.metrics",
                    "data": {"underruns": 7, "ducked_frames": 14, "jitter_ms": 9, "rtt_ms": 62},
                },
                {
                    "ts_ms": 4,
                    "event": "transcript.script_anomaly",
                    "data": {"dominant": "devanagari"},
                },
                {"ts_ms": 5, "event": "rtc.state", "data": {"state": "provider_error"}},
            ]
            log.write_text(
                "\n".join(json.dumps(e) for e in entries) + "\n", encoding="utf-8"
            )
            result = voice_harness.audit_diag_jsonl(log)
            self.assertTrue(result["exists"])
            self.assertEqual(result["events"], 5)
            self.assertEqual(result["script_anomalies"], 1)
            self.assertEqual(result["provider_errors"], 1)
            self.assertEqual(result["max_underruns"], 7)
            self.assertEqual(result["max_ducked_frames"], 14)
            self.assertEqual(result["max_clipped_frames"], 25)
            self.assertEqual(result["downmix_modes"], {"left_only": 1})
            self.assertEqual(len(result["alerts"]), 4)

    def test_audit_cuemesh_db_detects_script_drift_and_ask_stall(self):
        with tempfile.TemporaryDirectory() as tmp:
            db = Path(tmp) / "cuemesh.db"
            conn = sqlite3.connect(db)
            conn.execute(
                "CREATE TABLE tasks (id TEXT, session_id TEXT, source TEXT, status TEXT, prompt TEXT, options_json TEXT, last_error TEXT, created_at TEXT)"
            )
            conn.execute("CREATE TABLE messages (id TEXT, content TEXT)")
            for i, text in enumerate(
                [
                    "सन्देश एडिट जस्तो गरौँ छिटो",
                    "थाकेको छ अलि नरम",
                    "हाँ, मैं आफ्रोनेश्च्योर से जुड़ा हूँ",
                ],
                start=1,
            ):
                tid = f"run_{i}"
                conn.execute(
                    "INSERT INTO tasks VALUES (?, ?, 'live', 'completed', ?, ?, NULL, '2026-12-24T14:42:00Z')",
                    (tid, "ses_1", text, json.dumps({"model": "gpt-6.1-terra", "effort": "low"})),
                )
                conn.execute(
                    "INSERT INTO messages VALUES (?, ?)",
                    (f"msg_{tid}_assistant", json.dumps({"ask": "कृपया बताउनुहोस्?"})),
                )
            conn.commit()
            conn.close()

            result = voice_harness.audit_cuemesh_db(db)
            self.assertEqual(result["live_turns"], 3)
            self.assertEqual(result["ask_turns"], 3)
            self.assertEqual(result["action_turns"], 0)
            self.assertEqual(len(result["drifted_turns"]), 3)
            self.assertEqual(result["model_effort_counts"], {"gpt-6.1-terra:low": 3})
            self.assertTrue(any("script drift" in a for a in result["alerts"]))
            self.assertTrue(any("execution stall" in a for a in result["alerts"]))


if __name__ == "__main__":
    unittest.main()
