# Properties

The way to turn software into claims that a program can check, and to keep those claims true as the code changes. Used when the one thing that must not break has logic in it, and whenever 100x is about to build or change code that no rule covers.

You cannot formally verify a whole program. You can pull verifiable properties out of almost any well-defined part of one. Find that part, state what it promises in six kinds of property, check each with the cheapest tool that can fail, and write the result in the ledger so it stays true on every branch.

## When this starts

Always, unless the owner turned it off. Property checks are on by default for every run, and the planner writes a `Properties` section into the prompt at Stage 0. The owner turns them off by saying `no verification` in the brief, with `100x config set verify.enabled false --local` for one project, or with `--global` for every project. `100x-mockup` skips them. When they are off, the final message says nothing was verified. Do not turn them off yourself.

- **No rule covers the code.** Before you build or change code that carries logic, run `100x verify cover <file>`. It prints the property or the waiver that covers each file, or `NO RULE`. `NO RULE` is not a reason to guess. It starts this procedure. `100x verify gaps` lists every changed code file with no rule.
- **Stage 0.** The one thing that must not break has logic, such as rules, workflows, money, scores, permissions, a state machine, a parser or a protocol. Name kind `properties` in [must-not-break.md](must-not-break.md).
- **A property goes stale.** `100x verify status` says `stale`: the covered code changed after the last sync. Do the upkeep pass below.

Code with nothing to state, such as layout, copy and glue, gets `100x verify waive <path> --why "<reason>"`. A waiver is a recorded decision, so the next run does not ask again.

## The procedure

1. **Find the part that is well defined.** Look for the functions of state: rules that take inputs and give outputs, steps that move an object between states, limits and permissions. If the rules sit inside screen code, pull them into functions that only use their inputs first. That is most of the work, and it is the most useful change.
2. **Write the six properties.** For the part you found, answer each question in one plain sentence per item, using the repo's own names.

| Question | What you write | Where it goes in the checker |
|---|---|---|
| State. What can exist? | The shape of the state and the values each field may take | `init` and the state object |
| Transitions. How can it change? | Each step that changes state, and the values to try it with: zero, a negative, a fraction and a value past each limit, as well as the good ones | `actions[]` with `params` and `apply` |
| Preconditions. When is a step allowed? | The condition under which each step may run, and how a refusal looks: an error, or the state back as it was | `action.pre`, and `refuses` on the step or the model. The checker runs the real code on every allowed and every refused case |
| Postconditions. What is true after a step? | What the step guarantees about the result for each field it changes, and what it leaves alone | `action.post`, one clause for each changed field |
| Invariants. What always holds? | Facts true in every reachable state | `invariants[]` |
| Liveness. What must eventually happen, under which assumptions? | "From any state where A holds, B is reached", and the fairness it needs | `liveness[]`, `terminal` and `assumptions` |

   Write each as something that can be false. "Money is handled correctly" is not a property. "Refunded never exceeds paid, and paid never exceeds the total" is.
3. **Pick the tool that can answer.** The ladder, cheapest first, stopping at the first that fits.
   - `assets/property-checker.mjs`. A dependency-free explicit-state checker. It runs the project's own pure functions as the transitions, visits every reachable state of a small model, and checks all six kinds of property. A pass is a proof for the model and its bounds. It needs a model small enough to enumerate: a few thousand to a few hundred thousand states.
   - Property tests (`assets/money-checks.test.mjs`). For rules over large input ranges where enumeration is out of reach. The level is `sampled`.
   - A model checker such as TLA+ with TLC, Alloy or Apalache, when events can happen in a bad order across several actors and Java and the tool are installed. Write the model from the code, name the code each step stands for, and put the command in the ledger.
   - A prover or code-level verifier (Dafny, Lean, Kani, Frama-C) for a property that must hold at every size. Use one only when the repo's developers can install and run it.
   When none fits, say so in the ledger as a `sampled` check with real inputs from the code, never a hand model of the function.
