# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

### Added

- **Code sign-in for `openai-codex` over the daemon socket**: a daemon client can read the sign-in
  status and start, follow and cancel a device code sign-in (`auth_code_login`; see
  [credential resolution](docs/providers/credential-resolution.md#5-code-sign-in-over-the-daemon-socket-openai-codex)).
- **Extension guards can fail closed.** A `before_tool_call` subscription
  with `"on_failure": "block"` blocks the calls it covers when the extension
  crashes, times out, gives no usable answer, is stopped or never started.
  The default is `"continue"`, as before. A plugin that is not installed, or
  is disabled, blocks nothing. A subscription with an unknown key that says
  `"block"` (a misspelled `on_failure`) now fails to load. See
  [hooks.md](docs/extensions/hooks.md#manifest-syntax).
- **Guards can cover subagents.** `subagent.tool_hooks = on` (default `off`,
  also in `/settings`) runs the calling chat's `before_tool_call` hooks on its
  subagents' tool calls, with the chat's confirm prompts. The events carry the
  chat's `session_id` and the worker's `subagent_id`, and a guard that is down
  blocks those calls too. See
  [hooks.md](docs/extensions/hooks.md#subagent-workers).
- **Tool hooks name their call.** `before_tool_call` and `after_tool_call`
  carry `tool_call_id`, the same on both events of one call.
- **xAI models come from xAI's live list.** New Grok text models appear in the
  picker without an update, with their thinking levels, picture input, context
  window and price. See [docs/providers/xai.md](docs/providers/xai.md).
- **Grok 5 Beta** (`xai-auth/grok-5-beta`), for accounts that have access.
- **Pictures and PDFs for Grok models**, attached or returned by a tool. GIFs are
  sent as a PNG of their first frame.

### Changed

- Grok models use their documented context windows (500,000 or 1,000,000 tokens)
  instead of 200,000. `grok-4.5` and `grok-4.6` also offer `xhigh`; `grok-4.3`
  offers named levels and `off`, and now defaults to `low`.
- After a switch to an OpenAI-compatible or Responses/Codex model that can't take
  pictures or PDFs, earlier ones are replaced by a short text in the request. The
  saved conversation keeps them.
- xAI requests are sent with `store: false`.

### Fixed

- **Subagents no longer share HTTP connections with other sessions through
  the credential broker.** On providers served by the local broker (such as a
  local OpenAI-compatible server), a request could fail with "error sending
  request" when the subagent that opened the connection had just ended. Each
  runtime now uses its own HTTP client; accounts and cooldowns stay shared.
- **A context rollover whose archive cannot be saved** no longer ends the turn
  while the request still fits. The turn goes on with its full history and the
  rollover is retried. At hard capacity it still stops, with the history kept.
- **Config writes keep lines added by other programs.** A line another
  program added to `config` while Synaps was writing it could be lost. The
  write now starts over when the file changed, and stops with an error, the
  file left as it is, if it keeps changing or can't be read.
- **Resized images no longer lock a chat.** On Anthropic models, an image
  wider or taller than 2000 px is resized before it is sent, and can come
  out larger than its original. The 20 MiB image budget only counted the
  originals, so a chat just under it could go over once resized. That
  request and every later one failed with `Attachments exceed the encoded
  history byte limit`. Images are now counted at the size they are sent,
  and the oldest are left out with a note, as for any other full budget.
  Your own new attachments are still refused, not dropped, when they can't
  fit together, and the next message goes through.
- **An empty Codex reply no longer holds up a chat for minutes.** On an
  automatic event turn, Codex can finish without saying anything. Synaps
  checks for waiting input immediately, so a final transcript can follow a
  silent draft. For a typed prompt, Synaps retries an empty reply once
  after one second, then reports the missing reply. Network errors and
  overloads keep their existing retry limits.
- **Reloading one extension keeps its place in the hook chain.**
  `synaps daemon reload-extension` put the reloaded extension behind all
  the others, so a guard could run after an extension that changes tool
  inputs.

## [0.13.1] — 2026-12-21

Several clients can now reconnect to the same session at once without
receiving each other's replies. The attached TUI picks up plugin commands
and keybindings, Codex retries an overloaded stream before output starts,
and the model picker adds Claude Opus and Sonnet 5.6 and GPT-6.3 Astra.

### Upgrade notes

- **Windows: keep your old executable.** Use it to hand off or stop a
  running 0.13.0 daemon **before** replacing it. The new client refuses
  unlabelled pipes, even for `daemon reload`. On Linux and macOS, reload
  after installing. Let workers finish first, then restart attached TUIs.
- **Check model settings.** The default is now Sonnet 5.5. Four retired
  Codex IDs are listed under Removed. If your quota-keeper uses
  `--model gpt-5.4-mini`, change it to `--model gpt-6-luna` before restart.
- **Extensions:** a `before_message` part marked `"forget": true` now
  accompanies its message once, not every tool round. Only use a saved
  part for content that belongs in persistent history.
- **Daemon and extension protocols** remain at versions 3 and 1. See the
  [0.13.1 upgrade guide](https://github.com/HaseebKhalid1507/SynapsCLI/blob/v0.13.1/docs/upgrading/0.13.1.md)
  for migration steps, including the Windows hand-off.

### Added

- **Claude Opus and Sonnet 5.6** (#487) work in the picker, favorites and
  worker authorization, with image and PDF input and adaptive effort from
  `low` to `xhigh`. Use `anthropic/claude-opus-5-6` or
  `anthropic/claude-sonnet-5-6`. A 1M window is available with
  `context_window = 1m`. Input/output prices per million tokens are
  $4 / $20 for Opus and $2 / $10 for Sonnet, with cache reads at 0.05×.

- **Daemon clients** can read the startup config path and selected memory
  backend from `Welcome.config_path` and `Welcome.memory_backend` (#453).
  Older daemons omit these fields. Rust clients can read them from
  `Connected::startup`.

- `synaps daemon --disable-plugin NAME` (#481, repeatable) starts the daemon
  without one plugin for this launch only, as if it were in
  `disabled_plugins`, without changing the config. `--detach` and
  `daemon reload` keep it; `daemon status` and `pong` report it when set.
  See [docs/daemon-mode.md](https://github.com/HaseebKhalid1507/SynapsCLI/blob/v0.13.1/docs/daemon-mode.md#starting-without-a-plugin---disable-plugin).

- **Plugin commands and keybinds work in the daemon TUI** (#480). The TUI on the
  daemon socket (`synaps`, `synaps --attach`) now reads the plugin
  manifests when it attaches, so plugin slash commands and plugin
  keybinds exist there as they do in-process. `disabled_plugins` applies,
  and a key in the `keybinds` config wins over a plugin's. The commands
  run on the daemon: an interactive one (`"interactive": true`) on the
  daemon's extension, whose output the TUI shows as before; one from a
  `session.drive` plugin arms its driver. `PluginCommand` answers
  `{kind: "interactive_output", events, notice?, error?}` for these;
  feature `interactive_plugin_commands`. Against an older daemon the TUI
  does not send them and says to run `synaps daemon reload`.
  `SYNAPS_ATTACH_PLUGINS=0` keeps the old client (builtin commands and
  your keybinds only).

- **GPT-6.3 Astra, GPT-6.1 Terra and GPT-6 Sol join the Codex models** (#477).
  Their reasoning levels, defaults and image input follow the live Codex
  catalog (GPT-6.3 Astra also takes audio). GPT-6.3 Astra is handled like
  GPT-6.2: Off is sent as `low`, the system prompt is the first developer
  message, and its window is 1,050,000 tokens. The Codex catalog is now
  requested as client 0.177.1, the first version that lists GPT-6.3 Astra.
  GPT-6.3 Astra, GPT-6.2 Astra, GPT-6.2 Sol, GPT-6.1 Terra, GPT-6 Sol and
  GPT-6 Luna are priced at OpenAI's list price.

### Changed

- **Claude Sonnet 5.5 is the default model** (#477), replacing Sonnet 4.6.
  It supports adaptive thinking, image and PDF input and a 1M window with
  `context_window = 1m`. Explicit model settings are unchanged.
- **GPT-6.2 Astra defaults to low reasoning**, as the live Codex catalog
  says (was medium). GPT-5.6 Sol is priced at $5 / $30 now that its
  promotional price has ended.

### Fixed

- **TLS security:** Synaps now requires `rustls` 0.23.47 or later in the
  0.23 series for provider HTTPS requests and the auth broker's TLS listener.
  This includes the [four security fixes in 0.23.46](https://github.com/rustls/rustls/releases/tag/v/0.23.46)
  and an additional [TLS 1.3 fix in 0.23.47](https://github.com/rustls/rustls/releases/tag/v/0.23.47).
- **Worker timeouts** (#472). An explicit `timeout` on a worker call,
  including `0`, takes precedence over `turn_budget.worker.max_elapsed_secs`.
  Hitting the wall-clock budget reports a timeout rather than a provider
  failure. Other budget limits still apply.
- **Codex account selection** recognizes the `promax` plan when choosing
  an account with capacity (#478).
- **OpenAI-compatible telemetry** (#479). With basic or full telemetry,
  Chat Completions, Responses and Codex now log each attempt that entered
  the stream once, including canceled and retried attempts. Records include
  provider request IDs and separate cache reads and writes when reported.
- **Windows file tools** (#475) interpret Git Bash drive paths such as
  `/c/Users` consistently with `bash`. With Git for Windows installed they
  also follow its `/tmp` and root mappings. `~` falls back to `USERPROFILE`.
- **Codex retries an overloaded stream before output starts** (#486). A
  retry uses the same account and backoff budget and does not rerun
  completed tools. After any output, Synaps reports the overload instead.
- **Windows daemon and session pipes check both peers** (#400). A new
  client refuses a pipe without an integrity label, even for `daemon reload`.
  Use the previous executable to request a graceful hand-off or stop before
  switching binaries. See the [Windows upgrade instructions](https://github.com/HaseebKhalid1507/SynapsCLI/blob/v0.13.1/docs/daemon-mode.md#upgrading-a-windows-daemon-without-a-pipe-label).
  Ctrl+Break now requests a clean daemon shutdown.
- **Concurrent attaches** (#464, fixes #457). Each client now gets its own
  ID, snapshot or refusal, even when several clients reconnect to a parked
  session at once. An attach waits at most two extra seconds for an answer
  already in progress. If a client gives up, the daemon skips the attach or
  detaches the orphan, retrying for up to half a second if the session is
  busy. Abandoned owned sessions end without waiting for a reconnection.
- **Request traces** (#465). `request-trace.jsonl` and `synaps trace export`
  keep the original failure and HTTP status instead of showing the retry
  twice when the writer falls behind.
- **An extension widget or theme file with a non-ASCII colour value no
  longer crashes the TUI** (#467). A colour such as `#1é345` closed the TUI at
  once. It is now skipped like any other invalid colour.
- **A Bedrock reply that included one very large piece of output, such as a
  big tool call, no longer fails partway through with an upstream error** (#468).
- `/sessions` and the other `synaps chat` / `synaps attach` lines that show a
  short session id no longer crash when the id is short or not plain ASCII (#469).
- Tab-completing a slash command no longer crashes the TUI when the matching
  commands differ at an accented or other non-ASCII letter.
- **Memory use** (#470). Builds with jemalloc now return unused pages to
  the OS when a session parks, on `synaps daemon purge` and when an attached
  TUI goes idle. The daemon logs a failed purge instead of ignoring it.
- **One-time extension context** (#474). A `"forget": true` part of a
  `before_message` injection accompanies only the request that first carries
  that message and retries of that request. It no longer appears as fresh
  user input after each tool call. A steer gets its own context. The marker
  is saved as before, the content is not, and saved parts are unchanged.

### Removed

- **GPT-5.5, GPT-5.4, GPT-5.4 Mini and GPT-5.3-Codex-Spark are no longer
  offered for `openai-codex`.** The Codex backend rejects them for ChatGPT
  accounts (`model_not_found`). Their GitHub Copilot rows are unchanged.
  A config, `subagent_model` or saved session that names one of them now
  fails before sending at any named reasoning level ("no capability
  metadata"); switch it to another Codex model. A quota-keeper set up with
  the previously documented `--model gpt-5.4-mini` now fails at startup and,
  under systemd's `Restart=on-failure`, restarts every 30 seconds: change the
  drop-in to `--model gpt-6-luna`.

## [0.13.0] — 2026-11-27

Several clients can share a daemon session safely: a reply reaches only the
client that asked, a resolved prompt says what was applied, and the session
list shows a session's background workers and, over the socket, the saved
conversations on disk. Extension context from `before_message` is saved in
the conversation by default. Compaction summaries are written by the chat's
own model, and on a warm Anthropic cache they read the history from the
cache instead of paying for it again. Workers report what they used and can
default to a model of their own, every provider's models are priced at
their own list price, and a limit on one Claude model no longer blocks the
whole account. GPT-6.2 Sol and GPT-6.2 Astra join the Codex models; the
Gemini Code Assist sign-in is removed.

Read the Upgrade notes first if you write an extension with a
`before_message` hook, signed in with `google-gemini`, relied on the old
compaction model, or build a client on the daemon socket. Full notes:
[docs/upgrading/0.13.0.md](docs/upgrading/0.13.0.md).

### Upgrade notes

- **Reload the daemon after installing:** `synaps daemon reload`, then
  restart attached TUIs. A reload stops running subagents (they can be
  resumed), so let them finish first. Daemon protocol (v3) and extension
  protocol (1) are unchanged; the new daemon contracts are additive
  features in `Welcome.features`.
- **Extensions: `before_message` inject is saved by default** (#425).
  Content an extension injects is now written into the stored conversation
  and stays in history. Content meant for one turn only (recall, status
  lines) must set `"forget": true`; it is then shown for every request of
  that turn, never stored, and leaves a one-line marker. A saved part over
  16 KiB is handled as `forget`. Hosts announce this with
  `features: ["inject.forget"]` in `initialize`.
- **`google-gemini` is removed** (#460). `synaps login --provider
  google-gemini` refuses, `google-gemini/...` models no longer route, and a
  saved `google-gemini` sign-in is dropped from `auth.json` at start. Use a
  Google AI Studio API key instead: `synaps login --provider google`, then
  a `google/...` model. Change any `model`, `subagent_model`,
  `compaction_model` or favorite that names a `google-gemini/...` model.
- **`compaction_model` no longer defaults to or falls back to
  `claude-sonnet-4-6`.** Unset, empty or `match` (the default) has the
  chat's own model write summaries, so an Opus chat compacts with Opus.
  Set `compaction_model = claude-sonnet-4-6` to keep the old model,
  or `provider-small` for the provider's small model (Haiku 5.5 on
  Anthropic). Any other value warns at load and is `match`.
- **Daemon replies reach only the client that asked** (#448). A client that
  read another client's `QueryResult` (or a command reply) off the shared
  stream no longer gets it and has to ask itself. `SettingChanged` and
  `Resumed` still reach every client, with the id
  `VIEW_CHANGED_SETTING_ID` for all but the asker.
- **New session ids end in 8 hex characters, not 4**
  (`20261117-015328-1f2e3d4c`). Ids from before stay valid; a script that
  matches exactly 4 needs `{4,}`.
- **`synaps daemon sessions --json` prints the daemon's rows as sent**:
  keys in alphabetical order, fields an older daemon doesn't send left out
  instead of defaulted, and fields a newer daemon adds (`workers`) kept.
  `created_at` is when the conversation began, and `title` is the saved
  row's title.
- **Credential broker:** upgrade a `synaps auth-broker` and its clients
  together; an older side treats one model's 429 as the whole account's.
- **`synaps rpc` sessions no longer take shared-inbox mail** (#455). A
  bridge or script that relied on a `synaps send` without a session
  reaching its rpc session must send to that session instead.

### Added

- **A resolved prompt says what was applied, and a late answer is refused.**
  `PromptResolved` carries `outcome`: `allowed` (the gate opened),
  `denied`, `answered` (a Secret's value), `cancelled` (the turn or session
  ended first, or the waiting call was gone) or `timed_out` (nobody attached
  by the abandonment deadline). A client no longer guesses from the tool's
  result text, where a cancel at the gate reads like a denial. An `Answer`
  to a prompt that is no longer pending gets `AnswerRefused{prompt_id,
  outcome}`, to its sender only, instead of being dropped silently; the TUI
  shows it as a toast and never takes it for a setting's reply. Each prompt
  is raised for a gate (`SecretPromptHandle::confirm_tool_call`,
  `confirm_activation`, `secret`), and one function reads an answer for it:
  Allow all opens the tool-call gate and denies at the activation gate, as
  each gate always did. Answers the policy refuses (an observer's, Allow all
  from a non-owner) are the same `Refused{command: "answer"}` as before.
  Feature `prompt_outcome`. Additive on the wire: older daemons omit the
  field, older clients ignore it and read `AnswerRefused` as an unknown
  event, and an outcome a client doesn't know reads as `unknown`.

- **What a session's prompt cache looks like, from its own requests.**
  `SessionQuery::CacheExpiry` (daemon feature `cache_expiry`) answers
  `warm` (with about how long the last accepted request's entry has left),
  `unknown{may_have_expired}` (until this session's last possible refresh
  ends), `cold{expired|uncached}`, or `unknown` with a reason (`parked`,
  `busy`, `no_matching_request`, …). It reads the session's cache anchor,
  the record keep-warm and cache-preserving compaction read: the last
  accepted request, its cache identity and messages, the cache usage the
  provider reported for it, and the latest send. It is not provider state.
  Errors are typed (`busy`, `timeout`, `superseded`, `stale`).
  `/keepwarm status` shows the line. See daemon-mode.md, "Prompt-cache
  evidence".

- **Workers report what they used.** `subagent_status`, `subagent_collect`
  and a worker's completion event (`data.usage`) carry `usage`: provider
  requests (the worker's keep-warm pings included), input / output /
  cache-read / cache-write tokens (with the 5m/1h split when reported),
  `context_tokens` (the latest prompt) and `cost_usd`, estimated at API list
  prices from `agent_core::pricing`. `cost_usd` is left out when nothing was
  used or the model has no list price (`pricing::has_list_price`), never
  guessed. The completion text gains one sentence, e.g. "Used 325 requests,
  1.2k input, 61.2M cache-read and 370k output tokens, about $19.64 at list
  prices." Every terminal status reports it (completed, failed, timed out,
  cancelled); a resumed worker reports its own run only. A reaped worker read
  back from its archive has no `usage`. Tool names, parameters and
  descriptions are unchanged.

- **The api-log can record how much of a subscription's usage windows is
  used** (`telemetry = full`). On a subscription login the provider
  reports usage windows in `anthropic-ratelimit-unified-*` response
  headers. Only the per-minute limits of an API key were kept, so a
  subscription's records had no `ratelimit` at all. When a response
  carries those headers, its record now has `ratelimit.unified_utilization`
  (the used share of each window under the provider's own name, e.g.
  `{"5h": 0.31, "7d": 0.62}`), `unified_status`, `unified_claim` and
  `unified_reset`. With that the log shows how fast a run is using up the
  weekly allowance, before the provider starts refusing requests. Nothing
  is recorded when the headers are absent.
- **The api-log records the thinking level of each request**
  (`telemetry = basic` and up): `thinking` is the level the request was
  made at by its config name (`medium`, `xhigh`, ...; a worker's own level
  on a worker record), and `effort` is the `output_config.effort` value the
  request carried, read from the body that was sent. `effort` is absent
  when the request carried none (thinking off or adaptive, or a model that
  takes a token budget). Until now the level was in no log, so what a
  level costs could only be worked out from worker archives.

- **`subagent_model`: a default model for subagent workers.** A
  `subagent` or `subagent_start` call that omits `model` used to inherit the
  foreground model, so switching the foreground to an expensive model
  silently moved every worker to it. Set `subagent_model` (config or
  `/settings`; `claude-sonnet-4-6` or a qualified id) and workers use it
  instead; unset, empty or `inherit` keeps today's behaviour, and a per-call
  `model` still wins. Naming a model in `subagent_model` trusts it for
  workers the way a favorite does, and the trust lasts until the session
  ends, like a favorite. An unknown id is denied
  (`selection_source: configured_default`, with a remediation asking to tell
  the user) rather than replaced by the foreground model. `subagent_models`
  reports the configured default; `subagent_resume` keeps the worker's own
  model.

- **A session's background workers show in the session list.**
  `SessionMeta.workers` lists the `subagent_start` workers that keep a
  session from parking (running, or finished with the result not yet
  collected), with a `running` count, and `/sessions` and
  `synaps daemon sessions` tag such a session ` · N workers`, so a session
  whose turn ended while its workers run no longer looks idle. The daemon
  advertises it as the `session_workers` feature, and `Welcome.boot_id`
  (kept across `daemon reload`) tells a client when worker handle ids
  started over. `SessionLifecycle` decodes a lifecycle this build does not
  know as `unknown`. See "Workers in the session list" in
  [docs/daemon-mode.md](docs/daemon-mode.md).

- **Daemon: saved sessions over the socket** (`catalog_page`), for clients
  that can't read the sessions dir themselves, like synaps-desktop or a
  remote client. A control frame (no attach) returns one page of the
  conversations on disk that the daemon does not hold, newest first, as
  `SessionMeta` rows with `lifecycle: "saved"` and `updated_at`: name,
  title, model, cwd, cost, message count, when the conversation began.
  A compacted chain is one row (its head). Held and saved never overlap:
  a session the daemon holds (or compacted away from) is left out, and
  after `/clear` the old conversation is listed. Keyset paging: `before`
  takes the previous reply's `next`; `limit` defaults to 50, at most 200;
  `named_only` keeps named rows. A named conversation is never hidden as
  noise. The daemon reads the catalog on one thread, one load at a time;
  a page never holds up another frame, a stop or a reload, and at most 4
  are in flight per connection. Additive, no protocol bump: the daemon
  lists `session_page` in `Welcome.features`, and `saved` never appears
  in `Welcome`, `session_list` or `attached.meta`. Resume a row with
  `Attach::Create` and `continue_session` set to its id.
  `SocketTransport::catalog_page` asks for one page.
  [docs/daemon-mode.md](docs/daemon-mode.md#saved-sessions-catalog_page)

- **GPT-6.2 Sol and GPT-6.2 Astra on OpenAI Codex** (ChatGPT sign-in),
  listed first in the picker. Each copies its predecessor's reasoning levels
  and default (Sol as GPT-6.1 Sol, default `low`; Astra as GPT-6 Astra,
  default `medium`; both up to Ultra) and has a 1,050,000-token context
  window. Their API refuses `reasoning.effort: none`, so Off is sent as
  `low`; the system prompt goes as the first developer message in `input`
  instead of top-level `instructions`, so it stays ahead of the
  conversation; no `service_tier` is sent. Requests still ask for at most
  64,000 output tokens. Neither has a list price in synaps yet: their cost
  reads at the Sonnet fallback, and a worker on one reports no `cost_usd`.
  Other Codex models are unchanged.

### Changed

- **A held session's listing title is its saved row's title**: the header
  title, else the first message a person typed (not an injected event),
  on one line without control or bidi override characters, up to 120
  characters (was the first 80 characters of the first user message,
  raw). A row's title no longer changes when the session ends. The title a save stores
  (`auto_title`) skips injected events and context notes too, so a
  session an event started is titled by what was typed.

- **New session ids end in 8 random hex characters, not 4**
  (`20261117-015328-1f2e3d4c`). They still start with the time they were
  made and sort by it. Ids from before, with 4, stay valid everywhere.

- **Daemon: a session's `created_at` is when its conversation began.** It
  was when the session was created. It now holds across a compaction (the
  start of the chain) and a reload, and moves with `/clear` and an in-session
  `/resume`. `SessionMeta.journal_id`, not `id`, names the conversation: they
  also differ after `/clear`, `/resume`, and on a session that took a fresh
  id because another live session had its journal's id.
- **`synaps --attach --continue` with no argument right after `/clear`**
  continues the conversation from before the `/clear` in a second session.
  The cleared session no longer counts as holding it, and its new
  conversation has nothing on disk until its first turn.

- **`synaps daemon sessions --json` prints each session as the daemon sent
  it**, with its keys in alphabetical order. Fields a newer daemon adds are
  kept, and an older daemon's missing fields are left out, not defaulted.

- **Behaviour change for extensions: `before_message` inject is saved by
  default (#425, for #414).** Injected content used to be shown for one request and
  never kept, so the model disowned answers it had given from it and lost
  it after its first tool call. Now each part is written once into the
  stored conversation on the user message the hook ran for, fenced with the
  extension id, and is ordinary history from then on (later requests,
  sessions, rollover archives, compaction). `"forget": true` shows content
  at the tail of every request of the turn instead, never stored, and saves
  a marker `[<extension id> context was shown here for one turn and not
  kept]`; `parts` mixes both in one result. A saved part over 16 KiB is
  handled as `forget`. Hosts announce this with `features:
  ["inject.forget"]` in the `initialize` params; extension protocol stays
  1 and `content` remains required, so older hosts keep working. The hook
  now runs once per new user message of a turn (prompt, steer, event
  message), and its `message`, titles, previews and search never include
  saved extension context. Clients see saved blocks and markers in history
  (display tails show them as extra user-role items; the TUI renders them
  dimmed under the user message with their source). Daemon protocol is
  unchanged. A message is hooked once, ever: the host records every new
  user message (also with no `before_message` handler, count 0) and how
  many trailing blocks it added (`_synaps_hooked`, beside the message, never
  sent to a provider), so a resend or resumed turn never re-runs the hook
  and forget content is not shown again. Titles, previews, display and
  compaction go by that count, never by the text, so a user's own text that
  looks like a fence stays theirs. Framing look-alikes in extension content
  are escaped with a `\` before their `[`, anywhere in a line and after any
  line break (`\r`, `\n`, U+0085, U+2028, U+2029). In journal mode the
  hook's edit of a prompt the frontend already saved is one append-only
  amend record (O(message)) instead of a full snapshot; only that edit
  amends, any other change still snapshots. Builds without amends keep their
  copy of that message (they lose the saved context, not the history);
  after a downgrade a snapshot loses the counts, so saved blocks read as the
  user's text and an unanswered last message can be hooked again.
  Rollover archives keep `_synaps_hooked` on stored user messages (an
  optional key, counted over the stored blocks).
  Migration: `docs/extensions/protocol.md` §`inject`.

- **`compaction_model` chooses who writes compaction summaries.** `match`
  (also unset or empty, the default) has the chat's own model write
  `/compact` and auto-compaction summaries; `provider-small` uses the small
  model pinned for the chat's provider on the chat's own account
  (`claude-haiku-5-5` for Anthropic, the chat's own model elsewhere,
  OpenAI Codex included); a model id names any routable model. A
  summary goes to another provider only when a model there is named. A
  named or pinned model that can't be used (no route, a reasoning level its
  provider refuses, a smaller context window than the chat's, no
  credential) gives way to the chat's own model, and the compaction line
  says so. The `claude-sonnet-4-6` default and fallback are gone; any other
  value warns at load and is `match`. Haiku 5.5 and GPT-6-Luna join the
  known models.

### Removed

- **The Gemini Code Assist sign-in (`google-gemini`) is removed.** It
  was built on Gemini CLI's internal Code Assist API and sign-in flow,
  which Google's terms do not permit third-party tools to use. `synaps login --provider google-gemini`
  (or `gemini`, `gemini-cli`, `gemini-code-assist`) now refuses and names
  the replacement: a Google AI Studio API key,
  `synaps login --provider google`, then a `google/...` model.
  `google-gemini/...` models no longer route, and the
  `SYNAPS_GOOGLE_GEMINI_CLIENT_ID` / `_SECRET` variables are no longer
  read. A saved `google-gemini` sign-in is dropped from `auth.json` when
  synaps starts, by name and without reading its value, with one log line,
  "removed saved google-gemini sign-in". AI Studio keys and Vertex are
  unchanged.

### Fixed

- **Daemon replies reach only the client that asked** (`Welcome.features`:
  `addressed_replies`). Every client numbers its own requests, so two
  clients attached to one session both send request 5, and the daemon used
  to broadcast every reply: each client could take the other's `Query`,
  `Set`, `Resume` or command reply for its own. Now a `QueryResult` goes to
  the attachment that asked (a daemon-internal one to nobody), and a
  `SettingChanged`/`Resumed` still reaches every client but carries the
  view-only id `VIEW_CHANGED_SETTING_ID` for all but the asker. The wire is
  unchanged: an older client simply stops receiving replies that were never
  its own. Against an older daemon (replies still broadcast) the TUI draws
  its request ids from a random base, which makes an accidental collision
  highly unlikely. In process, `LocalTransport::send` now sends as its
  attachment, like a socket client (input ownership applies, replies come
  back to it); `synaps chat` numbers its post-compaction readout like its
  other requests. `docs/daemon-mode.md` gains "Negotiation" and "Request ids
  and replies", and `docs/STABILITY.md` a daemon-protocol section (§5).

- **A tool that loads while a session is idle no longer ends its keep-warm.**
  With deferred tool loading, a tool registered mid-session (e.g. an
  extension installed live) joins the `defer_loading` list, which is not part
  of the cached prefix. The keep-warm check still hashed that list, so the
  next ping saw a "changed" prefix, ended the period with
  `reason=prefix changed` and let the cache expire; the next turn wrote the
  whole context again (over 200k tokens per session). The check now covers
  exactly the cached bytes: the loaded tools with their cache marker, not the
  deferred definitions. A tool that joins the loaded tools (e.g. one listed in
  `tools.always_loaded`, or any tool without deferred loading) still ends the
  period, as it changes what is cached.

- **Compaction reads the history from the prompt cache instead of paying
  for it again.** `/compact` and auto-compaction sent a request of their
  own: a different system prompt, no tools, no cache markers and the whole
  transcript in one user message. None of it matched what the chat had
  cached, so the provider billed the entire history as fresh input and
  counted it against the per-minute input limit. An Opus session at about
  400K tokens sent one 1.6 MB request and got HTTP 429 on all 27 attempts,
  while its own turns, larger but cached, went through. On Anthropic the
  summary request is now the chat's own next request (same system prompt,
  tools, thinking, effort and messages) with one more user message that
  asks for the summary, so the history is a cache read: about a twentieth
  to a tenth of the input price, and not counted against the per-minute
  limit. The cache marker stays on the last message of the history, so the
  one-off instructions are not written to the cache.
  It is used when all of this holds: the chat's own model writes the
  summary; `compaction_exclude` is empty; the request fits the context
  window; the cache is known to be warm (a request or keep-warm ping within
  the cache TTL, with the same model, effort, thinking, system prompt,
  tools and account); and the history starts with exactly the messages
  that last request sent, so `/resume` followed by `/compact` does not send
  the resumed history as a full cache write. Two model-specific cases keep
  the transcript request: models other than Opus 4.5 and later, Sonnet 4.6
  and later, Haiku 5.5, Fable and Mythos drop earlier thinking blocks (and
  the cached messages after them) when a user message is added, so for them
  it is used only when the history has no thinking blocks; and on Haiku
  5.5, which bills a prompt of over 100,000 tokens at its long-context
  rate, it is not used when the full history is over that size and the
  transcript is not. Otherwise the transcript request is sent as before:
  with a cold cache it is the cheaper one, since writing the full history
  to the cache costs 1.25 to 2 times the input price and the transcript
  request truncates tool results and thinking.
  The tools stay in the request (removing them would invalidate the
  cache); if the model answers with a tool call, nothing runs. The request
  is not retried: on a 429, a 5xx, a network or stream error, a tool call
  or an empty reply, the transcript request is sent instead, with its usual
  retries, and a failed attempt leaves the conversation as it was. Three
  immediate resends remain, none of which waits: after a 401, with a
  refreshed token for the same account (if the refresh comes back with
  another account's token, the request is not re-sent there and the
  transcript request is sent instead);
  uncompressed, after a refused gzip body; and without the cache-diagnosis
  header, after that header is refused. The line shown before a
  compaction says which request goes out ("sending the
  conversation as the chat sends it (N messages, ~T tokens, read from
  cache) ... if that fails, a ~K KB transcript"), and the compaction sends
  what the line said: the request is chosen once, for the line. Before, it
  was chosen again when the compaction started, so a keep-warm ping landing
  in between could send the full history under a line that said
  "transcript". A line that names the chat request is still checked again
  before anything is sent, and falls back to the transcript it names. The
  saved compaction record names the request that wrote the summary
  (`summary_request`: `chat_request` or `transcript`), and for a chat
  request its prompt-stack
  digest covers the system blocks, tools and instructions as sent; the
  history went out untruncated then. A chat request that wrote more to the
  cache than it read logs a warning with both numbers and tells the user
  after the line above: "compaction: the summary request missed the cache
  (wrote N, read M tokens)".
  A compaction's own usage now counts: every summary request whose usage
  the provider reported is added to the session's token totals and cost,
  once, like a turn's usage. That includes a chat request whose reply was
  not used (a tool call, an empty reply) together with the transcript
  request sent after it, and what a chat request had reported when the
  compaction was cancelled (Cancel stops the request as a turn is stopped,
  waits at most two seconds for the compaction to end, then at most two
  more for the save). A transcript request cancelled mid-flight books
  nothing: it is not streamed, and the cancel drops it before any usage
  arrives.
  When compaction starts a successor session, the spend is saved
  with the session that was summarized and the successor starts at zero,
  as before; a compaction that failed or was cancelled saves the session
  with its new totals and the history it had. `synaps rpc` adds the
  tokens to its totals and saves them also when compaction fails (it does
  not price usage, for turns either).
  In the api-log both summary requests have `"compaction": true` and a
  `summary_request` field, `chat_request` or `transcript`, the same words
  as the saved compaction record. The transcript request wrote no api-log
  record before; it now writes one per accepted request at the same
  telemetry levels, with model, thinking and effort as sent, attempt,
  total time, stop reason, usage, cost, rate-limit headers (`full`) and
  context. It has no `ttft_ms` (the request does not stream). On the chat
  request `usage.cache_read` is the history. Other providers are
  unchanged, and their requests are still not in the api-log.
  Known, not changed: when both requests fail, the keep-warm period
  that ended for the compaction is not restored (the next turn
  starts one); and a 1h-to-5m cache downgrade first seen by the compaction
  request may not show its notice.
- **A compaction request larger than the account's per-minute input limit
  fails at once.** A 429 was retried eight times whatever the cause. When
  the response states the limit (`anthropic-ratelimit-input-tokens-limit`,
  sent to API keys) and the request is certainly larger, no wait can make
  room for it: it now stops after the first attempt and says so, with the
  two sizes. A 429 without that header, as on a subscription login, keeps
  its retries.

- **OpenAI, Gemini, Grok, Groq and Kimi models cost their own list price.**
  Every model the pricing table didn't know was billed at Sonnet's $3 / $15
  per million tokens, with Anthropic's 0.1× cache-read rate. Synaps's own
  table now has the provider's input, output and cached-input price for the
  models it offers (Codex and Copilot models at the OpenAI API price of the
  same model), and the long-context tier where the provider has one (GPT
  over 272k, Gemini Pro over 200k, Grok from 200k prompt tokens). Claude
  prices are unchanged, and a model with no published price still falls
  back to Sonnet's. No new dependency.

- **A worker resumed cold many times keeps one copy of its task.** A cold
  resume (the worker's cache had expired, so it gets a summary instead of a
  replay) took "your original task" from the worker's first message, which
  after one cold resume is the previous summary. Each further resume wrapped
  the whole earlier summary inside the task again, so a worker resumed five
  or ten times carried every earlier summary, nested. The task is now read
  out of the earlier summary, so it appears once however often the worker is
  resumed, and the previous resume's instructions stay in the summary's
  recent steps. Archives that are already nested are unwrapped the same way.

- **Sign-in opens the whole page on Windows.** The browser was started
  through `cmd /c start <url>`, and `cmd` ends a command at the first `&`:
  the Claude, ChatGPT and Grok authorize URLs (all full of `&`)
  opened cut short, a broken page and a stray `cmd` window with it. The URL
  now goes straight to `ShellExecuteW`, unchanged, and only `http(s)` URLs
  with no quote, space or control character are opened. Linux and macOS are
  as before. Grok's sign-in also never printed the URL, so a user, or a GUI
  client reading stderr, had no way to open it by hand when the auto-open
  failed; it now prints "If the browser didn't open, visit this URL:" and
  the URL, as the other providers do. Every sign-in now prints its URL
  before it tries to open the browser.

- **Releases carry the `.deb` again.** The `.deb` was uploaded after the
  GitHub release was published, and this repository has immutable releases,
  so 0.12.0 shipped without one (`Cannot upload assets to an immutable
  release`). It is now built before the release is published and attached
  with the other files, and it holds the exact x86_64 Linux binaries of the
  release tarball instead of a separate build. If it fails, the release
  waits instead of going out without it.

- **A limit on one model no longer blocks the whole Anthropic account.**
  When Fable's own weekly limit ran out, the 429 put the account in a
  cooldown for every model until the reset, so Opus and Sonnet requests
  failed without being sent while the account still had weekly usage left.
  Now a 429 that only rejects a per-model limit (the account-wide 5-hour and
  weekly limits reported and not rejected) cools just that model on that
  account; other models keep using it, and a later answer for another model
  does not clear it. A missing header, or a rejected limit not known to
  cover one model, still cools the whole account. The usage reading also
  reads Anthropic's new `limits` list, so the per-model limit is seen
  before the first 429. `synaps status` shows it by name (e.g. `Fable 7d:
  100% used · resets in 13h 48m · EXHAUSTED`), and `synaps auth state` shows
  a model's cooldown with its model.

  Upgrade a credential broker and its clients together (e.g. a machine that
  uses another machine's `synaps auth-broker`): an older client reports a
  429 on one model's limit as the whole account's, and an older broker
  ignores the model in a newer client's report and cools the whole account.

- **Two sessions that drew the same id no longer share a journal.** Two
  sessions started in the same second could draw the same id. The second
  then ran on the first's journal without its lock, and in the daemon the
  first dropped out of the session list while it kept running. A new
  session whose id is taken now draws another one.

- **Daemon: `/clear` and an in-session `/resume` update the session list at
  once.** The list showed the old conversation's name, title, cost and
  message count until the next turn.
- **Daemon: resuming a conversation after `/clear` resumes it.** Resuming
  `A` (by id or by its old name) attached to the session that had cleared
  `A` and now holds a new conversation. It now starts a second session on
  `A`, and either one can end without taking the other out of the list.
- **Daemon: a reload that finds a cleared session's journal locked brings
  the right conversation back.** Once the lock was free, the next attach
  loaded the conversation from before the `/clear` instead of the one the
  session held. The waiting session no longer replaces a session restored
  before it under the same id (the old conversation, resumed after the
  `/clear`), which dropped that session from the list.

- **A config edit reaches the daemon without a restart.** The daemon read
  the config file once at boot, so an edit made afterwards (for example
  `context_window = 1m`) was silently ignored: a 1M-window session was
  budgeted against 200k and its context bar read about 60% on the first
  turn. Each session create now reloads the config when the file changed.
  New sessions take everything `apply_config` reads; live sessions take
  what they read at use time (turn budgets, `events.auto_turn`,
  `auto_turn_cap`, the extensions-ready timeout), and a parked session that
  wakes takes the new values. Workers of every session pick up a changed
  `disabled_tools` (and the retry settings) at the next session create,
  while each foreground session keeps the list it booted with. Provider
  keys, identity, MCP, skills, `progressive_tool_disclosure` and a changed
  `auth.*` source still need a restart.

- **Keep-warm on a cooling account you chose.** With an explicit account
  (the default), a cooldown on it no longer stops keep-warm pings. On
  2026-11-11 a rejection at 04:10 EST left the account cooling until Nov 16
  although requests were served again within seconds, and keep-warm refused
  52 pings over ten hours while the requests went through. Another model's
  limit no longer cools the account at all (see the per-model cooldown
  above), so the cooldowns left are account-wide ones and the ping's own
  model's. Under an explicit selector the ping now goes through both: a
  limit that still holds meets the ping with a 429, at most one per
  keep-warm period, which ends keep-warm and bills no tokens. Under `auto` a
  cooling account still stops the ping (the next request leaves it).

- **A Codex model the usage reading doesn't list can be used on a paid
  plan.** The reading lists only the models Codex gates one by one (GPT-6
  Astra), and every other requested model counted as unknown, so an
  ordinary model such as GPT-6.1 Sol failed account selection on every
  account, even on a paid plan with room in its windows. On a paid plan
  (`plus`, `pro`, `team`, `business`, `enterprise`, `edu`) such a model is
  now judged by the plan's windows, from a fresh reading or the last good
  one, with one INFO log line per choice. A model gated per model, and any
  unlisted model on a free, unknown or missing plan, still needs the
  reading to list it.

- **Windows: a client connecting to a busy daemon waits for the pipe.** A
  named pipe has one listening instance, so when several clients connected
  at once (a TUI and `synaps daemon status`, clients racing an auto-spawn,
  reconnects after a reload) one could fail with `connect: protocol:
  connect timed out` while the daemon was busy. The pipe-busy retry, which
  the 500 ms connect bound cut short, now gets its full time, up to 5
  seconds (was 2), and if that runs out the error says the pipe was busy.
  With no daemon a client still fails at once. Unix is unchanged.

- **`synaps rpc` never takes shared-inbox mail.** A `synaps send` without
  a session goes to the shared inbox, and every session's watcher raced to
  take it, so a session another program drives (`synaps rpc`, such as a
  chat bridge) running next to your own chat could take an event meant for
  that chat. An rpc session's watcher now never takes shared-inbox files,
  for its whole life; events sent to its own session socket still arrive.
  Daemon sessions already took them only while a client owned input.

### Internal

- The README introduces Capri, a desktop client built on the daemon
  socket (#418).

## [0.12.0] — 2026-11-14

Memory in core is plain files only, and Axel is an extension. The Axel
memory backend, its helper process, the built-in project forum and built-in
automatic memory are gone from core; Axel 0.1.0, released with this
version, brings recall, capture, search and the forum back as an extension,
through new hooks (`on_context_archived`, `on_memory_forgotten`) and the
`cwd` and `caller` every hook and tool call now carries. The plugin sidecar
system, `synaps agent`, `synaps watcher` and `synaps server` are removed.
`grep` and `find` run in-process on ripgrep's engine, so `a|b` works and
`.gitignore` is respected on every platform. Daemon sessions can be owned
by the client that created them, keep-warm covers a response that streams
past the cache TTL, and Windows, subagent, MCP and image fixes round it out.

Read the Upgrade notes first, above all if your config has
`memory.backend = axel`: archives and notes in the Axel brain are not read
any more until you move them with Axel 0.1.0. Full notes:
[docs/upgrading/0.12.0.md](docs/upgrading/0.12.0.md).

### Upgrade notes

- **Reload the daemon after installing:** `synaps daemon reload`, then
  restart attached TUIs. A reload stops running subagents (they can be
  resumed), so let them finish first. Daemon protocol (v3) and extension
  protocol (1) are unchanged.
- **`memory.backend = axel`: move your memory first.** 0.12.0 keeps notes
  and context archives in plain files only and no longer reads the Axel
  brain. Export with `axel synaps-export` (Axel 0.1.0), import with
  `synaps memory import-archives` / `import-notes`, then install the Axel
  extension for recall, capture and the forum. Nothing is deleted, and
  0.11.1 reads the brain again. Step by step:
  [docs/upgrading/0.12.0.md](docs/upgrading/0.12.0.md#if-you-used-memorybackend--axel).
- **Removed commands and tools:** `synaps agent`, `synaps watcher` and
  `synaps server` print one line and exit 2; `/memory`, `/sidecar`, the
  `memory_context` and `forum_*` tools and `synaps retention memory-scope`,
  `upgrade-memory` and `migrate-memory` are gone. The guide has a
  replacement for each.
- **Removed config keys load with a warning and do nothing:** the
  `memory.*` backend and automatic-memory keys, `sidecar_toggle_key`, the
  eight `shell.*` keys, `turn_budget.autonomous.*`, `bridge.*`,
  `server.token`, `server.allowed_origins` and `server.max_message_size`.
- **Plugin sidecars are gone.** A `plugin.json` with `provides.sidecar`
  still loads with the block ignored; `local-voice` dictation stops working
  until it is rebuilt on extensions.
- **`grep` patterns are Rust regex** (escape `(`, `[`, `{` to match them),
  and `grep` and `find` respect `.gitignore` (`no_ignore: true` for
  everything). Their schemas changed, so the first request after upgrading
  rewrites the prompt cache once.
- **`synaps retention sweep` keeps saved notes** unless `--include-notes`
  is given.
- **Going back to 0.11.1:** a chat that rolled over on 0.12.0 counts its
  windows from 1 again there (and is refused on `memory.backend = axel`).
  Nothing is lost; see the guide.

### Added

- **Claude Fable 5.2.** `anthropic/claude-fable-5-2` is in the known-model
  list, so the model picker shows it and `subagent_model_authorize` can grant
  it to workers (before, a worker could only get it by inheriting a chat that
  was already on it). It uses adaptive thinking and the 1M context window like
  Fable 5.1. Costs are shown at its documented $8 / $40 per million tokens
  (cache reads 0.025×, $0.20), not Fable 5.1's $10 / $50; Mythos 5.2 the same.

- **`tools.always_loaded`.** Under `progressive_tool_disclosure`, a
  comma-separated list of tool ids (as `activate_tools` takes them, e.g.
  `ext.axel:search, builtin:subagent`) that join the session core, so they
  are loaded from the first request instead of waiting for an activation the
  model may never make. Only cataloged tools with a verified source join
  (the activation trust rule); absent ids are skipped, an extension that
  registers later gets its listed tools loaded at the next request, and a
  listed tool that disappears is dropped fail-closed. Malformed ids are a
  config warning. No effect without disclosure. Also in `/settings` (Tool
  limits).

- **`synaps memory import-archives | import-notes | project`**, the command
  for moving saved archives and notes into the plain-file stores from
  somewhere else. The input is JSON Lines (`-` is standard input, anything
  else must be a regular file and all inputs are opened before a line is
  imported; blank lines are skipped; a line over 16 MiB and 4 KiB is refused
  without being read into memory): for archives one archive record per line,
  the object an archive file holds; for notes a note line or a tombstone line.
  There is no default destination: exactly one of `--as-recorded` (each line
  under the project it names), `--cwd DIR` (the project of that folder, as for
  a chat started there) or `--project-key KEY` is required; `--cwd` is refused
  while `SYNAPS_PROJECT_ROOT` is set. Every decision about a line is the
  store's own (`ArchiveStore::import`, `import_line_in`), so a second run of
  the same input stores nothing and a forget is never undone. Each run prints
  one JSON document: the inputs with their line counts and SHA-256, the totals
  `read`, `stored`, `already_present`, `forgotten`, `kept_forgotten`,
  `refused`, `balanced`, `stopped`, a block for each project and an entry for
  each line with its id, outcome and, when refused, the name of the check. No
  field holds content. Exit code 0 when nothing was refused, 1 when something
  was or when an archive forget may not have reached every copy (those ids are
  in `forgets_not_complete`), 2 when the run stopped or the command line could
  not be used; a store that stops at a record is named in `stopped` with the
  record's id and the project directory. `--dry-run` writes nothing (no
  directory, no lock file, no mode) and prints what the real run prints. The
  base (`SYNAPS_BASE_DIR`, or `~/.synaps-cli`) must be an absolute path, and a
  real run does not create it: an empty `SYNAPS_BASE_DIR` or a base that is
  not there is exit code 2. A real `import-notes` holds `memory/.import.lock`
  for the whole run and a second one stops with "another import is running"; a
  note tombstone that could not be applied is counted and named
  (`tombstones_not_applied`); under `--as-recorded` its id is looked for in
  every project's notes file under the base before it is refused, so a note
  that an earlier command stored is forgotten. `synaps memory project [--cwd
  DIR]` prints a folder's project key, archive directory and notes file, and
  whether `SYNAPS_PROJECT_ROOT` is overriding the folder; it creates nothing.
  The command never reads `memory.backend` and sends no hook. New in the
  store: `memory::store::project_notes_file`, and `open_lock_file` is public
  (the import lock is opened with it, never through a link). See "Moving
  archives between machines or projects" in
  `docs/extensions/context-archives.md`.
- **Context archives: `ArchiveStore::import`**, the store side of moving
  archives into the plain-file store from somewhere else. It takes one
  archive record (the JSON object an archive file holds) and stores it as
  it is, under its own id, with its own `created_ms` as the file's time;
  nothing is recomputed to make a record fit, and the only field an import
  may change is `scope` (`rehome`). An id is looked up as a fetch looks it
  up and a digest as a seal does, so the same line a second time changes
  nothing and says so (`Present`); a tombstone that comes in forgets
  (`Forgotten`), and a forget that is already here is kept
  (`KeptForgotten`). A record is refused, with the name of the check and
  nothing written, when a read of the store would refuse it, when its
  content does not hash to its digest, when its scope is not the store's,
  when its id holds other content, or when its content was forgotten here.
  A dry run writes nothing at all (no file, shelf, lock file or mode) and
  answers what the real run would. With `ArchiveStore::for_scope` and
  `existing_scope` (a project directory by its name), `record_scope` and
  `project_scope`. No format change.
- **Extensions: `tool.call` carries `caller`**, the run that makes the call:
  `{"actor", "group", "parent"}`, the run's author (what an extension's
  forum can record as the poster). A chat and each of its workers is a run
  of its own (workers share the chat's `group` and name the run that
  started them as `parent`; a chat has no `parent` key), so an extension
  can tell them apart. The key is absent when the call has no memory
  binding behind it and for the host's own memory calls; the host never
  invents one. The host writes it beside `input`, never from it, so an
  extension may go by it; its values are not secret, and it names one life
  of a run (`session_id` is what stays the same for a chat). Additive: an
  extension that ignores it is unaffected. See `docs/extensions/protocol.md`.
- **Extensions: the context archive file format is a documented contract.**
  An extension may read the files under `context-archives/` directly.
  `docs/extensions/context-archives.md` describes where they are, every field
  of the version 1 record, what `version` means, what Synaps will not change
  without a new version, what a reader must tolerate and must not do,
  tombstones, windows stored as several archives, reduced messages and legacy
  slot files. It comes with real files as fixtures
  (`docs/extensions/fixtures/context-archives/`) and a reference reader in
  Python (`examples/extensions/context_archive_reader.py`). The store's
  behaviour is unchanged; new tests
  (`crates/agent-core/tests/context_archive_format.rs`) fail if it would
  write, or stop reading, something the document does not describe.
- **Owned daemon sessions.** A client can create a session bound to its
  connection (`Attach::Create{owned}`; `SocketTransport::create_owned`;
  `synaps attach --owned`). When the owner disconnects for any reason
  (clean detach, EOF, socket error, the process killed), the daemon
  cancels a running turn as `Cancel` does, saves the journal and ends the
  session (`Ended{owner_gone}` to observers): the in-process lifetime that
  headless callers abort and time out by. Only the owner drives an owned
  session (others watch); an owner that lags is disconnected
  (`Bye{owner_lagged}`) rather than losing frames. Owned sessions never
  park, idle-end or pin, and never keep the prompt cache warm
  (`cache_keepwarm_headless` does not apply to them). After `synaps daemon
  reload` the owner re-binds
  with a token within `SYNAPS_DAEMON_OWNER_REBIND_SECS` (30 s, counted from
  when the new daemon accepts connections; never later than
  `SYNAPS_DAEMON_OWNER_RESTORE_CAP_SECS`, 300 s, plus the grace), else the
  session ends.
  Daemons advertise the capability in `Welcome.features`; a client asking an
  older daemon fails loudly. Opt-in `forward_secrets` (owned only) passes
  the secret env vars the daemon normally strips to the session's tools
  (`bash`, `grep`/`find`/`ls`, the interactive shell), in memory only.
  Plain sessions are unchanged, except for the interactive shell below.
- **Extensions: every hook event and `tool.call` carries `cwd`**, the
  working folder of the chat it is for, so an extension can scope what it
  does by project. Under the daemon one extension process serves every
  chat, and `cwd` is the chat's folder, not the daemon's. Subagent workers
  report their parent chat's folder. Always present (`null` only if the
  path is not valid UTF-8), not canonicalised, additive: an extension that
  ignores it is unaffected. See `docs/extensions/hooks.md`.
- **Extensions: `on_context_archived` hook.** When context rollover seals a
  chat's older messages into an archive file, extensions that subscribe
  (`privacy.llm_content`) are told the archive's id, the file that holds it,
  the project, the message counts and the chat's `session_id` and `cwd`, so
  an extension that indexes history can keep up. It is notify-only: the host
  never waits for the handler, and a slow, hung, crashed or absent extension
  cannot delay, fail or change a rollover. The events are sent once the
  rollover is committed: every archive of the window is on disk and the new
  window is saved. A rollover that is given up before that announces
  nothing. Best effort and unordered; one
  archive can be announced more than once.
  Additive: existing extensions are unaffected, and an extension that names
  the hook does not load on an older Synaps. A window sealed as several
  archives (see "An oversized context window no longer fails rollover"
  below) sends one event per archive, first part first, with `part`, `parts`,
  `first_source_index` and `reduced_messages` saying where each belongs; a
  window that fits one archive is one event with `part` 1 of `parts` 1. See
  `docs/extensions/hooks.md`.
- **Extensions: `on_memory_forgotten` hook.** After the `memory_forget` tool
  has forgotten an archived context window or a note, extensions that
  subscribe (`session.lifecycle`) are told its id, whether it was an archive
  or a note, the project and scope, and the calling chat's `session_id` and
  `cwd`. Ids only, no content. Notify-only like `on_context_archived`: the
  tool's result and timing never depend on an extension, and a forget that
  failed is not announced. Not sent for a
  forget made by a subagent worker or by `synaps retention`; the tombstone
  on disk is the record.

### Changed

- **Context archives: the store's record check names the check that
  failed** (version, scope, id, logical, digest, a per-archive limit,
  `source_index` order, digest of the content, a tombstone with
  `created_ms`), for the archive import that is built on it. Internal: a
  read still answers `invalid archive record` for every one of them, and
  what is read and refused is unchanged.
- **`synaps retention sweep --max-disk-bytes N` no longer deletes saved notes
  unless `--include-notes` is given.** When the budget
  was still exceeded after the derived indexes and the oldest sessions,
  traces and logs were gone, the sweep evicted notes of every class, oldest
  first, until none was left, and could then still fail because protected
  sessions alone were over the budget. One mistyped number deleted every
  note. Without `--include-notes` the budget now never touches a note: an
  unmet budget is the error it was, saying no note was deleted, and the
  notes files are left as they were. With `--include-notes` the budget
  evicts notes as before. `--include-notes` no longer needs
  `--max-age-days`; it can be given with `--max-disk-bytes` alone. The
  `sweep` help says what can delete notes and what cannot.
  `RetentionError::BudgetUnmet` has a new field, `notes_kept`.
- **`synaps retention sweep --max-age-days N` no longer deletes saved notes.**
  An age sweep, run to prune sessions, traces and logs, also deleted every
  note older than N days, whatever its retention class, although a `standard`
  note is documented as "kept until explicitly forgotten or swept by disk
  budget". The age now applies to sessions, traces, logs and tool-output spill
  only. A note saved with an expiry of its own (`max_age_days`) still expires
  by that on every sweep, a forgotten note is still removed, and
  `--max-disk-bytes` evicts notes only with `--include-notes` (entry above).
  `--include-notes` restores the old behaviour.
- **The file archive store never refuses a rollover for being full, and never
  deletes or replaces an archive.** A project could hold 128 context archives
  (forgotten ones included) and 256 MiB, for good; after that every rollover
  failed with "archive segment budget exhausted" and the turn ended. New
  archives now go to numbered shelf directories under
  `context-archives/<project hash>/` (`s000001/`, `s000002/`, ..., 128
  archives each, one `<archive id>.json` per archive) with no cap on count or
  total size. Fetching an archive opens one file instead of reading the whole
  store. History search returns the newest matches first (it was oldest first)
  and stops after reading 1,024 archives or 256 MiB; when that leaves older
  archives unread, `memory_search` with `source=history` says so in one line
  with the number it did read. Existing `000.json` to `127.json` files keep
  working where they are, with no migration. The limits on a single archive
  (16 MiB, 4,096 messages) are unchanged. **Downgrading:** an older Synaps
  pointed at the same directory sees only the old slot files. Archives sealed
  by this version stay on disk but it cannot fetch them, and a chat resumed
  there restarts its window count ("Going back to 0.11.1" in
  `docs/upgrading/0.12.0.md`).
- **An oversized context window no longer fails rollover.** A window over what
  one archive may hold (4,096 messages, 16 MiB, 65,536 visited nodes, or a
  tool input nested more than about 29 levels deep) failed the seal with
  "archive commit failed; history retained"; the turn ended, and the same
  window failed again on every later attempt, so the chat could never roll
  over. Such a window is now sealed as several consecutive archives. The first
  message of the new window lists every part in order with the range of the
  old window it covers and the number of messages stored, for example
  `ctx-<id> (source messages #0-#2499, 2431 archived), ctx-<id> (#2500-#4999,
  2402 archived)`, and `memory_fetch` works on each part by its id; inside a
  part `source_index` starts again at 0, and the message says how to find
  source message `#i` there. A single message that is too large for one
  archive by itself is stored with its oversized payloads left out, each
  marked in place, and the new window says so: the one case where an archive
  is not exact. Up to 32 parts are listed by id (the newest), and fewer when
  naming them all would put the new window over the request budget; the other
  ones are counted with their range and found with `memory_search`. A list of
  parts that is not the whole window, in order, fails the rollover with the
  history kept. If sealing stops between two parts the rollover fails with the
  history kept, as before, and the next attempt does not write again a part
  whose content is already on disk. A window that fits one archive is
  unchanged: the same archive, the same message, the same saved session. The
  limits on one archive are unchanged. See
  `docs/specs/context-continuation.md`.
- **A rollover waits for a busy archive store instead of failing, and reading
  history takes no lock.** A rollover whose
  project archive was locked by another Synaps process failed at once with
  "archive busy". Saving an archive and `memory_forget` now wait up to 5
  seconds for the other process and only then report "archive busy" (history
  is kept, as before). `memory_fetch` and `memory_search` with
  `source=history` no longer take the lock for archives in shelf directories:
  they are never busy, never wait behind a save, and change nothing on disk.
  A fetch that overlaps a `memory_forget` of the same archive returns the
  whole archive or "not found". Old `000.json` to `127.json` files are still
  read under the lock, with the same wait.
- **Daemon sessions: the interactive shell (`shell_start`) starts from the
  session's env**, like `bash`, instead of the daemon's own. It no longer
  sees the env the daemon inherited, nor the secrets the daemon strips from
  a client's env; it says which secrets the session lacks, as `bash` does
  when a failed command references one. As with `bash`, a pinned session
  created over SSH keeps that login's `SSH_AUTH_SOCK`, which is dead once
  you log out.
- **`synaps daemon close` without `--attached`** is now decided by the
  session itself, together with the close: a client that attaches between
  the daemon's check and the close is no longer closed under.

- **`grep` runs ripgrep's engine in-process, and understands `a|b`.** It ran
  GNU grep in basic regex mode, where `a|b`, `+`, `?`, `{n}` and `( )` are
  literal characters, and it ignored grep's exit status and stderr, so an
  error also read "No matches found.". In local session history 336 of 448
  grep tool calls (75%) returned "No matches found."; replaying the 256 of
  those whose paths still exist with Rust regex finds matches in 228 (89%),
  mostly `|` alternations. The tool no longer spawns `grep`: it walks and
  searches with ripgrep's crates (`ignore`, `grep-regex`, `grep-searcher`),
  so it behaves the same on Linux, macOS and Windows (no Git for Windows
  needed for grep) and works in the hardened `--no-default-features` build.
  The output format (`path:line:text`, `path-line-text` context, `--`
  separators) is unchanged. Behaviour changes:
  - **Regex dialect is Rust regex** (ripgrep's): `a|b`, `+`, `?`, `{n}`,
    `\d`, `\b`, `(?i)` work as written; `\|` is a literal pipe; no
    lookaround or backreferences. Escape `(` `[` `{` to match them
    literally: `fn main() {`, which used to match, is now an invalid
    pattern (write `fn main\(\) \{`). An invalid pattern is a tool error
    with the parse error and a hint, and a missing path is a tool error,
    instead of "No matches found.".
  - **`.gitignore` is respected** (in a git repo), with `.ignore`,
    `.git/info/exclude` and the global git excludes, as ripgrep does.
    `node_modules` and `target` stay skipped everywhere. The new
    `no_ignore: true` parameter searches all of them. `.git`, `.svn`, `.hg`,
    `.bzr`, `.jj` and `.sl` are never searched.
  - **Hidden files are searched** (`.github/`, `.env.example`, …).
  - **Binary files are skipped**; the ones that match are listed in a note
    instead of GNU's "Binary file … matches" lines (or nothing at all, as
    GNU grep 3.5+ wrote those to stderr). Unreadable files are counted in a
    note with the first error, beside the matches, instead of vanishing.
  - Results are sorted by path. Lines over 500 characters are cut. A search
    that hits the 15 s deadline (or is cancelled) returns what it found with
    a note, instead of an error and nothing, and stops instead of running
    on. Output stops at the 256 KiB tool buffer, on a whole line and with
    the same truncation footer, instead of being read in full and cut
    after. Links inside the tree are not followed, and FIFOs and devices
    are never read.
  - The `grep` schema gained `no_ignore` and a new description, so the
    first request after upgrading rewrites the prompt cache once.
- **`find` runs on the same in-process walker, and respects `.gitignore`.**
  It ran GNU `find`, which on Windows needed Git for Windows and in the
  hardened `--no-default-features` build still spawned a process. Its
  `-not -path` filters hid the contents of `node_modules`, `.git` and
  `target` only after walking every entry, so a big `node_modules` was
  walked in full on every call, and a project whose own path ran through a
  directory of one of those names (say `~/target/app`) found nothing. It now
  walks with grep's walker (`ignore` and `globset`, no process), so it
  behaves the same on Linux, macOS and Windows (no Git for Windows needed
  for find) and works in the hardened build. The output is unchanged: one
  path per line, as `find PATH` printed it. Behaviour changes:
  - **`.gitignore` is respected** (in a git repo), with `.ignore`,
    `.git/info/exclude` and the global git excludes, as grep does.
    `node_modules` and `target` are pruned everywhere: not walked and no
    longer listed themselves. The new `no_ignore: true` parameter lists all
    of them. `.git`, `.svn`, `.hg`, `.bzr`, `.jj` and `.sl` are never listed
    or entered; an explicit `path` is always walked. Hidden files are still
    listed.
  - Results are sorted (by name, a directory before its entries). Output
    stops at the 256 KiB tool buffer, on a whole path and with grep's
    truncation footer. A find that hits the 10 s deadline (or is cancelled)
    returns what it found with a note, instead of an error and nothing, and
    stops.
  - A missing path is an error instead of "No files found.", and errors
    such as an unreadable directory are reported in a note beside the
    results. A `pattern` with a `/` (which never matched a name) is an
    error pointing at `path`; an invalid glob is an error with the parse
    error.
  - The `find` schema gained `no_ignore` and a new description; it ships
    with grep's schema change, so the prompt cache is rewritten once for
    both.
  - When `grep` or `find` under a directory finds nothing and ignore rules
    applied, the result adds one line: ignored files and `node_modules`/
    `target` weren't searched, and `no_ignore: true` includes them. A
    gitignored `.env` used to be found by GNU grep and find; without the
    note, the empty result reads as "it doesn't exist".

### Removed

- **The plugin sidecar system.** Plugins run their own process one way
  now: as an extension. The second mechanism, built for voice dictation
  and used only by `local-voice`, is deleted with no replacement: the
  `provides.sidecar` manifest block (`PluginProvides`, `SidecarManifest`,
  `SidecarLifecycle`, `SidecarModel`), the engine `sidecar` module, the
  `sidecar.spawn_args` extension call, the `provides.sidecar.setup`
  build-script fallback, `/sidecar`, the plugin-claimed `/<word>
  toggle|status` routing, the header pill, the Settings → Sidecar page and
  injected "Toggle key" rows, the toggle-key migration and the F8 key core
  always bound. A `plugin.json` that still has `provides.sidecar` loads
  with its extension, commands, keybinds and settings, the block ignored
  with one log line; `/voice toggle|status` go to the plugin's own command;
  `sidecar_toggle_key` loads, is ignored and warns once; a theme's
  `sidecar.pill` is ignored. `/sidecar` is an unknown command. The trust
  summary's "runs setup script on install" now reflects `extension.setup`.
  See `docs/upgrading/0.12.0.md`.

- **The eight `shell.*` config keys.** `shell.max_sessions`,
  `shell.idle_timeout`, `shell.readiness_timeout_ms`,
  `shell.max_readiness_timeout_ms`, `shell.default_rows`,
  `shell.default_cols`, `shell.readiness_strategy` and `shell.max_output`
  were parsed but never read: interactive shells always ran with the
  built-in limits, and still do. They are no longer parsed or validated,
  and `SynapsConfig::shell` is gone (`ShellConfig` moved to
  `tools::shell::config`). A config that still sets them loads, ignores
  them and shows one warning per start naming the keys it sets:
  `shell.max_sessions, … no longer do anything (removed in 0.12.0; they
  were never read): delete these lines`.

- **The lexical memory index and the `memory-index` retention domain.**
  `memory::index` (the staged segment index under `<base>/memory/index/`,
  T33) is deleted with its tests and benchmark: nothing outside its tests
  ever built or searched it. Retention loses the domain that held it:
  `synaps retention inspect` has no `memory_index` entry in `domains` (and
  `total_bytes` no longer counts `<base>/memory/index/`), `synaps retention
  forget memory-index <id>` is refused as an unknown domain, and a sweep no
  longer deletes index directories (rewriting a note file, or as the first
  stage of a disk budget). The session metadata index
  (`<base>/sessions/index.jsonl`) is a different thing and is unchanged.

- **`Runtime::run_single` and the non-streaming turn call.** The
  non-streaming single-prompt loop (`Runtime::run_single`) and the
  `ApiMethods::call_api` request it made are deleted, with the tool-result
  helpers only that loop used. Nothing in Synaps called them: every turn
  streams. An embedder that called `run_single` should use `run_stream`.
  Compaction's non-streaming call (`call_api_simple`) is unchanged.

- **The inline `synaps chat` loop.** The pre-actor chat loop behind the
  `legacy_inline` Cargo feature and `SYNAPS_CHAT_INLINE=1` is deleted, with
  the feature itself and the engine stream adapter only it used
  (`engine::stream::process_stream_event`, `EngineStreamEvent`,
  `StreamCompletion`, `SubagentTracker`; `repair_history_after_failure`
  stays) and `engine::reactor::AUTO_TURN_CAP_CONFIG_KEY`. `synaps chat` runs
  on the session actor exactly as before. A build that passes
  `--features legacy_inline` now fails: drop the flag.

- **The frozen reference reactor and its differential tests.**
  `tests/support/reference_reactor{,_ext}.rs`,
  `tests/session_actor_differential.rs`, `tests/tui_transport_differential.rs`
  and `scripts/tui-e2e/differential.sh` compared the actor and the TUI with
  copies of the pre-actor code; their scenarios are now asserted directly
  (six new actor tests in `tests/session_actor_scenarios.rs`, the rest by
  existing actor and TUI harness tests).

- **The Axel memory helper's source and its CI jobs.**
  `sidecars/axel-memory-service` (the `synaps-axel-memory-service` process the
  memory backend started, with its copy of the forum contract) is deleted,
  with the CI jobs `sidecar` and `sidecar-macos-check` that built and checked
  it. Nothing in Synaps starts it any more (the backend switch is removed,
  below). An installed copy keeps working for whatever still calls it, but
  nothing here builds a new one. Upgrading from a `memory.backend = axel` setup is
  described in `docs/upgrading/0.12.0.md` (new).
- **Repository identity.** The opt-in Git repository identity (a random key
  kept in `synaps-memory-identity.json` in Git's common directory, shared by
  every worktree of a repository) is gone with the backend it served:
  `RepositoryIdentity`, `ProjectScope::discover_repository` and the public
  `ProjectScope::user_scope` and `from_key` constructors. Nothing in Synaps
  read it any more. Notes and archives keep their `project-<key>` files and
  folders, keyed by the chat's folder exactly as before; a marker file left
  in a repository is ignored.

- **The memory backend switch.** Notes and context archives are plain files
  under the base directory, always; there is no backend to select and no
  helper process. `memory.backend`, `memory.user_scope`,
  `memory.axel.executable` and `memory.axel.brain` are removed keys: a config
  that still has them loads and starts as before (daemon, TUI and every
  `synaps` subcommand), nothing about them is validated, and nothing can fail
  because of them. `memory.backend = axel`, or any of the other three with any
  value, gets one warning per start: `The Axel memory backend (memory.backend
  = axel, memory.user_scope, memory.axel.*) is no longer supported: since
  0.12.0 Synaps keeps context archives and notes in plain files under its base
  directory, always, and Axel is an extension. This session uses plain files.
  Archives and notes saved to the Axel brain are not read any more: move them
  once with "axel synaps-export" (Axel 0.1.0) and "synaps memory import-archives"
  / "import-notes", install the Axel extension for recall and the forum, then
  remove the memory.backend, memory.user_scope and memory.axel.* lines. See
  https://github.com/HaseebKhalid1507/SynapsCLI/blob/dev/docs/upgrading/0.12.0.md`.
  A `memory.backend` line with any other value, alone, gets `memory.backend is
  ignored: plain files are the only memory storage since 0.12.0. Remove this
  line`. `/settings` loses the four rows and its Memory page, and refuses to
  write one of these keys. What can no longer happen: a turn refused with
  "selected memory backend unavailable", `/context auto` refused for the
  backend, a chat that will not continue because the Axel service could not
  verify its archive. A resumed chat whose archive is not in its folder's
  store goes on at window 1, and `/context status` says so: `archive ctx-<id>,
  which this chat continues from, is not in this folder's archive store, so
  earlier windows cannot be fetched. If you opened the chat from another
  folder than before, open it from that one.` A chat whose folder has no
  project gets `archive ctx-<id>, which this chat continues from, cannot be
  looked up: this chat's folder has no project, so earlier windows cannot be
  fetched.` instead. `memory_search`, `memory_fetch`, `memory_store` and
  `memory_forget` have no `scope` parameter any more (`docs/tools.json`).
  `scope: "repository"` is still accepted and ignored; any other value is
  refused with `memory: user-wide notes are not available; omit scope`.
  `project` is unchanged. **User-wide notes (`scope=user`) have no home in
  Synaps now**; the ones in an Axel brain stay there. `on_memory_forgotten`
  always has `scope: "repository"`. The guard that refused extension and MCP
  tools named like the memory tools (`memory_search`, `memory:search`, ...)
  under the Axel backend is gone: such a tool runs like any other. The
  extension protocol's `memory.append` and `memory.query` are never refused
  for the backend, and a plugin named `axel-memory-manager` loads like any
  other. `synaps retention inspect | sweep | export | forget` act on the plain
  files only: the `history` domain of `forget` and the Axel reports
  (`"backend": "axel"`, `axel-memory-index.json`) are gone. Code:
  `memory_backend::{process, provisioning, competing}`, the `Backend` enum and
  the RPC half of `MemoryBinding` (now the base directory, the project and the
  run's author; `forum_author()` is `author()`, `fork_for_worker()` is
  `for_worker()`), `MemoryBackendKind`, `MemoryBackendConfig`,
  `context_archive::project_archive`, `Runtime::apply_memory_backend_config`
  (now `bind_memory()`), `ExtensionManager::bind_memory_backend`.
  `docs/reviews/context-resume-axel-boundary.md` is removed.
- **The built-in project forum.** The tools `forum_post`, `forum_read` and
  `forum_forget` are gone from the registry, from workers and from
  `docs/tools.json` (26 built-in tools now), with the code behind them
  (`tools::forum`, `memory_backend::forum`, `agent_core::memory::forum`) and
  the forum paragraph core appended to every worker's system prompt under
  `memory.backend = axel`. The Axel extension serves the forum as
  `axel_forum_post`, `axel_forum_read` and `axel_forum_forget` (tool ids
  `ext.axel:forum_post`, …); forum posts in an Axel brain are not exported
  and stay in the brain. Tell workers
  about it in `<base>/subagent-preamble.md`, which is still prepended to
  every worker prompt. A run's author stays: it is
  `agent_core::memory::author::Author`, and `tool.call` still sends it to
  extensions as `caller`. `docs/agent-forum.md`, `docs/specs/agent-forum.md` and
  `docs/reviews/forum-*.md` are removed.
- **The files-to-Axel migration.** `synaps retention memory-scope`, `synaps
  retention upgrade-memory` and `synaps retention migrate-memory` are gone,
  with the code behind them (`memory_backend::migration`,
  `memory_backend::repository_migration`) and the archive store's migration
  export (`ArchiveStore::export_records`, `context_archive::export_in`,
  `MAX_STORE_BYTES`). Typing one of them is now clap's `error: unrecognized
  subcommand '<name>'`, exit code 2. The way to move archives and notes into
  the plain-file stores is `synaps memory import-archives | import-notes`.
  `synaps retention inspect | sweep | export | forget` are unchanged on plain
  files. The specs `docs/specs/memory-migration.md`,
  `shared-axel-repositories.md` and `axel-host-backend.md` are removed.
- **The automatic-memory config keys and extension context providers.**
  The eleven keys `memory.default_mode`, `memory.default_mode_confirmed`,
  `memory.recall_max_records`, `memory.recall_max_tokens`,
  `memory.recall_timeout_ms`, `memory.capture_tools`,
  `memory.capture_assistant`, `memory.capture_user`,
  `memory.auto_consolidate`, `memory.local_embeddings` and `memory.gliner`
  are removed keys now. A config that has any of them, with any value,
  starts as before and gets one warning per start: `memory.default_mode,
  memory.recall_* and memory.capture_* (and memory.auto_consolidate,
  memory.local_embeddings, memory.gliner) are ignored: built-in automatic
  memory was removed in 0.12.0; an extension provides capture and recall
  through hooks. Remove these lines`. The old warning that asked for
  `memory.default_mode_confirmed = true` is gone, and `/settings` refuses
  to write one of these keys.
  An extension manifest that declares `deferred.context_providers` or asks
  for the permission `context_providers.register` loads as its other parts
  say, and its tools and hooks work; the declaration is not validated,
  grants nothing and no longer decides when the extension starts. A
  manifest that declared only a context provider used to wait for
  `/memory on`, which no longer exists, so it never started; it now starts
  at load like a manifest with an empty `deferred` block, and, like one,
  fails to load if its command does not start (the other extensions still
  load). Loading it logs `extension <id> declares a context provider;
  built-in automatic memory was removed in 0.12.0, the declaration is
  ignored`. The host's context-provider catalog
  (`extensions/context_provider.rs`) and the continuous-memory review
  documents under `docs/reviews/` and `docs/decisions/` are deleted.
  `/memory` now answers `/memory was removed in 0.12.0: automatic memory is
  not built into Synaps any more; an extension provides it (Axel). Synaps
  itself captures nothing automatically.`
- **Built-in automatic memory (capture and recall) is out of the engine.** The
  runtime no longer holds a memory lease, asks a context provider for recalled
  text before a turn, or sends a finished turn or a compaction summary to a
  capture provider; the history-import preview went with them
  (`runtime/memory_context.rs`, `memory_history.rs`, `chat_capture.rs`,
  `capture_worker.rs`, `axel_context.rs`). Nothing could switch this on since
  `/memory` and the `memory_context` tool were removed, so a turn behaves as
  before. An extension does this work now, on the hook bus: no hook kind, hook
  event field or protocol method changed. Unchanged too: context rollover, the
  archive store and the four memory tools. The context budget's memory lane is
  always empty.
- **The per-session memory mode.** A session no longer records a memory
  choice (`SessionConfig::memory_mode`), a rebuilt runtime (unpark, daemon
  reload) no longer restores one, and no session runtime applies
  `memory.default_mode` any more: built-in automatic memory stays off. A
  saved reload record or a create request that still carries `memory_mode`
  loads as before; the value is read and ignored.
- **The `memory_context` tool, `/memory` and the "Default memory mode"
  settings row.** Built-in automatic memory (capture and recall) has left
  core for an extension, and these were its outermost users; it was off
  unless switched on by hand. The model no longer has a `memory_context`
  tool. `/memory`, with any
  argument, now answers one line: `/memory was removed in 0.12.0: automatic
  memory is not built into Synaps any more; an extension provides it (Axel).
  Synaps itself captures nothing automatically.` `/settings` has no
  `memory.default_mode`
  row.

- **Breaking: `synaps agent` and `synaps watcher` are gone.** The watcher
  supervisor and the headless agents it started (`~/.synaps-cli/watcher/<name>/`
  with `config.toml`, `soul.md`, `handoff.json`; `manual`/`always`/`watch`
  triggers, `wake_if`, per-agent limits, the `watcher_exit` tool, heartbeat
  mirroring to the bridge) are removed. Run long-lived headless work as a
  pinned daemon session instead: `synaps daemon` runs the sessions,
  `synaps --attach --keep-warm` (or `synaps daemon pin <ID|NAME>`) pins one
  so it is never parked and survives a daemon restart, `turn_budget.*`
  bounds each turn, and `synaps send --session <name>` starts event turns
  in it (see `docs/daemon-mode.md`, *Pinning a session*). The watcher's
  limits map to `turn_budget.event.max_tool_calls`,
  `turn_budget.event.max_elapsed_secs` (per turn) and, for spend, the
  session's `max_session_cost`: a hard USD ceiling checked after every
  usage event that cancels the turn when crossed. It is set in the session
  config a daemon client sends on create; no CLI flag or config key sets
  it yet. `turn_budget.event.max_cost_usd` caps one turn. There is no
  equivalent of `max_daily_cost_usd`, `max_session_tokens` or the
  per-agent memory/CPU/nice limits. For this release both commands are
  hidden stubs: with any arguments they print one line to stderr
  ("`synaps agent` was removed in 0.12.0: pin a daemon session (synaps
  --attach --keep-warm, or synaps daemon pin) and drive it with synaps
  send --session <name>. See <docs/daemon-mode.md link>") and exit 2, on
  every platform. The release after this one removes the stubs. Nothing
  under `~/.synaps-cli/watcher/` is read or deleted; remove it by hand.
- **Watcher-only config keys are ignored.** `turn_budget.autonomous.*`
  (read only by `synaps agent`) and `bridge.uds_path`,
  `bridge.heartbeat_mirror`, `bridge.heartbeat_timeout_ms` (watcher
  heartbeat mirroring) no longer do anything. A config that sets them
  still loads, with one startup warning per group saying to remove the
  lines; their `/settings` rows are gone. Turns started by events keep
  their own `turn_budget.event.*` keys, with the same defaults the
  autonomous role had (24 rounds, no renewals, 96 tool calls, 8 MiB of
  tool results).
- **Engine API: watcher-only surface removed.** `TurnBudget::max_total_tokens`
  (only the watcher set it) is gone; `BudgetDimension::TotalTokens` stays,
  reserved, because its label and capture tag are on the wire. The inbox
  filter (`events::InboxFilter`, `accept_all`, `watch_inbox_filtered`) is
  gone and `watch_inbox_gated` no longer takes a filter: every consumer
  took every file. Also gone: `TurnRole::Autonomous`, `BridgeConfig`, the
  `watcher_exit` tool and `ToolContext`/`Runtime` `watcher_exit_path`.
- **Breaking: `synaps server` (the WebSocket API server) is gone.** It ran
  its own copy of the engine loop on one session, outside the daemon. The
  session daemon is the API now: `synaps daemon`, a line-JSON protocol on a
  local socket ("Protocol summary" in
  [docs/daemon-mode.md](docs/daemon-mode.md)), shared by every client of a
  session. For a browser UI, use
  [synaps-dash](https://github.com/HaseebKhalid1507/synaps-dash), a plain
  extension that serves the browser over HTTP/WebSocket and attaches to the
  daemon as an ordinary client. `synaps rpc` is unchanged. For this release
  `synaps server` is a hidden stub, like `synaps agent`: with any arguments
  it prints one line to stderr pointing at the daemon protocol doc and
  synaps-dash, and exits 2; it is not in `--help` or shell completions.
- **The `server.token`, `server.allowed_origins` and
  `server.max_message_size` config keys are ignored.** A config that still
  sets them loads, with one startup warning saying to remove the lines (it
  names the keys, never their values). `server.auto_approve_confirms` keeps
  its meaning: it still approves every extension confirm in every mode. The
  token file the old server wrote, `~/.synaps-cli/server-token` (or
  `~/.synaps-cli/<profile>/server-token` under `--profile`), is no longer
  read or written; delete it.
- **Engine API: `agent_core::protocol` removed.** The server's WebSocket
  wire types (`ClientMessage`, `ServerMessage`, `HistoryEntry`) had no other
  user. The daemon protocol (`session::wire`, and `ClientKind::Server`,
  which synaps-dash attaches as) is unchanged.

- **Engine API: an extension tool call says who it is for.**
  `ExtensionHandler::call_tool`, `ExtensionRuntimeManager::call_exact` and
  `ExtensionLeaseCapability::call_exact` are gone. They sent `session_id:
  null` and the process folder, which under the daemon is the daemon's, and
  nothing in the engine called them. Use `call_tool_for` (now the trait's
  only tool-call method; its default serves no tools) and `call_exact_for`,
  which take the conversation id and the folder. A call that belongs to no
  chat is spelled `call_tool_no_chat` / `call_exact_no_chat`; both exist for
  tests only (the `testing` feature). Also changed for the same reason:
  `skills::commands::execute_plugin_command_with_tools` takes the chat it
  is run for (`skills::commands::CommandChat`: id, folder, memory binding
  and environment; a runtime's own is `Runtime::command_chat()`),
  `skills::commands::execute_plugin_command` takes the environment to
  spawn with, `runtime::continuation::restore_window` takes the memory
  binding, and `runtime::continuation::archive_store` is gone.

### Fixed

- **Anthropic: 504, 408 and Cloudflare's 520-524 are retried.** A request
  that got one of them failed at once (`not retried`), though like a 500 or
  529 they are transient: a live request was lost to a single 520. They now
  back off and retry under the same attempt cap and delays, in the chat and
  compaction paths alike, the trace records 504 and 52x as server errors,
  and a keepwarm ping that ends on a 408 backs off instead of stopping. The
  OpenAI path already retried them.
- **Extensions: the `on_message_complete` pages say what `has_tool_use: false`
  means.** It marks an assistant message that asked for no tools, not the end
  of a turn: steering or the Muse nudge can continue a turn after one, and a
  turn that stops after a tool round (a cancel, a turn budget, an error) ends
  on an event with `has_tool_use: true`. `protocol.md` also says an empty
  reply is not added to history. Documentation only.
- **`on_message_complete` fires for a reply that crosses a usage budget, and
  for a rejected `context_checkpoint` batch.** Both replies are kept in
  history, but the turn stopped (`max_cost_usd`, `max_context_tokens`) or
  asked the model again without the event, so an extension never saw that
  message end, text included. Each now gets exactly one event;
  `has_tool_use` says whether the message asked for tools (always `true`
  for the rejected batch). Nothing else about either path changes.
- **Context archives: a lookup that stops at a bad file names it.** When
  the newest file under an archive id is not a valid record and no older
  shelf has one, a fetch, a forget or an import now says `the newest file
  under this id is not its record: <shelf>/<id>.json: <error>` instead of
  the bare `invalid archive record`, so a stopped `synaps memory
  import-archives` names the file as well as the id and the project
  directory.
- **Extensions: the context archive format page says where a linked base
  works, and what an import changes.** A base that is a symbolic link works
  for the archive store only; the session journal and drafts still refuse
  it. An imported archive keeps its id and
  its `created_ms`, so the same content can be under two ids (each fetched
  by itself, both forgotten together), and a shelf is in the order of
  writing, not of `created_ms`. Also: which unread files a forget passes
  over, and that a lock file with a second name keeps its mode.
- **Context archives: a lock file with a second name keeps its mode, and
  `memory_forget` says what to do about a file it could not use.** A lock
  file open to group or others was closed to them even when it had a
  second name (a hard-link backup), which changed the backup's file too;
  such a file is now used as it is. And when a forget is "NOT COMPLETE",
  the tool said to call it again "once it can be read", which never comes
  true for a file that is not a valid record. It now names the project
  folder the file is in and says to remove or repair the file first.
- **Context archives: a base that links to a folder that is away is an
  error, not a project with no archives.** With the Synaps folder a link to
  a disk that was not mounted, a search answered nothing, a fetch "not
  found" and a resume "has no archive store", as for a project that never
  saved anything. Reading now fails with `the archive base is a link to a
  folder that is not there`. A base that does not exist is still no store.
- **Context archives: an import that finds its record already stored
  confirms it on disk.** A run cut by a power loss after a file was renamed
  into place and before its directory was synced left a record the next
  run answered "present" for, without the sync a forget does in the same
  case. A real run now syncs the shelf (or the project directory, for a
  legacy slot) before it answers that a record or its tombstone is already
  there. A dry run still touches nothing.
- **Context archives: an import refuses a `created_ms` that has not come,
  and dates the file after it has its name.** A record dated more than a
  day after this machine's clock is refused (`created_ms is more than a day
  after this machine's clock`): its file would have been the newest on its
  shelf in every search, for good. And the record's old time was put on the
  temporary file before the rename, where a sweep of stale temporary files
  by another writer could take it for a leftover. It is now set on the file
  once it is under its id, and synced. A write stopped between the two
  leaves the whole record with the time of the write.
- **Context archives: forget is not "complete" over a copy it failed to
  read.** When a forget read the other archive files of a project for the
  window's digest, any file it could not read was passed over in silence.
  That is right for a file the store never reads (a link, a FIFO, a file
  closed to its owner, one too large to be an archive). A read that failed
  for a passing reason (an I/O error, no descriptor or memory left) said
  nothing about the file, which could be a live copy. Such a file now
  counts as not reached: the forget answers "not complete" and names it.
- **Context archives: an imported tombstone is refused while its content is
  live under any other id.** A tombstone line whose own id held nothing was
  checked only where a save looks for its content (the two ids cut from the
  digest, and the legacy slots). The same content, live under another
  imported id, was not seen: the tombstone was stored and that copy was
  still fetched and searched. The import now reads every archive file of
  the project for the digest, as a forget does, and refuses the line with
  the id of the live copy; a dry run answers the same. If a file that may
  hold such a copy cannot be read, the import stops instead of guessing.
- **A turn that ends on an empty reply after tool calls now fires
  `on_message_complete`.** When the model had nothing to add after its tool
  results, the turn was marked complete without the event, so an extension
  that waits for `has_tool_use: false` to act "when the turn is done" never
  saw that turn end. It now gets one event with `message: ""`,
  `content_block_count: 0` and `has_tool_use: false`, built by the same code
  as every other one. A normal turn still gets exactly one such event.
- **Context archives: a forgotten archive stays forgotten whatever id it is
  stored under.** An archive brought in by `ArchiveStore::import` keeps the
  id it had, which is not one of the two ids a seal derives from the
  digest. Forgetting such an archive already left a tombstone under the
  digest's own id, so the same window is not sealed again (now tested for
  it); an imported tombstone is now written with that tombstone first, by
  the same step; and a forget now reads every archive file on the shelves
  for its digest, so forgetting the copy a chat sealed also forgets a copy
  of the same content under an imported id (it used to stay readable, and
  the forget said it was complete). A file under another id that names the
  content and is not a valid record makes the forget "not complete". The
  format page says so in "Tombstones". A forget is slower by one read of
  each archive file in the project.
- **Context archives: nothing is written that a read would refuse.** The
  store checked a projection it was handed for its digest and its chat, and
  not for what a read also checks: a note over 8,192 bytes, more than 4,096
  messages, a `source_index` that does not rise or is not below the count.
  Such a record was written, answered `Ok`, and was from then on an invalid
  file under a name taken for good. Now the bytes about to be written go
  through the reader's own check first; a record that would not be read
  back is refused with the name of the check and nothing is written. A seal
  of a chat's messages never produced such a record and is unchanged.
- **A resumed head's marker is read by one rule; a log line no longer names
  the wrong host.** Two small things:
  - A resumed chat's context head with `window` 0 in its marker was taken,
    archive link and all. It is refused now: the chat goes on at window 1
    without the link, and a warning says so. And "has the form of an
    archive id" is one function on the three paths that read such a marker:
    32 lowercase hex characters, which is what the store writes. Two of the
    paths took capitals too; a marker naming an id in capitals is now
    invalid there.
  - The two warnings about a chat's folder that is gone or cannot be looked
    at began "daemon:", and an unpark in a host that is not the daemon
    writes them too. They no longer name a host.
- **Extensions: `caller` is tested on the three paths that had no test.**
  A `tool.call` made from the deferred-tool lane, from a tool-backed
  `/plugin:command` and from the tool loop of a model an extension provides
  carried `caller`, but nothing checked it: a dropped argument on any of
  them would have passed every test. Each now has a test that the
  extension is told the calling chat's own author, the same on a later
  call, and a different one for a second chat
  (`tests/extension_lease_lifecycle.rs`,
  `tests/session_actor_plugin_command_caller.rs`,
  `runtime/openai/extension_route.rs`). Tests only.
- **Extensions: the contract says what `caller` can be relied on for.**
  `docs/extensions/protocol.md` and `contract.json` told extension authors
  "Do not grant access because a call carries a given `caller`". That was
  wrong: the host writes `caller` beside `input` and never from it, a model
  cannot set it, and no run is given another's, so it is exactly what an
  extension can go by. The pages now say that, and what is true instead:
  the values are not secret (models read them in forum posts), so an
  extension must never accept an author from tool input; a call with no
  `caller` (the host's own calls, an older host) must get no access that
  depends on who is calling; and `caller` identifies one life of a run.
  After a park and wake, a daemon reload or restart, or `--continue`, the
  same chat has a new `actor` and `group`; `session_id` is what stays the
  same for a chat, and a worker's call has none, so `group` ties a worker
  to its chat only within one life. No code changed; a new test in
  `tests/extensions_contract.rs` holds the two pages to these statements.
- **A directory that cannot be opened for its sync is logged.** A save into
  a directory that may be written but not opened for reading (mode `0300`,
  for example) succeeds without the directory being synced, for notes and
  for every private file. That was silent. Each such save now logs one
  warning with the directory and the error: after a power cut the name of a
  file newly created there may be missing. Nothing else changes: the save
  still answers as it did.
- **`synaps retention sweep --max-disk-bytes`: a budget that cannot be met
  deletes nothing.** A budget smaller than what the
  sweep may not delete (the sessions named chains point at, and saved notes
  when `--include-notes` is not given) can never be met. The sweep still
  deleted every other session, trace and log, oldest first, and only then
  answered "disk budget unmet". It now adds up what it may not delete
  before its first deletion and, when the budget is below that, stops
  there: no file is removed or rewritten (an age given with the same
  command is not applied either), and the error says how many bytes are
  protected. A budget that can be met is met as before.
- **Extensions: the context archive format page says what the store does.**
  `docs/extensions/context-archives.md` was wrong or silent in several
  places. It now states: a shelf is `s` and exactly six digits (`s000001` to
  `s999999` are written; no name with seven digits is a shelf), and the
  reference reader (`examples/extensions/context_archive_reader.py`) accepts
  exactly those; which shelf a new archive goes to, and what happens to a
  shelf name that is a file or a link; that content is not stored again
  only where the first copy can be seen, and that an id can be on two
  shelves; that a new id is the first or the last 32 characters of the
  digest; the names of the temporary files and when they are removed; that
  a file under a window's name that is not a valid record makes a forget
  "NOT COMPLETE" and is passed over by a seal and a lookup; the rules of
  the `lock` file; and that the base directory may be reached through a
  link while nothing below it may be one.
- **Context archives: a base directory reached through a link works.** The
  store refused any link on the way to its base, so with `~/.synaps-cli`
  (or a directory above it) a link to another disk, no context could be
  saved, read or forgotten. It also opened every directory from `/` down
  for reading, so a parent that can be passed through but not listed
  refused it too. The base path is now resolved once, when the store is
  opened, and the store lives in the real directory; a parent of an
  existing base need not be listable. Below the base nothing changed:
  `context-archives`, a project directory, a shelf or a file that is a link
  is still refused and never followed.
- **Context archives: a lock file with a second name, or read-only, no
  longer refuses every save.** The store wanted `lock` in a project's
  archive directory to have exactly one link and opened it read-write. A
  backup made with hard links (`cp -al`, rsync `--link-dest`) gives it a
  second name and a restore can leave it read-only; after either, nothing
  could be saved or forgotten in that project. The lock file is only ever
  locked, never written or read, so it is now used whenever it is a regular
  file of this user, whatever its link count and mode (a read-only one is
  opened for reading; the lock excludes all the same). Its mode is changed
  only to clear group and other bits. A lock file that is a link (never
  followed), not a regular file, another user's, or closed to its owner is
  still refused, and the error now gives its path, what is wrong with it
  and the fix (`rm` it: it holds no data).
- **Context archives: a fetch and a forget by id look past a file of that
  name that is not a record.** A lookup by id stopped at the newest shelf
  that had any file under the id. If that file was not a valid record (a
  damaged copy, a stray file, a link), the fetch failed, and so did
  `memory_forget` of that id, while the valid archive on an older shelf
  kept its text. A lookup now goes on to the older shelves: a fetch returns
  the valid archive, and a forget turns it into a tombstone and answers
  "NOT COMPLETE", naming the file it passed over. When no shelf has a valid
  record under the id, the error is the same as before. When the file
  passed over is a damaged tombstone of the same content, the older copy is
  not returned ("not found") and a forget still reaches it.
- **Context archives: the store checks a projection it is handed before it
  writes it.** The entry an import will use (`seal_projection`) took the
  projection's digest as given and wrote the record under the store's own
  chat whatever chat the projection named. A projection of another chat, or
  one with a digest that is not the digest of its content, was stored as a
  file no read accepts, under a name that was then taken for good; a digest
  that is not 64 ASCII characters panicked. All of these are now refused
  with an error before the lock is taken, and nothing is written. Nothing
  calls this entry with such a projection today; a normal save is unchanged.
- **Context archives: forget is not "complete" over a damaged copy.** A file
  under one of the window's own names that could be read but is not a valid
  record (a copy cut short, say) can still hold the window's text.
  Forgetting the window used to pass over such a file in silence and
  `memory_forget` answered a plain "Forgot". The file is now counted with
  the places that could not be read, as a legacy slot in that state already
  was: the answer says "NOT COMPLETE" and names the file. The file itself is
  left as it is. A valid record of another window under that name, and a
  damaged tombstone of this one, do not count.
- **Context archives: a forgotten window stays forgotten when a newer shelf
  has another file under its name.** A save looks for the window under its
  id on every shelf, newest first, and used to stop at the first shelf that
  had any file under that name. If that file was not the window (a damaged
  copy, a stray file, a link), the tombstone on an older shelf was not seen
  and the window was stored again, live, under its second id. A save now
  looks in the older shelves too: a tombstone there refuses the save, and a
  live copy there is returned instead of a second copy being written. The
  name counts as taken only when no shelf holds the window or its tombstone.

- **Notes: one rule for a directory that cannot be synced, and a lock file
  that cannot be opened is named.** The notes store tolerated `EINVAL` and
  `ENOTSUP` from a directory sync, and `write_atomic_private` also
  `PermissionDenied` (a directory that can be written but not opened for
  reading). Both now call `private_fs::sync_dir`, which tolerates all three,
  so such a directory no longer makes every save answer "written, not
  confirmed". A notes lock file that cannot be opened (a symlink, another
  owner) fails the save with "cannot open the notes lock file <path>"
  instead of the bare OS error; nothing is written, as before.
- **Notes: "written, not confirmed" names the note.** When the sync after a
  save or a forget failed, `memory_store` and `memory_forget` told the model
  to search, with nothing exact to search for. The error
  (`MemoryError::WrittenUnconfirmed`, now `{ id, cause }`) carries the
  note's id, and the tools say "fetch mem-… with memory_fetch to check". A
  record without an id (an extension's `memory.append`) and the end of an
  import run have none and keep the old text.
- **Notes: the end of an import syncs every file, and says which one
  failed.** `ImportRun::finish` stopped at the first file or directory
  whose sync failed, so the files after it were not synced, and the error
  did not say which file it was. It now tries every file and every
  directory and returns the first failure as before
  (`WrittenUnconfirmed`), with the path that failed.

- **Context rollover: "1 earlier archive not listed here".** The first
  message of a window whose list of archives was shortened to leave one out
  said "1 earlier archives"; it has its singular. A list that could not be
  shortened because its text was not found in the message, which would
  have gone unnoticed, now fails a debug build and is logged once in a
  release build. New test: a window sealed as several archives whose full
  list fails only the 1,024-token shrink check names fewer of them.
- **Context rollover: resume uses only archive ids from a session file,
  and a bounded number of them.** A resumed chat's first message lists the
  archives of its last window. Every string in that list was fetched as an
  archive, one whole file each, and written to the log when the fetch
  failed; the archive the marker names was logged as it was even when it
  was not an id. Only a string of 32 lowercase hex characters is now
  fetched or logged. At most 64 listed archives are looked up and the rest
  are logged as one count, and for a marker whose archive is not an id the
  log gives its length.
- **Context rollover: a resume whose archive lookup keeps failing is
  settled by the next rollover, and is looked up once per turn.** A resumed
  chat whose saved window names an archive that cannot be read (a damaged
  file, not a missing one) goes on at window 1 and looks again at the next
  turn. It looked twice at every turn start, and went on doing so after the
  chat had rolled over, with a warning each time. A committed rollover now
  settles the state, and the second lookup of a turn start, which repeated
  the first for the same store, is gone. `docs/extensions/hooks.md` now
  says that `(session_id, window)` is not unique across a resume (such a
  chat announces window 2 again, for other archives): key on `archive_id`.
- **Daemon: a restored chat's folder under a file is dropped as absent.**
  A saved folder whose path runs through something that is not a directory
  (a file where one of its parents was) cannot exist, but looking at it
  fails with "not a directory" and not with "not found", so the restore
  kept it. It is now dropped like an absent folder, with the warning. Only
  failures that can pass (permission, I/O, a mount that is away) keep the
  folder.
- **Daemon: a restored chat keeps a folder that cannot be looked at, and
  every dropped folder is logged.** A reload and the restore of a pinned
  session drop a chat's folder when it is gone; the chat then runs its
  tools and keeps its memory in the daemon's folder and project. "Gone" was
  `is_dir()` being false, which it is for any failure, so a folder on a
  mount that was away for a moment, or one the daemon had no permission to
  look at, moved the chat as well, with no log line. Both restores now use
  one rule: the folder is dropped only when its path does not exist or is
  not a directory, and kept on any other error. Each drop, and each folder
  kept although it could not be looked at, is a warning that names the
  folder and the chat.
- **Context rollover: a rollover that cannot be recorded writes no
  archives.** The size of the new window is estimated before the seal, when
  the archives it will name are not known. A window sealed as several
  archives has a longer first message than the estimate, and a rollover
  whose message was then not under the request budget failed after the
  seal: the window's archives stayed on disk with nothing naming them, and
  again at each later attempt. The budget is now held before the seal, on
  an upper bound of that message for any way the window can be cut, so such
  a rollover is refused with the history kept and nothing written. The
  refusal comes up to about 200 tokens below the budget, for a window that
  turns out to be one archive too. The check after the seal stays as a last
  line; it can still refuse only when the store returns a longer working
  note than it was given, and then says that the archives were written.
  `docs/specs/context-continuation.md` also says again how a window is cut
  (filled part by part from its start) and what a retry on a grown window
  writes.
- **Extensions: a handler that times out on an archive event is not sent
  the rest of that rollover's events.** A window sealed as `n` archives
  sends `n` `on_context_archived` events to each handler, one after the
  other. A handler that did not answer one within 5 s was sent the next all
  the same, so a slow extension had `n` requests in its input and was busy
  for `n` times its own time; calls to one extension are made one at a
  time, so every `before_tool_call` sent to it meanwhile timed out and the
  tool ran. A handler's sequence now ends at its first timeout (logged
  once, with the number of events not sent); other handlers still get every
  event, undelayed. An extension that needs every archive must be able to
  catch up by listing the store (`docs/extensions/hooks.md`). Not changed:
  a `before_tool_call` that times out still lets the tool run.

- **Docs: `docs/extensions/session-id.md` no longer describes a worker on
  a model an extension provides.** No such worker can exist; the page now
  says why (a worker's model is an authorized `provider/model` id). The
  folder tests of hook events and extension tool calls
  (`session_actor_hook_cwd`) now check in every case that the extension
  heard from no session but the test's own.
- **Extension models: stop ends a tool call in their tool loop.** On a
  `plugin:provider:model` model the loop that runs the model's tool calls
  did not watch the turn's cancel, so after stop the turn waited for the
  running command to finish (now up to the configured limits, not 30 s).
  The loop is now raced against the cancel the way the ordinary tool loop
  races each call: stop drops the running call and the turn ends as
  cancelled at once (trace and audit record it as cancelled). The loop's
  own rounds are not part of the chat's history, so nothing is added there.
- **Memory: a chat whose folder has no project gets no memory lease.** Such
  a chat (no folder, or a folder that cannot be resolved) was granted
  leases under the one id `project-unresolved`, so two of them sent a
  memory extension the same project id for capture and recall, and one
  could be handed what the other captured. Now no id is invented: memory
  is off for that chat. `/memory` answers that it is unavailable, the
  default mode and a restored `/memory` choice log one warning, and the
  turn runs without recall. A chat woken from park after its folder was
  deleted wakes without that folder (in the daemon's folder and its
  project), as a daemon reload and a pinned restore already did; a folder
  that exists but cannot be checked right now is kept.
- **Notes: a save made while a notes file is rewritten is no longer lost.**
  `synaps retention sweep` and `synaps retention forget memory` rewrite
  `memory/<ns>.jsonl` and rename the new file over the old one. A note saved
  between their read and their rename went into the file that was replaced,
  after the save had reported success. Every save and every rewrite now
  holds a lock on `memory/<ns>.jsonl.lock` (an empty file beside the notes
  file, never removed; it is not a notes file and is not listed, counted,
  swept or exported). A save waits up to 5 seconds for it, then fails and
  writes nothing; a sweep or forget that cannot get it fails and rewrites
  nothing. The lock also stops a line from landing on another writer's torn
  line. A version older than this one does not take the lock: do not run a
  sweep from one version while another version saves notes.
- **Notes: a forgotten note stays forgotten across sweep, eviction and
  forget.** A rewrite of `memory/<ns>.jsonl` used to write the kept notes
  only, so after `synaps retention sweep` had dropped a forgotten note its
  tombstone line was gone too, and an import of an export that still held
  the note stored it again. Every rewrite now keeps every tombstone line
  (about 70 bytes each), including when the disk budget evicts notes. A
  sweep that finds only live notes and tombstones leaves the file alone.
- **Notes: `synaps retention sweep` and `retention forget memory` read a
  notes file that has a line which is not UTF-8.** A save cut off inside a
  multi-byte character leaves such a line in `memory/<ns>.jsonl` for good,
  and the sweep, the eviction under a disk budget and `retention forget
  memory` then failed on the whole file, on every run. They now read the
  file line by line and treat that line as any line that does not parse:
  the sweep and the eviction drop it when they rewrite (the sweep counts
  it in `memory_records_dropped`), and `retention forget memory` writes it
  back unchanged.
- **Notes: every save syncs the `memory/` directory, and a rewritten file's
  rename is synced.** A save synced the directory only when it found no
  file or an empty one, which does not say the file's name is on disk
  (another save may have just created it, or a sweep just renamed a new
  file over it). Every save now syncs the directory, and the folder a new
  `memory/` was made in. Files replaced by write-then-rename (notes after
  a sweep, the quota keeper's state, the session list cache, the MCP
  descriptor cache, captured trace bundles) sync their directory after the
  rename; a file system that refuses to sync a directory is tolerated
  there. A save costs one directory sync more than before.
- **Extensions: `memory.query` ends on a read error that will not go
  away.** It skipped every read error, and a lasting one comes back on
  every read, so the query never returned. It now skips only a line that
  is not UTF-8 and returns any other read error.
- **Notes: `memory_store` and `memory_forget` say when a note was written but
  not confirmed on disk.** If the sync after the write failed, the tool
  reported a plain error although the note (or the forget) was already in
  the file; a retry then made a second note, or answered "not found". The
  tools now say that it was written and tell the model to search before
  saving again. An extension's `memory.append` gets the same distinct
  message ("written, but not confirmed on disk").
- **`synaps retention forget memory <ns>:<id>` takes any record id.** It
  refused an id that did not start with `mem-`, so a note that was imported
  with another kind of id could not be forgotten from the command line. It
  now takes any id of 1 to 128 bytes without whitespace or control
  characters, and still matches it exactly.
- **Notes: a line with `"tags": null` is read as a note with no tags.** The
  plain-file store skipped such a line.
- **Notes: a saved note is on disk before `memory_store` says it is saved.**
  A note was written to
  `memory/project-<key>.jsonl` but not synced, so a crash or a power cut
  straight after the tool reported success could lose it. A save now syncs
  the file before it returns, and the `memory/` directory too when the file
  is new; so does the line `memory_forget` appends, and an extension's
  `memory.append`. A save costs one file sync more than before. The file
  format is unchanged, and older versions read the files as before.
- **A chat switched to an extension-provided model sends that extension no
  keep-warm request, and needs no Anthropic credential.** The check for "is
  this model Anthropic's" asked only for a route, and every model id
  without a `/` routes to Anthropic; `plugin:provider:model` has none. So a
  chat with a keep-warm period on a Claude model that was switched with
  `/model` to an extension's model kept its period, and each keep-warm
  probe (documented as sending nothing) and each ping was a full request to
  that extension, with the chat's tool list, for no chat: a tool call in the
  answer ran in the daemon's folder. The period now ends at its next check
  ("model … is not on the native Anthropic transport") and nothing is sent.
  The same check made every turn on an extension's model refresh the
  Anthropic credential first, at turn start and before each round: with a
  credential broker that has no Anthropic account, or an OAuth login that
  could not be refreshed, the turn failed although the extension needs no
  Anthropic token. It is no longer asked for. Usage: an extension's model
  now runs under the turn's usage meter like every other non-Anthropic
  model, but its transport reports no usage event, so, as before, its
  rounds are not counted against the turn's token and cost budgets.
- **Daemon: two writes of one file in one tool round no longer run at
  once when one names it by a relative path.** `write` and `edit` calls of
  one round that target the same file run one after the other, in the
  model's order. Which file a relative path names was worked out in the
  folder the process runs in, so in a daemon chat `notes.md` and
  `/the/chat/notes.md` counted as two files and could be written at the
  same time. It is now worked out in the chat's folder, the way the write
  itself is. Without the daemon nothing changes. `Tool` gains
  `concurrency_key_in(input, cwd)`, which the scheduler calls; its default
  is the existing `concurrency_key(input)`, so a tool that does not
  implement it behaves as before.
- **Compaction on an extension-provided model runs no tools.** With
  `compaction_model` set to a non-streaming model an extension provides, a
  summary answer that contained a tool call had that call run, although a
  compaction request offers the model no tools: for no chat, in the process
  folder with the process environment (under the daemon, the daemon's).
  Every built-in tool (`bash`, `write`, …) and every loaded extension and
  MCP tool could be called that way, and the model was then asked again, up
  to eight times. A request that offers no
  tools now gets one provider call; the text of the answer is the summary
  and a tool call in it is ignored. Compaction on such a model whose answer
  is text only, and every chat turn, are unchanged. With or without the
  daemon.
- **Daemon: a plugin's shell slash command gets the chat's environment,
  and a tool-backed one the chat's memory binding.** A plugin slash command
  backed by a shell command (`"command": …` in the plugin manifest) was
  spawned with the daemon's whole environment, whichever chat it was typed
  in: the daemon's `PATH`, `HOME` and virtualenv, and any variable the
  client had stripped as a secret, if the daemon's own environment had it.
  It is now spawned with the session's environment, the one the chat's
  `bash` gets. It still runs from the plugin's own folder. A slash command
  backed by an extension tool is handed the chat's memory binding instead of
  working one out from the daemon's folder; nothing a user sees changes
  there. Without the daemon the environment and the folder were already the
  chat's.
- **Daemon: commands run by an extension-provided model get the chat's
  environment, and its tools everything else a chat's tools get.** A model
  served by an extension (`plugin:provider:model`) runs its tool calls in a
  loop of its own, and that loop built its tool context by hand, with the
  chat's folder and project but nothing else of the chat. In a daemon-hosted
  chat `bash` there ran in the chat's folder with the daemon's whole
  environment: the daemon's `PATH`, `HOME` and virtualenv, and any variable
  the client had stripped as a secret, if the daemon's own environment had
  it. That loop now makes each call's context from the one the turn's other
  tool calls are made from, so the two cannot differ again. For a chat on
  such a model this means: commands get the session's environment and the
  stripped-secret notice; the `shell_*` tools have the chat's shell
  sessions (they answered "Shell sessions not available"); an extension's
  Confirm prompts the user and "Allow all" is remembered (it was refused:
  "no interactive prompt is available"); `context_checkpoint` acts on the
  chat; and output and time limits are the
  configured `max_tool_output`, `bash_timeout`, `bash_max_timeout` and
  `subagent_timeout`, not 30,000 bytes and 30 / 300 / 300 seconds. The
  `subagent*` tools are handed the chat's delegation policy, worker
  registry and event queue, and deferred MCP and extension tools the
  session's leases; without them they answered "delegation policy
  unavailable" and started nothing. Still not there: `activate_tools` and
  `search_tools`, because the tool list of one provider round is fixed.
  Without the daemon the environment was already the same; the rest
  changes there too. Engine API: `tools::TurnToolContext`;
  `ToolCapabilities` is `Clone + Default`.
- **Daemon: a chat's `context_checkpoint` reaches that chat, and no chat takes
  a tool away from another.** Every chat on a daemon shares one tool registry,
  and three things that belong to one chat were kept in it. A chat with
  context management on registered `context_checkpoint`, bound to its own
  rollover state, at the start of every turn, replacing the last chat's: with
  two such chats mid-turn, the phase and note one reported (the note is its
  unfinished work, up to 8,192 bytes) were written into the other's state, the
  reporter was answered "recorded", and its own state got nothing. A chat with
  context management off removed the tool from the registry, so a chat that
  had it got "Unknown tool" mid-turn. Now the registry holds one
  `context_checkpoint`, which writes to the state of the chat that called it,
  and a chat with no use for a tool is not offered it; the registry is never
  changed for one chat. Also gone with this: every such turn start advanced
  the shared catalog generation, which made every other chat rebuild its tool
  set mid-turn. A chat still sees exactly the tools it saw when it was alone
  on a host, with two differences. `synaps tools export` and `docs/tools.json`
  list `context_checkpoint`. `disabled_tools = context_checkpoint` is now
  obeyed; it was undone at every turn start. Engine API: `ToolCapabilities`
  has a `continuation` field (the calling chat's rollover state),
  `ContextCheckpointTool` holds no state, `SessionToolSet::withholding`
  records what a session is not offered, and `Runtime::offered_tools_schema`
  is the registry's schema as one chat is offered it.
- **Daemon: an extension tool run by a plugin slash command is told the
  chat.** A tool-backed `/plugin:command` typed in a daemon-hosted chat sent
  its `tool.call` with `session_id: null` and the daemon's folder as `cwd`.
  It now carries the chat's id and the chat's folder, like a tool call in a
  turn.
- **Daemon: a chat resumed in the same project keeps its context-window
  count.** With context management on, a
  daemon-hosted chat that was resumed (`--continue`, a daemon reload or
  restart, waking a parked chat) checked for its last archived window in the
  project of the daemon's folder instead of its own. The archive is not
  there, so the chat silently started counting windows from 1 again and
  reported no archive. The check now uses the project of the folder the chat
  is resumed in. That is where its rollover wrote the archive when the chat
  comes back in the project it rolled over in: a daemon reload or restart,
  waking a parked chat, `--continue` from a folder of that project. A chat
  continued with `--continue` from a folder of another project takes that
  folder's project, where the archive is not: it still starts counting
  windows from 1, reports no archive, and cannot fetch its earlier windows
  from there. No file moves; in-process hosts are unchanged.
- **A resumed chat that does not find its archive says so, and a lookup that
  merely failed is made again.** A chat whose saved window names an archive
  that is not found used to go on at window 1 without a word. The log now
  has a warning that names the archive and the project whose store was
  searched, and tells the three causes apart: the chat has no project, the
  project has no archive store, the store does not hold the archive. Only
  those settle it. A lookup that fails for another reason (the store is
  busy, something in it cannot be read) used to count as "no archive" for
  good; it now leaves the question open, is logged, and is asked again at
  the next request. For a window that was sealed as several archives, every
  archive the saved window lists is looked up in the background and the log
  names each one that cannot be read; this never delays or fails the resume.
- **Daemon: a chat whose folder was deleted survives `synaps daemon reload`
  with a project.** The reload restored the chat on the deleted path, where
  no project can be found: memory tools answered "host project scope
  unavailable" and the next rollover could not save its archive. It now
  runs in the daemon's folder, as a pinned chat restored after its folder
  was deleted already did.
- **Daemon: memory tools called by an extension-provided model act on the
  chat's project.** A model served by an extension (`plugin:provider:model`)
  runs its tool calls in a loop of its own, and that loop gave the memory
  tools no project. They fell back to the project of the process folder, so
  in a daemon-hosted chat `memory_store`, `memory_search`, `memory_fetch` and
  `memory_forget` read, wrote and forgot notes in the daemon's project. They
  now use the chat's project, as tool calls in any other turn do. A memory
  tool run with no project at all now refuses instead of guessing one.
- **Daemon: tools called by an extension-provided model run in the chat's
  folder.** A model served by an extension (`plugin:provider:model`) runs its
  tool calls in a loop of its own, and that loop did not know the chat. In a
  daemon-hosted chat its tools resolved relative paths and started commands
  in the daemon's folder, and the `before_tool_call` / `after_tool_call`
  events and `tool.call` requests they caused carried `session_id: null` and
  the daemon's folder as `cwd`. They now run in the chat's folder and name
  the chat and its folder, and a `memory_forget` there is announced with
  `on_memory_forgotten`. Without the daemon the folders were already the
  same; there only `session_id` changes, from `null` to the chat's id.

- **Keep-warm now covers a response that streams past the cache TTL**
  (`cache_keepwarm_tools`). The TTL runs from the start of a request, and
  the keep-warm for long rounds only started once the tools did. A worker
  that thought for more than five minutes before a tool call had lost its
  5m cache before the tool ran, and the next request rewrote the whole
  prefix at 1.25×: four such requests in one night's logs rewrote 674k
  tokens, with nothing in the cache diagnostics to show for it (tools,
  system and messages were unchanged). The round's keep-warm now starts
  when its request is sent and pings while the response streams, on the
  same schedule, guards and booking as while tools run. A long final
  answer is pinged too (when a ping falls due nothing says it is the last
  word; the prefix would otherwise be dead for a resume or the next
  message), and nothing is sent once it ends. Nothing changes on a 1h TTL
  short of a 55-minute response.
- **Windows: the `grep`, `find` and `ls` tools work.** They ran the bare
  program names: a stock Windows has no `grep` or `ls` ("program not
  found"), and `find` resolved to `System32\find.exe`, an unrelated string
  search, so the find tool reported "No files found" for files that exist.
  `grep` and `find` now need no program (they search in-process, see
  Changed). `ls` runs a GNU build: from a `PATH` directory outside the
  Windows directory, else from Git for Windows' `usr\bin` (found next to
  `git.exe` on `PATH` or in the standard install folders). Without one, the
  call says to install Git for Windows or use the `powershell` tool. Git's
  tools are MSYS programs, which expand wildcards in their own arguments
  when started from a non-MSYS process, so `ls` runs with `noglob` added to
  `MSYS`. Linux and macOS are unchanged.
- **Windows: the `powershell` tool can run scripts.** A stock Windows
  client has the `Restricted` execution policy, so `.\test.ps1` failed with
  "running scripts is disabled on this system" and the model had to retry
  with `powershell -ExecutionPolicy Bypass -File …`. The tool now starts
  PowerShell with `-ExecutionPolicy Bypass` (process scope, inherited by the
  PowerShells a command starts; a Group Policy setting still wins). Its
  description says which PowerShell runs (7 when installed, else 5.1), not
  to start another one inside it, and to call scripts directly; on a
  machine without PowerShell 7 the model had first tried `pwsh`.
- **Windows: grep and find cards show short paths.** Card rows kept full
  `C:\Users\…\project\./src\file` paths, and grep rows were not
  highlighted (the row was split at the drive colon). Paths under the
  session folder now show relative to it and paths under the user profile
  as `~\…`, matched case-insensitively with either separator, as on Linux.
  On every platform, the `./` a tool given the path `.` leaves after the
  session folder is dropped (`src/main.rs`, not `./src/main.rs`). Display
  only: the tool result is unchanged.
- **A one-shot `subagent` result keeps its responses apart.** Text from
  each of the worker's responses was joined with nothing between them, so
  the result (what the parent model reads, and the subagent card) ran
  sentences together: "…read them all.Found 2 files…". Each response now
  starts a new paragraph, as `subagent_start` workers already did.
- **`subagent` and `subagent_start` no longer offer `role` and
  `write_policy`.** Both tools advertised a worker role and a write policy
  (`read_only`, `isolated_worktree`, or `non_overlapping_paths` with
  scopes), but neither was ever read or enforced: every worker was
  dispatched as an implementer, and a worker asked to be `read_only` could
  still write files and run any command. Both parameters are gone from the
  two schemas, about 1 KB off every request that lists the tools. A call
  that still sends them runs as before: they are ignored, not refused. A
  real read-only mode would have to restrict `bash` as well as the file
  tools; that is tracked separately.
- **`search_tools` matches keywords, not one literal string.** The whole
  query had to appear verbatim in a tool's id, summary or tags: over six
  weeks of sessions 30% of searches came back empty, every multi-word one
  among them ("web fetch", "subagent start", "shell session"), and the
  model then searched again, fell back to bash or guessed ids such as
  `ext.web-tools:fetch`. The query is now split into keywords at spaces
  and at `_`, `-`, `:` and `.`, so `web fetch`, `web_fetch` and `web-fetch`
  find the same tools, in any order. Results are ranked: an exact id or
  name first, then tools containing the whole query (everything that
  matched before still matches, ahead of the rest), then the most keywords
  matched, id hits above summary hits. In a query of several words,
  one-letter and filler words (`a`, `the`, `for`, `tool`, …) are not
  keywords, so "read a file" doesn't match every tool with an `a` in its
  summary. An empty result says to try one
  shorter keyword and not to guess ids, and `activate_tools` given an
  unknown id says it needs an exact id from `search_tools`.
- **Anthropic streams that send only keep-alive pings are retried.** A
  stream that stayed connected but sent only pings waited indefinitely
  (each ping reset the 90 s idle timer). It is now retried when no first
  event arrives in 3 minutes, or no progress for 10 minutes.
- **An unknown `/command` is never sent to the model.** Typed while a turn
  was running, a `/name` the TUI didn't know (any plugin command in an
  attached TUI) went to the model as steering text, arguments and all, so
  `/nosuch secret-value` landed in the conversation and the session file.
  `synaps attach` sent such lines idle too. Now nothing is sent: the TUI
  says so (try it again when the turn ends), and `synaps attach` answers
  "unknown command". To send text that starts with `/`, start it with
  `//`: `//etc/hosts is wrong` sends `/etc/hosts is wrong`, idle or
  mid-turn, in the TUI and in `synaps attach`.
- **`--help` and `--version` never start a daemon.** `synaps attach --help`
  (or `-h`, `--attach --help`, `-V`) started a daemon and left it running
  before printing help. Those flags now go straight to the help and
  version output.
- **An MCP tool that answers `isError: true` is a tool error, not a broken
  server.** The model saw "MCP transport failure for server '<name>'" for an
  ordinary refusal and retried or gave up on the server; it now sees "MCP
  tool error from server '<name>': …". Real transport failures read as
  before, and neither revokes the tool's activation.
- **A history image that can't be sent is omitted with a note.** One image
  that could not be fitted within the image limits (say a 2048×2048 opaque
  PNG near the byte cap) failed every later request of the chat. It is now
  replaced by a one-line note asking for a smaller PNG or JPEG; a new
  attachment of your own is still refused so it can be fixed and resent.
  Opaque PNGs are re-encoded as RGB, and a PNG still over the cap is sent
  as JPEG.
- **`bash` says when it stopped a command.** Output past the 256 KiB
  tool buffer kills the command, but the result only ended
  `[output truncated at N]`, which reads like a display cut of a command
  that finished. It now says the command was stopped at that limit before
  it finished and its exit status is unknown, and to redirect large output
  to a file; the streamed output ends with the same notice and never shows
  bytes past the cap. A timeout returned only `Command timed out after Ns`
  and lost everything the command had printed; the error now says it was
  stopped, notes when `bash_max_timeout` cut a timeout the model asked
  for, and keeps the output from before the timeout (redacted, at most the
  last 256 KiB). Caps, timeouts and kills are unchanged (the process group
  on Unix, only the shell process on Windows); the same messages apply to
  the Windows `powershell` tool.

### Internal

- Benchmarks: memory scaling to 1000 sessions (#375) and the
  Terminal-Bench 4.1 pass with Opus 5.5, with its harness, per-task data
  and failure analysis (#381, #382).
- CI: the Axel helper's two jobs are gone with its crate; the test job runs
  the file archive store's two ignored heavy tests, and the macOS and
  Windows jobs run the in-process grep/find tests. The dirty-HOME suite
  keeps a removed `memory.backend = axel` line, so every test runs under
  its warning. (#403, #404, #405)
- A flaky owned-session test waits for the ended actor to be gone, not
  only its lock. (#391)

## [0.11.1] — 2026-10-31

Synaps runs on Windows now, with prebuilt x64 binaries and a PowerShell
installer. Long sessions cost less: the prompt cache lasts an hour on a
Claude subscription, big tool output stays out of every later request,
re-reads of unchanged files are deduplicated, keep-warm covers long tool
calls, and request bodies go out gzip-compressed. Subagent workers roll
their context over instead of filling the window, follow more of the
session's config, and run in the session's folder. This release also adds
`multi_edit` and smoother streaming in the TUI.

Read the Upgrade notes first: several defaults changed, workers no longer
get tools listed in `disabled_tools`, and the bash tool no longer answers
password prompts other than sudo's. Full notes:
[docs/upgrading/0.11.md](docs/upgrading/0.11.md#upgrading-from-0110-to-0111).

### Upgrade notes

- **Reload the daemon after installing:** `synaps daemon reload`, then
  restart attached TUIs. A reload stops running subagents (they can be
  resumed), so let them finish first. Daemon protocol (v3) and extension
  protocol (1) are unchanged.
- **`cache_ttl` defaults to `auto`:** 1h on a Claude subscription login,
  5m on an API key. `cache_ttl = 5m` keeps the old behaviour.
- **New defaults, each with an off switch:** worker context rollover
  (`subagent_context_management = off`), output spill
  (`tool_output_spill_bytes = 0`), read dedupe (`read_dedupe = off`),
  keep-warm during tool calls (`cache_keepwarm_tools = off`), extension
  output transforms in workers (`subagent_transform_hooks = off`),
  `multi_edit` (`disabled_tools = multi_edit`), request compression
  (`request_compression = off`) and smooth streaming
  (`tui_smooth_streaming = off`).
- **Workers think at `subagent_thinking` (default `xhigh`)**, independent
  of the foreground `thinking`. Lower it, or pass `thinking` per call, for
  cheaper workers.
- **`disabled_tools` now applies to workers too.** A worker that relied
  on a disabled tool (say `bash` under a no-shell profile) gets "Unknown
  tool" for it.
- **The bash tool answers only sudo's password prompt** (Linux, through an
  askpass helper; macOS fails closed with `sudo -n`). The command's stdin is
  empty, and prompts from `mysql -p`, `psql` and the like are no longer
  answered.
- **Crate users:** `synaps-engine` has a few public API changes:
  `Runtime::cache_ttl()` returns `CacheTtlSetting`,
  `daemon::listener::bind` returns a platform `Listener`,
  `daemon::reload::adopt_from_env` takes `&DaemonPaths` and returns
  `Adopted`, and some public structs gained fields, which breaks struct
  literals. Pin `=0.11.0` until you've updated.

### Added

- **Windows 10/11 (x64).** The daemon runs natively on a named pipe with an
  owner-only DACL, and a client refuses a pipe served by another user's
  process (the Windows analogue of the `0600` socket). The detached daemon
  gets a hidden console and its own process group, so tool calls don't
  flash windows and closing the terminal doesn't stop it. `daemon reload`
  hands the daemon lock straight to the new image (Windows has no
  `execv`), and `daemon stop --force` falls back to `taskkill /T /F`.
  Session event pipes (`synaps send`) get the same owner-only DACL and
  remote refusal, and `synaps send` refuses a pipe served by another user.
  Releases ship `synaps-x86_64-pc-windows-msvc.zip` and a PowerShell
  installer (`synaps-installer.ps1`). The `powershell` tool is built in;
  the `bash` tool uses Git Bash or WSL's `bash.exe` when it finds one.
  TUI fixes for the Windows console: pasted text and characters not on the
  keyboard layout no longer vanish, AltGr characters (`@ { \ €` on German
  and similar layouts) type instead of firing shortcuts, and `plugins.json`
  and `trust.json` save (a read-only handle can't be flushed there, os
  error 5). Known issue: the `grep`, `find` and `ls` tools still run the
  Unix programs, which a stock Windows install lacks (and `find` can
  resolve to Windows' own `find.exe`); the default Windows prompt steers
  the agent to `powershell`. (#277, #326, #328, by JR and Haseeb)
- **`multi_edit` tool** (#268, by JR; review fixes in this PR): anchored
  edits to up to 16 files in one call, all or nothing. Every edit is checked
  against in-memory copies first and nothing is written if any fails; files
  are then published through verified directory handles, with best-effort
  rollback. Ops `replace`, `insert_before`, `insert_after`, `append`,
  `append_jsonl`; anchors `exact`, `line_prefix` or `line_regex`; each must
  match once unless `occurrence` picks one; `unless_present` makes re-runs
  no-ops; opt-in clock/mtime placeholders. On by default, in the
  progressive-disclosure core next to `edit`, and on workers;
  `disabled_tools = multi_edit` removes it everywhere. Final behaviour:
  - `insert_before`/`insert_after` text that ends in a newline is whole
    lines in every anchor mode: it lands before the anchor's line or after
    it, never glued into it (`insert_after "line one"` + `"line 1.5\n"` used
    to give `line oneline 1.5`). Other text goes right at the match.
  - `append` adds a missing final newline first, like `append_jsonl`.
  - A CRLF file stays CRLF: `\n` in `text`, an `exact` anchor and
    `unless_present` means `\r\n` there, and so does every newline an edit
    adds. LF files are written as given.
  - The description states every hard limit (64 edits, 16 files, 16 MiB
    per file, 64 MiB total, 1 MiB per field, UTF-8). Description and schema
    were tightened from 747 to 671 tokens per request (Opus 5.5,
    `count_tokens`).
  - A `before_tool_call` hook filtered to `edit` or `write` also runs for
    `multi_edit`, so existing write guards still block or confirm it.
  - Read dedupe treats it like `edit`/`write` (a "no need to re-read" note;
    a later read is compared against the new content). Its result is never
    spilled. See [docs/multi-edit.md](docs/multi-edit.md).
- **Smooth response start in the TUI.** Sending a message no longer shows
  `◇ thinking` for a moment, then nothing, then a block of text at once.
  The live `◇ thinking` header (with its timer, counting from the send)
  now stays from the send until the first thinking or agent text. It is no
  longer dropped when the provider response starts. It turns into the
  thought in place, or gives way to the agent text in the same frame.
  When a provider flushes a burst of text at once (summarized thinking
  holds the answer back until its summary is written, then sends a
  kilobyte in one instant), the TUI reveals it over a few frames. The pace
  is about normal streaming speed, faster the more is queued. A 1 KB burst
  takes ~0.4 s, and nothing waits more than 0.5 s. Thinking that arrives
  with the answer reads in first. Turn end, abort, tool calls, any other
  session event, scroll/Ctrl+O/Esc/click input, a session switch and
  turning the setting off show everything queued at once, so the
  transcript is never truncated or reordered. Settings → Appearance →
  "Smooth streaming" (`tui_smooth_streaming`, default on; off = text paints
  as it arrives, as before).
- **`thinking_display = summarized | omitted`.** Sets the foreground
  session's Anthropic `thinking.display`. `summarized` (default) is the
  behaviour so far. `omitted` streams no thinking text. The reply starts
  sooner and evenly (measured on Opus 5.5: first text 1.8–2.1 s vs
  2.9–4.8 s at `high`, 7.9–9.0 s vs 11–12 s at `xhigh`), and the TUI shows
  a timed `◇ thinking` header that seals to `◇ thought for 8s`. Thinking
  effort is unchanged. Each thinking block's signature still carries the
  full reasoning and goes back with the history unchanged. Switching keeps
  the prompt cache (measured: the cached prefix read in full across
  summarized ↔ omitted). Applies to new sessions. Workers, keep-warm pings
  of worker rounds and compaction always send `summarized`: a worker's
  thinking summaries are its record in `/watch` and its archived
  transcripts. Settings → Model → "Thinking display".

- **Tool output virtualisation.** A big tool result no longer rides every
  later request in full. When a text result of `bash`, `grep`, `find`,
  `ls`, the shell and subagent tools, or an MCP/extension/plugin tool is
  bigger than `tool_output_spill_bytes` (default 12288; `0` = off, history
  exactly as before), the whole output goes to a private spill file
  (`<base>/spill/<session>/<tool_use_id>.txt`, 0700/0600, 16 MiB per file)
  and history gets a deterministic preview: the first
  `tool_output_spill_head_bytes` (4096) and last
  `tool_output_spill_tail_bytes` (3072), cut at line boundaries, and a note
  with the path and the exact `read` offset/limit of the omitted lines. The
  old cut at `max_tool_output` kept only the head, so the tail, where errors
  usually are, was lost; nothing is lost now. A `read` of a big file without
  a `limit` is not copied: its preview points back at the file. Images and
  documents are untouched. Spill dirs are removed with their session by
  `synaps retention` and swept after 7 idle days at startup. Request traces
  mark virtualised calls (`virtualised: true`; `result_bytes` minus
  `preview_bytes` is what stayed out of history). Three new /settings rows.
- **Read dedupe.** Reading a file again no longer adds a second full copy to
  history when the first copy is still there. If a `read` of the same
  file, `offset` and `limit` would add exactly the same text (after
  virtualisation) as an earlier `read` that is still in the conversation,
  history gets a one-line stub naming that earlier call instead. If the
  file changed, the earlier result is gone (rollover, compaction, a new
  session), or the result is an image, document, error or cancellation,
  the full result comes back. The stub never changes once written, so
  caching is unaffected, and it says to read again if the earlier result
  is gone. When a context rollover (foreground or worker) keeps a stub
  but drops the read it names, the stub is rewritten to a fixed "read the
  file again if you need it" line. Successful `write` and `edit` results
  now say there is no need to re-read the file to check it. Request
  traces mark stubbed calls (`deduped: true`, `deduped_bytes`). Works the
  same in workers. `read_dedupe` (default on; `off` = tool results exactly
  as before), with a /settings row.
- **Subagent workers run the host's output transforms.** An extension's
  `after_tool_call` `replace` (compression, redaction; needs
  `tools.transform_output`) now sees a subagent worker's tool results,
  not only the main session's. Before, every worker ran with an empty hook
  bus, so a transform like crush never saw the tool results that workers
  produce, about 88% of all tool-result tokens in crush 2's measurements.
  It's the only hook a worker runs: no `before_tool_call` (no confirm
  prompt, block or input rewrite in a worker), no observe-only
  `after_tool_call`, no message or session hooks. Everything else is the
  main session's: chain order, the permission gate, the 5 s timeout, the
  1 MiB clamp, pass-through on a failed or timed-out handler, and the
  order hook, then virtualisation, then read dedupe. Workers see the
  host's live handler list, so a reload applies from their next tool
  call; they never start or restart an extension process (while one has
  crashed or a deferred one hasn't started, their output passes through
  until the main session's next call starts it). The extension sees
  `session_id: null`. Covers the legacy
  `SYNAPS_SUBAGENT_FRESH_RUNTIME=1` path too. `subagent_transform_hooks`
  (default on; `off` = no hooks in workers, as before), with a /settings
  row. [docs/extensions/hooks.md](docs/extensions/hooks.md#subagent-workers)
- **`synaps daemon rename <ID|NAME> <NEW_NAME>`** (or `--clear`) names a
  daemon session from any shell without attaching, so a tool can name a
  session it only observes. Same rules as `/saveas`; attached clients see the
  name at once. A parked session is renamed on disk without being woken. It
  never replaces a name unless `--force`, never moves a session to the top of
  `--continue` or `/sessions`, and two sessions can't take one name at once.
  [docs/daemon-mode.md](docs/daemon-mode.md#renaming-a-session-daemon-rename)
- **`api-log.jsonl` joins sessions and the request trace.** Each record
  carries `session_id`, the persisted conversation id that
  `synaps daemon sessions` shows, and `runtime_session_id`, `turn_id` and
  `trace_request_id`, the ids in `request-trace.jsonl` (the runtime id is
  now `session-<pid>-<ms>-<seq>`, unique per process). Subagent records
  add `worker_agent`, `worker_handle` (`sa_N`), `parent_session_id` and
  `parent_runtime_session_id` (`worker` stays); and
  every record with usage has an estimated `cost_usd` from the shared
  pricing table, 5m and 1h cache writes at their own rates. All additive.
- `telemetry_log_generations = N` keeps `N` rotated generations
  (`.1`..`.N`, 50 MB each) of `api-log.jsonl` and `request-trace.jsonl`.
  Default 1, as before. Lowering it deletes the extra generations at the
  next rotation. Rotation is now locked (`<log>.lock`), so two daemon
  sessions can no longer rotate the same log twice and lose a generation.
- **Keep-warm for long tool calls** (`cache_keepwarm_tools`, default on;
  /settings row next to the other keep-warm rows). A tool round that runs
  past the cache TTL (a worker's `cargo build`, a test sweep, a `sleep;
  poll` loop: workers are pinned to 5m and their default bash limit is
  300 s) used to make the next request rewrite the whole prompt prefix at
  1.25×: 658k tokens from two such rounds in one day of logs. Now, 4.5 min
  into a round on 5m (55 min on 1h), the session re-sends that round's own
  request capped to a minimal reply, so the cache stays live and the next
  request reads it. Pings repeat while the tools run and stop when they
  return (a ping already in flight finishes, up to 20 s, and is booked
  before the next request) or the turn is cancelled (a ping in flight is
  aborted and booked at its worst case, so turn cost never misses a sent
  request). They move no cache breakpoint and touch no history; they use
  the idle keep-warm's cost bound and budgets and are logged with
  `"keepwarm": true`. Covers the foreground and every worker
  spawn path. Independent of `cache_keepwarm` (idle). See
  docs/specs/cache-ttl-spec.md §7.9.
- **`cache_keepwarm_headless`** (default off; /settings row next to the
  other keep-warm rows) lets daemon sessions driven by `synaps chat`,
  rpc-over-daemon or server clients (bridges, scripts) keep their prompt
  cache warm. Before, only sessions a TUI or `synaps attach` had attached
  to qualified, so headless sessions never pinged. `Observe` attaches still
  never qualify. `synaps rpc` (stdin/stdout) has no session actor and is
  not covered; drive a daemon session instead.
- **Slices for process scopes** (#267, by JR): `tool_scope_slice =
  synaps_tools.slice` puts the systemd scopes of bash tool commands and PTY
  shells in that slice, and `daemon_scope_slice` does the same for the
  daemon's own scope, so an operator can cap agent tool work apart from the
  desktop's `app.slice` (a `~/.config/systemd/user/<name>.slice` unit or
  `systemctl --user set-property`; Synaps sets no limits itself). Use a
  top-level name without `-`: a `-` nests the slice, and `CPUWeight` only
  weighs siblings. Unset or empty (`tool_scope_slice =`), nothing changes;
  an empty value also undoes an earlier line. An invalid name warns and is
  ignored. A missing slice is not refused (systemd creates it, uncapped), so
  the first launch into a slice looks up its limits off the command's path
  and warns once if it sets none. A failed probe (user manager unreachable,
  or the slice refused) starts the command without a scope, with one
  warning. Tool commands pick up a change at the next command; the daemon's
  slice applies at its next fresh start (a reload re-execs in the same
  scope). Recipe and checks: `docs/daemon-mode.md`, "Capping tool commands
  with a slice".

### Changed

- **Subagent thinking has its own setting** (#319, by JR):
  `subagent_thinking` (default `xhigh`, /settings row), independent of the
  foreground `thinking`, and an optional `thinking: low | medium | high |
  xhigh | max` on `subagent`, `subagent_start` and `subagent_resume`. A
  resumed worker keeps its recorded effort unless the call overrides it.
  Unsupported model/effort pairs are refused, not lowered.
  [docs/subagent-thinking.md](docs/subagent-thinking.md)
- **TUI polish from a user walkthrough** (#316). Wrapped paragraphs keep
  inline code and bold. Subagent tool cards show status, name, elapsed time
  and tool count, then the worker's answer, instead of raw JSON, and the
  finished event reads `✓ name finished · 3.6s` plus a preview. grep/find
  cards show paths relative to the session folder. `/stats` shows the full
  session id, `/theme` marks the current theme and applies at once,
  `/clear` resets the context gauge and cache-write counters, and `/help`
  lists `/sessions` and `/theme`. A first `synaps` without credentials
  shows the `synaps login` hint in daemon mode too, and `--attach <NAME>`
  works for a session started with `--name`.
- **The stock system prompt now steers working habits.** With only the
  ~200-byte default, the model rewrote whole files, re-read files it had
  just read or written, wrote heavy docs and ran verbose commands, and those
  tokens rode along on every later request. The default (both the Windows
  and the other variant) now adds four short habits: change files with
  targeted edits, don't re-read a file that is still current, keep files,
  docs and comments lean, and keep command output small. It grows from 202
  to 539 bytes (Windows: 447 to 797). Only the built-in default changes: a
  `--system` prompt, `system.md`, `identity`, agent files and worker
  prompts are sent byte for byte as before.
- **Keep-warm decides on a ping's expected cost under budgeted thinking.**
  There a ping must send `max_tokens = budget + 1` (the budget is part of
  the cache key), and pricing all of it as output refused every 5m period
  below a ~17.9K-token prefix (1h: ~10.8K) on Sonnet/Opus 4.6. Pings are
  now priced at an expected 256 output tokens: break-even drops to ~1.2K
  (5m) and ~0.7K (1h) tokens. The hard bound stays: it is the rewrite plus
  a thinking reserve (the rest of `max_tokens`), each ping still has to fit
  it at its worst case, and `/keepwarm status`, the logs and the end
  reasons report rewrite, reserve and bound. If a ping ever bills more
  than the estimate, the session's later periods go back to worst-case
  pricing. Thinking-off and adaptive pings (`max_tokens = 1`) are
  unchanged. Pings still send the turn's exact thinking configuration.
- **The prompt cache lasts 1 hour on a Claude subscription by default.**
  `cache_ttl` has a new default, `auto`: 1h when the request goes out on
  Anthropic OAuth/subscription credentials (what Claude Code does), 5m on
  an Anthropic API key, where a 1h cache write costs 2x input instead of
  1.25x. Before, every session used 5m, so a pause longer than five minutes
  lost the cached conversation and the next turn rewrote all of it. In a
  benchmark with 6-minute gaps, 1h cost 40-43% less than 5m, and 8% less
  than Claude Code. The TTL follows the credential *kind*, not the account:
  an account failover between subscription seats keeps it, so the cache is
  not rewritten. Explicit `5m`, `1h` and `hybrid` work as before; to keep
  the old behaviour, set `cache_ttl = 5m`. Subagent workers still always
  use 5m. Keep-warm (`cache_keepwarm`) schedules and costs pings on the
  resolved TTL, the same as an explicit `1h`. /settings → Context & Cache
  gains `auto` and shows `→ 1h (subscription login)`; `/keepwarm status`
  and the session `Status` query (`cache_ttl: {setting, resolved}`) show
  what it resolved to. See
  [docs/specs/cache-ttl-spec.md §8](docs/specs/cache-ttl-spec.md#8-cache_ttl--auto-the-default).
- **Subagent workers roll their context over automatically.** A worker's
  context used to grow until the model window was full (one reached about
  999k tokens), re-reading all of it every round, and a worker that filled
  its window died on "prompt is too long". Now, once a worker's request
  reaches `subagent_rollover_tokens` (default 200000; the model window's own
  rollover threshold wins when lower), or the window is nearly full, the host
  moves its older rounds out of context: the worker keeps its task verbatim,
  later orchestrator instructions, a host note, and its most recent rounds
  (about 100k tokens in all), with every tool call still paired. Nothing is
  summarized: the moved messages are saved as plain text beside the worker's
  resume archive (`~/.synaps-cli/subagent-history/…/<handle>.window-<N>.md`),
  and the note tells the worker where, so it can grep or read them. Nothing
  goes to the memory backend. `subagent_context_management = off` turns this
  off (both keys have `/settings` rows). A rollover shows as a notice in the
  worker's stream, its subagent panel line, a `context` object in
  `subagent_status` / `subagent_collect`, and the `rollover_window` /
  `rollover` fields of `api-log.jsonl` (set after a foreground rollover too).
  `subagent_resume` continues a rolled worker's window numbering; a cold
  resume lists its saved windows. See
  [docs/design/subagent-rollover.md](docs/design/subagent-rollover.md).
- **`subagent_resume` no longer replays a big transcript into an expired
  cache.** Workers run on the 5-minute cache TTL, so resuming one after a
  longer wait rewrote its whole history at the cache-write price (measured:
  250k–715k tokens, up to ~$3.50 a resume). When the prior run's cache has
  expired and its history is at least `subagent_cold_resume_compact_tokens`
  (default 100000; `0` turns this off), the worker resumes from one compact
  message instead: its original task, the last steps of the run, its final
  report and the new instructions. `full_history: true` forces the full
  replay. The reply says which happened (`"context": "full" | "compacted"`),
  and the prior archive is kept, so a full replay stays possible.
- **Large requests to api.anthropic.com go out gzip-compressed.** A long
  session re-uploads the whole conversation every turn; text-heavy bodies
  shrink about 2x, so less waiting on the upload before the first token.
  Tokens, billing and prompt caching are unchanged. By default it is
  skipped behind an HTTPS proxy, with a custom CA bundle
  (`SSL_CERT_FILE`/`SSL_CERT_DIR`) or a custom `SYNAPS_ANTHROPIC_BASE_URL`.
  Two settings, both in /settings → Context & Cache:
  `request_compression = auto | on | off` (`on` also compresses through a
  proxy or gateway known to pass gzip bodies) and
  `request_compression_level = 1-9` (default 1, fastest; on a slow uplink a
  higher level saves more upload time than it costs).
  `SYNAPS_GZIP_REQUEST_BODIES=0` turns it off whatever the config says. If
  the API refuses a compressed body, the request is resent uncompressed and
  gzip stays off for the rest of the process. (#321)

### Fixed

- **Subagent workers run in the session's folder and environment.** Under
  the daemon they ran in the daemon process's working directory with its
  environment, so a worker could edit files in the wrong tree. `subagent`,
  `subagent_start` and `subagent_resume` now use the parent session's cwd
  and env; a resumed worker continues in the folder it ran in if it still
  exists. (#317)
- **Transcript times survive resume, attach and rebuild.** After
  `--attach --continue`, attaching to a live session, `/resync` or a
  compaction rebuild, every message showed the current time. Each message
  now keeps the time it was written. (#320)
- **Automatic Anthropic account selection keeps a turn on an account that
  serves.** Fixes to the mid-turn failover of #273: an account whose
  short usage limit the ordinary retry outlived loses its cooldown, so the
  next round no longer moves the turn to a cold-cache account (or, with one
  account, ends it with `all_cooling_down` after its tools ran); when every
  account is cooling down mid-turn, the turn keeps its account. Keep-warm
  pings (idle and tool-round) never select, switch or re-bind an account
  and send no switch notices; a ping on a cooling account stops. Only a
  refused token refresh (a login or an action needed) moves an automatic
  selection to another account; a transient one fails with its own kind
  (`refresh_transient`, not `usage_read_failed`). The mid-turn re-vend
  honours a refused refresh's hold, and cooldown lookups read auth.json
  once per version of the file instead of on every request.
- **macOS: no "install developer tools" dialog from Git.** `/usr/bin/git`
  on macOS is Apple's `xcrun` shim, and without the Command Line Tools
  running it opens that dialog (`GIT_TERMINAL_PROMPT=0` does not stop it).
  Synaps now runs Git by absolute path and never the shim. The host runs the
  first `git` on `PATH`, as a shell would, so Homebrew, Nix and MacPorts Git
  keep working; where `PATH` reaches the shim it runs the developer Git the
  shim would have run (`DEVELOPER_DIR`, the `xcode-select` choice, Xcode,
  the Command Line Tools; a `.app` bundle works too), or skips the shim if
  there is none. The Axel memory service, started with an empty
  environment, never consults `PATH` and runs that developer Git. With no
  Git at all, repository memory fails closed with `git unavailable: run
  xcode-select --install` (now shown, not dropped), and plugin install,
  update and update checks refuse with the same request. Repository memory
  with a Git older than 2.31 says it needs 2.31 instead of failing on a
  "relative path". Linux and Windows run `git` from `PATH` as before.
  (#343, by @JR-Morton)
- **Thinking blocks with empty text but a signature are kept in history.**
  The stream parser and the request sanitizer dropped any thinking block
  with empty text. That is every block under `display: "omitted"`, and
  any summarized-mode progress update the model wrote no summary for. The
  block's reasoning was lost from the next request, and a tool loop sent
  its turn with thinking blocks partially dropped. Now only a block with
  neither text nor signature is dropped (the one the API rejects with
  "each thinking block must contain thinking", verified live).
- **A closed session or stopped quota keeper frees its lock at once.**
  Session journal locks and quota-keeper locks were released by closing the
  lock file. A `flock` belongs to the open file, and a process that a
  thread is starting at that moment (a tool, an MCP server) holds a copy of
  every descriptor until it executes, so the lock could outlive its owner
  by up to that long. Opening the session right then was refused with
  "session … is live in another process" naming the process that had just
  let it go, and a keeper started on the same state dir was refused with
  "keeper.lock is held by pid …". Both locks now unlock explicitly when
  released, as the context archive's lock already did.

- **Retiring a screenshot from a parallel tool batch no longer rewrites
  the whole history.** When old images are retired from a request, the
  cache anchor is meant to sit just before the first message that changes,
  so the request re-reads everything ahead of it. If the oldest image still
  being sent was not the first block of its message (the second result of
  two parallel `read`s, say), the anchor went on an earlier block of that
  same message. Those bytes had not changed, but Anthropic did not serve
  the entry, and the request wrote the whole conversation again: one worker
  read 6.8k and wrote 281k tokens on a single retirement. The anchor now
  always goes on the last unchanged message before the one that changes,
  on every route, including messages that the request merges into it.
  Retirement itself was already chunked (a worker retires four or five
  screenshots at a time, not one per screenshot), so the image budgets are
  unchanged.

- **Subagent workers follow more of the parent's config.** Workers ran
  with the defaults for `bash_timeout`, `bash_max_timeout`,
  `max_tool_output`, `cache_diagnostics` and
  `request_compression`/`request_compression_level`, whatever the config
  said. They now take them from the config, on every spawn path. With
  `cache_diagnostics = true`, worker requests carry the
  `diagnostics` object too, so worker cache misses show up in the API log.
  Each worker keeps its own `previous_message_id` chain, starting fresh,
  and on OAuth no beta header is sent. The object is top-level, so the
  prompt-cache prefix is unchanged, and a refusal drops it for the rest of
  that worker's run, as in the foreground. A spawn
  now reads the config once, so its thinking level and its runtime policy
  can no longer come from two different reads of a config being edited.
  The host's cached worker tool set is rebuilt when a config reload
  changes `disabled_tools`.

- **Subagent workers rolled their context over every few tool calls.**
  Workers never got the configured `context_window`, so every worker
  budgeted against the 200k model default and sent no 1M opt-in. On Opus
  the next round's reserves (the 128k output envelope, the next tool result
  and the 15% safety margin) come to about 168k of that, so a worker hit
  hard capacity at about 32k and rolled over into a successor of about 9k
  that was full again five tool calls later: four Opus 5.5 workers rolled
  over 28–37 times in 20 minutes, with requests of only ~20k. Workers now
  get `context_window` like the foreground, except a window their model
  cannot open (a 1m setting on a model without 1M support keeps the model
  default). A worker whose window cannot hold a successor at the rollover
  target once the reserves are taken no longer rolls over at hard capacity:
  its requests go out as before worker rollover, and it logs one warning
  per turn. A hard-capacity successor that would start at hard capacity
  again is refused too. See
  [docs/design/subagent-rollover.md](docs/design/subagent-rollover.md#context-window).

- **The context budget no longer treats the whole `max_tokens` as room the
  next round needs.** It reserved the request's output ceiling (128k on
  Opus, 64k otherwise), so on a 200k Opus window hard capacity sat at about
  31.5k: `context_management.mode = auto` rolled over there into tiny
  successors or ended the turn with "cannot meaningfully reduce retained
  history", the daemon's `auto_compact` compacted at about 32k, keep-warm
  (with context management on) refused to ping, and workers past it (after the guard above) never rolled
  over. Claude 4.5 and later accept a request whose input plus `max_tokens`
  exceeds the window and stop at the window
  ([context windows](https://platform.claude.com/docs/en/build-with-claude/context-windows#context-window-overflow-behavior)),
  so the budget now reserves what a round realistically produces: its
  thinking budget (16,384 for adaptive) plus 16,384 of response, capped at
  `max_tokens`. With the tool-result reserve and the 15% margin, hard
  capacity on a 200k window is about 127k (Opus and Sonnet, high or adaptive
  thinking; was ~31.5k / ~95.5k) and about 807k on 1m (was ~711k / ~775k).
  For the earlier models that reject such a request (Opus 4 / 4.1, Sonnet 4,
  3.x), every Anthropic request builder now clamps `max_tokens` to the room
  the input leaves, keeping it above any thinking budget. Request bodies for
  Claude 4.5 and later are unchanged.

- **Screenshot-heavy subagents rewrote the whole prompt cache on every
  round.** Past 6 images, the worker upload budget retired one old image
  per new one, which changed the request far behind the tail, so nothing
  after the system prompt was read from cache. That was 39 of the 45
  cache breaks (88% of missed tokens) in a 72-hour sample. Workers and
  non-Anthropic routes now retire images in chunks, down to half their
  budget, through the same replay the native route uses, so the history
  changes once per chunk. A cache breakpoint ahead of the oldest image the
  previous request sent lets a retirement re-read the prefix instead of
  rewriting it. Budgets are unchanged; a retired image is labelled the same
  way on every route.

- **The daemon no longer keeps a large frame's memory for the life of the
  connection.** One `Submit` with a big `/attach` (up to ~20 MiB of base64)
  or a refused oversize frame (up to 64 MiB) left that much allocated per
  connection until the client detached, which for a daemon-attached TUI is
  days. The buffer drops back to 64 KiB right after any frame over 1 MiB,
  the same rule the client side already follows.

- **`ttft_ms` in `api-log.jsonl` read `0`** on nearly every record: it was
  timed from when the response headers arrived, not from the send.
  `ttft_ms` and `total_ms` now count from the send, like the request trace;
  `total_ms` therefore grows by the time to headers. A request with no
  model event has no `ttft_ms` field (never `0`).

### Security

- **Subagent workers no longer get tools listed in `disabled_tools`.**
  `disabled_tools` (the documented read-only / no-shell lockdown, e.g.
  `disabled_tools = bash, shell_start, shell_send, shell_end`) was applied
  only to the foreground session. A worker builds its built-in tools from
  scratch, so with `disabled_tools = bash` a worker still had `bash`, and a
  `subagent` or `subagent_start` call could run shell commands through
  it. The host-built worker re-applied only the forum tools; the
  `SYNAPS_SUBAGENT_FRESH_RUNTIME=1` worker applied none. Every worker, on
  every spawn path (`subagent`, `subagent_start`, `subagent_resume`, host
  or fresh runtime), now has the foreground's whole list removed: the
  model is not offered those tools, and a call to one is refused as an
  unknown tool. As in the foreground, the list removes built-in tools only;
  extension and MCP tools are unaffected.
  **Behaviour change:** an agent or workflow that relied on a worker using
  a tool you disabled (typically a worker running `bash` under a no-shell
  profile) now gets "Unknown tool" for that call. Remove the tool from
  `disabled_tools` if workers need it.

- **The bash tool asks for a sudo password only when sudo really asks
  (Linux).** It used to raise the password box for any stderr text that
  looked like a password prompt and wrote the answer to the command's
  stdin, so printed text (even the tool's own command line) could open the
  box and the password went to whatever read stdin. sudo now runs with `-A`
  and a Synaps askpass helper; the box opens only for a set-uid sudo
  started inside that tool call, names the command sudo will run, and the
  password goes only to sudo. The command's stdin is now empty. Other
  password prompts (`Password:` from `mysql -p`, `psql`, …) are no longer
  answered. macOS fails closed (`sudo -n`).
  [docs/sudo-askpass.md](docs/sudo-askpass.md)

### Credits

- **Haseeb Khalid**: tool output virtualisation, read dedupe, worker
  rollover and config inheritance, keep-warm for tool calls and headless
  sessions, the 1h cache default, request compression, smooth streaming
  and thinking display, sudo askpass, the Windows fixes, telemetry and
  review fixes, integration and merges.
- **JR Morton**: the Windows-native daemon and Windows CI, `multi_edit`,
  process-scope slices, mid-turn account failover, the macOS Git fix and
  subagent thinking.

### Internal

- CI has a Windows job: clippy in both feature sets and the daemon and
  TUI suites. (#278)
- Flaky and platform-bound tests fixed: bash hand-off accounting, PTY,
  auth, keep-warm timing, Windows paths and the hardened-build steps.
  (#327, #328, #350)

## [0.11.0] — 2026-10-26

Sessions now live in the daemon. Every client attached to a session can
type, `/sessions` lists live and past sessions and switches between them,
pinned sessions come back after the daemon restarts, and
`synaps daemon reload-extension` restarts one plugin without touching a
session. Reloads and parks no longer rewrite the prompt cache, and this
release adds several accounts per provider, Meta Muse, Kimi K3.1 Pro and
subagents you can watch and steer.

Read the Upgrade notes first: one change stops some plugins from loading,
and several defaults changed. Full notes:
[docs/upgrading/0.11.md](docs/upgrading/0.11.md).

### Upgrade notes

- **A plugin whose manifest `secret_env` requests a newly denied name now
  fails to load**, with an error naming the variable (list under Security).
  Fix: move the secret to a plugin-specific variable. (#256)
- **Reload the daemon after installing:** install, run
  `synaps daemon reload`, then restart attached TUIs. A 0.10.2 daemon left
  running ignores `auth.account.*`, refreshes tokens outside the new lock
  and can't serve subagent watch/steer. The first reload is run by the
  0.10.2 image, which doesn't carry running workers: let subagents finish
  first. Daemon protocol (v3) and extension protocol (1) are unchanged.
- **Every client of a daemon session can now type** (`client_input = shared`,
  the default); `--observe` clients stay read-only. `client_input = exclusive`
  keeps the 0.10.2 rule (read when the daemon starts). (#300)
- **The daemon socket refuses connections from another user**, root
  included. (#298)
- **Turn budgets:** interactive turns have no round, tool-call or
  tool-result-byte limit by default (were 128 / 512 / 32 MiB); set
  `turn_budget.foreground.*` to keep one. Watcher, event and subagent turns
  stay bounded (see Changed). `0` still means "none allowed" but is
  deprecated; write `unlimited` for no limit. (#219, #251)
- **The `kimi` provider defaults to `kimi-k3.1-pro`**, which Moonshot
  unlocks after a top-up (minimum $1). Until then choose
  `kimi/kimi-k2.7-code`. (#281)
- **`synaps send --session X` exits 1** when X isn't running or refuses the
  event, instead of dropping it in the shared inbox (`--inbox` keeps the old
  drop). A headless `synaps agent` no longer reads the shared inbox; use
  `synaps send --session <agent>`. (#265)
- **Loopback `synaps auth-broker` always requires a machine token**, written
  to `~/.synaps-cli/auth-broker.token` and found by same-user clients. Other
  users, older or SSH-forwarded clients need `auth.machine_token`. `/token`
  no longer vends Muse keys. Upgrade a remote broker host before its
  clients. (#252)
- **Extensions:** only `block` stops the `before_tool_call` chain;
  `tool.call` params always carry `session_id` (`null` for workers); a
  JSON-RPC `error` reply is returned as-is, no longer restarted and retried.
  (#215, #227, #252)
- **`mcp.json` `env` values are expanded:** `${NAME}` is the parent's value,
  or empty when unset (with a warning); `${NAME:-fallback}` sets a default.
  Daemon sessions use the daemon's environment. (#215, #256)
- **Profiles:** `--profile` exits with an error when it can't be applied;
  `SYNAPS_PROFILE` now picks the daemon like `--profile`; a client never
  attaches to another profile's daemon. (#246)
- **Memory:** a confirmed `memory.default_mode` now applies to every new
  session. A `/memory off` made before upgrading isn't carried over the
  first reload; run it again. (#225, #255)
- **Keys:** Alt-↑/↓ and Ctrl-↑/↓ switch subagent views and can't be
  rebound. In Confirm prompts `a` no longer allows all: select "Allow all",
  Enter, Enter. (#218, #252, #254)
- **Scripts:** `synaps status` has a new layout; parse `--json`. (#215)
- **Packagers:** `--no-default-features` now drops `bash` and `shell_*`. It
  is not a sandbox. (#215, #256) The minimum Rust is now 1.88 (declared as
  1.80 before, which the locked dependencies no longer build with).
- **Rollback:** sessions saved by 0.11.0 open in 0.10.2. (#253)
- **`synaps-engine` / `synaps-core` crate users:** `TurnBudget` count limits
  are `Option`s, new `TurnRole::Event` and `BudgetDimension::TotalTokens`,
  `BrokerError` is `#[non_exhaustive]`, and several structs gain fields.
  `synaps-tui` takes the engine with `default-features = false`; enable
  `synaps-engine/command-exec` to keep `bash`/`shell_*`. See the full notes.

### Highlights

- **Shared input.** Every client can prompt, steer and abort; the last to
  type is the *active* client. Name clients with `--as NAME`, list them with
  `/clients`; under `exclusive`, `/takeover` takes input in place.
  (#296, #299, #300)
- **`/sessions`.** Live: every daemon session by state; pin (`p`), close
  (`x`) or switch to it (Enter). Past: search, facets, preview, deep search
  (Ctrl+F), rename, and Enter continues a session in its own folder. (#305)
- **Pins survive restarts.** `/pin` and `synaps daemon pin <ID|NAME>` keep a
  session loaded and hold the daemon's idle exit. Pins come back after
  `daemon stop`, a crash or a reboot (`deploy/synaps-daemon.service`;
  `SYNAPS_DAEMON_RESTORE_PINS=0` skips them), and a pinned session keeps its
  cache warm with no TUI attached. `--keep-warm` and `/keep-warm` are the
  same pin. (#269, #306)
- **`synaps daemon reload-extension <NAME>`** restarts one extension from
  disk, also one installed after the daemon started: no checkpoint, no
  cancelled turn; a bad manifest is refused first.
  [docs/daemon-mode.md](docs/daemon-mode.md). (#307)
- **The prompt cache survives reloads and parks.** Activated tools, cache
  totals and the `on_session_start` injection carry across, and
  `cache_diagnostics = true` asks Anthropic why a request missed.
  (#262, #276, #294, #295)
- **Several accounts per provider.**
  `synaps login --provider <p> --account <label>` adds Claude,
  ChatGPT/Codex, Kimi or Grok seats; select with
  `auth.account.<provider> = <label|default|auto>`. New `synaps auth` and
  `synaps status` subcommands and flags.
  [Guide](docs/providers/multi-account-broker.md). (#215, #266)
- **Watch a subagent.** Alt/Ctrl-↑/↓ or `/watch` opens a worker in its own
  view; type there to steer it. [docs/subagent-watch.md](docs/subagent-watch.md).
  (#218, #240, #254)

### Added

- **`/close`** saves and ends a daemon session;
  **`synaps daemon close <ID|NAME> [--force] [--attached]`** does it from
  any shell. Both refuse a busy session (`force` cancels its workers);
  `daemon close` refuses one with clients attached unless `--attached`.
  (#263, #264)
- **Meta Muse** (experimental): device-flow login, then `muse/*` models.
  [docs/providers/muse.md](docs/providers/muse.md). (#216)
- **Kimi `kimi-k3.1-pro` and `kimi-k3.1-pro-highspeed`** (2-3x faster);
  `/effort` offers `low` / `high` / `max`. (#281)
- `synaps auth state` shows and clears what the daemon's broker remembers
  per account; an auth-failed turn says what failed. (#266)
- `synaps quota-keeper` (experimental, read-only by default). (#215)
- `synaps daemon sessions` shows state age, park/evict deadlines, cost,
  messages and title. (#305)
- Codex `gpt-6.1-sol`, and hosted web search with `SYNAPS_CODEX_WEB_SEARCH`.
  (#215)
- The light `paper` theme; `SYNAPS_THEME=<name>` for one run. (#235)
- Watcher agents: a `wake_if` gate, resource limits, targeted notifications.
  (#239)
- `--no-confirm-answers`, `/workers`, `/confirms status|reset`.
  (#221, #236, #252)
- Extensions may return an advisory `context_phase`. (#215)
- axel-memory-service runs on macOS. (#224)

### Changed

- **`/settings` opens while a turn streams.** Appearance applies at once,
  session settings from the next turn. (#291)
- **Turn budgets per role:** interactive turns unlimited; watcher turns 24
  rounds / 96 tool calls / 8 MiB; subagent runs 64 rounds x 3; turns started
  by inbox events or subagent completions use the new `event` role (24 / 96
  / 8 MiB) until the owner steers them. (#219, #251, #283)
- **The SynapsCLI header:** folder and branch, a state block, the agent
  clock, the version when idle. (#226, #228, #282)
- Context rollover aims the successor at about 100k tokens
  (`context_management.target_tokens`). (#241, #260)
- A tool call waiting in its lane shows `○ queued`, timed from its start.
  (#292)
- Tool cards start half a row higher; an unknown `/command` in an attached
  TUI goes to the session. (#230, #233)
- `subagent_resume` refuses an archive with no history; unknown `auth.*`
  keys warn. (#253)

### Fixed

- **A reload or park dropped the session's activated tools**, so the next
  request rewrote the whole prompt cache. They are carried and re-validated.
  (#294)
- **The first request after a reload could skip `on_session_start`'s
  injection.** Requests and keep-warm pings now wait for it. (#262)
- Cache totals reset after reload or resume; `%↺` and `/stats` read low.
  (#295)
- `cache_diagnostics = true` was never sent. (#276)
- Subagent requests were missing from `api-log.jsonl`. (#303)
- **Shared-inbox events woke 2-3 sessions**, each starting a paid turn. Each
  file now reaches one session with an attached client; addressed events
  retry, then fail, never falling back to the inbox. (#265)
- `/model` in one client now updates every attached client. (#300)
- A session restored by a reload with no client never parked. (#304)
- **Rollover deadlocked with workers running.** Esc cancels only the
  interrupted turn's workers. (#221, #222)
- **OAuth compaction failed with HTTP 429.** (#220)
- **OAuth tokens:** reload on `auth.json` change and after a 401, refresh
  under a cross-process lock, never lose a rotated token. (#237, #238, #249)
  A cancelled turn or a timed-out subagent can't abort a refresh halfway,
  forced refreshes are limited to one a minute per account (one account
  never cools down another), and when Muse can't re-mint it returns the
  provider's own 401.
- `synaps status` no longer shows an empty `extra_usage` row for accounts
  without paid extra usage.
- `subagent_status` on an archived worker returns its error, like
  `subagent_collect`.
- Auth and providers: failed usage reads are held and shared; legible
  Codex 4xx; hosted `web_search` rejection learned; usage over 100% is
  exhausted; keep-warm backs off on timeouts; Muse streams can't hang.
  (#249, #250, #272, #274)
- `daemon reload` stops workers resumably and keeps `sa_N` ids; a reload is
  fenced; `/memory off` survives park and reload. (#229, #231, #232, #255)
- The client says when it is older or newer than the daemon. (#233, #254)
- Subagent-view input never reaches the main thread. (#254)
- **Tool cards:** a running card keeps counting when something lands below
  it; subagent-view cards tick and get footers. (#289, #290)
- Bash and shell output keep multi-byte characters split across reads.
  (#288)
- `systemd-run` (254+) expanded `${VAR}` in scoped commands, even in single
  quotes. (#280)
- **Watcher limits bind inside a turn**, cost includes cache tokens, the
  handoff turn is metered and must save, and limit exits aren't counted as
  crashes. (#251)
- A turn stopped by its budget keeps its response; `max_cost_usd` binds on
  every provider. (#251)
- Esc keeps the partial reply when the cancel is slow. (#258)
- A refused `--continue` deleted the live session's registry card. (#271)
- A lost `daemon.json` is put back by the lock holder. (#259)
- A daemon frame split across reads dropped the connection. (#285)
- Opaque mode painted the terminal's own background (see-through in kitty).
  (#284)
- `--profile` was lost in the thin-client TUI. (#246)
- Subagent activity moved a scrolled-up main thread; an observe attach made
  a session keep-warm eligible. (#217, #234)
- Subagents inherit the retry policy and keep readable errors. (#215)
- Context archive locking, exclusive memory backends, repository discovery.
  (#242, #243, #247)

### Security

- **`rustls` 0.23.45** (GHSA-2mjx-qc3c-rqvc / RUSTSEC-2026-0285): every
  provider HTTPS call and the auth-broker TLS listener use it.
- **`secret_env` can't request host credentials or proxies.** The denylist
  covers every provider key (including `META_API_KEY`, `KIMI_API_KEY`,
  `HF_TOKEN`, `NVIDIA_API_KEY`, `TOGETHER_API_KEY`, `LOCAL_API_KEY`,
  `OPENAI_CODEX_ACCESS_TOKEN`), the AWS key trio and
  `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY`/`NO_PROXY`. Inside `SYNAPS_*` a
  plugin may name only its own override; a malformed name is ignored with a
  warning. [docs/extensions/secrets.md](docs/extensions/secrets.md). (#256)
- "Allow all" covers only the asking extension and only the input owner can
  arm it. (#252)
- `find`/`ls` never run a path as an option. (#256)
- A failed OAuth login code exchange shows only the standard error fields.
  It could echo request material, and it panicked on multi-byte text.
- Events can't forge or hide an `<event>` tag. (#261)

### Credits

- **Haseeb Khalid**: shared input, `/sessions`, `/close` and pins,
  `reload-extension`, event delivery, prompt-cache fixes, the header, turn
  budgets, the release-review fixes, integration and merges.
- **JR Morton**: multi-account broker and `auth state`, quota keeper, Meta
  Muse, subagent watch/steer, extension consent, `command-exec`, MCP env
  expansion, Codex and Kimi K3.1 Pro, the `paper` theme, the
  `on_session_start` gate, `daemon.json` healing, event sanitising,
  rollover sizing, the `systemd-run` fix.
- **adityapat958**: long-horizon watcher agents, `auth.json` reload, the
  cross-process refresh lock.
- **telysia-com**: axel-memory-service on macOS, `memory.default_mode` for
  every session.

### Internal

- CI runs the suite under a seeded HOME with hardened clippy and the axel
  sidecar; flaky tests fixed. (#244, #257, #293)
- Specs for multi-client sessions and a daemon-session Petri-net model;
  incident write-ups. (#223, #279, #297)

## [0.10.2] — 2026-10-12

Long turns are no longer cut off after two hours, sessions with many images
keep working, and subagents keep their work through timeouts. Legacy MCP is
gone: MCP tools work the same way with progressive disclosure on or off.

### Fixed

- **Long turns were stopped at a fixed time limit** (2 h foreground, 1 h
  worker, 15 min autonomous), even while making progress. Turns now have no
  time limit unless you set one; see Upgrade notes. (#191)
- **Sessions with more than 20 images failed every request** with HTTP 400
  until `/compact`. Native Anthropic requests now send a copy of any
  PNG/JPEG over 2000 px per side scaled down to 2000 px, from the first
  request; the saved original is unchanged. Past 100 images or 20 MiB of
  attachments, the oldest images are replaced by a label in chunks of at
  least 40, so the prompt cache is not rebuilt every turn. (#188, #206, #207)
- **Subagents lost their work on timeout, failure or reaping**, and
  `subagent_resume` started over. Each finished worker's conversation is now
  saved under `~/.synaps-cli/subagent-history/` (kept 14 days), and
  `subagent_resume` continues it, also for reaped handles or, with
  `archive_path`, from an earlier session. (#202)
- A `read` after a `bash` in the same batch raced it and failed with "No
  such file or directory". Calls after a side-effecting tool now wait for
  it. (#202)
- A long daemon turn could die at context rollover with "rollover requires
  admitted builtin history retrieval tools". (#213)
- **Codex requests never hit the ChatGPT prompt cache.** They now send the
  `session-id`/`thread-id` headers the backend uses. (#197)
- ChatGPT `synaps login` got a 404 on the browser redirect; it now
  completes from the browser. (#196)
- A bash command that timed out, was canceled or hit the output cap left
  its child processes running; the whole process group is now killed.
  (#201)
- Dead session cards and sockets piled up in `~/.synaps-cli/run/`. Sessions
  now remove their own, and dead owners' files are pruned at session and
  daemon start. (#200)
- Cost estimates were wrong for several models (e.g. Opus 4/4.1 at a third
  of the price). Prices and cache-read multipliers now follow Anthropic's
  pricing page. Displayed costs and `max_session_cost` change. (#204)
- `synaps` attached to the daemon shows the boot logo again. (#189)
- `context_window = auto` was ignored and fell back to 200k; it now means
  the model's default. (#210)

### Added

- **Prompt-cache keep-warm.** `cache_keepwarm = off | auto | <N>h`, or
  `/keepwarm` per session. While a session is idle it re-reads the cached
  prefix before it expires, only while that costs less than the rewrite it
  prevents. `auto` stops after `cache_keepwarm_auto_max_hours` (default 24).
  Spend shows in the footer (`kw $…`) and `/stats`. (#205)
- **New MCP servers are discovered at boot**, so their tools appear without
  a hand-seeded cache. The daemon does this after it is ready; a failing
  server is retried after 1 h, backing off to 24 h.
  `SYNAPS_MCP_CACHE_WRITEBACK=0` turns it off. (#195, #209)
- In progressive mode the system prompt lists the tools the model can
  activate. (#193)
- `/settings` covers every user-facing config key, checked by the config
  parser before it is written. (#210)

### Changed

- **Activating a tool no longer rewrites the Anthropic prompt cache.** Tools
  are sent deferred and activated by reference, so the tools list stays the
  same. `tools.deferred_loading = off` turns this off. OpenAI, Codex and
  models without tool search are unchanged. (#192)
- Up to 16 subagents run at once (was 8). Limit errors name the config key
  to raise, instead of `ChildLimit`. A subagent `timeout` of `0` now means
  no limit. (#199, #202)
- `/stats` no longer shows a dollar figure for cache savings. (#204)
- Clients wait up to 15 s (was 5 s) for an auto-started daemon. (#209)
- TUI: event cards take the theme's colours; ocean's user messages have a
  visible background. (#189)

### Upgrade notes

- **Legacy MCP is removed.** The model-facing `connect_mcp_server` tool is
  gone. MCP tools are always descriptor-backed: with progressive disclosure
  they stay dormant until activated; without it they are in the core set
  from the first request. `--allow-legacy-mcp` and
  `SYNAPS_DAEMON_ALLOW_LEGACY_MCP` are accepted and ignored. (#195)
- **`synaps-engine` crate users:** `McpConnectTool`, `McpTool`,
  `allow_legacy_mcp_env` and `legacy_mcp_conflict` are removed from the
  public API, `HostOpts` has a new `mcp_discovery` field, and
  `TurnBudget::max_elapsed` is now an `Option`. A caret dependency on 0.10
  picks this up; pin `=0.10.1` to keep the old API. (#191, #195, #209)
- **Turns have no wall-clock limit by default.** Set one with
  `turn_budget.<role>.max_elapsed_secs`, or `/budget time 4h` in a session
  (`/budget time off` clears it). Rounds, tool calls and tool-result bytes
  still bound every turn. (#191)
- **systemd scopes:** on Linux with a systemd user manager, the daemon and
  each bash/powershell command and PTY shell get their own scope, so an OOM
  kill of a runaway command no longer takes the daemon down too. Opt out
  with `process_scopes = off` or `SYNAPS_PROCESS_SCOPES=off`. Without a user
  manager (macOS, containers) processes start as before. The daemon moves
  into its scope at its next fresh start, not on reload. (#201)
- **Keep-warm costs money when on.** It is off by default, Anthropic-only,
  and runs only for sessions a TUI or attach client has opened. (#205)
- Subagent limits: `subagent.max_concurrent` (16), `subagent.max_total`
  (64), `subagent.max_depth` (4). (#199)
- Sessions saved by 0.10.2 still open in 0.10.1: keep-warm totals live only
  in the snapshot, never in the journal. (#205)
- The daemon protocol is unchanged (v3). Run `synaps daemon reload` with no
  turn running to move a 0.10.1 daemon to the new binary; clients
  reconnect on their own. Clients left open from 0.10.1 keep working;
  restart them for the new TUI features.

### Internal

- Request-trace telemetry sees mid-message cache markers. (#203)
- Axel memory sidecar: `openssl` 0.10.73 → 0.10.81. (#211)

## [0.10.1] — 2026-09-30

Interrupting a turn no longer makes the model refuse your next message,
sessions are saved while a turn runs and come back after a crash, and the
TUI gets a round of polish.

### Fixed

- **Interrupting a turn made current models refuse to continue.** Esc,
  quitting mid-turn, the cost cap and `synaps daemon reload`/`stop` folded an
  "ABORT CONTEXT" recap of the model's own partial output into your next
  message, and current models read that as a prompt injection. The
  interrupted turn is now kept as real history: the partial reply, every
  finished tool round, and a labelled partial result for a tool that was
  cut. One short marker follows it, e.g. `[Request interrupted by user]`.
  Nothing already sent is rewritten, so the prompt cache keeps working.
  Sessions saved with a recap are migrated when loaded. (#182, #184)
- Esc a moment after an answer finished no longer marks it interrupted.
  (#184)
- A canceled tool result says what canceled it, e.g. "Canceled (Synaps
  restarted)"; "Canceled by user" only when it was you. (#185)
- **Two clients on one session:** the second client now shows prompts typed
  on the first, each reply is its own block, a notice arriving mid-reply no
  longer splits it, and "input is owned by client #N" is shown only to the
  client that joined. Attaching mid-turn no longer shows the finished rounds
  twice. (#184, #185)
- Socket clients could see a turn end mid-stream (an internal checkpoint
  reached them as `Done`). (#184)
- `/resume` of a session that is live elsewhere is refused instead of taking
  it over. (#184)
- Tools activated with `activate_tools` expired at the end of the turn; they
  now last the whole session, as documented. (#162)
- Several blocking subagents in one batch ran one after another; they now
  run side by side. (#171)
- A background subagent (`subagent_start`) showed `starting…` for its whole
  run once the turn that started it had ended. (#180)
- A subagent whose `agent` is a file path was labelled with the whole path,
  and its log file could land outside the log directory. (#173)
- An idle TUI redrew at about 60 fps forever; idle CPU is now zero. (#164)
- Settings → Theme transition could not be turned back on. (#165)
- `/theme` during a turn also printed "can't run while streaming". (#168)
- Tool cards used the default theme's slate panels on every theme. (#167)

### Added

- **Sessions are saved while a turn runs.** The session is saved after
  every round, in the background (a slow disk never delays the turn), and
  the reply being streamed is kept in a small `sessions/<id>.turn` draft.
  After a crash, `kill -9` or power loss, the next `--continue`, attach or
  `/resume` brings the partial reply back, followed by `[Request
  interrupted: Synaps stopped unexpectedly]`. (#183, #184)
- **Claude Opus 5.5** as a native Anthropic model (image reads work). (#163)
- An optional `name` for inline subagents (`subagent`, `subagent_start`),
  shown in the tray, `subagent_status`/`subagent_collect` and the log file
  name. (#172)

### Changed

- **TUI:** a neon prompt and a footer after Noodle; frameless Settings,
  Plugins, Models and Help modals, toasts and prompts; running subagents sit
  in a tray on the prompt; the prompt's `❯` breathes while a turn streams
  instead of a spinner; an empty prompt shows only `❯`; event cards and
  diffs take the theme's colours. (#166, #169, #170, #174–#178)
- Models picker: every letter searches, ←/→ fold, Ctrl+E opens the catalog,
  Ctrl+F toggles a favourite. (#169)
- The streaming glow is off by default; `tui_streaming_glow = on` (or
  Settings → Appearance) turns it back on, and a config that already says
  `on` keeps it. (#179)

### Upgrade notes

- **`synaps rpc` and `synaps server` now take the session lock.**
  `--continue` of a session that is live in another process (a TUI, the
  daemon, another rpc) exits with an error naming the holder, instead of
  two writers overwriting each other's history. Continuing it after the
  other process exits works as before. (#185)
- After upgrading, run `synaps daemon reload` with no turn running to move
  the daemon to the new binary; clients reconnect on their own. Then
  restart any client still open from 0.10.0: it shows the new interruption
  marker as a message you sent. Sessions saved by 0.10.0 with an interrupted
  turn are converted on load; nothing to do.

### Internal

- `save_cost_bench`: measures a session save on a real disk
  (`SYNAPS_SAVE_BENCH_DIR`). (#184)
- Test isolation: `follow_chain_*` tests no longer leak `SYNAPS_BASE_DIR`
  (the `write_config_value` CI flake). (#160)

## [0.10.0] — 2026-09-27

**It's Daemon Time.**

Plain `synaps` is now a thin client over a shared
background daemon: extensions boot once, sessions are journaled and
resumable, and more than one client can sit on the same session. The
context-continuation work (#112) ships alongside it, **off by default**.

### Added

- **Daemon mode, on by default.** Plain `synaps` adopts the running daemon
  for its profile, or spawns one, and attaches as a thin client. An
  auto-spawned daemon exits 10 s after its last client leaves; a lost daemon
  connection exits with code 4. Extensions load once and are shared across
  sessions and subagents. Measured on real sessions: 74–78% less memory for
  5–10 sessions, about 2 MB per extra session. (#105, #111, #115, #116, #122)
- **Several clients on one session:** attach from another terminal (mirror,
  observe or take over), replay of a parked session on attach, and a bare
  `--continue`. `synaps daemon reload` swaps in a new binary without ending
  sessions. (#111, #116)
- **Session identity:** a session's environment and working directory come
  from the client that created it, not from the daemon; `--system ./file`
  is read on the client, by content. (#117, #119)
- **Secrets never reach the daemon.** A thin client strips secret
  environment variables before connecting, and they are never written to
  the session files: secret-looking names (`*_KEY`, `*_TOKEN`, `*SECRET*`,
  `*PASSWORD*`, `*_CREDENTIALS`, `*_PAT`, `*_DSN`) and any value that
  carries credentials in a URL (a `DATABASE_URL` holding a username and
  password, an authenticated proxy, a Sentry DSN). The agent's tools run with the
  stripped environment, and a command that fails while referencing a
  stripped variable gets a notice. An authenticated `HTTPS_PROXY` is used
  implicitly by curl and git, so it fails without one. (#119, #152)
- **Daemon and startup settings** in the config file and on the Settings
  page: `startup.quick_start` (on), `daemon.idle_exit_secs` (10; 0 = never),
  `daemon.prompt_abandon_secs` (3600), `daemon.parked_evict_secs`,
  `startup.extensions_ready_timeout_secs`. Environment variables still take
  precedence. (#138)
- **Local multimodal attachments:** `/attach`, `/attachments` and `/detach`
  in the TUI and headless chat, for images, PDFs and UTF-8 text, translated
  per provider capability. Nothing changes until you attach. (#112, #137)
- **`/auto` autonomous driver:** explicitly started, one per session, Esc or
  Ctrl-C cancels. (#128, #137)
- **Opt-in context continuation, Axel memory backend and project forum**,
  all off by default (`context_management.mode = off`,
  `memory.backend = legacy`). The Axel backend needs its separately built
  sidecar and Linux. (#112, #120, #121, #137)
- `events.auto_turn_cap` (0 = unlimited). (#106)
- **Models:** GPT-6 Astra and the Ultra `xhigh` effort for Codex (#110);
  Grok 4.7 through xAI OAuth Responses (#146).
- TUI: response start/reset rendering, non-blocking sidecar startup and a
  `/sidecar` command. (#126)

### Changed

- Subagent tool descriptions: completion is reactive; never sleep or poll.
  (#118)

### Fixed

- **A bash command that printed output and then failed reached the model
  as a success** (F28): the output won over the exit status. Affected every
  build since streaming landed. (#119)
- A turn where the model spoke before a tool call and then had nothing to
  add was treated as an error and dropped (F19). (#120)
- A hostile provider `output_index` could grow memory without bound. (#145)
- `edit`/`write` atomic writes could collide on the temporary path. (#141)
- Session saves failed under traverse-only (0711) parent directories. (#150)

### Upgrade notes

- `SYNAPS_DAEMON=0` turns every daemon feature off and runs in-process, as
  in 0.9. `SYNAPS_DAEMON_ADOPT=0` keeps plain `synaps` in-process while
  leaving `synaps daemon` and `--attach` available. If the daemon cannot
  start, plain `synaps` falls back to in-process with a notice.
- In daemon mode the agent's tools no longer see secret environment
  variables (see "Secrets never reach the daemon" above). Use
  `SYNAPS_DAEMON=0` for a workflow that needs one in the agent's shell.

### Internal

- Benchmark suite: `BENCHMARKS.md` and `benchmarks/`. (#139, #140)
- CI flake fixes and the engine test port. (#125, #142, #143, #151)

## [0.9.1] — 2026-09-07

### Added

- **Vision — the model can see images.** The `read` tool now returns PNG, JPEG,
  GIF, and WebP as image content blocks instead of a path or error, so the model
  receives the actual pixels. Zero-dimension images are rejected before they
  reach the provider.
- **Session UI overhaul** plus support for `~/.synaps-cli/subagent-preamble.md`:
  a user-authored preamble loaded into every subagent spawn.
- **`system_msg` theme field** — system messages get their own configurable
  color, independent of assistant/user text.

### Changed

- **Execution gate: per-tool digest + provenance validation.** Tool-call
  authorization is now validated per tool against its catalog digest and
  provenance, replacing the coarser set-wide generation-denial check — tighter,
  and it stops a stale catalog entry from denying an otherwise-valid call.

### Fixed

- **Providers:** surface Kimi Code quota `403`s as an actionable message, clamp
  Grok reasoning effort on model switch, and retry xAI capacity errors.
- **Concurrency:** uniform `runtime`-before-`conv` lock order across the server
  (`/model`, `/compact`, command-result mirroring) — removes a lock inversion.
- **Sessions:** persist `message_count` in the session header and refresh it at
  write time without cloning the session; clamp a resumed session's thinking
  level against the model's supported range.
- Replace silent `unwrap_or_default` fallbacks in the watcher and agent paths
  with logged fallbacks, so failures are visible instead of swallowed.
- Normalize the `ToolOutput::Blocks` text-first invariant in release builds and
  report dropped output completely.
- Use an absolute shell path in the PTY integration tests (fixes flakiness
  under restricted `PATH`).

### Internal

- Centralize the crate version and the three internal dependencies via
  `[workspace.package]` / `[workspace.dependencies]` inheritance — a version
  bump is now a single edit in the root manifest.

## [0.9.0] — 2026-08-20

### Added

- **Windows support.** Native PowerShell tool that shares the bash execution
  core, a named-pipe event transport, a Git Bash/WSL bash resolver, and a
  PowerShell-default system prompt on Windows (bash when running under WSL).
  Unix-only subsystems (jemalloc, the file watcher, MXC, signal-hook) are gated
  off cleanly so the port builds and runs natively.
- **xAI Grok 4.6.** `grok-4.6` added to the model catalog.
- **OpenAI Zero Data Retention.** `store: false` is now asserted explicitly on
  the `chat/completions` path (parity with the Codex Responses path), gated to
  `api.openai.com` so OpenAI-compatible providers that strict-validate the body
  are unaffected. All OpenAI requests remain stateless (no `previous_response_id`).
- **`SYNAPS_NO_BOOT_FX=1`** environment variable to skip the boot animation and
  freeze the idle logo gradient redraw.

### Fixed

- Surface an actionable message for the Anthropic Consumer Terms `400` error.
- Terminal restore performs a full teardown/restore and resets both ratatui
  buffers (fixes garbled state after exit).
- TUI: drop key-Release events that caused Windows/kitty double-keypresses in
  modal panes.
- Dropped the phantom `grok-4.6-latest` alias (xAI never published it).

### Security

- Reject a raw `--machine-token` flag — #207 **CRIT-1**.
- Default-deny host credentials in extension `secret_env` — #207 **MED-2**.

## [0.8.0] — 2026-08-04

### Added

- **`myx` theme — album-reactive colors via MXC.** Synaps now ships a builtin
  theme that subscribes to the Myx Color Protocol socket
  (`$XDG_RUNTIME_DIR/myx/theme.sock`) while active: every track change in the
  Myx music player re-derives a 16-token palette from the album art and Synaps
  recolors itself live. Fully functional without Myx installed (static
  tokyonight-based snapshot); works across machines over an SSH Unix-socket
  forward. The subscriber can never hurt the session: capped-backoff reconnect,
  keep-last-good on disconnect, bounded line reads, and a socket-ownership
  check on the `/tmp` fallback.
- **Animated theme transitions.** Theme changes — `/theme`, settings, and live
  MXC palettes — now cross-fade with ease-in-out easing instead of snapping.
  New `theme_transition = on | off | <ms>` config knob (default 350ms, also in
  the settings modal); MXC's per-message `fade_ms` is honored. Transitions ride
  the existing animation tick: zero idle cost, byte-exact landing.
- **Real input editing (tui-textarea).** The input editor now runs on a
  maintained editing core: proper cursor movement and selection behavior,
  Ctrl-Z/Ctrl-Y undo/redo, and Alt-Enter to insert a newline in any terminal.

### Performance

- **Prompt-cache fix: per-turn context no longer rewrites your history.**
  Extension-injected per-message context (memory, tasks, timestamps) was
  appended to the system prompt — mutating the cache prefix and forcing the
  entire conversation history to be re-uploaded at write pricing on every user
  turn. Injection now rides the newest user message after the cache
  breakpoint: measured per-turn cache writes dropped from ~97K tokens to ~13
  in long sessions, with 99–100% cache hits. Long-running sessions are
  dramatically cheaper.

### Fixed

- **Extension protocol:** `on_session_start` is delivered (and can inject
  session context); the protocol contract is drift-checked against the engine
  itself; string JSON-RPC request ids accepted; capability ids validated with
  the runtime's own validator.
- **Multiline paste:** terminals/tmux converting `\n` to `\r` in bracketed
  paste no longer collapses pasted text onto one line.
- **tmux rendering:** transcript-canvas edges no longer paint the wrong color;
  invisible transcript canvas preserved under tmux.

### Changed

- **Theme polish wave:** refined default surface hierarchy, user turns lifted
  onto chrome (default + ocean), hand-picked conversation canvas for every
  builtin theme, and more breathing room between turns.


## [0.7.1] — 2026-08-01

### Added

- **Kimi Code OAuth provider (device flow).** New OAuth device-flow login for
  Moonshot Kimi Code, complementing the static-key `kimi` provider shipped in
  0.7.0. Run `synaps login --provider kimi-code`, complete the device
  authorization in your browser, and Synaps routes through the managed Kimi
  Code runtime with broker-owned token refresh. Access tokens never leave the
  broker; the model runtime only sees ephemeral session material.
- **InferX static-key provider.** New `inferx` provider pinned to
  `https://model.inferx.net/endpoints/v1`, discovering the API key from
  `INFERX_API_KEY` or `synaps login --provider inferx`. Default model is
  `deepseek-v4-flash`; other InferX-published model IDs are usable as
  `inferx/<model-id>` and surface through the standard OpenAI-compatible
  `/models` catalog fetch.
- **Themed conversation canvas.** Every built-in palette now specifies a
  distinct `message_bg` for the transcript area, giving code blocks and user
  cards a real elevation instead of blending into the chrome. The new
  `background` setting toggles the canvas between the themed color
  (**opaque**) and the terminal-transparent behaviour of 0.7.0
  (**invisible**), scoped strictly to the conversation area — header, input,
  footer, and modal chrome are unaffected either way.

### Fixed

- **Background toggle no longer bleeds into chrome.** An earlier iteration
  routed the toggle through every surface, dimming the header/footer when
  set to invisible. The toggle now owns exactly one surface: the conversation
  canvas.

### Changed

- **quinn-proto bumped to 0.11.15** (transitive; picked up via `cargo check`
  during release prep). No API impact.

## [0.7.0] — 2026-07-25

### Added

- **Kimi (Moonshot AI) static-key provider.** New `kimi` provider pinned to
  `https://api.moonshot.ai/v1` with broker-owned key discovery from
  `MOONSHOT_API_KEY` / `KIMI_API_KEY`. Catalog covers Kimi K2.7 Code
  (default), K2.7 Code Highspeed, K3 (1M context), and K2.6 — all
  OpenAI-compatible with tool calling and reasoning support. Use models as
  `kimi/<model-id>`. `/effort` exposes exact documented reasoning modes per
  model: K3 supports `low` / `high` / `max` (default `max`) via the
  top-level `reasoning_effort` field; K2.6/K2.5 support only a thinking
  on/off toggle (`thinking.type`); the K2.7 Code family always thinks with
  no effort control. Unsupported levels are rejected at mutation time —
  never silently swallowed by the API.

- **Typed, brokered provider authentication and routing.** `synaps login` now
  discovers typed OAuth, cloud, and static-key targets from provider
  descriptors. New broker-owned flows cover Grok/xAI, GitHub Copilot, Google
  Gemini CLI / Code Assist, Azure OpenAI, Amazon Bedrock, and Google Vertex AI,
  while preserving Anthropic and OpenAI Codex. Provider-qualified identities
  survive login, persistence, model selection, catalog refresh, runtime routing,
  and status output without exposing long-lived credentials to model runtimes.
- **Exact model capabilities and live effort controls.** `/settings` reuses the
  model picker and `/effort` exposes only modes authorized for the active exact
  model. OpenAI Codex keeps seven source-controlled ChatGPT OAuth model rows and
  distinct `xhigh`, `max`, and logical `ultra` modes. Claude Fable 5 adds wire
  `max` and logical `ultracode`; UltraCode lowers to Anthropic `xhigh` plus
  bounded orchestration doctrine rather than sending a made-up wire value.
- **Typed modular prompt orchestration.** Source-controlled manifests compose
  exact provider/model/role prompt modules, path-confine local files, persist
  provenance, reload transactionally, and install runtime-owned delegation
  policy. Worker authorization validates exact models, roles, write scopes,
  grants, concurrency, and recursion before credentials, network, billing,
  threads, or worker-state side effects.
- **Reactive subagent lifecycle tools and completion gates.** Foregrounds can
  start, poll, steer, inspect, collect, resume, and explicitly reconcile
  workers. Completion waits for required reconciliation. Manifestless
  OpenRouter sessions have an exact three-model worker authority for DeepSeek
  V4 Pro, GLM 5.2, and Kimi K2.7 Code; other manifestless providers remain
  foreground-only unless explicitly authorized.
- **Brokered dynamic catalogs and provider-native streaming.** Catalog and
  streaming support now covers xAI Responses, GitHub Copilot descriptors,
  Gemini Code Assist, Azure OpenAI, Bedrock ConverseStream, Vertex SSE, OpenAI
  Codex, and Anthropic. Broker requests pin hosts and paths, reject redirects,
  and retain credentials inside the broker boundary.

### Changed

- Model identity is provider-qualified end to end; model switching now replaces
  manifestless orchestration authority atomically and is refused while workers
  still require collection or reconciliation.
- OpenAI-compatible schema translation recursively sanitizes tool schemas and
  preserves provider-specific call identifiers, while Gemini function
  responses use Code Assist-compatible object payloads and replay thought
  signatures.
- Direct Codex transport errors include provider hosts and full cause chains,
  retry only bounded transient send failures, and use idle read timeouts so
  healthy long-running streams can continue.

### Fixed

- **Reactive subagent wake and garbage collection.** Finished workers no longer
  disappear before collection, and expired unreconciled workers become bounded,
  transport-free tombstones. Tombstones release steering/shutdown channels,
  receiver/thread state, tool logs, and resumable conversation state while
  retaining a UTF-8-safe terminal-output tail and idempotent
  collection/reconciliation path. Reconciled tombstones are removed on the next
  reaper pass, eliminating the completion-gate ⇄ GC deadlock.
- Gemini Code Assist continuation now honors rate-limit reset hints, serializes
  function responses correctly, and removes a public-API alias that Code Assist
  rejects.
- TUI model and effort changes fail closed on unsupported provider/model/mode
  combinations, stale capability generations, active streams, and
  unreconciled-worker races without persisting partial state.

### Testing

- Added zero-network OAuth, broker, cloud, catalog, routing, reasoning,
  orchestration, provider-confinement, and streaming harnesses; golden request
  bodies for OpenAI and Anthropic; and an external tombstone harness proving
  bounded allocation release and real completion-gate recovery.
- Live certification artifacts exercised Grok 4.5 fan-out, GLM 5.2 recovery,
  and a heterogeneous DeepSeek → GLM → Kimi workflow. These are validation
  evidence, not guarantees of upstream entitlement or availability.

### Fixed (existing development line)

- **Reactive subagent wake (Phase 1)** — subagents no longer silently vanish
  when the parent turn ends before they complete. `cleanup_finished()` now
  retains uncollected finished handles for 15 minutes (TTL reaper); a
  `finalize_subagent` hook fires exactly once at each subagent thread exit
  (outside `catch_unwind`), stamps `finished_at`, and pushes a
  `subagent_completion` event to the parent's `EventQueue` so the idle parent
  wakes and can call `subagent_collect`. Kill-switch:
  `SYNAPS_DISABLE_SUBAGENT_WAKE=1`. Covers start, resume, panic, timeout, and
  tokio-build-failure exit paths. Encodes the live regression as integration
  test I1 (`parent_wakes_after_turn_end_multi_subagent`). See
  `IMPLEMENTATION-PLAN.md` in the workspace for full design rationale.
## [0.6.1] — 2026-07-18

### Added

- **Reactive subagents** — full lifecycle support for `subagent_start`,
  `subagent_collect`, `subagent_resume`, `subagent_steer`, and
  `subagent_status`. Subagents now publish a `subagent_completion` event to the
  parent's `EventQueue` at thread exit (via a single terminal finalizer outside
  `catch_unwind`), waking idle parents automatically. Finished-uncollected
  handles are retained for 15 min via a TTL reaper. Kill-switch:
  `SYNAPS_DISABLE_SUBAGENT_WAKE=1`. Covers start, resume, panic, timeout, and
  tokio-build-failure exit paths.
- **Runtime event system** — canonical `RuntimeEvent` frames added to the
  protocol layer; the engine centralizes event drain and wake policy; the TUI
  persists the subagent HUD across turns via registry reconciliation;
  cross-mode event continuation contract enforced with lint gates and
  integration tests.
- **Event reactor** — sessions broadcast runtime events with policy-gated
  continuation; RPC mode forwards events without auto-turning; chat mode wakes
  and continues turns on injected runtime events.
- **Auto-turn continuation** — agent reacts to runtime events instead of
  polling; auto-turn cap boundary enforced atomically; cross-mode races closed.

### Fixed

- **Extension secrets retained across restart (PR #64)** — resolved config
  (including user-supplied secrets) is now preserved when an extension process
  restarts, eliminating repeated secret prompts.
- **RPC socket path length fix (PR #64)** — runtime socket root shortened to
  stay within the OS 104-char `sun_path` limit; path revalidation added on
  client registration.
- **Prompt-injection stripping** — tab whitespace stripped from client prompts
  before registration to block injection via indentation.
- **Shutdown zombie stream timeout** — auto-turn reservations are not made on
  terminal error paths; abort is honored across auto-turn registration;
  recursive futures eliminated in auto-turn scheduling.

## [0.6.0] — 2026-07-11

The TUI modernization release. 112 commits, 6 waves of architectural work, two
major performance rewrites, and a complete modal/focus system overhaul.

### Added

- **ModalStack + FocusManager** — proper modal/pane lifecycle with stack-based
  routing, eliminating ad-hoc boolean flags (P7, 8 slices).
- **TuiClock** — deterministic time source for testable animations (P6.2).
- **Interaction tapes** — JSON record/replay for deterministic UI test
  scenarios (P6.4).
- **Headless test harness** — drives the real TUI dispatch surface without a
  terminal; bounded async executor for streaming scenarios (P6.1–P6.5).
- **TermCaps** — terminal capability detection via DA1 queries; gates
  edge-scrub, sync-output, and Kitty graphics on actual terminal facts (P16).
- **Namespaced extension theme tokens** — `ext.<id>.<token>` for per-plugin
  theming with per-part chrome overrides (P19).
- Discord invite link in README.

### Performance

- **Arc-share conversation messages (#128)** — per-turn history copy overhead
  reduced from 4,536 KB to 0 KB (−100%). Every history clone is now a pointer
  bump. 13 golden byte-gate fixtures protect prompt-cache prefixes.
- **Lazy transcript virtualization (#241)** — cold-resume renders reduced from
  1,000 to 21 (−97.9%), syntax highlights from 200 to 4 (−98.0%), first-frame
  RSS from 14.2 to 10.6 MB (−25.4%). ScrollAnchor + promote-on-touch model.
- **Combined real-world result:** 70.8 → 30.7 MB PSS (−57%) on a 1,189-message
  session.

### Changed

- **run() split (P12)** — `tui/mod.rs` reduced from 2,597 to 443 lines.
  Boot prologue → `run_setup.rs`, input dispatch → `dispatch.rs`, stream
  handlers → `stream_handler.rs`.
- **ViewInputs seam (T199.2)** — render-input boundary extracted, reconciling
  the view-model split after P7/P12.
- Secret-prompt handling folded into ModalStack (P7.8).

### Fixed

- Plugin-category settings panic + category-to-index mis-map (PR#60 review).
- Abort-path mutex ordering fix (PR#60 review).
- 18 pre-existing clippy lints resolved (#240).

## [0.5.1] — 2026-07-03

### Added
- **`synaps auth-broker` now supports TLS (HTTPS) via `--tls-cert`/`--tls-key` PEM flags.**
  When both flags are provided the broker binds with axum-server + rustls (rustls 0.23,
  no OpenSSL dependency) instead of plain HTTP.  A new bind-policy enforcer refuses to
  start on non-loopback addresses without either TLS or an explicit `--insecure-http`
  acknowledgement; the latter prints WireGuard-only guidance.  Startup validation parses
  the cert/key PEM before binding and fails fast with a readable error on bad files.
  New tests cover: policy matrix (7 cases), PEM validation (garbage cert, garbage key,
  cert-as-key, valid pair), file-path loading, and a real HTTPS integration suite
  (rcgen self-signed CA, reqwest with `danger_accept_invalid_certs`) checking /healthz
  and machine-auth enforcement over TLS.  (#156 subtask 6)
- **The runtime now retries when the model stops with `stop_reason=refusal`, up to a
  configurable bounded budget.** Previously a refusal terminated the turn silently —
  the user saw nothing and the agent stalled. The retry path resubmits the request
  with an escalating context nudge, caps attempts to avoid runaway spend, and surfaces
  the final refusal explicitly in the TUI if all retries are exhausted. Retry count and
  budget ceiling are tunable in config. (#188)

### Fixed
- **SECURITY — Two Anthropic OAuth vulnerabilities patched.**
  - **CSRF bypass in manual-paste login.** `parse_manual_input` previously accepted a
    bare authorization code (no `state` parameter) and the login task fell back to
    comparing `manual_state` against itself, silently nullifying the CSRF check. The
    bare-code path is removed; `manual_paste_to_callback` now returns `Some` only when
    both `code` and `state` are present in the pasted URL. Six unit tests cover the
    accept/reject matrix including bare codes, missing-state URLs, and malformed input.
  - **Non-atomic write in `ensure_fresh_token` could zero `auth.json`.** The old path
    held an `fs4` exclusive lock on the live file, truncated it in place, then wrote
    the new token — a crash between truncate and write completion left an empty
    `auth.json`. Because Anthropic rotates the refresh token on every refresh call,
    the zeroed state is unrecoverable. The fix: open `auth.json` read-only, drop the
    lock, perform the network refresh, then delegate the write to
    `save_provider_auth_at` in `storage.rs`, which uses a
    `auth.json.lock → auth.json.tmp → rename(2)` sequence (atomic on POSIX). A crash
    at any point leaves the pre-refresh credential intact. As a side effect this also
    fixes silent provider-data loss (#184): the old `AuthFile` reconstruction silently
    dropped any provider beyond `anthropic`/`openai_codex`; the read-merge-write path
    in `save_provider_auth_at` preserves all providers. Four regression tests added.
- **`login --provider` no longer wipes other providers' credentials.** The old
  `save_auth` whole-file overwrite dropped every provider not included in the current
  write. The bug was fixed by the `agent-core` extraction refactor; a regression suite
  (codex-then-anthropic ordering, reverse ordering, third-provider preservation,
  same-key upsert) has been added and verified RED against the pre-refactor
  implementation. (#159)
- **Spawned subagents now reliably enforce the 5-minute cache TTL policy.** Previously
  the three subagent spawn paths (oneshot / start / resume) only called
  `apply_auth_config`, so the 5m TTL was inherited by accident from `Runtime::new()`
  defaults — any change to the parent's cache config could silently propagate to
  short-lived spawns (~$0.23 wasted per 10-spawn fan-out on long-TTL parent configs).
  A new `apply_subagent_runtime_policy()` function is the single enforcement point
  called in all three paths, decoupled from whatever the parent runtime has set. (#110)
- **Extension tools are no longer missing on turn 1 in headless/pipe mode.** When
  input was piped to `synaps chat` (e.g. `echo "…" | synaps chat`), stdin was
  immediately ready and the first API request could fire ~350ms before extension
  processes finished registering their tools — the model never saw extension-provided
  tools on that turn. `discover_and_load()` is now awaited before the read loop starts,
  so every extension's tools are in the registry before any message reaches the API.
  The interactive TUI is unaffected. (Found while containerizing a single-tool agent.)
- **Three TUI safety bugs from the safety review.**
  - **Busy-spin on zero-size or erroring terminal** (HIGH). A `0×0` or `Err` return
    from `terminal_size()` hit a `continue` branch that skipped clearing
    `needs_redraw`/`force_redraw` and updating `last_draw`, causing the event loop to
    re-enter `should_draw()` at full CPU speed indefinitely. Both flags are now cleared
    and `last_draw` bumped before the `continue`.
  - **Char-boundary panic in `mask_key`** (MED). API keys containing non-ASCII
    characters (accented chars, emoji) caused a byte-index slice on the render thread
    to panic. `mask_key` now collects `chars()` and indexes by character position.
  - **Modal width overflow on narrow terminals** (MED). Fixed-minimum clamps on the
    secret-prompt modal, plugin editor, and picker could produce a modal wider than
    `area.width`. Each site now caps its lower bound to the available width before
    layout. A width-exhaustive test (0–200 columns) guards all three sites.
- **Tool-execution error messages no longer repeat "Tool execution failed:" twice.** Five
  call sites in `runtime/stream.rs` and `runtime/mod.rs` were wrapping errors that
  already carry the prefix via `RuntimeError::Tool`'s `Display` impl, producing doubled
  output like *"Tool execution failed: Tool execution failed: …"* in the TUI. The
  redundant format strings are removed; the TUI's `starts_with` sentinel is unaffected.
- **Stale truncation test fixed and `MAX_HOOK_OUTPUT` promoted to a public constant.**
  `after_tool_call_truncates_utf8_safely` was testing against the old 32 KiB cap after
  it was raised to 256 KiB — truncation never fired, leaving the test permanently green
  for the wrong reason. The constant is now `pub const MAX_HOOK_OUTPUT` in `events.rs`
  so tests anchor to the real value. The fixture is rewritten to straddle the cap with
  a 2-byte UTF-8 sequence and also asserts the leading slice is valid UTF-8 (proving the
  boundary logic never cuts through a multibyte char).
- **`TriggerConfig::default()` now correctly sets `debounce_secs = 3`.** `#[derive(Default)]`
  produced `debounce_secs = 0` (`u64::default()`), ignoring the `default_debounce()`
  function wired to the `serde` attribute. A TOML with no `[trigger]` table therefore
  got zero debounce, causing the file watcher to fire on every partial write instead of
  settling for 3 seconds. `Default` is now hand-written, matching the pattern already
  used by `SessionLimits`, `BootConfig`, and `HeartbeatConfig` in the same file.
- **Multibyte characters no longer panic the error humanizer.** `&trimmed[..200]`
  panicked when an emoji, CJK character, or smart quote straddled byte offset 200.
  The slice is replaced with `truncate_str(trimmed, 200)`, which walks back to the
  nearest valid char boundary before cutting.

### Testing
- **Integration tests for on-401 broker-token refetch added.** Three `wiremock`-style
  `axum` tests (via a new `SYNAPS_ANTHROPIC_BASE_URL` test seam in `ApiOptions`) cover:
  remote credential source retries once on 401 and succeeds; persistent 401 is terminal
  after exactly two upstream calls (no infinite loop); local credential source does not
  retry on 401. RED-GREEN verified against the live guard in `call_api_stream_inner`.
  (#157 subtask 9)

## [0.5.0] — 2026-06-30

### Added
- **Extensions can rewrite tool output before it enters history (`HookResult::Replace`).**
  An `after_tool_call` hook may now return a `Replace` action that substitutes the
  tool's output before it's appended to the conversation — enabling context
  virtualization, redaction, summarization, or any transform of what the model
  sees, implemented as an extension rather than baked into the core. Honored at
  **all 5** `after_tool_call` sites for consistent behavior across every tool path.
  - **Security — two-key gate.** Rewriting tool output is privileged: an extension
    must both declare the capability *and* be granted it; a single switch isn't
    enough to silently alter what the model reads. (From security review.)
  - **Audit trail.** Every `Replace` is recorded to a persistent audit log so
    output rewrites are accountable and inspectable after the fact.
  - **Docs.** The `replace` action and `tools.transform_output` are documented
    across the extension docs (hooks, permissions, protocol, contract), with a
    worked `replace_extension.py` fixture proving the path end-to-end.

### Changed
- **Oversized tool output now compresses before it truncates.** When a tool's
  output exceeds the buffer, the runtime first attempts to compress/condense it
  rather than hard-cutting the tail, so more of the useful signal survives instead
  of being lost to a blunt truncation. The preview remains a ~32KB prefix plus a
  marker (clarified in docs — it is a preview, not a hard cap).
- **Unambiguous plugin commands resolve by bare name.** A plugin command with no
  naming collision can be invoked directly (e.g. `/crush`) instead of requiring
  the fully-qualified `/plugin:command` form. Ambiguous names still require
  qualification.

### Internal
- **TUI layout layer hardened.** Migrated all 12 `Layout::split()` sites to the
  typed `.areas()` API (named bindings, compile-checked pane counts — a class of
  runtime index panics becomes compile errors) and extracted the main 6-pane
  layout into a single `AppAreas` function, removing duplicated height math that
  had to be kept in sync by hand. No behavior change — equivalence verified live.

## [0.4.0] — 2026-06-29

### Added
- **Shared credentials via a broker (`auth.remote_endpoint` + `synaps auth-broker`).**
  Many machines share ONE OAuth credential without copying it to each disk — both
  **Anthropic and OpenAI/codex** tokens route through the broker. On a client, set
  `auth.remote_endpoint` (+ `auth.machine_token`, or env `SYNAPS_AUTH_ENDPOINT` /
  `SYNAPS_MACHINE_TOKEN`) and it fetches short-lived access tokens from a broker
  instead of reading/refreshing the local `auth.json`. Clients hold only access
  tokens in memory — never a refresh token, never written to disk; the broker is
  the single refresher. Run the broker with `synaps auth-broker` on a trusted
  host (`--machine-token-file`, behind WireGuard or a TLS-terminating proxy).
  Closes the agentic-VM bootstrap: guests authenticate with zero credentials on
  their own disk.
  - **Security:** constant-time machine-token compare, provider allowlist,
    in-flight rate cap, refuses unauthenticated non-loopback start, graceful
    shutdown, redacting `Debug` on secrets, on-401 refetch+retry, clock-skew
    defense (`ttl_ms`), token validation, and a `systemd` unit at
    `deploy/synaps-auth-broker.service`.
  - **ToS:** intended for sharing one account across YOUR OWN machines. Sharing a
    subscription seat across users / a large fleet risks account suspension — use
    org/enterprise API keys at scale. See the README.

### Fixed
- **Flaky test isolation in `synaps-tui` (#137).** Config-env tests (config
  migration + plugin actions) raced on `SYNAPS_BASE_DIR`/`HOME` through two
  independent locks, causing intermittent failures in parallel `cargo test` runs
  only. Unified all config-env tests under one shared test lock; verified green
  across repeated parallel runs.

## [0.3.10] — 2026-06-24

### Added
- **Non-interactive provider login (`auth login --provider`)** — adds a `synaps auth login` subcommand with a `--provider <id>` flag for scripted/headless OAuth and API-key login. It dispatches to the existing provider handlers (e.g. `openai-codex` via `login_openai_codex`), so a login can be driven end-to-end without a TTY prompt. `synaps login` still runs interactively when no provider is given. This unblocks headless bootstrap flows (e.g. an agentic-VM guest that has to authenticate without a human at the keyboard). Covered by 8 unit tests in `cmd::login` (provider lookup, claude-first ordering, openai-codex resolution, relaunch arg/profile handling).

## [0.3.9] — 2026-06-23

### Added
- **Disable built-in tools via config (`disabled_tools`)** — add `disabled_tools = bash, ls` (comma-separated runtime names) to `~/.synaps-cli/config` to remove specific built-in tools from the registry at boot, so they're never offered to the model. Useful for locking down what an agent can do (e.g. a read-only or no-shell profile). Mirrors the existing `disabled_plugins` / `disabled_skills` options; unknown names are ignored.

### Changed
- **TLS now trusts both bundled *and* system CA roots** — 0.3.8 switched to bundled Mozilla roots (webpki) so HTTPS works on minimal systems, but that dropped pickup of custom/corporate CAs installed only in the OS trust store. HTTPS now trusts the *union*: the compiled-in Mozilla bundle **and** the system trust store. Bare containers still work (bundled roots), and enterprise/proxy/custom CAs are honored again (system roots). Both root sources are loaded explicitly on every HTTP client, so the behavior doesn't depend on dependency defaults. Verified: still completes TLS in a bare Alpine container with no system CAs, *and* trusts a custom CA present only in the system store.

### Fixed
- **Scroll restored after the casino (`/gamba`)** — returning from the GamblersDen mini-game left the terminal with mouse capture and bracketed paste disabled, so the scroll wheel (and paste) stopped working in the TUI. The terminal handoff now re-enables both on the way back, matching the initial setup.

## [0.3.8] — 2026-06-16

### Added
- **Static Linux binary (`x86_64-unknown-linux-musl`)** — releases now ship a fully static, musl-linked Linux build alongside the existing glibc one. Because musl is linked statically, the binary carries its own libc and depends on *nothing* on the host — it runs on Alpine, `scratch`/distroless containers, busybox, and older distros where a glibc build dies with `GLIBC_2.xx not found` or simply has no libc to link against. Verified end-to-end: the binary boots and completes a TLS handshake inside a bare Alpine container with no glibc and no system CA certificates.

### Changed
- **TLS trust now uses bundled Mozilla CA roots (webpki-roots)** — HTTPS previously trusted the *system* CA store (`rustls-tls-native-roots`), which reads `/etc/ssl/certs` at runtime. Minimal environments (Alpine, slim/scratch containers, bare CI images) often ship without `ca-certificates`, so every HTTPS call failed there with a certificate/"could not reach" error. The CA roots are now compiled into the binary, so HTTPS works out of the box on any system regardless of what's installed. This is what makes the static musl binary genuinely "runs anywhere." (Trade-off: a custom/corporate CA installed only in the system trust store is no longer picked up automatically.)

## [0.3.7] — 2026-06-15

### Added
- **Configurable streaming frame rate (`max_fps`)** — the TUI's streaming redraw rate is now a config knob. Add `max_fps = 144` (or `240`, or whatever your display runs) to `~/.synaps-cli/config`; default is `60`. Until now streaming redraws were hard-capped at ~10fps — a deliberate throttle from when each redraw rebuilt the whole transcript (O(n)). With 0.3.4's incremental cache (O(changed)) and 0.3.6's O(viewport) publish, a streaming frame is cheap, so the cap is now a real, tunable frame rate. Values are validated (1–1000) with a boot warning on bad input; user input (scroll/typing) always redraws immediately regardless of the cap.

## [0.3.6] — 2026-06-15

### Performance
- **Streaming render publish is now O(viewport), not O(transcript)** — each frame, the TUI built its render snapshot by deep-cloning the *entire* line buffer (every message, every span) just so the render thread could slice the ~one screenful it actually draws. On long sessions that per-frame full clone was the last cost standing between streaming and a flat 60fps. The visible window is now sliced on the publishing side, so the snapshot carries only the lines on screen — publish cost no longer grows with session length. Completes the streaming-render perf arc: 0.3.3 throttled rebuild *frequency*, 0.3.4 cut rebuild *cost* (O(changed messages)), and 0.3.6 removes the residual O(n) publish clone. Selection and scrolling are unchanged.

### Fixed
- **Scrolling and typing stayed smooth during streaming** — the 0.3.3 redraw throttle (~10fps during active turns) also throttled *your* input, so scrolling the transcript or typing while the agent streamed felt sluggish. User input now bypasses the throttle (immediate redraw on scroll/keypress) while streaming text stays throttled — responsive controls without giving back the streaming CPU win.

## [0.3.5] — 2026-06-14

### Fixed
- **Shell installer failed on systems without `xz`** — release tarballs shipped only as `.tar.xz`, but minimal environments (slim containers, bare CI images) lack `xz`/`xz-utils`, so extraction died with `xz: Cannot exec`. Release archives are now `.tar.gz` (gzip is universal), and the generated installer extracts with `tar xzf`.
- **`/gamba` did nothing on `.deb` installs** — the Debian package shipped only `/usr/bin/synaps`, omitting the `hidden` companion binary, so the casino command hit its "nothing here" path. The `.deb` now ships both binaries (parity with the tarball, Homebrew, and crates.io channels).

## [0.3.4] — 2026-06-14

### Performance
- **Incremental message render cache** — the TUI now re-renders only the message(s) that actually changed during streaming, instead of rebuilding the entire transcript on every delta. Per-frame render cost drops from O(transcript size) to O(changed messages), so main-thread CPU during streaming stays flat regardless of how long the session runs. Completes the streaming-render perf work begun in 0.3.3: that release throttled rebuild *frequency* (~60fps → ~10fps); this one cuts the *cost per rebuild*. The full-transcript renderer is retained as a test oracle.

## [0.3.3] — 2026-06-14

### Added
- **`night-city` theme** — a premium neon-noir palette (Cyberpunk / Blade Runner / Neuromancer accents on a near-black base). Strictly opt-in via `theme = night-city`.
- **Tool transcript overhaul** — per-tool colored gutter + glyph identity (bash / read / write / edit / grep / find / ls / subagent / ext), subtle per-tool panel backgrounds (input darker, output lighter), paired input→output ordering for parallel tool calls, and an `ok / timed out` status footer under each result. All themeable via new `tool_*` theme keys.

### Performance
- **Streaming redraw throttled ~60fps → ~10fps during active turns** (#131). The per-delta full `RenderModel` rebuild — which scales with session size — was the main-thread CPU cost; the spinner only needs ~10fps and deltas arrive faster than the eye reads. The idle/final frame still renders immediately, so end-of-turn state never lags.

### Fixed
- **Tool colors no longer leak across themes** — `tool_*` accents now derive from each theme's *own* palette (only `night-city` carries the neon set), and the no-config default theme is unchanged. Pick `dracula` and the tool gutters look like dracula, not Night City.
- **Thinking spinner could spin forever** on an empty thinking step — the placeholder is now dropped when the agent produces text/tools or the turn ends. A real model `…` is preserved via a sentinel so it's never mistaken for the placeholder.

## [0.3.2] — 2026-06-14

### Fixed
- **`synaps.log` was silently dead** — after the A3 split the tracing `EnvFilter` only enabled `synaps_cli=debug`, but the code now emits from `agent_core` / `agent_engine` / `agent_tui` targets. With `RUST_LOG` unset (the default) every log line was filtered out. Added the three crate targets to the filter.
- **Version header showed a bogus `<hash>-dirty` on source-tarball installs** — `build.rs` shelled out to `git` and trusted whatever repo it found; AUR/Homebrew extract the source *inside* the package's own git checkout, so it baked an unrelated commit + a spurious `-dirty`. Now it only trusts git when its repo root **is** the synaps workspace root; any packaged build (AUR / Homebrew / crates.io) shows `vX.Y.Z · release` instead. CI-built release binaries still carry the real commit.
- **Empty `end_turn` could misclassify as a silent-stop error in the default (telemetry-off) config** — `has_stop_reason` was derived from a telemetry-gated field. Now captured unconditionally. (#130 follow-up)
- **In-stream API error bodies reached the screen unsanitized** — a hostile/MITM endpoint could inject terminal escape sequences via an `error` event message. Error text is now sanitized like notices.
- **Mid-stream transport drops are now retried** through the unified retry budget instead of hard-failing the turn.
- **`build.rs` `-dirty` no longer triggers on untracked files** (`--untracked-files=no`); SSE line buffer gained an 8 MiB hard cap against a no-newline OOM; telemetry records now carry the real retry attempt number.

### Changed
- **crates.io publish job** runs with verification enabled and keys idempotency off the process exit code (not log grep), so a genuine publish failure fails the release loudly instead of silently skipping a crate.

### Docs
- User + contributor docs (README, AGENTS, in-app `/help`, and the 36-page wiki) cross-checked against the code and refreshed for the 0.2→0.3 / A3 workspace reality.

## [0.3.1] — 2026-06-14

### Fixed
- **`cargo install synaps` from crates.io was broken in 0.3.0** — after the A3 workspace split, `synaps-engine` embedded its help data via `include_str!("../../../assets/help.json")`, a file at the *workspace root, outside the crate*. `cargo publish` only packages files inside the crate, so the published `synaps-engine`/`synaps` 0.3.0 could not compile (`No such file: assets/help.json`). The asset now lives inside the crate at `crates/agent-engine/assets/help.json`, and the crates.io publish job runs **with verification** (no `--no-verify`) so this class of packaging bug is caught before the permanent upload. Binary installs (GitHub release, Homebrew, AUR, shell installer) were never affected — they bundle the full workspace. The broken 0.3.0 crates are yanked.

## [0.3.0] — 2026-06-13

### Added
- **Workspace architecture split (A3)** — the monolith is now three library crates (`agent-core`, `agent-engine`, `agent-tui`) behind the `synaps` binary. Cleaner boundaries, faster incremental builds, independent test surfaces. No user-facing CLI changes.
- **Dedicated render thread** — the terminal is driven from its own thread off an immutable `RenderModel` snapshot, decoupling draw latency from the event loop and closing a class of resize/teardown races. The signal watchdog is retired now that rendering is isolated.
- **`/stats` command** — per-session token + cost receipt with a cache-split footer.
- **`/context` command** — inspect live context-window usage.
- **Configurable prompt-cache TTL (`cache_ttl` config key)** — `5m` (default, unchanged behavior), `1h`, or `hybrid` (1h on the stable tools/system prefix, 5m on the per-turn message tail). Long-gap sessions (> 5 min between turns) can keep their cache warm instead of paying full input price every turn. Invalid values fall back to 5m with a boot warning. Spec: `docs/specs/cache-ttl-spec.md` (v4)
  - Pricing is TTL-aware: 1h cache writes billed at 2.0× input (5m stays 1.25×); when the API reports no 5m/1h split, aggregate writes are billed at the 5m rate (fail-cheap)
  - `extended-cache-ttl-2025-04-11` beta header sent only on API-key auth — 1h is live-verified working bare over OAuth, whose beta set is left untouched
  - Silent-downgrade detector: if 1h is configured but the account never honors it, a one-time-per-session notice fires; the configured mode is never auto-flipped
  - RPC protocol: `agent_end.usage` gains optional `cache_creation_5m` / `cache_creation_1h` fields (omitted when unknown — additive, existing consumers unaffected); same split flows through server-mode `Usage` messages and subagent aggregation
- **`/model <name>` and `/thinking` persist to config** — in-session changes survive restarts.
- **Paste while streaming** — input can be pasted mid-turn without dropping characters.
- **Build commit in the TUI header** — the version now shows the exact git commit the binary was built from (e.g. `v0.3.0 · 88e08e0`), with a `-dirty` marker for builds from a modified tree.

### Changed
- **Honest billing** — reported cost now reflects exactly one Usage event per request and TTL-aware cache-write pricing. Figures will differ from 0.2.1 (more accurate, not more expensive).
- **Signal shutdown overhaul** — SIGINT/SIGTERM handling rebuilt around the real root causes: clean teardown ordering, bounded budgets, and no watchdog.

### Fixed
- **The "stopping" bug (#130)** — in large conversations the agent could silently end a turn after running tools, never landing the synthesizing reply. Anthropic delivers some failures (e.g. `overloaded_error`) as an in-stream `error` event under a 200 response; the SSE parser had no `error` arm and dropped it, leaving an empty stream that was treated as a clean end-of-turn. The parser now surfaces these as visible, actionable errors; an empty model response is never swallowed; and the retry budget is unified so HTTP 5xx, transport drops, and in-stream errors all draw from one policy (429 keeps its dedicated budget). Prompt caching is unaffected — retries re-send the byte-identical request, hitting cache.
- **Cache-TTL usage split was read from the wrong SSE event** — live `message_delta` frames carry only the aggregate; the 5m/1h breakdown arrives on `message_start`. The split is now captured at `message_start` with a delta-arm fallback, restoring telemetry split keys, the downgrade detector, and correct 1h write pricing in streaming sessions.
- **Signal delivery + shutdown** — busy-loop and unkillable-process on a dead PTY fixed (three-layer); SIGINT clean-exit path restored.
- **Toast renderer panic** on small-terminal resize (`min > max`).
- **Idle logo gradient** frozen until the first keystroke.
- **Retry backoff** is now header-aware (honours `retry-after`/reset) with a higher 429 budget.
- **`/model`, `/thinking`, `/compact` side effects** now run on the live engine dispatch path.
- **Server-mode clients** now receive `Notice` events.

### Performance
- **Boot:** `--continue` no longer parses every session file (~11s → ~1s); the skills fs-walk moved off the async runtime; `plugins.json` read hoisted out of the extension-load loop.
- **Sessions:** `/sessions` reads headers + recent-only instead of parsing 76MB; `save_chain`'s 76MB collision scan dropped.
- **Runtime:** request body serialized once across retries; `sanitize_thinking_blocks` O(N²) → single tail pass.
- **TUI:** dirty-checked widget events killed the ~30% idle CPU burn (#119); heavy `App` structures Arc-projected; `/extensions` audit bounded to a tail read.

## [0.2.1] — 2026-06-12

### Fixed
- **AUR build failure on LTO-enabled systems** — the rustls migration (0.2.0) introduced `ring`, whose C/asm objects are GCC-LTO-incompatible with `rust-lld`: makepkg's `-flto=auto` produced bitcode the linker can't read, failing every `ring_core_*` symbol. PKGBUILD now sets `options=(!lto)`; stale `openssl` runtime dependency dropped (TLS is rustls since 0.2.0). Binaries unchanged from 0.2.0.

## [0.2.0] — 2026-06-12

### Performance
- **Typed SSE pipeline — per-token DOM allocation eliminated** — the streaming hot loop no longer builds a `serde_json::Value` per event
  - New `runtime/sse.rs::SseLineBuffer` — zero-copy line buffering: lines borrowed as `&str`, memchr (SIMD) newline search, O(1) read-cursor advance with periodic compaction (was two copies + an O(n) drain per line); UTF-8 splits across chunk boundaries handled by construction, with an exhaustive every-offset re-chunking test suite
  - Typed `AnthropicEvent` wire model with `Cow<'a, str>` borrowing — text deltas borrow from the line buffer on the escape-free fast path, own only when JSON escapes force decoding
  - `ParseState` + `process_event` consolidate the three parse sites (main loop, tail-flush, end-of-stream finalize) into a single write path — duplicate-site drift now structurally impossible; 15 behavioral seam tests pin the contract
- **Dirty-flag render loop + streaming redraw coalescing** — the TUI burned a full core during streaming (unconditional full-frame draw on every 16ms tick and every SSE delta); `needs_redraw` flag draws only on actual state change, idle costs zero draws
- **Streaming raised 30→60fps** — redraw coalescing throttle tightened now that frames are cheap
- **Draw-path allocation elimination** — viewport `Paragraph` moves the line Vec instead of deep-cloning every frame; ASCII-art rendering collapses same-style runs from one Span-per-char to one Span-per-line; per-frame version `format!` → `concat!` const
- **`mem::take` at session resume** — `rebuild_display_messages` no longer deep-copies the entire message history (potentially MBs) to dodge the borrow checker
- **Cache strategy: sliding-4 → single-last** — one stationary `cache_control` marker on the last message replaces ~57 lines of sliding-breakpoint logic
  - Bench evidence: equivalent hit rate (96–97% both strategies); live-verified 99% hit on warm turn
  - Prefix-invalidation bug class (mutating old markers) eliminated by construction; 5 new unit tests on a previously untested function

### Fixed
- **SSE double-emit on partial final line** — when the final `content_block_stop` arrived without a trailing newline, the tail-flush pushed the block but left `in_thinking`/`in_tool_use` set, so the end-of-stream flush pushed it again — duplicated content block sent to the model on the next turn
- **PTY zombie reaping** — `PtyHandle::Drop` killed the child but never `wait()`ed; every timed-out or dropped shell session left a zombie. Now reaped with bounded-retry `try_wait()` (all other child-process sites already used `kill_on_drop`)
- **Extension crash-loop health lied** — `restart_count` reset on successful handshake, so an extension that initialized fine and died on the next request never hit the exhaustion limit and reported Running. Consecutive-failure counter now resets only when the restarted process actually serves a call; new `total_restarts` (never reset) feeds health so recovered extensions report Degraded
- **Integration test rot from `env_clear`** — security-hardened extension spawns silently broke 20+ test fixtures parameterized via env vars; fixtures moved to argv parameters, plus poison-cascade and parallel-env-race cleanup — full suite green, 3 consecutive runs
- **Hardcoded Claude Code identity removed from API preamble** — replaced with a configurable `identity` config key + proper SynapsCLI default
- **Dotted (namespaced) config keys exempt from unknown-key warnings**

### Added
- **claude-fable-5 support** — known-models entry with adaptive thinking, pricing ($10/$50 per MTok), and 1M context opt-in
- **Telemetry module** — structured per-request API records: `TelemetryLevel` (off/basic/full), usage with cache TTL breakdown, rate-limit headers, cache-diagnosis records; JSONL writer to `~/.cache/synaps/api-log.jsonl` (0600 + `O_NOFOLLOW`), wired into config keys and the Anthropic SSE stream
- **Cache strategy benchmark suite (`bench/`)** — 21 tool-heavy questions with deterministic outcomes across 4 swappable breakpoint strategies (none / single-last / last-3 / sliding-4); per-turn JSONL logging of tokens, cache read/write, hit %, cost, latency; `compare.py` for side-by-side runs
- **`synaps completions <shell>`** — shell completions via clap_complete (bash, zsh, fish, elvish, powershell)
- **First-run banner** — boot with no OAuth, no `ANTHROPIC_API_KEY`, and no provider keys shows a getting-started banner with the three setup paths instead of a silent TUI

### Changed
- **reqwest 0.11 → 0.12 — duplicate HTTP stack collapsed** — reqwest 0.11 was the sole consumer of hyper 0.14/http 0.2/h2 0.3 alongside axum's hyper 1.x; the old stack (plus native-tls/OpenSSL) is gone, TLS is now rustls with native root certs — explicit in the manifest, smaller binary, zero source changes
- **Humanized API + network errors** — raw JSON dumps and reqwest debug strings replaced with actionable text (529 → "overloaded, wait", 401 → "run synaps login", context overflow → "run /compact"); retry notices ("⏳ API error, retrying…") are now display-only system lines instead of fake assistant content persisted into session history
- **Input recovery on stream error** — when a stream dies after retries, the user's popped message is restored to the input box instead of silently destroyed
- **Config parse warnings with did-you-mean** — unknown keys suggest corrections via levenshtein (`modle` → did you mean `model`?); unparseable values warn and fall back to defaults instead of silently misbehaving
- **Login/status polish** — token-refresh errors now say `synaps login` (was a nonexistent command); `synaps status` refreshes the OAuth token before the request instead of 401ing on expired tokens; `--help` rewritten with real about text and `--profile` documented

### Earlier in this cycle
- **Engine refactor + `chat` headless mode** — `daemon`, `run`, and `client` subcommands deleted; `chat` is now fully-featured headless mode with MCP, extensions, skills, sessions, compaction, and the event bus (same engine as the TUI, stdin/stdout rendering)
  - New `engine/` module: `setup.rs` (boot), `commands.rs` (headless slash commands), `stream.rs` (StreamEvent consumer), `session.rs` (ConversationState)
  - `chatui/` module deleted — `tui/` is the sole frontend
  - New `pricing.rs` — centralized Anthropic pricing (Opus/Sonnet/Haiku) with cache billing support
  - New `harbor/synaps_agent.py` — Terminal-Bench integration agent
  - Clippy CI added (`cargo clippy --all-targets` gates PRs)
  - Published on crates.io as `synaps` (v0.1.x); available via `cargo install synaps`, AUR (`yay -S synaps`), Homebrew, and GitHub Releases
- **Path B Phase 6 — The Big Move (extension contracts)** — synaps-cli core no longer contains whisper-specific code; the local-voice plugin owns it
  - Deleted `src/voice/{models,download,rebuild}.rs` (whisper.cpp catalog, HuggingFace downloader, cmake-rebuild orchestrator)
  - Slimmed `src/voice/discovery.rs` from ~400 LOC to ~190: only `discover()` / `discover_in()` / `DiscoveredVoiceSidecar` remain; `read_build_info`, `detect_host_backend`, `probe_*` are gone (callers use the Phase 5 `info.get` cache instead)
  - Deleted in-core `/voice models|help|download|rebuild` action arms and parsers — those subcommands now route through the plugin via the Phase 2 interactive command contract; missing-plugin case errors with a clear message
  - Deleted in-core whisper download UI: `App.{download_progress, download_filename, download_rx, voice_download_in_flight, model_browser_selected, cached_voice_compiled_backend}` plus `start_download` / `on_download_progress` / `on_download_complete` and the `download_change` event-loop arm; the sticky progress widget now exclusively renders generic `extensions::active_tasks::ActiveTasks` (Phase 3)
  - Deleted `EditorKind::{ModelBrowser, WhisperModelPicker}`, `ActiveEditor::ModelBrowser`, `ModelBrowserRow`, `model_browser_rows`, `whisper_model_options`, `render_model_browser`, `render_download_progress_line`, plus the `voice_stt_model` / `voice_stt_backend` / `voice_language` setting definitions — the plugin replaces them via the Phase 4 settings categories contract
  - **Migration shim:** on first launch, legacy global voice config keys (`voice_stt_model_path`, `voice_stt_model`, `voice_stt_backend`, `voice_language`) are copied into the plugin namespace `~/.synaps-cli/plugins/local-voice/config` if the destination is empty; legacy keys remain in place for safety. Reads at runtime prefer the plugin namespace and fall back to the legacy global key with a deprecation warning.
  - Net change: `~−2,400` LOC removed from synaps-cli core; behaviour preserved when the local-voice plugin is installed
- **Phase 2 — Extensions Capability Platform** — extensions are now first-class citizens
  - Slash command extension contract (`commands` in plugin manifest)
  - Settings panel extension contract (`settings` in plugin manifest)
  - Keybind extension contract (User-tier binds via plugin manifest)
  - Model-provider extension contract — extensions can register OpenAI-compatible providers as full agentic backends with tool-call support
  - Capability discovery + permission gating per extension
  - Slices P–W complete; 836 tests green (682 lib + 154 bin)
- **Voice dictation** — toggle-driven mic capture wired to the input buffer
  - `/voice` slash command with subcommands: `models`, `download <id>`, `help`, `rebuild [backend]`
  - Configurable toggle key — defaults to F8; supported: F8, F2, F12, C-V, C-G (Ctrl+Shift and Ctrl+Alt are unreliable in terminals)
  - Toggle-only flow: press once → start listening (🎤 listening pill), press again → stop, transcribe, append to input
  - VAD-aware: final transcripts during an armed session insert text without disarming
  - Settings → Voice category: toggle key, language cycler (14 langs), STT model, STT backend
  - `voice_language` cycler: `auto / en / es / fr / de / it / pt / nl / ja / zh / ko / ar / hi / ru`
  - Hot-reload keybind on settings save — no restart required
  - Kitty keyboard protocol enabled for reliable F-key + modifier capture
  - Voice sidecar lives in the `local-voice-plugin` (synaps-skills repo) — synaps core stays voice-free
- **Whisper model manager** — discover, download, switch models in-app
  - 10-entry catalog hard-coded in `src/voice/models.rs`: tiny / base / small / medium / large-v3 / large-v3-turbo + `.en` variants, with real SHA256s from HuggingFace
  - `/voice models` renders an installed/uninstalled table
  - `/voice download <id>` — streaming download with atomic `.partial → rename` install, SHA256 verification, cancellable, single-in-flight
  - `EditorKind::ModelBrowser` — Settings → Voice → STT model browses the catalog inline, Up/Down to nav, Enter installs-or-selects
  - Inline footer download progress while a model fetches
  - Models live under `~/.synaps-cli/models/whisper/`
- **Whisper backend selection** — pick CPU / CUDA / Metal / Vulkan / OpenBLAS or auto-detect
  - `voice_stt_backend` cycler in Settings → Voice
  - `auto` probes the host (`nvcc`, `vulkaninfo`, `pkg-config`, target-os) and picks the best available
  - "Current build: <backend>" annotation surfaces the sidecar's compiled feature set
  - ⚠ rebuild annotation when the selected backend differs from the compiled one
  - `/voice rebuild [backend]` invokes `local-voice-plugin/scripts/setup.sh --features <backend>` and streams build output as System rows
  - Sidecar reports its build via `--print-build-info` (JSON: `{backend, features, version}`)
- **Chat UI rendering polish**
  - System / Error messages now split on `\n` and word-wrap on each sub-line (same path as User / Text)
  - Tab-aware soft wrap: continuation rows indent under the last-tab anchor column (4-col tab stops); safety clamp falls back to leading-space indent if the anchor exceeds 60% of width
  - Fixes `/voice help`, `/chain ls`, `/keybinds`, plugin command output rendering
- **Extension System** — process-based JSON-RPC hooks (before_message, before_tool_call, after_tool_call, on_session_start, on_session_end)
  - Tool-specific filtering: hooks can target specific tools
  - Context injection via HookResult::Inject
  - Permission-gated with 6 permission types
  - Drop-in plugin support
  - Silent loading (only show failures)
- **Watcher notify_inbox hook** — event bus notification on agent completion
  - Config option: `[hooks] notify_inbox = true` in watcher agent config
  - Drops JSON events into `~/.synaps-cli/inbox/` when agents complete
  - Works in both 'once' and 'deploy' modes
  - Event payload includes agent name, session number, elapsed time, exit code, timestamp
- **Table rendering improvements**
  - Cells wrap instead of truncating with ellipsis
  - Inline markdown (bold/italic/code) rendered in table cells
  - Smarter column shrinking — preserves narrow columns
- **Structural refactoring** — improved code organization
  - `catalog.rs` → `catalog/` directory with per-provider modules
  - `palettes.rs` → `palettes/` directory with per-palette files
  - `tools/subagent*.rs` → `tools/subagent/` directory
  - `tools/tests.rs` → distributed inline test modules per tool
  - `runtime/api.rs` split into `api.rs` + `api_sync.rs` + `request.rs`
  - `chatui/mod.rs` helpers extracted to `helpers.rs` + `lifecycle.rs`
- **UTF-8 char boundary panics** — multiple fixes for multi-byte character handling
  - Hook output truncation now finds valid char boundaries
  - Bash output highlighter fixed for emoji/CJK characters
  - Additional edge cases found by PR review
- **Hook system improvements**
  - Handle HookResult::Block in before_message hook
  - Set tool_runtime_name in all before_tool_call hook paths
  - Track truncation explicitly in bash tool instead of string matching

### Added
- **Multi-Provider Runtime** — OpenAI-compatible provider engine
  - 17 providers: Groq, Cerebras, NVIDIA NIM, OpenRouter, Google AI Studio, DeepInfra, HuggingFace, Fireworks, Hyperbolic, Scaleway, SiliconFlow, Together, Chutes, Codestral, Perplexity, OVHcloud, + Local (Ollama/LM Studio/vLLM)
  - 55+ models cataloged with tier ratings (S+/S/A+/A/B)
  - `provider/model` shorthand: `/model groq/llama-3.3-70b-versatile`
  - SSE streaming with tool calling across all providers
  - StreamDecoder with HashMap-based tool call accumulation
  - Anthropic↔OpenAI message/tool translation layer
  - Provider router in `api.rs` — model prefix routes automatically
  - Config: `provider.<name> = <key>` in `~/.synaps-cli/config`
  - Env var fallback: `GROQ_API_KEY`, `CEREBRAS_API_KEY`, etc.
  - Local model support: `provider.local.url = http://localhost:11434/v1`
- **`/ping` command** — health-check all configured provider models
  - Non-blocking, results stream in live as each model responds
  - Shows ✅/❌/⏳/🔒/⌛ with latency per model
  - Results cached for model picker display
- **Settings → Providers** — TUI panel for API key management
  - View all 17 providers with key status (✅ set / ⬚ not set)
  - Enter to set/update key, d/Del to clear
  - Key masking (last 4 chars only)
  - Local endpoint URL editing
  - Press `p` to ping all models
  - Scrollable list with overflow indicators
- **Settings → Model Picker** — expanded to show provider models
  - Models grouped by provider with headers (── Groq ──, etc.)
  - Only shows providers with keys configured
  - Header rows are unselectable (skip on navigation)
  - Health status shown when ping data available
- **App starts without Anthropic credentials** — users with only provider keys can boot the TUI and use free models
- **Session Naming** — `/saveas <name>` aliases for sessions
  - Name format `[a-z0-9-]{1,40}`, validated and collision-checked
  - `/saveas` (no arg) clears the name
  - `synaps --continue <name>` resolves session names
  - `/sessions` shows `[@name]` tags on named sessions
- **Chain Naming** — `/chain name/list/unname` bookmarks for compaction lineages with auto-advance
  - `/chain name <name>` bookmarks the current session's lineage
  - `/chain list` shows all named chains (`*` marks active)
  - `/chain unname <name>` removes a bookmark
  - `/chain` (no args) shows lineage + "bookmarked by: @name" if present
  - Chain pointers stored at `~/.synaps-cli/chains/<name>.json`
  - On `/compact`, chain pointers auto-advance to the new session
- **Unified Session Resolution** — `resolve_session()`: chain name → session name → partial ID, used by `--continue` and `/resume`
  - Shared by `synaps --continue`, `/resume`, and server `--continue`
  - Resolution path surfaced as a system message (`↳ resolved via chain 'foo'` / `↳ resolved via name 'bar'`)
  - `--continue` value_name changed from `SESSION_ID` to `NAME_OR_ID`
- **Event Bus** — universal message ingestion for agent sessions
  - `synaps send` CLI command with atomic file writes
  - inotify inbox watcher via `notify` crate (spawn_blocking, non-blocking)
  - Priority EventQueue with severity ordering (Critical→front, High→after)
  - `tokio::sync::Notify` for instant TUI wake on event push
  - Events auto-trigger model turns when agent is idle
  - Events buffer during streaming via `pending_events`, flush on completion
  - Styled TUI event cards with severity icons (🔴🟠🟡🔵)
  - XML-wrapped event format with prompt injection hardening
  - 256KB file size cap, symlink guard, 0700 permissions
- **Reactive Subagents** — dispatch, poll, steer, collect
  - `subagent_start` — spawn and return handle_id immediately
  - `subagent_status` — non-blocking progress snapshot
  - `subagent_steer` — inject guidance mid-flight via steering channel
  - `subagent_collect` — non-blocking result check
  - `subagent_resume` — restart timed-out agents (stub)
  - `SubagentHandle` with shared `RwLock<SubagentState>`
  - `SubagentRegistry` with cleanup_finished on stream Done
  - Abort cancels all running reactive subagents
  - Thread handles stored for graceful shutdown
  - 13 unit tests for handle + registry
- **Chain Sessions** — `/compact` creates linked child session
  - Old session preserved on disk with `compacted_into` forward link
  - New session starts with `parent_session` back link
  - `/chain` command walks the session lineage
  - System prompt included in compaction summary
  - Configurable compaction model (defaults to Sonnet)
  - ModelPicker for compaction model in settings
  - Non-blocking compaction with spinner animation
  - Compacted summary hidden from TUI display
  - Message queuing during compaction
- **`respond` tool** (stub — returns honest failure until wired)
- **`send_channel` tool** (stub — returns honest failure until wired)
- **`/status` command + `synaps status` subcommand**: check account usage (5-hour, 7-day, Sonnet) with progress bars and reset countdowns. Hits OAuth usage API.
- **`/compact` slash command**: summarize & compact conversation history when context gets long
  - Structured checkpoint format (goals, progress, decisions, file ops, next steps)
  - Iterative compaction — re-compacting merges new work into existing summary
  - File operation tracking (read/write/edit paths preserved across compactions)
  - Custom focus instructions via `/compact <focus>`
  - Uses dedicated low-effort API call (no tools, summarization system prompt)
- **`context_window` setting wired to API**: `200k` (default) omits beta header; `1m` sends `context-1m-2025-08-07` on supported models (Opus 4.6+, Sonnet 4.x); previously was UI-only display cap
- **Claude Code marketplace compatibility**: probe both `.synaps-plugin` and `.claude-plugin` layouts, `${CLAUDE_PLUGIN_ROOT}` substitution in skill bodies
- **Plugins subdir sources and cascade uninstall**: install from subdir-based plugin repos, cascade-remove plugins when their marketplace is deleted
- **Settings → Plugins marketplace overlay**: "Open Plugin Marketplace" action row in Settings, opens plugins modal as nested overlay
- **Hidden binary**: GamblersDen bundled as `hidden` binary alongside `synaps`
- **Single binary architecture**: all binaries consolidated into `synaps`
  - `synaps` (no args) = TUI (was `chatui`)
  - `synaps chat` = fully-featured headless mode (MCP, extensions, skills, sessions)
  - `synaps server` = WebSocket API (was `server`)
  - `synaps agent` = headless worker (was `synaps-agent`)
  - `synaps watcher` = supervisor (was `watcher`)
  - `synaps login` = OAuth (was `login`)
  - `synaps send` = push events into a running session
  - `synaps status` = check account usage
  - (Removed: `run`, `client`, `daemon`)
- **Live theme preview in /settings**: scroll themes to preview, Enter confirms, Esc reverts
- **Theme hot-reload**: `/theme <name>` applies instantly without restart (ArcSwap)
- **Settings picker scroll**: theme/model picker scrolls with cursor
- **Adaptive thinking for Opus 4.7+**: `{type: "adaptive", display: "summarized"}` with effort mapping (xhigh/high/medium/low/adaptive)
- **Model-agnostic context window**: bar denominator adapts per-model (1M Opus 4.7, 200K Sonnet/Haiku)
- **Per-turn context tracking**: usage bar shows actual request size, not cumulative cost
- **Effort parameter**: thinking depth on adaptive models controlled via `output_config.effort`
- **"adaptive" thinking option**: new cycler value in `/settings` — lets model decide thinking depth
- **Tab-cycle for slash commands**: `/s` + Tab cycles through sessions → settings → system
- **Streaming command guard**: known slash commands no longer leak into model stream as steering
- **Usage log opt-in**: `SYNAPS_USAGE_LOG=1` writes to `~/.cache/synaps/usage.log` (0600, O_NOFOLLOW)
- **Opus 4.6 in model picker**: was missing from `/settings` model list
- **`settings` + `plugins` in tab-complete**: were missing from `BUILTIN_COMMANDS`
- **Plugin Keybinds** — plugins declare custom keyboard shortcuts in `plugin.json`
  - `KeybindRegistry` with parser, matching, and conflict resolution
  - Key notation: `C-x` (Ctrl), `A-x` (Alt), `S-x` (Shift), `F1`–`F12`, special keys
  - 4 action types: `slash_command`, `load_skill`, `inject_prompt`, `run_script`
  - User overrides via `keybind.*` in config — override or disable plugin binds
  - Priority: core > user > plugin (core binds never overridable)
  - `/keybinds` command shows all registered binds with source attribution
  - 23 unit tests for parser, registry, conflicts, overrides
- **Plugin Agent Namespaced Resolution** — `subagent(agent: "dev-tools:sage")` resolves plugin agents via `plugin:agent` syntax
  - Searches `plugins/<plugin>/skills/*/agents/<agent>.md`
  - Input validation, path traversal protection, ambiguity detection
  - Updated error messages to mention `plugin:agent` syntax
- **Mouse Text Selection & Clipboard** — left-click drag to select text in chat area
  - Right-click with selection → copy to system clipboard
  - Right-click without selection → paste from clipboard
  - Singleton clipboard thread (no thread-per-copy accumulation)
  - Paste suppression with 150ms TTL (prevents terminal double-paste)
  - Selection highlight via `Block::inner()` computed content rect
  - Theme-aware highlight color

### Fixed
- **Empty thinking/text blocks rejected by API** — fixed two related 400 errors that could permanently brick a session:
  - `messages.N.content.M.thinking: each thinking block must contain thinking` — streaming accumulator (`runtime/api.rs`) was pushing thinking content blocks even when no `thinking_delta` arrived (only a signature, or stream cut off). Now skipped at all three accumulation sites (mid-stream, tail buffer, post-loop fallthrough).
  - `messages: text content blocks must be non-empty` — defensive sanitizer (`runtime/helpers.rs::sanitize_thinking_blocks`) added; runs on every outbound API call from both `call_api_stream_inner` and `call_api`. Strips empty `thinking`, `redacted_thinking.data`, and `text` blocks; drops assistant messages whose entire content gets stripped; merges resulting consecutive same-role messages to preserve Anthropic's strict role-alternation rule. Auto-heals sessions persisted before the streaming fix landed.
  - 9 unit tests covering the drop-and-merge cases.
- **Config file permissions** — now 0600 (was 0644, world-readable with API keys)
- **API key masking** — shows last 4 chars only (was showing first 8 + last 4)
- **ProviderConfig Debug** — custom impl redacts `api_key` as `[REDACTED]` in logs
- **Provider base URLs** — corrected siliconflow (.com→.cn), chutes (→llm.chutes.ai)
- **Dead models removed** — groq/llama-3.1-70b, groq/qwen-qwq-32b, groq/gemma2-9b (all decommissioned)
- **Google stream_options** — skip `include_usage` for googleapis.com (rejects it)
- **Tool→user message ordering** — insert space-content assistant between tool result and user message for strict providers
- **Finish-frame tool call dedup** — NVIDIA sends final argument chunk with finish_reason; was being dropped as "resend"
- **Model ID extraction** — health prefix (✅ 253ms) no longer embedded in model string sent to API
- **`/status` on non-Anthropic** — shows friendly message instead of crashing
- **"Calling Claude..."** — now shows actual model name in `synaps run`
- **Paste in settings** — `Event::Paste` now handled in API key, text, and custom model editors
- **Missing provider key** — `/model sambanova/llama` with no key shows clear error instead of silent Anthropic misroute
- **UTF-8 truncation panic** — `bash` and `shell` output truncation now finds valid char boundaries before truncating, preventing crash on multi-byte characters (emoji, CJK)
- **Zero-width terminal panic** — markdown word-wrap `chunks(0)` crash on rapid tmux pane resize, clamped to `.max(1)`
- **Local model connection** — friendly "is Ollama running?" instead of raw TCP error
- **`/help` updated** — mentions provider/model syntax and /settings for key management
- **`ping_print` lifecycle** — resets after all results arrive via pending counter
- **MCP tool name causes 400 errors** — Anthropic rejects `mcp_` prefixed tool names (rate limit pool misrouting). Renamed `mcp_connect` → `connect_mcp_server`, tool prefix `mcp__server__tool` → `ext__server__tool`.
- **`/saveas` on empty sessions** — `save_session()` bailed on empty `api_messages`, so the name never persisted. Now calls `session.save()` directly.
- Compaction no longer overwrites original session (loads from disk)
- Event content sanitized against prompt injection (XML tags, case-insensitive)
- Atomic inbox writes (.json.tmp → .json rename)
- inotify watcher runs on spawn_blocking (no longer starves tokio runtime)
- Events during streaming buffered and flushed after MessageHistory
- Spurious auto-triggers prevented by event_received guard
- push() calls notify_one() (was missing — events silently queued)
- Session save ordering: new session saved before old session updated
- chars().count() moved outside lock scope
- High-priority event FIFO ordering (was LIFO among Highs)
- Queue-full events left in inbox for retry (not silently dropped)
- push_priority logs evicted event ID
- **Session file corruption**: atomic writes via write-to-tmp then rename
- **Tool input parse errors surfaced to model**: malformed tool_use JSON no longer silently falls through to empty input; model sees `invalid tool input JSON: ...` and can self-correct
- **Custom theme crash**: `unreachable!()` in draw replaced with graceful fallback colors for non-Rgb themes
- ASCII logo alignment: use unicode display width for consistent centering
- 'default' theme missing from settings picker
- Context bar pinned at 100% after 2-3 turns (was using cumulative tokens / hardcoded 200K)
- Thinking blocks invisible on Opus 4.7 (display defaulted to "omitted")
- `budget_tokens: 0` sentinel leaked to non-adaptive models → 400 error
- `/settings` cycling capped at xhigh (`apply_setting` silently rejected "adaptive")
- Stale test asserting `thinking_level_for_budget(0) == "low"` (production returns "adaptive")
- Usage log world-readable at `/tmp/` → moved to `~/.cache/` with 0600

### Changed
- Compaction logic moved from chatui to `core/compaction.rs`
- `SubagentHandle`/`Registry`/`Status` moved to `runtime/subagent.rs`
- `ApiOptions` struct replaces `use_1m_context: bool` threading
- `build_auth_header` + `build_beta_header` extracted as helpers
- `clone_repo` helper deduplicates plugin installer
- All compaction prompts colocated in `core/compaction.rs`
- Tool descriptions guide model choice (subagent vs subagent_start)
- Stub tools unregistered from tool registry (model doesn't see unimplemented tools)
- SubagentState uses RwLock instead of Mutex
- **`define_settings!` macro**: settings schema + apply handler defined once in `settings/defs.rs` via declarative macro — zero drift possible (replaced manual sync + parity tests)
- **Single source of truth for commands**: removed duplicate `ALL_COMMANDS` array; `commands.rs` now sources from `skills::BUILTIN_COMMANDS`
- **`src/cmd_*.rs` → `src/cmd/` module**: subcommand handlers moved to dedicated directory, `cmd_` prefix stripped
- Binary name: `chatui`/`synaps-cli`/`synaps-agent` → `synaps` (single binary with subcommands)
- `src/chatui/main.rs` → `src/chatui/mod.rs` (module, not binary)
- watcher spawns `synaps agent` instead of standalone `synaps-agent`
- `thinking_level_for_budget()` consolidated from 4 copies into single source of truth in `core/models.rs`
- `DEFAULT_LEGACY_ADAPTIVE_FALLBACK` constant replaces magic `16384` in clamp sites
- Dead-code warnings suppressed with explanatory comments (reaper handles, settings help field)
- Auto-cache toggle removed (manual breakpoints won: 90% vs 53%)
- README rewritten from internal documentation to product landing page

### Removed
- `SPEC-WATCHER.md` — internal spec, not needed in repo
- Auto-cache config toggle (`auto_cache = true/false`)

## [0.1.0] — 2026-04-12

### Added
- Interactive TUI (`chatui`) with streaming, markdown, syntax highlighting
- Headless chat (`chat`) for scripting and piping
- Autonomous agent supervision (`watcher`) with heartbeat, cost limits, handoff
- 10 built-in tools: bash, read, write, edit, grep, find, ls, subagent, mcp_connect, load_skill
- Interactive shell sessions: shell_start, shell_send, shell_end
- 18 color themes
- MCP integration with lazy server spawning
- Skills & plugins subsystem
- OAuth + API key authentication
- WebSocket server/client transport
- `/settings` full-screen modal
- `/plugins` management UI
- Session persistence and `/resume`
