# Importing a new upstream version

This crate embeds a pinned copy of the [100x Engineer Skill](https://github.com/DeadInternetStudios/100x-engineer-skill) and reimplements its Node command in Rust. The pinned commit lives in `upstream/UPSTREAM.md`, `src/embedded.rs`, `THIRD-PARTY-NOTICES` and `docs/100x.md`. Distill's documented differences are in [docs/100x.md](../../../docs/100x.md).

1. Print the report.
   ```
   python3 tools/x100_sync.py --ref <tag>
   ```
   The script reads the old commit from `upstream/UPSTREAM.md`, clones the upstream at the ref into a temporary folder, and prints the old and new commit, the new version, and the changed files in three groups: copied data, code the Rust port mirrors (with the Rust files that port each one), and everything else. It writes the full diff of the ported code and `test/**` to `/tmp/x100-sync-<commit8>.diff`. It changes nothing in the repository without `--apply`.

2. Write the new copy and pins.
   ```
   python3 tools/x100_sync.py --ref <tag> --apply
   ```
   This replaces the copied files under `upstream/`, removes files the upstream removed, keeps `upstream/UPSTREAM.md`, and rewrites the commit and version in `upstream/UPSTREAM.md`, `src/embedded.rs` and the `100x-engineer-skill` entry of `THIRD-PARTY-NOTICES`. It rewrites `docs/100x.md` only when that file names the old commit.

3. Port the code.
   For each file in "Code the Rust port mirrors", edit the Rust file the report names. Read the upstream test changes in the diff file first. Keep stdout, file formats, exit codes and written file names byte-identical to the upstream, except the differences documented in [docs/100x.md](../../../docs/100x.md). A file marked `not ported` needs no change unless the new commit changes the reason.

4. Add new commands and flags.
   A new upstream command or flag goes in `COMMANDS` in `src/cli.rs`. The test `every_command_a_skill_names_exists` and `x100 validate` fail until every `100x <command>` a skill names exists.

5. Add or rename skills.
   Nothing else is needed. `build.rs` embeds everything under `upstream/skills`, and skill lookup uses the folder names.

6. Run the checks.
   ```
   cargo test -p distill-x100
   cargo clippy -p distill-x100 --all-targets
   cargo run -p distill-x100 --bin x100 -- validate
   python3 tools/x100_sync.py --check-map --repo <the new checkout>
   ```
   `--check-map` fails when an upstream Node module has no entry in the mapping table or a Rust path in that table does not exist.

7. Compare against the upstream tool.
   Make two copies of the same small project and point both tools at separate temporary homes.
   ```
   X100_HOME=/tmp/x100-home-a node <checkout>/bin/100x.mjs <command> ...
   X100_HOME=/tmp/x100-home-b cargo run -p distill-x100 --bin x100 -- <command> ...
   ```
   Run the same command in each copy. Compare stdout, exit code, and the files each copy wrote (`find` before and after is enough). Repeat for every command the changed upstream files touch.

8. Review the Distill additions by hand.
   `distill/ADDENDUM.md`, `distill/ADDENDUM-unslop.md`, `distill/apps.md` and `distill/agents/x100-judge.md` are Distill text, not upstream text. Read them when the upstream changes how a judge starts, what the agent tells the owner, or adds a command those files mention.

9. Commit.
   Use a message such as `Update 100x upstream to <version> (<commit8>)`. Confirm `THIRD-PARTY-NOTICES` carries the new version and the new commit, and that `git status` shows no unrelated files.
