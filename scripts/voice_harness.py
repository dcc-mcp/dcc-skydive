"""Automated voice diagnostic, doctor, and regression harness for DCC Buddy Voice.

Combines headless environment checks (`--doctor --json`), structured telemetry
auditing (`voice-diag.jsonl` + CueMesh `cuemesh.db`), and synthetic WAV local
ASR self-tests into one repeatable CLI so voice/language/audio regressions are
immediately visible without manual guesswork.
"""

from __future__ import annotations

import argparse
import json
import os
import sqlite3
import subprocess
import sys
import time
from collections import Counter
from pathlib import Path, PurePosixPath
from typing import Any


def classify_script(text: str) -> dict[str, Any]:
    """Classify script composition to flag Whisper/Realtime language drift."""
    cjk = 0
    latin = 0
    unexpected = 0
    first_unexpected = None
    for ch in text:
        code = ord(ch)
        if (
            0x4E00 <= code <= 0x9FFF
            or 0x3400 <= code <= 0x4DBF
            or 0xF900 <= code <= 0xFAFF
            or 0x20000 <= code <= 0x2A6DF
        ):
            cjk += 1
        elif ch.isascii() and ch.isalpha():
            latin += 1
        else:
            name = _unexpected_script(code)
            if name is not None:
                unexpected += 1
                if first_unexpected is None:
                    first_unexpected = name
    total = cjk + latin + unexpected
    if total == 0:
        dominant = "empty"
    elif unexpected > 0 and unexpected >= cjk and unexpected >= latin:
        dominant = first_unexpected or "unexpected"
    elif cjk > 0 and latin > 0:
        dominant = "mixed_zh_en"
    elif cjk > 0:
        dominant = "zh"
    else:
        dominant = "en"
    return {
        "dominant": dominant,
        "cjk": cjk,
        "latin": latin,
        "unexpected": unexpected,
        "unexpected_script": first_unexpected,
        "likely_drift": unexpected >= 2 and cjk == 0 and latin <= 1,
    }


def _unexpected_script(code: int) -> str | None:
    ranges = (
        (0x0900, 0x097F, "devanagari"),
        (0x0980, 0x09FF, "bengali"),
        (0x0A00, 0x0A7F, "gurmukhi"),
        (0x0A80, 0x0AFF, "gujarati"),
        (0x0B00, 0x0B7F, "oriya"),
        (0x0B80, 0x0BFF, "tamil"),
        (0x0C00, 0x0C7F, "telugu"),
        (0x0C80, 0x0CFF, "kannada"),
        (0x0D00, 0x0D7F, "malayalam"),
        (0x0E00, 0x0E7F, "thai"),
        (0x0600, 0x06FF, "arabic"),
        (0x0750, 0x077F, "arabic"),
        (0x0400, 0x04FF, "cyrillic"),
        (0x0590, 0x05FF, "hebrew"),
        (0x0370, 0x03FF, "greek"),
        (0xAC00, 0xD7AF, "hangul"),
        (0x1100, 0x11FF, "hangul"),
        (0x3040, 0x30FF, "kana"),
    )
    for lo, hi, name in ranges:
        if lo <= code <= hi:
            return name
    return None


def default_voice_root() -> Path:
    if sys.platform == "win32":
        base = Path(os.environ.get("LOCALAPPDATA", Path.home() / "AppData/Local"))
        return base / "DccBuddy" / "Voice"
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "DccBuddy" / "Voice"
    xdg = os.environ.get("XDG_CONFIG_HOME")
    base = Path(xdg) if xdg else Path.home() / ".config"
    return base / "DccBuddy" / "Voice"


def default_state_root() -> Path:
    if sys.platform == "win32":
        base = Path(os.environ.get("LOCALAPPDATA", Path.home() / "AppData/Local"))
        return base / "DccBuddy" / "Voice"
    if sys.platform == "darwin":
        return Path.home() / "Library" / "Application Support" / "DccBuddy" / "Voice"
    xdg = os.environ.get("XDG_STATE_HOME", "")
    base = (
        Path(xdg)
        if xdg and PurePosixPath(xdg).is_absolute()
        else Path.home() / ".local" / "state"
    )
    return base / "DccBuddy" / "Voice"


def resolve_diag_log(explicit: Path | None) -> Path:
    if explicit is not None:
        return explicit
    env_path = os.environ.get("DCC_BUDDY_DIAG_PATH", "")
    if env_path.strip():
        return Path(env_path)
    return default_voice_root() / "Logs" / "voice-diag.jsonl"


