# Eiffel benchmark runner

Reproduces the README "One prompt, five modes / Paris, 1888" table. Each mode runs
headless in a fresh `<out>/<mode>/` directory, then the run's session logs
(`~/.distill/sessions/<encoded cwd>/<id>/`) are parsed into `<out>/results.json`.
After the run, `render.mjs` captures `frame-7s.png` from the produced page.

```sh
python3 scripts/benchmarks/eiffel/run.py \
  --distill "$(which distill)" --out /tmp/eiffel --label pr
```

- Main model `claude-opus-5-5` (`-m`), worker `claude-sonnet-5-5` (env
  `GROK_CONFIG='{"models":{"worker":"..."}}'`, no config file touched); override with
  `--main-model` / `--worker-model`. Auto account routing can replace the worker;
  the runner prints a WARNING when the run shows a different worker.
- Cost: reported `cost_usd_ticks` when present, otherwise Anthropic list prices per
  token bucket (`cost_basis`: `reported`, `list` or `mixed`). The subscription reports
  no ticks, so Claude runs are priced as `list`.
- `--modes ultrafast`, `--prompt "..."`, `--prompt-file`, `--no-parallel`, `--timeout`.
- `--parse-only <out>` recomputes `results.json` from existing session dirs.
- `--parse-only <out> --session-dir <session>` parses one session and prints the entry.
- `--prices <json>` overrides rates (`{model_id: {input, cached_input, cache_write_5m, cache_write_1h, output}}`, $/M).
- Render one page by hand: `node scripts/benchmarks/eiffel/render.mjs <dir|index.html> <out.png> [seconds]`.

## List prices ($ per million tokens)

Opus 5.5 and Haiku 5.5 are read from
`tools/task_cost_eval/results/requested-20261016-pricing.json`
(`claude_usd_per_million`). That record has no Sonnet 5.5 entry, so Sonnet uses the
repo's own rate map in `tools/task_cost_eval/compare_additional.py:140`:
`(2, .1, 2.5, 4, 10)` for `(input, cached input, cache write 5m, cache write 1h, output)`.
Opus there is `(4, .2, 5, 8, 20)`, exactly twice Sonnet, matching the pricing record.

Token buckets mirror `tools/task_cost_eval/session_usage.py:cost()`:
`uncached = prompt - cached - write`, `write_5m = write - write_1h`.

Evidence check: old eiffel sessions would settle it, but they are gone. No
`~/.distill/sessions/<quoted cwd>` directory exists for `benchmark/eiffel/<mode>`
or `benchmark/<mode>`, and no sonnet attribution in `~/.distill/sessions` carries
`cost_usd_ticks`; every sonnet row is `cost_basis: "unknown"`. So Sonnet rates come
from the repo constant, not from session ticks.
