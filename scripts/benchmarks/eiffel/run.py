#!/usr/bin/env python3
"""Reproduce the README "One prompt, five modes / Paris, 1888" benchmark.

Runs the Distill CLI headless once per execution mode in a fresh project dir,
then reads that run's session logs to produce results.json.
"""

import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.parse
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

MODES = ["ultrasave", "ultrafast", "ultracode", "auto", "normal"]
HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[2]
DEFAULT_PROMPT_FILE = HERE / "prompt.txt"
RENDER_SCRIPT = HERE / "render.mjs"
DEFAULT_PRICES_FILE = REPO_ROOT / "tools/task_cost_eval/results/requested-20261016-pricing.json"
USD_TICKS_PER_USD = 1e10  # crates/codegen/distill-shell/src/extensions/notification.rs
ENDING_CHARS = 90
# Claude Sonnet 5.5 list rates ($/M tokens), from tools/task_cost_eval/compare_additional.py:140.
SONNET_PRICES = {
    "input": 2.0,
    "cached_input": 0.1,
    "cache_write_5m": 2.5,
    "cache_write_1h": 4.0,
    "output": 10.0,
}


def distill_home() -> Path:
    return Path(os.environ.get("DISTILL_HOME") or (Path.home() / ".distill"))


def sessions_root() -> Path:
    return distill_home() / "sessions"


def session_dir_for(project_dir: Path) -> Path:
    return sessions_root() / urllib.parse.quote(str(project_dir.resolve()), safe="")


def auth_digest() -> str | None:
    """sha256 over the claude auth files distill reads, so a refresh is visible."""
    home = distill_home()
    files = [home / "claude-auth.json"]
    accounts = home / "accounts"
    if accounts.is_dir():
        files += sorted(accounts.glob("*/claude-auth.json"))
    h = hashlib.sha256()
    found = False
    for path in files:
        if not path.is_file():
            continue
        found = True
        h.update(str(path).encode())
        h.update(path.read_bytes())
    return h.hexdigest() if found else None


def newest_session_dir(project_dir: Path, started_at: float) -> Path | None:
    root = session_dir_for(project_dir)
    if not root.is_dir():
        return None
    candidates = [
        p for p in root.iterdir() if p.is_dir() and p.stat().st_mtime >= started_at - 10
    ]
    if not candidates:
        return None
    return max(candidates, key=lambda p: p.stat().st_mtime)


def load_json(path: Path, default):
    try:
        with path.open() as f:
            return json.load(f)
    except (OSError, ValueError):
        return default


def classify(model_id: str) -> str:
    lowered = model_id.lower()
    if "opus" in lowered:
        return "opus"
    if "sonnet" in lowered:
        return "sonnet"
    return "other"


def load_prices(override: Path | None = None) -> dict[str, dict[str, float]]:
    """$/M list prices per model: Opus/Haiku from the pricing record, Sonnet from the repo constant."""
    prices: dict[str, dict[str, float]] = {}
    record = load_json(DEFAULT_PRICES_FILE, {})
    for model_id, rates in (record.get("claude_usd_per_million") or {}).items():
        if isinstance(rates, dict) and "input" in rates:
            prices[model_id] = {key: float(value) for key, value in rates.items()}
    prices.setdefault("claude-sonnet-5-5", dict(SONNET_PRICES))
    if override:
        for model_id, rates in load_json(override, {}).items():
            prices[model_id] = {**prices.get(model_id, {}), **{k: float(v) for k, v in rates.items()}}
    return prices


def rates_for(model_id: str, prices: dict[str, dict[str, float]]):
    base = model_id.rsplit("/", 1)[-1]
    if base in prices:
        return prices[base]
    lowered = base.lower()
    if "opus" in lowered:
        return prices.get("claude-opus-5-5")
    if "sonnet" in lowered:
        return prices.get("claude-sonnet-5-5")
    return None