def audit_diag_jsonl(path: Path) -> dict[str, Any]:
    if not path.is_file():
        return {
            "exists": False,
            "path": str(path),
            "events": 0,
            "alerts": [],
        }
    events = 0
    counts: Counter[str] = Counter()
    max_underruns = 0
    max_ducked = 0
    max_clipped = 0
    max_jitter_ms = 0
    max_rtt_ms = 0
    provider_errors = 0
    script_anomalies = 0
    downmix_modes: Counter[str] = Counter()
    plan_errors: list[str] = []

    with path.open(encoding="utf-8", errors="replace") as stream:
        for line in stream:
            line = line.strip()
            if not line:
                continue
            try:
                item = json.loads(line)
            except json.JSONDecodeError:
                continue
            events += 1
            kind = str(item.get("event", ""))
            data = item.get("data") or {}
            counts[kind] += 1
            if kind == "transcript.script_anomaly":
                script_anomalies += 1
            elif kind == "rtc.state" and data.get("state") == "provider_error":
                provider_errors += 1
            elif kind == "rtc.metrics":
                max_underruns = max(max_underruns, int(data.get("underruns", 0)))
                max_ducked = max(max_ducked, int(data.get("ducked_frames", 0)))
                max_jitter_ms = max(max_jitter_ms, int(data.get("jitter_ms", 0)))
                max_rtt_ms = max(max_rtt_ms, int(data.get("rtt_ms", 0)))
            elif kind == "audio.health":
                max_clipped = max(max_clipped, int(data.get("clipped_frames", 0)))
                mode = str(data.get("downmix", ""))
                if mode:
                    downmix_modes[mode] += 1
            elif kind == "plan.failed":
                err = str(data.get("error", "")).strip()
                if err:
                    plan_errors.append(err)

    alerts = []
    if script_anomalies:
        alerts.append(f"detected {script_anomalies} live transcript script anomaly event(s)")
    if provider_errors:
        alerts.append(f"detected {provider_errors} realtime provider_error disconnect(s)")
    if max_underruns >= 5:
        alerts.append(f"WebView audio playout underruns reached {max_underruns}")
    if max_clipped >= 20:
        alerts.append(f"microphone clipping observed ({max_clipped} frames >= 0.99 peak)")

    return {
        "exists": True,
        "path": str(path),
        "events": events,
        "counts": dict(counts),
        "script_anomalies": script_anomalies,
        "provider_errors": provider_errors,
        "max_underruns": max_underruns,
        "max_ducked_frames": max_ducked,
        "max_clipped_frames": max_clipped,
        "max_jitter_ms": max_jitter_ms,
        "max_rtt_ms": max_rtt_ms,
        "downmix_modes": dict(downmix_modes),
        "recent_plan_errors": plan_errors[-5:],
        "alerts": alerts,
    }


def audit_cuemesh_db(db_path: Path, limit_turns: int = 30) -> dict[str, Any]:
    if not db_path.is_file():
        return {"exists": False, "path": str(db_path), "live_turns": 0, "alerts": []}

    conn = sqlite3.connect(f"file:{db_path}?mode=ro", uri=True)
    try:
        cur = conn.cursor()
        rows = cur.execute(
            """
            SELECT id, session_id, status, prompt, options_json, last_error, created_at
            FROM tasks
            WHERE source = 'live'
            ORDER BY rowid DESC
            LIMIT ?
            """,
            (limit_turns,),
        ).fetchall()
        msg_map: dict[str, str] = {}
        for task_id, *_ in rows:
            mid = f"msg_{task_id}_assistant"
            row = cur.execute(
                "SELECT content FROM messages WHERE id = ?", (mid,)
            ).fetchone()
            if row and row[0]:
                msg_map[task_id] = str(row[0])
    finally:
        conn.close()

    scripts: Counter[str] = Counter()
    models: Counter[str] = Counter()
    drifted_turns = []
    ask_turns = 0
    action_turns = 0
    failed_or_cancelled = 0

    for task_id, session_id, status, prompt, options_json, last_error, created_at in rows:
        prompt_text = str(prompt or "")
        prof = classify_script(prompt_text)
        scripts[prof["dominant"]] += 1
        if prof["likely_drift"]:
            drifted_turns.append(
                {
                    "task_id": task_id,
                    "session_id": session_id,
                    "script": prof["dominant"],
                    "preview": prompt_text[:60],
                    "created_at": created_at,
                }
            )
        if options_json:
            try:
                opts = json.loads(options_json)
                key = f"{opts.get('model') or 'default'}:{opts.get('effort') or 'default'}"
                models[key] += 1
            except json.JSONDecodeError:
                pass
        if status != "completed":
            failed_or_cancelled += 1
        reply = msg_map.get(task_id, "").strip()
        if reply.startswith("{"):
            try:
                parsed = json.loads(reply)
                if parsed.get("ask"):
                    ask_turns += 1
                elif parsed.get("goal") or parsed.get("controls") or parsed.get("edit"):
                    action_turns += 1
            except json.JSONDecodeError:
                pass

    total = len(rows)
    alerts = []
    if drifted_turns:
        alerts.append(
            f"{len(drifted_turns)}/{total} recent live turns had non-zh/en script drift "
            f"(latest: {drifted_turns[0]['script']})"
        )
    if total >= 3 and action_turns == 0 and ask_turns >= 3:
        alerts.append(
            f"execution stall: {ask_turns}/{total} recent live turns returned ask-only with 0 actions"
        )
    if failed_or_cancelled:
        alerts.append(f"{failed_or_cancelled}/{total} recent live turns did not complete")

    return {
        "exists": True,
        "path": str(db_path),
        "live_turns": total,
        "script_counts": dict(scripts),
        "model_effort_counts": dict(models),
        "action_turns": action_turns,
        "ask_turns": ask_turns,
        "failed_or_cancelled": failed_or_cancelled,
        "drifted_turns": drifted_turns[:10],
        "alerts": alerts,
    }


