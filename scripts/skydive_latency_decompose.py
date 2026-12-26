"""Decompose DCC SkyDive voice-to-control traces into decision and operation stages.

The input is intentionally limited to already-recorded evidence.  It accepts the
JSONL manifest used by ``voice_latency.py`` and the per-trial directories kept by
the 30-pair Windows run.  It never launches the client, touches a target window,
or treats a receipt as proof of a target edit.
"""

from __future__ import annotations

import argparse
import csv
import json
import math
import re
import statistics
from pathlib import Path

CASE_PATTERN = re.compile(r"^pair(?P<pair>\d+)-(?P<arm>before|after|a|b)$")
EVENT_PATTERN = re.compile(r"^[a-z][a-z_0-9]+$")

LOCAL_EVENTS = {
    "trigger": ("playback_requested",),
    "audio_begin": ("audio_begin",),
    "speech_start": ("first_voiced_frame",),
    "speech_end": ("last_voiced_frame",),
    "asr_final": ("asr_final",),
    "plan": ("local_form_plan",),
    "plan_validated": ("plan_validated",),
}
LIVE_EVENTS = {
    "trigger": ("desktop_peer_start",),
    "audio_begin": ("rtc_sample_begin",),
    "speech_start": ("rtc_first_voiced_frame",),
    "speech_end": ("rtc_last_voiced_frame",),
    "asr_final": ("live_final_received",),
    "plan": ("live_plan_accepted",),
    "plan_validated": ("live_plan_accepted",),
}

COMMON_EVENTS = {
    "discovery_complete",
    "direct_admitted",
    "dispatch_requested",
    "dispatch_ack",
    "control_readback_verified",
    "readback_verified",
}

METRIC_NAMES = (
    "trigger_to_edit_ms",
    "speech_start_to_edit_ms",
    "speech_ms",
    "asr_tail_ms",
    "plan_parse_ms",
    "plan_validation_ms",
    "decision_ms",
    "plan_to_fresh_observation_ms",
    "lease_admission_ms",
    "dispatch_submit_ms",
    "dispatch_to_edit_ms",
    "edit_to_ack_ms",
    "dispatch_roundtrip_ms",
    "ack_to_readback_ms",
    "operation_ms",
    "speech_to_readback_ms",
    "request_to_readback_ms",
)

# These are engineering gates for a local, already-authorized operation.  The
# two voice gates are product targets and intentionally include ASR time.  They
# are recommendations, so callers can override or ignore them in review.
PROPOSED_GATES = (
    ("decision_local_p95", "decision_ms", "after", 10.0, "p95"),
    ("fresh_observation_p95", "plan_to_fresh_observation_ms", "after", 250.0, "p95"),
    ("lease_admission_p95", "lease_admission_ms", "after", 100.0, "p95"),
    ("dispatch_submit_p95", "dispatch_submit_ms", "after", 50.0, "p95"),
    ("request_to_edit_p95", "dispatch_to_edit_ms", "after", 250.0, "p95"),
    ("readback_p95", "ack_to_readback_ms", "after", 400.0, "p95"),
    ("operation_total_p95", "operation_ms", "after", 1200.0, "p95"),
    ("voice_to_edit_p50", "speech_start_to_edit_ms", "after", 1000.0, "p50"),
    ("voice_to_edit_p95", "speech_start_to_edit_ms", "after", 2000.0, "p95"),
)


def require(condition: bool, message: str) -> None:
    if not condition:
        raise ValueError(message)


def normalize_arm(value: str) -> str:
    require(value in ("before", "after", "a", "b"), f"unknown arm {value}")
    return {"a": "before", "b": "after"}.get(value, value)


