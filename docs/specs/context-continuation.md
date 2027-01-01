# Automatic context windows — experimental implementation

## Intent

Context pressure is a work-planning signal, not a cliff or a claim about model
intelligence at a particular token count. The operator's starting heuristics:

| Effective window | Begin preparation | Prefer rollover |
| --- | ---: | ---: |
| 200,000 | 140,000 | 180,000 or earlier hard reserve boundary |
| 1,000,000 | 250,000 | 400,000 |

Intermediate sizes interpolate; larger windows keep the 250k/400k bands.
These are tunable heuristics, not provider quality guarantees. Current usage is
the existing request-aware conservative estimate, not exact tokenizer counts
or a learned cost optimizer. Reserves include system/tools, output/thinking,
likely tool result growth, safety margin, and the pressure advisory.

At ~350k of a 1m window, finishing a spec is legitimate. Starting the plan's
large implementation belongs in a fresh window. `plan -> execute` or `new_task`
at/above preparation pressure requests rollover. Ongoing execution can continue
through preparation. At the rollover band, `plan`/`wrap_up` get at most two
additional provider rounds (configurable 0–8). Re-reporting phases, lower token
estimates, or mode toggles cannot replenish this allowance. Hard capacity wins.

Task phases are model reports, not an independent proof of task complexity.
`context_checkpoint` must be called alone; batched calls are rejected before
any tool in that batch executes. This does not authorize any filesystem,
network, deployment, or delegation action.

## Enablement

Default is off. On supported Unix hosts:

```text
/context auto
/context status
/context off
```

These commands change only the current runtime. For persistent opt-in:

```text
context_management.mode = auto
# Optional; omitted/auto thresholds use the table above:
context_management.pressure_tokens = auto
context_management.rollover_tokens = auto
context_management.reserve_tokens = 16000
context_management.finish_rounds = 2
# Successor footprint after a rollover; auto = min(100000, 2/3 of pressure):
context_management.target_tokens = auto
```

### Long-idle event sessions (optional)

For a dedicated session that wakes on events, start it with
`SYNAPS_EVENT_IDLE_ROLLOVER=1 synaps --attach --new` and enable `/context auto`.
`/context status` shows the option. Only `1` opts in. A captured session
environment takes precedence over the process environment, even if empty.
Attaching to an existing session does not change it. To stop, resume with
`SYNAPS_EVENT_IDLE_ROLLOVER=0` or turn off automatic context management.
Explicit pressure, rollover or target overrides disable this optimization.

Before the first request of a foreground event turn, Synaps can roll a
prompt of at least 120k tokens toward 60k if the previous event turn
finished at least 40 minutes ago. This is a size heuristic, not a cache
expiry claim. The same rule applies across providers, without pings or
summary calls. Recent cache refreshes and evidence of a one-hour prefix
can veto it. There is no idle timer to wake the session. The clock starts
empty after a restart or context reset. Typed turns and workers never opt
in through message text, and follow-up tool rounds do not recheck the gap.

The normal policy takes priority, including hard limits and cooldowns.
Pending workers, unavailable retrieval tools, planning or wrap-up, or fixed
overhead already at the target skip the early rollover. Mandatory history
can exceed the target. Eligible older evidence remains searchable, but
more frequent rollovers may require more retrieval. Measure input per
completed task and check continuity, not just cache hit rate.

### Successor size

`target_tokens` is the size a rolled-over context aims for, measured over the
same footprint as the policy's usage (system prompt + tool schemas + retained
messages). An explicit value must be positive and below the effective pressure
threshold. When a provider has reported usage for a recent request, the target
is read in provider-reported tokens (what the status bar shows) and converted
with that request's ratios; otherwise it is applied to the conservative
estimate directly. The fixed part (system prompt + tool schemas) is taken as
counting about 1:1 in both units, so only the rest of the target is converted,
at the sample's messages-only ratio (estimate - fixed) / (provider - fixed). The
whole-request ratio blends the two and over-sizes the successor when the fixed
part is large (~10% over a 100k target with a 59k fixed part). When no
messages-only ratio exists (the
provider count does not exceed the fixed part) or it lies outside 0.5–2.0, the
whole target is converted at the whole-request ratio as before. The fixed
part is assumed to count about 1:1, and the sample's messages and the
successor's are assumed to have comparable messages-only ratios. With a fixed
part lower in provider units, comparable message ratios, and a successor
smaller than the sampled request, this approximation biases downward; other
shapes can overshoot.
A sample applies only to the model whose request
produced it (switching models falls back to the estimator until that model
reports usage), and only when the provider count is nonzero and the
estimate/actual ratio lies within 0.5–2.0. Any newly booked usage replaces the
sample; an out-of-band or zero count clears it and the conservative estimate
applies. Usage is input
plus cache read plus cache write; the transport reads an omitted cache field as
zero and cannot distinguish it from a reported zero (an understated count shows
up as a high ratio and is rejected by the band above). Transports that do not
report usage never calibrate.

