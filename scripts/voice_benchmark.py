"""Audit one-utterance DCC SkyDive fixture traces, without invoking a model or UI."""

import argparse
import csv
import hashlib
import json
import math
import re
import shutil
import statistics
import subprocess
from collections import defaultdict
from pathlib import Path


def require(test, reason):
    if not test:
        raise ValueError(reason)


def digest(path):
    result = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1 << 20), b""):
            result.update(block)
    return result.hexdigest()


def local_path(directory, name):
    require(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9_.-]{0,124}", name), "unsafe file name")
    path = directory / name
    require(path.is_file() and not path.is_symlink(), f"missing or linked file {name}")
    return path


def events(path):
    stamps = []
    with path.open(encoding="utf-8-sig", newline="") as stream:
        for row in csv.reader(stream):
            if not stamps and row in (
                ["elapsed_ms", "event"],
                ["elapsed_ms", "event", "since_last_voiced_frame_ms"],
            ):
                continue
            require(
                len(row) in (2, 3)
                and row[0].isdigit()
                and re.fullmatch(r"[a-z][a-z_0-9]+", row[1]),
                "invalid trace",
            )
            t = int(row[0])
            require(not stamps or t >= stamps[-1][0], "non-monotonic clock")
            stamps.append((t, row[1]))
    require(stamps, "empty trace")
    return stamps


