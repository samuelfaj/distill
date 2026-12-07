// Modified for Distill by Samuel Fajreldines, 2026.
//! The `100x eval` help pages (upstream `lib/eval/help.mjs`).

pub const USAGE: &str = r#"
100x eval triggers stage <dir> [--set tune|holdout|all] [--file <triggers.json>]
100x eval triggers score <answers.json> [--set tune|holdout|all] [--file <triggers.json>] [--min <accuracy>] [--all] [--json] [--save <run.json> [--model <label>]]
100x eval triggers score --bundle <run.json> [--min <accuracy>] [--all] [--json]
100x eval bakeoff init <dir> [--briefs <briefs.json>] [--first <n>] [--pin] [--arms skill-off,skill-on] [--seed <n>] [--minutes <n>] [--note <arm>=<file>]
100x eval bakeoff mark <dir> <brief>/<arm>|judge|judge/<folder> start|stop [--receipt <file>] [--model <asked>] [--ran <ran>] [--source sdk|app|self] [--tokens <n>]
100x eval bakeoff pairs <dir> [--no-capture] [--allow <word>] [--edit <what>] [--blank-missing]
100x eval bakeoff status <dir>
100x eval bakeoff score <dir> [--json] [--no-write]
100x eval bakeoff gallery <dir> --out <folder>

Evals of the skills. Two things to try first.

Replay a routing result from one saved file, in under a second:
  100x eval triggers score --bundle <run.json>

Run a bake-off, in this order. The skill 100x-bakeoff does it for an agent:
  1. 100x eval bakeoff init <dir> --first 3 --pin     tasks, and an empty folder for each arm and brief
  2. each arm: 100x eval bakeoff mark <dir> <brief>/<arm> start, then start the helper with the spawn_subagent tool (cwd, model, background: true), and when it finishes copy ~/.distill/x100/receipts/<agent id>.json and its .seal to <file> and <file>.seal, then mark ... stop --receipt <file>
  3. 100x eval bakeoff pairs <dir>                    blind pairs, two controls, a sealed key
  4. one fresh judge for each folder under <dir>/judge, then mark <dir> judge/<folder> stop --receipt <file>
  5. 100x eval bakeoff score <dir>                    the word, the counts and the limits
  6. 100x eval bakeoff gallery <dir> --out <folder>   one picture for each pair

Both run from plain files, so any model or app can do the model's part. The rules and the threats are in evals/PROTOCOL.md.

Routing. Does a model that reads only the names and descriptions of the skills pick the right one for a message?
triggers stage
  Writes prompts.json (the messages, without their answers), skills.json (the skills and 8 distractors, in one list) and ask.md into <dir>.
  Give <dir> to a model, or run evals/runners/ollama.mjs answer <dir> for a model on this machine. It writes answers.json.
triggers score
  Reads answers.json, which maps each message id to a skill name or "none". Prints accuracy, then precision and recall for every skill, then each wrong
  answer with its whole message. A long list stops after 15 and says how many more there are. --all lists every one, and --json carries them all.
  An answer that names no skill in the list is flagged as a typo, because it scores as a miss. Exits 1 when accuracy is under --min.
  --save <run.json> also keeps the run as one file: the list the model read, the messages with the answers they needed, and the model's answers.
  --model is a label for the answerer, written as given. --bundle <run.json> works the same numbers out again from such a file and nothing else.
  It records no look at the holdout.
  Sets. tune is for fixing descriptions. holdout was written by a model that never saw a description and should be scored once. Every score of it is
  written to ~/.distill/x100/evals/holdout-looks.tsv, and the output says which look it was. all holds the holdout too, so scoring it is a look at the holdout.
  Each holdout score is written down, and a second one says it is a tuned number. Default is tune. The prompts live in evals/triggers.json.

Bake-off. Does an agent with a skill beat the same agent without it? Two arms make the same briefs. Each pair is judged twice, with the arms in swapped places, from folders that carry no arm name.
bakeoff init
  Makes <dir> with one task file per brief and arm under tasks/, and an empty folder per brief and arm under arms/ (arm-1 is the first arm named, arm-2
  the second, so the path says nothing about which arm it is). --briefs is a JSON list of { id, title, text } and defaults to the shipped evals/briefs.json.
  --first 3 takes the first three, which is the pilot, and leaving it out runs all twenty. --pin copies the skill, as it is now, into <dir>/pinned
  with a clean home and a 100x command that uses it, and gives the second arm a method paragraph that names them. --note <arm>=<file> sets the method
  paragraph by hand instead. The order to run the arms in is drawn from the seed and printed, and so is a plan: the runs, the tokens and the time at
  the pilot's rates, and how many decisive pairs to expect and what "ahead" needs of them.