The 2/3-of-pressure ceiling caps only *optional* retention. The mandatory set
(below) plus the continuation message can exceed it, and even the pressure or
rollover thresholds. That case is not handled by selection: hard admission
still refuses a request that does not fit, and a successor that cannot shrink
by more than 1,024 tokens is reported as an unproductive rollover and deferred
(item 3), so it does not loop. A rollover whose archive cannot be saved is
deferred the same way: the history is unchanged, the turn goes on, and the
rollover is tried again after the same cooldown. At hard capacity or a time
checkpoint a failed archive still ends the turn, with the history kept.

User-facing pressure notices show only the estimated token count, not internal
phase names or task-planning instructions. `/context status` reports the
configured capacity, current window, and effective thresholds.

Auto mode alone is not a pressure signal. Model advisories are request-local and
sent only when the current state changes (preparation, bounded finish, an
unproductive rollover, or a failed archive), not on every tool round. The one exception is a due
rollover waiting on workers: that reminder rides every deferred round, because a
single notice scrolls out of attention while the wait goes on. UI notices stay
edge-triggered. Normal/disabled assessments and committed rollovers clear stale
advisory state. These notices never enter durable history; their bounded size is
included in admission reserves.

The model should continue normal work, reporting substantial task boundaries,
not writing routine progress logs. Checkpoint notes are optional, a few lines of
unfinished state and next action; no speculative summary/spec is required for
context management. After rollover, use retained messages and the working note
first. Search/fetch archived history only for a specific missing fact, not to
reconstruct completed work. These guidance changes do not relax hard capacity,
phase/finish allowances, worker gates, or the durable-head barrier. Conservative
token estimation and the configured thresholds/reserves are unchanged. On Codex,
the effective system prompt (including this guidance) is sent once, in
`instructions`, not also as a synthetic system message in `input`. This does not
change historical message translation or other providers' system placement.

`memory_context` controls continuous-memory consent, not context-window usage.
For a consent status read, agents should send `{"action":"status"}`. Providers
that require every schema property can instead send:

```json
{"action":"status","mode":null,"capture_tools":null,"expires_minutes":null}
```

Only these three optional fields accept null as omission. Non-null `mode` and
`capture_tools` apply only to enable proposals; non-null `expires_minutes` applies
only to enable/recall_once. Other supplied values are rejected without changing
consent. Model calls still cannot enable durable capture or confirm history
import; Axel's control-only tool capability also cannot grant one-shot recall
(use `/memory once`).

For an isolated test profile, `/context auto 20000 120000` supplies lower
session-only thresholds. Do not use test thresholds as production defaults.
Invalid config disables the policy with a warning. Model tools cannot enable
it. Opt-in authorizes local archival of eligible content from the session;
this is independent of continuous-memory capture/recall consent.

`context_checkpoint(phase, note?)` is registered only in enabled streams. The
host assesses before provider rounds and rolls over automatically at a safe
tool boundary. `memory_search` and `memory_fetch` must remain executable and
present in the actual schema; disabled or revoked retrieval prevents rollover.

## What changes at rollover

The **same persisted session and live environment** continue. The active
provider context advances to another window. It does not restart the process,
reset spend or turn limits, migrate workers, acquire new permissions, or call a
summarizer. Headless chat's old automatic in-place compaction is suppressed in
this mode; manual `/compact` is unchanged. `run_single` rejects this mode rather
than silently behaving differently; the TUI/chat streaming engine supports it.

1. If workers are running or finished-but-unreconciled, wait up to four admitted
   rounds (`WORKER_ROLLOVER_GRACE_ROUNDS`) for the model to collect them, then
   roll over anyway. At hard capacity, never wait. Workers are not migrated or
   cancelled; the successor envelope lists each one still tracked (handle,
   agent, state, age, the dispatch preview) and says not to re-dispatch it, so
   its completion wake is collected in the new window. Do not replay unknown
   tool effects. (An unbounded wait let a session with near-continuous workers
   grow ~240K tokens past the threshold until hard capacity refused every
   request, including the round that would have collected them.)
