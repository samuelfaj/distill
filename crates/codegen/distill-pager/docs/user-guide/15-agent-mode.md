<!-- Modified for Distill by Samuel Fajreldines, 2026. -->
# Agent mode (ACP) and IDE integration

Agent mode runs Grok as a long-lived server that clients talk to over [ACP](https://agentclientprotocol.com) (JSON-RPC). Use it from IDEs, SDKs, eval harnesses, and custom apps. For a one-shot prompt that prints and exits, use `distill -p` instead ([headless mode](14-headless-mode.md)).

---

## Automation and SDKs

For scripts, CI, evals, and agent servers, start with always-approve so tools run without interactive permission prompts. Deny rules and hooks still apply.

```bash
# stdio (local process / many SDKs)
grok agent --always-approve stdio

# WebSocket server
grok agent --always-approve serve --bind 127.0.0.1:2419 --secret <token>
```

You can also set always-approve per session on `session/new`:

```json
{
  "cwd": "/path/to/project",
  "mcpServers": [],
  "_meta": { "yoloMode": true }
}
```

Interactive TUI users typically leave the default ask mode (or use auto). See [Permissions and safety](22-permissions-and-safety.md).

---

## What is ACP?

The [Agent Client Protocol (ACP)](https://agentclientprotocol.com) defines how clients talk to coding agents over JSON-RPC. With Grok it covers:

- Sessions (create, load, resume)
- Prompts and streamed replies
- Tool call updates
- Reasoning / thought streams
- Permission prompts when the session is not always-approve

---

## stdio transport

stdio is the common local integration path. The agent speaks JSON-RPC on stdin and stdout:

```bash
distill agent --always-approve stdio
```

Typical clients: IDE extensions (Zed, Neovim, Emacs), custom tools, and ACP SDKs.

### Options

Agent options apply to every transport (`stdio`, `serve`, `headless`, `leader`). They go after `agent` and before the mode name. Mode-specific flags go after the mode (for example `serve --bind`).

```bash
distill agent --always-approve --model grok-4.6 stdio
grok agent --always-approve serve --bind 127.0.0.1:2419 --secret <token>
```

| Flag | Description |
| ---- | ----------- |
| `-m, --model <MODEL>` | Model ID (for example `grok-4.6`). |
| `--always-approve` | Run without interactive tool-permission prompts. Alias: `--yolo`. |
| `--reauth` | Authenticate before the agent starts. |
| `--agent-profile <PATH>` | Load an agent profile from a file. |
| `--leader` / `--no-leader` | Connect to a shared leader process, or force a local agent. When a non-`off` sandbox profile is requested, leader mode is refused so tools stay in-process (see [Sandbox Mode](18-sandbox.md)). |

---

## Server mode

```bash
distill agent --always-approve serve --bind 127.0.0.1:2419 --secret <token>
```

Clients connect over WebSocket and authenticate with the secret token. If you omit `--secret`, the agent prints a generated token at startup, or set `GROK_AGENT_SECRET`. The process keeps state across client reconnects. Permissions match other entry points; see [Permissions and safety](22-permissions-and-safety.md).

This is a server you run yourself — Grok's hosted cloud sandboxes do not run `distill agent serve`.

---

## WebSocket relay

To reach the agent over the internet, connect the agent to a relay and point browsers at the same relay:

```bash
distill agent --always-approve headless --grok-ws-url wss://your-relay.example.com/ws
```

---

## ACP protocol basics

Communication follows the JSON-RPC 2.0 format. A typical session lifecycle:

1. **Initialize** -- client sends `initialize` with capabilities
2. **Create session** -- client sends `session/new` with working directory
3. **Send prompts** -- client sends `session/prompt` with user messages
4. **Receive updates** -- agent sends `session/update` notifications with streamed content
5. **Handle permissions** -- agent may request tool execution approval (or allow or deny based on permission mode)

### Architecture

```
+------------------------------------------+
|           ACP Client                     |
|  (IDE, Editor, Custom Application)       |
+-------------------+----------------------+
                    | JSON-RPC over stdio
+-------------------v----------------------+
|           grok agent stdio               |
|                                          |
|  +---------+  +---------+  +---------+   |
|  | Session |  |  Tools  |  |   MCP   |   |
|  | Manager |  | Registry|  | Servers |   |
|  +---------+  +---------+  +---------+   |
+------------------------------------------+
```

---

## Streaming updates

ACP streams structured events. Each `session/update` notification carries a `sessionUpdate` field that identifies the update type:

| `sessionUpdate` value | Description                                            |
| --------------------- | ----------------------------------------------------- |
| `agent_message_chunk` | A chunk of the agent's response text.                 |
| `agent_thought_chunk` | A chunk of the agent's internal reasoning.            |
| `tool_call`           | A new tool invocation (title, kind, status, input).   |
| `tool_call_update`    | A status or result update for an in-flight tool call. |
| `plan`                | The agent's execution plan.                           |

Each update names its type, so a client can render distinct panels for reasoning, tool calls, and response text.

---

## Extension methods

Beyond the base ACP protocol, Grok defines extension methods under the `x.ai/` prefix for provider-specific functionality. These cover:

| Category                   | Prefix               | Examples                                         |
| -------------------------- | -------------------- | ------------------------------------------------ |
| **Filesystem**             | `x.ai/fs/*`          | `list`, `exists`, `read_file`, `write_file`      |
| **Git**                    | `x.ai/git/*`         | `status`, `stage`, `commit`, `diffs`, `discard`  |
| **Git Worktree**           | `x.ai/git/worktree/*`| `create`, `remove`, `apply`, `list`, `gc`        |
| **Search**                 | `x.ai/search/*`      | `fuzzy/open`, `fuzzy/change`, `content`          |
| **Terminal**               | `x.ai/terminal/*`    | `create`, `kill`, `output`, `wait_for_exit`      |
| **Session Management**     | `x.ai/session/*`     | `fork`, `resolve_local_for_worktree_resume`      |
| **Conversation & History** | `x.ai/*`             | `prompt_history`, `rewind/*`, `compact_conversation` |
| **Authentication**         | `x.ai/auth/*`        | `get_url`, `submit_code`                         |
| **Feedback & Telemetry**   | `x.ai/*`             | `feedback`, `telemetry/*`                        |

The tables here show representative methods in each category. The `x.ai/*` set is provider-specific and may expand across releases, so treat it as non-exhaustive and discover the available methods from the agent's `initialize` response.

### Notifications (agent to client)

The agent sends push notifications to clients for real-time updates:

| Notification               | Description                          |
| -------------------------- | ------------------------------------ |
| `x.ai/search/fuzzy/status` | Fuzzy search results update          |
| `x.ai/git/worktree/status` | Worktree creation progress           |
| `x.ai/fs_notify`           | Filesystem change notification       |
| `x.ai/fs/index`            | Full file index update               |
| `x.ai/fs/index/delta`      | Incremental file index update        |
| `x.ai/session_notification`| Session-specific updates (diff review, retry state, auto-compact) |
| `x.ai/session/update`      | Session update (tool calls, content) |

---

## Session config options

`session/new` and `session/load` responses include a typed `configOptions` list (standard ACP, not an `x.ai/` extension). Change a live option with `session/set_config_option`.

| `configId` | Category | Effect |
|------------|----------|--------|
| `model` | `model` | Switches the session model (`allowed_models`, chat gateway routing). Value must be a string id. |
| `reasoning_effort` | `thought_level` | Applies effort to the current model without changing the model (no prompt rewrite, no `allowed_models` gate). Value must be a string id (`minimal`, `low`, `medium`, `high`, `xhigh`). Dropped with a warning when the model does not advertise `supportsReasoningEffort`. |

```json
{
  "sessionId": "…",
  "configId": "reasoning_effort",
  "value": { "value": "high" }
}
```

The response is the **complete, updated** option list. A `config_option_update` session notification mirrors it to every subscribed client. In leader mode the proxy snoops `configId: model` so each client's `default_model` stays in sync. Boolean values are rejected; exposing boolean options is not implemented yet.

---

## Session `_meta` options

Optional fields on `session/new`:

| Field | Description |
| ----- | ----------- |
| `rules` | Extra rules appended to the system prompt. |
| `systemPromptOverride` | Replacement system prompt. |
| `agentProfile` | Agent profile name or JSON object. |
| `yoloMode` | When `true`, always-approve for this session. |
| `autoMode` | When `true`, auto permission mode for this session. Superseded when always-approve is already on. |
| `modelId` | Main model for this session (catalog id). Also read by `session/load` and `session/resume`, where it replaces the persisted model. See [Per-session model state](#per-session-model-state). |
| `reasoningEffort` | Main effort level for this session. An explicit level wins over `reasoningEffortAuto`. |
| `reasoningEffortAuto` | `true` lets the decision layer pick the effort per model call; `false` keeps it manual. |
| `workerModelId` | Worker model for this session (see [Session worker model](#session-worker-model)). Also read by `session/load` and `session/resume`. Absent inherits `[models].worker`; `""` means no worker. |
| `workerEffort` | Worker effort with `workerModelId`: `auto` (default when absent) or a level. |

```json
{
  "cwd": "/path/to/project",
  "mcpServers": [],
  "_meta": { "yoloMode": true }
}
```

---

## Per-session model state

The main model, the main effort and the auto-effort flag belong to the session. `initialize` advertises this as `"sessionMainModel": true` in `agentCapabilities._meta["x.ai/capabilities"]`, next to `sessionWorkerModel`.

- **At session start.** `session/new`, `session/load` and `session/resume` accept `_meta.modelId`, `_meta.reasoningEffort` and `_meta.reasoningEffortAuto` (bool). They are applied to that session only, before the call returns and so before its first turn. An explicit `reasoningEffort` level wins over `reasoningEffortAuto`. Absent keys fall back to the configuration (`[models] default`, `default_reasoning_effort`, `[jev] effort_auto`), never to what another session last chose. An unavailable `modelId` is ignored with a warning and the session keeps the default (or, on load, the persisted model).
- **During the session.** `session/set_model` (with optional `_meta.reasoningEffort` / `_meta.reasoningEffortAuto`) and `session/set_config_option` change this session only. Another existing session, and any session created later without `_meta`, is unaffected. `reasoningEffortAuto: false` without a level turns auto off and keeps the current level.
- **`session/set_model` response `_meta`.** Besides `model` and `contextWindow`, it returns `canonicalModelId` (the requested catalog id), `reasoningEffort` (the applied level, or `null`) and `reasoningEffortAuto` (bool).

Only the first-party pager (`clientType` `grok-pager`) also updates the process-wide defaults its footer and `/new` read; other ACP clients never do.

---

## Session worker model

The worker model runs the subagents the main model delegates (`[models].worker` and `[models].worker_effort`, see [Subagents](16-subagents.md)). An ACP client can choose the worker per session instead. `initialize` advertises this as `"sessionWorkerModel": true` in `agentCapabilities._meta["x.ai/capabilities"]`.

Each session keeps the worker it started with. `/worker-model` changes sessions in the current window and the default for new sessions. The choice is kept in memory for the session and never written to `config.toml`. Precedence for a fresh, model-delegated subagent: session choice, then `[models].worker` / `worker_effort`, then the parent model. `plan` and `code-reviewer`, forks, resumes and explicit-model requests keep their usual model, and a worker id missing from the catalog warns and falls back to the parent model.

**At session start.** `session/new`, `session/load` and `session/resume` accept `_meta.workerModelId` (string) and `_meta.workerEffort` (string). Both absent: the session inherits the config. `workerModelId: ""`: no worker, the main model does all the work. `workerEffort` absent or `"auto"` lets the decision layer pick the effort per call. `workerEffort` without `workerModelId` is ignored. A non-string value or an unknown effort name is an invalid-params error; the model id is checked against the catalog only when a subagent spawns.

**During the session.** Send the extension request `x.ai/session/worker_model/set` (on the JSON-RPC wire, the ACP convention for extension methods prefixes it with `_`: `_x.ai/session/worker_model/set`):

```json
{ "sessionId": "…", "modelId": "gpt-5.4-mini", "effort": "low" }
```

| Field | Values |
| ----- | ------ |
| `modelId` | `null` clears the session choice and inherits the config. `""` means no worker. Otherwise a catalog model id, else invalid params. |
| `effort` | `null` or `"auto"` is auto. A level must be one the chosen model offers, else invalid params. Ignored when there is no worker. |

The response is the effective worker after the change:

```json
{ "modelId": "gpt-5.4-mini", "effort": "low", "source": "session" }
```

`modelId` is `null` when no worker runs. `source` is `"session"` for a session choice and `"config"` when it was cleared and the config applies. An unknown `sessionId` returns a resource-not-found error.

### Execution modes

Each session has one execution mode choice: `auto` (default), `normal`, `ultrafast`, `ultracode`, `ultrasave`, or `100x`. `auto` balances quality, time and cost by letting Jev pick the effective mode per request and reconsider after each action; inside a request the mode only moves up, and a leaner mode waits for the next request (`[jev.ladder] b8_up_only`, on by default; `false` restores the review that also moves down). The shell sends `x.ai/session/execution_mode/changed` (`{sessionId, mode, choice: "auto", reason}`) for each pick or switch. Selecting a fixed choice replaces the previous one. UltraFast prioritizes fast interactive actions and useful independent parallel work. UltraCode prioritizes care, refactoring and complex logic with optional delegation. UltraSave prioritizes cost and token economy. All modes preserve model and effort pins, permissions and required verification.

Send `x.ai/session/execution_mode/set` (on the JSON-RPC wire, `_x.ai/session/execution_mode/set`):

```json
{ "sessionId": "…", "mode": "ultrafast", "operation": "set" }
```

The response confirms the effective mode and the choice:

```json
{ "mode": "ultrafast", "choice": "ultrafast" }
```

The choice is saved with the session and restored when it loads. Session creation and load responses expose `executionMode` (effective) and `executionModeChoice` in `_meta`. A missing `executionModeChoice` means a fixed mode from an older shell. It is not a global `config.toml` setting. Only the root session can change the user's choice; all child agents inherit it live. In Auto, each child adapts its effective mode independently while retaining its delegation and capability limits. An unknown `sessionId` returns a resource-not-found error.

The legacy `x.ai/session/ultracode/set` endpoint remains supported. `{ "sessionId": "…", "enabled": true }` selects UltraCode; `false` returns an active UltraCode session to Normal and leaves other modes unchanged. Omitting `enabled` toggles UltraCode. Its response remains `{ "enabled": true }` or `{ "enabled": false }`.

---

## ACP SDKs

Official SDK libraries are available for multiple languages:

| Language   | Package                                                                                  |
| ---------- | ---------------------------------------------------------------------------------------- |
| TypeScript | [`@agentclientprotocol/sdk`](https://www.npmjs.com/package/@agentclientprotocol/sdk)     |
| Rust       | [`agent-client-protocol`](https://crates.io/crates/agent-client-protocol)                |
| Python     | [`agent-client-protocol-python`](https://github.com/PsiACE/agent-client-protocol-python) |
| Go         | [`acp-go-sdk`](https://github.com/coder/acp-go-sdk)                                     |
| Kotlin     | [`acp`](https://github.com/agentclientprotocol/kotlin-sdk)                               |

---

## Compatible clients

| Client                                                   | Status      |
| -------------------------------------------------------- | ----------- |
| [Zed](https://zed.dev/docs/ai/external-agents)           | Supported   |
| [Neovim](https://neovim.io) (CodeCompanion, avante.nvim) | Supported   |
| [Emacs](https://github.com/xenodium/agent-shell)         | Supported   |
| [marimo notebook](https://github.com/marimo-team/marimo) | Supported   |
| JetBrains                                                | Coming soon |

---

## Integration example: a TypeScript ACP client

```typescript
import { spawn, ChildProcess } from "child_process";
import * as readline from "readline";

class GrokACPChat {
  private proc!: ChildProcess;
  private sessionId!: string;
  private rl!: readline.Interface;

  constructor(private cwd = ".") {}

  async init() {
    this.proc = spawn("grok", ["agent", "--always-approve", "stdio"]);
    this.rl = readline.createInterface({ input: this.proc.stdout! });

    await this.request("initialize", {
      protocolVersion: 1,
      clientCapabilities: {
        fs: { readTextFile: true, writeTextFile: true },
        terminal: true,
      },
    });

    const { sessionId } = await this.request("session/new", {
      cwd: this.cwd,
      mcpServers: [],
      _meta: { yoloMode: true },
    });
    this.sessionId = sessionId;
    return this;
  }

  private async request(method: string, params: any): Promise<any> {
    return new Promise((resolve) => {
      const msg = JSON.stringify({ jsonrpc: "2.0", id: 1, method, params });
      this.proc.stdin!.write(msg + "\n");

      this.rl.once("line", (line) => {
        resolve(JSON.parse(line).result || {});
      });
    });
  }

  async *streamPrompt(text: string) {
    const msg = JSON.stringify({
      jsonrpc: "2.0",
      id: 1,
      method: "session/prompt",
      params: {
        sessionId: this.sessionId,
        prompt: [{ type: "text", text }],
      },
    });
    this.proc.stdin!.write(msg + "\n");

    for await (const line of this.rl) {
      const data = JSON.parse(line);

      if (data.method === "session/update") {
        const update = data.params.update;
        yield update; // { sessionUpdate, content, title, ... }
      } else if (data.result) {
        break; // Final response
      }
    }
  }
}

// Usage
const client = await new GrokACPChat(".").init();

for await (const update of client.streamPrompt("List the files in this project")) {
  switch (update.sessionUpdate) {
    case "agent_message_chunk":
      process.stdout.write(update.content?.text || "");
      break;
    case "agent_thought_chunk":
      console.log(`\n[Thinking: ${update.content?.text}]`);
      break;
    case "tool_call":
      console.log(`\n[Tool: ${update.title}]`);
      break;
  }
}
```

---

## Resources

- [ACP Specification](https://agentclientprotocol.com/protocol/prompt-turn)
- [Protocol Introduction](https://agentclientprotocol.com/overview/introduction)