def list_cost_usd(tokens: dict, rates: dict[str, float]) -> float:
    """Mirror tools/task_cost_eval/session_usage.py:cost(): prompt includes cached and writes."""
    prompt = int(tokens.get("prompt_tokens") or 0)
    cached = int(tokens.get("cached_prompt_tokens") or 0)
    write = int(tokens.get("cache_creation_prompt_tokens") or 0)
    write_1h = int(tokens.get("cache_creation_1h_prompt_tokens") or 0)
    output = int(tokens.get("completion_tokens") or 0)
    write_5m = max(0, write - write_1h)
    uncached = max(0, prompt - cached - write)
    return (
        uncached * rates["input"]
        + cached * rates["cached_input"]
        + write_5m * rates["cache_write_5m"]
        + write_1h * rates["cache_write_1h"]
        + output * rates["output"]
    ) / 1e6


def rollup_cost_usd(stats: dict, rates: dict[str, float]) -> float:
    """List cost from a modelUsage rollup (no 1-hour split available)."""
    return list_cost_usd(
        {
            "prompt_tokens": stats.get("inputTokens") or 0,
            "cached_prompt_tokens": stats.get("cachedReadTokens") or 0,
            "cache_creation_prompt_tokens": stats.get("cacheCreationTokens") or 0,
            "completion_tokens": stats.get("outputTokens") or 0,
        },
        rates,
    )


def parse_session(session_dir: Path, prices: dict[str, dict[str, float]]) -> dict:
    """Compute the results.json fields from a session dir's logs."""
    usage = load_json(session_dir / "usage.json", {})
    session = usage.get("session") or {}
    attributions = session.get("attributions") or []
    if not attributions:
        for turn in usage.get("turns") or []:
            attributions.extend(turn.get("attributions") or [])

    cost_by_model: dict[str, float] = {}
    bases: set[str] = set()
    other_calls: dict[str, int] = {}
    model_calls: dict[str, int] = {}
    real_calls: dict[str, int] = {}
    opus_calls = 0
    sonnet_calls = 0
    for attr in attributions:
        model_id = attr.get("model_id") or ""
        if not model_id:
            continue
        role = (attr.get("role") or "").lower()
        if role not in ("jev", "utility"):
            real_calls[model_id] = real_calls.get(model_id, 0) + 1
        kind = classify(model_id)
        if kind == "opus":
            opus_calls += 1
        elif kind == "sonnet":
            sonnet_calls += 1
        else:
            other_calls[model_id] = other_calls.get(model_id, 0) + 1
        model_calls[model_id] = model_calls.get(model_id, 0) + 1
        if kind in ("opus", "sonnet"):
            ticks = attr.get("cost_usd_ticks")
            if ticks is not None:
                cost = ticks / USD_TICKS_PER_USD
                bases.add("reported")
            else:
                rate = rates_for(model_id, prices)
                cost = list_cost_usd(attr.get("usage") or {}, rate) if rate else 0.0
                bases.add("list")
            cost_by_model[model_id] = cost_by_model.get(model_id, 0.0) + cost

    if not model_calls:
        # Fall back to the per-model rollup when attributions are absent.
        for model_id, stats in (session.get("modelUsage") or {}).items():
            calls = stats.get("modelCalls") or 0
            model_calls[model_id] = calls
            kind = classify(model_id)
            if kind == "opus":
                opus_calls += calls
            elif kind == "sonnet":
                sonnet_calls += calls
            else:
                other_calls[model_id] = calls
            if kind in ("opus", "sonnet"):
                ticks = stats.get("costUsdTicks")
                if ticks is not None:
                    cost = ticks / USD_TICKS_PER_USD
                    bases.add("reported")
                else:
                    rate = rates_for(model_id, prices)
                    cost = rollup_cost_usd(stats, rate) if rate else 0.0
                    bases.add("list")
                cost_by_model[model_id] = cost_by_model.get(model_id, 0.0) + cost

    cost_by_model = {m: round(c, 4) for m, c in cost_by_model.items()}
    cost_usd = round(sum(cost_by_model.values()), 4)
    if bases == {"reported", "list"}:
        cost_basis = "mixed"
    elif bases == {"reported"}:
        cost_basis = "reported"
    else:
        cost_basis = "list"

    total_tokens = session.get("totalTokens")
    if total_tokens is None:
        total_tokens = sum(
            (s.get("totalTokens") or 0) for s in (session.get("modelUsage") or {}).values()
        )

    delegations = 0
    stop = ""
    updates = session_dir / "updates.jsonl"
    if updates.is_file():
        with updates.open(errors="replace") as f:
            for line in f:
                if '"subagent_spawned"' in line:
                    delegations += 1
                if '"turn_completed"' in line and '"stop_reason"' in line:
                    try:
                        update = json.loads(line)["params"]["update"]
                    except (ValueError, KeyError, TypeError):
                        continue
                    if update.get("sessionUpdate") == "turn_completed":
                        stop = update.get("stop_reason") or stop
    else:
        subagents = session_dir / "subagents"
        if subagents.is_dir():
            delegations = sum(1 for p in subagents.iterdir() if p.is_dir())

    ending = ""
    history = session_dir / "chat_history.jsonl"
    if history.is_file():
        with history.open(errors="replace") as f:
            for line in f:
                if '"type": "assistant"' not in line and '"type":"assistant"' not in line:
                    continue
                try:
                    item = json.loads(line)
                except ValueError:
                    continue
                content = item.get("content")
                if item.get("type") == "assistant" and isinstance(content, str) and content.strip():
                    ending = content
        ending = ending[-ENDING_CHARS:]

    hands_on = 0
    events = session_dir / "events.jsonl"
    if events.is_file():
        with events.open(errors="replace") as f:
            hands_on = sum(1 for line in f if "hands_on_reminder" in line)

    return {
        "cost_usd": cost_usd,
        "cost_by_model": cost_by_model,
        "cost_basis": cost_basis,
        "opus_calls": opus_calls,
        "sonnet_calls": sonnet_calls,
        "other_calls": other_calls,
        "delegations": delegations,
        "hands_on_reminders": hands_on,
        "total_tokens": total_tokens or 0,
        "stop": stop,
        "ending": ending,
        "models_seen": real_calls,
    }