2. Prepare a smaller context under `target_tokens`. Always kept: the
   continuation message and working note, system/developer messages, the last
   assistant/result tail, the request that started the current turn (when a
   turn is admitted the host tags a new plain user request with a stable
   `_synaps_turn` id that persists with the session; interruption markers
   never start a turn, so a re-entry with only markers, pushed events or tool
   traffic since (e.g. cancel, save, resume, event wake) keeps the recorded
   start; like `_synaps_context`, the key is stripped from every provider
   request, including the compaction transport), and every user turn carrying an attachment (image,
   document, ...) because the archive excludes those payloads and could not
   return them. All of these keep their tool-call/result groups and are kept
   even if together they exceed the target (hard admission still applies). The
   session's first request is pinned if it fits ~30% of the target; a larger
   text-only one is replaced by an archive pointer and preview carried into
   later windows (one with an attachment is never stubbed). Remaining
   user-authored turns fill the budget newest-first: every typed request that
   fits first, then pushed `<event …>` messages fill whatever room remains up
   to the target. Retained messages keep source order and their complete
   tool-call/result groups; no tool result is synthesized. The continuation
   message lists what was not retained (count plus one line per recent item,
   bounded to ~2k tokens) and points to `memory_search(source=history)`; the
   archive still seals the full eligible history.
3. If retained material cannot meaningfully shrink at a soft boundary, keep the
   current history and continue only if the full request still passes hard
   admission. Reassess after four admitted rounds or an 8,192-token footprint
   change; repeated phase reports do not force another attempt. No archive,
   window advance or budget reset occurs for this no-op. If the current request
   cannot fit safely, stop without clearing history. User constraints are not
   summarized away: dropped turns stay archived and indexed. See `context-rollover-recovery.md`.