def nearest_rank(values: list[float], fraction: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    index = max(0, math.ceil(len(ordered) * fraction) - 1)
    return round(ordered[index], 3)


def event_map(trace: list[list[object]], frequency: int) -> dict[str, list[int]]:
    result: dict[str, list[int]] = {}
    require(trace, "empty client trace")
    first_elapsed, _, first_tick = trace[0]
    previous_ms = -1
    previous_tick = -1
    for item in trace:
        require(len(item) == 3, "trace item must contain elapsed milliseconds, event and QPC")
        elapsed, name, tick = item
        require(
            type(elapsed) is int
            and elapsed >= previous_ms
            and type(tick) is int
            and tick >= previous_tick
            and isinstance(name, str)
            and EVENT_PATTERN.fullmatch(name),
            "invalid or non-monotonic client trace",
        )
        require(
            abs((tick - first_tick) * 1000 / frequency - (elapsed - first_elapsed)) < 5,
            "client elapsed clock disagrees with QPC",
        )
        result.setdefault(name, []).append(tick)
        previous_ms, previous_tick = elapsed, tick
    return result


def exactly_one(events: dict[str, list[int]], name: str) -> int:
    values = events.get(name, [])
    require(len(values) == 1, f"missing or duplicate {name}")
    return values[0]


def choose_route(events: dict[str, list[int]]) -> dict[str, tuple[str, ...]]:
    if "desktop_peer_start" in events:
        return LIVE_EVENTS
    require("playback_requested" in events, "trace has no known trigger")
    return LOCAL_EVENTS


def qpc_ms(start: int, end: int, frequency: int) -> float:
    require(end >= start, "stage clock moved backwards")
    return round((end - start) * 1000 / frequency, 3)


def metric_row(trial: dict[str, object], pair: int, arm: str, case: str) -> dict[str, object]:
    require(trial.get("key") == "readback_verified", "only verified trials can enter the decomposition")
    require(trial.get("label") == "field", "only field trials are supported")
    frequency = trial.get("frequency")
    require(type(frequency) is int and frequency > 0, "invalid QPC frequency")
    trace = trial.get("trace")
    require(isinstance(trace, list), "trial trace must be a list")
    events = event_map(trace, frequency)
    route = choose_route(events)
    stamps = {
        key: exactly_one(events, names[0])
        for key, names in route.items()
    }
    for name in COMMON_EVENTS:
        stamps[name] = exactly_one(events, name)

    raw_edits = trial.get("events")
    require(isinstance(raw_edits, list) and len(raw_edits) == 1, "expected one target edit")
    edit = raw_edits[0]
    require(
        isinstance(edit, list)
        and len(edit) == 2
        and edit[0] == "title"
        and type(edit[1]) is int,
        "expected a single title edit timestamp",
    )
    edit_tick = edit[1]

    before = trial.get("form_before")
    after = trial.get("form_after")
    require(
        isinstance(before, list)
        and isinstance(after, list)
        and len(before) == len(after) == 4
        and before[0] == "未命名"
        and after[0] == "白云"
        and before[1] is False
        and after[1] is False
        and type(before[2]) is int
        and type(after[2]) is int
        and after[2] == before[2] + 1
        and before[3] == after[3],
        "target state does not prove exactly one title-only edit",
    )
    require(
        stamps["dispatch_requested"] <= edit_tick <= stamps["dispatch_ack"],
        "target edit is outside dispatch interval",
    )
    require(
        stamps["trigger"]
        <= stamps["audio_begin"]
        <= stamps["speech_start"]
        < stamps["speech_end"]
        <= stamps["asr_final"]
        <= stamps["plan"]
        <= stamps["plan_validated"]
        <= stamps["discovery_complete"]
        <= stamps["direct_admitted"]
        <= stamps["dispatch_requested"]
        <= edit_tick
        <= stamps["dispatch_ack"]
        <= stamps["control_readback_verified"]
        <= stamps["readback_verified"],
        "trace stages are out of order",
    )

    def duration(left: str | int, right: str | int) -> float:
        left_tick = stamps[left] if isinstance(left, str) else left
        right_tick = stamps[right] if isinstance(right, str) else right
        return qpc_ms(left_tick, right_tick, frequency)

    values = {
        "trigger_to_edit_ms": duration("trigger", edit_tick),
        "speech_start_to_edit_ms": duration("speech_start", edit_tick),
        "speech_ms": duration("speech_start", "speech_end"),
        "asr_tail_ms": duration("speech_end", "asr_final"),
        "plan_parse_ms": duration("asr_final", "plan"),
        "plan_validation_ms": duration("plan", "plan_validated"),
        "decision_ms": duration("asr_final", "plan_validated"),
        "plan_to_fresh_observation_ms": duration("plan_validated", "discovery_complete"),
        "lease_admission_ms": duration("discovery_complete", "direct_admitted"),
        "dispatch_submit_ms": duration("direct_admitted", "dispatch_requested"),
        "dispatch_to_edit_ms": duration("dispatch_requested", edit_tick),
        "edit_to_ack_ms": duration(edit_tick, "dispatch_ack"),
        "dispatch_roundtrip_ms": duration("dispatch_requested", "dispatch_ack"),
        "ack_to_readback_ms": duration("dispatch_ack", "readback_verified"),
        "operation_ms": duration("plan_validated", "readback_verified"),
        "speech_to_readback_ms": duration("speech_start", "readback_verified"),
        "request_to_readback_ms": duration("dispatch_requested", "readback_verified"),
    }
    return {
        "case": case,
        "pair": pair,
        "arm": arm,
        "route": "live" if route is LIVE_EVENTS else "local",
        **values,
    }


def load_jsonl(path: Path) -> list[dict[str, object]]:
    rows = []
    with path.open(encoding="utf-8-sig") as stream:
        for line_number, line in enumerate(stream, 1):
            if not line.strip():
                continue
            entry = json.loads(line)
            case = entry["case"]
            match = CASE_PATTERN.fullmatch(case)
            require(match is not None, f"invalid case on line {line_number}")
            rows.append(
                metric_row(
                    entry["trial"],
                    int(entry["pair"]),
                    normalize_arm(entry["arm"]),
                    case,
                )
            )
    return rows


def load_trial_root(path: Path) -> list[dict[str, object]]:
    require(path.is_dir() and not path.is_symlink(), f"missing trial directory {path}")
    rows = []
    for directory in sorted(path.iterdir()):
        if not directory.is_dir() or directory.is_symlink():
            continue
        match = CASE_PATTERN.fullmatch(directory.name)
        if not match:
            continue
        trial_path = directory / "trial-0.json"
        require(trial_path.is_file() and not trial_path.is_symlink(), f"missing {trial_path}")
        with trial_path.open(encoding="utf-8-sig") as stream:
            trial = json.load(stream)
        rows.append(
            metric_row(
                trial,
                int(match.group("pair")),
                normalize_arm(match.group("arm")),
                directory.name,
            )
        )
    require(rows, f"no pairNN-before/after trials found below {path}")
    return rows


def summarize(values: list[float]) -> dict[str, object]:
    if not values:
        return {"count": 0}
    return {
        "count": len(values),
        "p50": nearest_rank(values, 0.50),
        "p90": nearest_rank(values, 0.90),
        "p95": nearest_rank(values, 0.95),
        "mean": round(statistics.fmean(values), 3),
        "min": round(min(values), 3),
        "max": round(max(values), 3),
    }


def grouped_metrics(rows: list[dict[str, object]]) -> dict[str, dict[str, object]]:
    result = {}
    for arm in ("before", "after", "all"):
        selected = rows if arm == "all" else [row for row in rows if row["arm"] == arm]
        result[arm] = {
            name: summarize([float(row[name]) for row in selected])
            for name in METRIC_NAMES
        }
    return result


def paired_comparison(rows: list[dict[str, object]]) -> dict[str, object]:
    pairs: dict[int, dict[str, dict[str, object]]] = {}
    for row in rows:
        pair = int(row["pair"])
        arm = str(row["arm"])
        require(arm in ("before", "after"), "unknown arm")
        require(arm not in pairs.setdefault(pair, {}), f"duplicate {pair}-{arm}")
        pairs[pair][arm] = row
    complete = {pair: value for pair, value in pairs.items() if len(value) == 2}
    require(len(complete) == len(pairs), "incomplete before/after pair")
    result = {"pairs": len(complete), "metrics": {}}
    for name in METRIC_NAMES:
        savings = [
            float(value["before"][name]) - float(value["after"][name])
            for value in complete.values()
        ]
        result["metrics"][name] = {
            "before": summarize([float(value["before"][name]) for value in complete.values()]),
            "after": summarize([float(value["after"][name]) for value in complete.values()]),
            "median_paired_saving_ms": nearest_rank(savings, 0.50),
            "faster_pairs": sum(value > 0 for value in savings),
        }
    return result


def evaluate_gates(grouped: dict[str, dict[str, object]]) -> list[dict[str, object]]:
    result = []
    for gate_id, metric, arm, limit, percentile in PROPOSED_GATES:
        summary = grouped.get(arm, {}).get(metric, {})
        actual = summary.get(percentile)
        if actual is None:
            status = "insufficient_samples"
        else:
            status = "pass" if actual <= limit else "fail"
        result.append(
            {
                "id": gate_id,
                "arm": arm,
                "metric": metric,
                "percentile": percentile,
                "limit_ms": limit,
                "actual_ms": actual,
                "status": status,
            }
        )
    return result


def analyze(rows: list[dict[str, object]], source: str) -> dict[str, object]:
    require(rows, "no trace rows")
    arms = {str(row["arm"]) for row in rows}
    routes = {str(row["route"]) for row in rows}
    return {
        "schema": 1,
        "source": source,
        "samples": len(rows),
        "pairs": len({int(row["pair"]) for row in rows}),
        "arms": sorted(arms),
        "routes": sorted(routes),
        "metrics_ms": grouped_metrics(rows),
        "paired": paired_comparison(rows) if {"before", "after"} <= arms else None,
        "proposed_gates": evaluate_gates(grouped_metrics(rows)),
        "rows": rows,
    }


def write_csv(path: Path, rows: list[dict[str, object]]) -> None:
    require(rows, "cannot write an empty CSV")
    with path.open("x", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, fieldnames=list(rows[0]), lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    source = parser.add_mutually_exclusive_group(required=True)
    source.add_argument("--evidence", type=Path, help="voice_latency JSONL manifest")
    source.add_argument("--trial-root", type=Path, help="directory containing pairNN-a/b/trial-0.json")
    parser.add_argument("--csv-out", type=Path)
    parser.add_argument("--json-out", type=Path)
    parser.add_argument("--fail-on-gate", action="store_true")
    parser.add_argument("--quiet", action="store_true")
    args = parser.parse_args()

    if args.evidence:
        rows = load_jsonl(args.evidence)
        source_name = str(args.evidence)
    else:
        rows = load_trial_root(args.trial_root)
        source_name = str(args.trial_root)
    report = analyze(rows, source_name)
    if args.csv_out:
        write_csv(args.csv_out, rows)
    if args.json_out:
        with args.json_out.open("x", encoding="utf-8") as stream:
            json.dump(report, stream, ensure_ascii=False, indent=2)
            stream.write("\n")
    if not args.quiet:
        print(
            json.dumps(
                {key: value for key, value in report.items() if key != "rows"},
                ensure_ascii=False,
                indent=2,
            )
        )
    if args.fail_on_gate and any(gate["status"] == "fail" for gate in report["proposed_gates"]):
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
