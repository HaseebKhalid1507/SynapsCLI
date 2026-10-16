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

A daemon without this variant rejects the frame (unknown query); hosts treat that as "probe
unsupported".

## 5. What would still need a CLI change

- **Per-provider source** (some providers local, the rest brokered in one daemon): e.g. config
  `auth.local_providers = openai-codex,anthropic` or env `SYNAPS_AUTH_LOCAL_PROVIDERS`, consulted in
  `Runtime::refresh_if_needed` / the OpenAI-compatible token path before the Remote branch. Not
  implemented: today a whole daemon is made local or remote.