4. Seal the old eligible source projection and working note to a private archive,
   with data/directory sync and retry deduplication. Verify the note before commit.
   With the file store a window over the limits of one archive is sealed as
   several archives instead of failing (see "A window over the limits of one
   archive" below).
5. Request a frontend durable-head checkpoint. The frontend validates the logical
   session ID, preserves host metadata/accounting and saves a full snapshot in
   either persistence mode. Only a successful durable acknowledgement permits
   the runtime to publish the new window and dispatch another provider round.
   A private message marker identifies the window/archive for resume (and
   lists the archives of a window sealed as several); it is removed before
   provider wire serialization.
6. Continue with the same turn meter, authority, tools and runtime state.

Archive retry deduplication is bound to the persisted session ID, while retrieval
remains project-scoped. Independent sessions therefore do not accidentally
share a retry/tombstone identity. Resume restores the saved window before the
first request; clear/session switches/manual compaction discard the previous
task note and phase without changing the host opt-in setting. Hidden checkpoint
notes and synthetic continuation envelopes are excluded from source indexing.

The source projection excludes system/developer prompts, private reasoning,
restricted/sensitive content and binary blocks. Ordinary text and eligible tool
evidence are screened/redacted, not summarized. User-authored images remain in
active context; the archive does not claim to preserve every original byte.
Redaction is defense-in-depth, not a universal secret detector.

### A window over the limits of one archive

One archive holds at most 4,096 source messages, 16 MiB of eligible input,
65,536 visited input nodes at depth 32 or less, and 16 MiB once serialized.
A window over any of these used to fail the seal with "archive commit failed;
history retained", so the rollover failed, the turn ended, and the same window
failed again on every later attempt.

Such a window is now sealed as
several consecutive archives, "parts". The store fills the window part by
part from its start: a part runs from where the one before ended until the
next message would take it over a limit (moved back so that the next part does
not begin with tool results, where it can), and a part that is only found too
large once written is tried again at the largest power of two messages below
its length. Where a part ends therefore depends on the messages before its
end and not on how many follow. The limits are unchanged; every part is an
ordinary archive, fetched by its own id. Together the parts hold each archivable message of the
window once, in order. The working note is stored with the last part. A window
within the limits is one archive, and everything about it is as before: the
same archive, the same continuation message, the same marker, the same hook
event.

Only a single message that is over a limit by itself cannot be cut out. It is
stored as a part of its own in reduced form, by as little as makes it fit:
first without the tool inputs that are too large, then without any tool input,
then with long strings and block lists cut short. Each omission is marked in
place with its size and the stored message carries `_archive_reduced`. This is
the one case where the archive is not exact, and the continuation message says
so.

**The continuation message.** For one archive it reads as it always has:

```text
Earlier eligible source evidence: ctx-<id> (212 messages), available via memory_search(source=history) and memory_fetch if a specific needed fact is missing.
```

For several parts it lists every part in source order, each with the range of
the window's source messages it covers and the number of messages stored
(fewer than the range when system messages or restricted content were left
out), marks a part that holds a reduced message, and says how to read the
indices:

```text
Earlier eligible source evidence, in source order: ctx-<id A> (source messages #0-#2499, 2431 archived), ctx-<id B> (#2500-#2500, 1 archived, 1 reduced), ctx-<id C> (#2501-#4999, 2402 archived), available via memory_search(source=history) and memory_fetch if a specific needed fact is missing; within each archive memory_fetch's source_index starts again at 0: source message #i is the row whose source_index is i minus the first number of its range, and since start counts archived messages it is at that start or a lower one. 1 message was too large for one archive and is stored with its oversized payloads omitted, each marked in place.
```

- `memory_fetch(ids=["ctx-<id>"], start, limit)` works on each part by itself;
  `start` counts that part's stored messages from 0.
- A `#i` in the list of dropped requests is an index in the window. The part
  whose range contains `i` holds that message, as `source_index = i - first`.
  That is not the `start` to fetch it with: `start` counts stored messages,
  and a part stores no more messages than it covers, so the row is at
  `start = i - first` only when nothing before it in the part was left out,
  and otherwise at a lower `start`. The message says so, because a model
  that passes `i - first` as `start` reads a later message or none.
- Two parts with identical content are one archive, listed once per range.
- At most 32 parts are listed by id, always the last ones, which hold the
  newest messages. Earlier parts are counted with the range they cover (`5
  earlier archives not listed here (source messages #0-#49), ctx-<id>
  (#50-#59, 10 archived), ...`) and are found with
  `memory_search(source=history)`.
- Fewer are listed when naming them all would fail a check. The new window's
  size is estimated before the seal, when the parts are not known, and the
  estimate assumes as many parts as the message limit alone implies: one for
  a window of up to 4,096 messages. Both checks (does the rollover make the
  window more than 1,024 tokens smaller, is the new window under the request
  budget) are made on that estimate. After the seal both are made again on
  the real message, and while it fails one, a part is taken off the list,
  earliest first, down to one. A listed part costs about 30 tokens. Nothing
  is sealed again, and every part stays in the marker (below).
- With one part listed the list cannot get shorter. A window that was taken
  for one archive and sealed as several is then still longer than the
  estimate, by the wording of the longer sentence: under 200 tokens whatever
  the number of parts. The 1,024 tokens of the first check are a margin, and
  a rollover that saves that little less is still made. The request budget
  is a limit, and it is held before the seal: a rollover whose message
  could be at or over it with one part listed is refused there, with the
  history kept and nothing written ("Refused before the seal", below).
- A stub for a first request too large to keep names the part that holds it.

**The marker.** `_synaps_context.archive` is the id of the last part, the one
that holds the note, so resume reads one id whether the window was one archive
or several. For a window sealed as several parts, or with a reduced message,
the marker also has `archives`, every part in order (never capped):

```json
"archives": [
  {"id": "<id A>", "first": 0,    "count": 2500, "messages": 2431},
  {"id": "<id B>", "first": 2500, "count": 1,    "messages": 1, "reduced": 1},
  {"id": "<id C>", "first": 2501, "count": 2499, "messages": 2402}
]
```

`first` is the index in the window of the part's first source message, `count`
the source messages it covers, `messages` the messages stored, `reduced` (only
when not 0) those stored reduced. The archive files record nothing about each
other, so this list, saved with the session head, and the per-part
`on_context_archived` events are the only record of how a window was cut.
Resume reads `archives` back only to check it (below); nothing is rebuilt from
it. Like `archive`, it describes the window just archived and is replaced at
the next rollover, after which those parts are ordinary archives found by
search.

**Resume.** A chat that rolled over in parts restores exactly as one that
rolled over into a single archive: the window number and the last part's id,
once that archive is found. (So forgetting the last part of a window with
`memory_forget` has the effect forgetting the single archive has: the window
count is not restored. Forgetting another part does not.)

The archive is looked for in the store of the project the chat is resumed in.
That is where the rollover wrote it when the chat comes back in the same
project: a daemon reload or restart, a parked chat woken, `--continue` from a
folder of that project. A chat continued from a folder of another project
takes that folder's project, where the archive is not, and goes on at window 1
without an archive link.

- **Not found** settles it, and is logged: a warning names the archive and the
  project whose store was searched and says which it was, the chat has no
  project, the project has no archive store, or the store does not hold the
  archive (missing, forgotten, or sealed in another project).
- **A lookup that failed** for any other reason (the store is busy, something
  in it cannot be read) settles nothing. It is logged, the chat goes on, and
  the lookup is made again at the next request, once, until it finds the
  archive, finds that it is not there, or the chat rolls over: a committed
  rollover settles the state with the window it made, numbered from window 1.
- **The other parts.** For a head that lists several parts, each listed id is
  looked up as well, in the background, and the log names every one the store
  cannot give back. This is a warning only: the continuation message still
  lists the part, and the resume neither waits for the check nor depends on
  it. At most 64 ids are looked up, the first of the list, each once; the
  rest are logged as one count.
- **Only an id is used.** The marker comes from a session file. A value in
  `archive` or in an `archives[].id` that is not 32 lowercase hex characters
  is not fetched and not written to the log: a marker whose `archive` is not
  an id counts as "not found" and the log gives its length, and such
  entries of `archives` are counted.

The lookup reads a file and can wait for a busy store; the continuation state
is not locked while it does.

**Interrupted between parts.** Each part is written and synced by itself. If
sealing stops after some parts (a full disk, a store locked by another process
for more than five seconds, a cancelled turn), the rollover fails with the
history kept, exactly as a failed single seal does: no new window, no marker,
no hook event, so a partial window is never recorded or announced as a whole
one. The parts already written stay on disk as ordinary archives that no chat
refers to; they are searchable and are not cleaned up. The next attempt seals
the window as it then is. A part whose content is already on disk is found
there and not written again, so an attempt on the same window writes only what
is missing and returns the list the first one would have returned. After a
failed turn the window has usually grown, by the user's message at least.
Because a window is filled from its start, the new attempt's parts are the
earlier ones up to the last: every part that was full is found on disk and
not written again. Only the earlier attempt's last part, which ended where
the window then ended, is not come to again: its messages are stored once
more in the new last part or parts, and it stays on disk unreferenced. Only
the list of the attempt that completes is recorded and announced.

**Refused before the seal.** A rollover whose new window would not be under
the request budget is refused before anything is written. The seal decides
the parts, so the check is made on an upper bound: the message with one part
named (the shortest it can be made after the seal) and every number in its
sentence as wide as it can be for a window of that length. That is up to
about 200 tokens more than the message of a window sealed as one archive, so
a rollover is refused that much below the budget whether or not the window
turns out to be split. The same check after the seal stays as a last line.
It can still refuse in one case: the message carries the note the store
returns, which is the note after the store's redaction, or, when the last
part's content was already sealed, the note stored with it then; a returned
note longer than the one given is not known before the seal. The error then
says that the window's archives were already written.

Extensions are told of a window's archives (`on_context_archived`, one event
per part) only when the rollover is committed: every part is on disk, the new
head is saved and acknowledged, and the engine has moved to it. A rollover
given up before that announces nothing. If the process dies after the save and
before the events are sent, the saved head names archives no extension was
told of, and nothing sends the events later.