4. **Tie the model to the code.** In the checker, `apply` is the project's own function and `pre` and `post` are the spec. The `guard` lines fail when the code accepts what the spec forbids or refuses what the spec allows. This is what stops a model from describing code that does not exist. A missing guard can open an endless set of states, so the checker follows 2000 of them (`MAX_OFF_MODEL`), says BOUNDED, and still fails the `guard` line with the value that got through. A long run prints a progress line every 15 seconds. In another tool, name the file and function each step stands for.
5. **Record it.** `100x verify add <id> --kind <kind> --property "<sentence>" --covers <paths> --command "<cmd>" --level <level>`, then `100x verify run <id>`. One row per property. Copy the checker into the project (for example `verify/check.mjs`) so the command is cheap and the ledger lives with the code. Add `| tee .100x/must-not-break/properties.txt` to the run when this is the must-not-break check.
6. **Make it fail.** `100x verify mutate <id>` plants one small defect at a time in a copy of the covered code and runs the row's command on each. It prints how many the check noticed and every defect it did not. It keeps the first defect the check caught as `verify/red/<id>.txt`, with a header that ties it to the command, and writes every result to `verify/mutation/<id>.txt`. It does not touch the project's own files. `100x verify mutate --all` does it for every row and writes one report, weakest check first. If the check stays green, it checks nothing: fix the check, not the defect. For code in another language, give `--edits` a list of edits. Or seed one defect by hand in a throwaway copy and save the failing output to `verify/red/<id>.txt`. The file is accepted, and named as typed by hand.
7. **Read findings as findings.** When the current code breaks a property, say it as the shortest list of steps in the code's own words and the harm in one sentence. Do not weaken the property, the model or the bound to get green, and do not change product code to hide it. A fix is a separate change.

## Write the model so that a defect cannot hide

