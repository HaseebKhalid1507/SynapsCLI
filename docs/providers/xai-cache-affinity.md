# Grok cache affinity

Synaps sends a routing hint by default so Grok can reuse a cached prompt
prefix across turns. To opt out, set `SYNAPS_XAI_CACHE_AFFINITY=0` when
creating a session:

```sh
SYNAPS_XAI_CACHE_AFFINITY=0 synaps --attach --new
```

Unset or `1` enables affinity. Any other explicit value disables it.
The daemon uses the session's captured environment, even if empty. A resume
can restore the saved switch if the client supplies no environment. Attaching
to a running session does not update it. Without a session snapshot, the
runtime uses the process environment. Workers inherit the switch, **not**
the key.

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
and any savings are not guaranteed. If the provider rejects the key,
start a session with `SYNAPS_XAI_CACHE_AFFINITY=0`.
There is no automatic keyless resend; normal provider retry rules still apply.
