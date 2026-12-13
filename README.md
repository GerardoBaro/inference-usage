# inference-usage

CLI that prints a snapshot of your inference consumption and limits across providers:

| Provider | What it shows | Auth |
|---|---|---|
| OpenRouter | account credits (management key), per-key limit + daily/weekly/monthly usage | `OPENROUTER_API_KEY`, optional `OPENROUTER_MANAGEMENT_KEY` |
| Ollama Cloud (Pro/API) | included + purchased balance, 30-day usage (requests, cost, tokens) | `OLLAMA_API_KEY` |
| OpenCode Go | 5h / weekly / monthly window % used + reset times | `OPENCODE_GO_API_KEY` or `OPENCODE_API_KEY` |
| OpenCode Zen | prepaid balance (micro-cents → USD) | `OPENCODE_API_KEY` (bearer) or `OPENCODE_CONSOLE_COOKIE` |
| Cerebras | API-key validity only — **no public usage/billing API** | `CEREBRAS_API_KEY` |

## Install

```sh
cargo install --path .
```

## Usage

```sh
inference-usage              # table of all configured providers
inference-usage --json       # machine-readable output
inference-usage --only ollama,opencode-go
```

Credentials come from the environment; a `.env` file in the current directory is
loaded automatically (and is git-ignored). Copy `.env.example` and fill it in.
Exit code is `1` if any provider errored, `0` otherwise.

## Notes and caveats

- **OpenRouter credits** (`GET /api/v1/credits`) require a *management* key. With
  only a regular key you get per-key limit and usage instead.
- **OpenCode Go** uses the undocumented `GET /zen/go/v1/usage` endpoint with a
  bearer key; the parser is defensive because the schema is not officially
  documented. Percentages are "percent used" per window.
- **OpenCode Zen**: since the 2026-09 console migration, balance is at
  `GET /console/api/billing/status`. Bearer auth with an OpenCode API key works;
  otherwise set `OPENCODE_CONSOLE_COOKIE` to the `__Host-console_session` cookie
  from a signed-in console session (the old `auth` cookie alone returns 401).
  Amounts are micro-cents (100 000 000 = $1).
- **Cerebras** has no usage/billing API. The tool only verifies that the key
  authenticates against `api.cerebras.ai` and points you to
  cloud.cerebras.ai → Analytics / Billing.
- All endpoints are queried read-only, with a 15 s timeout, concurrently.