Cancellation before head publication preserves active history. An already-running
atomic archive write can finish after cancellation, leaving an unreferenced
eligible segment. Archive failures prevent replacement. Once head publication is
requested, cancellation is not raced against its atomic save: the candidate may
already be on disk. A missing/error acknowledgement stops further inference and
blocks ordinary saves/automatic turns until explicit recovery; it never writes
old history back over an ambiguously committed head. TUI recovery re-reads after
any detached writer and durably republishes the loaded head before clearing
latches. Cross-session recovery refuses while deferred work remains, rather than
automatically delivering the previous session's work into another conversation.
Unsupported consumers fail
closed. Host reset epochs prevent late acknowledgements from mutating a reloaded
conversation, including a reload with the same logical session ID.

The archive is synced first; the session snapshot rename is the logical head
commit, followed by directory fsync before acknowledgement. This is an ordered
publication protocol, not a general multi-file transaction: a crash before head
commit can leave an orphan archive and the older session head. After successful
acknowledgement, the new head is durable subject to filesystem/device guarantees.
Exactly-once external effects across a process crash are not promised.

Snapshots now use storage-only `_journal_generation` metadata and matching v2
journals. Stale journals cannot replay into a shortened or same-length replacement
head. Legacy unmarked snapshots/v1 journals remain readable and migrate on save.
Older binaries can read the snapshot but cannot replay v2 deltas; fold the journal
through a JSON-mode save with this implementation before downgrading. Prefix
validation costs O(history) CPU while append writes remain delta-sized. Async
session saves are ordered in-process through blocking-worker completion, even if
the awaiting frontend is dropped; concurrent processes writing the same session
are not supported. Ordinary bound snapshot rotation syncs before discarding old
journal deltas. No existing sessions are proactively migrated.