def warn_if_worker_mismatch(entry: dict, main_model: str, worker_model: str) -> None:
    main_key = main_model.rsplit("/", 1)[-1].lower()
    worker_key = worker_model.rsplit("/", 1)[-1].lower()
    non_main = {
        model_id
        for model_id in (entry.get("models_seen") or {})
        if main_key not in model_id.lower() and "jev" not in model_id.lower()
    }
    if non_main and not any(worker_key in model_id.lower() for model_id in non_main):
        print(
            f"WARNING: {entry.get('mode', '?')}: expected worker {worker_model!r} "
            f"but saw {sorted(non_main)} (account routing may override [models].worker)",
            file=sys.stderr,
            flush=True,
        )


def find_html(project_dir: Path) -> Path | None:
    index = project_dir / "index.html"
    if index.is_file():
        return index
    matches = []
    for root, dirs, files in os.walk(project_dir):
        dirs[:] = [d for d in dirs if d != "node_modules" and not d.startswith(".")]
        depth = len(Path(root).relative_to(project_dir).parts)
        if depth > 4:
            dirs[:] = []
            continue
        for name in files:
            if name.endswith(".html"):
                matches.append((depth, root, name))
    if not matches:
        return None
    matches.sort()
    _, root, name = matches[0]
    return Path(root) / name


