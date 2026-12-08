"""Offline quality gate for the Distill workspace.

Checks rustfmt style only on the lines a change adds (the workspace is not
rustfmt-clean), and fails when a change removes test attributes without a
`Tests-Removed:` commit-message trailer.

Modes:
    --fast   rustfmt on added lines and test count; the pre-push hook uses it.
    default  fast checks plus `cargo test --locked --workspace --no-run`, which
             compiles every library, binary and test target; CI uses it.
             Benches are left out: two in distill-pager-pty-harness do not
             compile on main.
    --full   default checks plus clippy and the tests of changed packages;
             a local tool until main is green.

Run locally:
    python3 scripts/gate.py [--base REV] [--fast | --full]

`--base` defaults to `git merge-base HEAD origin/main`; changed files are the
base against the working tree, so uncommitted work counts.

Clippy and tests are not in CI because main does not pass them yet (197 failing
tests in 23 targets and clippy errors as of this change).

Enable the hook once per clone:
    git config core.hooksPath .githooks
"""

import argparse
import difflib
import re
import subprocess
import sys
import tomllib
from pathlib import Path

TEST_PATTERN = r"#\[([A-Za-z_][A-Za-z0-9_]*::)*test[](]"
TRAILER = "Tests-Removed:"
MAX_REPORTED_LINES = 10


def git(root, *args):
    return subprocess.run(
        ["git", *args], cwd=root, capture_output=True, text=True
    )


def require_git(root, *args):
    result = git(root, *args)
    if result.returncode != 0:
        raise RuntimeError(result.stderr.strip() or f"git {' '.join(args)} failed")
    return result.stdout


def run(root, cmd):
    return subprocess.run(cmd, cwd=root, capture_output=True, text=True)


def output_tail(text, limit=40):
    lines = text.rstrip().splitlines()
    if len(lines) > limit:
        lines = ["..."] + lines[-limit:]
    return "\n".join(lines)


def changed_files(root, base):
    tracked = require_git(root, "diff", "--name-only", "--diff-filter=ACMR", base)
    untracked = require_git(root, "ls-files", "--others", "--exclude-standard")
    files = []
    for path in tracked.splitlines() + untracked.splitlines():
        if path and path not in files:
            files.append(path)
    return files


def nearest_cargo_toml(root, rel_path):
    directory = (root / rel_path).parent
    while True:
        candidate = directory / "Cargo.toml"
        if candidate.is_file():
            return candidate
        if directory == root:
            return None
        directory = directory.parent


def read_toml(path):
    return tomllib.loads(path.read_text(encoding="utf-8"))


def workspace_edition(root):
    root_manifest = root / "Cargo.toml"
    if not root_manifest.is_file():
        return "2024"
    workspace = read_toml(root_manifest).get("workspace", {})
    return workspace.get("package", {}).get("edition", "2024")


def edition_for(root, rel_path):
    manifest = nearest_cargo_toml(root, rel_path)
    if manifest is None:
        return "2024"
    edition = read_toml(manifest).get("package", {}).get("edition")
    if isinstance(edition, str):
        return edition
    if isinstance(edition, dict) and edition.get("workspace"):
        return workspace_edition(root)
    return "2024"


def package_for(root, rel_path):
    directory = (root / rel_path).parent
    while True:
        manifest = directory / "Cargo.toml"
        if manifest.is_file():
            package = read_toml(manifest).get("package", {})
            if package.get("name"):
                return package["name"]
        if directory == root:
            return None
        directory = directory.parent


def rustfmt_output(root, rel_path, edition):
    content = (root / rel_path).read_text(encoding="utf-8")
    result = subprocess.run(
        ["rustfmt", "--edition", edition, "--emit", "stdout"],
        cwd=root,
        input=content,
        capture_output=True,
        text=True,
    )
    return content, result


def style_changed_lines(current, formatted):
    current_lines = current.splitlines(keepends=True)
    formatted_lines = formatted.splitlines(keepends=True)
    matcher = difflib.SequenceMatcher(
        None, current_lines, formatted_lines, autojunk=False
    )
    changed = set()
    for tag, i1, i2, _j1, _j2 in matcher.get_opcodes():
        if tag in ("replace", "delete"):
            changed.update(range(i1 + 1, i2 + 1))
        elif tag == "insert":
            if i1 > 0:
                changed.add(i1)
            if i1 < len(current_lines):
                changed.add(i1 + 1)
    return changed


