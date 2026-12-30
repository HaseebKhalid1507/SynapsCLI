# Daemon mode (`synaps daemon` / `synaps attach`) — phase 2, package B

**Status:** on by default. The first `synaps --attach` / `synaps attach` starts the daemon itself
(jcode model: `setsid` + ready-fd, the daemon holds the flock; on Windows see [Windows](#windows)); once one is running, a plain
`synaps` **adopts** it, spawning the daemon first if needed (thin client, fresh session — `SYNAPS_DAEMON_ADOPT=0` opts out);
`SYNAPS_DAEMON=0` turns every daemon feature off. Protocol v3 (`crates/agent-engine/src/session/wire.rs`), daemon in `agent-engine::daemon`
(no `agent-tui` in its graph — `tests/daemon_no_tui_dep.rs`).

## Flags and kill-switches

| Env | Effect |
|---|---|
| `SYNAPS_DAEMON=0` (also `false`/`off`/`no`) | Disable daemon features: `synaps daemon` and `synaps attach` exit 3 with `daemon disabled by SYNAPS_DAEMON=0`; `--attach` prints `--attach ignored: …` and runs the normal in-process TUI. Unset or `1` = on (`=1` is a no-op kept for older scripts). |
| `SYNAPS_DAEMON_AUTOSPAWN=0` | Disable auto-spawn only: an attach with no live daemon exits 3 with `no daemon running — start it with \`synaps daemon --detach\``. Default: the first client spawns the daemon (`current_exe daemon --foreground`, same profile, inherits env), waits ≤ 15 s (`SPAWN_READY_TIMEOUT`: the daemon's ≤ 10 s extension-discovery wait plus margin) on the ready-fd, prints `starting daemon (pid N) — synaps daemon stop to end it` on stderr, then attaches. A **spawn lock** (`daemon.spawn.lock`) serialises concurrent first-clients: the loser waits, re-probes the flock, attaches to the winner's daemon. If the spawned daemon refuses/dies before it is ready (e.g. the legacy-MCP refusal, exit 3) `--attach` falls back to the in-process TUI with a `daemon unavailable: <reason> — running in-process` notice (exit 0); `synaps attach` prints the reason and exits 3. |
| `SYNAPS_DAEMON_IDLE_EXIT_SECS` | Auto-spawned daemons (from plain `synaps` or `--attach`) exit on their own after this long with **zero clients, no turn running and no pinned session** — default **10 s** (the clock starts at the last disconnect; parked/idle sessions do not hold it, a [pinned](#pinning-a-session-pin) one does); `0`/`never` keeps them up. Parked sessions are journaled and `--continue` brings them back; nothing is lost, only the warm extensions. A daemon started by hand (`synaps daemon`) uses its own `--idle-exit`. |
| `SYNAPS_DAEMON_IDLE_END_GRACE_SECS` | A **zero-turn** session with no clients ends after this long (F18) — default **5 s**. It has nothing to keep warm, so it does not wait the full park grace. |
| `SYNAPS_DAEMON_PARKED_EVICT_SECS` | A **parked** session stays in the daemon's map (so `--attach <ID>`/the adopt banner find it) for this long, then is evicted (`Ended(Evicted)`). Default **1 h**; `never` keeps rows forever. Nothing is lost — the journal stays and `--continue <ID>` rebuilds it, exactly as after a daemon restart. A zero-turn session never parks: it ends (`Idle`) at the park deadline (F18). |
| `SYNAPS_DAEMON_ADOPT=0` | Disable **adopt**: by default a plain `synaps` (no subcommand, no `--attach`; only `--system`/`-s`, `--continue`, `--prompt-manifest`, `--profile` allowed) runs as the thin socket client with `--attach --new` semantics (fresh session; `--continue` still continues) against the daemon for that profile — **spawning it first if none is running**, exactly like `--attach` (jcode model). A failed spawn, or `SYNAPS_DAEMON_AUTOSPAWN=0` with no daemon, falls back to the ordinary in-process boot with a notice. `SYNAPS_DAEMON_ADOPT=0`, or any other flag (`--no-extensions`, `--help`, attach modifiers) → in-process, untouched. |
| `SYNAPS_DAEMON_ALLOW_LEGACY_MCP=1` | Deprecated, ignored. Legacy MCP was removed: every mode uses per-session MCP leases, so the daemon no longer refuses to start with `progressive_tool_disclosure=false` and MCP servers configured. (`--allow-legacy-mcp` is likewise accepted and ignored.) |
| `tools.activation_confirm = auto \| prompt \| deny` (config key, default `auto`) | Host policy for MODEL-INITIATED `activate_tools` under progressive disclosure. `auto`: granted without asking. `prompt`: the session raises a `Prompt{kind: Confirm}` ("Confirm tool activation" — the TUI shows a y/n dialog listing the exact ids; `synaps attach` prints `[confirm #id] …\n(y/n):`); only `y`/`yes` allows, anything else/Esc denies (fail-closed). `deny`: always refused, no prompt is raised (locked-down hosts). `server.auto_approve_confirms = true` still grants regardless. The mode is logged once at boot (`tools.activation_confirm: …`). |
| `SYNAPS_RUNTIME_DIR` | Where the socket/lock/json/pid live (default `~/.synaps-cli/run`, 0700). |
| `process_scopes = auto \| off` (config key, default `auto`) / `SYNAPS_PROCESS_SCOPES` (env wins) | On Linux with a reachable systemd user manager, the spawned daemon, every bash tool command and every PTY shell start in their **own** transient scope (`systemd-run --user --scope`). systemd-oomd kills a whole cgroup at once; without this a runaway tool command shared the cgroup of the terminal that started the daemon, and an OOM kill took the command, the daemon and every session down together (S348). Separate scopes reduce shared-cgroup OOM exposure; they are not memory caps. Ancestor-cgroup or global kernel OOM can still kill the daemon and other sessions. Windows isolation is not implemented. Off, unavailable (macOS, containers, no user bus), or a session env without `XDG_RUNTIME_DIR`/`DBUS_SESSION_BUS_ADDRESS`: processes launch directly. Each launch probes with its effective environment and working directory (a three-second polling deadline after spawn, plus best-effort cleanup; offloaded for async bash and PTY startup). The probe never dispatches the requested command, but exact-environment execution is not a side-effect-free sandbox. Kernel-stalled spawn/reaping is not covered by an absolute wall-clock guarantee. A failed probe selects direct launch. Availability can race after a successful probe: any subsequent wrapper failure surfaces as an error, never an automatic direct retry, because the command may already have started. `daemon reload` re-execs in place and keeps the current cgroup; a daemon moves into its own scope at its next fresh start. Scopes show in `systemctl --user list-units --type=scope` as `synaps daemon` / `synaps tool: bash|shell`. |
| `tool_scope_slice = <name>.slice` / `daemon_scope_slice = <name>.slice` (config keys, default unset) | The systemd slice the scopes above go in: `tool_scope_slice` for bash tool commands and PTY shells, `daemon_scope_slice` for the daemon's own scope (separate, so tools can be capped without the daemon). Set, Synaps passes `--slice=<name>` to `systemd-run`; unset or empty (`tool_scope_slice =`), the command line is exactly as without the keys. **Synaps sets no limits** — the operator does, on the slice. Use a top-level name such as `synaps_tools.slice`: a `-` nests, and `CPUWeight` only counts against siblings. A slice that doesn't exist is created empty, not refused. Recipe, rules and checks: [Capping tool commands with a slice](#capping-tool-commands-with-a-slice). |
| `SYNAPS_SESSION_EVENTS_CAP` | Per-session broadcast capacity (default 1024). A slow client gets `SystemNotice("event stream lagged; n dropped")`. |
| `synaps daemon reload [--now] [--drain-secs N] [--exe PATH]` / `SYNAPS_DAEMON_RELOAD_DRAIN_SECS` (default 30) | Re-exec the daemon in place (C3). `--now` = drain 0. `--exe` overrides (and records) the binary. |
| `SYNAPS_TUI_ATTACH_RECONNECT_SECS` (default 60) | Total `SocketTransport::reconnect` budget after `Reloading`/EOF (backoff 100 ms ×2, cap 5 s). |
| `SYNAPS_DAEMON_RELOAD_STATE` / `SYNAPS_DAEMON_LOCK_FD` | Internal: handed to the new image by `reload`; both scrubbed at start. `RELOAD_STATE` without `LOCK_FD` refuses to start (the flock is the liveness oracle). On Windows `SYNAPS_DAEMON_HANDOFF_EVENT` and `SYNAPS_DAEMON_HANDOFF_PID` take the place of `LOCK_FD` (see [Windows](#windows)); `RELOAD_STATE` without the event refuses to start. |
| `synaps daemon purge` / `scripts/memprof/purge.sh` | jemalloc purge in the daemon before an RssAnon sample (C2). `SYNAPS_MEMPROF_PURGE=1` makes the attach client purge on every idle immediately. |
| Thin-client flags (`SYNAPS_CLIENT_REEXEC=0`, `SYNAPS_CLIENT_ALLOC=default`, `SYNAPS_CLIENT_THP=1`, `SYNAPS_CLIENT_PURGE_IDLE_SECS`, `SYNAPS_CLIENT_HISTORY=full`, `SYNAPS_TUI_SCROLLBACK[_BYTES]`, `SYNAPS_TUI_SYNTECT=full`, `SYNAPS_TUI_SYNTECT_IDLE_SECS`, `SYNAPS_CLIENT_SIGNAL_THREAD=1`, `SYNAPS_ATTACH_TAIL_ITEMS`, `SYNAPS_ATTACH_PLUGINS=0`) | Phase 4 client diet — full table with defaults in [memory-budget.md](memory-budget.md#kill-switches-all-env-vars). Only read on the `--attach`/`attach` thin path; the in-process fallback (`SYNAPS_DAEMON=0`, or a failed auto-spawn) boots untouched (`tests/attach_no_daemon.rs`, `tests/daemon_autospawn.rs`). |
| `SYNAPS_DAEMON_READY_FD` / `SYNAPS_DAEMON_READY_EVENT` | Internal: write end of the ready pipe handed to a `--detach`ed child (Windows: the name of the ready event). Scrubbed from the env before accept. |
| `SYNAPS_DAEMON_PARK_GRACE_SECS` (default 60; `never` disables) | B3: seconds after the last detach (idle, no prompts, no compaction, not keep-warm, journal on disk) before a session is **Parked** — `Runtime` + `ConversationState` dropped, restored from the journal on the next attach/turn/`synaps send`. A session that never ran a turn has no journal and never parks. |
| **Pin**: `/pin [on\|off\|status]` / `synaps daemon pin <ID\|NAME> [--off]` / `--keep-warm` (attach flag) / `/keep-warm on\|off` / `SessionCommand::KeepWarm` | The session stays loaded: never parked, never idle-ended (F18), never evicted, and the daemon does not idle-exit while any session is pinned. Survives `daemon reload` and comes back when the daemon starts again (after a stop, crash or reboot). See [Pinning a session](#pinning-a-session-pin). Not `/keepwarm`, which pings the API to keep the prompt cache warm and costs money. |
| `synaps attach --observe` / `--takeover` | B1 attach modes: `--observe` never owns input (setters/`Submit` are `Refused`); `--takeover` steals ownership from the current owner (who is told via `InputOwnerChanged{Takeover}`); default `Mirror` owns input iff nobody does (with `client_input = shared`, every `Mirror` may type; see below). |
| `synaps --attach --as NAME` / `synaps attach --as NAME` | Names this client in the session (also `SYNAPS_CLIENT_NAME`): 1–32 letters, digits, `-` or `_`, starting with a letter or digit, checked by the client and again by the daemon (an invalid name is `Refused{Protocol}` at the handshake). A label, not a login: every client is the daemon's own user. Without one a client gets its kind (`tui`, `attach`, `rpc`, …); a name already taken in the session gets the lowest free `-2`, `-3` suffix (case-insensitive). The resolved name rides `ClientJoined{name, mode}` and `Attached.roster`, and shows in `/clients`, `synaps daemon sessions` (`clients=2 (tui*, dash(observe))`, `*` = owns input), `input owned by tui (#1)` refusals, approval notices and the TUI's "input taken over by" toast. Older daemons ignore the name; older clients ignore the new fields. |
| `/takeover` (TUI) / `SessionCommand::TakeInput` | The in-place `--takeover`: an attached read-only client takes input without re-attaching (no re-mirror), mid-turn too. Same `InputOwnerChanged{Takeover}` (`Attach` if nobody owned input); refused from an `--observe` client; a no-op from the owner. A read-only TUI's attach line and its "refused: input owned by …" errors name it. |
| `client_input = shared` (default) / `exclusive` (config, `/settings` → Daemon) | Who may type in a session with several clients attached. Every client is the daemon's own user, so by default (`shared`) every drive client (not `--observe`) may send input; the one that did last is the *active* client: `InputOwnerChanged{Input}` moves the marker (older clients, without `ClientCapabilities::owner_reason_input`, read it as `Takeover`), it may choose "Allow all" (answering makes a client active), and it gets input back first after a daemon reload. When the active client leaves, input goes to whoever typed most recently. `exclusive` is the rule before `client_input`: only the input owner drives, the others are read-only until they `--takeover` or `/takeover`. The daemon reads it from config when it starts, for every session it creates or restores (`synaps daemon reload` picks up a change; `SessionConfig.client_input` overrides it per session). The snapshot carries it (`Attached.client_input`; absent from an older daemon, which means `exclusive`), and so does the listing (`synaps daemon sessions` says `active=` instead of `owner=`). An older client (no `owner_reason_input` capability) on a shared session knows only the owner rule, so the daemon presents it as owning input and never sends it `InputOwnerChanged`: it can type all along, and would otherwise announce "input is owned by …" on attach and "input taken over" whenever another client typed (every open TUI is an older client right after a `daemon reload` onto a new build). The TUI header shows `N clients` when another client is attached; a TUI that may not drive (`--observe`, or not the owner under `exclusive`) sends nothing on Enter or Esc and says why in a toast, keeping the text. |
| `PromptResolved{outcome}` / `AnswerRefused` | What the session applied when a prompt closed: `allowed` (a Confirm's gate opened: y/yes, or Allow all at the tool-call gate), `denied` (any other answer, Allow all at the activation gate, or a Secret answered with nothing), `answered` (a Secret's value, even empty: never trimmed or parsed), `cancelled` (the turn was cancelled, revoked or checkpointed, the session ended, or the waiting call was already gone, so the call never passed its gate), `timed_out` (nobody attached by the abandonment deadline; the session denied it). `allowed` means the gate opened, not that the tool then succeeded. Each prompt's gate is fixed where it is raised (`SecretPromptHandle::confirm_tool_call` / `confirm_activation` / `secret`) and kept by the session, never read back from its title; one function (`ConfirmGate::decide`) reads an answer for the gate, the outcome and the "Allow all armed" notice. An `Answer` to a prompt that is no longer pending is answered `AnswerRefused{prompt_id, outcome}` to its sender alone (never replayed): `outcome` is what applied, absent when the id isn't remembered (never raised, or older than the last 64 closed), which never means denied. An answer the policy refuses while its prompt is pending (an observer's, Allow all from a non-owner, read from the raw `always` token on every Confirm) is the unchanged broadcast `Refused{command: "answer"}`. Feature `prompt_outcome`. A client draws its receipt from this, not from the tool's result text (a cancel at the gate reads "Tool call confirmation denied" there). |
| `synaps --attach --no-confirm-answers` | TUI only, any attach mode: this client never answers a `Confirm` prompt (tool-call and tool-activation approvals). It never opens the approval pane for one, so no key typed into it can approve; it lists the waiting confirms in a toast until another client's answer resolves them (`PromptResolved`). `Secret` prompts are unchanged. Client-side only: no wire or daemon change, so it works against any daemon. For a TUI embedded where keystrokes may not come from the person approving (a terminal pane in another app). An `--observe` attach still can answer prompts without this flag: `Answer` is not an input command. |
| `SYNAPS_SESSION_COMPACT_INLINE=1` | One-release kill-switch: run `/compact` and auto-compaction inline on the actor task (the #107 body — `Attach`/`Cancel` wait behind it) instead of the spawned job. Deleted in phase 4. |
| `synaps daemon reload` / `stop` / `purge` / `close` / `pin` / `rename` / `reload-extension` from **any** same-uid client | Not a privilege boundary (0600 socket): a stray `synaps daemon reload` from any shell checkpoints every session and closes everyone's PTYs, `daemon close --attached` ends one session whoever owns its input (without `--attached` it refuses a session that has clients attached), `daemon pin` pins one session whoever owns its input (host authority, like `stop`), `daemon rename` names one session whoever owns its input (metadata only), and `daemon reload-extension` restarts an extension every session shares. `Checkpoint` over the wire is owner-only. |

## Capping tool commands with a slice

By default the user manager puts each transient scope in its default slice
(usually `app.slice`, next to the desktop's apps). To cap what agent tool
commands can take, give them a slice of their own and set the limits on it.
**Synaps sets no limits itself.**

**1. Define the slice** — `~/.config/systemd/user/synaps_tools.slice`:

```ini
[Unit]
Description=Synaps tool commands

[Slice]
# Share of CPU under contention, against the slice's siblings (systemd's
# defaults: app.slice and session.slice 100, background.slice 30).
CPUWeight=20
# Reclaim/throttle above this, OOM-kill inside the slice above that.
MemoryHigh=8G
MemoryMax=12G
TasksMax=2048
```

**2. Point Synaps at it** — `~/.synaps-cli/config`:

```
tool_scope_slice = synaps_tools.slice
```

**3. Load it:** `systemctl --user daemon-reload`.

**When it applies.** The config is read at every spawn, so tool commands go in
the slice from the **next** bash command or PTY shell, with no restart.
`daemon_scope_slice` applies when the daemon **starts fresh**: `synaps daemon
reload` re-execs in the same scope, so a change needs `synaps daemon stop` and a
new start.

**Pick a flat name.** In a slice name a `-` means nesting:
`synaps-tools.slice` sits under `synaps.slice`, and `agent-tools.slice` under
`agent.slice`. `CPUWeight` only weighs a cgroup against its **siblings**, so on
a nested slice that is the only child of its parent it does nothing (the parent,
at the default 100, is what competes with `app.slice`). Put `CPUWeight` on a
top-level slice: a name without `-`, such as `synaps_tools.slice`.
`MemoryHigh`/`MemoryMax`/`TasksMax` are hierarchical and hold wherever the
slice sits (an ancestor's limits apply too).

**`io` and `cpuset` are usually not yours.** The user manager typically gets
only the `cpu`, `memory` and `pids` controllers (`cat
/sys/fs/cgroup/user.slice/user-$UID.slice/user@$UID.service/cgroup.subtree_control`).
Without `io` and `cpuset` there, `IOWeight=`, `IOReadBandwidthMax=` and
`AllowedCPUs=` on a user slice are silently ignored, unless `Delegate=` on
`user@.service` is extended (a system-level change).

**A typo is not an error.** systemd creates a slice that doesn't exist on the
fly, with no limits, so a misspelt name runs tool commands **uncapped** and the
launch still succeeds. Check while a command runs:

```
systemctl --user status synaps_tools.slice         # Loaded: the unit file; Memory: … (high …, max …); the scopes in it
systemd-cgls --user-unit synaps_tools.slice        # the scopes (synaps tool: bash|shell) in it
systemctl --user show -p MemoryHigh,MemoryMax,CPUWeight,TasksMax synaps_tools.slice
```

Synaps helps once: the first time a launch in a process uses a slice, a
background thread (off the command's path) asks the manager for the slice's
`MemoryHigh`, `MemoryMax`, `MemorySwapMax`, `CPUWeight`, `CPUQuota` and
`TasksMax`; if none is set it logs one WARN naming the slice ("no unit file
defines it: a typo, or a new unit not yet loaded with `systemctl --user
daemon-reload`?"). It is best-effort: a lookup that fails or times out says
nothing.

**Name rules.** A value must end in `.slice`, use only `[A-Za-z0-9:_.-]`, not
start with `-`, not be `-.slice`, contain no `--`, not end its name in `-`, and
be at most 255 bytes. Anything else is a config warning and is ignored: the key
keeps the value of an earlier valid line, else stays unset. Write the bare name
without quotes — the config file is not TOML (`tool_scope_slice =
"synaps_tools.slice"` warns and is ignored). An empty value (`tool_scope_slice
=`) unsets the key, without a warning, undoing any earlier line.

**If the probe fails.** Each launch first probes with the same `--slice`. If
the probe fails — the user manager can't be reached, or it refuses the slice
(e.g. a slice it can't create) — the command starts without a scope, as with
scopes unavailable, and one WARN per slice name says so: `scope probe failed
(user manager unreachable, or slice synaps_tools.slice refused)`.

## CLI

```
synaps daemon [--foreground|--detach] [--socket PATH] [--idle-exit SECS] [--profile P] [--disable-plugin NAME]...   # §Starting without a plugin
synaps daemon status [--json]        # daemon.json + flock probe + Ping → state/pid/uptime/sessions (exit 1 if not answering)
synaps daemon stop [--force]         # Shutdown{force} over the socket, wait for the flock; --force escalates SIGTERM (10 s) → SIGKILL (+5 s); Windows: taskkill /T /F (10 s)
synaps daemon sessions [--json]
synaps daemon purge                  # Purge frame → memstat::purge_arenas() in the daemon; reply Pong (bench hygiene, C2)
synaps daemon reload [--now] [--drain-secs N] [--exe PATH] [--json]   # re-exec in place, same pid (C3; §Reload below; Windows: new pid, §Windows)
synaps daemon close <ID|NAME> [--force] [--attached] [--json]   # end one session without attaching (§Closing a session); exit 0/1/2/3
synaps daemon pin <ID|NAME> [--off] [--json]       # pin/unpin one session without attaching (§Pinning a session); exit 0/1/2/3
synaps daemon rename <ID|NAME> <NEW_NAME> | --clear [--force] [--json]   # name/unname one session without attaching (§Renaming a session); exit 0/1/2/3
synaps daemon reload-extension <NAME> [--json]     # restart one extension in place, sessions untouched (§Reloading one extension); exit 0/1/2/3
synaps attach [ID] [--create] [--continue NAME_OR_ID] [-s PROMPT] [--observe|--takeover] [--keep-warm] [--as NAME]
synaps --attach [ID] [--observe|--takeover] [--keep-warm] [--no-confirm-answers] [--as NAME]   # thin TUI client over the socket (phase 4); starts the daemon if none is running
```

### How to use

```
synaps --attach --new
```

That is all: no env, no `daemon --detach` first. `synaps daemon status` says
`not running (auto-starts on first --attach)` until then; `synaps daemon stop` ends it.

`--detach` forks `current_exe daemon --foreground` under `setsid` (through `systemd-run --user --scope` when
`process_scopes` applies, which execs in place: same pid), stdout → null, stderr → pipe,
and waits ≤ 15 s (`SPAWN_READY_TIMEOUT`, strictly above the daemon's 10 s extension-discovery wait; MCP discovery runs after ready) for `R` on an anonymous ready pipe (EOF before `R` = child died → error with its
stderr tail). Measured on bella: ready in ~75 ms. The readiness pipe is allocated
only after scope probing, and failure diagnostics are nonblocking and byte-bounded.
A kernel-stalled kill/reap is not subject to an absolute five-second return guarantee.

Test-support builds (`testing`) suppress real scope probing by default, including
ordinary bash/PTY tests. Synthetic launcher tests do not use the host manager.
Real systemd smoke tests require explicit `SYNAPS_TEST_REAL_SCOPES=1`; this does not
override an operator's `SYNAPS_PROCESS_SCOPES=off`.

`synaps attach` is a thin line client: stdin lines → `Submit` (or `Steer` while streaming);
any `/name` line that is none of the commands below is unknown and never sent (start a line with
`//` to send text that begins with `/`: `//etc/hosts` sends `/etc/hosts`; the TUI reads `//` the same way);
`/abort` → `Cancel`; `/detach`, `/quit` or **Ctrl-C → `Detach` + `Bye` — the turn keeps running**;
`/close [force]` → engine command `close` (ends the session; see [Closing a session](#closing-a-session-close));
`/model NAME`; `/cmd NAME [ARG]` (engine command); `/save`; `/new`; `/sessions` (status query);
`/pin on|off` (alias `/keep-warm on|off`). Typed events render as `[aborted…]`, `[session cleared → id]`, `[compacting: …]`,
`[compacted N messages]`, `[refused cmd: reason]`, `[input owner → …]`, `[session Parked]`.
Prompts render as `[prompt #id] title: prompt > `; `Secret` prompts turn terminal echo off.
With no ID: attaches to the single live session, creates one if none, lists if several.

## Detach vs abort (F27)

Over a socket transport (daemon session), **Ctrl+C / `/quit` detaches the client
but leaves the turn running** in the daemon. This is the correct default for
"close the lid" workflows, but a footgun when the user meant to stop a
destructive command.

To avoid accidental headless turns:

- **First Ctrl+C (or `/quit`) while streaming** shows a notice:
  `turn still running in the daemon — press Esc to abort it, or Ctrl+C again
  within 3 s to detach (session keeps running)`.
- **Second Ctrl+C within 3 seconds** detaches as before (the turn continues in
  the daemon).
- **Esc while streaming** aborts the turn (sends `Cancel` to the actor) — same
  as in-process.
- **Ctrl+C while idle** (not streaming) detaches immediately — no double-press
  needed.
- **In-process** (`TransportMode::Local`, i.e. `SYNAPS_DAEMON=0` or no daemon)
  is unchanged: quit ends the session.

The line client (`synaps attach`) follows the same double-press rule. The notice
is printed to stderr so scripts piping stdout are not affected.

## Owned sessions (headless clients)

A session normally outlives its client: a client dying only detaches (F27),
and the daemon strips secret env vars from `Hello.env`. Headless callers that
abort by killing their `synaps` child (Pria's guest agent, Harbor and
synaps-bench timeouts) need the in-process semantics back. An **owned**
session gives them: it is bound to the connection that created it.

- **Opt-in at create**: `Attach::Create{config, mode, owned: {forward_secrets?}}`.
  Old clients never send `owned`, so they get today's session, byte for byte.
- **Capability**: a daemon that honours it lists `"owned_sessions"` in
  `Welcome.features` (absent on older daemons → empty). `PROTOCOL_VERSION` stays
  exact-match and is not bumped, so older TUIs still reconnect after a reload.
  A client asking for an owned session checks the feature **before** sending
  the attach and fails with `DaemonTooOld` ("… predates owned sessions; run
  `synaps daemon reload`") instead of getting an unowned session. It also
  refuses an `Attached` reply without an owner token.
- **Lifetime**: when the owner's connection goes away for any reason (`Detach`,
  `Bye`, EOF, socket error, its process SIGKILLed), the daemon cancels a running
  turn as `Cancel` does (partial reply kept, `InterruptReason::User` marker),
  saves the journal and **ends** the session: no park grace, no keep-warm, it
  leaves the map, and every other attached client gets
  `Ended{reason: owner_gone}`. The connection's `Detach` is only the fast path:
  the connection task hands the session a liveness lease with its claim and
  holds it until it ends, however it ends (a full command queue that lost the
  `Detach`, a panic), so the session never stays bound to nobody. A claim
  whose lease is already closed when the session reads it (the connection
  gave up on the attach first) never binds and attaches nobody: on a fresh
  create, where nobody else ever had the token, the session ends right away
  (`owner_gone`); on a re-bind it is ignored and the grace keeps running, so a
  stale attempt cannot end a session the owner's next retry is about to
  re-bind.
- **Only the owner drives it**: other clients may attach with `mirror` or
  `observe` and watch. A `takeover` attach by anyone but the owner is refused
  ("… cannot be taken over"), and so is anything they send that would drive the
  session: input (`Submit`, `Steer`), `Cancel`, prompt answers, settings,
  engine/plugin commands such as `/close`, `/takeover`
  ("… only that client can drive it"). They may still `Query`, `Resync`, `Save`
  and detach. Input never passes to a watcher (the tools run with the owner's
  env, and with `forward_secrets` its tokens). `synaps daemon close` from a
  control connection keeps its host authority (refused while clients are
  attached unless `--attached`, as for any session; the session itself makes
  that check, together with the close, so an attach that gets there first is
  never closed under).
- **Owner lag is fatal for the owner**: a headless owner keys on every
  `Usage`/`Done`/tool-result frame, so when its event stream lags the daemon
  does not drop events silently: it sends an `Error` and
  `Bye{bye: "owner_lagged", dropped}` (`TransportError::OwnerLagged` on
  `SocketTransport`) and closes the owner's connection, which ends the session
  as above. Lag wins over a reload: an owner that lost events (before the
  reload announce or while its stream drained for it) gets `owner_lagged`, not
  `Bye{reloading}`, and `SocketTransport` keeps `OwnerLagged` as its
  `last_error()` whatever came first (no reload pending; `reconnect` refuses),
  so it never re-binds across the gap. Its session, fenced for the exec, ends
  when the re-bind grace passes. Other clients keep the usual "event stream
  lagged" notice.
- **Never parked, idle-ended or pinned**: `synaps daemon pin` and `/pin`
  (`KeepWarm{on}`) are refused ("owned by the client that created it … cannot be
  pinned or kept warm"); `synaps attach --owned --keep-warm` is a usage error.
- **Never cache keep-warm**: no keep-warm period starts for an owned session,
  whatever `cache_keepwarm`, `cache_keepwarm_headless` or its clients say, and
  `/keepwarm <mode>` is refused (`/keepwarm status` still answers). Those pings
  would be spend the owning client (rpc, chat) never sees in its usage
  frames.
- **Afterwards**: the journal is an ordinary one. `--continue` loads it as a
  normal (unowned) session.
- **Idle exit**: a live owner counts as a client like any other. Once it leaves,
  the session is gone, so an auto-spawned daemon idle-exits as usual.
- **Continuing a live session**: `config.continue_session` naming a session
  that is live in this daemon with **no** clients attached (parked, or idle
  between clients) ends it the way `synaps daemon close` does (saved, never
  mid-turn) and adopts its journal as the new owned session. With clients
  attached it is refused ("… attached by N client(s) …"), and so is another
  client's owned session. Whether anyone is attached is decided by the
  session, atomically with the close (a host-only `close unattached`), so a
  client attaching meanwhile is never closed under: the create is refused.

### Reload

`synaps daemon reload` re-execs the daemon, which drops every connection,
owners included. The owner gets a token for this: `Attached.owner_token`
(sent to the owner only, never listed or logged). On a reload-initiated
disconnect the session is checkpointed as usual and its token is recorded in
the reload-state file (0600, deleted after the exec); the next image restores
the session **unbound** (also when its journal is held by another process: the
lock placeholder keeps the token). The grace, `SYNAPS_DAEMON_OWNER_REBIND_SECS`
(default 30 s), starts once the new image accepts connections (the restore
itself, extension rediscovery included, can take longer than the grace): the
daemon then sends each restored owned session `ArmOwnerRebind`, retried while
its command queue is full. A restored session is never unbounded, though: it
starts with a fallback deadline of `SYNAPS_DAEMON_OWNER_RESTORE_CAP_SECS`
(default 300 s) plus the grace, which the arm only ever shortens, so a lost arm
still ends it. Until the owner is back the session starts no work of its own:
carried worker wakes and queued events wait, then run once the owner
re-binds. `SocketTransport::reconnect` sends the token in
`Hello.reconnect_of.owner` and attaches to the same session, with the usual
reconnect budget (`SYNAPS_TUI_ATTACH_RECONNECT_SECS`, 60 s): a re-bind after
the session ended is refused ("unknown session"), which stops the retries.
Tokens are compared in constant time. A wrong token is refused loudly
(`owner token rejected`) and binds nothing. No re-bind within the grace → the
session ends `OwnerGone` as above. If the exec fails, the old image keeps the
session under the same rule, holding its work until the owner re-binds. Only a
reload gives a grace: any other disconnect ends the session (its turn
cancelled, the journal saved) as soon as the session sees the connection
gone.

### Forwarding secrets (`forward_secrets`)

`owned.forward_secrets` (only honoured on an owned create; `synaps attach --owned
--forward-secrets`, `SocketTransport::create_owned(.., forward_secrets: true)`)
sends the variables `Hello.env` strips as secrets (the `is_secret_env` rule:
name denylist or credential-shaped value), names and values, so the session's
tools see the env an in-process run would: `bash`, `grep`/`find`/`ls` and the
interactive shell (`shell_start`, which starts from the session's env, not the
daemon's, and names the secrets the session lacks, as `bash` does when a
failed command references one). Daemon side they are held in memory for the session's lifetime,
kept apart from the session env (a `SecretEnv` whose `Debug` prints names
only, inside the runtime's and the workers' tool env) and merged into a
child's environment only when it is spawned; the forwarded names leave the
`env_stripped` notice list. They are **never written by Synaps**: not copied
into `SessionConfig` (the journal's env and the reload record come from it),
not into the session files, the reload-state file, logs, traces or status
output. What a tool does with them is the tool's business, as in-process: a
command that prints a secret puts it in the conversation (and so the
journal). A re-binding owner sends them again (they do not survive the exec).
Unowned sessions are unchanged: secrets are stripped as before.
`tests/daemon_owned.rs::forwarded_secrets_reach_the_tools_and_never_the_disk`
has a tool print the dummy secret hex-encoded (so the conversation never holds
it), then greps the whole test HOME (journals, session index, run dir, the
daemon's `trace`-level log and stderr, and its `TMPDIR`, pointed under HOME)
for the value. This widens the security model: **DECISION NEEDED** (see the
PR).

### Knobs

| Knob | Default | Meaning |
|---|---|---|
| `Attach::Create.owned` / `synaps attach --owned` | off | Create an owned session. |
| `owned.forward_secrets` / `--forward-secrets` | off | Also forward secret env vars (owned only). |
| `SYNAPS_DAEMON_OWNER_REBIND_SECS` | 30 | Re-bind grace after a daemon reload (from when the new image accepts connections). |
| `SYNAPS_DAEMON_OWNER_RESTORE_CAP_SECS` | 300 | A restored owned session's longest wait for the arm: its fallback deadline is this plus the grace. |

## Closing a session (`/close`)

Detaching leaves the session loaded in the daemon. It parks after the grace
(`SYNAPS_DAEMON_PARK_GRACE_SECS`) and leaves the map an hour after that
(`SYNAPS_DAEMON_PARKED_EVICT_SECS`), but an event queued for it (`synaps send`,
an extension's inbox event, a worker's wake) unparks it and starts a turn. A
session you are done with should be **closed**:

- `/close` (TUI and `synaps attach`) is the engine command `close`. The actor
  replies on its `QueryResult`, then ends exactly as the in-process quit does
  (`End{ClientQuit}`: save, `on_session_end`, `Ended` to every client). It
  leaves `synaps daemon sessions`; each attached TUI exits and prints
  `synaps: session <id> was closed; resume it with: synaps --attach --continue <id>`.
- It is an input command: only the input owner may close (others get `Refused`).
- It refuses while closing would stop work in flight: a running turn or
  compaction, a running worker (workers die with the session's runtime), or an
  armed `/auto` run. The reply names them. `/close force` closes anyway: it
  cancels the running workers first and notes each in the conversation
  (`subagent_cancelled`), so whoever continues the session knows no wake is coming.
- A **parked** session closes without being rebuilt.
- In-process, `/close` is `/quit` with the same checks.
- **`synaps daemon close <ID|NAME> [--force] [--attached] [--json]`** does the same from any
  shell, without attaching: no snapshot, no ownership change, a parked session is
  never rebuilt. The target is an id, a journal id, a name or a unique prefix
  (at least 8 characters, `MIN_PREFIX_LEN`) of an id or journal id, resolved against the daemon's listing (a name two
  sessions share, or a prefix of several, is an error that lists them). A
  session with clients attached is refused (it says how many and who owns
  input) unless `--attached` is given: closing it exits their TUIs and drops
  unsent input. `--force` only overrides work in flight, not attached
  clients; an attached session that is mid-turn needs both. The
  daemon sends the session `close` (`force` with `--force`; without
  `--attached`, also the host-only `unattached`, so the session itself
  refuses if a client attached after the daemon looked) with host authority
  under a fresh reserved id per request (from `CLOSE_QUERY_ID_BASE`), waits for that reply and for the actor to
  end, and answers `Closed`; the attached TUIs exit as above. Exit codes: 0
  closed; 3 refused (work in flight: the reply names it, `--force` closes
  anyway; clients attached: `--attached`; or the daemon is reloading); 1 no such session, ambiguous, prefix too short, no daemon,
  timeout; 2 the daemon predates `daemon close` (`synaps daemon reload`) or a
  protocol mismatch. `--json` prints `{ok, session_id, outcome, text}`. A
  session whose journal another process holds (`locked_by`) is only removed
  from this daemon's list; it keeps running there.

## Pinning a session (`/pin`)

A detached session parks after the grace and, when the daemon has no clients and
nothing running, the daemon idle-exits and ends it. A session you want kept
loaded (a long-lived worker host, an inbox other tools write to) is **pinned**:

- It is never parked, never idle-ended (F18) and never evicted (only parked
  sessions are), and the daemon does not idle-exit (`--idle-exit`,
  `daemon.idle_exit_secs`, the auto-spawn default) while any session is pinned.
- `/pin` (or `/pin status`) in the TUI asks the session whether it is pinned;
  `/pin on` / `/pin off` pin and unpin it (input owner only). `/keep-warm on|off`
  is the same command; `synaps --attach --keep-warm` / `synaps attach --keep-warm`
  pin at attach. In-process (no daemon) `/pin` only says it applies to a daemon
  session. **`/keepwarm`** (no dash) is unrelated: it keeps the *prompt cache*
  warm by pinging the API, which costs money.
- **`synaps daemon pin <ID|NAME> [--off] [--json]`** does it from any shell,
  without attaching. The target resolves like `daemon close`'s. The daemon sends
  the session `KeepWarm{on}` with host authority and answers `Pinned{on}` once
  the session applied it (≤ 2 s, ≤ 10 s when pinning a parked session, which
  wakes it). Exit codes: 0 done; 3 refused (daemon reloading, or the session is
  live in another process: an in-process session has no pin, so quit it there
  and load it into the daemon with `synaps --attach --continue <id>` first); 1
  no such session, ambiguous, prefix too short, no daemon, timeout; 2 the daemon predates `daemon pin` (`synaps daemon reload`)
  or a protocol mismatch. `--json` prints `{ok, session_id, outcome, pinned, text}`.
- Pinning a **parked** session wakes it (a pinned session is live by
  definition); unpinning a parked one leaves it parked.
- `synaps daemon sessions` marks a pinned session with `pinned` after its
  lifecycle; `--json` has `"pinned": true|false` (`SessionMeta.pinned`).
- The pin survives `daemon reload`, and a pinned session **comes back when the
  daemon starts again** (see below). `/close` and `daemon close` end it on
  purpose: then it is unpinned and does not come back.
- A pinned session keeps the prompt cache warm (`/keepwarm`, when it is on)
  even with no TUI ever attached, e.g. one restored after a restart and fed by
  `synaps send`. Unpinned, only a session a typing client attached to keeps warm.

## Renaming a session (`daemon rename`)

`/saveas <name>` names the session (input owner only; an observer is told it is
read-only). **`synaps daemon rename <ID|NAME> <NEW_NAME> | --clear [--force]
[--json]`** does it from any shell, without attaching: renaming is metadata,
not input, so it needs no input ownership, and since the control connection
never attaches, presence (clients, input owner, which client claims the shared
inbox) does not change. Meant for tools such as an extension that auto-names
unnamed sessions.

**Rename never silently replaces a name.** A session that already has a name
is refused (`named`, exit 3) unless `--force`; `--clear` on a named session
needs `--force` too. The CLI sends the name it saw in the listing as the
frame's `expect`, which the session checks atomically, so a name the user sets
(`/saveas`) between the listing and the rename still wins, even with
`--force`. An auto-namer should never pass `--force`. **Raw socket clients:
send `"expect": null`** — an absent `expect` means no precondition and
replaces any name.

- The target resolves like `daemon close`'s (id, id prefix, journal id, or the
  current name). The daemon sends the session the host-only engine command
  `rename` (JSON args; a plain-text `/rename foo` typed in-process is refused:
  use `/saveas`). The session applies `/saveas`'s rules: `validate_name`
  (`[a-z0-9-]{1,40}`), unique across the sessions directory, no clash with a
  chain name. A process-wide lock, taken by `daemon rename` and by
  `/saveas` alike, covers the check through the save, so two sessions of
  this daemon can never take the same name at once. Waiting for it is
  bounded (3 s, then `busy`). It does not cover other processes: a journal
  lock is per session, so an in-process TUI's `/saveas` or the session
  picker can still race a daemon rename for a name.
- **A live session** saves durably (`save_durable`), then puts the file
  mtimes of `<id>.json` (and `<id>.journal`) back: a rename is not activity,
  so `synaps --continue` (newest mtime) and the `/sessions` order do not
  change. Then the listing, the `run/<sid>.json` card and a pinned session's
  pin-book entry (verbatim: a cleared name stops resolving) are updated, and
  every attached client, observers included, gets a `Conversation` with the
  new name. A failed save is reported (`failed`) and rolled back. A session
  created with `persist: false` gets the name in memory only (the reply says
  `in_memory_only`); a live session whose journal lock this daemon does not
  hold is refused (`locked`).
- **A parked session is renamed on disk and not woken**: under its journal
  lock (`session_catalog::rename_past_session`, the same primitive the
  session picker uses), with a durable save that leaves `updated_at` and the
  mtime alone. `expect` is checked against the name in the file, under that
  lock (another process may have renamed it while it was parked); a mismatch
  is `named` and the listing picks up the file's name. If another process
  holds the journal (an in-process `--continue`), it is `locked`. On unpark
  the name comes from the file.
- Answers: `renamed{session_id, name, in_memory_only?}`, or
  `rename_failed{session_id, reason, message, taken_by?, current_name?}` with
  `reason` one of `invalid`, `taken` (`taken_by` is the holder's journal id,
  e.g. `20261028-045932-eb8e`), `chain_conflict`, `named` (`current_name`),
  `locked`, `busy` (queue full, daemon reloading, another rename saving: retry), `unknown` (no answer
  in time: it may still apply, **re-list before retrying**), `failed`.
- Exit codes: 0 renamed or cleared; 3 refused or not applied right now
  (`named` without `--force`, `locked`, `busy`, `unknown`); 1 invalid name,
  name taken, chain conflict, failed, no such session, ambiguous, prefix too
  short, no daemon; 2 the daemon predates `daemon rename` (`synaps daemon
  reload`), a protocol mismatch, or a usage error (a blank `NEW_NAME` is one:
  use `--clear`). `--json` prints `{ok, session_id, outcome, name, taken_by,
  text}`; `name` is the name afterwards, or the current name for `named`.
- An attached client cannot send `rename` (neither the control frame nor the
  engine command): it has `/saveas`.

## Reloading one extension (`daemon reload-extension`)

Extensions are daemon-wide: one process each, shared by every session. A new
version of one (code or manifest) used to need `synaps daemon reload`, which
checkpoints every session and cancels the turns in flight.
**`synaps daemon reload-extension <NAME> [--json]`** restarts just that one:

- `NAME` is the plugin's directory name, as `/extensions` lists it. The daemon
  finds it the way discovery does (`~/.synaps-cli/plugins/`, then the daemon's
  `./.synaps/plugins/`, the later one winning), reads and validates its
  manifest, then stops the running instance and starts the new one. A plugin
  installed after the daemon started (or one that failed then) is loaded.
- Every session gets the new version from its next request: its tools are
  re-registered in the shared registry (a tool the new version dropped is
  removed, not left calling a stopped process), its hooks re-subscribed, and a
  deferred extension's session leases revoked (the next use starts it). No
  session is checkpointed and no turn is cancelled; only a call into the old
  process that is in flight when it stops fails, as it would if it crashed.
- Anything that can be checked first is: a name discovery would never load
  (a path, `foo.disabled`/`.bak`/…), a plugin that is not installed, disabled
  (`disabled_plugins`, or `--disable-plugin` for this launch), whose setup
  failed, without an `extension` block, or
  whose manifest does not parse or validate is refused **with the running
  instance untouched**. Only a new version that fails to *start* leaves the
  extension unloaded; the error says so, and running the command again after
  the fix loads it.
- Exit codes: 0 reloaded (or loaded); 3 refused (the daemon is reloading); 1
  not reloaded (any reason above), no daemon, timeout (60 s); 2 the daemon
  predates `reload-extension` (`synaps daemon reload` once) or a protocol
  mismatch. `--json` prints `{ok, extension, outcome, unloaded, report, text}`;
  `report` is `{extension, was_loaded, deferred, tools, removed_tools,
  plugin_dir}`.
- Not reloaded with it: slash commands a plugin declares outside its
  `extension` block come from the skills registry (`/plugins reload`).

### Pinned sessions come back after a restart

The daemon keeps the set of pinned journals in the **pin book**,
`<config dir>/daemon-pins.json` (`~/.synaps-cli/[<profile>/]`; 0600; one entry per
pin: `journal_id`, `name`, `cwd`, `pinned_at`, the `/keepwarm` choice, and a
restore `state`/`reason`/`attempts`). It is written when the pin changes (TUI
`/pin`, `daemon pin`, `p` in `/sessions`, `--keep-warm`), when a pinned session
moves to a new journal (`/clear`, a successor compaction) or is renamed, and
when a pinned session is ended on purpose. A daemon stop, SIGTERM, idle exit,
reload or crash leaves it alone.

When the daemon starts (not on `daemon reload`, which hands its sessions over
already), it continues every entry that is not live, one at a time, in the
background after it is ready (`synaps --attach --continue <id>`'s create, in the
saved cwd), pins it, and restores its `/keepwarm` choice. Keep-warm pings
nothing until the first real turn. The restore holds the daemon's idle exit.

- **Journal held by another process** (an in-process TUI): never stolen. The
  entry is marked `waiting: held by pid N, tui` (one 2 s re-check); the next
  daemon start tries again, `synaps daemon pin <id>` tries now.
- **Missing journal / create fails**: `failed: <reason>`, kept until cleared.
- **Crash loop**: an attempt marker is written before each restore; an entry
  whose restore the daemon did not live through twice is marked failed and not
  retried (`synaps daemon pin <id>` retries it). The marker names whichever
  entry was in flight, so an unrelated crash during a restore counts against it.
- `synaps daemon sessions` lists pins that are not live (`<id>  pinned (not live)
  <state>`), and `/sessions` shows them under **PINNED · NOT LIVE** (⚑; `p`
  clears one, `enter` continues it). `--json` lists live sessions only.
- `synaps daemon pin <ID|NAME> --off` clears an entry that is not live, even
  with no daemon running. In `/sessions` → Past, a pinned journal shows ⚑; `p`
  pins a Past row (continues it into the daemon, pinned, without switching to
  it) or unpins a pinned one.
- `synaps daemon stop` prints `N pinned sessions will come back on next start: …`.
- `SYNAPS_DAEMON_RESTORE_PINS=0` starts a daemon without restoring (the pin book
  is kept for the next start).
- Not restored: `/system` overrides, `/settings` knobs changed in the session
  (thinking, model override beyond the journal's, auto-approve), running
  workers. The conversation, model, name and env come from the
  journal.
- At boot: `deploy/synaps-daemon.service` (systemd user unit, with
  `loginctl enable-linger`) starts the daemon, and with it every pin.

## Starting without a plugin (`--disable-plugin`)

`synaps daemon --disable-plugin NAME` (repeatable; also `daemon start`)
starts the daemon as if `NAME` were in `disabled_plugins`, for this launch
only. Use it to run without a plugin's hooks (a policy plugin, say) for one
launch and get it back by starting again without the flag, without editing
the config.

- `NAME` is the plugin's directory name, as for `disabled_plugins` and
  `reload-extension`. A path, an empty name, `.`/`..` or a name with `:`
  is refused at parse time.
- The plugin is not discovered (no process, no tools, no hooks) and its
  skills are not registered; `daemon reload-extension NAME` is refused with
  the running set untouched. Nothing is written to the config, and the flag
  only removes plugins: it never loads or enables one.
- Only the operator sets it, on the command line at start. No socket frame,
  session or extension can set or clear it.
- It lasts for the daemon: `--detach` forwards it to the child, and
  `synaps daemon reload` keeps it (the reload's version probe is started
  with the same flags, so a binary that does not know the flag is refused
  before the swap). The next launch without the flag loads the plugin.
- `daemon status` reports it (`disabled for this launch (--disable-plugin):
  a, b`; `--json` adds `disabled_plugins`), and `pong` carries
  `disabled_plugins` when it is non-empty. A daemon started without the
  flag reports exactly what it did before.

## Files (under `registry_dir()`, one set per profile: `daemon-<P>.*`)

| File | Mode | Purpose |
|---|---|---|
| `daemon.sock` | 0600 | UDS listener (symlinks refused on cleanup; on Windows a named pipe whose name is derived from this path, nothing on disk — see [Windows](#windows)). Every accepted connection must come from the daemon's own uid (`SO_PEERCRED`/`getpeereid`); any other peer, root included, or one whose credentials can't be read, is closed unread with a `daemon: refused connection` warning. |
| `daemon.lock` | 0600 | **flock = liveness oracle.** Alive iff someone holds it. Nobody unlinks on ECONNREFUSED alone; `reap_stale` unlinks sock/json/pid only when the lock is free. A second daemon on the same paths is refused. |
| `daemon.spawn.lock` | 0600 | Spawn lock: held by the one client auto-spawning the daemon (`daemon::ensure_running`). Never a liveness signal. |
| `daemon.json` | 0600 | `{pid, protocol_version, daemon_version, profile, started_at, socket, exe, generation}` — never credentials. The daemon keeps the record in memory: when a Ping finds the file missing or naming another pid (an older `synaps` that lists sessions unlinks run-dir `*.json` files it can't parse as session cards), the lock holder writes it back (one INFO line `daemon.json rewritten` per 10 min). Every write of `daemon.json` and `daemon.pid` goes through that file's own `<name>.tmp`, created exclusively and without following a symlink, mode 0600, then renamed into place. One metadata lock serializes the start write, the heal, the reload's write and its restore, and the shutdown cleanup: a heal never writes back an older record than the one held, and nothing writes the files after the cleanup. `daemon status`, `daemon reload`, `daemon stop` and `daemon start --detach` Ping before they read it. |
| `daemon.pid` | 0600 | pid |

## Workers in the session list

`SessionMeta.workers` lists the session's background workers (`subagent_start`) that hold its park,
so a client sees a session whose turn has ended while its workers still run:

```json
"workers": {"running": 1, "rows": [
  {"handle_id": "sa_12", "subagent_id": 12, "agent_name": "shady", "status": "running",
   "started_at": "2026-11-16T06:41:10Z"},
  {"handle_id": "sa_11", "subagent_id": 11, "agent_name": "shady", "status": "completed",
   "started_at": "2026-11-16T06:38:02Z", "finished_at": "2026-11-16T06:40:30Z"}]}
```

- **Which workers**: exactly the ones that keep the session from parking
  (`SubagentRegistry::holds_park`, one shared predicate): running (a cancelled one winding down
  included), or finished on its own with its result uncollected, for up to 15 min
  (`FINISHED_HANDLE_TTL`). A collected, cancelled-and-finished or expired worker is not listed.
- **`running`**: running and not stopping (a cancelled worker is not counted; `/sessions` and
  `synaps daemon sessions` show it as ` · 2 workers`). Independent of `busy` (a turn or a
  compaction): a session whose turn ended with workers going is `busy: false` with workers.
- **Rows**: running first (oldest first), then finished (newest first), at most 8; `more` counts
  the rest. Times are wall clock, stamped once (`started_at` at registration, `finished_at` when the
  run ends), so an unchanged worker gives an identical row. `status` is a string (`running`,
  `completed`, `cancelled`, `timed_out`, `failed`); a client must accept new values. `step` and
  `tools` are reserved: always empty for now. Keys at their default are left out (`more: 0`,
  `cancel_requested: false`, an empty `model`, `finished_at` on a running worker, and the whole
  `workers` key when there are none).
- **Row fields are append-only**: a later daemon only adds fields (with a default), never removes,
  renames or retypes one. A Rust client decodes a whole `session_list` / `welcome` as one frame, so
  one unreadable row would fail its entire listing. `synaps daemon sessions --json` prints the rows
  exactly as the daemon sent them, fields this build does not know included.
- **Freshness**: the actor publishes the block to the handle's own cell (`publish_workers`), only
  when it changed: with every presence publish; from the 1 Hz worker tick, which outlives the turn
  while a worker runs (a start or finish shows within a second); at once on a cancel (`/workers
  cancel`, Esc, the cost cap, a driver revoke, `/close force`); and from a one-shot at the earliest
  listed result's expiry, which also re-arms the park. An idle session with no finished rows holds
  no timer.
- **Parked**: no runtime, so no workers (and a session with listed workers does not park).
- **Ending**: none either. From the moment a session starts to end (`/close`, `daemon close`,
  eviction, its owner gone) until it leaves the list, its workers are being stopped with it.
- **Attach**: `Attached.meta` is the create-time record and never carries workers (nor the other
  presence fields). Keep a session's workers from the listing, never from an attach.
- **Handle ids**: never reused within a boot or across `daemon reload`; after a cold start they
  begin again at `sa_1` and `Welcome.boot_id` changes, so a client keys worker state by
  `(boot_id, handle_id)`.

## Saved sessions (`catalog_page`)

A client that cannot read the sessions dir itself (synaps-desktop, a remote client) pages through
the **saved** sessions: the conversations on disk that this daemon does not hold. Held sessions come
from `sessions` / `Welcome.sessions` as before; the two lists never overlap and together cover every
listable conversation.

```
C: {"type":"catalog_page","req":7,"limit":50}
D: {"type":"catalog_page","req":7,"sessions":[{"id":"20261110-202033-64fb","journal_id":"20261110-202033-64fb",
    "lifecycle":"saved","name":"axel","title":"wire the desktop app","model":"claude-opus-4-6",
    "cwd":"/home/u/Projects/x","created_at":"2026-11-10T20:20:33Z","updated_at":"2026-11-12T04:00:00Z",
    "messages":800,"cost_usd":4.6,"host_pid":0, …}],
    "next":{"updated_at":"2026-11-12T04:00:00Z","id":"20261110-202033-64fb"}}
C: {"type":"catalog_page","req":8,"limit":50,"before":{"updated_at":"2026-11-12T04:00:00Z","id":"20261110-202033-64fb"}}
```

- **Feature**: `Welcome.features` lists `session_page`. An older daemon answers the frame with
  `error` "malformed frame: unknown variant `catalog_page`…" and keeps the connection usable;
  `SocketTransport::catalog_page` never sends it there (`DaemonTooOld`).
- **A control frame**: no attach, no session allocated, on a plain control connection. Refused with
  `error` on an attached connection.
- **Rows** are `SessionMeta` with `lifecycle: "saved"` and `updated_at` set (the head journal's).
  `id` equals `journal_id`. `name` is the head's, else the newest named predecessor's; `title` is
  the header title, else the first message a person typed, on one line, no control or bidi
  override characters, at most 120 characters; `model`, `cwd` and `cost_usd` are the head's;
  `created_at` is the chain's first session's; `messages` the head's count (0 from a legacy
  file). `host_pid` is 0 and every presence field has its default. `lifecycle: "saved"` appears **only** in `catalog_page` replies:
  never in `welcome`, `session_list` or `attached.meta`, whose 0.12.0 readers have no fallback.
- **One row per conversation**: a compacted predecessor folds into its chain head (`compacted_into`,
  however long the chain). A chain that loops back on itself is not listed.
- **Held vs saved**: a head is left out iff a session this daemon holds holds it
  (`SessionHandle::holds`: its current journal, or one it compacted away from, whose successor may
  not be on disk yet), or holds its parent (`parent_session`): a compaction saves the successor
  before the actor moves onto it. Never by actor id: after `/clear`, actor `A` holds the new conversation `N`,
  and conversation `A` is saved and listed. The held set is read after the disk load, so a session
  resumed during the load is left out.
- **Listable**: on disk, not a junk id, and named, or else neither in a sandbox cwd (under a temp
  dir; `$HOME` never counts) nor under 3 messages without being a compaction's successor
  (`parent_session`; a fresh successor holds just the summary). A named conversation is never
  hidden. A session that never took a turn has nothing on disk and is never listed.
- **Order and paging**: `updated_at` descending, then `id` descending. `before` is exclusive; `next`
  is the last row's cursor and is absent on the last page. `limit` is 50 when absent, at least 1,
  at most 200. `named_only` keeps named rows only. Held rows never take a slot.
- **Freshness**: the catalog is read on one blocking thread, one load at a time daemon-wide. A
  first page (no `before`) always gets a load that started after it was asked; requests that
  queue behind a running load share the next one. A continuation page may reuse a load at most
  30 s old, so paging through is one disk scan. Saved sessions changed by another process are seen
  by the next first page.
- **Cost** (`examples/catalog_page_bench.rs`, one thread, load + fold + a page of 50): the gate is a
  warm first page under 250 ms at 1,500 sessions; cold is recorded, not gated. On bella: 19 ms
  warm and a 256 ms median cold (page cache dropped) at 1,500; 14–18 ms warm and 243 ms cold on
  1,161 real sessions. A cold load delays only the first paint of the saved list, about once per
  boot; it runs off the control loop. Revisit when the warm first page nears 100 ms (about 8,000
  sessions): an in-memory header cache in `SavedLoader`, keyed by file name, mtime and length.
- **Never blocks the connection**: each page runs as its own task; `sessions`, `ping`, `reload` and
  the rest are answered meanwhile, and a pipelining client matches the reply by type and `req`.
  At most 4 pages are in flight per connection; a fifth is answered at once with
  `{"type":"catalog_page","req":…,"sessions":[],"error":"too many catalog pages in flight …"}`. An
  unreadable sessions dir is `error` too. A page still loading when the connection ends (`bye`,
  stop, an announced reload) or attaches is dropped: no reply follows a `bye` or reaches an attach
  stream. After sending `attach`, expect late `catalog_page` replies before `attached` (none, or
  one per page already answered and queued) and treat every outstanding `req` as cancelled.
- **Resume** a row with `Attach::Create` and `config.continue_session` set to its `journal_id` (by
  id: a `/chain` name can shadow a session name). It then leaves the pages and appears in
  `sessions`.
- **After a reconnect** (a reload, a cold start, any disconnect) a client that shows saved rows
  re-pages from the first page: sessions that ended, were evicted or failed to restore in the gap
  are saved now, at their `updated_at` position.
- **When the held set changes**: nothing pushes saved rows yet (no `session_watch`). Without it,
  request a first page (`before` absent) whenever the set of `(id, journal_id)` in `sessions`
  changes, and replace the saved list with it; never merge it into older pages. That covers a
  session that ended, was closed or evicted (it leaves `sessions` and is saved now, above any
  cursor), a saved row another client resumed, and a resumed conversation that compacted to a new
  `journal_id`. A re-page is one warm scan (about 19 ms at 1,500 sessions).

## Per-session event endpoint ownership

Session registry cards still use `<session-id>.json`, but active event sockets use
short generation-specific `s-<digest>.sock` names (Windows pipes derive their name
from that path). Clients must read the card's `socket_path`, not construct a path
from the session ID; `socket_path_for_session` remains a legacy helper. Registration
JSON remains backward-readable.

Updated writers coordinate bind/publication, rename, sweeping and removal through
a permanent `.session-registry.lock` in the runtime directory. **Never delete this
lock file to resolve contention:** replacing its inode defeats advisory locking.
Acquisition is bounded to 100 ms. Endpoints bind synchronously before publication;
cleanup uses the captured runtime directory and socket identity, so an old listener
cannot delete or rename its replacement's generation. Failure to publish rolls
back only the newly bound endpoint. Ordinary teardown also cleans up on Drop.

On Unix, cleanup still removes its captured socket if the card lock is busy; the
next successful scan removes a generated-path card whose endpoint is missing, even
when the PID remains alive. Windows has no filesystem socket, so card cleanup under
contention remains best-effort until a retry or own-PID reload sweep. Legacy endpoint
aborts remove only their captured inode. Regular files, symlinks and unrelated card
or socket paths are not cleanup targets.

The protocol coordinates updated binaries, not older binaries that ignore the lock
or hostile same-UID filesystem mutation. Enabled daemon auto-start callers also
serialize cleanup and liveness probing under the spawn lock, held through readiness;
a cleanup lock held briefly by another first client is not proof of a ready daemon.
Warm enabled attaches therefore also require acquiring the writable spawn lock.
Disabled auto-start behavior is unchanged. Generation collisions fail binding without
replacing the old endpoint. Long runtime-directory prefixes can still exceed Unix
socket limits; use a short `SYNAPS_RUNTIME_DIR`. Existing journal locks and compaction
registration-following behavior are outside this change.

## Per-session journal lock (F10)

Each session with an active `Runtime` holds an exclusive advisory `flock` on
`<sessions_dir>/<session_id>.lock` (0600). This prevents two runtimes (e.g.
a daemon actor and an in-process `synaps --continue X` with `SYNAPS_DAEMON=0`)
from writing to the same journal — the second writer would silently erase the
first's turns (last-writer-wins).

| File | Scope | Purpose |
|---|---|---|
| `<sessions_dir>/<id>.lock` | 0600, per session | **flock = journal ownership.** Body: `<pid>\n<kind>\n` (`kind` = `daemon` or `tui`). Acquired on `SessionActor::create`; released on `Park` (no `Runtime`); re-acquired on `unpark`. Compaction (`LinkedSuccessor`) and `NewSession` re-acquire on the new id. |

**Behaviour:**
- `--continue X` when the lock is held → error: `session X is live in another process (pid N, kind) — use synaps --attach X, or synaps daemon sessions`.
- Fresh sessions: best-effort lock (warn on failure, e.g. read-only fs).
- Stale locks from dead processes never block (`flock` is released on fd close / process death).
- `unpark` failure (lock held by another process) → error surfaced to the attaching client: `cannot unpark session X: journal locked by another process`.
- **Windows:** `fs4` maps to `LockFileEx` — same semantics, no feature-gate needed.

## Protocol summary (line-JSON over UDS or a Windows named pipe, `DAEMON_MAX_FRAME_BYTES` = 64 MiB, same framing as `synaps rpc`)

```
C: {"type":"hello", protocol_version, client:{kind,terminal,instance}, cwd, client_version}   ← MUST be first
D: {"type":"welcome", protocol_version, daemon_version, pid, profile, sessions:[SessionMeta], progressive_tool_disclosure, generation, daemon_build, features?:["owned_sessions","session_workers","session_page","addressed_replies","prompt_outcome","cache_expiry","interactive_plugin_commands","auth_code_login"], boot_id?, config_path?, memory_backend?}
   | {"type":"refused", reason:{reason:"version",daemon_version,min,max}|"protocol"|…, message}   → daemon closes
C: ping | sessions | shutdown{force}          → D: pong{pid,uptime_s,sessions,disabled_plugins?} | session_list{sessions} | bye   (no session allocated)
C: close{session_id, force, attached}         → D: closed{session_id, text} | refused{busy|unknown_session} (→ daemon closes) | error
C: pin{session_id, on}                        → D: pinned{session_id, on} | refused{busy|unknown_session} (→ daemon closes) | error
C: rename{session_id, name?, expect?}         → D: renamed{session_id, name, in_memory_only?} | rename_failed{session_id, reason, message, taken_by?, current_name?} | refused{unknown_session} (→ daemon closes)
C: reload_extension{extension}                → D: extension_reloaded{report} | extension_reload_failed{extension, message, unloaded} | refused{busy} (→ daemon closes)
C: catalog_page{req, before?, limit?, named_only?} → D: catalog_page{req, sessions:[SessionMeta saved], next?, error?}   (a task: other frames are answered meanwhile)
C: {"type":"attach", attach:"existing", session_id, mode} | {"type":"attach", attach:"create", config:SessionConfig, mode, owned?:{forward_secrets?:[[k,v]]}}
D: {"type":"attached", client, meta, view, conversation, streaming, replay:[WireEnvelope], pending_prompts, clients, owner_token?} | error
C: {"type":"cmd", session_id, cmd:SessionCommand} …      → D: {"type":"event", session_id, seq, ts, event:WireSessionEvent} …
C: bye | socket close = Detach (turn keeps running)
```

- Since 0.13.1, `Welcome.config_path` is the absolute path selected for the config at
  daemon startup, and `Welcome.memory_backend` is the backend selected at startup,
  not a health check. If either is absent, its value is unknown.
- Version policy: exact match on `protocol_version` (min == max == 3) → `Refused{Version}` **loudly**
  (client exit 2). Different *binary* (version, or `daemon_build`: the commit it was built from) → allowed;
  the TUI leaves a transcript notice on attach and after every reload reconnect (an attached TUI keeps
  its own binary across `daemon reload`), and sends slash commands it does not handle to the session.
  `WireSessionEvent` has `#[serde(other)] Unknown` so additive variants from a newer daemon are tolerated.
- `WireSessionEvent` mirrors `SessionEventWire` variant-for-variant (`StreamEvent`/`TurnError`/
  `ExtensionLoaderEvent` included; round-trip test covers every variant), with **one lossy variant**:
  `Conversation` goes over the wire as a `ConversationDigest` `{messages_len, messages_hash (FNV-1a),
  tokens, cost, abort_context (legacy, always null), queued_message, pending_events_len, consecutive_auto_turns}` — never the
  messages. Full `api_messages` travel only in `Attached` and `QueryResult{Messages}`. `SocketTransport`
  keeps a local mirror (seeded by `Attached`, updated by `Stream(MessageHistory)`), fills the digest in
  when the hash matches, and on a miss (compaction, abort repair, flushed events) issues one
  `Query{Messages}` under the reserved id `DIGEST_RESYNC_QUERY_ID` (= 2^63) and re-emits the
  `Conversation` with the fetched history. Per-event wire cost is O(1) in history size; the O(history)
  cost is paid once per attach and once per tool round (`MessageHistory`, which the engine emits anyway).
- **Phase 4 (thin client) — `HistoryMode::Digest`** (`hello.client.history = "digest"`, `tail_items`,
  the `synaps --attach` default; `SYNAPS_CLIENT_HISTORY=full` restores the mirror above — the local
  `api_messages` copy, `MessageHistory` forwarding and `Query{Messages}` resync — and nothing else of
  the client diet): the
  daemon's `Attached` carries `conversation.api_messages = []` + `conversation.messages_len` + a
  `display_tail {items:[{kind:user|thinking|text|tool_use,…}], omitted, times?}` projected by
  `session::display::display_tail` — the SAME filter the in-process TUI applies to its history, so Local
  and Socket render byte-identical transcripts (golden test). `times` holds each
  item's message time (RFC 3339 UTC, parallel to `items`), omitted when no item has one (legacy history,
  an older daemon). The conn
  forwarder drops `Stream(MessageHistory)` for Digest clients (they key on the `Conversation` digest that
  follows; `messages_len` is always filled); the mid-turn `replay` ring is filtered the same way. The
  client keeps NO mirror, never re-serialises history for `matches()`, never issues `Query{Messages}`;
  after compaction/resume it issues one `Query{DisplayTail{items}}` (ordinary id) and rebuilds from the
  answer. `/resync` is the manual path. Per-event AND per-attach wire cost is O(tail), not O(history).
  Digest mode is the TUI's; `synaps attach`/`send` stay Full. Frames are read into one reused buffer per
  connection (shrunk to 64 KiB after any > 1 MiB frame). `serde_json` `float_roundtrip` is on: `cost`
  crosses the wire bit-exact (the footer's `$0.0002` used to read `$0.0001` on the socket).
- **Frame cap: 64 MiB both directions**, distinct from rpc's 1 MiB (an `Attached` for a long session is
  several MiB). Enforced symmetrically: `encode_line` refuses to build an oversize frame (the daemon sends
  `Error{"daemon could not encode a frame: …"}` and closes), both readers are `take()`-bounded and reply
  `Error{"frame exceeds 64 MiB limit"}` + close. Tested: a > 1 MiB history attaches
  (`attach_to_session_with_history_over_1mib`), a 2 MiB `ping` is answered, a 64 MiB + 10 B frame is refused.
- Query ids ≥ `RESERVED_QUERY_ID_BASE` (2^63) belong to the transport/daemon (`DIGEST_RESYNC_QUERY_ID`,
  `IDLE_PROBE_QUERY_ID`, `CHECKPOINT_QUERY_ID`, `CLOSE_QUERY_ID_BASE`+n); `SocketTransport` never surfaces them
  as `QueryResult`. Who receives a reply: see "Request ids and replies" below.
- `close` was added without a protocol bump: a daemon older than it answers the unknown frame with
  `Error{"malformed frame: unknown variant `close`…"}` and keeps the connection open, and
  `synaps daemon close` reports "daemon … predates `daemon close`; run `synaps daemon reload`" (exit 2).
  A bump would refuse every older TUI that reconnects after a reload. `closed` only answers `close`, so
  older clients never see it. On an attached connection `close` is refused like `reload`/`purge`
  (`Error{"control frames are not accepted on an attached connection"}`); that client has `/close`.
- `pin` (`on` required) follows the same rule: an older daemon answers "unknown variant `pin`" and
  `synaps daemon pin` exits 2; `pinned` only answers `pin`; refused on an attached connection (that
  client has `/pin`). `SessionMeta.pinned` is `#[serde(default)]`: an older daemon omits it (→ false).
- `rename` (`name` optional, absent = clear; `expect` optional: absent = no precondition, `null` = only
  if unnamed, `"x"` = only if named `x`) follows the same rule: an older daemon answers "unknown
  variant `rename`" at once (no hang) and `synaps daemon rename` reports "daemon … predates `daemon
  rename`; run `synaps daemon reload`" (exit 2); `renamed`/`rename_failed` only answer it; refused on
  an attached connection (that client has `/saveas`). Its replies use `RENAME_QUERY_ID_BASE`+n.
- `reload_extension` follows it too: an older daemon answers "unknown variant `reload_extension`" and
  `synaps daemon reload-extension` exits 2; its two replies only answer it; refused on an attached
  connection.
- First frame not `Hello` / malformed → `Refused{Protocol}`; oversize frame → `Error` + close;
  `Cmd` before `Attach` → `Error`, connection stays open.
- **Client command whitelist** (`conn.rs::client_may_send`): an attached client may send `Submit`,
  `Steer`, `Cancel`, `Answer`, `Set`, `Compact`, `NewSession`, `Save`, `Query`, `EngineCommand`, and
  `Detach` **for its own client id only**. `Detach{other}`, `Attach`, `Resync`, `End`, `HostEvent` →
  `Error{"refused: …"}` and nothing reaches the actor. A client ends its session with `/close` (an
  engine command, owner-only), `synaps daemon close` ends one from a control connection, and
  `synaps daemon stop` ends them all. This is a footgun guard on a same-uid 0600 socket, not an auth boundary
  (`client_commands_are_whitelisted`).
- `Attach::Create` fills `cwd` from `Hello.cwd`; it must be absolute and exist.
- Owned sessions (see "Owned sessions") are additive, without a protocol bump: `Welcome.features`
  (`#[serde(default)]`) advertises `owned_sessions`; `Attach::Create.owned`, `Attached.owner_token`
  and `Hello.reconnect_of.owner` (`{token, forward_secrets?}`) are omitted when unused, so a plain
  create/attach/reconnect encodes exactly as before. A client must not send `owned` to a daemon
  without the feature (an older daemon ignores the unknown field). `Ended.reason` gains `owner_gone`;
  `EndReason` has no catch-all, so an older client would fail the whole frame: the daemon sends
  `owner_gone` only to clients that declare the `owner_gone` capability and tells the others
  `client_quit` (`ended_for`). `Bye` gains `owner_lagged`, sent only to an owner (a client that
  knows the feature).
- Session workers are additive the same way. `Welcome.features` lists `session_workers` when the
  listings (`Welcome.sessions`, `session_list`) carry each session's `workers` block (see "Workers
  in the session list"); `attached.meta` is the create-time record and carries none, like the
  other state fields. The block is omitted while empty, so a session without
  workers encodes exactly as before. `Welcome.boot_id` (16 hex characters) is minted at a cold start
  and carried across `daemon reload` (`ReloadState.boot_id`): a new value means worker handle ids
  (`sa_N`) started over. `SessionLifecycle` decodes a lifecycle this build does not know as
  `unknown` (`#[serde(other)]`); the daemon never sends it.
- Saved sessions are additive the same way. `Welcome.features` lists `session_page` when the daemon
  answers `catalog_page` (see "Saved sessions"); the reply and `lifecycle: "saved"` reach only a
  client that sent the frame. `SessionMeta.updated_at` is omitted on held rows.

## Negotiation

Three mechanisms, three questions. None substitutes for another.

| Mechanism | Answers | Set by | Read where |
|---|---|---|---|
| `Welcome.features` | does this daemon support contract X? | daemon | the client, before it sends a frame an older daemon would reject or ignore (`DaemonTooOld`), or to discover a filled field |
| `ClientCapabilities` (`hello.client.capabilities`) | can this client decode output Y? | client | the wire boundary only (`wire::client_decodes`, `ended_for`, `legacy_shared` in `daemon/conn.rs`), never the actor |
| `Envelope.audience` (never serialized) | who asked? | the actor, at emit | `session::deliver`/`delivers`, at every subscriber |

A feature names a contract a client can't detect any other way. A field whose absence already reads as
"unknown" needs no token. Old × old behaves as before and new × new gets the whole contract; the mixed
cases:

| Name | Kind | Since | What it gates | New client × old daemon | Old client × new daemon |
|---|---|---|---|---|---|
| `owned_sessions` | feature | 0.12.0 | `Attach::Create{owned}`, the owner re-bind, `EndReason::OwnerGone` | the client refuses to ask (an older daemon would ignore `owned` and hand back an unowned session) | never asks |
| `session_workers` | feature | 0.13.0 | `SessionMeta.workers` is filled | the block is always empty | the block is omitted while empty; filled rows are additive |
| `session_page` | feature | 0.13.0 | `catalog_page`, `Watch{saved}`, `lifecycle: saved` | `DaemonTooOld` before sending | never asks; never sees `saved` rows |
| `addressed_replies` | feature | 0.13.0 | replies reach only their asker (below) | replies remain broadcast; `SessionLink` draws its request ids from a random base in `[2^32, 2^62)`, which makes accidental request-id collisions with another client highly unlikely (a mitigation, not addressing: equal ids still correlate, and a peer can still pick an id it has seen) | only its own replies; host replies gone (Rust clients already dropped them); another client's `SettingChanged`/`Resumed` arrives with id `VIEW_CHANGED_SETTING_ID` (view-only) |
| `prompt_outcome` | feature | 0.13.0 | `PromptResolved.outcome`; `AnswerRefused` for a late or unknown `Answer` | `outcome` is absent and a late answer is dropped without a word: the client infers what it can from the tool's result | ignores `outcome`; `AnswerRefused` is an unknown event tag (the TUI shows the generic unknown-event notice), and the connection stays up |
| `cache_expiry` | feature | 0.13.0 | `SessionQuery::CacheExpiry` (below) | `DaemonTooOld` before sending (an older daemon fails the frame as malformed); the TUI's `/keepwarm status` leaves the line out | never asks |
| `interactive_plugin_commands` | feature | 0.13.1 | `PluginCommand` runs an interactive plugin command on the daemon's extension and answers `interactive_output` (see "Plugin commands") | the TUI does not send it and says to run `synaps daemon reload` (an older daemon answers an error) | never sends one |
| `auth_code_login` | feature | unreleased | `SessionQuery::AuthStatus` and the `auth_login_*` queries ([code sign-in](providers/credential-resolution.md#5-code-sign-in-over-the-daemon-socket-openai-codex)) | `DaemonTooOld` before sending | never asks |
| `tool_queue` | capability | 0.11.0 | `LlmEvent::ToolQueued`/`ToolStarted`, live and in the attach replay | — | never sent them |
| `owner_reason_input` | capability | 0.11.0 | `OwnerChangeReason::Input`, `Attached.client_input` | — | a shared session is presented in owner terms (`legacy_shared`) |
| `owner_gone` | capability | 0.12.0 | `EndReason::OwnerGone` | — | told `Ended{client_quit}` (`ended_for`) |

An unknown `ev` tag decodes as `WireSessionEvent::Unknown` (`#[serde(other)]`) and the TUI shows the
generic unknown-event notice; it does not tear down the connection. Fields are only added, with
`#[serde(default)]`, and never change name or type.

## Request ids and replies

Every client numbers its own requests (`Query`, `Set`, `Resume`, `EngineCommand`, `PluginCommand`), so
two clients' request 5 share an id. Replies are addressed to the request's origin, which the daemon takes
from the connection (it stamps every client frame; `LocalTransport` stamps its attachment), never from
the frame:

- `QueryResult` (every query, engine/plugin command, resume error, close/rename/checkpoint reply) and
  `AnswerRefused` (a late or unknown `Answer`) reach only the attachment that asked; a host's (in-process `SessionHandle::send`: idle probe, reload
  checkpoint, `daemon close`/`rename`, the reload's setting replay) reaches no attachment.
- `SettingChanged` (a `Set`) and `Resumed` (a `Resume`) are shared state: every client gets them, and every
  client but the asker sees the id as `VIEW_CHANGED_SETTING_ID` ("answers no request of yours"; old
  clients already treated it as a view change). One the host asked for is view-only for everyone.
- The audience is applied before anything else at every subscriber: the connection pump and its reload
  drain project each envelope for their client before filtering and converting it, so a reply is never
  serialized to a client that did not ask. `Attached`, `AttachRefused` and `Refused{client}` are unchanged
  (the conn sends its own `Attached`; `Refused` is still broadcast and the client filters on `client`).
- Ids are scoped per attachment and reusable once answered; the daemon never dedups them. Three kinds:
  **application ids** (below `RESERVED_QUERY_ID_BASE`, what a client counts with); the one
  **transport-internal id** `DIGEST_RESYNC_QUERY_ID`, which a Full-history `SocketTransport` (old or new)
  sends from its own attachment on a digest miss, so its reply is that attachment's and never the
  host's; and **host ids**, every other reserved id. A client that sends a host id gets its reply on its
  own attachment; it can never satisfy a host waiter (they accept only host-addressed replies).
- A client id is never reused within a session's life, so a reply addressed to an attachment that is gone
  reaches nobody, never its replacement.
- `seq` is gapless per session at emit. A connection's stream may skip seqs (replies to others, events
  its capabilities exclude, the actor's `Attached`): a gap is not loss. A reply never enters the
  mid-turn replay ring.

## Prompt-cache evidence (`CacheExpiry`)

`Query{query: "cache_expiry"}` (feature `cache_expiry`) answers what this session's **own** requests
show about the provider's prompt cache for its next request. It is evidence, not provider state:
other sessions on the same account, token renewal and provider-side eviction are blind spots.

**Reply** (`QueryResult.value`): `{state, reason?, warm_for_secs?, lapse_by_secs?, proof_ttl_secs?,
requested_ttl_secs?, proof_cache_tokens?, next_ping_in_secs?}`, every field after `state` optional.
`state` is `warm`, `cold` or `unknown`; an unknown `state` or `reason` from a newer daemon reads as
`unknown`. Durations are whole seconds from the daemon's emit, lower bounds rounded down, upper bounds
up.

| `state` | `reason` | Means |
|---|---|---|
| `warm` | — | the session's last accepted request, which the next request can read, read or wrote the cache, and the TTL the server is known to honour for it (`proof_ttl_secs`) has `warm_for_secs` left |
| `unknown` | `may_have_expired` | that TTL ran out, but the TTL requested (`requested_ttl_secs`), counted from the session's latest send, runs until `lapse_by_secs` |
| `cold` | `expired` | no send of this session can have kept it past now |
| `cold` | `uncached` | that request read and wrote nothing |
| `unknown` | `unmeasured` · `no_matching_request` · `busy` · `parked` · `not_anthropic` · `head_unresolved` · `history_unsettled` · `rollover_pending` · `probe_failed` | no answer from evidence (below) |

How it is computed: from the session's cache anchor, the record keep-warm scheduling and
cache-preserving compaction read too. It holds the session's last accepted (HTTP 2xx) request, of a
turn's rounds, a keep-warm ping or a compaction's cached request: when it was sent, its cache
identity (model, effort, system, thinking, tools, beta header, account) and its messages, the cache
reads and writes the provider reported for it, and when the session last sent any request. Nothing
older is kept. The query assembles the next request through the same builder as a ping (nothing is
sent, no latch is touched); it matches when it has the same identity and starts with that request's
messages, and otherwise answers `no_matching_request`. The honoured TTL is the one keep-warm
schedules by: that request's own 1h/5m write split, else the session's downgrade and 1h latches (1h
only with evidence). Ages count on both the monotonic and the wall clock (a machine that slept wakes
to the provider's time). A switch to model B finds no match until B's own request, and switching back
to A finds none either: only the latest request is known. A parked session answers `parked` without
waking; a woken one, like a reloaded one, knows no request until its next.

**Errors**: `{"error": {"code", "message"?}}` with `code` `busy` (four jobs live, or the image decoder
is in use), `timeout` (5 s), `superseded` (the same client asked again under another id), `stale`
(the history, a setting, the tools, the injection or the cache anchor changed before the answer was
sent: ask once more) or `unavailable`; an unknown code reads as `internal`. The answer reaches only
the client that asked (above); a client that detaches gets nothing.

**Recommended rendering** (the TUI's `/keepwarm status` uses it word for word):

| Reply | Say | Never say |
|---|---|---|
| `warm` | "Recent cache activity · about 4m left" | "cached", "next request will hit" |
| `unknown{may_have_expired}` | amber "May have expired"; optionally "this session's last possible refresh ends in about 40m" | a second countdown, "warm until" |
| `cold{expired}` | "No unexpired evidence from this session" | "cache is empty" |
| `cold{uncached}` | "Last measured request reported no cache activity" | "next request will miss" |
| other `unknown{…}` | the reason: parked · a turn is running · last turn didn't finish · no matching request yet · last request not measured yet · next turn starts a new context · couldn't check · not tracked for this provider | `0:00` or any timer |
| `next_ping_in_secs` | "next keep-warm attempt in about 3m" | "renews", "keeps it warm until" |
| `proof_cache_tokens` | "N tokens read or written by the last measured request" | "N tokens cached" |

A desk counts `warm_for_secs` down from receipt, prefixed "about", in a neutral colour (never green);
at zero it switches to the amber band and asks once more. It never extends the countdown locally and
never runs `lapse_by_secs` as a timer. It asks again on `Done`, `SettingChanged`, `Conversation` and
`Attached`, at the zero transition, and once on `stale`; it never polls.

## Security posture

- Socket 0600 in a 0700 dir; same trust domain as every existing per-session socket. On Windows an
  owner-only named pipe ([Windows](#windows)).
- **No secret ever crosses daemon → client.** `Welcome`/`Attached` carry summaries only (grep-tested for
  token/secret/key names). Client → daemon `Answer.value` (e.g. a sudo password) is forwarded to the actor
  and nowhere else: `ClientFrame`'s `Debug` redacts `Answer`/`Submit`/`Steer` bodies, and
  `tests/daemon_no_tui_dep.rs::daemon_never_traces_answer_bodies` greps the daemon + socket transport
  sources for any `tracing::` line mentioning `answer`/`value`.
- A bash tool command raises a sudo password prompt only through sudo's askpass hook, verified as a
  set-uid sudo inside that tool call ([sudo-askpass.md](sudo-askpass.md)), never from its output.
- Backpressure, never silent drops: bounded writer queues both ways (`CMD_CHAN_CAP` = 256);
  `send` returns `TransportError::Backpressure`; the daemon replies `Error{"backpressure…"}`.
- **The daemon trusts its uid.** Anyone who can open the socket can `shutdown`, `Attach::Create` with any
  `SessionConfig` (`prompt_manifest`, `auto_approve_confirms`, `persist:false`), and `Cancel`/`Compact`
  a session someone else is attached to. That is the same trust as the shell that started the daemon.

## Windows

The daemon runs natively on Windows 10/11. The protocol, sessions, pins and
reload-state are the same; the operating-system pieces differ:

### Upgrading a Windows daemon without a pipe label

Clients now refuse unlabelled pipes **before sending Hello**, including for
`daemon status`, `daemon stop`, `daemon reload` and session events. A protocol
version of 3 on both binaries is not enough. `daemon status` prints the
permission error on stderr (`error` with `--json`, exit 1). If the server is
unexpected, verify who started it before doing anything else. Never trust a
path from the error or run an unfamiliar executable.

For a known older daemon, keep its **previous, trusted executable** and put
the new executable alongside it. Use the same Windows account, elevation,
profile (`--profile` if set) and runtime directory. Let active turns and
workers finish and resolve prompts first. For example, in PowerShell:

```powershell
.\synaps-old.exe daemon sessions --json
.\synaps-old.exe daemon reload --exe (Resolve-Path .\synaps-new.exe).Path --drain-secs 90 --json
.\synaps-new.exe daemon status --json
.\synaps-new.exe daemon sessions --json
```

The **old** client requests the checkpoint and hand-off. Wait for it to
finish. Check `ok`, the new PID, incremented generation in the reload result,
and the saved journal IDs before switching clients. Reattach with the new
client; session events use the new pipes too. If the hand-off fails, check
which daemon is answering before retrying. Do not use `stop --force` as a
migration shortcut: it can kill the process tree without a checkpoint.

Alternatively, use the **old** executable's `daemon stop` and wait for it to
exit before installing the new one. Start it with `daemon --detach` and
resume saved sessions with `attach --continue <id>`; stop/start is not a live
reload. To roll back, drain and gracefully stop with the **running** version,
then start the trusted previous version against compatible saved data. Reload
refuses downgrades. Keep a backup of your saved sessions before upgrading.

### Windows transport and lifecycle

- **Endpoint.** `daemon.sock` is a named pipe, `\\.\pipe\synaps-daemon-<hash>`,
  the hash taken from the path's canonical, lower-cased form
  (`crates/agent-engine/src/ipc.rs`). Nothing is created on disk at the path.
  Its instances get a protected DACL granting this user and SYSTEM only, and
  refuse remote clients. Each end checks the user SID and rejects restricted
  and AppContainer tokens. The server checks the writer after the first read,
  before replying, and refuses lower-integrity clients. The client requires
  a readable mandatory label at least as high as its own integrity, capped
  at Medium (so an elevated client can use its user's Medium daemon).
  These checks are in addition to the DACL. The file modes above are Unix-only.
  Per-session event endpoints (`synaps send --session`) are pipes too,
  `\\.\pipe\synaps-session-<hash>` of the card's `socket_path`, with the
  same DACL, label and peer checks.
- **Spawn.** `--detach` and auto-spawn start `daemon --foreground` with a
  hidden console (so tool commands never pop a window), in its own process
  group (Ctrl+C in the terminal never reaches it), outside the caller's job
  when the job allows it, and with only the handles it needs. Readiness is
  a named event (`SYNAPS_DAEMON_READY_EVENT`) instead of the ready pipe; the
  child exiting first plays the part of EOF before `R`. There are no
  systemd scopes (`process_scopes` is Linux-only).
- **Reload.** There is no `execv`, and a byte-range lock belongs to the
  process that took it. After the checkpoint the old image starts the new
  one, which reads the reload-state, queues an exclusive lock request on
  `daemon.lock` behind the old image and signals it
  (`SYNAPS_DAEMON_HANDOFF_EVENT`). The old image exits, and its release
  grants the lock straight to the new one, so the liveness check never
  reads "free" in between. The new image waits for the old process to be
  gone, then binds and rehydrates as on Unix. **The pid changes.** If the
  new image exits first, or does not signal within 15 s, the old one keeps
  serving, as after a failed exec. `--exe` is canonicalised but not checked
  for owner or mode.
- **Stop.** There is no SIGTERM: the `Shutdown` frame is the graceful path,
  and Ctrl+C and Ctrl+Break initiate shutdown. For console close, logoff and
  system shutdown, the daemon removes its registration early; Windows may
  end the process before all sessions have finished saving. `daemon stop
  --force` runs `taskkill /PID <pid> /T /F` (the daemon and its children:
  MCP servers, shells) when the daemon is still alive after 10 s, then waits
  up to 5 s more.
- **Locks.** `daemon.lock` and the per-session journal locks are
  `LockFileEx` locks with the same semantics.

## Lifecycle

- Extension discovery runs **once** per daemon before accept (bounded 10 s) — sidecars are per daemon.
- Daemon SIGTERM/SIGINT/`Shutdown` → `End{HostShutdown}` to every session **concurrently** under ONE
  `TEARDOWN_TIMEOUT` (SAVE + HOOKS) budget, then `ExtensionManager::shutdown_all`, then unlink files.
  Attached clients see `Ended` before `Bye`.
- `--idle-exit SECS`: exit after SECS of **zero connections, no pinned session and no session running a
  turn** (default: never). A pin is read from the handle (`SessionHandle::pinned`), no probe; tested:
  `a_pin_holds_the_daemons_idle_exit_and_unpinning_releases_it`. Sessions never end on their own (no `Parked` yet), so the monitor probes each client-less
  session with `Query{Status}` (reserved id `IDLE_PROBE_QUERY_ID`) and treats `streaming:true`, a pending
  prompt, or **no answer within 2 s** (actor inside `compact()`/preflight, queue full) as busy — the
  daemon never exits under a running turn and never aborts one. Idle client-less sessions are ended
  through the normal `End{HostShutdown}` path (saved to `sessions/<id>.json`; `synaps attach --continue`
  brings them back). Tested: `idle_exit_counts_clientless_idle_sessions_and_never_a_running_turn`.
- **Extension notification router** (`extensions::notify_router`) is spawned by `run_foreground` after
  discovery: a sidecar's `widget.*` frame goes to the session named by `params.session_id` (dropped with
  a `debug!` if that session is not live), or to **every** live session when the frame carries none
  (daemon-global — the pre-phase-3 behaviour). Plugin contract: `docs/extensions/session-id.md`;
  `heartbeat`/`jawz-widget` stay last-writer-wins until their own repos adopt it.
- **Compaction is inline in the actor**: `Attach`/`Detach`/`Cancel` wait behind a running `compact()`;
  `SocketTransport::attach` gives up after `ATTACH_TIMEOUT` (5 s) with "attach timed out" — retry.
  Spawned compaction is day 2.
- **An interrupted turn is kept as real history — every cancel path, every host.** Esc/`Cancel`,
  `End{ClientQuit}` (chat's stdin EOF / `/quit`, the in-process TUI's quit — never `synaps attach`, which
  only detaches), `daemon stop`, a reload `Checkpoint` and the session cost cap all run `cancel_turn()`:
  the token is cancelled, pending prompts are answered `None`, and the still-live stream is drained
  (bounded by `budgets::CANCEL_DRAIN_TIMEOUT`, 1 s) so the engine's cancel-path history — the partial
  assistant message (text, signed thinking, completed tool calls), every completed tool round,
  delivered steering, a labelled canceled `tool_result` for any unfinished call — plus the final
  `Usage` and any in-flight context-head checkpoint reach the actor. That history is adopted verbatim
  and ONE interruption marker is appended (`engine::interrupt`: `[Request interrupted by user]`, or
  the cost-cap / restart / host / driver variant). Nothing already sent is edited, so the provider's
  cached prefix survives and the next request extends it. This replaces the old `abort_context` recap,
  which re-described the model's own output inside the next user message and which current models
  refuse as a prompt injection. Sessions saved with a recap are migrated on load (recap dropped, marker
  appended). Documented in `synaps chat /help` too.
  - A turn the engine had already FINISHED when the cancel reached it (Esc a moment too late) is not
    marked: the engine records a normal end (`TurnCompletion`), the complete answer is kept as is and
    clients get `Done`, not `Aborted`.
  - A driver turn cut by the driver's revocation (its token is a child of the driver's) ends the same
    way, with `[Request interrupted: session driver revoked]`: on its `Done`, its stream's end, or after
    the same 1 s budget — never through the normal post-turn path (queued auto-send, auto-compaction).
  - Markers are matched EXACTLY (`is_interruption_marker`): user text that merely starts like one is
    the user's.
  - A canceled `tool_result` names the cause the same way (`CancelCause`, noted by the host before it
    cancels): "Canceled by user" only for the user, else e.g. "Canceled (Synaps restarted)",
    "Canceled (session cost cap reached)", "Canceled (session driver revoked)".
- **The session on disk follows a running turn.** The engine publishes the conversation at every
  round boundary — the prompt before the first request, each completed tool round (every
  `tool_use` paired with its `tool_result`), rollover heads — and the actor saves each one. Saves run
  on the actor's background writer (`session::persister`), never inside the turn machine: latest wins
  per session (if rounds come faster than the disk, only the newest history is written), an identical
  snapshot is not queued twice, and every write is ordered with the others (`session_save_order`). The
  actor waits for the writer (bounded by `SAVE_TIMEOUT`) only where the disk must be current: at
  the end of every turn, before it announces `Idle` (so `Idle` still means "saved", as in 0.10.0),
  before parking (a failed save keeps the session live), a durable context-head checkpoint,
  compaction, `/resume`, `Checkpoint` and session end. A crash / `kill -9` / power loss mid-turn loses at most the
  round in flight, and what is on disk is always a valid history to resume from.
  Cost (`json` mode rewrites and fsyncs the whole file; measured on btrfs/NVMe with
  `save_cost_bench` in `agent-core` — set `SYNAPS_SAVE_BENCH_DIR` to a real disk, NOT tmpfs, whose
  fsync is free), release build, 3 runs: ~0.6–0.9 ms median for a 200 KB session, ~2.2–2.4 ms for
  2.3 MB, ~6–7.5 ms for 10 MB, with a p95 of 5–17 ms (2.3 MB) and 9–21 ms (10 MB) and occasional
  20–30 ms spikes (filesystem commits) — paid by the background writer, not the turn.
  `session_persistence = journal` appends only the new messages, but at these sizes it is no cheaper
  (each save re-hashes the saved prefix to validate it).
  Attach replays carry no per-round `MessageHistory` or `Conversation` (the snapshot already holds the
  latest history), and a round checkpoint drops the finished rounds' display events from the replay
  ring, so a client attaching mid-turn sees each round once. Every other attached client learns the
  prompt that started a user turn (`TurnStarted.user_text`; the submitter drew its own card), each
  turn's reply opens a new text block, and a notice landing mid-reply no longer splits the reply.
- **A turn cut off by a crash is recovered on the next load — by the session lock holder only.** While
  a turn runs, the actor keeps a small draft `sessions/<id>.turn` (`agent_core::core::session_draft`):
  the text of the response in flight plus the history length it continues from — written at turn
  start, at most once per 1 Hz turn tick while text streams, and removed when the turn ends, only
  AFTER the history that ends the turn is saved (same background writer; a removal waits for a good
  save). 0600, confined, atomic, bounded on read; O(partial text) in either persistence mode. Only the
  holder of the session lock writes a draft or recovers one: daemon create/unpark, `--continue` in the
  in-process TUI, and `/resume` (which takes the new session's lock BEFORE changing anything and
  refuses a session locked by another process or another session of the daemon). A draft found by the
  holder means the previous holder died mid-turn: the partial text is appended as a real assistant
  message (text only, like a cancel) followed by `[Request interrupted: Synaps stopped unexpectedly]`,
  saved, then the draft is removed (if that save fails, the draft stays for the next holder). A leftover
  draft of a turn that actually concluded (history already ends with the model's final reply or an
  interruption marker) is just removed; a stale one (its round already committed) contributes no text.
  Recovery only ever appends, so the cached prefix is untouched. rpc saves every
  round but keeps no draft; it DOES take the session lock (`setup::lock_session`): continuing a
  session another process has live (a TUI, the daemon, another rpc), or one already compacted into a
  successor, is refused with the reason named, instead of running a second writer on the same
  history — and, as a lock holder, it recovers a draft its predecessor left. Legacy chat takes no
  lock. Deleting a session (and retention) removes its draft.
- Refuse-to-start (exit 3): flag unset; another daemon holds the lock.
- Daemon lost (exit 4, `EXIT_DAEMON_LOST`): the daemon was killed/crashed, the client could not reconnect
  within `SYNAPS_TUI_ATTACH_RECONNECT_SECS` (default 60). Stderr prints `synaps: lost the daemon (pid N)
  and could not reconnect within M s — session <id>; resume with synaps --attach <id> / --continue <id>`.
  Both TUI (`--attach`) and line client (`synaps attach`) exit this way; the in-process TUI is unaffected.
  During the reconnect window the client shows `daemon connection lost — reconnecting (Ns left)…` and
  clears streaming/compacting state. A successful reconnect prints a notice and resumes normally.

## Plugin commands

The TUI on the socket reads the plugin manifests when it attaches, not the
skills index: plugin slash commands and plugin keybinds work as in-process.
The TUI combines `disabled_plugins` with the daemon's per-launch exclusions
from `pong` before registering commands and keys. This never edits the config.
The `keybinds` config wins over a plugin's key. `SYNAPS_ATTACH_PLUGINS=0` turns this off (builtin commands and the
user's keybinds only).

A plugin command runs on the daemon, never in the client:
`PluginCommand{id, plugin, name, arg}` → `QueryResult{id}`.

- Shell, extension-tool and skill-prompt commands run on the session:
  `{kind:"plugin_output", status, stdout, stderr}`.
- An interactive command (`"interactive": true`) runs on the daemon's
  extension (`command.invoke`): `{kind:"interactive_output", events,
  notice?, error?}`. `events` are the command's `command.output` events in
  order; `notice` (`{message, error}`) says the output was cut to the
  invoke budget; `error` is the invoke's own error. `task.*` progress
  stays on the daemon. Feature `interactive_plugin_commands`.
- A plugin with `session.drive` arms its driver instead, as `DriverStart`
  does: `{kind:"interactive_output", events:[], driver:true}`, then the
  driver's own events.
- Anything else, such as a command the daemon doesn't know, is
  `{kind:"error", text}`.

The command is looked up in the daemon's own registry; the client's copy
only decides what can be typed. A plugin the daemon has not loaded (one
installed after it started) answers `unknown plugin command` until
`synaps daemon reload`.

## Autonomous driver (in the session actor)

The autonomous session driver (`session.drive` permission; see
[session-drivers.md](extensions/session-drivers.md)) runs **inside the session
actor**, not in any client process. That changes its lifecycle relative to the
old "local TUI only" world:

- **The grant survives detach.** Headless runs are the feature: a client can arm
  a driver with `/auto …`, disconnect, and the actor keeps driving. The **safety
  floor** is the S1 zero-client revoke — when the *last* client detaches, the
  actor revokes the grant (`no clients attached`) and fail-closed-denies any
  pending host-confirmation prompt (`None`). So a run persists across detach only
  while at least one client remains attached; it never spends fully unwatched.
- **Park is blocked while armed.** `can_park()` requires no active driver
  (`self.driver.is_none()`), so an armed session stays **Live** — the idle
  monitor and park deadline will not put a driving session to sleep underneath a
  running or delayed driver turn.
- **Reload revokes the driver.** `Checkpoint{Reload}` revokes any armed grant
  (`daemon reloaded`) before saving, and the client is notified. Grants are not
  part of the `SessionReloadRecord` and are never rehydrated — consistent with
  "process restart must never restore an active run automatically."
- **Remote steering.** `synaps send` is a dumb pipe: it delivers an `Event` to
  the session's per-session event queue, **not** a `SessionCommand`. The actor's
  `on_queue_wake` path owns the routing: while a driver turn is streaming the
  event is **`Steered`** into the live stream (steer a driven session from
  another terminal); idle-and-armed injects it without a competing turn
  (`WakeAction::RunTurn` inhibited); idle-and-unarmed runs a normal Submit-like
  turn. Pair `synaps attach --observe` (watch the stream) with `synaps send`
  from a second terminal for remote observe-and-steer.
- **Follow-up (not yet done):** `SessionQuery::Status` does not expose a
  `driver_armed` flag (its payload is `{session, model, tokens, cost, streaming,
  auto_turns, attached, pending_prompts}`), and `synaps send` does not speak
  `SessionCommand`. Armed-state routing is entirely the actor's job today, so no
  client needs to branch on it. Exposing `driver_armed` would be a one-line
  addition if explicit client-side steer/submit branching is ever wanted.

## Event delivery

Two transports carry an external `Event` into a session; they differ in who
receives it.

- **Per-session socket (targeted).** `synaps send --session <id|name|prefix>`,
  the only-session case of a bare `synaps send`, `--broadcast` and
  agent-comms all write to the socket on the session's
  registry card. It always reaches that session, and wakes it even when
  parked (unpark, then an `EventAuto` turn as under Remote steering above).
- **Shared inbox (untargeted).** `~/.synaps-cli/inbox/*.json`. A daemon
  session takes inbox files only while a client owns its input (a `Mirror`
  or `Takeover` attach; `Observe` never owns input, so a keep-warm observer
  does not count). Detached and parked sessions leave the files on disk, and
  a session rehydrated by a reload takes none until a client reattaches. Each
  file is claimed by rename first, so exactly one session takes it. An
  in-process session (`synaps chat` without the daemon) takes inbox files
  while it runs.
- **`synaps send` and the inbox.** A `--session` that matches nothing is an
  error (exit 1, nothing written) that lists the running sessions; `--inbox`
  opts in to leaving it in the shared inbox instead. With no flag and zero or
  several sessions running, `synaps send` writes to the inbox and says so on
  stderr. An event addressed to a session (`--session`, `--broadcast`)
  never falls back to the inbox: a socket that still refuses after 3 tries
  (150 ms, then 500 ms apart; the registration is re-read between tries; 5 s
  cap per try) is an error naming the session, exit 1. `--inbox` opts back
  in for `--session`. Only the no-flag form, which names no session, still
  drops to the inbox when its one session refuses.

## Reload (`synaps daemon reload`, phase 3 C3)

Sequence (`daemon/reload.rs`, PLAN-phase3 §2.8), all on the requesting control connection:

1. **Version gate** before anything is disturbed: `<exe> daemon --print-version` (hidden flag, 5 s) must
   succeed, speak protocol ≥ ours, and be **newer or equal** by semver (`RefuseReason::ReloadRefused{why}`
   otherwise; equal allows same-version rebuilds). `exe` = the recorded exe (`daemon.json.exe`, taken from the image's in-memory record; argv[0] canonicalised at
   first start — not `/proc/self/exe`, which reads "(deleted)" after an in-place rebuild) or `--exe`.
2. **Drain**: `Attach::Create` → `Refused{Busy}`, `Submit`/`SubmitPrepared`/`Compact` → `Error("daemon
   reloading; retry in a moment")`; wait ≤ `--drain-secs` for every session to be idle; then
   `Checkpoint{Reload}` every session concurrently (≤ `CHECKPOINT_BUDGET` each): stop every running
   reactive worker and wait ≤ `WORKER_RELOAD_STOP_TIMEOUT_SECS` (10) for its finalizer (§Workers below),
   cancel (partial history kept + restart marker), answer prompts `None`, save, close PTYs, notice.
   Workers do not hold the drain: an idle parent waiting on workers counts as idle.
3. **reload-state** `daemon[-P].reload.json` (0600): generation, per-session `{id, journal_id, config
   (continue_session = journal_id, cwd, model), keep_warm, lifecycle, workers, tool_activations,
   supersedes, created_at}`, and `next_subagent_id` (the `sa_N` counter). `supersedes` and `created_at`
   are the actor's [conversation cell](#conversation-identity): the next image's actor still holds the
   journals it compacted away from, and the listing keeps the conversation's start.
4. **Announce**: every other connection gets `Event(Reloading{generation, retry_after_ms: 500})` +
   `Bye{Reloading}` (forwarders drain the checkpoint's events first); the requester gets `Bye{Reloading}`.
5. **Exec**: `daemon.json` rewritten (`generation+1`, same pid), sidecars stopped (≤ 5 s), the flock fd made
   inheritable (`SYNAPS_DAEMON_LOCK_FD`), `execv(exe, original argv)`. The listener is CLOEXEC (asserted in
   `listener::bind`) — closed at exec; the new image rebinds. **Exec failure**: the record from before the
   attempt is put back whole, in memory and in `daemon.json` (exe and started_at too, so the next default
   reload uses the old exe), the reload-state file removed, `reloading` cleared, the reload-announce token re-armed (new connections are served again),
   extension discovery re-spawned (the sidecars were stopped for the exec — bounded 10 s like boot), old
   image keeps serving (sessions checkpointed but alive; the requester already got `Bye{Reloading}` and
   reconnects to the same generation). From its checkpoint to the exec a session is fenced: no
   queued event, park, keep-warm ping or driver tick starts work, and commands that would are refused
   (`daemon reloading; retry in a moment`); a failed exec lifts the fence (`ReloadAborted`). Work that
   also waits for the session's `on_session_start` starts once both have cleared (the hook itself may run while fenced). `--exe` is validated **before** the probe: canonical path, regular
   file, executable, owned by our uid or root, not group/world-writable; then `--print-version` must parse
   and pass the gate. A failed `daemon.json` write at the exec or at the restore logs one WARN line. Tested:
   `exe_validation_refuses_and_exec_failure_keeps_serving`,
   `a_failed_reload_exec_leaves_the_previous_record_in_memory_and_on_disk`.
6. **New image**: `Daemon::start` sees `SYNAPS_DAEMON_RELOAD_STATE` → `DaemonLock::adopt(fd)` (same open file
   description = same flock, no gap), no `reap_stale`, rehydrates every recorded session
   (`create_session(continue_session = journal_id)`) **before** accepting; `reload_aliases` maps old→new
   ids for one generation (they differ after a LinkedSuccessor compaction, a `/clear`, an in-session
   `/resume`, or for an actor that took a minted id). Before the first session
   the handle counter is raised to `next_subagent_id` (and past every carried id); each continued
   session with tool activations gets the host-only `RestoreToolActivations` first, and each session
   with carried workers gets the host-only `AdoptWorkers` (both before any `Park`). The restore does not wait
   for `on_session_start`: each session runs it in the background, one hook at a time per host (a
   session restored Parked once it is unparked), so the restore does not add the hooks' serial
   latency (this does not bound the restore's other work); a session's first request still waits
   for its hook.
7. **Clients**: `SocketTransport::next_event` returns `None` with `last_error = Reloading{generation}`;
   `reconnect(mode)` backs off, sends `Hello{reconnect_of}` and `Attach::Existing{id, Takeover iff
   was_owner else mode}` — two reconnecting mirrors cannot both take over.

**Not preserved** (stated once): in-flight turns (checkpointed = cancelled; partial history + restart
marker kept), pending prompts (`None`), PTY/background shells (closed, announced before exec),
`turn_replay`, input ownership (re-established by reconnect order + `was_owner`), running reactive
workers (stopped resumably, see below).
**Preserved** — each session's `Checkpoint{Reload}` reply carries a `SessionReloadRecord` that the new
image rehydrates from: the journal and session id (same journal continued; `reload_aliases` when the
session comes back under another id, see step 6), the `SessionConfig` as created (cwd, `--system`, prompt manifest,
compaction policy, auto-compact, persist), the keep-warm pin, the lifecycle (**a Parked session comes
back Parked** — rehydrate creates it then sends the host-only `Park`), the non-persisted runtime knobs
(`settings_replay`: `/context`, compaction model, API retries, subagent/bash timeouts, tool-output cap,
worker grants, **`/system`**), the **current** model/thinking (a `/model` change mid-session
survives; the create-time `--model` override is not re-applied), and the session's **exact tool
activations** (`activate_tools` grants under progressive disclosure; see
[Tool activations across a reload](#tool-activations-across-a-reload-or-a-park)). A session that never ran a turn has no
journal (`save` skips an empty conversation): it is recreated fresh under a new id and aliased.
A session whose journal lock is held by another process (e.g. an in-process `synaps --continue X`) is
NOT recreated — it is registered as a **Parked placeholder** with `locked_by` set in its metadata,
under the id a real session on that journal would take (the journal id, or a minted one if a session
restored earlier has it), never replacing a session already registered; the old id is aliased to it. Attach is refused with a message naming the lock holder's pid and kind (F23).
`daemon sessions` shows it as Parked with the `locked_by` marker. Every attach retries the real create;
the placeholder stays listed while it runs and the real session replaces it in place under its id
(it never leaves the list).

Tested against a **real** `synaps daemon --foreground` process (`tests/daemon_reload.rs`): same pid before
and after, `generation` 1→2, flock held throughout, conversation identical after reconnect, client is
owner again, second turn works; older `--exe` refused with the daemon still serving; a turn in flight is
checkpointed and its partial history + restart marker come back from the journal; `/model` + `/context` + `/system` +
keep-warm + a Parked session survive (`reload_preserves_model_keep_warm_settings_and_parked`).
F23 lock-held reload tested in `tests/daemon_reload_lock_held.rs`.

The session's prompt-cache read/write totals survive too, so the footer's `%↺` and `/stats` keep the
whole session's hit rate instead of restarting at the first request after the reload (usually the one
miss). They live in the session's `.json` snapshot only (`Session::total_cache_read_tokens` /
`total_cache_creation_tokens`), never in the journal: 0.10.1 rejects unknown journal fields. In
journal mode they are as of the last snapshot. A session saved before they persisted resumes them at 0.

### Conversation identity

A session's `id` is the **actor**: what `Attach::Existing`, `close`, `pin` and `rename` take. Its
`journal_id` is the **conversation**. They start equal and part when the actor moves to another journal:
a linked-successor compaction (the same conversation continues in a successor journal), `/clear` and an
in-session `/resume` (another conversation). Each actor keeps one conversation cell: the journal id, the
journals it compacted away from since it last began a conversation (`supersedes`, at most 32), and when
that conversation began.

- **"Is this conversation running here"** has one answer, `SessionHandle::holds(journal)`: its current
  journal or one in `supersedes`. `config.continue_session` (and `--continue`, `Attach::Create{continue}`)
  attaches to the actor that holds the conversation, or that has the name; never to an actor merely
  because its id matches. After `/clear`, actor `A` holds only the new journal `N`: resuming `A` builds a
  second actor on `A`, and the cleared actor's old name no longer resolves to it (`/clear` publishes the
  new conversation at once: no name, no title, zero messages, its own `created_at`).
- **Minted ids:** the session map is keyed by actor id. A new actor whose journal id is already another
  live actor's id (resuming `A` while the cleared actor `A` lives) takes a fresh id in the journal id
  format instead. Both are listed; ending either leaves the other.
- **Removal is by identity:** an actor that ends removes its own map entry only, never a session adopted
  under the same id meanwhile.
- **A lock-held placeholder** (a reload that found the journal locked elsewhere) holds the conversation
  its reload record continues: after `/clear` that is `N`, not the actor id `A`. It is registered under
  `N`'s id (the reload alias `A → N` covers the old one), so it never evicts a session restored before
  it, such as the resumed conversation `A` that took the id `A`. Once the lock is free, the next attach
  builds `N` in its place, never the pre-clear `A`.
- **`--continue` with no argument right after `/clear`** continues the latest saved conversation, which is
  the pre-clear `A` (`N` has no journal until its first turn, and the cleared actor no longer holds `A`):
  it opens a second actor on `A` rather than reattaching to the cleared one.
- **Known residual:** after `/clear` → resume `A` → `daemon reload`, both actors come back under their
  journal ids (`N` and `A`). A client of the cleared actor that reconnects with `Attach::Existing{A}` gets
  conversation `A`, not `N` (the live `A` is found before the reload alias). It should reconnect by the
  journal id `Cleared{session_id}` gave it. Pinned by
  `q11_reconnecting_by_a_cleared_actor_id_after_a_reload_finds_the_resumed_conversation`.

Tested in `crates/agent-engine/tests/session_conversation_identity.rs`, the `live_match_tests` in
`host.rs`, and `tests/daemon_reload.rs` (`supersedes_and_the_start_survive_a_reload`).

### Tool activations across a reload or a park

Under progressive disclosure with deferred loading, an activated tool whose `tool_reference` has left
the history (context rollover, compaction) is part of the **non-deferred** tools array, which is the
start of the cached prompt prefix. A reload or an unpark builds a new runtime, so a session that lost
its activations sent a shorter tools array and rewrote its whole prompt cache on the next request
(request trace, 2026-10-24 05:37: 19 → 14 tools, cache read 85,679 → 5,784, write 70,268), and the
model lost tools it was using mid-session.

So the activations go with the conversation. `Checkpoint{Reload}` records them in
`SessionReloadRecord::tool_activations` as **pins only** — tool id, schema digest, trust provenance —
never as grants. Park stashes them on the actor; a reload of a Parked session records the stash. The
new runtime gets them (`RestoreToolActivations` after a reload; directly on unpark) and restores
them at its **first turn start**, against that moment's catalog
(`SessionToolSet::restore_carried`): each one must still be cataloged with the same schema digest,
the same trust provenance and a source that agrees with it — the pins `session_tools_schema` and the
execution gate check. A drifted, removed or unparsable entry is dropped fail-closed and logged
(`carried activation not restored`), never re-granted. A keep-warm ping projects them the same way.

**Policy** (`tools.activation_confirm` of the restoring runtime): `deny` drops every carried
activation — that runtime refuses model-initiated activation and lists no activatable tools in the
system prompt. `auto` and `prompt` restore without a new prompt: the grant was already approved in
this conversation, and restoring continues it; it is not a new grant.

Not carried: a checkpoint that did not confirm in budget, a session recreated fresh (its journal was
not continuable — a new conversation inherits no grants), a lock-held placeholder, and `--continue`
from the journal (activations are not journaled).

### Workers across a reload

Reactive workers (`subagent_start`/`subagent_resume`) are threads of the daemon process: the exec
destroys them, and nothing that only lives in memory survives (their in-flight tool's process-group
kill is a `Drop`, which an exec never runs). So `Checkpoint{Reload}`:

- **stops** every running worker (`SubagentRegistry::stop_for_reload`, flagged *stopped by reload*, not
  a user cancel) before the turn is cancelled, and waits ≤ 10 s for each finalizer to settle: its
  in-flight tool is dropped (killing that command's process group before the exec instead of leaving
  it running in the worktree; a job the command detached with `setsid` is its own and lives on) and
  its resume archive is written (`subagent-history/<pid>-<uuid>/sa_N.json`, `status: cancelled`).
  The stop is decided under the lock the worker takes to record its completion, so a worker that
  finished first keeps its completion; one still finishing is awaited too, so its wake reaches the
  queue the reload carries;
- records every registry entry in `SessionReloadRecord.workers` (`CarriedWorker`): stopped workers,
  finished workers whose completion wake never reached the parent (still queued, which the exec
  discards, or not yet pushed when the wait ended), and reaped ids with an archive (≤ 1024, newest
  first).

The new image adopts them (`AdoptWorkers`): each old id resolves to its archive again
(`subagent_status` answers from the archive with `stopped_by_reload`; `subagent_collect` and
`subagent_resume` work by the old id), and the parent is woken once per stopped worker ("stopped by a
daemon reload, not by the user; `subagent_resume` continues it") or lost wake (the normal completion).
The model decides whether to resume. **Exactly once**: `CarriedWorker.wake` is set only by the reload
that stopped the worker or lost the wake; the *stopped by reload* label rides along for status, but a
later reload repeats the wake only if the parent has not received it yet (still queued), never after —
a repeated "resume it" would start a duplicate worker. Handle ids continue from the old counter
(`next_subagent_id`, raised again by `SYNAPS_DAEMON_SUBAGENT_ID_FLOOR`, read at the `execv` itself),
so `sa_1` never names two workers. A failed exec re-adopts the same records in the old image (its
parents are still waiting).
A worker that does not stop within 10 s (a tool that ignores cancellation) is still announced, but
only its previous archive (if any) survives.

Tested against a real daemon (`tests/daemon_reload_workers.rs`): a worker mid-`bash` is stopped, its
shell and the background `sleep` it waited on are gone after the reload while its `setsid` job lives,
its archive is `cancelled` with history, the parent is woken once, `subagent_status` of the old id
reports `stopped_by_reload`, the next worker is `sa_2`, and a second reload neither repeats the wake
nor loses or doubles the second worker's completion.

## cwd caveats (risk §6.1)

Tools, shell and the memory tool honour the session `cwd` (`Runtime.cwd`). Still process-wide in the
daemon today: memory project scope, `host_project_root`, project-local plugin discovery, extension
process cwd. Start the daemon in the project you care about until day 2's `memory_project_scope(cwd)`.

## Session identity — environment snapshot (wave 1, T1–T3)

**Principle:** a daemon session's process identity (env, cwd) comes from the
*creating client*, not the daemon. The daemon's own env is used by exactly one
thing: the daemon itself.

### How it works

1. **Client captures env at Hello.** `Hello::new()` calls `capture_client_env()`
   which snapshots `std::env::vars()`, sorts by key, and strips:
   - Client-only prefixes: `SYNAPS_CLIENT_*`, `SYNAPS_TUI_*`, `SYNAPS_DAEMON_*`, `SYNAPS_MEM_TRACE*`
   - Secret **names** (case-insensitive, `config::is_secret_key`): `*_KEY` (so `*_API_KEY`),
     `*_TOKEN`, `*_CREDENTIALS`, `*_PAT`, `*_DSN`, `*SECRET*`, `*PASSWORD*`, `*PASSWD*`.
     Suffix-anchored where it says so: `SSH_KEY_PATH` and `API_TOKEN_TTL_SECS` are kept.
   - Secret **values**, whatever the key is called (`config::is_secret_env_value`): any URL
     with userinfo, anywhere in the value — `scheme://user:pass@host` or `scheme://key@host`
     (`DATABASE_URL=postgres://u:p@h`, an authenticated `HTTPS_PROXY`, a Sentry DSN, a JDBC
     option string, a list of URLs). A username-only URL (`ssh://git@host`) counts too.
   - Stripped secrets are recorded **by name** in `env_stripped`; their values go nowhere.
     Consequence: the session's tools do not see them. A command that fails while
     referencing one gets the notice below; an authenticated `HTTPS_PROXY` is used
     implicitly by curl/git, so it fails without one. For a workflow that needs a secret
     in the agent's shell, run in-process (`SYNAPS_DAEMON=0`).
2. **Daemon copies `hello.env` → `config.env` on `Attach::Create` only.**
   Attaching to an existing session never changes its env (creator's env is final).
3. **`SessionConfig.env` → `Runtime.env` → `ToolCapabilities.env`** — same pipe as cwd.
4. **Tools apply `env_clear().envs(session_env)`** when `env` is `Some`:
   `bash.rs`, `find.rs`, `grep.rs`, `ls.rs`. No daemon env var leaks through.
5. **In-process hosts pass `env: None`** — inherit the process env, byte-identical to before.

### `SYNAPS_*` split (stub — T11 will formalize)

### Multimodal attachments

Attachment file paths are resolved on the **client** side, following the same
principle as `--system` path resolution (T4): the daemon's filesystem is not
the client's. The client loads bytes via `load_attachment` (with `O_NOFOLLOW`
and regular-file checks), builds canonical content blocks via
`PendingAttachments::build_content`, and ships them as `Vec<serde_json::Value>`
inside `SessionCommand::Submit`. The actor validates structurally and per-model
before appending. Rejection emits `SystemNotice`; the message is not pushed.
See `docs/multimodal.md` for full details.

| Category | Prefixes | Read by | In session env? |
|---|---|---|---|
| Client-only | `SYNAPS_CLIENT_*`, `SYNAPS_TUI_*` | Thin TUI client | No (stripped) |
| Daemon-only | `SYNAPS_DAEMON_*` | Daemon boot | No (stripped) |
| Debug | `SYNAPS_MEM_TRACE*` | Profiling harness | No (stripped) |
| Session | everything else (`SYNAPS_ANTHROPIC_BASE_URL`, etc.) | Runtime/tools | Yes |

### What is NOT yet covered (wave 2+)

- **Extension protocol: per-call env/cwd** (T6) — sidecars still get the daemon's env.
- **Provider switches read by the transport** — e.g. `SYNAPS_CODEX_WEB_SEARCH`
  is read from the daemon's env, not the session env. See
  [providers/codex-astra.md](providers/codex-astra.md#hosted-web-search-synaps_codex_web_search).
- **`SO_PEERCRED` uid check** (T11) — no auth boundary on the socket yet.

### Path-like arg resolution — `--system` by content (T4, F26)

Thin clients resolve path-like `--system` and `--prompt-manifest` arguments
against the **client's** cwd before sending `Hello`, so
`cd /tmp/proj && synaps --system ./prompt.md` works identically over adopt
and in-process.

**Heuristic** (`session::client_args::looks_path_like`): a value is path-like
when it starts with `/`, `./`, `../`, or `~`, **or** ends with `.md`/`.txt`
(case-insensitive) — AND contains no newlines or runs of double-spaces (prose
guard).  Path-like + readable → replaced with the file's **contents**.
Path-like + missing → non-zero exit with `--system <val>: no such file
(resolved <abs>)`.  Non-path-like → passed through as literal prompt text.

`--prompt-manifest` is canonicalized against client cwd; missing → error.

> **Design note:** a cleaner signal would be `--system @file` (like curl),
> but the launcher `~/Jawz/tools/jawz` already passes `--system /tmp/jawz-identity.md`
> unchanged, so the heuristic must accept bare paths.

### Journal env persistence and secret notices (T5)

`SessionConfig.env` and `SessionConfig.env_stripped` are persisted in the
session journal (as part of the `Session` struct, BEFORE `api_messages` so
`read_session_header` sees them). Both artifacts carry them — the `.json`
snapshot a fresh daemon reads and the journal meta tail — and a fresh client
env on `--continue` is written back so the next restart sees the latest.

**Rehydration precedence** (`--continue`/unpark after daemon restart):
1. An explicit `Hello.env` from the continuing client wins (the user is
   sitting in a shell *now*).
2. If the client sent `env: None` (in-process/legacy), the journal's
   persisted env fills in.
3. The daemon's own process env is **never** used for a daemon-hosted session.

**Belt-and-braces:** the journal-side write runs every env pair through
`is_secret_env` — the name denylist **or** a credential-carrying value — so a
secret is dropped even if a future client forgets to strip. The `env_stripped`
list records **names only**.

**Loud notices:** when a bash command exits non-zero AND the script text
references a name from `env_stripped` as a whole identifier (`$NAME`,
`${NAME:?}`, `$env:NAME`, `NAME=`… — `GH_TOKEN_FILE` does not match
`GH_TOKEN`), a system notice is appended to the tool output, once per name
per session:
```
note: $GH_TOKEN was stripped from the session env as a secret; reattach from a shell that has it (synaps --system … from that shell) — the daemon never receives credentials.
```

## What changes on the default (in-process) path — read before merging

Honest list of behaviour changes on this branch on the plain in-process path (`synaps`, `synaps chat` — no `--attach`):

1. **`synaps chat` runs on `SessionActor`** (`LocalTransport`, in-process). The actor's turn
   scenarios are asserted directly (`tests/session_actor_scenarios.rs` and
   `crates/agent-engine/tests/session_actor*.rs`); the frozen-reference differential that compared it
   with the pre-actor inline loop was removed in 0.12.0, with the inline loop and its kill-switch
   (`SYNAPS_CHAT_INLINE=1`, `--features legacy_inline`). Cancel keeps the interrupted turn as history
   plus an interruption marker (`session_actor_interrupt.rs`).
2. **MCP descriptor cache write-back is ON by default, in-process too** (`docs/mcp.md`): after the first
   `tools/list` on an exact lease the listing is written to `~/.synaps-cli/mcp-descriptors.json`, so the
   *next* boot registers dormant MCP tools it did not know before → tool list, system prompt and the
   provider prompt-cache prefix differ between run 1 and run 2 for every MCP user. Intended (the cache
   finally has a writer), but it is a default-path change. `SYNAPS_MCP_CACHE_WRITEBACK=0` restores the
   old read-only behaviour.
3. Hook events carry `session_id` (additive; `SYNAPS_HOOK_SESSION_ID=0`).
4. **`synaps chat` renders typed events**: `/compact` prints `compacting...`, the disclosure line and
   `[compacted → ~N tokens]` (one each — the actor emits `CompactionStarted/Applied/Failed/Cancelled`,
   never a "compacting..." notice); `/abort`-equivalents render `Aborted{context_saved}` (now: partial
   work kept), `/clear` renders `Cleared{session_id}`. Quit mid-turn keeps the partial turn in history
   (§Lifecycle above).

## Memory acceptance — `DAEMON=1 SYNAPS_DAEMON=1 scripts/memprof/bench-sessions.sh BIN 1 2 3`

bella, 2026-09-04, release build @ B6, **real `SessionActor` sessions** (A merged), 2 sidecars
(synaps-chronos, munder-hive-god), settle 8 s, median of 3:

| N | PSS total (daemon tree ∪ clients) | daemon tree PSS | daemon process PSS | marginal PSS | procs beyond daemon / session | daemon procs | attach ready |
|---|---|---|---|---|---|---|---|
| 1 | 108.1 MB | 85.0 MB | 31.5 MB | – | 1.00 | 3 | 47 ms |
| 2 | 128.1 MB | 82.2 MB | ~28 MB | 19.9 MB | 1.00 | 3 | 46 ms |
| 3 | 145.6 MB | 81.8 MB | 27.5 MB | 17.6 MB | 1.00 | 3 | 46 ms |

Reading:
- **procs/session == 1** (the attach client) and **daemon procs constant (3)** across N: sidecars spawn
  once per daemon, not per session. Gates pass.
- **Daemon-side marginal cost per idle session ≈ 0 MB** (daemon tree PSS is flat/slightly down 85 → 82 MB
  as text pages get shared with more clients).
- **Marginal PSS as measured (17.6–19.9 MB) is above the 15 MB gate**, and it is entirely the
  `synaps attach` client process (PSS ≈ 21.5 MB, RssAnon ≈ 19.3 MB each, 10 threads): it is the full
  22 MB `synaps` binary with jemalloc + a tokio runtime. The plan lists the attach client RSS as
  informational ("≪ 40 MB"); the ≤ 15 MB gate was written for actor/session allocations in the daemon,
  which are within noise here. Cutting the client below 15 MB is a client-diet task (single-thread runtime,
  no jemalloc arenas, lazy statics), not a daemon one.
- Compare in-process (Phase 1 gates): PSS(N=3) ≤ 160 MB with 3 procs/session → daemon mode at 145.6 MB
  with 1 proc/session, and every additional session costs a 20 MB thin client instead of a full engine.

Raw runs: `/tmp/memprof-synaps-b-daemon-N<N>-r<i>.txt` on bella.

### Phase 4 — the thin client after the diet (bella, THP=`[always]`, release @ c8a7e030, median of 3)

The 19.3 MB / 10-thread client above is the **before**. `DAEMON=1 CLIENT=1 BOUNDED=1 SETTLE=12 REPEAT=3
FIXTURE_MSGS_MB=0 scripts/memprof/bench-sessions.sh BIN 1 2 3` plus `scripts/memprof/client-ladder.sh`:

| Gate | before (741b6b60) | after | |
|---|---|---|---|
| G1 client RssAnon idle, empty session, post-purge | 19.35 MB (18.4 MB huge pages) | **2.27 MB** (N=1/2/3: 2.27 / 2.26 / 2.27) | ≤ 10 ✓ |
| G2 client RssAnon idle, 20 MB history | 78.5 MB | **2.38 MB**, `bounded_delta` 0.11 MB | ≤ 12 ✓ |
| G3 client threads at idle | 8 | **3** | ≤ 4 ✓ |
| G4 `first_frame` | attach_ms 47 | **7–10 ms** (attach_ms 46–48; 79 ms / 114 on the 20 MB fixture) | ≤ 100 ✓ |
| G5 all-in marginal N=2→3 (daemon anon + client) | 17.6 MB | **3.18 MB** (0.91 + 2.27) | ≤ 10 ✓ |
| G7 retention pre→post purge | — | 0.00 MB | ≤ 0.5 ✓ |
| G11 daemon side | — | unchanged within noise; daemon procs 3/3 | ✓ |

Where it went: the re-exec with `PR_SET_THP_DISABLE` (−17 MB of huge pages on a 0.86 MB heap),
no history mirror (−76 MB on the 20 MB fixture), jemalloc background threads + `signal-listener`
off (−5 threads), lazy reqwest (`http` stage gone).

**Honest coding-session number:** the 2.3 MB is with no code rendered. One rendered code block
compiles that grammar's regexes → **≈ 13.7 MB** idle until the syntect idle eviction (default 120 s),
**≈ 4.9 MB** after; each further language ≈ +8–10 MB until then. The curated grammar dump saves
dump bytes, not heap. On `[madvise]`/`[never]` kernels the re-exec is skipped (nothing is
huge-mapped before `main`); the remaining knobs are applied in-process.

The socket differential (`SYNAPS_TUI_E2E_SOCKET=1 scripts/tui-e2e/differential.sh`, removed in
0.12.0 with the reference-binary differential it extended) compared **content order**, not layout.

### Fix round: daemon-tree RssAnon column (§9 of the phase-2 review)

`bench-sessions.sh` DAEMON=1 now prints `daemon_anon` (Σ RssAnon over the daemon tree) and
`anon_marginal` (= daemon-side RssAnon cost of one idle session — the number the ≤ 15 MB gate was
written for; PSS "≈ 0 marginal" above was a sharing artefact). bella, 2026-09-04, release @ fix round,
REPEAT=1, real actors, same 2 sidecars. `before` = multi-thread attach client, `after` = current-thread
attach client (commit "attach client diet"):

| binary | settle | N | PSS total | daemon tree PSS | daemon_anon (tree) | daemon proc RssAnon | **anon_marginal / session** | attach client RssAnon | client threads |
|---|---|---|---|---|---|---|---|---|---|
| before | 8 s | 1 | 111.1 MB | 85.8 MB | 36.4 MB | 23.6 MB | – | 21.4 MB | 10 |
| before | 8 s | 3 | 128.9 MB | 82.7 MB | 34.9 MB | 22.0 MB | **−0.7 MB** | 19.1 / 19.1 / 1.7 MB | 10 |
| before | 15 s | 1 | 82.3 MB | 61.6 MB | 18.5 MB | 7.4 MB | – | 1.7 MB | 10 |
| before | 15 s | 3 | 70.3 MB | 61.9 MB | 20.6 MB | 7.4 MB | **+1.0 MB** | 1.7 / 1.7 / 1.8 MB | 10 |
| after | 8 s | 1 | 98.8 MB | 83.9 MB | 34.0 MB | ~21 MB | – | ~11 MB | 4 |
| after | 8 s | 3 | 77.8 MB | 66.6 MB | 18.6 MB | 5.9 MB | **−7.7 MB** | 1.4 / 1.4 / 1.4 MB | 4 |
| after | 15 s | 1 | 91.8 MB | 78.2 MB | 33.0 MB | 20.6 MB | – | 11.1 MB | 4 |
| after | 15 s | 3 | 116.2 MB | 77.4 MB | 33.5 MB | 20.6 MB | **+0.25 MB** | 11.1 / 11.1 / 13.1 MB | 4 |

Reading, honestly:
- **Daemon-side RssAnon per idle session is ≈ 0–1 MB** (−0.7, +1.0, −7.7, +0.25 MB across the four
  pairs). A `SessionActor` + `Runtime` + `ConversationState` with no turn is small; the registries are
  `Arc`-shared. The ≤ 15 MB daemon-side gate passes with a wide margin. This is the number the gate was
  about; it was simply unmeasured before.
- **Everything else in this table is jemalloc purge timing, not code.** The daemon process swings
  7 → 23 MB and the *same* attach binary reads 1.7 MB or 19 MB depending on whether jemalloc's background
  thread (sleeps up to 10 s when idle) has purged the startup garbage before the sample. An 8 s or 15 s
  settle lands on either side of that window at random. `bench-turns.sh`-style double settle (> 20 s) or
  a `mallctl("arena.<i>.purge")` before sampling is the day-2 fix for the *script*.
- **Client diet**: the current-thread runtime for `synaps attach` cuts threads 10 → 4 and removes the
  worker pool; its RssAnon effect cannot be resolved under the purge noise above (both binaries bottom
  out at 1.4–1.8 MB once purged, i.e. the post-purge client is already tiny — the 21 MB PSS headline is
  mostly shared text of the 22 MB binary). Remaining day-2 diet items: skip `EngineHost`/config/skills
  statics on the attach path (nothing in `main.rs` boots them before dispatch today — verified), and
  `narenas:1,background_thread:false` for the client via a per-command `MALLOC_CONF` (needs the static
  conf to move to a runtime `mallctl`).
- procs/session == 1.00 and daemon procs == 3 held in all eight runs.

Raw runs: `/tmp/memprof-synaps-fb-{before,after}-daemon-N<N>-r1.txt` on bella (the 15 s runs
overwrote the 8 s ones for the same N; the 8 s values above are transcribed from the earlier console).

## Not landed today (day 2/3)

`--attach` driving the TUI over `SocketTransport` (needs A4); `Resync` after
`Lagged` via `turn_replay`; delta coalescing; `--tcp`; HTTP+SSE front-end; `prompt_over_wire` and
`detach_without_abort_over_socket` integration tests (need a secret-prompting tool fixture + `Endless`
script through the actor — the paths are exercised by the actor unit tests and the socket tests above).
