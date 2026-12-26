"""Audit a paced title edit against the target form's independent Windows clock."""

import argparse
import csv
import json
import re
import statistics
from collections import defaultdict
from pathlib import Path

import voice_benchmark as voice


def measure(trial):
    """Check a single synthetic field command. Never infer an edit from a receipt."""
    require = voice.require
    require(
        trial["key"] == "readback_verified" and trial["label"] == "field",
        "only verified single-field trials can enter the comparison",
    )
    hz = trial["frequency"]
    require(type(hz) is int and hz > 0, "invalid performance counter frequency")
    before, after = trial["form_before"], trial["form_after"]
    require(
        len(before) == len(after) == 4
        and before[0] == "未命名"
        and after[0] == "白云"
        and before[1] is False
        and after[1] is False,
        "unexpected initial or final form state",
    )
    require(
        all(type(n) is int and n >= 0 for n in before[2:] + after[2:])
        and after[2:] == [before[2] + 1, before[3]],
        "wrong edit count",
    )
    require(
        len(trial["events"]) == 1 and trial["events"][0][0] == "title",
        "expected exactly one title change and no grid changes",
    )
    edit = trial["events"][0][1]
    require(type(edit) is int, "bad window clock")
    ticks = defaultdict(list)
    trace = trial["trace"]
    require(bool(trace), "missing client trace")
    first_ms, _, first_tick = trace[0]
    prev_ms, prev_tick = -1, -1
    for ms, event, tick in trace:
        require(
            type(ms) is int
            and type(tick) is int
            and ms >= prev_ms
            and tick >= prev_tick
            and re.fullmatch("[a-z][a-z_0-9]+", event),
            "invalid or non-monotonic event",
        )
        require(
            abs((tick - first_tick) * 1000 / hz - (ms - first_ms)) < 5,
            "client clocks disagree",
        )
        ticks[event].append(tick)
        prev_ms, prev_tick = ms, tick

    def one(event):
        require(len(ticks[event]) == 1, f"missing or duplicate {event}")
        return ticks[event][0]

    live = "desktop_peer_start" in ticks
    if live:
        # Keep all live-session, planner and receipt checks from the original audit.
        session = voice.summarize([(t, name) for t, name, _ in trace], "verified")[
            "session"
        ]
        trigger = one("desktop_peer_start")
        start = one("rtc_sample_begin")
        first, last = one("rtc_first_voiced_frame"), one("rtc_last_voiced_frame")
        final, decision = one("live_final_received"), one("live_plan_accepted")
        require(
            final <= one("live_run_verified") <= decision, "unverified live decision"
        )
    else:
        session = "local"
        trigger = one("playback_requested")
        start = one("audio_begin")
        first, last = one("first_voiced_frame"), one("last_voiced_frame")
        final, decision = one("asr_final"), one("local_form_plan")
        require(
            not any(k.startswith(("rtc_", "live_")) for k in ticks), "mixed audio paths"
        )

    requested, ack = one("dispatch_requested"), one("dispatch_ack")
    verified = one("readback_verified")
    require(
        trigger
        <= start
        <= first
        < last
        <= final
        <= decision
        <= one("plan_validated")
        <= one("direct_admitted")
        <= requested
        <= edit
        <= ack
        <= one("control_readback_verified")
        <= verified,
        "invalid action or target timing",
    )
    require(
        decision <= one("discovery_complete") <= requested, "missing fresh window check"
    )
    require(
        not any(
            ticks[k]
            for k in (
                "plan_failed",
                "local_fence_closed",
                "cut_phrase",
                "live_run_cancelled",
                "live_run_failed",
            )
        ),
        "failed or interrupted trial",
    )
    if ticks["independent_read_requested"]:
        require(
            one("independent_reader_ready")
            <= requested
            <= ack
            <= one("independent_read_requested")
            <= verified,
            "early verifier",
        )
    if ticks["controls_lease_reused"]:
        require(
            one("controls_ready_locally") <= one("controls_lease_reused") <= requested,
            "unverified lease reuse",
        )
    if ticks["window_instance_verified"]:
        require(
            decision <= one("window_instance_verified") <= requested,
            "instance check outside the authorized interval",
        )

    def duration(left, right):
        return round((right - left) * 1000 / hz, 3)

    return {
        "session": session,
        "trigger_to_edit_ms": duration(trigger, edit),
        "speech_ms": duration(first, last),
        "speech_start_to_edit_ms": duration(first, edit),
        "final_ms": duration(last, final),
        "decision_wait_ms": duration(final, decision),
        "decision_to_request_ms": duration(decision, requested),
        "request_ms": duration(last, requested),
        "edit_ms": duration(last, edit),
        "ack_ms": duration(last, ack),
        "readback_ms": duration(last, verified),
    }