def added_lines(root, base, rel_path, untracked):
    if untracked:
        content = (root / rel_path).read_text(encoding="utf-8")
        return set(range(1, len(content.splitlines()) + 1))
    diff = require_git(root, "diff", "-U0", base, "--", rel_path)
    added = set()
    for line in diff.splitlines():
        match = re.match(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@", line)
        if match:
            start = int(match.group(1))
            count = int(match.group(2)) if match.group(2) is not None else 1
            added.update(range(start, start + count))
    return added


def check_rustfmt(root, base, files, untracked_files):
    rust_files = [path for path in files if path.endswith(".rs")]
    if not rust_files:
        return True, ["no changed Rust files"]
    details = []
    ok = True
    for rel_path in rust_files:
        if not (root / rel_path).is_file():
            continue
        try:
            edition = edition_for(root, rel_path)
            current, result = rustfmt_output(root, rel_path, edition)
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
            ok = False
            details.append(f"{rel_path}: could not format: {error}")
            continue
        if result.returncode != 0:
            ok = False
            details.append(f"{rel_path}: rustfmt failed")
            if result.stderr.strip():
                details.extend(result.stderr.rstrip().splitlines())
            continue
        hit = sorted(
            style_changed_lines(current, result.stdout)
            & added_lines(root, base, rel_path, rel_path in untracked_files)
        )
        if not hit:
            continue
        ok = False
        for line in hit[:MAX_REPORTED_LINES]:
            details.append(f"{rel_path}:{line}")
        if len(hit) > MAX_REPORTED_LINES:
            details.append(f"{rel_path}: ... {len(hit) - MAX_REPORTED_LINES} more")
        details.append(
            f"see formatted file: rustfmt --edition {edition} --emit stdout < {rel_path}"
        )
    return ok, details


def grep_test_count(root, base, working_tree):
    if working_tree:
        args = ["grep", "-c", "-E", "--untracked", TEST_PATTERN, "--", "*.rs"]
    else:
        args = ["grep", "-c", "-E", TEST_PATTERN, base, "--", "*.rs"]
    result = git(root, *args)
    if result.returncode == 1:
        return 0
    if result.returncode != 0:
        raise RuntimeError(result.stderr.strip() or "git grep failed")
    total = 0
    for line in result.stdout.splitlines():
        _path, count = line.rsplit(":", 1)
        total += int(count)
    return total


def removed_test_trailers(root, base):
    messages = require_git(root, "log", "--format=%B", f"{base}..HEAD")
    return [line for line in messages.splitlines() if line.startswith(TRAILER)]


def check_test_count(root, base):
    base_count = grep_test_count(root, base, working_tree=False)
    working_count = grep_test_count(root, base, working_tree=True)
    trailers = removed_test_trailers(root, base) if working_count < base_count else []
    if working_count < base_count and not trailers:
        return False, [
            f"base tests {base_count}, working tree tests {working_count}",
            f"a deliberate removal needs a commit message line starting with {TRAILER}",
        ]
    details = [f"base tests {base_count}, working tree tests {working_count}"]
    for trailer in trailers:
        details.append(f"allowed by trailer: {trailer}")
    return True, details


def check_build(root):
    command = ["cargo", "test", "--locked", "--workspace", "--no-run"]
    details = [" ".join(command)]
    result = run(root, command)
    if result.returncode != 0:
        details.append(output_tail(result.stdout + result.stderr))
        details.append(f"exit status {result.returncode}")
        return False, details
    return True, details


def check_clippy(root):
    details = [
        "cargo clippy --locked --workspace --all-targets -- -D warnings"
    ]
    result = run(
        root,
        [
            "cargo",
            "clippy",
            "--locked",
            "--workspace",
            "--all-targets",
            "--",
            "-D",
            "warnings",
        ],
    )
    if result.returncode != 0:
        details.append(output_tail(result.stdout + result.stderr))
        details.append(f"exit status {result.returncode}")
        return False, details
    return True, details


def check_tests(root, files):
    # ponytail: clippy compiles dependents of a changed package but does not run
    # their tests. The upgrade path is the reverse-dependency closure from
    # `cargo metadata`.
    packages = sorted(
        {package for package in (package_for(root, path) for path in files) if package}
    )
    if not packages:
        return True, ["no changed files inside a package"]
    details = []
    ok = True
    for package in packages:
        details.append(f"cargo test --locked -p {package}")
        result = run(root, ["cargo", "test", "--locked", "-p", package])
        if result.returncode != 0:
            ok = False
            details.append(output_tail(result.stdout + result.stderr))
            details.append(f"{package}: exit status {result.returncode}")
    return ok, details


def report(name, ok, details):
    for line in details:
        if line:
            print(line)
    print(f"{'PASS' if ok else 'FAIL'} {name}")


def main():
    parser = argparse.ArgumentParser(description="Run the Distill quality gate.")
    parser.add_argument("--base", help="git revision to compare against")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--fast",
        action="store_true",
        help="run only rustfmt on added lines and test count (pre-push hook)",
    )
    mode.add_argument(
        "--full",
        action="store_true",
        help="also run clippy and tests of changed packages (local only)",
    )
    args = parser.parse_args()
    mode_name = "fast" if args.fast else "full" if args.full else "default"

    root = Path(require_git(Path.cwd(), "rev-parse", "--show-toplevel").strip())
    base = args.base
    if not base:
        base = require_git(root, "merge-base", "HEAD", "origin/main").strip()
    files = changed_files(root, base)
    untracked_files = set(
        require_git(root, "ls-files", "--others", "--exclude-standard").splitlines()
    )

    results = []
    ok, details = check_rustfmt(root, base, files, untracked_files)
    report("rustfmt on added lines", ok, details)
    results.append(ok)

    ok, details = check_test_count(root, base)
    report("test count", ok, details)
    results.append(ok)

    if args.fast:
        print("SKIP build (--fast)")
    else:
        ok, details = check_build(root)
        report("build", ok, details)
        results.append(ok)

    if args.full:
        ok, details = check_clippy(root)
        report("clippy", ok, details)
        results.append(ok)

        ok, details = check_tests(root, files)
        report("tests", ok, details)
        results.append(ok)
    else:
        print(f"SKIP clippy ({mode_name} mode)")
        print(f"SKIP tests ({mode_name} mode)")

    failed = results.count(False)
    print(f"SUMMARY: {len(results) - failed} passed, {failed} failed")
    return 1 if failed else 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (RuntimeError, OSError) as error:
        print(f"FAIL gate: {error}")
        sys.exit(1)
