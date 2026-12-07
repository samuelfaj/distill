
## Distill

Distill builds the `100x` command in, so nothing above about installing, Node, `100x helper` or the Cursor SDK applies.

- Skills are called with a slash, `/100x-status`, or turned on for a whole session with `/mode 100x`.
- Models come from the Distill model list (`/models`). Write the id that list shows into `100x config role`.
- The judge starts with the `spawn_subagent` tool, `subagent_type: "x100-judge"`, the `delegateTask.task` text as its prompt and `delegateTask.target.model` as its model, in the background. Distill wakes the thread when it ends, so never sleep or poll.
- Distill records the model that ran each judge in `.100x/helpers.jsonl`, so `100x review-verify --requested <model>` answers ok or mismatch, never unknown.
- With no judge model set, `100x review-call` names the one Distill resolved for this session in `DISTILL_X100_JUDGE_MODEL`, and says when it is the model of this chat.
- A judge as a shell command (`review.command`) still works with `100x review-run`, for a judge from another vendor's command line tool.