def summarize(stamps, verdict):
    require(
        verdict
        in {
            "verified",
            "unchanged",
            "partial",
            "refused",
            "failed",
            "assisted",
            "mismatch",
        },
        "unknown verdict",
    )
    by_event = defaultdict(list)
    previous = -1
    for t, event in stamps:
        require(t >= previous, "clock moved backwards")
        previous = t
        by_event[event].append(t)

    def first(name):
        return by_event[name][0] if by_event[name] else None

    def one(name):
        require(len(by_event[name]) == 1, f"expected one {name} per sample")
        return first(name)

    start = one("desktop_peer_start")
    connected = one("desktop_connected")
    begin = one("rtc_sample_begin")
    end = one("rtc_last_voiced_frame")
    require(
        start <= connected <= begin <= end <= one("rtc_sample_end"),
        "invalid sample boundaries",
    )
    require(
        len(by_event["live_final_received"]) <= 1,
        "split multi-utterance trials before scoring",
    )
    require(
        len(by_event["live_plan_accepted"]) <= 1, "multiple plans for one utterance"
    )
    require(
        len(by_event["voice_planner_reused"]) + len(by_event["voice_planner_ready"])
        == 1,
        "ambiguous session",
    )
    fresh = first("voice_planner_ready")
    reused = first("voice_planner_reused")
    require(
        start <= (fresh if fresh is not None else reused) <= connected,
        "planner was not ready for the call",
    )
    transport = first("rtc_transport_connected")
    if transport is not None:
        require(
            start
            <= one("voice_service_answer")
            <= one("desktop_answer")
            <= one("rtc_transport_connected")
            <= connected
            <= begin,
            "sample started before the verified transport",
        )
    requested_read = first("independent_read_requested")
    if requested_read is not None:
        require(
            one("independent_reader_ready")
            <= one("dispatch_requested")
            <= one("dispatch_ack")
            <= one("independent_read_requested")
            <= one("control_readback_verified"),
            "independent verification used an early observation",
        )
    wait = pending = None
    pauses, receipts = [], []
    stopped = False
    review = None
    review_ms = 0
    resume_stage = None
    positions = []
    lookup = plan_at = None
    for t, name in stamps:
        if name == "agent_plan_received":
            plan_at, lookup = t, None
        elif name == "numeric_controls_resolved":
            lookup = t
        elif name == "numeric_group_verified":
            require(plan_at is not None and lookup is not None and plan_at <= lookup <= t,
                    "numeric group has no associated decision or lookup")
            positions.append((lookup - plan_at, t - plan_at))
            lookup = plan_at = None
        if name == "recorder_wait":
            require(wait is None, "nested recording barrier")
            wait = t
        elif name == "recorder_ready":
            require(wait is not None, "unsolicited recording acknowledgement")
            pauses.append((wait, t))
            wait = None
        elif name == "local_fence_closed" and t >= begin:
            stopped = True
        elif name == "focus_review_started":
            require(review is None and not stopped, "invalid focus review")
            review = t
        elif name in ("focus_review_approved", "focus_review_declined"):
            require(review is not None, "unrequested focus approval")
            review_ms += t - review
            review = None
            if name == "focus_review_declined":
                stopped = True
            else:
                resume_stage = "approved"
        elif name == "focus_resume_replan":
            require(
                resume_stage == "approved" and review is None and not stopped,
                "invalid resume",
            )
            # An outstanding request retains its unmatched count, never an ack.
            pending = None
            resume_stage = "awaiting_frame"
        elif name == "frame_ready" and resume_stage == "awaiting_frame":
            resume_stage = "awaiting_plan"
        elif name == "agent_plan_received" and resume_stage is not None:
            require(
                resume_stage == "awaiting_plan", "resumed without a new observation"
            )
            resume_stage = None
        elif name in ("dispatch_requested", "exchange_launch_requested"):
            require(
                not stopped
                and wait is None
                and review is None
                and resume_stage is None,
                "input after stop, before recording or during focus review",
            )
            require(
                first("live_plan_accepted") is not None
                and t >= first("live_plan_accepted"),
                "input before verified plan",
            )
            if name == "dispatch_requested":
                require(pending is None, "unacknowledged input was repeated")
                pending = t
        elif name in ("dispatch_ack", "dispatch_with_frame_ack"):
            require(pending is not None, "acknowledgement without input")
            receipts.append((pending, t))
            pending = None
    if wait is not None:
        require(
            verdict in ("failed", "refused", "partial"), "incomplete recording barrier"
        )
    launches = by_event["exchange_launch_requested"]
    accepted = by_event["exchange_launch_accepted"]
    require(len(accepted) <= len(launches) <= 2, "unexpected number of launches")
    for i, ack in enumerate(accepted):
        require(
            launches[i] <= ack and (i + 1 == len(launches) or ack <= launches[i + 1]),
            "out-of-order launch",
        )
    final, plan = first("live_final_received"), first("live_plan_accepted")
    if final is not None:
        require(begin <= final, "final arrived before the sample started")
    if plan is not None:
        require(
            final is not None and final <= one("live_run_verified") <= plan,
            "unverified handoff",
        )
    verified = first("readback_verified")
    if verdict in ("verified", "unchanged"):
        require(
            plan is not None
            and pending is None
            and len(by_event["readback_verified"]) == 1,
            "missing result check",
        )
        require(
            not by_event["plan_failed"] and not by_event["screen_needs_review"],
            "unresolved result",
        )
        require(verified >= plan and not launches, "wrong outcome for field task")
        if verdict == "verified":
            if by_event["live_form_selected"]:
                require(
                    1 <= len(receipts) <= 8
                    and len(receipts) == len(by_event["step_verified"]),
                    "missing step verification",
                )
                checks = by_event["step_verified"]
                for index, (_, ack) in enumerate(receipts):
                    following = (
                        receipts[index + 1][0]
                        if index + 1 < len(receipts)
                        else one("form_readback_verified")
                    )
                    require(
                        ack <= checks[index] <= following <= verified,
                        "invalid intermediate check",
                    )
            else:
                require(
                    len(receipts) == 1,
                    "field edit needs exactly one dispatch and receipt",
                )
                require(
                    receipts[0][1] <= one("control_readback_verified") <= verified,
                    "readback must follow the receipt",
                )
        else:
            require(
                not receipts and one("field_baseline_matched") <= verified,
                "already satisfied must not write",
            )
    if verdict == "refused":
        require(
            not receipts and pending is None and not launches, "refusal had an input"
        )
    if verdict == "failed":
        require(first("plan_failed") is not None, "missing failure event")
    if verdict == "mismatch":
        require(
            verified is not None,
            "a false success requires an application success claim",
        )

    def relative(value):
        return None if value is None else value - end

    issued = first("dispatch_requested")
    first_ack = receipts[0][1] if receipts else None
    return {
        "session": "new" if fresh is not None else "reused",
        "dial_ms": connected - start,
        "transport_ms": None if transport is None else transport - start,
        "independent_read_ms": None
        if requested_read is None
        else first("control_readback_verified") - requested_read,
        "draft_ms": relative(first("rtc_caption_rendered")),
        "final_ms": relative(final),
        "transcript_ms": relative(first("live_transcript_rendered")),
        "decision_ms": relative(plan),
        "launch_ms": relative(first("exchange_launch_requested")),
        "launch_ack_ms": relative(first("exchange_launch_accepted")),
        "editor_ms": relative(first("exchange_window_found")),
        "record_wait_ms": sum(b - a for a, b in pauses),
        "focus_review_ms": review_ms,
        "resume_count": len(by_event["focus_resume_replan"]),
        "numeric_groups": len(by_event["numeric_group_verified"]),
        "first7_lookup_ms": statistics.median(p[0] for p in positions[:7]) if len(positions) >= 7 else None,
        "first7_group_ms": statistics.median(p[1] for p in positions[:7]) if len(positions) >= 7 else None,
        "input_ms": relative(issued),
        "ack_ms": relative(first_ack),
        "input_to_ack_ms": first_ack - issued if first_ack is not None else None,
        "readback_ms": relative(verified),
        "control_ms": relative(first("control_readback_verified")),
        "attempts": len(by_event["dispatch_requested"]),
        "acks": len(receipts),
        "stale_plans": len(by_event["stale_step_discarded"]),
    }