def render_frame(project_dir: Path, mode: str) -> None:
    if not shutil.which("node"):
        print(f"note: {mode}: node not found, skipping render", flush=True)
        return
    html = find_html(project_dir)
    if html is None:
        print(f"note: {mode}: no HTML produced, skipping render", flush=True)
        return
    png = project_dir / "frame-7s.png"
    result = subprocess.run(
        ["node", str(RENDER_SCRIPT), str(html), str(png)],
        capture_output=True,
        text=True,
        timeout=600,
    )
    if result.returncode != 0:
        print(
            f"WARNING: {mode}: render failed (rc={result.returncode}): "
            f"{(result.stderr or result.stdout).strip()[-400:]}",
            file=sys.stderr,
            flush=True,
        )
        return
    print(f"{mode}: wrote {png}", flush=True)
    cwebp = shutil.which("cwebp")
    if cwebp:
        subprocess.run(
            [cwebp, "-quiet", str(png), "-o", str(png.with_suffix(".webp"))],
            capture_output=True,
        )


def run_mode(args, mode: str, prompt: str) -> dict:
    project_dir = (Path(args.out) / mode).resolve()
    if project_dir.exists():
        shutil.rmtree(project_dir)
    project_dir.mkdir(parents=True)

    env = dict(os.environ)
    env["GROK_CONFIG"] = json.dumps({"models": {"worker": args.worker_model}})

    cmd = [
        args.distill,
        "-p",
        prompt,
        "-m",
        args.main_model,
        "--mode",
        mode,
        "--always-approve",
    ]
    print(f"{mode}: starting", flush=True)
    started_at = time.time()
    auth_before = auth_digest()
    timed_out = False
    with (project_dir / "stdout.log").open("w") as out, (project_dir / "stderr.log").open("w") as err:
        try:
            proc = subprocess.run(
                cmd,
                cwd=project_dir,
                env=env,
                stdout=out,
                stderr=err,
                timeout=args.timeout,
            )
            rc = proc.returncode
        except subprocess.TimeoutExpired:
            timed_out = True
            rc = -1
    wall_s = round(time.time() - started_at, 1)
    auth_unchanged = auth_before == auth_digest()

    session_dir = newest_session_dir(project_dir, started_at)
    if session_dir is None:
        entry = {
            "mode": mode,
            "rc": rc,
            "wall_s": wall_s,
            "auth_unchanged": auth_unchanged,
            "cost_usd": 0.0,
            "cost_by_model": {},
            "cost_basis": "list",
            "opus_calls": 0,
            "sonnet_calls": 0,
            "other_calls": {},
            "delegations": 0,
            "hands_on_reminders": 0,
            "total_tokens": 0,
            "stop": "timeout" if timed_out else "",
            "ending": "",
        }
        print(f"WARNING: {mode}: no session dir found under {session_dir_for(project_dir)}", file=sys.stderr)
    else:
        entry = {
            "mode": mode,
            "rc": rc,
            "wall_s": wall_s,
            "auth_unchanged": auth_unchanged,
            **parse_session(session_dir, args.prices_data),
        }
        if timed_out:
            entry["stop"] = "timeout"

    print(
        f"{mode}: done rc={entry['rc']} wall={entry['wall_s']}s cost=${entry['cost_usd']}",
        flush=True,
    )
    render_frame(project_dir, mode)
    return entry


def print_table(results: list[dict]) -> None:
    print()
    print("| Mode | Cost | Time | opus calls | sonnet calls | delegations |")
    print("| --- | --- | --- | --- | --- | --- |")
    for entry in results:
        print(
            f"| {entry['mode']} | ${entry['cost_usd']:.4f} | {entry['wall_s']:.0f}s "
            f"| {entry['opus_calls']} | {entry['sonnet_calls']} | {entry['delegations']} |"
        )
    print()


