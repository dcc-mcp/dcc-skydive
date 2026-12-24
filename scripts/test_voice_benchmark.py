import tempfile
import unittest
from pathlib import Path

import voice_benchmark as voice

SAMPLES = Path(__file__).resolve().parents[1] / "benchmarks" / "windows-voice"


class Acceptance(unittest.TestCase):
    def test_measured_cases_and_denominator(self):
        rows = voice.audit(SAMPLES / "samples.json")
        cases = {r["id"]: r for r in rows}
        self.assertGreaterEqual(len(cases), 21)
        transfer = cases["case-68"]
        self.assertEqual(transfer["numeric_groups"], 10)
        self.assertEqual(transfer["first7_lookup_ms"], 2)
        self.assertEqual(transfer["first7_group_ms"], 9338)
        self.assertEqual(transfer["acks"], 80)
        self.assertEqual(transfer["attempts"], 81)
        self.assertEqual(transfer["verdict"], "partial")
        self.assertEqual(cases["case-66"]["numeric_groups"], 7)
        self.assertEqual(cases["case-66"]["first7_lookup_ms"], 4170)
        self.assertEqual(cases["case-66"]["first7_group_ms"], 15927)
        self.assertEqual(cases["case-66"]["acks"], 79)
        self.assertEqual(cases["case-66"]["verdict"], "partial")
        self.assertEqual(len(rows), len(cases))
        self.assertEqual(cases["case-65"]["numeric_groups"], 2)
        self.assertEqual(cases["case-65"]["verdict"], "partial")
        self.assertEqual(cases["case-63"]["attempts"], 0)
        self.assertEqual(cases["case-64"]["numeric_groups"], 1)
        self.assertEqual(cases["case-64"]["acks"], 15)
        self.assertEqual(cases["case-59"]["independent_read_ms"], 216)
        self.assertEqual(cases["case-59"]["readback_ms"], 8518)
        self.assertEqual(cases["case-60"]["acks"], 1)
        self.assertEqual(cases["case-60"]["verdict"], "partial")
        self.assertEqual(cases["case-56"]["verdict"], "mismatch")
        self.assertEqual(cases["case-57"]["acks"], 2)
        self.assertEqual(cases["case-57"]["readback_ms"], 8951)
        self.assertEqual(cases["case-58"]["session"], "reused")
        self.assertEqual(cases["case-58"]["attempts"], 0)
        self.assertEqual(cases["case-40"]["readback_ms"], 8569)
        self.assertEqual(cases["case-43"]["session"], "reused")
        self.assertEqual(cases["case-43"]["attempts"], 0)
        self.assertIsNone(cases["case-43"]["input_ms"])
        self.assertEqual(cases["case-45"]["attempts"], 1)
        self.assertEqual(cases["case-45"]["acks"], 0)
        first = cases["case-50"]
        self.assertEqual(first["record_wait_ms"], 36775)
        self.assertEqual(first["input_ms"], 127963)
        self.assertEqual(first["input_to_ack_ms"], 144)
        self.assertEqual(first["stale_plans"], 2)
        self.assertIsNone(first["readback_ms"])
        self.assertTrue(all(not r["enough_verified_edits"] for r in voice.groups(rows)))

    def test_first_click_or_open_window_cannot_be_reported_as_completion(self):
        for case in [41, 43, 45, 50, 51, 52, 53]:
            with self.subTest(case=case), self.assertRaises(ValueError):
                voice.summarize(voice.events(SAMPLES / f"case-{case}.csv"), "verified")

    def test_missing_proofs_are_not_silently_imputed(self):
        original = voice.events(SAMPLES / "case-42.csv")
        for event in [
            "rtc_last_voiced_frame",
            "live_run_verified",
            "dispatch_requested",
            "dispatch_ack",
            "control_readback_verified",
            "readback_verified",
        ]:
            with self.subTest(event=event), self.assertRaises(ValueError):
                voice.summarize([(t, e) for t, e in original if e != event], "verified")

    def test_duplicate_dispatch_and_stale_confirmation_are_rejected(self):
        base = voice.events(SAMPLES / "case-39.csv")
        stamp = next(t for t, e in base if e == "dispatch_requested")
        i = base.index((stamp, "dispatch_requested"))
        for name in ("dispatch_requested", "local_fence_closed", "recorder_wait"):
            with self.subTest(name=name), self.assertRaises(ValueError):
                voice.summarize(base[:i] + [(stamp, name)] + base[i:], "verified")

    def test_bad_clock_and_scope_are_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            bad = Path(d) / "bad.csv"
            bad.write_text("24,ready\n12,launch\n", encoding="utf8")
            with self.assertRaises(ValueError):
                voice.events(bad)
            with self.assertRaises(ValueError):
                voice.local_path(Path(d), "../bad.csv")

    def test_nearest_rank_percentile_is_defined_only_for_measured_values(self):
        self.assertIsNone(voice.percentile([], 0.95))
        self.assertEqual(voice.percentile(list(range(100, 0, -1)), 0.95), 95)

    def test_trailing_spaces_and_duplicate_writes_fail_an_exact_external_readback(self):
        for bad in [["蓝天 ", True, 1, 1], ["蓝天", True, 2, 1], ["蓝天", False, 1, 1]]:
            with self.subTest(after=bad), self.assertRaises(ValueError):
                voice.validate_form(
                    {
                        "target_before": ["未命名", False, 0, 0],
                        "target_after": bad,
                        "verdict": "verified",
                    },
                    {"acks": 2, "attempts": 2},
                )

    def test_form_cannot_skip_checks_or_continue_after_a_failed_step(self):
        trace = voice.events(SAMPLES / "case-57.csv")
        for event in ("step_verified", "form_readback_verified", "dispatch_ack"):
            with self.subTest(event=event), self.assertRaises(ValueError):
                voice.summarize([(t, e) for t, e in trace if e != event], "verified")

    def test_unverified_transport_and_early_readback_do_not_count(self):
        trace = voice.events(SAMPLES / "case-59.csv")
        for event in (
            "voice_planner_ready",
            "rtc_transport_connected",
            "independent_read_requested",
        ):
            with self.subTest(event=event), self.assertRaises(ValueError):
                bad = [(t if e != event else 51500, e) for t, e in trace]
                voice.summarize(sorted(bad), "verified")