def run_doctor(exe: Path) -> dict[str, Any]:
    proc = subprocess.run(
        [str(exe), "--doctor", "--json"],
        capture_output=True,
        text=True,
        encoding="utf-8",
        timeout=20,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"--doctor exited with {proc.returncode}: {(proc.stderr or proc.stdout).strip()}"
        )
    return json.loads(proc.stdout)


def run_selftest(exe: Path, fixtures: list[tuple[Path, str]]) -> dict[str, Any]:
    results = []
    passed = 0
    for wav, expected in fixtures:
        t0 = time.perf_counter()
        proc = subprocess.run(
            [str(exe), "--self-test", str(wav), expected],
            capture_output=True,
            text=True,
            encoding="utf-8",
            timeout=30,
            check=False,
        )
        ms = round((time.perf_counter() - t0) * 1000, 1)
        ok = proc.returncode == 0
        if ok:
            passed += 1
        results.append(
            {
                "wav": str(wav),
                "expected": expected,
                "ok": ok,
                "elapsed_ms": ms,
                "error": "" if ok else (proc.stderr or proc.stdout).strip(),
            }
        )
    return {
        "total": len(results),
        "passed": passed,
        "ok": passed == len(results),
        "cases": results,
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--exe",
        type=Path,
        help="Path to dcc-buddy-voice executable (required for --doctor / --selftest)",
    )
    parser.add_argument("--doctor", action="store_true", help="Run headless --doctor --json check")
    parser.add_argument(
        "--audit",
        action="store_true",
        help="Audit local voice-diag.jsonl and CueMesh cuemesh.db",
    )
    parser.add_argument("--diag-log", type=Path, help="Override path to voice-diag.jsonl")
    parser.add_argument("--cuemesh-db", type=Path, help="Override path to cuemesh.db")
    parser.add_argument(
        "--selftest",
        action="append",
        nargs=2,
        metavar=("WAV", "EXPECTED"),
        help="Run --self-test WAV EXPECTED (may be repeated)",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Exit non-zero if any check fails or any audit alert is raised",
    )
    args = parser.parse_args(argv)

    if not (args.doctor or args.audit or args.selftest):
        args.audit = True

    report: dict[str, Any] = {"ok": True, "alerts": []}

    if args.doctor:
        if not args.exe:
            parser.error("--doctor requires --exe")
        doc = run_doctor(args.exe)
        report["doctor"] = doc
        if not doc.get("ok"):
            report["ok"] = False
            report["alerts"].append("doctor reported unhealthy local environment")

    if args.audit:
        diag_path = resolve_diag_log(args.diag_log)
        db_path = args.cuemesh_db or (
            default_state_root() / "CueMesh" / "native-voice" / "data" / "cuemesh.db"
        )
        diag_res = audit_diag_jsonl(diag_path)
        db_res = audit_cuemesh_db(db_path)
        report["diag_log"] = diag_res
        report["cuemesh_db"] = db_res
        if not diag_res.get("exists"):
            report["ok"] = False
            report["alerts"].append(f"diagnostic log not found: {diag_path}")
        if not db_res.get("exists"):
            report["ok"] = False
            report["alerts"].append(f"cuemesh database not found: {db_path}")
        report["alerts"].extend(diag_res.get("alerts", []))
        report["alerts"].extend(db_res.get("alerts", []))
        if report["alerts"]:
            report["ok"] = False

    if args.selftest:
        if not args.exe:
            parser.error("--selftest requires --exe")
        fixtures = [(Path(w), exp) for w, exp in args.selftest]
        st = run_selftest(args.exe, fixtures)
        report["selftest"] = st
        if not st["ok"]:
            report["ok"] = False
            report["alerts"].append(
                f"selftest failed ({st['passed']}/{st['total']} passed)"
            )

    print(json.dumps(report, ensure_ascii=False, indent=2))
    if args.strict and not report["ok"]:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
