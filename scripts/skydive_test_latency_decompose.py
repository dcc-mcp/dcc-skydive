import json
import tempfile
import unittest
from pathlib import Path

import skydive_latency_decompose as decompose


def make_trial(offset=0):
    def tick(milliseconds):
        return 100_000_000 + (offset + milliseconds) * 10_000

    trace = [
        [offset + milliseconds, name, tick(milliseconds)]
        for milliseconds, name in (
            (0, "playback_requested"),
            (2, "audio_begin"),
            (100, "first_voiced_frame"),
            (1100, "last_voiced_frame"),
            (1300, "asr_final"),
            (1301, "local_form_plan"),
            (1302, "plan_validated"),
            (1400, "discovery_complete"),
            (1450, "direct_admitted"),
            (1470, "dispatch_requested"),
            (1500, "dispatch_ack"),
            (1600, "control_readback_verified"),
            (1610, "readback_verified"),
        )
    ]
    return {
        "key": "readback_verified",
        "label": "field",
        "frequency": 10_000_000,
        "form_before": ["未命名", False, 2, 0],
        "form_after": ["白云", False, 3, 0],
        "events": [["title", tick(1490)]],
        "trace": trace,
    }


class SkydiveLatencyDecompose(unittest.TestCase):
    def test_separates_decision_operation_and_target_edit(self):
        row = decompose.metric_row(make_trial(), 1, "after", "pair01-b")
        self.assertEqual(row["speech_ms"], 1000.0)
        self.assertEqual(row["decision_ms"], 2.0)
        self.assertEqual(row["plan_to_fresh_observation_ms"], 98.0)
        self.assertEqual(row["dispatch_to_edit_ms"], 20.0)
        self.assertEqual(row["edit_to_ack_ms"], 10.0)
        self.assertEqual(row["ack_to_readback_ms"], 110.0)

    def test_rejects_receipt_without_target_edit_interval(self):
        trial = make_trial()
        trial["events"] = [["title", 100_000_000 + 300 * 10_000]]
        with self.assertRaises(ValueError):
            decompose.metric_row(trial, 1, "after", "pair01-b")

    def test_loads_pair_directories_without_touching_application_code(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            for arm in ("before", "after"):
                case = root / f"pair01-{arm}"
                case.mkdir()
                (case / "trial-0.json").write_text(
                    json.dumps(make_trial(), ensure_ascii=False), encoding="utf-8"
                )
            rows = decompose.load_trial_root(root)
            report = decompose.analyze(rows, str(root))
            self.assertEqual(report["samples"], 2)
            self.assertEqual(report["paired"]["pairs"], 1)
            self.assertEqual(report["proposed_gates"][0]["status"], "pass")

    def test_gate_marks_current_style_target_when_over_limit(self):
        rows = [
            decompose.metric_row(make_trial(), 1, "before", "pair01-a"),
            decompose.metric_row(make_trial(), 1, "after", "pair01-b"),
        ]
        rows[1]["speech_start_to_edit_ms"] = 1200.0
        gates = decompose.evaluate_gates(decompose.grouped_metrics(rows))
        voice_gate = next(gate for gate in gates if gate["id"] == "voice_to_edit_p50")
        self.assertEqual(voice_gate["status"], "fail")


if __name__ == "__main__":
    unittest.main()
