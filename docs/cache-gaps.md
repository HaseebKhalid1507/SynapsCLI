# Offline cache gaps

Pass **API logs** (not request traces) in completion order, oldest first, or
`-` for stdin. Python 3, standard library only; no discovery, network or writes.

```sh
python3 scripts/cache-gaps.py api-log.jsonl.1 api-log.jsonl
python3 scripts/cache-gaps.py --approximate-legacy - < api-log.jsonl
python3 -B tests/test_cache_gaps.py
```

JSON groups split by provider/model, foreground vs worker, affinity and evidence
mode. Add `--size-bands` to split at 32,000 and 128,000 prompt tokens.
Only validated public labels are shown; other names get report-local
aliases. `skipped` and group `counts` explain exclusions. Only `scored` requests
enter bins; first observations, unknowns and errors are **not** cold reads.

- **Strict:** pair consecutive completed, `cache_reuse.status=reported` first
  attempts in the same runtime (workers also require the same handle, never
  the parent). Reject maintenance, retries, failover, rollover, window/model/
  session/affinity changes and overlaps. Require `retried=false` (including
  resends under a fresh trace) and successive `sequence` numbers, so dropped
  log records cannot bridge a gap. Require explicit unchanged route,
  model, system, tools, settings, history and affinity flags on the second
  request. Visible account/slot changes exclude a pair; absence doesn't prove
  account continuity. Require `idle_ms`, `previous_input` (whole prompt) and
  `previous_read`; both token counts must match the prior record.
- **Legacy:** only `--approximate-legacy` scores pairs without `cache_reuse`,
  separately. Require equal tool counts and system byte lengths and no drop
  in message count. These are **estimates**: matching sizes don't prove prefix
  equality, streams may be partial, and zeros may be defaults. Missing token
  buckets never count as zero. Rows without `runtime_session_id` use older
  timing semantics and are always excluded.

Idle bins are in minutes, lower bound inclusive: 0–2, 2–5, 5–10, 10–15,
15–30, 30–45, 45–60, 60+. Strict uses `cache_reuse.idle_ms`; only legacy estimates use
`send - prior.ts` where `send = ts - total_ms` (completion timestamps in ms).
Send-to-send and total duration are separate. Timing summaries give sample
counts and nearest-rank p50/p95; missing first-model-event times (`ttft_ms`)
are omitted, not zeroed.

Prompt = `input + cache_read + cache_write`. Weighted read share is summed
reads / summed prompts. Near-cold means **under 10%** read on one request.
`non_read_tokens_per_request` averages input plus writes, including new work.
API requests are not user turns. These observations don't establish expiry,
cause, savings or provider-wide behavior.
