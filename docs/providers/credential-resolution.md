# How Synaps resolves provider credentials (local login vs broker)

## 1. One credential source per process

`AuthConfig::credential_source()` (`crates/agent-core/src/core/config.rs`) decides once per process
(and again on `/reload`, `Runtime::apply_config`):

| Order | Input | Result |
|---|---|---|
| 1 | env `SYNAPS_AUTH_ENDPOINT` (non-blank) | `Remote { endpoint, machine_token = SYNAPS_MACHINE_TOKEN }` |
| 2 | config `auth.remote_endpoint` (+ `auth.machine_token`) | `Remote` |
| 3 | neither | `Local` |

- Env beats config for both values. A blank env var counts as unset.
- **`Remote` never falls back to the local store.** `scrub_for_remote` clears any access/refresh token
  seeded from `auth.json`; every token comes from the broker's `GET /token`, and only the broker
  refreshes (Anthropic rotates refresh tokens, so exactly one party may refresh).
- **`Local` never contacts a broker.** It reads `auth.json` and refreshes it in place
  (single-flight `LocalBroker`, atomic writes).
- There is **no per-provider mix**: one process is either all-broker or all-local.

## 2. Where the local store lives

`auth.json` = `resolve_read_path("auth.json")`:

- base dir: `SYNAPS_BASE_DIR` if set, else `$HOME/.synaps-cli`;
- with a profile (`SYNAPS_PROFILE` / `--profile`): `<base>/<profile>/auth.json` if it exists, else
  `<base>/auth.json`. Writes always go to the profile dir.

`synaps login` (and `synaps auth login --provider …`) writes there. Each provider is a key:
OAuth `{type:"oauth", access, refresh, expires, accountId?}` or a static key `{type:"api_key", key}`.
Codex login can finish headless: the CLI prints the URL and accepts the pasted
`http://localhost:1455/auth/callback?code=…&state=…` redirect.

## 3. The daemon

`synaps daemon` boots ONE `EngineHost`; its credential source comes from the daemon process's own
env/config at boot. Every session in that daemon shares it. A client's `Hello.env` becomes the
session's tool environment only; it does not change the credential source.

A host that starts the daemon therefore picks the source with that environment (or the base dir's
config). **To prefer the local login** no CLI flag is needed: set neither `SYNAPS_AUTH_ENDPOINT` nor
`auth.remote_endpoint`, and the daemon reads `auth.json` under its base dir.

## 4. Non-secret probe: `SessionQuery::AuthStatus`

`{"type":"cmd","session_id":S,"cmd":{"cmd":"query","id":N,"query":{"query":"auth_status","provider":"openai-codex"}}}`

answers `{"ev":"query_result","id":N,"value":…}` with:

- `Local`: `{provider, source:"local", present, kind:"oauth"|"api_key"|null, refreshable,
  access_expired, expires_at_ms, verdict}` where `verdict` is `ok` | `missing` | `expired`
  (access expired and no refresh token) | `unreadable`;
- `Remote`: `{provider, source:"remote"}`.

It never carries a token, key, account id or path (`auth::local_status`, pinned by tests). `ok`
means Synaps has what it needs to try; a login revoked at the provider shows up only on a real
request (the client classifies that error).

Check `Welcome.features` for `auth_code_login` (§5) first: an older daemon rejects the frame
(unknown query).

## 5. Code sign-in over the daemon socket (`openai-codex`)

A daemon client can sign in without a browser on the daemon's computer (device code flow). The
feature `auth_code_login` covers `auth_status` and these three queries, framed as in §4. None of
them wakes a parked session.

| `query` | `value` |
|---|---|
| `{"query":"auth_login_start","provider":"openai-codex"}` | `{login_id, provider, state:"starting"}`, at once; while a sign-in is starting or pending, that one |
| `{"query":"auth_login_status","login_id":…}` | `{login_id, provider, state}`; `pending` adds `user_code`, `verification_url`, `expires_at_ms`; `failed` adds `reason` |
| `{"query":"auth_login_cancel","login_id":…}` | the same shape; a finished sign-in is left as it is |

- `state`: `starting`, `pending`, `signed_in`, `expired`, `cancelled`, `failed`.
- `reason`: `unavailable`, `rejected`, `exchange_failed`, `save_failed`.
- `{"error":…}`: `remote_source` (nothing is requested or written), `unsupported_provider`,
  `unknown_login` (also after a daemon restart, which ends a running sign-in), `not_owner` (start or
  cancel from a client that only watches an owned session).

The person opens `verification_url` on any device and enters `user_code` within 15 minutes. A
refusal there looks like waiting, so it ends as `expired`.

There is one sign-in per daemon, shared by its sessions. It continues when the asking client leaves
and holds the daemon's idle exit. Success writes the default slot of `auth.json` (0600), and running
sessions use it from their next turn; an existing sign-in is replaced only then. Once the one-time
code has been sent for exchange, cancel does nothing and the state stays `pending` until the result.
A profile that only inherits `auth.json` gets `save_failed`, because writing its own would hide the
inherited sign-ins. `user_code` is only in a `pending` answer to the client that asked, never in a
log, event or journal.

## 6. What would still need a CLI change

- **Per-provider source** (some providers local, the rest brokered in one daemon): e.g. config
  `auth.local_providers = openai-codex,anthropic` or env `SYNAPS_AUTH_LOCAL_PROVIDERS`, consulted in
  `Runtime::refresh_if_needed` / the OpenAI-compatible token path before the Remote branch. Not
  implemented: today a whole daemon is made local or remote.