Known responsiveness limit: TUI checkpoint persistence currently awaits in the
event handler; RPC holds its state lock while saving. A stalled filesystem can
therefore delay cancellation/UI handling. A timeout must never clear the durability
block or permit inference; moving save ownership out of those control paths is
follow-up work.

## Short retrieval tools

```text
memory_search(source="history", query="failed approach", limit=8)
memory_fetch(ids=["ctx-<exact-returned-id>"], start=0, limit=8)
```

`source=notes` (default) retains the existing note-store semantics. History
results contain opaque IDs and bounded snippets, newest archive first. When the
file store's scan budget (below) stops a search before the oldest archive, the
result ends with one line saying so, with the number actually read, for example
`(searched the 1024 most recent archives; older ones were not scanned)`, so
that an empty result is not read as "nothing older exists". Fetch returns
source indices (within the fetched archive: for a part of a window sealed as
several, counted from that part's first message);
large messages support `offset_bytes` within the message at `start`, with a
continuation hint. Output is bounded to about 24 KiB. Existing note IDs remain
unchanged. Fetch/search failures are not replaced with made-up history.

`memory_forget(id="ctx-...")` explicitly deletes that archive projection and
retains a tombstone. Normal rollover never invokes forget. This does NOT erase
other sessions, active context, derived notes, OS backups, or copies under other
IDs. Retry of the same sealed projection is denied after forgetting; a different
projection may still contain duplicated material. This is exact-projection
suppression, not content-wide erasure.

Archives live under the private `context-archives/<scope-hash>/` directory,
separate from ordinary session-retention cleanup. That directory holds numbered shelves, `s000001/`,
`s000002/` and so on, each with at most 128 archives, one `<archive id>.json`
per archive. A full shelf is followed by a new one. The store has no limit on
how many archives a project holds or on their total size, and sealing never
deletes, moves or replaces an older archive: only `memory_forget` rewrites a
file, the one it names, and a forgotten archive keeps its place as a tombstone.
An archive's id is 32 hex characters, one half of its digest: the first half,
or the second when something else already has the first as its name. Nothing
may work an id out from a digest or the other way round; the id an archive has
is the one its seal returned, and that is the name of its file. Fetching by id
opens one file and never scans the store.

A directory written by an earlier version keeps its `000.json` to `127.json`
slot files. They are read and tombstoned where they are, with no migration
step, and nothing is added to them. An earlier version pointed at the same
directory sees only those slot files, not the shelves.

Limits on one archive: 16 MiB eligible input/serialized segment, 4,096 source
messages, 65,536 visited input nodes and depth 32. Excluded message
and media payloads and ignored metadata do not consume eligible byte budget;
their opaque descendants are not traversed. Admitted tool arguments/results
still count. A window over these limits is sealed as several archives by the
file store (above); only a message over a limit by itself is stored reduced,
and marked.
See [eligible-input budgeting](archive-eligible-input-budget.md).
A full disk, a permission error or an archive that another process keeps locked
for more than five seconds still
stops rollover with history retained; there is no automatic source eviction or
tombstoning. History search is a bounded scan, not a large-corpus search
engine: it reads archives newest first and stops after 1,024 archives or
256 MiB. The files-to-Axel migration carries at most 128 archives / 256 MiB
and refuses a larger store rather than importing part of it.
Non-Unix archive operations fail explicitly; enabling via the command is refused.

Concurrency: seals and forgets on one project's archive (rollover seals,
`memory_forget`, subagents in the same process) wait for each other
in-process (not in FIFO order) and fail as busy if not admitted within 30
seconds; a seal and its stored note are one operation. A lock held by another
process is tried again for up to 5 seconds; only after that does the operation
fail closed ("archive busy"; history retained). The lock is released
explicitly, so a child process forked concurrently by another thread cannot
keep it held. A caller canceled before its operation holds both locks reads and
writes no records (opening the store may already have happened); after that the
operation completes.

