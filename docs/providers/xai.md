# xAI (Grok)

Use Grok models with an xAI account login.

```bash
synaps login --provider xai-auth
synaps --model xai-auth/grok-4.7
```

Requests go to `https://api.x.ai/v1/responses` with `store: false`.

## Models

The model picker reads xAI's live list (`GET /language-models` and `GET /models`)
when you're logged in, so a new text model appears without a Synaps update. Image,
video and voice models are left out. If the list can't be read, the last one stays,
or the built-in one; the log says why.

For a model Synaps has no entry for, the live list supplies the thinking levels,
picture input, context window and price. What the list doesn't say isn't guessed:
only `adaptive` thinking, no pictures, a 200,000-token window, and "price unknown"
in the picker.

Any well-formed id routes to xAI, and xAI decides whether your account has it. One
it doesn't have fails on the first turn with HTTP 404.

### Long chats cost more

Grok chats can grow to the model's full window, 500,000 or 1,000,000 tokens, before
they're compacted. xAI charges double for a request with 200,000 prompt tokens or
more (256,000 on Grok 5 Beta). `/settings` → context window sets a smaller limit.

### Grok 5 Beta

`xai-auth/grok-5-beta` is built in from
[xAI's documentation](https://docs.x.ai/developers/grok-5-beta): a 576,000-token
window and the thinking levels `low`, `medium` (default), `high` and `max`. xAI
gives access to selected accounts, so the picker shows it only when your live list
has it. It hasn't been tested against the real model, only against a scripted
server.

## Thinking levels

| Model | Levels | Default |
|---|---|---|
| `grok-5-beta` | `low`, `medium`, `high`, `max` | `medium` |
| `grok-4.7`, `grok-4.6`, `grok-4.5` | `low`, `medium`, `high`, `xhigh` | `high` |
| `grok-4.3` | `off`, `low`, `medium`, `high`, `xhigh` | `low` |
| `grok-4.20-multi-agent-0309` | `low`, `medium`, `high`, `xhigh` (number of agents) | xAI's |
| `grok-4.20-0309-reasoning` | `adaptive` only | xAI's |

`adaptive` sends no level, so xAI's default applies.

## Pictures and files

Attached pictures, and pictures a tool returns, go along in the request. Nothing is
uploaded to xAI's file store, and no web address is sent.

- xAI takes JPEG, PNG and WebP. A GIF is sent as a PNG of its first frame.
- xAI needs at least 8 pixels per side and 512 in total. A smaller picture is
  enlarged.
- PDFs are sent inline. xAI reads them but doesn't document this. If it refuses such
  a request, Synaps sends it once more with a note in the PDF's place.
- All pictures and PDFs in a chat go along with every request, up to 20 MiB. A chat
  that grew past that on another model (Claude takes more) is refused by Grok until
  you switch back.
- With a remote credential broker, the whole request can be at most 2 MiB.

Each change is noted next to the picture or file for the model to see. Your saved
conversation keeps the original. See [multimodal.md](../multimodal.md) for the
limits that apply to every provider.
