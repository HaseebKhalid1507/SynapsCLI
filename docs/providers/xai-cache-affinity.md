# Grok cache affinity (experimental, off by default)

Set `SYNAPS_XAI_CACHE_AFFINITY=1` when creating a session to opt in:

```sh
SYNAPS_XAI_CACHE_AFFINITY=1 synaps --model xai-auth/grok-4.5
```

Only `1` enables it. The daemon uses the session's captured environment,
not its own when a snapshot is present. A resume can restore the saved
switch if the client supplies no environment. Attaching to a running session
does not update it. Without a session snapshot, the runtime uses the process
environment. Workers inherit the switch, **not** the key.

Only `xai-auth` Responses conversation turns send `prompt_cache_key` in the
JSON body. It is a random UUID, not derived from prompts, paths, trace IDs,
session IDs or credentials. No new headers, server-side conversation state,
or extra calls. It is stable across turns, driver ticks, tool rounds and
existing same-body retries. A new runtime, resume, clear, compaction, context
rollover, model change, auth reconfiguration/reload, prompt-stack reload or
visible broker selector change starts fresh. A broker can change the actual
account invisibly (including automatic selection); this is **not** account
isolation. Local brokers get the exact serialized bytes; remote brokers get
JSON and serialize it themselves.

The UUID is runtime-only, independent of telemetry, and removed before
`/trace next content` writes its capture. The switch itself is ordinary
session environment data. Cache retention, acceptance by the OAuth route
and any savings are not guaranteed. If rejected, stop the experiment and
start a session with `SYNAPS_XAI_CACHE_AFFINITY=0` or the variable unset.
There is no automatic keyless resend; normal provider retry rules still apply.