def compare(rows):
    """Compare paired runs of one input, one session type and one driver."""
    pairs = defaultdict(dict)
    for row in rows:
        arm = row["arm"]
        pair = pairs[row["pair"]]
        voice.require(
            arm in ("before", "after") and arm not in pair, "invalid or duplicate arm"
        )
        pair[arm] = row
    voice.require(
        pairs and all(len(pair) == 2 for pair in pairs.values()), "incomplete pair"
    )
    voice.require(len({row["session"] for row in rows}) == 1, "mixed session types")
    metrics = {}
    for key in (
        "trigger_to_edit_ms",
        "speech_start_to_edit_ms",
        "final_ms",
        "decision_wait_ms",
        "decision_to_request_ms",
        "request_ms",
        "edit_ms",
        "readback_ms",
    ):
        summary = {}
        for arm in ("before", "after"):
            values = sorted(pair[arm][key] for pair in pairs.values())
            summary[arm] = {"median": round(statistics.median(values), 3)}
            if len(values) >= 30:
                summary[arm]["p95"] = voice.percentile(values, 0.95)
        savings = [pair["before"][key] - pair["after"][key] for pair in pairs.values()]
        summary["median_paired_saving"] = round(statistics.median(savings), 3)
        summary["faster_pairs"] = sum(diff > 0 for diff in savings)
        metrics[key] = summary
    # The field.wav fixture has 1,600 ms between its two voiced frame markers.
    # Include the entire sample and show the impact of replay timing separately.
    steady = [
        pair
        for pair in pairs.values()
        if all(abs(r["speech_ms"] - 1600) <= 100 for r in pair.values())
    ]
    sensitivity = {"pairs": len(steady)}
    if steady:
        for arm in ("before", "after"):
            sensitivity[arm] = round(
                statistics.median(p[arm]["edit_ms"] for p in steady), 3
            )
    return {
        "pairs": len(pairs),
        "metrics_ms": metrics,
        "paced_pairs_edit_ms": sensitivity,
    }


def load(path, media=None):
    rows = []
    names, evidence, counters = set(), set(), set()
    configuration = {}
    videos = set()
    with path.open(encoding="utf-8") as stream:
        for line in stream:
            entry = json.loads(line)
            case, trial = entry["case"], entry["trial"]
            hashes = entry["sha256"]
            voice.require(
                re.fullmatch("[a-z0-9-]+", case) and case not in names, "invalid case"
            )
            names.add(case)
            for item in (
                "field.wav",
                "driver",
                "worker",
                "sdk",
                "client",
                "cuemesh",
                "buddy.mp4",
                "target.mp4",
            ):
                digest = hashes[item]
                voice.require(
                    re.fullmatch("[0-9a-f]{64}", digest), f"invalid {item} digest"
                )
                if item.endswith(".mp4"):
                    voice.require(digest not in videos, "recording used twice")
                    videos.add(digest)
                    if media:
                        voice.require(
                            not (media / case).is_symlink(), "linked case directory"
                        )
                        voice.check_media(
                            media / case, "video", {"file": item, "sha256": digest}
                        )
                else:
                    key = entry["arm"] if item == "client" else item
                    voice.require(
                        configuration.setdefault(key, digest) == digest, f"mixed {item}"
                    )
            metrics = measure(trial)
            signature = tuple(tuple(stamp) for stamp in trial["trace"])
            edits = trial["form_after"][2]
            voice.require(
                signature not in evidence and edits not in counters, "reused trial"
            )
            evidence.add(signature)
            counters.add(edits)
            rows.append(
                {
                    "case": case,
                    "pair": entry["pair"],
                    "arm": entry["arm"],
                    "edit_counter": edits,
                    **metrics,
                }
            )
    if media and rows:
        voice.check_media(
            media, "sample", {"file": "field.wav", "sha256": configuration["field.wav"]}
        )
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("evidence", type=Path)
    parser.add_argument("--media", type=Path)
    parser.add_argument("--csv", type=Path)
    args = parser.parse_args()
    rows = load(args.evidence, args.media)
    result = compare(rows)
    if args.csv:
        with args.csv.open("x", newline="", encoding="utf-8") as stream:
            writer = csv.DictWriter(stream, fieldnames=rows[0], lineterminator="\n")
            writer.writeheader()
            writer.writerows(rows)
    print(json.dumps(result, indent=2))


if __name__ == "__main__":
    main()
