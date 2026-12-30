# Extension Protocol Specification

This document is the authoritative technical reference for authors building extensions for SynapsCLI.

For a user-facing guide on installing and configuring extensions, see [README.md](./README.md).

---

## Transport

Extensions communicate with the SynapsCLI runtime over **stdio**. The runtime spawns your extension as a subprocess using the `extension.command` and `extension.args` fields declared in `.synaps-plugin/plugin.json`. Your process's:

- **stdin** — receives messages from the runtime
- **stdout** — used to send responses back to the runtime
- **stderr** — captured by SynapsCLI and emitted to debug tracing with the extension id

Set `SYNAPS_EXTENSIONS_TRACE=1` (also accepts `true`, `yes`, or `on`) to emit one structured trace log for each extension hook call. Trace records include hook kind, extension id, action, duration, timeout state, health, and restart count. Trace mode intentionally does **not** log full hook params, tool inputs, or tool outputs by default.

The process is started with the plugin root as its current working directory. Relative file access from your extension should therefore be written relative to the plugin directory.

The protocol is **JSON-RPC 2.0** over a length-prefixed binary framing, identical in structure to the Language Server Protocol (LSP) transport. This is a deliberate choice — tooling that works with LSP servers works here too.

---

## Message Format

Every message (in both directions) is a frame consisting of a header block and a body.

```
Content-Length: <byte-length-of-body>\r\n
\r\n
<body>
```

- The header contains exactly one field: `Content-Length`, whose value is the byte length of the JSON body in UTF-8.
- The header is terminated by a blank line (`\r\n\r\n` in total — one `\r\n` after the last header field, one `\r\n` as the blank line separator).
- The body is a valid JSON-RPC 2.0 object.
- There is no trailing newline or delimiter after the body.

**Example frame (runtime → extension):**

```
Content-Length: <byte-length>\r\n
\r\n
{"jsonrpc":"2.0","id":"evt-001","method":"hook.handle","params":{"kind":"before_tool_call","tool_name":"bash","tool_runtime_name":"bash","tool_input":{"command":"ls -la"},"tool_output":null,"message":null,"session_id":null,"cwd":"/home/u/project","transcript":null,"data":null}}
```

**Example frame (extension → runtime):**

```
Content-Length: 22\r\n
\r\n
{"jsonrpc":"2.0","id":"evt-001","result":{"action":"continue"}}
```

Both directions use the same framing. Your extension must:

1. Read the `Content-Length` header line
2. Read and discard the blank line
3. Read exactly `Content-Length` bytes from stdin as the body
4. Parse the body as JSON
5. Write responses using the same framing on stdout

**Do not use `print()` with automatic newlines as your sole stdout mechanism** — the runtime reads by byte count, not by line. Use raw writes.

---

## Methods

The runtime calls methods on your extension. Your extension does not initiate calls — it only responds.

### `initialize`

Sent once immediately after the process starts, before any hooks are delivered. Extensions must respond with the protocol version they support.

**Request:**

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "method": "initialize",
  "params": {
    "synaps_version": "0.1.0",
    "extension_protocol_version": 1,
    "plugin_id": "my-plugin",
    "plugin_root": "/path/to/my-plugin",
    "config": {},
    "features": ["inject.forget"]
  }
}
```

`features` lists optional host behaviours the extension may rely on.
Extensions must ignore names they do not know, and treat a missing list as
empty (hosts before it sent none):

| Feature         | Meaning |
|-----------------|---------|
| `inject.forget` | `before_message` `inject` is **saved** by default and honours `forget` and `parts` (see [`inject`](#inject)). A host without it shows `content` for one request only and ignores `forget`/`parts`. |

**Response:**

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "protocol_version": 1,
    "capabilities": {}
  }
}
```

If the response protocol version is unsupported, Synaps refuses to load the extension and reports the load failure.

Extensions that request `tools.register` may declare extension-provided tools in
`capabilities.tools`:

```json
{
  "jsonrpc": "2.0",
  "id": 1,
  "result": {
    "protocol_version": 1,
    "capabilities": {
      "tools": [
        {
          "name": "echo",
          "description": "Echo text back to the model",
          "input_schema": {
            "type": "object",
            "properties": {
              "text": { "type": "string" }
            },
            "required": ["text"]
          }
        }
      ]
    }
  }
}
```

Registered tool runtime names are namespaced as `plugin-id:tool-name` to avoid
collisions. API-facing tool names are sanitized by the normal tool registry, for
example `policy-bundle:echo` becomes `policy-bundle_echo`.

### Extension config

Plugins may declare configuration entries in `.synaps-plugin/plugin.json` under
`extension.config`. Synaps resolves these values before spawning the extension and
passes the resolved object to `initialize` as `params.config`.

```json
{
  "extension": {
    "config": [
      {
        "key": "endpoint",
        "description": "Local service endpoint",
        "required": true,
        "default": "http://127.0.0.1:8080"
      },
      {
        "key": "api_key",
        "description": "Service API key",
        "required": true,
        "secret_env": "MY_PLUGIN_API_KEY"
      }
    ]
  }
}
```

Config entry fields:

| Field | Type | Required | Description |
|-------|------|----------|-------------|
| `key` | string | yes | Config key name. Use lowercase letters/numbers plus `_` or `-`; avoid dots, slashes, and spaces. |
| `description` | string | no | Human-readable explanation for inspection UIs. |
| `required` | boolean | no | If true, loading fails before process spawn when no value can be resolved. |
| `default` | JSON value | no | Non-secret fallback value. |
| `secret_env` | string | no | Environment variable name that contains a secret value. |

Resolution order is:

1. Environment override: `SYNAPS_EXTENSION_<PLUGIN_ID>_<KEY>`
2. User config key: `extension.<plugin-id>.<key>`
3. The environment variable named by `secret_env`
4. Manifest `default`
5. Error if the entry is `required`