bakeoff mark
  Starts and stops the clock for one run, from this machine's clock. Also records the model that ran. Give it --receipt <file> at stop, the copy of
  ~/.distill/x100/receipts/<agent id>.json and the .seal beside it that Distill writes when the helper finishes, and it takes the model asked for, the model and settings that ran (reasoning effort and context window) and the tokens
  from it, keeps a copy under receipts/, and refuses a receipt that was not signed by this machine's 100x key or that already backs another run.
  --ran, --model and --source record a name typed by hand, which score treats as the helper's word. The key judge/<folder> records the model that judged
  one folder, and the key judge records one model for every folder. A judge key needs no start. score withholds the word unless the model that ran is on
  record for every arm run and every judge folder, and says "ahead" only when a receipt backs every one of those records.
bakeoff pairs
  Needs every arm folder to hold index.html, or --blank-missing. Builds the folders a judge is pointed at, each pair twice with A and B swapped, plus two
  controls: a page beside a blurred copy of itself, and the same page twice. Scans them for the skill's name and the arm names, reading every file by what
  it holds, and refuses, naming the file in the arm folder and the line, when it finds one. It also refuses a symbolic link and a file over 25 MB, which it
  cannot check. Writes key.json outside the judge folders and its hash beside it, signed with this machine's 100x key, before any judge has a folder.
  It scans the arm folders before it takes a single screenshot, so a leak refuses in seconds. Then it prints a line for each page it photographs, in the order of the briefs with the seconds so far, because a page takes 15 to 20 seconds.
  --no-capture skips the screenshots, and then no page is run, so a name that a script builds in the browser is not looked for. --allow <word> lets one word through that is only plain English. --edit <what> says, once for each, a change a person made by hand to a finished arm page to clear a refusal, as "file:line what was removed"; the key keeps the list and the score says it in its caution. --blank-missing is for a run that is over and
  left no index.html: it failed and stays in the count, the judge folder gets a blank page in its place (the arm's own folder is never touched), and the
  report names the run.
bakeoff status
  What is built, what is judged, and the next step. The runs are listed in the order to run them, which the seed drew.
bakeoff score
  Needs a verdict.json in every judge folder: { "winner": "A" | "B" | "tie", "why": "...", "sealed": "<the hash prefix in ask.md>" }. Checks the key
  against its hash and refuses a changed key. A key whose signature is not this machine's withholds the word, so score where the pairs were built.
  Anywhere else the counts are a recount. A verdict that quotes the key's hash was written after the key was sealed, and one that does not is placed by
  its file's time. A pair counts for an arm only when both orders pick it, and anything else is a tie. Prints the counts, the verdict, one line for each reason the
  word was withheld or cautioned, the pairs, the median times, and where the whole report is. It writes report.md (the whole
  report, with the interval and the limits) and result.json in <dir> unless --no-write, and prints the same when it cannot write them. The word is ahead
  only with at least 6 decisive pairs, p under 0.05, a judge that passed both controls and a key sealed before the verdicts. Otherwise it is
  not shown, with the reason.
  Exit codes. 0 when it printed a verdict, ahead or not shown. 2 when it withheld the verdict (a verdict missing or void, a judge that failed a control,
  a record or key it cannot trust). 1 when it could not run. Routing's --min is the same idea: a result that is not a pass is not exit 0.
bakeoff gallery
  Scores again and writes <folder>/report.md with one picture per real pair beside its result, the arms named now that the judging is over.
  Each picture is a JPEG under 300 KB with the phone and desktop screenshots the judge saw, each labelled with its arm and its size. It needs a browser and the
  screenshots from pairs, and it refuses until every verdict is in, because it names the arms. It copies the full-size screens into <folder>/screens, so every link in the report works wherever <dir> is. It prints a line for each picture, then the same screen as score, and exits 2 when the verdict was withheld.
"#;

const SECTIONS: &[(&str, &str)] = &[
    (
        "triggers stage",
        r#"100x eval triggers stage <dir> [--set tune|holdout|all] [--file <triggers.json>]

Writes prompts.json (the messages, without their answers), skills.json (the skills and 8 distractors, in one list) and ask.md into <dir>.
Give <dir> to a model, or run evals/runners/ollama.mjs answer <dir> for a model on this machine. It writes answers.json."#,
    ),
    (
        "triggers score",
        r#"100x eval triggers score <answers.json> [--set tune|holdout|all] [--file <triggers.json>] [--min <accuracy>] [--all] [--json] [--save <run.json> [--model <label>]]
100x eval triggers score --bundle <run.json> [--min <accuracy>] [--all] [--json]

Reads answers.json, which maps each message id to a skill name or "none". Prints accuracy, then precision and recall for every skill, then each wrong
answer with its whole message. A long list stops after 15 and says how many more there are. --all lists every one, and --json carries them all.
An answer that names no skill in the list is flagged as a typo, because it scores as a miss. Exits 1 when accuracy is under --min.
--save <run.json> also keeps the run as one file: the list the model read, the messages with the answers they needed, and the model's answers.
--model is a label for the answerer, written as given. --bundle <run.json> works the same numbers out again from such a file and nothing else.
It records no look at the holdout.
Sets. tune is for fixing descriptions. holdout was written by a model that never saw a description and should be scored once. Every score of it is
written to ~/.distill/x100/evals/holdout-looks.tsv, and the output says which look it was. all holds the holdout too, so scoring it is a look at the holdout.
Each holdout score is written down, and a second one says it is a tuned number. Default is tune. The prompts live in evals/triggers.json."#,
    ),
    (
        "bakeoff init",
        r#"100x eval bakeoff init <dir> [--briefs <briefs.json>] [--first <n>] [--pin] [--arms skill-off,skill-on] [--seed <n>] [--minutes <n>] [--note <arm>=<file>]

Makes <dir> with one task file per brief and arm under tasks/, and an empty folder per brief and arm under arms/ (arm-1 is the first arm named, arm-2
the second, so the path says nothing about which arm it is). --briefs is a JSON list of { id, title, text } and defaults to the shipped evals/briefs.json.
--first 3 takes the first three, which is the pilot, and leaving it out runs all twenty. --pin copies the skill, as it is now, into <dir>/pinned
with a clean home and a 100x command that uses it, and gives the second arm a method paragraph that names them. --note <arm>=<file> sets the method
paragraph by hand instead. The order to run the arms in is drawn from the seed and printed, and so is a plan: the runs, the tokens and the time at
the pilot's rates, and how many decisive pairs to expect and what "ahead" needs of them."#,
    ),
    (
        "bakeoff mark",
        r#"100x eval bakeoff mark <dir> <brief>/<arm>|judge|judge/<folder> start|stop [--receipt <file>] [--model <asked>] [--ran <ran>] [--source sdk|app|self] [--tokens <n>]

Starts and stops the clock for one run, from this machine's clock. Also records the model that ran. Give it --receipt <file> at stop, the copy of
~/.distill/x100/receipts/<agent id>.json and the .seal beside it that Distill writes when the helper finishes, and it takes the model asked for, the model and settings that ran (reasoning effort and context window) and the tokens
from it, keeps a copy under receipts/, and refuses a receipt that was not signed by this machine's 100x key or that already backs another run.
--ran, --model and --source record a name typed by hand, which score treats as the helper's word. The key judge/<folder> records the model that judged
one folder, and the key judge records one model for every folder. A judge key needs no start. score withholds the word unless the model that ran is on
record for every arm run and every judge folder, and says "ahead" only when a receipt backs every one of those records."#,
    ),
    (
        "bakeoff pairs",
        r#"100x eval bakeoff pairs <dir> [--no-capture] [--allow <word>] [--edit <what>] [--blank-missing]

Needs every arm folder to hold index.html, or --blank-missing. Builds the folders a judge is pointed at, each pair twice with A and B swapped, plus two
controls: a page beside a blurred copy of itself, and the same page twice. Scans them for the skill's name and the arm names, reading every file by what
it holds, and refuses, naming the file in the arm folder and the line, when it finds one. It also refuses a symbolic link and a file over 25 MB, which it
cannot check. Writes key.json outside the judge folders and its hash beside it, signed with this machine's 100x key, before any judge has a folder.
It scans the arm folders before it takes a single screenshot, so a leak refuses in seconds. Then it prints a line for each page it photographs, in the order of the briefs with the seconds so far, because a page takes 15 to 20 seconds.
--no-capture skips the screenshots, and then no page is run, so a name that a script builds in the browser is not looked for. --allow <word> lets one word through that is only plain English. --edit <what> says, once for each, a change a person made by hand to a finished arm page to clear a refusal, as "file:line what was removed"; the key keeps the list and the score says it in its caution. --blank-missing is for a run that is over and
left no index.html: it failed and stays in the count, the judge folder gets a blank page in its place (the arm's own folder is never touched), and the
report names the run."#,
    ),
    (
        "bakeoff status",
        r#"100x eval bakeoff status <dir>

What is built, what is judged, and the next step. The runs are listed in the order to run them, which the seed drew."#,
    ),
    (
        "bakeoff score",
        r#"100x eval bakeoff score <dir> [--json] [--no-write]

Needs a verdict.json in every judge folder: { "winner": "A" | "B" | "tie", "why": "...", "sealed": "<the hash prefix in ask.md>" }. Checks the key
against its hash and refuses a changed key. A key whose signature is not this machine's withholds the word, so score where the pairs were built.
Anywhere else the counts are a recount. A verdict that quotes the key's hash was written after the key was sealed, and one that does not is placed by
its file's time. A pair counts for an arm only when both orders pick it, and anything else is a tie. Prints the counts, the verdict, one line for each reason the
word was withheld or cautioned, the pairs, the median times, and where the whole report is. It writes report.md (the whole
report, with the interval and the limits) and result.json in <dir> unless --no-write, and prints the same when it cannot write them. The word is ahead
only with at least 6 decisive pairs, p under 0.05, a judge that passed both controls and a key sealed before the verdicts. Otherwise it is
not shown, with the reason.
Exit codes. 0 when it printed a verdict, ahead or not shown. 2 when it withheld the verdict (a verdict missing or void, a judge that failed a control,
a record or key it cannot trust). 1 when it could not run. Routing's --min is the same idea: a result that is not a pass is not exit 0."#,
    ),
    (
        "bakeoff gallery",
        r#"100x eval bakeoff gallery <dir> --out <folder>

Scores again and writes <folder>/report.md with one picture per real pair beside its result, the arms named now that the judging is over.
Each picture is a JPEG under 300 KB with the phone and desktop screenshots the judge saw, each labelled with its arm and its size. It needs a browser and the
screenshots from pairs, and it refuses until every verdict is in, because it names the arms. It copies the full-size screens into <folder>/screens, so every link in the report works wherever <dir> is. It prints a line for each picture, then the same screen as score, and exits 2 when the verdict was withheld."#,
    ),
];

const AREAS: &[(&str, &str)] = &[
    (
        "triggers",
        r#"Routing. Does a model that reads only the names and descriptions of the skills pick the right one for a message?

100x eval triggers stage <dir> [--set tune|holdout|all] [--file <triggers.json>]

Writes prompts.json (the messages, without their answers), skills.json (the skills and 8 distractors, in one list) and ask.md into <dir>.
Give <dir> to a model, or run evals/runners/ollama.mjs answer <dir> for a model on this machine. It writes answers.json.

100x eval triggers score <answers.json> [--set tune|holdout|all] [--file <triggers.json>] [--min <accuracy>] [--all] [--json] [--save <run.json> [--model <label>]]
100x eval triggers score --bundle <run.json> [--min <accuracy>] [--all] [--json]

Reads answers.json, which maps each message id to a skill name or "none". Prints accuracy, then precision and recall for every skill, then each wrong
answer with its whole message. A long list stops after 15 and says how many more there are. --all lists every one, and --json carries them all.
An answer that names no skill in the list is flagged as a typo, because it scores as a miss. Exits 1 when accuracy is under --min.
--save <run.json> also keeps the run as one file: the list the model read, the messages with the answers they needed, and the model's answers.
--model is a label for the answerer, written as given. --bundle <run.json> works the same numbers out again from such a file and nothing else.
It records no look at the holdout.
Sets. tune is for fixing descriptions. holdout was written by a model that never saw a description and should be scored once. Every score of it is
written to ~/.distill/x100/evals/holdout-looks.tsv, and the output says which look it was. all holds the holdout too, so scoring it is a look at the holdout.
Each holdout score is written down, and a second one says it is a tuned number. Default is tune. The prompts live in evals/triggers.json.

Run `100x eval triggers <command> --help` for one command."#,
    ),
    (
        "bakeoff",
        r#"Bake-off. Does an agent with a skill beat the same agent without it? Two arms make the same briefs. Each pair is judged twice, with the arms in swapped places, from folders that carry no arm name.

100x eval bakeoff init <dir> [--briefs <briefs.json>] [--first <n>] [--pin] [--arms skill-off,skill-on] [--seed <n>] [--minutes <n>] [--note <arm>=<file>]

Makes <dir> with one task file per brief and arm under tasks/, and an empty folder per brief and arm under arms/ (arm-1 is the first arm named, arm-2
the second, so the path says nothing about which arm it is). --briefs is a JSON list of { id, title, text } and defaults to the shipped evals/briefs.json.
--first 3 takes the first three, which is the pilot, and leaving it out runs all twenty. --pin copies the skill, as it is now, into <dir>/pinned
with a clean home and a 100x command that uses it, and gives the second arm a method paragraph that names them. --note <arm>=<file> sets the method
paragraph by hand instead. The order to run the arms in is drawn from the seed and printed, and so is a plan: the runs, the tokens and the time at
the pilot's rates, and how many decisive pairs to expect and what "ahead" needs of them.

100x eval bakeoff mark <dir> <brief>/<arm>|judge|judge/<folder> start|stop [--receipt <file>] [--model <asked>] [--ran <ran>] [--source sdk|app|self] [--tokens <n>]

Starts and stops the clock for one run, from this machine's clock. Also records the model that ran. Give it --receipt <file> at stop, the copy of
~/.distill/x100/receipts/<agent id>.json and the .seal beside it that Distill writes when the helper finishes, and it takes the model asked for, the model and settings that ran (reasoning effort and context window) and the tokens
from it, keeps a copy under receipts/, and refuses a receipt that was not signed by this machine's 100x key or that already backs another run.
--ran, --model and --source record a name typed by hand, which score treats as the helper's word. The key judge/<folder> records the model that judged
one folder, and the key judge records one model for every folder. A judge key needs no start. score withholds the word unless the model that ran is on
record for every arm run and every judge folder, and says "ahead" only when a receipt backs every one of those records.

100x eval bakeoff pairs <dir> [--no-capture] [--allow <word>] [--edit <what>] [--blank-missing]

Needs every arm folder to hold index.html, or --blank-missing. Builds the folders a judge is pointed at, each pair twice with A and B swapped, plus two
controls: a page beside a blurred copy of itself, and the same page twice. Scans them for the skill's name and the arm names, reading every file by what
it holds, and refuses, naming the file in the arm folder and the line, when it finds one. It also refuses a symbolic link and a file over 25 MB, which it
cannot check. Writes key.json outside the judge folders and its hash beside it, signed with this machine's 100x key, before any judge has a folder.
It scans the arm folders before it takes a single screenshot, so a leak refuses in seconds. Then it prints a line for each page it photographs, in the order of the briefs with the seconds so far, because a page takes 15 to 20 seconds.
--no-capture skips the screenshots, and then no page is run, so a name that a script builds in the browser is not looked for. --allow <word> lets one word through that is only plain English. --edit <what> says, once for each, a change a person made by hand to a finished arm page to clear a refusal, as "file:line what was removed"; the key keeps the list and the score says it in its caution. --blank-missing is for a run that is over and
left no index.html: it failed and stays in the count, the judge folder gets a blank page in its place (the arm's own folder is never touched), and the
report names the run.

100x eval bakeoff status <dir>

What is built, what is judged, and the next step. The runs are listed in the order to run them, which the seed drew.

100x eval bakeoff score <dir> [--json] [--no-write]

Needs a verdict.json in every judge folder: { "winner": "A" | "B" | "tie", "why": "...", "sealed": "<the hash prefix in ask.md>" }. Checks the key
against its hash and refuses a changed key. A key whose signature is not this machine's withholds the word, so score where the pairs were built.
Anywhere else the counts are a recount. A verdict that quotes the key's hash was written after the key was sealed, and one that does not is placed by
its file's time. A pair counts for an arm only when both orders pick it, and anything else is a tie. Prints the counts, the verdict, one line for each reason the
word was withheld or cautioned, the pairs, the median times, and where the whole report is. It writes report.md (the whole
report, with the interval and the limits) and result.json in <dir> unless --no-write, and prints the same when it cannot write them. The word is ahead
only with at least 6 decisive pairs, p under 0.05, a judge that passed both controls and a key sealed before the verdicts. Otherwise it is
not shown, with the reason.
Exit codes. 0 when it printed a verdict, ahead or not shown. 2 when it withheld the verdict (a verdict missing or void, a judge that failed a control,
a record or key it cannot trust). 1 when it could not run. Routing's --min is the same idea: a result that is not a pass is not exit 0.

100x eval bakeoff gallery <dir> --out <folder>

Scores again and writes <folder>/report.md with one picture per real pair beside its result, the arms named now that the judging is over.
Each picture is a JPEG under 300 KB with the phone and desktop screenshots the judge saw, each labelled with its arm and its size. It needs a browser and the
screenshots from pairs, and it refuses until every verdict is in, because it names the arms. It copies the full-size screens into <folder>/screens, so every link in the report works wherever <dir> is. It prints a line for each picture, then the same screen as score, and exits 2 when the verdict was withheld.

Run `100x eval bakeoff <command> --help` for one command."#,
    ),
];

const DEFAULT_PAGE: &str = r#"Two things to try first.

Replay a routing result from one saved file, in under a second:
  100x eval triggers score --bundle <run.json>

Run a bake-off, in this order. The skill 100x-bakeoff does it for an agent:
  1. 100x eval bakeoff init <dir> --first 3 --pin     tasks, and an empty folder for each arm and brief
  2. each arm: 100x eval bakeoff mark <dir> <brief>/<arm> start, then start the helper with the spawn_subagent tool (cwd, model, background: true), and when it finishes copy ~/.distill/x100/receipts/<agent id>.json and its .seal to <file> and <file>.seal, then mark ... stop --receipt <file>
  3. 100x eval bakeoff pairs <dir>                    blind pairs, two controls, a sealed key
  4. one fresh judge for each folder under <dir>/judge, then mark <dir> judge/<folder> stop --receipt <file>
  5. 100x eval bakeoff score <dir>                    the word, the counts and the limits
  6. 100x eval bakeoff gallery <dir> --out <folder>   one picture for each pair

Both run from plain files, so any model or app can do the model's part. The rules and the threats are in evals/PROTOCOL.md.

100x eval triggers stage <dir> [--set tune|holdout|all] [--file <triggers.json>]
100x eval triggers score <answers.json> [--set tune|holdout|all] [--file <triggers.json>] [--min <accuracy>] [--all] [--json] [--save <run.json> [--model <label>]]
100x eval triggers score --bundle <run.json> [--min <accuracy>] [--all] [--json]
100x eval bakeoff init <dir> [--briefs <briefs.json>] [--first <n>] [--pin] [--arms skill-off,skill-on] [--seed <n>] [--minutes <n>] [--note <arm>=<file>]
100x eval bakeoff mark <dir> <brief>/<arm>|judge|judge/<folder> start|stop [--receipt <file>] [--model <asked>] [--ran <ran>] [--source sdk|app|self] [--tokens <n>]
100x eval bakeoff pairs <dir> [--no-capture] [--allow <word>] [--edit <what>] [--blank-missing]
100x eval bakeoff status <dir>
100x eval bakeoff score <dir> [--json] [--no-write]
100x eval bakeoff gallery <dir> --out <folder>

Run `100x eval triggers --help` or `100x eval bakeoff --help` for the details, and `100x eval bakeoff score --help` for one command."#;

/// `100x eval --help`, `100x eval triggers --help`, `100x eval bakeoff score --help`:
/// the page for the words asked about and no other.
pub fn eval_help(words: &[String]) -> String {
    let area = words.first().map(String::as_str).unwrap_or("");
    let action = words.get(1).map(String::as_str).unwrap_or("");
    let key = format!("{area} {action}");
    if let Some((_, page)) = SECTIONS.iter().find(|(id, _)| *id == key) {
        return (*page).to_owned();
    }
    if let Some((_, page)) = AREAS.iter().find(|(id, _)| *id == area) {
        return (*page).to_owned();
    }
    DEFAULT_PAGE.to_owned()
}
