# Upstream

This folder is a pinned copy of part of the 100x Engineer Skill.

- Repository: https://github.com/DeadInternetStudios/100x-engineer-skill
- Commit: `c14a9a6d9400f3e09e4595332f3e416475c60837` (version 0.1.6, 2026-12-06)
- License: MIT, see `LICENSE`. `NOTICE.md` carries the pstack notice the upstream ships.

What is copied, unmodified:

- `skills/`: the thirteen skills, their references and their assets.
- `standalone/prove-it/`: the standalone proof skill.
- `vendor/unslop-text/SKILL.md` and `vendor/unslop-text/references/`: the writing companion skill.
- `evals/`: `briefs.json`, `triggers.json` and `PROTOCOL.md` from the upstream `evals/` folder, for `100x eval`.

What is not copied: the Node command line tool (`bin/`, `lib/`, `scripts/`) and the unslop-text scripts.
Distill implements the `100x` command in Rust in `../src`, and the text commands in `../src/text`.

Distill changes nothing in these files. At extraction it appends `../distill/ADDENDUM.md` to each
`SKILL.md` body, and `100x ref apps` appends `../distill/apps.md`.