Fetch and search take no lock for archives on shelves, so they are never busy
and never wait behind a seal. That is safe because of how the files are
written: an archive is written to a temporary file and renamed onto its name
only when it is complete, a live archive is never modified, and forget renames
a complete tombstone over it. A read that overlaps a forget of the same archive
therefore returns the whole archive (the read came first) or "not found" (the
forget came first), never part of one; once forget has returned, every read is
"not found". These reads change nothing on disk, so a file or directory whose
mode was loosened by hand stays that way until the next seal or forget touches
it. The old `000.json` to `127.json` slot files are still read under the lock,
with the same 5 second wait: a fetch of an id that is on no shelf, and a search
that the shelves did not fill, take it when such files exist.

## Axel integration: one selected memory authority

**Removed in 0.12.0.** The memory backend switch is gone: the file store is
the only archive store, `memory.backend` and the keys beside it are removed
keys that a config may still hold (one warning per start), and Axel is an
extension. What follows describes the removed design and is kept as history.

**Shared-repository update:** the host now uses one shared brain with durable Git
repository scopes. Worktrees share repository memory; migration of existing path
scopes is explicit. Context-head durability and capture consent remain independent.


The unified host service now covers explicit notes, eligible source archives,
consented capture/recall, prior-session import, atomic legacy migration and memory
retention. In Axel mode rollover
projects source in memory and persists it directly in the same `.r8` database;
short history tools never fall back to the legacy archive. The durable frontend
head acknowledgement still gates further inference. Independent plugin/MCP memory
routes are disabled, rather than remain a second writable memory authority.

Migration is implemented but never automatic: metadata preview, exact digest and
explicit source/target scope precede one bounded transaction. Existing source
notes/archives and the installed plugin are untouched until the operator elects
cutover. Absolute expiry, restrictive policy and deletion evidence are preserved.
No real existing memories were migrated by implementation/testing.

## Evidence and remaining limits

Tests cover anchors, Plan->Execute at 350k, bounded extensions/hard limits,
config defaults/validation, private atomic archives, redaction, retry/tombstones,
large-message pagination, mixed tool pairs and images, cancellation, and an
actual loopback stream that rolls over between tool rounds. The off path
retains existing provider request behavior.

Live test in tmux `8:0.1`, isolated synthetic profile, extensions disabled:
Astra called plan then execute; the UI announced context window 2; history
search/fetch recovered `ROLLOVER_EVIDENCE_COBALT` and checksum `blue-27`.
Lower thresholds exercised the real control flow without sending a 350k-token
live request. No cost/quality improvement claim is inferred from that smoke.

Remaining work includes richer thread-level derivation graphs,
multi-process active-head coordination, actual-token/cost calibration,
large-corpus indexing, and portable archive support. The prototype intentionally
retains every real user turn; instruction-heavy histories may stop instead of
shrinking. Keep it opt-in until these limits have been reviewed.

### Validation record

- `cargo test --workspace --no-fail-fast -- --test-threads=1 --skip ui_catalog_fetch_github_copilot_returns_prefixed_chat_models`: **3,866 passed, 21 ignored, 1 filtered**, 118 targets. The filtered test is the previously reproduced ambient Copilot-account catalog test.
- `cargo clippy --workspace --all-targets`: completed with existing warnings; no new warning in the added modules.
- `cargo build --release --locked --offline --bin synaps`: succeeded.
- Release binary was started in test pane `8:0.1` with the isolated synthetic profile; after restart, context status restored window 2 and a new history search recovered the same source ID. No global config or installed binary was replaced.

