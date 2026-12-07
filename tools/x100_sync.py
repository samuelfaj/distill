#!/usr/bin/env python3
# Modified for Distill by Samuel Fajreldines, 2026.
"""Bring a new upstream 100x Engineer Skill commit into the Distill crate.

Without --apply this is read-only: it clones the upstream repository at the
given ref, compares it with the commit pinned in upstream/UPSTREAM.md, and
prints the files to port in three groups. With --apply it replaces the copied
skills and evals and rewrites the pinned version and commit.

  python3 tools/x100_sync.py [--ref <tag|branch|commit>]
                             [--repo <url or local path>]
                             [--apply] [--check-map] [--root <dir>]

The mapping table below says which Rust file ports each upstream Node module.
--check-map checks that table against a checkout, with no network when --repo
names a local checkout.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

DEFAULT_REPO = "https://github.com/DeadInternetStudios/100x-engineer-skill"
DEFAULT_REF = "main"

UPSTREAM_REL = Path("crates/codegen/distill-x100/upstream")
CRATE_REL = Path("crates/codegen/distill-x100")
EMBEDDED_REL = CRATE_REL / "src/embedded.rs"
NOTICES_REL = Path("THIRD-PARTY-NOTICES")
DOCS_REL = Path("docs/100x.md")
UPSTREAM_MD = "UPSTREAM.md"

# Upstream path -> the Rust file(s) that port it, or "not ported: <reason>".
# Paths are relative to crates/codegen/distill-x100. A trailing "/" names a
# folder.
MAPPING: dict[str, list[str] | str] = {
    # bin/ and lib/ entry points
    "bin/100x.mjs": ["src/bin/x100.rs", "src/cli.rs"],
    "lib/build-stamp.mjs": "not ported: Distill's morning page has no source build stamp",
    "lib/claude-plugin.mjs": "not ported: Distill embeds the skills; it has no Claude plugin folder to build",
    "lib/cli.mjs": ["src/cli.rs", "src/args.rs"],
    "lib/clock.mjs": ["src/runlog/clock.rs"],
    "lib/closing-line.mjs": ["src/gallery/closing_line.rs"],
    "lib/companions.mjs": "not ported: Distill embeds the unslop companion; nothing is copied at install time",
    "lib/config.defaults.json": ["src/config/defaults.json"],
    "lib/config.mjs": ["src/config/mod.rs"],
    "lib/cursor-sdk.mjs": "not ported: Distill starts judges through the configured shell command, not the Cursor SDK",
    "lib/decisions.mjs": ["src/runlog/decisions.rs"],
    "lib/delegate.mjs": ["src/review/delegate.rs", "src/config/helper.rs"],
    "lib/doctor.mjs": ["src/doctor.rs"],
    "lib/engine-drift.mjs": ["src/verify/drift.rs"],
    "lib/errors.mjs": ["src/lib.rs"],
    "lib/fact-words.mjs": ["src/finish/facts.rs"],
    "lib/finish.mjs": ["src/finish/mod.rs", "src/finish/checks.rs"],
    "lib/gallery.mjs": ["src/gallery/page.rs"],
    "lib/git.mjs": ["src/git.rs"],
    "lib/helper-lock.mjs": ["src/config/helper.rs"],
    "lib/image.mjs": ["src/shots/image.rs"],
    "lib/in-progress.mjs": ["src/runlog/in_progress.rs"],
    "lib/init.mjs": ["src/state/mod.rs"],
    "lib/install-record.mjs": "not ported: Distill writes a stable shim instead of tracking installed links in a manifest",
    "lib/install.mjs": ["src/cli.rs", "src/harness.rs"],
    "lib/lineup.mjs": ["src/runlog/lineup.rs"],
    "lib/links.mjs": ["src/harness.rs", "src/cli.rs"],
    "lib/look-first.mjs": ["src/gallery/look_first.rs"],
    "lib/matrix.mjs": ["src/shots/matrix.rs"],
    "lib/models.mjs": ["src/review/models.rs"],
    "lib/morning-server.mjs": ["src/gallery/server.rs"],
    "lib/must-not-break.mjs": ["src/project/must_not_break.rs"],
    "lib/mutate-all.mjs": ["src/verify/mutate/all.rs"],
    "lib/mutate.mjs": ["src/verify/mutate.rs", "src/verify/mutate/"],
    "lib/night.mjs": ["src/night/mod.rs", "src/night/plan.rs"],
    "lib/package-copy.mjs": "not ported: Distill runs from its own binary, so there is no npx package cache to repair",
    "lib/page-checks.mjs": ["src/shots/checks.rs"],
    "lib/paths.mjs": ["src/paths.rs"],
    "lib/pins.mjs": "not ported: Distill uses the browser installed on the machine instead of downloading pinned Playwright packages",
    "lib/playwright.mjs": ["src/shots/cdp.rs", "src/shots/browser.rs"],
    "lib/proc.mjs": ["src/proc.rs"],
    "lib/project.mjs": ["src/project/mod.rs"],
    "lib/prompt.mjs": ["src/project/prompt.rs"],
    "lib/provenance.mjs": ["src/review/provenance.rs"],
    "lib/receipt.mjs": ["src/harness.rs", "src/seal.rs"],
    "lib/recipe.mjs": ["src/shots/recipe.rs"],
    "lib/registry.mjs": ["src/gallery/registry.rs"],
    "lib/report-html.mjs": ["src/finish/html.rs"],
    "lib/report-refresh.mjs": ["src/finish/mod.rs", "src/finish/report.rs"],
    "lib/report.mjs": ["src/finish/report.rs"],
    "lib/review-run.mjs": ["src/review/runner.rs"],
    "lib/review.mjs": ["src/review/core.rs", "src/review/brief.rs", "src/review/mod.rs"],
    "lib/rounds.mjs": ["src/review/rounds.rs"],
    "lib/run-command.mjs": ["src/finish/checks.rs"],
    "lib/run-dir.mjs": ["src/gallery/run_dir.rs"],
    "lib/runfile.mjs": ["src/runlog/runfile.rs"],
    "lib/score.mjs": ["src/gallery/score.rs"],
    "lib/seal.mjs": ["src/seal.rs"],
    "lib/skill-hash.mjs": "not ported: Distill embeds and extracts skills; it does not record skills.sh hashes",
    "lib/skill-meta.mjs": ["src/validate.rs"],
    "lib/skill-spec.mjs": ["src/validate.rs"],
    "lib/solo-check.mjs": ["src/solo/mod.rs"],
    "lib/solo.mjs": ["src/solo/mod.rs"],
    "lib/spend.mjs": ["src/review/spend.rs"],
    "lib/status.mjs": ["src/state/status.rs"],
    "lib/text.mjs": ["src/text/text.rs", "src/words.rs"],
    "lib/triggers.mjs": ["src/project/triggers.rs"],
    "lib/trust.mjs": ["src/review/trust.rs"],
    "lib/upstream.json": "not ported: Distill reads its own pinned commit instead of a separate pstack pin file",
    "lib/validate-prose.mjs": ["src/validate.rs"],
    "lib/validate.mjs": ["src/validate.rs"],
    "lib/verify.mjs": ["src/verify/mod.rs"],
    "lib/version.mjs": ["src/cli.rs", "src/embedded.rs"],
    "lib/watchdog.mjs": ["src/night/watchdog.rs"],
    "lib/why-not.mjs": ["src/gallery/why_not.rs"],
    "lib/write-json.mjs": ["src/jsonfile.rs"],
    # lib/eval/
    "lib/eval/blind.mjs": ["src/eval/blind.rs"],
    "lib/eval/help.mjs": ["src/eval/help.rs"],
    "lib/eval/pictures.mjs": ["src/eval/pictures.rs"],
    "lib/eval/plan.mjs": ["src/eval/plan.rs"],
    "lib/eval/routing.mjs": ["src/eval/routing.rs"],
    "lib/eval/screen.mjs": ["src/eval/screen.rs"],
    "lib/eval/stats.mjs": ["src/eval/stats.rs"],
    "lib/eval/tally.mjs": ["src/eval/tally.rs"],
    "lib/eval/words.mjs": ["src/eval/words.rs"],
    # lib/commands/
    "lib/commands/brief.mjs": ["src/review/brief.rs", "src/review/rounds.rs"],
    "lib/commands/browsers.mjs": ["src/shots/mod.rs", "src/shots/browser.rs"],
    "lib/commands/clock.mjs": ["src/runlog/clock.rs"],
    "lib/commands/config.mjs": ["src/config/command.rs", "src/config/mod.rs"],
    "lib/commands/doctor.mjs": ["src/doctor.rs"],
    "lib/commands/eval.mjs": ["src/eval/mod.rs"],
    "lib/commands/finish.mjs": ["src/finish/mod.rs", "src/finish/checks.rs"],
    "lib/commands/helper.mjs": ["src/config/helper.rs"],
    "lib/commands/index.mjs": ["src/cli.rs"],
    "lib/commands/init.mjs": ["src/state/mod.rs"],
    "lib/commands/install.mjs": ["src/cli.rs", "src/harness.rs"],
    "lib/commands/log.mjs": ["src/runlog/decisions.rs"],
    "lib/commands/morning.mjs": ["src/gallery/mod.rs", "src/gallery/page.rs", "src/gallery/server.rs"],
    "lib/commands/night.mjs": ["src/night/mod.rs"],
    "lib/commands/port.mjs": ["src/cli.rs", "src/gallery/server.rs"],
    "lib/commands/prompt.mjs": ["src/project/prompt.rs"],
    "lib/commands/ref.mjs": ["src/cli.rs", "src/embedded.rs"],
    "lib/commands/registry.mjs": ["src/gallery/registry.rs"],
    "lib/commands/report.mjs": ["src/finish/report.rs", "src/finish/html.rs", "src/finish/mod.rs"],
    "lib/commands/review-call.mjs": ["src/review/core.rs", "src/review/mod.rs"],
    "lib/commands/review-run.mjs": ["src/review/runner.rs"],
    "lib/commands/review-verify.mjs": ["src/review/provenance.rs", "src/review/mod.rs"],
    "lib/commands/run.mjs": ["src/runlog/runfile.rs"],
    "lib/commands/shots.mjs": ["src/shots/mod.rs"],
    "lib/commands/solo.mjs": ["src/solo/mod.rs"],
    "lib/commands/status.mjs": ["src/state/status.rs"],
    "lib/commands/text.mjs": ["src/text/mod.rs"],
    "lib/commands/triage.mjs": ["src/review/core.rs", "src/review/rounds.rs", "src/review/mod.rs"],
    "lib/commands/upstream.mjs": ["src/cli.rs"],
    "lib/commands/validate.mjs": ["src/validate.rs"],
    "lib/commands/verify.mjs": ["src/verify/mod.rs"],
    "lib/commands/watchdog.mjs": ["src/night/watchdog.rs"],
    # vendor/unslop-text/scripts/
    "vendor/unslop-text/scripts/unslop.mjs": ["src/text/mod.rs"],
    "vendor/unslop-text/scripts/lib/align.mjs": ["src/text/align.rs"],
    "vendor/unslop-text/scripts/lib/audit.mjs": ["src/text/audit.rs"],
    "vendor/unslop-text/scripts/lib/blocks.mjs": ["src/text/markdown.rs"],
    "vendor/unslop-text/scripts/lib/changes.mjs": ["src/text/changes.rs"],
    "vendor/unslop-text/scripts/lib/check.mjs": ["src/text/check.rs"],
    "vendor/unslop-text/scripts/lib/claims.mjs": ["src/text/claims.rs"],
    "vendor/unslop-text/scripts/lib/cli.mjs": ["src/text/mod.rs"],
    "vendor/unslop-text/scripts/lib/commands.mjs": ["src/text/mod.rs", "src/text/info.rs"],
    "vendor/unslop-text/scripts/lib/counted.mjs": ["src/text/report.rs"],
    "vendor/unslop-text/scripts/lib/csv.mjs": ["src/text/csv.rs"],
    "vendor/unslop-text/scripts/lib/diff.mjs": ["src/text/diff.rs"],
    "vendor/unslop-text/scripts/lib/errors.mjs": ["src/lib.rs"],
    "vendor/unslop-text/scripts/lib/facts.mjs": ["src/text/facts.rs"],
    "vendor/unslop-text/scripts/lib/fences.mjs": ["src/text/markdown.rs"],
    "vendor/unslop-text/scripts/lib/help.mjs": ["src/text/mod.rs"],
    "vendor/unslop-text/scripts/lib/icu.mjs": ["src/text/markdown.rs"],
    "vendor/unslop-text/scripts/lib/json-source.mjs": ["src/text/json_source.rs"],
    "vendor/unslop-text/scripts/lib/lint.mjs": ["src/text/lint.rs"],
    "vendor/unslop-text/scripts/lib/markdown.mjs": ["src/text/markdown.rs"],
    "vendor/unslop-text/scripts/lib/moved.mjs": ["src/text/moved.rs"],
    "vendor/unslop-text/scripts/lib/plan.mjs": ["src/text/plan.rs"],
    "vendor/unslop-text/scripts/lib/profiles.mjs": ["src/text/profiles.rs"],
    "vendor/unslop-text/scripts/lib/report.mjs": ["src/text/report.rs"],
    "vendor/unslop-text/scripts/lib/rules/boilerplate.mjs": ["src/text/rules.rs"],
    "vendor/unslop-text/scripts/lib/rules/clarity.mjs": ["src/text/rules.rs"],
    "vendor/unslop-text/scripts/lib/rules/helpers.mjs": ["src/text/rules.rs"],
    "vendor/unslop-text/scripts/lib/rules/index.mjs": ["src/text/rules.rs"],
    "vendor/unslop-text/scripts/lib/rules/inflation.mjs": ["src/text/rules.rs"],
    "vendor/unslop-text/scripts/lib/rules/staging.mjs": ["src/text/rules.rs"],
    "vendor/unslop-text/scripts/lib/rules/surfaces.mjs": ["src/text/rules.rs"],
    "vendor/unslop-text/scripts/lib/snapshot.mjs": ["src/text/snapshot.rs"],
    "vendor/unslop-text/scripts/lib/strength.mjs": ["src/text/strength.rs"],
    "vendor/unslop-text/scripts/lib/strings.mjs": ["src/text/strings_cmd.rs", "src/text/apply.rs"],
    "vendor/unslop-text/scripts/lib/structured.mjs": ["src/text/structured.rs"],
    "vendor/unslop-text/scripts/lib/tables.mjs": ["src/text/markdown.rs"],
    "vendor/unslop-text/scripts/lib/text.mjs": ["src/text/text.rs"],
    "vendor/unslop-text/scripts/lib/tokens.mjs": ["src/text/facts.rs", "src/text/markdown.rs"],
    "vendor/unslop-text/scripts/lib/units.mjs": ["src/text/moved.rs"],
    "vendor/unslop-text/scripts/lib/vocab.mjs": ["src/text/vocab.rs"],
    "vendor/unslop-text/scripts/lib/voice-sheet.mjs": ["src/text/voice_sheet.rs"],
    "vendor/unslop-text/scripts/lib/voice.mjs": ["src/text/voice.rs"],
    "vendor/unslop-text/scripts/lib/xml.mjs": ["src/text/xml.rs"],
}

COPIED_DIRS = ["skills", "standalone/prove-it", "vendor/unslop-text/references"]
COPIED_FILES = [
    "vendor/unslop-text/SKILL.md",
    "evals/briefs.json",
    "evals/triggers.json",
    "evals/PROTOCOL.md",
    "LICENSE",
    "NOTICE.md",
]
EVAL_FILES = ["evals/briefs.json", "evals/triggers.json", "evals/PROTOCOL.md"]


def die(message: str) -> None:
    print(f"x100_sync: {message}", file=sys.stderr)
    raise SystemExit(1)


def try_run(args: list[str], cwd: Path | None = None) -> tuple[int, str, str]:
    result = subprocess.run(
        args, cwd=cwd, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE
    )
    return result.returncode, result.stdout, result.stderr


def run(args: list[str], cwd: Path | None = None) -> str:
    code, stdout, stderr = try_run(args, cwd)
    if code != 0:
        die(f"{' '.join(args)} failed:\n{stderr.strip()}")
    return stdout


def repo_root(args: argparse.Namespace) -> Path:
    if args.root:
        return Path(args.root).resolve()
    return Path(__file__).resolve().parent.parent


def pinned_commit(root: Path) -> str:
    text = (root / UPSTREAM_REL / UPSTREAM_MD).read_text(encoding="utf-8")
    match = re.search(r"`([0-9a-f]{40})`", text)
    if not match:
        die(f"no 40-hex commit in {UPSTREAM_REL / UPSTREAM_MD}")
    return match.group(1)


def version_of(checkout: Path) -> str | None:
    skill = checkout / "skills/100x/SKILL.md"
    if skill.is_file():
        in_metadata = False
        for line in skill.read_text(encoding="utf-8").splitlines():
            if line.rstrip() == "metadata:":
                in_metadata = True
                continue
            if in_metadata:
                if line and not line[0].isspace():
                    break
                match = re.match(r'\s+version:\s*"?(?P<version>[^"\s]+)"?', line)
                if match:
                    return match.group("version")
    package = checkout / "package.json"
    if package.is_file():
        try:
            return json.loads(package.read_text(encoding="utf-8")).get("version")
        except ValueError:
            pass
    return None


def changed_files(checkout: Path, old: str, new: str) -> list[tuple[str, str]]:
    if old == new:
        return []
    output = run(
        ["git", "-C", str(checkout), "diff", "--name-status", "--no-renames", old, new]
    )
    changes = []
    for line in output.splitlines():
        if not line.strip():
            continue
        parts = line.split("\t")
        changes.append((parts[0], parts[-1]))
    return changes


def is_copied(path: str) -> bool:
    return (
        path.startswith("skills/")
        or path.startswith("standalone/prove-it/")
        or path == "vendor/unslop-text/SKILL.md"
        or path.startswith("vendor/unslop-text/references/")
        or path in COPIED_FILES
    )


def is_code(path: str) -> bool:
    return (
        path.startswith("lib/")
        or path.startswith("bin/")
        or path.startswith("vendor/unslop-text/scripts/")
    )


def ported_by(path: str) -> list[str] | str:
    return MAPPING.get(path, "not in the mapping table; add it to tools/x100_sync.py")


def clone_repo(repo: str, ref: str) -> tuple[tempfile.TemporaryDirectory, Path, str]:
    temporary = tempfile.TemporaryDirectory(prefix="x100-sync-")
    checkout = Path(temporary.name) / "upstream"
    # A filtered clone of a local path fetches each blob lazily and stalls, so
    # copy the local objects in one go and filter only the network clone.
    local = Path(repo).is_dir()
    clone = ["git", "clone"]
    clone.append("--no-hardlinks" if local else "--filter=blob:none")
    run([*clone, repo, str(checkout)])
    code, _, error = try_run(["git", "-C", str(checkout), "checkout", ref])
    if code != 0:
        # A shallow local checkout has no older commits. Fetch the history from
        # its own origin so a ref such as HEAD~3 still resolves.
        origin = try_run(["git", "-C", repo, "config", "remote.origin.url"]) if local else (1, "", "")
        if origin[0] != 0 or not origin[1].strip():
            die(f"git checkout {ref} failed:\n{error.strip()}")
        run(["git", "-C", str(checkout), "remote", "set-url", "origin", origin[1].strip()])
        run(["git", "-C", str(checkout), "fetch", "--unshallow", "origin"])
        run(["git", "-C", str(checkout), "checkout", ref])
    commit = run(["git", "-C", str(checkout), "rev-parse", "HEAD"]).strip()
    return temporary, checkout, commit


def print_group(title: str, changes: list[tuple[str, str]], code: bool) -> None:
    print(f"\n{title} ({len(changes)}):")
    if not changes:
        print("  none")
    for status, path in sorted(changes, key=lambda item: item[1]):
        print(f"  {status:<3} {path}")
        if code:
            target = ported_by(path)
            if isinstance(target, str):
                print(f"      -> {target}")
            else:
                print(f"      -> {', '.join(target)}")


def write_diff(checkout: Path, old: str, new: str, code_paths: list[str]) -> Path:
    target = Path("/tmp") / f"x100-sync-{new[:8]}.diff"
    if old == new:
        target.write_text("", encoding="utf-8")
        return target
    paths = sorted(code_paths) + ["test"]
    target.write_text(
        run(["git", "-C", str(checkout), "diff", old, new, "--", *paths]),
        encoding="utf-8",
    )
    return target


def remove(path: Path) -> None:
    if path.is_dir():
        shutil.rmtree(path)
    elif path.exists():
        path.unlink()


def copy_path(source: Path, target: Path) -> None:
    if not source.exists():
        print(f"  warning: {source} is missing upstream; skipped")
        return
    target.parent.mkdir(parents=True, exist_ok=True)
    if source.is_dir():
        shutil.copytree(source, target)
    else:
        shutil.copy2(source, target)


def rewrite(path: Path, pattern: str, replacement: str, flags: int = 0) -> bool:
    text = path.read_text(encoding="utf-8")
    updated, count = re.subn(pattern, replacement, text, flags=flags)
    if count:
        path.write_text(updated, encoding="utf-8")
    return bool(count)


def apply_update(
    root: Path, checkout: Path, old: str, new: str, version: str | None
) -> list[Path]:
    upstream = root / UPSTREAM_REL
    for relative in COPIED_DIRS:
        remove(upstream / relative)
    for relative in COPIED_FILES:
        remove(upstream / relative)

    for relative in COPIED_DIRS:
        source = checkout / relative
        target = upstream / relative
        if source.is_dir():
            shutil.copytree(source, target, dirs_exist_ok=True)
        else:
            print(f"  warning: {relative} is missing upstream; skipped")
    for relative in COPIED_FILES:
        copy_path(checkout / relative, upstream / relative)

    touched: list[Path] = []
    upstream_md = upstream / UPSTREAM_MD
    if rewrite(upstream_md, re.escape(old), new):
        touched.append(upstream_md)
    if version:
        if rewrite(upstream_md, r"(\(version )[^,]+(,)", rf"\g<1>{version}\g<2>"):
            if upstream_md not in touched:
                touched.append(upstream_md)

    embedded = root / EMBEDDED_REL
    if version and rewrite(
        embedded, r'(pub const UPSTREAM_VERSION: &str = ")[^"]*(")', rf"\g<1>{version}\g<2>"
    ):
        touched.append(embedded)
    if rewrite(embedded, r'(pub const UPSTREAM_COMMIT: &str = ")[^"]*(")', rf"\g<1>{new}\g<2>"):
        if embedded not in touched:
            touched.append(embedded)

    notices = root / NOTICES_REL
    if version and rewrite(
        notices, r"(?m)^100x-engineer-skill [^\n]+$", f"100x-engineer-skill {version}"
    ):
        touched.append(notices)
    if rewrite(
        notices,
        r"(https://github\.com/DeadInternetStudios/100x-engineer-skill \(commit )[0-9a-f]+(\))",
        rf"\g<1>{new}\g<2>",
    ):
        if notices not in touched:
            touched.append(notices)

    docs = root / DOCS_REL
    if docs.is_file() and old in docs.read_text(encoding="utf-8"):
        if rewrite(docs, re.escape(old), new):
            touched.append(docs)

    return touched


def show_rewritten(paths: list[Path], root: Path, new: str, version: str | None) -> None:
    print("Rewritten:")
    for path in paths:
        try:
            name = path.relative_to(root)
        except ValueError:
            name = path
        print(f"  {name}")
        for line in path.read_text(encoding="utf-8").splitlines():
            if (
                new in line
                or "100x-engineer-skill " in line
                or "UPSTREAM_VERSION" in line
                or "UPSTREAM_COMMIT" in line
            ):
                print(f"    {line}")


def check_map(root: Path, repo: str) -> int:
    if Path(repo).is_dir():
        checkout = Path(repo).resolve()
        temporary = None
    else:
        temporary, checkout, _ = clone_repo(repo, DEFAULT_REF)
    try:
        crate = root / CRATE_REL
        problems: list[str] = []
        required: list[str] = []
        for directory, _, files in os.walk(checkout):
            for name in files:
                path = Path(directory) / name
                relative = path.relative_to(checkout).as_posix()
                if not relative.endswith(".mjs"):
                    continue
                if (
                    relative.startswith("lib/")
                    or relative.startswith("bin/")
                    or relative.startswith("vendor/unslop-text/scripts/")
                ):
                    required.append(relative)
        for relative in sorted(required):
            if relative not in MAPPING:
                problems.append(f"no mapping entry: {relative}")
        for relative, target in sorted(MAPPING.items()):
            if isinstance(target, str):
                continue
            for rust in target:
                path = crate / rust
                if rust.endswith("/"):
                    if not path.is_dir():
                        problems.append(f"missing Rust folder: {rust} (for {relative})")
                elif not path.is_file():
                    problems.append(f"missing Rust file: {rust} (for {relative})")
        if problems:
            print("mapping table has problems:")
            for problem in problems:
                print(f"  {problem}")
            return 1
        rust_paths = sum(
            len(target) for target in MAPPING.values() if not isinstance(target, str)
        )
        print(
            f"mapping table OK: {len(required)} upstream files, "
            f"{rust_paths} Rust paths"
        )
        return 0
    finally:
        if temporary is not None:
            temporary.cleanup()


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--ref", default=DEFAULT_REF, help=f"tag, branch or commit (default {DEFAULT_REF})")
    parser.add_argument("--repo", default=DEFAULT_REPO, help="upstream URL or local checkout")
    parser.add_argument("--apply", action="store_true", help="write the new upstream copy and pins")
    parser.add_argument("--check-map", action="store_true", help="check the mapping table only")
    parser.add_argument("--root", help=argparse.SUPPRESS)
    args = parser.parse_args(argv)

    root = repo_root(args)
    if args.check_map:
        return check_map(root, args.repo)

    old = pinned_commit(root)
    temporary, checkout, new = clone_repo(args.repo, args.ref)
    try:
        version = version_of(checkout)
        changes = changed_files(checkout, old, new)
        copied = [item for item in changes if is_copied(item[1])]
        code = [item for item in changes if is_code(item[1])]
        rest = [
            item for item in changes if not is_copied(item[1]) and not is_code(item[1])
        ]

        print("x100 upstream sync")
        print(f"  old commit: {old}")
        print(f"  new commit: {new}")
        print(f"  new version: {version or 'unknown'}")
        print(f"  ref:        {args.ref}")
        if not changes:
            print("\nNo files changed between the pinned commit and this ref.")

        print_group("Copied data", copied, False)
        print_group("Code the Rust port mirrors", code, True)
        print_group("Everything else", rest, False)

        diff = write_diff(checkout, old, new, [item[1] for item in code])
        print(f"\nFull diff of the ported code and the tests: {diff}")

        if args.apply:
            touched = apply_update(root, checkout, old, new, version)
            print()
            show_rewritten(touched, root, new, version)
    finally:
        temporary.cleanup()
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