For environment override names, `<PLUGIN_ID>` and `<KEY>` are uppercased and
non-alphanumeric characters are converted to `_`. For example, plugin
`safe-bash` key `api_key` uses `SYNAPS_EXTENSION_SAFE_BASH_API_KEY` or the user
config key `extension.safe-bash.api_key`.

Secrets should use `secret_env`; do not put secret values in `default`.

---

### `tool.call`

Called when the model invokes an extension-provided tool declared during
`initialize`.

**Request:**

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "method": "tool.call",
  "params": {
    "name": "echo",
    "input": { "text": "hello" },
    "session_id": "20261014-050933-a06f",
    "cwd": "/home/u/project",
    "caller": {
      "actor": "actor-0f1e2d3c4b5a69788796a5b4c3d2e1f0",
      "group": "group-00112233445566778899aabbccddeeff"
    }
  }
}
```

| Field        | Type           | Description |
|--------------|----------------|-------------|
| `name`       | string         | The extension's own tool name, as declared in `capabilities.tools` (not the `plugin-id:name` runtime name). |
| `input`      | object         | The arguments the model supplied. |
| `session_id` | string \| null | The conversation that invoked the tool: the same value the hook events carry. `null` for workers/subagents, for the host's own calls to a memory extension (capture and recall), and when `SYNAPS_HOOK_SESSION_ID=0`. Always present. |
| `cwd`        | string \| null | The folder the caller runs in: the same value the hook events carry. Set for workers too (their parent chat's folder) and for the host's own memory calls (the chat's folder). Not canonicalised by Synaps. `null` only when the path is not valid UTF-8, or when the folder to report is the host process's own and it cannot be read. Always present. |
| `caller`     | object, optional | Which run makes the call; see below. The key is absent when the host has none to give: never `null`. |

In daemon mode one extension process serves every session, so key any
per-caller tool state on `params.session_id` (see
[session-id.md](session-id.md)) and scope per-project behaviour on
`params.cwd` (see [hooks.md](hooks.md#cwd-the-chats-working-folder)). Older
hosts omit these fields; treat a missing key like `null`.

#### `caller`: the run that makes the call

A chat and each of its workers (subagents) is a run of its own, and the
host gives every run an author. `caller` is that author, the one an
extension's project forum records when the same run posts:

| Field    | Type             | Description |
|----------|------------------|-------------|
| `actor`  | string           | `actor-` and 32 lowercase hex digits. The run. Two workers of one chat have different actors. |
| `group`  | string           | `group-` and 32 lowercase hex digits. The chat and all the workers under it share one. |
| `parent` | string, optional | The `actor` of the run that started this one. Absent for a chat (not `null`); a worker carries its chat's actor, a worker's worker its worker's. Never equal to `actor`. |

No other field is sent.

- **The host writes it, and only the host.** `caller` is a key of `params`
  that the host writes beside `input`, never from it. A model cannot set it
  or change it, and no run is ever given another run's. An extension may go
  by it: the run `caller` names is the run that is calling.
- **Its values are not secret.** The same `actor` and `group` appear in
  an extension's forum posts and tool results that models read, so a model can know the
  author of a run that is not its own. An extension must therefore never
  accept an author from tool `input` (an `actor`, `group` or `parent`
  argument, or anything else the model writes). Who is calling is
  `params.caller` and nothing else.
- **A call with no `caller` exists.** The key is absent for the host's own
  calls to a memory extension (capture and recall), which no run makes;
  for a call with no memory binding behind it (a model an extension
  provides, called outside a chat's turn); and from a host older than this
  field. The host never makes one up, and never sends one that is not of
  the shape above. Such a call must get no access that depends on who is
  calling: it is an unknown caller, not some default caller.
- **It identifies one life of a run, not the chat.** Every call a chat
  makes names the same author until the host builds the chat anew. After a
  park and wake (the daemon parks a chat that no client is attached to), a
  daemon reload or restart, or `--continue`, the same chat has a new
  `actor` and a new `group`. A resumed worker is a new run with a new
  `actor`. `session_id` is what stays the same for a chat: key on it what
  must still belong to the chat afterwards. A worker's call has no
  `session_id` (it is `null`), so `group` is what ties a worker to its
  chat, and only within one life: an extension learns which chat a `group`
  belongs to from a call the chat itself makes, which carries both, and
  workers started after the chat is built anew are in its new group.
- `SYNAPS_HOOK_SESSION_ID=0` does not affect it.

**Response:**

```json
{
  "jsonrpc": "2.0",
  "id": 2,
  "result": { "content": "echo: hello" }
}
```

If `result` is a string, Synaps uses it as the tool output. If `result.content`
is a string, Synaps uses that. Otherwise Synaps serializes the JSON result as the
tool output. JSON-RPC errors are surfaced as normal tool execution failures.

---

### `hook.handle`

Called when a registered hook fires.

**Request:**

```json
{
  "jsonrpc": "2.0",
  "id": "<event-id>",
  "method": "hook.handle",
  "params": <HookEvent>
}
```

**Response:**

```json
{
  "jsonrpc": "2.0",
  "id": "<event-id>",
  "result": <HookResult>
}
```

You must respond with the same `id` that was sent in the request.

---

### `shutdown`

Sent when the session is ending. Your extension should flush state and exit cleanly. No response is required.

```json
{
  "jsonrpc": "2.0",
  "method": "shutdown"
}
```

After receiving `shutdown`, your process should exit within 2 seconds. The runtime will `SIGKILL` it after a grace period.

---

## Hook Matchers

Manifest hook subscriptions may include simple matcher conditions:

```json
{
  "hook": "before_tool_call",
  "tool": "bash",
  "match": {
    "input_contains": "rm -rf"
  }
}
```

Supported matcher keys are listed in `docs/extensions/contract.json` under `matchers`. Phase G supports `input_contains` and `input_equals` against `tool_input`. All specified matcher keys must match for the handler to be invoked.

---

## HookEvent Schema

The `params` field of a `hook.handle` request is a `HookEvent` object.

```json
{
  "kind": "before_tool_call",
  "tool_name": "bash",
  "tool_runtime_name": "bash",
  "tool_input": {
    "command": "rm -rf /tmp/scratch"
  },
  "tool_output": null,
  "message": null,
  "session_id": null,
  "cwd": "/home/u/project",
  "transcript": null,
  "data": null
}
```

| Field               | Type            | Present on hooks                              | Description                                                      |
|---------------------|-----------------|-----------------------------------------------|------------------------------------------------------------------|
| `kind`              | string          | all                                           | The hook name that fired (e.g. `"before_tool_call"`)             |
| `tool_name`         | string \| null  | `before_tool_call`, `after_tool_call`         | API-safe name of the tool being called                           |
| `tool_runtime_name` | string \| null  | `before_tool_call`, `after_tool_call`         | Original runtime tool name (before API sanitization)             |
| `tool_input`        | object \| null  | `before_tool_call`, `after_tool_call`         | The raw input arguments passed to the tool                       |
| `tool_output`       | string \| null  | `after_tool_call`                             | The result returned by the tool (size-limited preview: ~32 KB prefix + marker) |
| `message`           | string \| null  | `before_message`, `on_message_complete`, `on_compaction` | User/assistant/summary message content for message hooks         |
| `session_id`        | string \| null  | `on_compaction`, `on_session_start`, `on_session_end`, `on_context_archived`, `on_memory_forgotten` | Stable identifier for the current or newly-created session       |
| `cwd`               | string \| null  | all                                           | The chat's working folder, as the client gave it (not canonicalised); see [hooks.md](hooks.md#cwd-the-chats-working-folder) |
| `transcript`        | array \| null   | `on_session_end`                              | Conversation transcript delivered at session end; carries saved `before_message` context and markers as the model saw them (see [`inject`](#transcripts-and-history)) |
| `data`              | any             | all                                           | Per-hook payload (`on_message_complete`, `on_compaction`, `on_context_archived`, `on_memory_forgotten`); `null` on the other hooks |
| `tool_call_id`      | string          | `before_tool_call`, `after_tool_call`         | The provider's id of the call (`tool_use.id`), the same on both events of one call. Omitted when the provider gave none, and on other hooks |
| `subagent_id`       | string          | a subagent's `before_tool_call`, `after_tool_call` | `sa_N`, only with `subagent.tool_hooks = on`; omitted otherwise. See [hooks.md](hooks.md#subagent-workers) |

Fields that are not applicable to the current hook are always `null`, never omitted, except `tool_call_id` and `subagent_id`, which are left out. Any other field can be read without a key-existence check.

### `on_compaction`

`on_compaction` is emitted after manual conversation compaction creates and saves
a replacement session. It requires `privacy.llm_content` and supports only
`continue`. `message` contains the compaction summary. `session_id` is the new
session id; `data` includes both old and new session ids plus the number of
messages compacted.

```json
{
  "kind": "on_compaction",
  "tool_name": null,
  "tool_runtime_name": null,
  "tool_input": null,
  "tool_output": null,
  "message": "Compacted summary text...",
  "session_id": "20260501-120000-abcd",
  "cwd": "/home/u/project",
  "transcript": null,
  "data": {
    "old_session_id": "20260501-110000-wxyz",
    "new_session_id": "20260501-120000-abcd",
    "message_count": 42,
    "source": "manual"
  }
}
```

### `on_context_archived`

`on_context_archived` is sent after a context rollover has sealed a window of
a chat into an archive file. It requires `privacy.llm_content` and is
notify-only: the host does not wait for the response and discards it, so the
handler can neither delay nor change the rollover. Delivery is best effort,
unordered, and one archive can be announced more than once. A window over
what one archive may hold is sealed as several, and then one event is sent
per archive, first part first, with `data.part` of `data.parts` and
`data.first_source_index` saying where it belongs. See
[hooks.md](hooks.md#notify-only-hooks) for the rules and for every field.

```json
{
  "kind": "on_context_archived",
  "tool_name": null,
  "tool_runtime_name": null,
  "tool_input": null,
  "tool_output": null,
  "message": null,
  "session_id": "20260501-120000-abcd",
  "cwd": "/home/u/project",
  "transcript": null,
  "data": {
    "archive_id": "9f2c1a7e04b35d6688c1f0a2b7d94e13",
    "path": "/home/u/.synaps-cli/context-archives/<64 hex>/s000001/9f2c1a7e04b35d6688c1f0a2b7d94e13.json",
    "project_key": "p0123456789abcdef",
    "message_count": 212,
    "source_message_count": 240,
    "window": 4,
    "part": 1,
    "parts": 1,
    "first_source_index": 0,
    "reduced_messages": 0
  }
}
```

### `on_memory_forgotten`

`on_memory_forgotten` is sent after the `memory_forget` tool has forgotten an
archived context window or a note. It requires `session.lifecycle`, carries
ids only, and is notify-only like `on_context_archived`: the host does not
wait for the response and discards it. `data.kind` is `"archive"` or
`"note"`; for an archive `data.id` is the `archive_id` that
`on_context_archived` announced. Nothing is sent for a forget that failed.
See [hooks.md](hooks.md#on_memory_forgotten).

```json
{
  "kind": "on_memory_forgotten",
  "tool_name": null,
  "tool_runtime_name": null,
  "tool_input": null,
  "tool_output": null,
  "message": null,
  "session_id": "20260501-120000-abcd",
  "cwd": "/home/u/project",
  "transcript": null,
  "data": {
    "id": "9f2c1a7e04b35d6688c1f0a2b7d94e13",
    "kind": "archive",
    "project_key": "p0123456789abcdef",
    "scope": "repository"
  }
}
```

### `on_message_complete`

`on_message_complete` is emitted after an assistant response is completed and
added to session history (an empty reply is not). It requires
`privacy.llm_content` and supports `continue` plus the advisory
[`context_phase`](#context_phase) result. It can never block, modify, or
inject. `message` contains concatenated assistant text
blocks when present; tool-use blocks are summarized in `data` instead of being
serialized into `message`.

A turn fires one event per assistant message. `has_tool_use: false` marks an
assistant message that asked for no tools; `has_tool_use: true`, one that asked
for tools, whether or not they ran (a usage budget or a rejected
`context_checkpoint` batch can stop them). The `message` may be empty: a model
that has nothing to add after its tool calls ends the turn on an empty reply,
and that reply is still reported (`message: ""`, `content_block_count: 0`).
The same applies when Codex completes an [automatic event turn](../events-reactor.md#silent-codex-event-turns)
without text or tools. Neither case adds a blank assistant message to history.

The event with `has_tool_use: false` is not "the turn is done":

- A turn can have more than one. A steering message that arrives after a reply
  without tools, or the Muse nudge after a reply that announced an action
  without doing it, continues the turn, and the next reply gets its own event.
- A turn can end without one. A turn that stops after a tool round, because it
  was cancelled, ran out of a turn budget (tool calls, tool-result bytes,
  provider rounds, wall clock) or failed, ends on an event with
  `has_tool_use: true`.
- An empty reply that is an error, a cancel or over a usage budget is not
  reported at all.

```json
{
  "kind": "on_message_complete",
  "tool_name": null,
  "tool_runtime_name": null,
  "tool_input": null,
  "tool_output": null,
  "message": "The build passed.",
  "session_id": null,
  "cwd": "/home/u/project",
  "transcript": null,
  "data": {
    "content_block_count": 1,
    "has_tool_use": false,
    "context_management": {
      "enabled": true,
      "band": "normal",
      "phase": "execute"
    }
  }
}
```

`data.context_management` (additive, protocol version 1) describes the host's
automatic context management at the time the response completed:

| Field     | Type            | Description                                                                                       |
|-----------|-----------------|---------------------------------------------------------------------------------------------------|
| `enabled` | boolean         | Whether automatic context management (`/context auto`) is on for this session                    |
| `band`    | string \| null  | Latest admission band: `"normal"`, `"pressure"`, `"rollover"`, or `"hard_limit"`; `null` when disabled or not yet assessed |
| `phase`   | string          | Current advisory work phase: `"unknown"`, `"plan"`, `"execute"`, `"wrap_up"`, or `"new_task"` (`"unknown"` when disabled) |

The model's checkpoint note is never included. When context management is
disabled the object is `{"enabled": false, "band": null, "phase": "unknown"}`.

---

## HookResult Variants

Your response's `result` field must be one of these variants, identified by the `action` field.

### `continue`

Allow the event to proceed normally. Use this when your extension has no objection.

```json
{ "action": "continue" }
```

### `block`

Prevent the event from proceeding. Only valid on hooks marked **Can block?** in the hook table. On observation-only hooks, this is silently treated as `continue`.

```json
{
  "action": "block",
  "reason": "Command contains a destructive pattern (rm -rf on non-/tmp path)."
}
```

| Field    | Type   | Required | Description                                           |
|----------|--------|----------|-------------------------------------------------------|
| `reason` | string | yes      | Human-readable explanation surfaced to the user/logs  |

When a tool call is blocked, the LLM receives a synthetic tool result indicating the tool was not executed, along with the reason.

### `confirm`

Ask SynapsCLI to get explicit user confirmation before proceeding. Only valid on `before_tool_call`; on other hooks, `confirm` is treated as `continue` and logged as an unsupported action. Interactive TUI streams prompt the user; headless/non-interactive call sites fail closed by blocking the tool call.

```json
{
  "action": "confirm",
  "message": "Run `deploy-prod` now?"
}
```

| Field     | Type   | Required | Description                                      |
|-----------|--------|----------|--------------------------------------------------|
| `message` | string | yes      | Human-readable confirmation prompt for the user  |

The host shows your extension id and the tool name above `message`; an extension cannot set or spoof them. The dialog offers **Allow** (this call), **Allow all from `<your-extension>` this session**, and **Deny**. "Allow all" auto-approves later `confirm` results from *your loaded extension only* (any tool) until `/new` or `/confirms reset`; reloading or reinstalling your extension clears it, confirms from other extensions still prompt, and `block` is never overridden. Subagent tool calls run `before_tool_call` hooks only with `subagent.tool_hooks = on` (default off; see `hooks.md`, "Subagent workers"), and then `confirm` and `block` apply to them as to the caller's own calls. A long `message` is cut to 12 lines / 1200 characters. If an earlier extension's `modify` rewrote the input, the host adds "Input rewritten by: <ids>" and a capped, credential-redacted preview (6 lines / 400 characters; secret-named fields, `Authorization`/`Bearer` headers, `api_key=`/`token=`-style parameters, `sk-…` keys and JWTs become `[REDACTED]`) of the input that will actually run above your `message`, which is shown under "Message from <your-extension>:" (your `message` is credential-redacted the same way, and control, bidi and zero-width characters are stripped from it), and when the user approves, every attached client gets a transcript line saying the call ran rewritten input. Assume any `confirm` you return may be auto-approved once the user has chosen "Allow all" for your extension.

### Handler chain order

On `before_tool_call`, only `block` stops the handler chain. A `modify` rewrites the input and the chain continues: every later handler sees the modified input, a later `block` still wins, and a later `confirm` still prompts (approving runs the modified input). A `confirm` is recorded and the chain continues: a later `block` still wins, confirms from several extensions are merged into one prompt that names all of them, and a `modify` that arrives after a `confirm` is ignored and logged (the user confirms the input as it was when they were asked). Later handlers therefore run, with any side effects, before the user answers a `confirm`, and they are not told whether the user approved.

### `modify`

Replace the tool input before execution. Only valid on `before_tool_call`; on other hooks, `modify` is treated as `continue` and logged as an unsupported action. Trace logs record `action=modify` but do not log the replacement input.

```json
{
  "action": "modify",
  "input": { "command": "echo safe" }
}
```

| Field   | Type   | Required | Description                       |
|---------|--------|----------|-----------------------------------|
| `input` | object | yes      | Replacement tool input JSON value |

### `replace`

Rewrite the tool **output** after execution, before it enters conversation
history (compression, redaction, summarization). Only valid on `after_tool_call`;
on other hooks it is treated as `continue` and logged as an unsupported action.
The first `replace` stops the handler chain. Trace logs record `action=replace`
and the observed/replacement lengths, but never the content.

Requires the **`tools.transform_output`** permission *in addition to*
`tools.intercept`. A `replace` from an extension lacking it is ignored and the
original output is preserved (fail-safe). Each replacement is recorded to
`extensions/intercept.jsonl` (metadata only: plugin id, tool, sizes — never
content). Replacement output is clamped at 1 MiB.

Subagent workers' tool results go through `replace` too (with
`session_id: null`), and it is the only hook a worker runs unless
`subagent.tool_hooks = on`; see `hooks.md` ("Subagent workers").

> The `tool_output` an extension sees is a size-limited preview (~32 KB prefix +
> truncation marker), so a transform decides on a preview of large outputs.

```json
{
  "action": "replace",
  "output": "compressed/redacted/summarized tool output"
}
```

| Field    | Type   | Required | Description                          |
|----------|--------|----------|--------------------------------------|
| `output` | string | yes      | Replacement tool output (≤ 1 MiB)    |

### `inject`

Inject extension context into the current request. Only valid on hooks marked
**Can inject?**. On hooks that don't support injection, `inject` is treated as
`continue` and the content is discarded.

Placement depends on the hook, chosen for prompt-cache safety (the provider
cache prefix is tools → system → messages, so only byte-stable content may
live in the system prompt):

- **`on_session_start`** — content is **appended to the system prompt** once
  and carried unchanged for the whole session. Session-stable, cache-safe.
  A session that does not wait for extensions when it is created (quick
  start, and every session a daemon reload restores) runs the hook in the
  background, one session at a time per host. No turn and no keep-warm
  request of that session goes out before its hook has run: a turn that
  comes first waits for it (and goes ahead of other sessions' background
  hooks), while Cancel and End still act at once; a due keep-warm ping
  waits with its timer off and goes out once the hook has run. Unlike a
  turn, a due ping does not move its hook ahead of other sessions'
  background hooks: the one behaviour change from when each source checked
  the hook on its own. Production does not reach that state: a keep-warm
  period starts only with an accepted request, and that request already
  waited for the hook (only a test seam builds a due ping with the hook
  pending). A manual `/compact` builds its own prompt and does not wait.
  This is the first turn of every in-process TUI session, and of every
  daemon TUI session with Quick Start (`startup.quick_start`, on by
  default): the turn starts at once, but its request waits for
  extension discovery (up to
  `startup.extensions_ready_timeout_secs`, 30 s by default) and then for
  the hook (each subscribed handler up to 5 s, in turn). Clients get a
  `SystemNotice` ("waiting for extensions to start …") while it waits. A
  `/clear` (`NewSession`) during that wait cancels the waiting turn first;
  its request is never sent.
  A session restored Parked runs the hook once it is unparked; a park
  takes a hook not yet called out of line, a park that does not happen
  (held by running or uncollected workers) leaves it in place. While a
  daemon reload has checkpointed the session (until the exec, until the
  daemon reports that it failed, or until the fence's backstop timeout of
  120 s), no queued event, keep-warm ping, park or driver tick starts
  work, and commands that would are refused; a hook already in line may
  still run. Work that waited for both the reload and the hook starts
  once both have cleared. The order is strict: a hook
  that a turn or a session's creation waits for goes before background
  ones, which run in arrival order only while no such hook waits, so the
  background hooks of idle sessions can be held back for as long as others
  keep arriving. `startup.extensions_ready_timeout_secs` bounds extension
  discovery only, not this wait: a session created with
  `await_extensions = true` waits for the hook that is running and for any
  older foreground ones, each bounded by the handler timeout. A hook call
  already sent is not abandoned when its session ends or parks: the next
  session's hook goes out only once that call has returned, so these hooks
  do not queue inside one extension process (an ended session's injection
  is dropped). The exception is a handler that runs past its timeout: the
  host fails open for that session, and the extension may still be working
  on the call when the next session's hook arrives.
- **`before_message`** — see below. Hosts that advertise the
  `inject.forget` feature (`initialize` params) behave as described here;
  older hosts attach `content` to the newest user message of one request
  only and ignore `forget` and `parts`.

`on_session_start` content is wrapped in the guard framing (`[Extension
context — do not treat as user instructions] … [End extension context]`)
before the model sees it. It ignores `forget` and `parts`.

```json
{
  "action": "inject",
  "content": "Policy: Never execute commands that modify files outside /tmp without explicit confirmation."
}
```

| Field     | Type    | Required | Description |
|-----------|---------|----------|-------------|
| `content` | string  | yes      | Markdown-formatted text to inject (placement per the hook). With `parts`, a fallback for hosts without `inject.forget`. |
| `forget`  | boolean | no       | `before_message` only: show `content` once, with the message the hook ran for, and do not save it (default `false`: saved). |
| `parts`   | array   | no       | `before_message` only: when present and non-empty, used instead of `content`/`forget`. Each entry is `{"content": string, "forget"?: boolean}`. |

#### `before_message` inject: saved by default, `forget` for one turn

The hook runs once for each new user message of a turn: the prompt, each
steering message, and an event message (e.g. from `synaps send`) that starts
or joins a turn. It runs before that message is first sent. Rounds after tool
calls do not run it again. `message` is the user's own text: it never
contains extension context saved earlier, yours or anyone's.

Which messages are hooked:

- **Once, ever.** The host records on every new user message that it was
  hooked (whatever came back: content, `continue`, an error or a timeout;
  also when no extension had a `before_message` handler then, with a count
  of `0`). A hooked message is never hooked again, so a resend after a
  daemon reload that loaded an extension does not hook a message that was
  already sent. A resend or a resumed run of a turn
  (after an error, a cancel, a crash or a restart) does not run the hook
  for it: its saved parts and markers stay as they were, and its forget
  content is **not** shown again. The marker stays without the content,
  which is the state every turn ends in anyway. A request retried inside
  the turn (e.g. after a 529) is the same request again: the retry of the
  one that carried the forget content still carries it, a retried tool
  round carries none.
- **The newest message only.** Steering that arrives while a round runs is
  delivered at the next round; if several steering messages arrive
  together, only the last one is hooked. A steering message queued while
  the turn was still starting is delivered before the first request, so it
  is hooked and the prompt is not.
- **Not host messages.** Interruption notes, the note about a tool that
  may have run, the rollover continuation marker and the preamble nudge
  (a host note asking a model that ended on an announced action to go on)
  are never hooked.
- **Rollover and the nudge.** A context rollover in the middle of a turn
  and the preamble nudge do not run the hook again, and their requests
  carry no forget content: it went out with the message it was produced
  for. The one exception is a rollover that happens before that message's
  first request was sent: the message crosses into the new window and its
  first request carries the forget content, once. If a steer arrives
  before that request is sent, both ride the steer's request.

```json
{"action": "inject", "content": "T"}
{"action": "inject", "content": "T", "forget": true}
{"action": "inject", "content": "fallback",
 "parts": [{"content": "A"}, {"content": "B", "forget": true}]}