**Reserve caveat:** the table is a soft policy, not a promise of dispatch at
those counts. Hard capacity comes first whenever the next round's reserves
leave less than the band: the 15% safety margin, the next tool result (10k
at the default 30 KB cap), the advisory, and the next round's expected
output. The output reserve is the thinking budget (16,384 for adaptive/off)
plus 16,384 of response, capped at the model's `max_tokens`
(`EXPECTED_RESPONSE_TOKENS`); it used to be the whole `max_tokens` (128k
for Opus), which put hard capacity at ~31.5k on a 200k Opus window. That
ceiling is not room a request needs: Claude 4.5 and later accept input +
`max_tokens` over the window and stop at the window
(`model_context_window_exceeded`,
<https://platform.claude.com/docs/en/build-with-claude/context-windows#context-window-overflow-behavior>);
for the earlier models that reject it, the request builder clamps
`max_tokens` to the room the input leaves. Hard capacity is now ~126.7k on
200k and ~806.7k on 1m (high or adaptive thinking), so on 200k it still
precedes the 180k rollover band (the margin and tool result alone take
40.5k) and the 140k preparation band; on 1m both bands govern. The
350k/1m policy scenario is tested without changing those safeguards.

### Post-review hardening

- Shared boot, `/resume`, clear/new session and manual compaction reset
  continuation bookkeeping at the appropriate lifecycle boundary. Status is
  correct before the first model request, without displaying internal phases.
- Progressive-disclosure catalog rebuilds preserve the opted-in retrieval
  surface; removed/disabled tools are not restored.
- Archive sealing uses the persisted session ID for deduplication, while
  read/search stay project-scoped. Forgetting one session's identical source
  projection does not tombstone an independent session's record.
- Neither synthetic continuation envelopes nor `context_checkpoint` note
  arguments are indexed as original source evidence on later rollovers.
- History-tool scope and base-directory bindings are captured before moving
  work onto a blocking thread.
- Final release pane check (before inference): `window 2 | capacity 1000000 |
  pressure 250000 | rollover 400000`; the earlier synthetic test overrides
  have been removed from the test profile. Installed/global Synaps is unchanged.

### Resumed durability follow-up

The resume experiment located `CONTEXT-ROLLOVER-RESUME-C12D603E`, fetched its exact
returned checkpoint ID, and verified clean branch `feat/context-continuation` at
`c12d603e`. The existing test pane still showed window 2 with 1m capacity and
250k/400k thresholds; it was inspected without sending a prompt or restarting it.

The follow-up adds the archive-before-durable-head barrier described above,
generation-safe journal recovery, frontend save/auto-turn failure latches and
runtime reset-epoch checks. Synthetic tests cover acknowledgement ordering,
rejected/unhandled checkpoints, blocked retries, stale journal crash states,
post-publication errors, session identity and detached-writer ordering. The real
loopback stream test verifies no second provider request before successful head
persistence and no second request at all after a failed save. This is not a new
large live-context or cost/quality benchmark.

The subsequent full backend integration resolves the independent notes/history/
capture routing gaps. No global
configuration, installed binary, plugin, external checkout or stored memories
were migrated by this follow-up.

Follow-up validation (synthetic/offline except the previously established ambient
catalog exclusion):

- Workspace: **3,898 passed, 21 ignored, 1 filtered**, 118 targets, using
  `cargo test --workspace --offline --no-fail-fast -- --test-threads=1 --skip ui_catalog_fetch_github_copilot_returns_prefixed_chat_models`.
- `cargo clippy --workspace --all-targets --offline`: succeeded with existing
  warnings, no warning in the new durability modules.
- `cargo build --release --locked --offline --bin synaps`: succeeded.
- Tool-schema drift, LOC ratchet, ignore ratchet, and `git diff --check`: passed.
- Workspace formatting check still reports pre-existing differences in untouched
  files; changed Rust files were formatted without unrelated churn.
- Logs: `/tmp/context-resume-workspace.log`, `/tmp/context-resume-clippy.log`,
  `/tmp/context-resume-release.log` and their `.exit` files. The release artifact
  was rebuilt locally; the running test pane and installed binary were not replaced.


### Wall-clock successor semantics (2026-09-06)

A successfully archived, durably acknowledged successor now starts a fresh
wall-clock segment; it no longer carries the original window's elapsed time.
This resets elapsed time only, not permissions, cumulative tool/cost/usage limits,
worker dispatch limits or autonomous grant deadlines. `/context auto` also makes
elapsed-time exhaustion request a successor even below context pressure. A
low-pressure time successor need not shrink the history, but must fit the request
budget and pass the same archive, tool-admission, worker and durable-head barriers.
Zero allowance and inference-free successor loops stop. Cancellation remains
checked before the next request; failed saves never renew time. A normal completed
answer still ends the stream; this is not an implicit autonomous plugin loop.