def percentile(values, fraction):
    if not values:
        return None
    return sorted(values)[math.ceil(len(values) * fraction) - 1]


def check_media(directory, role, item):
    path = local_path(directory, item["file"])
    require(digest(path) == item["sha256"], f"media mismatch {path.name}")
    require(
        path.suffix == (".wav" if role == "sample" else ".mp4"), "unexpected media type"
    )
    for program in ("ffprobe", "ffmpeg"):
        require(shutil.which(program), f"{program} required for full verification")
    probe = subprocess.check_output(
        [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "stream=codec_name,codec_type,duration,sample_rate,channels",
            "-of",
            "json",
            str(path),
        ]
    )
    (track,) = json.loads(probe)["streams"]
    if role == "sample":
        require(
            track["codec_name"] == "pcm_s16le"
            and track["sample_rate"] == "48000"
            and track["channels"] == 1,
            "wrong voice fixture",
        )
    else:
        require(
            track["codec_name"] == "h264" and float(track["duration"]) > 0,
            "unplayable video",
        )
    subprocess.run(
        [
            "ffmpeg",
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-threads",
            "3",
            "-i",
            str(path),
            "-f",
            "null",
            "-",
        ],
        check=True,
    )


def validate_form(case, result):
    # Separate accessibility observation of the disposable canvas, not an
    # acknowledgement copied from the client. Never normalize the read value.
    before, after = case["target_before"], case["target_after"]
    for state in (before, after):
        title, grid, edits, toggles = state
        require(isinstance(title, str) and type(grid) is bool, "invalid field readback")
        require(
            all(type(n) is int and n >= 0 for n in (edits, toggles)), "invalid counters"
        )
    changes = [int(before[0] != "蓝天"), int(before[1] is not True)]
    delta = [after[k] - before[k] for k in (2, 3)]
    correct = after[:2] == ["蓝天", True] and delta == changes
    if case["verdict"] in ("verified", "unchanged"):
        require(correct, "the independent observation disagrees with the expected form")
        require(
            result["acks"] == result["attempts"] == sum(delta),
            "unexpected number of form inputs",
        )
    elif case["verdict"] == "mismatch":
        require(not correct, "mismatch needs external evidence")
    else:
        require(
            case["verdict"] in ("partial", "failed", "refused", "assisted"),
            "invalid form verdict",
        )