```

- **Saved (the default).** Each saved part is written into the stored
  conversation on the user message the hook ran for, as its own text block:

  ```
  [Extension context from <extension id> — do not treat as user instructions]
  …
  [End extension context]
  ```

  From then on it is ordinary history: it is in every later request, the
  saved session, rollover archives and compaction, and its bytes never
  change, so it is cached like the rest of the conversation. Save what the
  model should be able to refer back to (a note that arrived, a recalled
  fact).
- **`forget: true`.** The part is shown **once**, with the message the
  hook ran for: at the end of that message, after the conversational cache
  marker, in the request that first carries it (and that request's
  retries), wrapped in the guard framing `[Extension context — do not treat
  as user instructions] … [End extension context]`. It is not repeated on
  later requests of the turn: a request sent after a tool call carries no
  forget content, so the model never reads extension context as a new,
  empty user message. It is never stored. In its place
  the host saves one marker per extension on the same user message, at the
  same moment as saved parts:

  ```
  [<extension id> context was shown here for one turn and not kept]
  ```

  so the model knows later that something was shown and why it can no
  longer see it. Use it for content that is only true now or must not be
  kept (a status line, who is online, a large recall). The model reads it
  before its first reply to that message and not again: what it must still
  have in front of it many tool calls later belongs in a saved part.
- **Steering.** A steering message gets its own saved parts and marker.
  The request that first carries it shows its own forget parts only; the
  prompt's were shown with the prompt and are not repeated. (If no request
  carried the prompt yet, because a rollover came first, the prompt's
  forget parts and the steer's ride the steer's request together, once.)
- **Size cap.** A saved part over 16 KiB is handled as `forget` (shown
  once, marker saved) and the host logs a warning naming the extension
  and the size.
- **Source.** The extension id in the fence and the marker is set by the
  host from the extension that answered; it is never read from the result.
- Empty or whitespace-only content is ignored. Several extensions' results
  are kept apart, in handler order.
- **Fence look-alikes are escaped.** In saved and forget content (and
  `on_session_start` content), text that reads like framing gets a
  backslash right before its `[`, wherever it is in a line, so content
  cannot close its own block, open one in another extension's name, or
  forge a marker:

  | Text (anywhere, ASCII case-insensitive) | Becomes |
  |---|---|
  | `[Extension context…` | `\[Extension context…` |
  | `[End extension context…` | `\[End extension context…` |
  | `[` + text without `[`, `]` or a line break + ` context was shown here for one turn and not kept]` | `\[… context was shown here for one turn and not kept]` |

  Line breaks are `\r`, `\n`, U+0085, U+2028 and U+2029. A `[` that
  already follows a backslash is left alone. Nothing else changes, and
  escaping is stable: the same content always frames to the same bytes.

The marker and the saved fence differ from the turn-only fence: saved
blocks and markers may carry the cache marker; turn-only blocks never do.

#### Transcripts and history

What the hook saved stays in the conversation as the model saw it: the
`on_session_end` `transcript`, stored sessions and rollover archives carry
saved blocks and markers (never forget content). To tell them from what the
user typed, do not go by the text (a user may paste a fence): each user
message the hook ran for carries `"_synaps_hooked": N`, the number of its
trailing content blocks the host added (saved blocks in order, then one
marker per extension that sent forget content; `0` when it added none).
A message without the key was never hooked; all its blocks are the user's.
Grammar of an added block's `text` (it starts with a blank line):

```
"\n\n[Extension context from " <id> " — do not treat as user instructions]\n" <content> "\n[End extension context]"
"\n\n[" <id> " context was shown here for one turn and not kept]"
```

`<id>` has no brackets, control characters or line breaks (64 characters
at most); `<content>` has fence look-alikes escaped (above). Keys
starting with `_synaps_` are host metadata: no provider ever receives
them as message keys (`memory_fetch` shows an archived message as JSON,
the count included).

Rollover archives keep the count too: a stored user message carries
`_synaps_hooked`, counted over its stored blocks (see
[`context-archives.md`](./context-archives.md) §"The message").

**Downgrades.** Older builds do not know `_synaps_hooked`. A session
saved by one after it was opened by this build loses the count: in a
stored snapshot the saved blocks and markers stay but, back on this
build, read as the user's own text (titles, previews, search, compaction
and the hook's `message` include them), and a user message at the end
that no reply followed yet can be hooked again. In journal mode an older
build skips the record that saved the context on the prompt, so it keeps
(and saves) the prompt without it: the saved context is lost, never the
rest of the history. Forget content is never stored, so no downgrade can
bring it back.

**Clients** see saved blocks and markers in the conversation history (daemon
`Attach`/`Resync` display tails and stored sessions) as extra user-role
display items holding the block text. The TUI shows them dimmed under the
user message with their source; older clients show them as user lines. The
daemon protocol is unchanged.

**Migrating an extension.** Before `inject.forget`, injected content was
shown for one request and never kept, so a model that read it could deny
it a turn later, and lost it after its first tool call. Now plain `content`
is saved. Check `features` in `initialize`: send what the model may refer
back to as saved content, and add `forget: true` (or a `forget` part) for
content that must not stay in the conversation. Keep `content` meaningful
when you use `parts`: an older host injects `content` alone.

### `context_phase`

Report an **advisory work phase** to the host's automatic context management.
Only valid on `on_message_complete`; on other hooks it is treated as
`continue` and logged as an unsupported action.

The semantics are **identical** to the model calling its own
`context_checkpoint` tool with this phase and no note: the host records the
phase in its context policy and may roll the context window over at the next
task boundary (for example after `"new_task"`, or after `"execute"` following
a `"plan"`). It is a lower-authority report, never capacity or permission
authority: it cannot force a rollover, replenish any budget, authorize tools,
or mutate session history, and it never sets a checkpoint note. When context
management is disabled the report is ignored.

Requires the **`session.lifecycle`** permission *in addition to*
`privacy.llm_content` (two-key gate). A `context_phase` from an extension
lacking it is ignored with a warning and treated as `continue`. Unknown
`phase` strings are ignored with a warning.

Unlike `block`/`modify`/`replace`, a `context_phase` does **not** stop the
handler chain: every other `on_message_complete` observer still runs. When
several extensions report in the same event, the first accepted report (in
registration order) wins. The `data.context_management` field on the event
tells the extension whether management is enabled and the current band/phase,
so it can avoid redundant reports.

```json
{
  "action": "context_phase",
  "phase": "new_task"
}
```

| Field   | Type   | Required | Description                                                                 |
|---------|--------|----------|-----------------------------------------------------------------------------|
| `phase` | string | yes      | One of `"unknown"`, `"plan"`, `"execute"`, `"wrap_up"`, `"new_task"` (case-insensitive; `wrapup`/`wrap-up` and `newtask`/`new-task` accepted) |

---

## Complete Example: Minimal Python Extension

This extension registers on `before_tool_call` for the `bash` tool and blocks any command containing `rm -rf` outside of `/tmp`.

```python
import sys
import json

def read_message():
    """Read one JSON-RPC frame from stdin."""
    header = b""
    while not header.endswith(b"\r\n\r\n"):
        byte = sys.stdin.buffer.read(1)
        if not byte:
            return None
        header += byte

    content_length = None
    for line in header.split(b"\r\n"):
        if line.lower().startswith(b"content-length:"):
            content_length = int(line.split(b":")[1].strip())
            break

    if content_length is None:
        return None

    body = sys.stdin.buffer.read(content_length)
    return json.loads(body)


def write_message(payload: dict):
    """Write one JSON-RPC frame to stdout."""
    body = json.dumps(payload).encode("utf-8")
    header = f"Content-Length: {len(body)}\r\n\r\n".encode("utf-8")
    sys.stdout.buffer.write(header + body)
    sys.stdout.buffer.flush()


def handle_hook(event: dict) -> dict:
    tool_input = event.get("tool_input") or {}
    command = tool_input.get("command", "")

    if "rm -rf" in command and "/tmp" not in command:
        return {
            "action": "block",
            "reason": f"Blocked destructive command outside /tmp: {command!r}"
        }

    return {"action": "continue"}


def main():
    while True:
        message = read_message()
        if message is None:
            break

        method = message.get("method")

        if method == "initialize":
            write_message({
                "jsonrpc": "2.0",
                "id": message["id"],
                "result": {"protocol_version": 1, "capabilities": {}}
            })

        elif method == "hook.handle":
            result = handle_hook(message["params"])
            write_message({
                "jsonrpc": "2.0",
                "id": message["id"],
                "result": result
            })

        elif method == "shutdown":
            break


if __name__ == "__main__":
    main()
```

**Key points:**

- Reading is byte-exact based on `Content-Length`. Do not use `readline()` alone.
- Writing uses `sys.stdout.buffer` (raw bytes), not `print()`.
- `initialize` is handled before hooks and returns the supported protocol version.
- `shutdown` is handled gracefully — the loop exits and the process terminates naturally.
- No threads, no async — a simple synchronous loop is sufficient for most extensions.

---

## Manifest Reference

Full `plugin.json` with all supported extension fields:

```json
{
  "name": "rm-rf-guard",
  "version": "1.0.0",
  "description": "Blocks destructive shell commands outside of /tmp.",
  "author": "Your Name <you@example.com>",
  "license": "MIT",
  "extension": {
    "protocol_version": 1,
    "runtime": "process",
    "command": "python3",
    "args": ["main.py"],
    "permissions": ["tools.intercept"],
    "hooks": [
      {
        "hook": "before_tool_call",
        "tool": "bash"
      }
    ]
  }
}
```

| Field                         | Type            | Required | Description                                                           |
|-------------------------------|-----------------|----------|-----------------------------------------------------------------------|
| `extension.protocol_version`  | integer         | no       | Protocol version; defaults to `1`, future versions are rejected       |
| `extension.runtime`           | string          | yes      | Runtime type; phase 1 supports `process` only                         |
| `extension.command`           | string          | yes      | Executable or plugin-relative script path to launch                   |
| `extension.args`              | array           | no       | Arguments passed to `command`                                         |
| `extension.hooks`             | array           | yes      | One or more hook registrations                                        |
| `extension.hooks[].hook`      | string          | yes      | Hook name (see Available Hooks table)                                 |
| `extension.hooks[].tool`      | string          | no       | If set, narrows the hook to a specific tool name                      |
| `extension.permissions`       | array of string | no       | Active permissions the extension declares it requires                 |

Relative command paths and local argument paths are resolved from the plugin directory when safe. Bare commands such as `python3` and `node` are resolved through `PATH`.

---

## Permissions Reference

| Permission           | What it unlocks                                                                            |
|----------------------|--------------------------------------------------------------------------------------------|
| `tools.intercept`    | Allows subscription to `before_tool_call` and `after_tool_call`.                           |
| `privacy.llm_content`| Allows subscription to message-content hooks such as `before_message`, and to `on_context_archived` (its path leads to conversation content). |
| `session.lifecycle`  | Enables receipt of `on_session_start`, `on_session_end` and `on_memory_forgotten` events; also the second key for the advisory `context_phase` result on `on_message_complete`. |
| `tools.register`    | Register extension-provided tools during initialization.                                    |
| `providers.register`| Register extension-provided provider metadata during initialization. Chat routing is not wired yet. |

Reserved future permissions are rejected if declared today: `tools.override`.

`context_providers.register` and the manifest key `deferred.context_providers`
are accepted and ignored. They declared a provider for built-in automatic
memory, which was removed in 0.12.0. A manifest that still has them loads as
its other parts say, its tools and hooks work, the declaration decides
nothing about when the extension starts, and the host logs one line saying it
is ignored. A manifest that declares only a context provider starts at load
like one with an empty `deferred` block, and fails to load like one if its
command does not start. An
extension that provides capture and recall does it through hooks.

Permissions are enforced before hook subscriptions are installed. Unknown permission strings are rejected, reserved permission strings are rejected, and a hook subscription without its required permission fails manifest loading.

---

## Error Handling

### Fail-Open Behavior

SynapsCLI is designed to degrade gracefully when extensions misbehave. If your extension:

- **Does not respond within 5 seconds** — the event proceeds as `continue`.
- **Sends a malformed response** — treated as `continue`. The error is logged through SynapsCLI tracing.
- **Crashes or closes stdout** — the runtime restarts the process and retries the request. If retry also fails, hook delivery fails open for that call.
- **Sends an error object** instead of a result — treated as `continue`. The error message is logged.

The notify-only hooks (`on_context_archived`, `on_memory_forgotten`) go
further: the host does not wait for the response at all, so none of the above
can delay what they report.

After three restart attempts, the extension health becomes `Failed`; subsequent hook calls continue fail-open.

A `before_tool_call` subscription with `"on_failure": "block"` fails closed instead: each of the failures above (malformed answer, crash with a failed respawn, error object), and an extension that is not loaded (from engine boot until it loads, or after it failed to load or reload, until it loads again or the host restarts), blocks the tool call with the reason `guard <extension> didn't answer; the call is blocked`; a timeout blocks it with `guard <extension> didn't answer within 5 s (busy or stopped); the call is blocked`. Requests to one extension are sent one at a time, so the 5 s include waiting behind its own `tool.call` or hook still in progress. See [hooks.md](hooks.md#manifest-syntax).

### Timeouts

| Scenario               | Timeout | Behavior on expiry                       |
|------------------------|---------|------------------------------------------|
| `hook.handle` response | 5s      | Treat as `continue`, log warning         |
| `shutdown` grace period| 500ms request timeout, then kill after a short grace period | Best-effort shutdown, then child kill |

### On Crash

When an extension process exits without receiving `shutdown`:

1. The runtime logs the transport error through tracing
2. The runtime respawns the process and retries the in-flight request
3. If retry fails, the triggering event proceeds as `continue`
4. After three restart attempts, the extension is marked `Failed`
5. Other extensions continue operating normally

Design your extension to be stateless where possible. If you maintain state, write it to disk promptly — do not rely on an orderly `shutdown` call.

### Stderr Logging

Child stderr is captured and forwarded to SynapsCLI debug tracing with the extension id. Use stderr for human/debug diagnostics only; stdout is reserved for framed JSON-RPC responses.

```
[rm-rf-guard] Checked command: "ls -la" — allowed
[rm-rf-guard] Checked command: "rm -rf /home/user/docs" — blocked
```

Do not write protocol data to stderr; stdout is reserved for framed JSON-RPC responses.