def parse_only(args) -> int:
    out = Path(args.parse_only)
    if args.session_dir:
        session_dir = Path(args.session_dir).expanduser().resolve()
        if not (session_dir / "usage.json").is_file():
            print(f"error: no usage.json in {session_dir}", file=sys.stderr)
            return 1
        mode = args.modes[0] if args.modes else session_dir.name
        entry = {
            "mode": mode,
            "rc": 0,
            "wall_s": 0.0,
            "auth_unchanged": True,
            **parse_session(session_dir, args.prices_data),
        }
        entry.pop("models_seen", None)
        print(json.dumps(entry, indent=1))
        if args.out:
            out.mkdir(parents=True, exist_ok=True)
            (out / "results.json").write_text(json.dumps([entry], indent=1) + "\n")
        return 0

    existing = {entry.get("mode"): entry for entry in load_json(out / "results.json", [])}
    if args.modes:
        modes = args.modes
    else:
        modes = [d.name for d in sorted(out.iterdir()) if d.is_dir() and d.name in MODES]
    results = []
    for mode in modes:
        project_dir = (out / mode).resolve()
        session_dir = newest_session_dir(project_dir, 0)
        if session_dir is None:
            print(f"WARNING: {mode}: no session dir under {session_dir_for(project_dir)}", file=sys.stderr)
            continue
        old = existing.get(mode, {})
        entry = {
            "mode": mode,
            "rc": old.get("rc", 0),
            "wall_s": old.get("wall_s", 0.0),
            "auth_unchanged": old.get("auth_unchanged", True),
            **parse_session(session_dir, args.prices_data),
        }
        entry.pop("models_seen", None)
        results.append(entry)
    (out / "results.json").write_text(json.dumps(results, indent=1) + "\n")
    print(f"wrote {out / 'results.json'}")
    print_table(results)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--distill", help="Path to the distill binary")
    parser.add_argument("--out", help="Results root directory")
    parser.add_argument(
        "--parse-only",
        metavar="OUT",
        help="Recompute OUT/results.json from existing session dirs without running distill",
    )
    parser.add_argument(
        "--session-dir",
        help="With --parse-only: parse this session dir instead of scanning OUT",
    )
    parser.add_argument(
        "--modes",
        nargs="+",
        default=None,
        choices=MODES,
        help="Execution modes to run (default: all five)",
    )
    parser.add_argument(
        "--parallel",
        action=argparse.BooleanOptionalAction,
        default=True,
        help="Run modes concurrently (default: true)",
    )
    parser.add_argument("--label", default="", help="Run label, e.g. pr or main")
    parser.add_argument("--prompt", help="Prompt text override")
    parser.add_argument("--prompt-file", default=str(DEFAULT_PROMPT_FILE), help="Prompt file")
    parser.add_argument("--main-model", default="claude-opus-5-5")
    parser.add_argument("--worker-model", default="claude-sonnet-5-5")
    parser.add_argument("--timeout", type=int, default=4 * 3600, help="Per-mode timeout in seconds")
    parser.add_argument("--prices", help="JSON override: {model_id: {input, cached_input, cache_write_5m, cache_write_1h, output}} in $/M")
    args = parser.parse_args()
    args.prices_data = load_prices(Path(args.prices).expanduser().resolve() if args.prices else None)

    if args.parse_only:
        args.out = args.out or args.parse_only
        return parse_only(args)
    if not args.distill or not args.out:
        parser.error("--distill and --out are required unless --parse-only is used")

    prompt = args.prompt
    if prompt is None:
        prompt = Path(args.prompt_file).read_text().strip()

    out = Path(args.out).resolve()
    out.mkdir(parents=True, exist_ok=True)
    modes = args.modes or MODES
    started = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())
    print(f"run: label={args.label or '-'} modes={','.join(modes)} start={started}", flush=True)

    if args.parallel and len(modes) > 1:
        with ThreadPoolExecutor(max_workers=len(modes)) as pool:
            results = list(pool.map(lambda mode: run_mode(args, mode, prompt), modes))
    else:
        results = [run_mode(args, mode, prompt) for mode in modes]

    for entry in results:
        warn_if_worker_mismatch(entry, args.main_model, args.worker_model)

    (out / "results.json").write_text(
        json.dumps([{k: v for k, v in e.items() if k != "models_seen"} for e in results], indent=1)
        + "\n"
    )
    print(f"wrote {out / 'results.json'}")
    print_table(results)
    return 0


if __name__ == "__main__":
    sys.exit(main())