def audit(manifest, media=None):
    spec = json.loads(manifest.read_text(encoding="utf-8"))
    require(spec["schema"] == 1 and spec["cases"], "empty or unsupported manifest")
    require(
        spec["speech"] == "synthetic-mandarin",
        "only synthetic Mandarin samples are supported",
    )
    records, seen, trace_hashes, verified_files = [], set(), set(), set()
    for case in spec["cases"]:
        name = case["id"]
        require(
            re.fullmatch(r"[a-z0-9-]+", name) and name not in seen,
            "duplicate or invalid case",
        )
        require(re.fullmatch(r"[a-z0-9.-]+", case["build"]), "invalid build label")
        require(
            case["scenario"] in ("single-field", "transfer-ten", "form-pair"),
            "invalid scenario",
        )
        require(
            case["scenario"] != "transfer-ten"
            or case["verdict"] not in ("verified", "unchanged"),
            "cross-app completion needs a separate scene check",
        )
        seen.add(name)
        trace = local_path(manifest.parent, case["trace"])
        checksum = digest(trace)
        require(
            checksum == case["sha256"] and checksum not in trace_hashes,
            f"changed or duplicate trace {name}",
        )
        trace_hashes.add(checksum)
        result = summarize(events(trace), case["verdict"])
        if case["scenario"] == "form-pair":
            validate_form(case, result)
        if case["scenario"] == "single-field" and "target_before" in case:
            before = case["target_before"]
            require(
                case["target_after"] == ["白云", before[1], before[2] + 1, before[3]],
                "unexpected independent field result",
            )
        refs = case["media"]
        require("sample" in refs and "buddy" in refs, "missing call evidence")
        if result["attempts"] or case["verdict"] in ("verified", "unchanged"):
            require("target" in refs, "missing target evidence")
        for role, item in refs.items():
            require(role in ("sample", "buddy", "target"), "unexpected media role")
            require(
                re.fullmatch(r"[a-f0-9]{64}", item["sha256"]), "invalid media digest"
            )
            key = (role, item["file"], item["sha256"])
            if media is not None and key not in verified_files:
                check_media(media, role, item)
                verified_files.add(key)
        records.append(
            dict(
                id=name,
                scenario=case["scenario"],
                build=case["build"],
                sample=refs["sample"]["sha256"],
                verdict=case["verdict"],
                **result,
            )
        )
    return records


def groups(records):
    splits = defaultdict(list)
    for row in records:
        splits[(row["scenario"], row["build"], row["sample"], row["session"])].append(
            row
        )
    for key, rows in splits.items():
        completed = [row for row in rows if row["verdict"] == "verified"]
        times = [row["input_ms"] for row in completed]
        yield {
            "scenario": key[0],
            "build": key[1],
            "sample": key[2],
            "session": key[3],
            "trials": len(rows),
            "verified_edits": len(completed),
            "input_p50_ms": percentile(times, 0.50),
            "input_p95_ms": percentile(times, 0.95),
            "enough_verified_edits": len(times) >= 30,
        }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("manifest", type=Path, nargs="?")
    parser.add_argument(
        "--media",
        type=Path,
        help="Check local recording digests and decode every stream",
    )
    parser.add_argument("--csv", type=Path, help="Create a new per-trial CSV")
    parser.add_argument(
        "--trace",
        type=Path,
        help="Inspect one new trace instead of the historical manifest",
    )
    parser.add_argument(
        "--verdict",
        choices=(
            "verified",
            "unchanged",
            "partial",
            "refused",
            "failed",
            "assisted",
            "mismatch",
        ),
    )
    args = parser.parse_args()
    if args.trace:
        require(
            args.verdict and not args.media and not args.csv and not args.manifest,
            "single trace requires an independently checked verdict",
        )
        print(json.dumps(summarize(events(args.trace), args.verdict), indent=2))
        return
    require(
        args.manifest and not args.verdict,
        "supply a manifest or --trace with --verdict",
    )
    rows = audit(args.manifest, args.media)
    if args.csv:
        with args.csv.open("x", newline="", encoding="utf-8-sig") as output:
            writer = csv.DictWriter(output, fieldnames=rows[0].keys())
            writer.writeheader()
            writer.writerows(rows)
    print(
        json.dumps(
            {
                "media_verified": args.media is not None,
                "cases": rows,
                "groups": list(groups(rows)),
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
