# inference-usage

CLI that prints a snapshot of your inference consumption and limits across providers:

| Provider | What it shows | Auth |
|---|---|---|
| OpenRouter | account credits (management key), per-key limit + daily/weekly/monthly usage | `OPENROUTER_API_KEY`, optional `OPENROUTER_MANAGEMENT_KEY` |
| Ollama Cloud (Pro/API) | included + purchased balance, 30-day usage (requests, cost, tokens) | `OLLAMA_API_KEY` |
| OpenCode Go | 5h / weekly / monthly window % used + reset times | `OPENCODE_GO_API_KEY` or `OPENCODE_API_KEY` |
| OpenCode Zen | prepaid balance (micro-cents → USD) | `OPENCODE_API_KEY` (bearer) or `OPENCODE_CONSOLE_COOKIE` |
| Cerebras | API-key validity only — **no public usage/billing API** | `CEREBRAS_API_KEY` |
| DeepSeek | prepaid balance (amounts and currency come from the payload) | `DEEPSEEK_API_KEY` |
| Custom (via `add`) | API-key validity only — one authenticated GET per run | env var you choose |

## Install

From crates.io (once published):

```sh
cargo install inference-usage
```

Or from a local checkout:

```sh
cargo install --path .
```

Prebuilt binaries for Linux and macOS (amd64/arm64) are attached to each
GitHub release tag.

## Usage

```sh
inference-usage              # table of all configured providers
inference-usage --json       # machine-readable output
inference-usage --only ollama,opencode-go
inference-usage --total      # append a summed USD balance line after the table
inference-usage --all        # also show "set X to enable" hint rows for unconfigured providers
inference-usage --no-color   # plain table without ANSI colors
inference-usage --warn 80    # monitor mode: exit 2 if any window is at/above 80%
inference-usage list         # all providers (built-ins + custom) and their status
inference-usage test deepseek   # run a single provider
inference-usage remove groq     # remove a custom provider (or a built-in's stored credentials)
```

`--warn <PCT>` turns the CLI into a monitor for cron/scripts: it watches
every row that reports a used-fraction — OpenCode Go windows, OpenRouter
per-key limits (when a limit is set) and the Ollama Cloud included allowance —
and when one is at or above the threshold it prints
`warning: <provider> <metric> at <pct>% used (threshold <PCT>%)` to **stderr**
and exits with code `2` — stdout stays clean, so it composes with `--json`
(the JSON output carries an optional numeric `percent` field, alongside `usd`,
on those rows):

```sh
# cron-friendly: alert when OpenCode Go crosses 80% usage
inference-usage --warn 80 --only opencode-go || notify…
```

By default the table hides the hint rows for providers without credentials
(e.g. `set OPENROUTER_API_KEY to enable`); `--all` shows them. In table mode
error values are colored red and note values yellow; colors are disabled by
`--no-color`, by setting the `NO_COLOR` environment variable to any non-empty
value, or automatically when stdout is not a terminal.

`--total` sums the prepaid USD balances (OpenRouter account balance, Ollama
Cloud purchased balance, OpenCode Zen balance, and DeepSeek balances denominated
in USD) and prints `Total balance: $X.XX across N provider(s)` after the table
(`no USD balances to total` if none apply). The line is skipped in `--json`
mode.

Credentials come from the environment; a `.env` file in the current directory is
loaded automatically (and is git-ignored). Copy `.env.example` and fill it in.

### Exit codes

| Exit code | Meaning |
|---|---|
| `0` | ok |
| `1` | a provider errored |
| `2` | threshold exceeded (`--warn`) |

If a provider errored *and* the threshold was exceeded, `1` wins.

### JSON output

`--json` prints a plain array of rows (`provider`, `metric`, `value`,
`detail`). Balance rows additionally carry an optional numeric `usd` field —
the prepaid balance in USD (e.g. `14.23`); it is omitted for rows without a
USD amount. Rows that report a used-fraction (OpenCode Go windows, OpenRouter
per-key limits, Ollama Cloud included allowance) carry an optional numeric
`percent` field — the fraction of the limit already consumed (0.0–100.0),
which is what `--warn` watches; it is omitted for rows without one.

