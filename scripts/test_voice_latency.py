import copy
import unittest

import voice_latency


def trial():
    return {
        "label": "field",
        "key": "readback_verified",
        "frequency": 10_000_000,
        "form_before": ["未命名", False, 2, 0],
        "form_after": ["白云", False, 3, 0],
        "events": [["title", 114_503_900]],
        "trace": [
            [t, label, 100_000_000 + t * 10_000]
            for t, label in [
                (0, "playback_requested"),
                (10, "audio_begin"),
                (100, "first_voiced_frame"),
                (1100, "last_voiced_frame"),
                (1300, "asr_final"),
                (1301, "local_form_plan"),
                (1302, "plan_validated"),
                (1350, "discovery_complete"),
                (1360, "direct_admitted"),
                (1400, "dispatch_requested"),
                (1500, "dispatch_ack"),
                (1700, "control_readback_verified"),
                (1710, "readback_verified"),
            ]
        ],
    }


class VoiceLatency(unittest.TestCase):
    def test_window_clock_and_request_and_ack_are_distinct(self):
        row = voice_latency.measure(trial())
        self.assertEqual(row["speech_start_to_edit_ms"], 1350.39)
        self.assertEqual(row["edit_ms"], 350.39)
        self.assertEqual(row["request_ms"], 300)
        self.assertEqual(row["ack_ms"], 400)
        self.assertEqual(row["readback_ms"], 610)

    def test_no_inferred_success_or_unrelated_changes(self):
        for events in (
            [],
            [["grid", 114_500_000]],
            [["title", 113_900_000]],
            [["title", 115_200_000]],
            [["title", 114_300_000]] * 2,
        ):
            with self.subTest(events=events), self.assertRaises(ValueError):
                voice_latency.measure(dict(trial(), events=events))
        for value in (
            ["白云 ", False, 3, 0],
            ["白云", False, 4, 0],
            ["白云", True, 3, 1],
        ):
            with self.subTest(value=value), self.assertRaises(ValueError):
                voice_latency.measure(dict(trial(), form_after=value))

    def test_incomplete_or_out_of_order_evidence_fails(self):
        for idx, name in (
            (4, "partial_rendered"),
            (7, "live_final_received"),
            (8, "dispatch_requested"),
            (9, "local_fence_closed"),
        ):
            item = trial()
            item["trace"][idx][1] = name
            with self.subTest(name=name), self.assertRaises(ValueError):
                voice_latency.measure(item)
        item = trial()
        item["trace"][5][2] -= 200_000
        with self.assertRaises(ValueError):
            voice_latency.measure(item)

    def test_pairing_and_nearest_rank_tail(self):
        row = voice_latency.measure(trial())
        pairs = [
            dict(row, arm=arm, pair=k, edit_ms=k + int(arm == "before"))
            for k in range(1, 31)
            for arm in ("before", "after")
        ]
        result = voice_latency.compare(pairs)["metrics_ms"]["edit_ms"]
        self.assertEqual(result["after"], {"median": 15.5, "p95": 29})
        self.assertEqual(result["median_paired_saving"], 1)
        self.assertEqual(result["faster_pairs"], 30)
        small = voice_latency.compare(pairs[:4])["metrics_ms"]["edit_ms"]
        self.assertNotIn("p95", small["after"])
        pacing = copy.deepcopy(pairs)
        for row in pacing[1:]:
            row["speech_ms"] = 1600
        result = voice_latency.compare(pacing)
        self.assertEqual(result["pairs"], 30)
        self.assertEqual(result["paced_pairs_edit_ms"]["pairs"], 29)
        mixed = copy.deepcopy(pairs)
        mixed[0]["session"] = "reused"
        for rows in (pairs[1:], pairs + [pairs[0]], mixed):
            with self.assertRaises(ValueError):
                voice_latency.compare(rows)


if __name__ == "__main__":
    unittest.main()
