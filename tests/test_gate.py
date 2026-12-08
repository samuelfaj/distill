"""Exercise the quality gate in temporary git repositories without network access."""
import importlib.util
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

GATE_PATH = Path(__file__).resolve().parents[1] / "scripts/gate.py"
SPEC = importlib.util.spec_from_file_location("gate", GATE_PATH)
gate = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(gate)


class GateTest(unittest.TestCase):
    def make_repo(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        # The repository pins a toolchain that carries rustfmt; a bare temp repo would fall back to the default one.
        toolchain = GATE_PATH.parents[1] / "rust-toolchain.toml"
        if toolchain.is_file():
            shutil.copy(toolchain, root / "rust-toolchain.toml")
        self.git(root, "init", "-q", "-b", "main")
        self.git(root, "config", "user.email", "gate@example.invalid")
        self.git(root, "config", "user.name", "Gate Test")
        return root

    def git(self, root, *args):
        result = subprocess.run(
            ["git", *args], cwd=root, capture_output=True, text=True
        )
        if result.returncode != 0:
            self.fail(f"git {' '.join(args)} failed: {result.stderr}")
        return result.stdout

    def commit(self, root, message):
        self.git(root, "add", "-A")
        self.git(root, "commit", "-q", "-m", message)

    def write(self, root, rel_path, content):
        path = root / rel_path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content)
        return path

    def run_gate(self, root, base="HEAD"):
        return subprocess.run(
            [sys.executable, str(GATE_PATH), "--base", base, "--fast"],
            cwd=root,
            capture_output=True,
            text=True,
        )

    # rustfmt tests need the real binary because the gate shells out to it.
    @unittest.skipUnless(shutil.which("rustfmt"), "rustfmt is not on PATH")
    def test_added_unformatted_line_fails(self):
        # A new line must arrive formatted even though the rest of the tree is not rustfmt-clean.
        root = self.make_repo()
        self.write(root, "crates/demo/src/lib.rs", "fn value() -> i32 {\n    1\n}\n")
        self.commit(root, "base")
        self.write(
            root,
            "crates/demo/src/lib.rs",
            "fn value() -> i32 {\n    1\n}\n\nfn other() -> i32 {\n    let value=2;\n    value\n}\n",
        )
        result = self.run_gate(root)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL rustfmt on added lines", result.stdout)
        self.assertIn("crates/demo/src/lib.rs:6", result.stdout)

    @unittest.skipUnless(shutil.which("rustfmt"), "rustfmt is not on PATH")
    def test_pre_existing_unformatted_line_is_not_touched(self):
        # Formatting only added lines lets a change land without reformatting its neighbours.
        root = self.make_repo()
        self.write(
            root,
            "crates/demo/src/lib.rs",
            "fn value() -> i32 {\n    let x=1;\n    x\n}\n",
        )
        self.commit(root, "base")
        self.write(
            root,
            "crates/demo/src/lib.rs",
            "fn value() -> i32 {\n    let x=1;\n    x\n}\n\nfn other() -> i32 {\n    2\n}\n",
        )
        result = self.run_gate(root)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS rustfmt on added lines", result.stdout)

    @unittest.skipUnless(shutil.which("rustfmt"), "rustfmt is not on PATH")
    def test_new_untracked_unformatted_file_fails(self):
        # An untracked file is entirely new, so every one of its lines must be formatted.
        root = self.make_repo()
        self.write(root, "README.md", "demo\n")
        self.commit(root, "base")
        self.write(
            root,
            "crates/demo/src/lib.rs",
            "fn value() -> i32 {\n    let value=1;\n    value\n}\n",
        )
        result = self.run_gate(root)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL rustfmt on added lines", result.stdout)
        self.assertIn("crates/demo/src/lib.rs:2", result.stdout)

    def test_fewer_tests_fail_without_removal_trailer(self):
        # Deleting a test silently shrinks coverage, so the gate requires an explicit trailer.
        root = self.make_repo()
        self.write(
            root,
            "src/lib.rs",
            "#[test]\nfn a() {}\n\n#[test]\nfn b() {}\n",
        )
        self.commit(root, "base")
        self.write(root, "src/lib.rs", "#[test]\nfn a() {}\n")
        result = self.run_gate(root)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn("FAIL test count", result.stdout)
        self.assertIn("base tests 2, working tree tests 1", result.stdout)

    def test_removal_trailer_allows_fewer_tests(self):
        # A deliberate removal stays reviewable when the commit records why the tests went away.
        root = self.make_repo()
        self.write(
            root,
            "src/lib.rs",
            "#[test]\nfn a() {}\n\n#[test]\nfn b() {}\n",
        )
        self.commit(root, "base")
        self.write(root, "src/lib.rs", "#[test]\nfn a() {}\n")
        self.git(root, "add", "-A")
        self.git(
            root,
            "commit",
            "-q",
            "-m",
            "Drop the duplicate test",
            "-m",
            "Tests-Removed: b duplicates a",
        )
        result = self.run_gate(root, base="HEAD~1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("PASS test count", result.stdout)
        self.assertIn(
            "allowed by trailer: Tests-Removed: b duplicates a", result.stdout
        )

    def test_changed_file_maps_to_owning_package(self):
        # Tests must run for the package that owns each changed file, and none for loose files.
        root = self.make_repo()
        self.write(
            root,
            "crates/alpha/Cargo.toml",
            '[package]\nname = "alpha-pkg"\nversion = "0.1.0"\n',
        )
        self.write(root, "crates/alpha/src/lib.rs", "")
        self.write(root, "README.md", "demo\n")
        self.assertEqual(
            gate.package_for(root, "crates/alpha/src/lib.rs"), "alpha-pkg"
        )
        self.assertIsNone(gate.package_for(root, "tests/helper.py"))


if __name__ == "__main__":
    unittest.main()