An outside test planted 92 single-edit defects in a 100x run, and seven passed ([the report](https://plainreckoner.com/blog/100x-engineer-skill-formal-verification-test/), [issue 26](https://github.com/DeadInternetStudios/100x-engineer-skill/issues/26)). Two passed because nobody tried the value that exposes them. One passed because no postcondition named a field the step changes. Four passed because a silent no-op counted as a refusal. A check that passes says little until it has failed on a defect. These six steps close those holes, in this order.

1. **Read the values you try.** The checker tests a guard only against the values somebody listed. For a number, list zero, a negative, a fraction and a value past each limit, and let `pre` refuse them. `values:<step>` fails and names the kinds that are missing. A value counts in the states where the step can run, so a value that was only tried where `pre` refuses everything does not count. A `null` or a word that `pre` refuses does not count either, and it does not switch the question off: the numbers of the list are still asked about. When a kind cannot arrive, write `leavesOut: '<sentence>'` on the step. The run prints the sentence with the assumptions.
2. **Write one postcondition for each field a step changes.** `post` takes a list of clauses, and the first clause that fails gives the message. `pinned:<step>` fails when a step changes a field and every postcondition and invariant would still pass with another value in it. It names the field and a value that would pass. It asks about a sample, up to eight other values for each field (the neighbours of the value the step made, and the numbers and words your postconditions and invariants write out), so a pass is `sampled`: a value that none of those places names is not asked, and the result says how many it was. When the invariants judge a field, put it under `free: { field: '<sentence>' }`. When a step only builds input for the invariants, write `pinned: '<sentence>'` on it, or on the model for every step.
3. **Say how a refusal fails.** `refuses: 'throw'` means the code must raise an error, so a function that quietly returns the same state fails `guard:<step>`. `'unchanged'` means the state must come back as it was. A model that says nothing accepts either, which is how a silent no-op passes. Say it on the model, and on a step that differs.
4. **Keep a few whole-result tests.** The checker proves the code against the model. A few ordinary tests that compare the whole result of a call with a literal catch a field nobody modelled.
5. **Read the evidence files.** `verify/red/<id>.txt` and `verify/mutation/<id>.txt` are files in git, and a hand-typed `FAIL` line is as easy to write as a real one. `100x verify status` names the rows whose failing run someone typed by hand, and `100x finish` shows it as a warning. `100x verify mutate <id> --replace-red` replaces such a file with one the tool made. Its header holds the command and a digest of the output, so `status` refuses an edited file and a file made for another command. The digest makes an edit visible and proves nothing about who ran what.
6. **Run the measure and read every survivor.** `100x verify mutate <id>` prints killed, survived and invalid counts. A survivor is a defect the check did not notice, or an edit that changes nothing a person could see. Only a reader can tell which, so read each one, close the gap in the model, and run it again. Put the count in the report with its seed, the number caught by a timeout and the score without them, never a word like "strong". A defect that only ran out of time counts as caught, and `--min` goes by the score without those. The count covers only what the tool planted: single edits from a fixed list, sampled to 300 by default (`--max`, `--seed`), read from JavaScript and TypeScript on its own. It says nothing about a defect that needs two edits, or about a model that states the wrong promise.

A project keeps the checker it copied. To get these checks, replace everything below the `// ---- ENGINE.` line with the same part of `assets/property-checker.mjs` and keep your model above it. Expect `values:` and `pinned:` to ask for what the old model never said. The engine prints its version with `--json`. `100x verify status` names each check file with an older engine than the skill ships and says what the newer one adds.

## Blocks and the system

A big program is not verified in one piece. Cut it into small blocks, each with a contract: what it needs and what it guarantees. Each block gets its own properties, its own ledger row and its own failing run. With two or more blocks, also do these:

1. **Check the seams.** Where block A hands a value to block B, A's guarantee has to meet B's precondition. In the system model that is B's `pre`, and the `guard` lines fail when the real code disagrees.
2. **Write a system model.** One checker model whose steps call the real functions of several blocks, in the order the product uses them. Add the properties that only exist across blocks, such as "money in equals money out". The checker visits every state of the whole.
3. **Give the system its own row.** One more ledger row, kind by what it states, `covers` every block the model calls, so a change to any block makes it stale.
4. **State the assumptions.** What the system model leaves out, such as concurrent callers, the clock or the network, goes in its `assumptions`. Checked blocks plus checked seams are not proof of behavior the model never contained.

## What a pass means

- `exhaustive`. Every reachable state of the model was visited. The property holds for this model, these parameter values and this size. The model is a claim about the software, so a pass covers the model, plus the real functions the guard and post checks ran.
- `bounded`. The search stopped at a limit. No violation was found in what was visited. Liveness is never decided on a bounded search, and the checker says so.
- `sampled`. Random or chosen cases. A pass finds nothing in those cases and proves nothing about the rest.
- **Assumptions.** Say what the model leaves out: concurrency you did not model, the clock, the network, the values you did not try. Every liveness line holds only under the fairness you named: strong means every step that stays possible is eventually taken.
- Never write "verified" for a `sampled` or `bounded` check. Write the level.

## Keeping it true

The ledger (`verify/ledger.tsv`, tracked by git) and the log (`verify/history.tsv`, append only) travel with the branch. Each row holds a hash of the code it covers, so drift is found by the machine and not by anyone's memory.

- `100x verify status` says `holds`, `stale`, `broken`, `unproven` or `unchecked` for every row and exits 1 unless all hold. Run it in CI. `100x finish` refuses a run with a property that is not holding.
- **Stale** (covered code changed). Read every change to the covered files. For each change decide one of four things: no effect on what the model describes, the model no longer describes the code, the promise changed on purpose, or the promise may be broken. Update the model and checker from the code, never from the result. Run the check. Seed one new defect and watch the check catch it. Then `100x verify sync <id> --note "<what you read>"`, which moves the hash forward and is logged.
- **Broken** (the last run failed). Replay the counterexample against the real code, step by step. A step the code cannot take means the model is wrong: fix the model and say what was wrong. Every step possible means a bug: report it with the steps, the harm and the commit that introduced it.
- **The promise changed on purpose.** `100x verify amend <id> --evidence "<commit, test or doc>" --property "<new sentence>"`. The old wording and the evidence go to the log, and the row is unchecked until it runs again. A property is never edited in place to get green.
- **No longer applies.** `100x verify retire <id> --why "<reason>"`.
- A green run does not move the hash. Only `sync` does, and it needs a green run and a written note.
- `100x verify run` runs the `command` of each row, as `npm test` runs a script of package.json. It prints the command first. Read the ledger of a project you did not write before you run it. `status`, `cover` and `gaps` run nothing, and neither does `100x finish`.

## Report it

Say what was verified in plain words, the level of each property, the assumptions, what the check found, the one command that reruns it, and what it does not cover. Put the counts in the must-not-break summary, for example "18 checks pass, exhaustive over 13 states, 5 steps, 3 invariants, 2 liveness lines". Never write more certainty than the level.