## Adding providers

`inference-usage add` opens an interactive picker listing the preconfigured
providers; use the arrow keys (or type a number on a non-interactive terminal)
and press Enter. Entries marked `✓ configured` already have credentials (from
an env var or the config file). The menu has two kinds of entries:

- **Built-in providers** (OpenRouter, Ollama Cloud, OpenCode Go/Zen, Cerebras, DeepSeek):
  the wizard asks for their API keys (hidden input; Enter skips a key) and
  stores them in the config file — see below.
- **Custom provider**: a provider that is not built in. Custom providers are
  **health-check only**: one authenticated GET per run to verify the API key —
  usage/billing metrics stay hardcoded per provider.

```sh
inference-usage add          # interactive picker
```

For a custom provider it then asks for a provider id (used with `--only`), a
display name, the API key (typed hidden) and the URL to GET with
`Authorization: Bearer <key>` (any 2xx means the key is valid). Everything is
stored in the user config with `0600` permissions:

`$XDG_CONFIG_HOME/inference-usage/providers.toml` (default `~/.config/inference-usage/providers.toml`)

```toml
[[provider]]
name = "groq"
label = "Groq"
api_key = "gsk_..."                       # stored secret (file is chmod 600)
check_url = "https://api.groq.com/openai/v1/models"
```

### Built-in providers (e.g. OpenRouter)

You can also use the wizard to store credentials for a **built-in** provider —
no need to export env vars. Run:

```sh
inference-usage add        # choose "OpenRouter" in the picker, then paste the key(s)
```

and paste the requested keys (hidden input; press Enter to skip any of them).
They are stored in a `[credentials]` table in the same file (chmod 600):

```toml
[credentials]
OPENROUTER_API_KEY = "sk-or-..."
```

Built-in providers read their env vars first and fall back to `[credentials]`,
so an explicitly exported env var always wins. The full report (credits, usage,
limits) works exactly as with env vars — this is the recommended way to use
`inference-usage` with just the wizard.

Alternatively, leave the key prompt empty and give the name of an environment
variable instead (`key_env = "GROQ_API_KEY"`); nothing secret is written to
disk. When both are set, the environment variable wins. The config file may
contain a plaintext key — treat it like a `.env` file (it is not created by or
committed to this repository).

A non-interactive form is available for scripts (env-var-based; `--force`
overwrites an existing entry):

```sh
inference-usage add --name groq --key-env GROQ_API_KEY \
  --check-url https://api.groq.com/openai/v1/models [--label Groq] [--force]
```

Custom providers appear in the report like the built-ins, including with
`--only groq`, and can be removed with `inference-usage remove groq` (or by
editing `providers.toml`).

### Listing, testing and removing providers

```sh
inference-usage list            # table of every provider and whether it is configured
inference-usage --json list     # machine-readable: [{id, label, configured}, ...]
inference-usage test deepseek   # run just one provider (built-in id or custom name)
inference-usage remove groq       # delete a custom provider from the config
inference-usage remove openrouter # delete openrouter's stored credentials only
```

- `list` prints all six built-in providers followed by your custom providers,
  each marked `✓ configured` (env var set or key stored in the config) or
  `— not configured`, plus the path of the config file. Exits `0`.
- `test <id>` runs only the named provider (case-insensitive) and prints its
  rows like the default report; exits `1` if it returned an error row.
- `remove <id>` deletes a custom `[[provider]]` entry. For a built-in id it
  removes only the credentials stored in the config's `[credentials]` table —
  environment variables are never touched (and cannot be removed from here).
  Exits `1` if the id is unknown or a built-in has no stored credentials.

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
- **DeepSeek** reads the account's prepaid balance from `GET /user/balance`
  (api-docs.deepseek.com). Amounts are strings and the currency (`CNY` or `USD`)
  comes from the payload, so values are shown as e.g. `CNY 110.00`.
- All endpoints are queried read-only, with a 15 s timeout, concurrently.
