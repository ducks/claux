# Claux

**French name, southern twang.**

[Website](https://claux.getmoist.dev/) ·
[Operator’s Manual](https://claux.getmoist.dev/docs/) ·
[Architecture](https://claux.getmoist.dev/architecture/) ·
[Inspection Reports](https://claux.getmoist.dev/evidence/) ·
[Field Notes](https://claux.getmoist.dev/field-notes/) ·
[Releases](https://github.com/ducks/claux/releases)

Claux is an open-source coding harness for the terminal, written in Rust.
Choose a model, review the commands and edits it proposes, and run your own
tests against the changes. Claux saves conversations and tool results locally
so you can return to a session later.

## Quick start

With Rust 1.88+ and Cargo installed, try Claux with Anthropic. Set
`ANTHROPIC_API_KEY` in your environment and run these commands from a
project directory.

```sh
cargo install claux
claux config init --provider anthropic
claux doctor
claux --tui
```

Run `claux` for the line-oriented REPL. For an offline configuration check,
use `claux doctor --offline`. See [Install](#install) for binaries,
[First run](#first-run) for other providers and [Auth](#auth) for browser login.

This README tracks `main`. For the commands and shortcuts in a particular
build, check `claux --version` and open the README at its matching
[release tag](https://github.com/ducks/claux/tags).

[Usage](#usage) · [Commands](#commands) · [Config](#config) ·
[Permissions](#permission-modes) · [Verification](#verified-coding-tasks) ·
[Troubleshooting](#troubleshooting)

## Features

- **Streaming chat** with tool execution (Read, Write, Edit, Glob, Grep, Bash, WebFetch, Agent)
- **Image input** — attach PNG, JPEG, GIF, or WebP files in the TUI/REPL or one-shot mode
- **Interactive permissions** — [review the full action](#reviewing-an-action), approve once, remember a grant, stop, skip, or redirect the model.
- **Continuous chat input** — keep editing the same draft while Claux responds. Your text and cursor stay in place when the reply finishes or you interrupt it. Slash commands stay local until you press Enter while idle.
- **Mid-turn steering** — type while claux is running tools and press Enter; the running tool is cancelled, remaining queued tools are skipped, and your message reaches the model immediately
- **Interrupt anywhere** — Ctrl+C during a turn cancels it cleanly (in-flight tool calls are paired with interrupted results, so the conversation stays valid); press Ctrl+C twice within 2s to quit the app (Ctrl+D still exits immediately)
- **Session persistence** — SQLite-backed with search; full transcripts including tool calls and results, so `/resume` and `--resume` restore exactly what the model saw. Histories from older versions are repaired on load
- **Safe turn checkpoints** — `/diff` shows exactly what the last turn changed; `/undo-turn` restores it only when no file has been edited since, so later human work is never overwritten
- **Observable compaction** — live context utilization, provider-anchored
  counts, and before/after compaction reports
- **Model selection** — search configured models by provider, profile, or model when starting a TUI session; `/model <profile>` safely switches providers while preserving the chat
- **Sub-agents** — Agent tool spawns scoped sub-conversations. Sub-agents inherit the parent session's permission mode, so a sub-agent can't act with more authority than you granted the session. Because sub-agents run non-interactively, any tool the mode would prompt for is denied rather than auto-run (Plan denies all writes; Bypass allows all)
- **Background reviews with another model** — ask “review this with GLM” to let `TaskManage` start a durable, read-only worker using a configured model profile. The main conversation keeps its model; workers remain workspace-scoped with no Bash, writes, nested agents, or MCP. Omit the tool's `model` argument to inherit the parent model.
- **Auto-compact** — triggers when conversation gets large
- **Task-preserving compaction** - summarizes older history into an objective,
  constraints, decisions, progress, and remaining work while retaining recent
  turns verbatim. Later corrections take precedence. Bounded summary requests
  recover from overflow; failed, empty, or non-shrinking summaries leave history
  unchanged. Original conversation messages are archived separately.
- **Cost tracking** — per-model token usage and USD estimates
- **Prompt caching** — automatic Anthropic cache breakpoints on the system prompt and conversation, cutting input cost and latency on long sessions
- **Context assembly** — git status, CLAUDE.md, environment info in system prompt. Checked-in CLAUDE.md is loaded only for trusted projects (the user's `~/.claude/CLAUDE.md` always is), and each file is size-capped
- **TUI mode** — full-screen ratatui interface with `--tui`
- **Visible activity**: the input border shows whether the model is responding, tools are queued, or a tool is executing, with elapsed time and a notice after ten seconds without updates. Bash shows a live, bounded output tail. Completed tools retain an output preview, including failures; Ctrl+O while idle expands or collapses results (up to the last 20 KB per tool). Ctrl+C interrupts a silent turn.
- **Background jobs**: ask Claux to run a Bash command in the background and keep chatting. F6 or `/jobs` opens the TUI dashboard with status, elapsed time, and bounded live output. Use arrows to select, PgUp/PgDn to scroll output, `x` to cancel, and Esc/F6 to return to chat. `/jobs <id>` and `/jobs cancel <id>` also work in the REPL. Completion notices do not start another model request automatically; the model can inspect results through the Jobs tool on your next turn.
- **Save recovery**: a persistent `UNSAVED` footer warns if session storage fails. Ctrl+S retries; session-changing commands and normal exits are paused until saving succeeds. If shutdown cannot save, Claux attempts a private recovery JSON export in the temporary directory and prints its location. Copy that export somewhere permanent for manual recovery. Diagnostic logs are buffered (up to 64 KB) until the terminal is restored, so they cannot overwrite the active TUI.
- **Terminal restoration**: the TUI restores keyboard modes, bracketed paste, colors, the main screen, and the cursor on exit, startup failure, or panic unwinding. On Unix, SIGTERM, SIGHUP, and external SIGINT request a graceful shutdown, including cancellation and session saving. If shutdown takes more than five seconds, Claux stops waiting, restores the terminal, and attempts to save repaired partial history. SIGKILL cannot be handled; use `reset` if a forced kill leaves your shell in raw mode.
- **Multi-provider** — Anthropic, OpenAI, Ollama, or any OpenAI-compatible endpoint
- **Native system prompt** — claux speaks as claux; the full prompt is readable in `src/context.rs`, and what you read is what the model gets
- **Markdown rendering** — code blocks, bold, headers in the TUI

Background jobs retain the same Bash permissions, sandbox, and timeout (two minutes by default, at most ten minutes). Up to four jobs run concurrently; the latest 32 results are retained in memory, with up to 50 KB captured per output stream. Jobs share your working directory, so avoid conflicting writes. They survive turn cancellation but stop on session close, model switch, or normal application exit. They are not persistent services and cannot be resumed after restart. One-shot runs and sub-agents remain foreground-only. `/undo-turn` waits until jobs have stopped.

## Reviewing an action

**Version note.** In the [20261228.0.0 TUI](https://github.com/ducks/claux/blob/v20261228.0.0/src/tui/chat.rs#L1473-L1493),
Enter on an empty permission prompt approves the action. Use `n` or Esc to
deny it. The separate skip and redirect keys below were added after that release.

On `main`, Enter alone keeps the prompt open. Before approving, review the
full command, proposed file contents or edit diff. Scroll with ↑/↓, PgUp/PgDn,
Home and End in the TUI. In the REPL, enter `+` or `-` to page forward or back.

| Choice | TUI | REPL |
| --- | --- | --- |
| Allow once | `y` | `y` |
| Remember the displayed scope for this session | `a` | `a` |
| Deny and stop the turn | `n` or Esc | `n` |
| Skip this action and continue | `s` | `s` |
| Skip the remaining batch and give new instructions | `r`, type a message, then Enter | `r <message>` |

In the TUI, Esc exits the redirect editor. Bash grants cover a narrow command family such as `cargo test` when Claux can identify one safely, otherwise only the exact command. SecretFetch approvals always apply once.

Stopping leaves completed actions in place. If the model repeats a skipped or redirected action during the same submission, Claux stops the turn. Bash matches the command text even if the description or timeout changes. Other tools match the tool name and input. A fresh submission resets this check.

## Migrate from another harness

Run `claux migrate` in a project for a JSON preview and a proposed
`.claux.toml` diff. To preview from another assistant, register a local
stdio MCP server with executable `claux` and arguments
`["migrate", "--mcp", "--project", "/absolute/project/path"]`.
Ask the assistant to call `preview_migration` and explain skipped rules.
The server has no write tool and accepts no client-supplied paths.

Review the preview, then run `claux migrate --apply` locally in that project
to create the file. It refuses to overwrite existing settings. The importer
maps bare supported Claude Code deny and ask rules, Claude plan mode and
Codex read-only mode. Review differences before relying on those restrictions.
It checks project instruction files and MCP compatibility without copying
credentials, commands, hooks or automatic approvals. Configure providers
separately with `claux config init`.

## Secret filtering and authenticated requests

Claux automatically filters literal values of environment variables outside
the [child allowlist](#child-process-environment), even without a policy file.
It skips non-UTF-8 values, values shorter than eight bytes after trimming,
`localhost` and `127.0.0.1` to reduce false matches. Child inheritance is
still restricted for these variables. Other matches can hide ordinary text.

For explicit protection or authenticated requests, create `secrets.toml`
beside the **global** Claux configuration file
(`~/.config/claux/secrets.toml` on Linux). Keep this file under your control.
Claux ignores project configuration and `--config` when locating it.
Use environment variable names here and keep their values out of the file.

```toml
scrub_env = ["DATABASE_URL"]

[requests.github_profile]
env = "GITHUB_TOKEN"
url = "https://api.github.com/user"
```

Start Claux with those variables set. In a trusted interactive workspace,
ask “Use SecretFetch to read github_profile and tell me my login.”
Check the destination and variable name in the permission prompt. Approving
sends a GET with the bearer token and shares the filtered response with the
model. Each request needs approval, even in bypass mode. Plan mode, one-shot
runs, and external permission gates cannot authorize it. Claux accepts only
the configured public HTTPS endpoint, rejects redirects, and limits requests
to 30 seconds and responses to 128 KiB of UTF-8. Use a narrowly scoped token.

Both lists override the allowlist, including in untrusted workspaces. You can
name up to 64 distinct variables here. Missing or empty values disable the
corresponding request. Set values must be 8–8192 bytes. Restart Claux after
rotation. Claux strips these names from the standard sandbox child environment,
replaces matching text with `[redacted]` in engine messages and tool output,
and rejects model tool calls containing a protected value. Live command
previews are suppressed while filtering is active.

Filtering matches literal values. It cannot detect arbitrary credentials in
`.env`, transformed values, fragments split across separate tool results,
or secrets in images. It leaves original files and earlier exports intact.
Keep credentials out of the workspace and shell history. A process with
access to credential files or other ways to retrieve credentials can still
use them. This feature runs inside Claux and provides no OS isolation.

## Automatic chat continuation

In the REPL and TUI, ask for a change normally. For multi-step work Claux asks
the model to record its plan with TodoWrite. When an answer ends with open
steps, an uninspected background review, or proposed changes without action,
Claux can continue in the same turn. The continuation appears as a labeled
coordinator message in history. It shares the existing round limit, permissions
and undo checkpoint. Up to three automatic continuations can occur per request.

Claux pauses on a reported blocker, denied permission, or a continuation with
no new successful tool action. Ctrl+C interrupts. A steering message supersedes
the old plan. The controller uses structured tool activity and cannot detect
every unmet requirement in a text-only reply. A reported completion is a model
claim. Use `/verify` for independent check results.

Use `/goal` to inspect the latest tracked request and `/goal resume` to ask
Claux to reconcile unfinished work in the original workspace. Restoring a
session does not replay actions or restore model control of old workers.
The private goal file in the session's verification directory contains the
request (up to 8 KiB), steps, status and outstanding worker IDs.

## Verified coding tasks

In trusted projects, ordinary TUI and REPL chat discover checks before each
request. A successful Write, Edit, Bash or Agent call must change the Git
worktree before automatic checks run. Questions and unchanged worktrees
leave the previous evidence alone. Use `/verify auto` to opt in elsewhere,
`/verify off` to disable checks for this chat, and `/verify` to review results.
Switching sessions or models restores the project default.

Claux looks in the working directory for Makefile targets `check` then `test`.
Otherwise it detects Cargo, Go modules, pytest projects and package.json test
scripts (npm, pnpm or Yarn). The model can propose task-specific outcomes for
review through ProposeCriteria. These cannot set commands or certify success.
The original Bash rules still apply. A nonzero exit can trigger up to two
repairs. Chat stops early if a repair leaves the workspace unchanged.
Review the proposed outcomes even when all commands pass.

Use `claux task start 'Fix the parser' --auto-verify` for discovery in a
managed task. It requires a supported project and runs checks at review handoff.

To override discovery, choose a TOML file with checks you trust. Claux pins its contents when you start the task.

```toml
# acceptance.toml
criteria = ["The parser rejects empty names", "A regression test covers empty names"]
checks = ["cargo test parser", "cargo fmt -- --check"]
repairs = 1
```

```sh
claux task start 'Fix empty name parsing' --worktree --permission-mode accept-edits --acceptance acceptance.toml
claux task wait TASK_ID
claux task status TASK_ID
```

For ordinary TUI or REPL chat, enter `/verify acceptance.toml` and send your
request. The plan applies once. Checks run after the model answers, with
interactive Bash approvals. Repairs stay in the same conversation and share
the original undo checkpoint. Use `/verify off` before sending to disarm, or
`/verify` to inspect the last checked request, including after session resume.
An armed plan is in memory only. Changing sessions or models clears it.

For a background task in the TUI use `/task start-verified acceptance.toml Fix empty name parsing`, then
`/task refresh`. The worktree starts at HEAD. Configure Bash permissions for
the exact commands you want the worker to run. Checks requiring a prompt
are blocked. Each command has two minutes within the existing turn deadline.

When the worker reports `ready_for_review`, Claux runs up to eight checks in order,
stopping at the first failure. Set `repairs` to 0 (default), 1 or 2 to control how
many times a nonzero exit can send diagnostics back to the model for a fix and
a fresh run. Checks and repairs share the original input and timeout.

Inspect `verification.status` separately from the advisory report and process exit.
Only `passed` means all configured commands succeeded. Review the criteria and
latest input diff yourself. Each attempt records exit codes and private output
artifact names under the task directory. Commands and output may contain
sensitive text. Keep secrets out of the plan.

Status and wait recheck the Git worktree fingerprint. Later edits mark evidence
`stale`. The fingerprint covers tracked files and non-ignored untracked files,
including modes and symlink targets. Ignored files, external dependencies and
Git metadata are outside its scope. Unsupported or oversized checkpoints yield
`unavailable`. Each new input requires its own evidence.

## Screenshots

The TUI in action. These are generated by [tuishot](https://github.com/ducks/tuishot)
from claux's own code — `cargo test` fails if they drift, so they can't go
stale.

![Session browser with two projects](docs/screens/home-populated.svg)

![Creating a new session](docs/screens/home-new-session.svg)

![Background job dashboard](docs/screens/chat-background-jobs.svg)

## Install

```bash
# From crates.io
cargo install claux

# From source
cargo install --path .
```

Requires Rust 1.88+. Run `nix-shell` for a pinned Rust toolchain, OpenSSL, Git and Make. CI also tests current stable Rust.

[GitHub Releases](https://github.com/ducks/claux/releases/latest) provides
Linux and Windows x86-64 binaries and checksums. On macOS, use Cargo.
To verify a Linux download, run the following in an empty directory.
Set `tag` to the release you want to install.

```bash
tag=v20261228.0.0
curl -fsSLO "https://github.com/ducks/claux/releases/download/$tag/claux-linux-x86_64"
curl -fsSLO "https://github.com/ducks/claux/releases/download/$tag/SHA256SUMS"
sha256sum --check --ignore-missing SHA256SUMS
```

Harnesses that pin a release should pin the digest from that file as well,
so a re-tagged or tampered asset fails closed.

## Updates

Interactive Claux sessions check GitHub releases in the background and show an
alert when a newer stable release has a binary and checksum for your platform.
Checks are cached for six hours, including failed attempts. They never install
anything, restart your session, or add messages to the model conversation.
One-shot runs, background workers, and development binaries under `target/`
skip automatic checks. Offline checks fail quietly.

```sh
claux update --check  # Fresh check without installing
claux update          # Explicitly download, verify, and replace this executable
claux --version
```

Installation verifies the release's SHA-256 checksum and runs the staged binary's
`--version` before replacing the executable. Existing sessions keep running;
new launches use the update. Checksums detect corruption; they are fetched from
the same GitHub release and are not independent release signatures. Development
builds and recognized package-manager paths must be updated through their build
or package manager. Release binaries currently cover Linux x86-64 (glibc) and
Windows x86-64. While macOS builds are paused, use `cargo install claux --force`
to install or update on Intel and Apple Silicon Macs.
Self-updating a Cargo installation does not update Cargo's package metadata;
`cargo install claux --force` remains an alternative.

Global configuration (project configuration cannot override update settings):

```toml
[updates]
enabled = true
check_interval_hours = 6  # 1–168; set enabled = false to disable background checks
```

`CLAUX_NO_UPDATE_CHECK=1` also disables automatic checks. Manual `update` commands
still work when background checks are disabled. Forks can set `updates.repository`
(`owner/repository`) and the `updates.assets` platform-to-filename table in their
global configuration; the default source is `ducks/claux`. Downloads and API
requests have size and time limits. Update checks need no model API credentials.

## First run

Create a starter configuration for Anthropic, OpenAI, OpenRouter, OpenCode Go,
Vercel AI Gateway, or Ollama,
then verify authentication, required executables, configured hooks/MCP
servers, project trust, and provider connectivity:

```bash
claux config init --provider anthropic
claux doctor

# Other examples
claux config init --provider openai --model gpt-5.6-sol
claux config init --provider openrouter --model anthropic/claude-sonnet-5
claux config init --provider opencode-go --model glm-5.3
claux config init --provider vercel --model zai/glm-5.3-flash
claux config init --provider ollama --model llama3
claux doctor --offline  # configuration checks without a network request
```

The generated file contains environment-variable names, never API keys, and is
created with private permissions. Run `config init` again with another provider
to add it without replacing existing settings or comments. `--force` explicitly
starts over.

Built-in provider defaults and capabilities share one registry. Explicit
`base_url`, `protocol`, and `api_key_env` settings remain authoritative, including
for gateways. `doctor` probes the configured endpoint. Hosted built-ins require
a key; generic compatible endpoints and Ollama can remain keyless.

The TUI opens on the session browser. Starting a session lets you choose one
named model profile; opening an existing session checks its saved provider,
endpoint, protocol, and model. If the endpoint or protocol changed, review
the new destination before sharing history. Use `claux --resume SESSION_ID
--accept-endpoint-change` to approve the change for that session. Current
credentials are resolved on each launch. For example:

```toml
default_profile = "sonnet"

[providers.anthropic]
type = "anthropic"
api_key_env = "ANTHROPIC_API_KEY"

[providers.openrouter]
type = "openai"
base_url = "https://openrouter.ai/api/v1"
name = "openrouter"
protocol = "chat_completions"
api_key_env = "OPENROUTER_API_KEY"
prompt_caching = true

# Vercel AI Gateway is also a generic OpenAI-compatible provider.
[providers.vercel]
type = "openai"
base_url = "https://ai-gateway.vercel.sh/v1"
name = "vercel"
protocol = "chat_completions"
api_key_env = "AI_GATEWAY_API_KEY"

[model_profiles.sonnet]
provider = "anthropic"
model = "claude-sonnet-5"
display_name = "Sonnet"

[model_profiles.gpt]
provider = "openrouter"
model = "openai/gpt-5.6"
display_name = "GPT via OpenRouter"

[model_profiles.vercel-glm-5-3-flash]
provider = "vercel"
model = "zai/glm-5.3-flash"
display_name = "GLM-5.3 Flash via Vercel AI Gateway"
```

Saved sessions never contain API keys. They retain a credential-free transport
snapshot and resolve credentials from the current matching provider config or
saved environment-variable name when reopened. If that credential is no longer
available, the TUI returns to the session browser with a recovery message.

Compatible OpenAI-style providers can opt into prompt-prefix caching with
`prompt_caching = true`. OpenRouter configuration created by `claux config
init` enables it by default and sends an ephemeral top-level cache control on
each request. Provider-reported cache reads and writes appear in Claux usage
output when the selected model supports them.

For Chat Completions endpoints that require reasoning history during tool use
(such as hosted DeepSeek), set `replay_reasoning_content = true` under the
provider. Claux then sends saved assistant reasoning as `reasoning_content` on
subsequent requests, including after session resume. It does not enable thinking
or set reasoning effort. Leave it off for endpoints that do not accept this
field; OpenRouter retains its existing reasoning replay format by default.
Legacy configurations can use `openai_replay_reasoning_content = true`.

## Large context windows

Named model profiles can override `context_window`. Provider-specific
`timeouts.headers_seconds` and `timeouts.stream_idle_seconds` allow longer
prefill without removing cancellation or finite network bounds. See the
[large-context guide](docs/large-context.md) for configuration, offline scale
checks, and current storage/rendering costs.

## Decision models

Use `claux decide` (alias `claux systemone`) for one independent, typed
judgment request. It sends only the supplied model, state and questions.
It does not load project instructions, run tools or create a chat session.
Review the JSON for sensitive data before sending it.

By default Claux calls [OpenRouter Decisions](https://openrouter.ai/docs/guides/features/decisions)
using `OPENROUTER_API_KEY` or the key saved by `claux auth login openrouter`.
Choose a model that supports the requested question types.

```sh
claux decide --model liquid/d1.1 <<'JSON'
{
  "state": {"service": "checkout", "observation": "Two synthetic payments failed."},
  "questions": {
    "triage": {
      "type": "choice",
      "instructions": "What should the operator do next?",
      "criteria": {
        "page": "There is confirmed customer impact.",
        "investigate": "The signal needs corroboration.",
        "close": "The signal is confirmed benign."
      }
    }
  }
}
JSON
```

Pass a file instead of stdin with `claux decide request.json`. The
`--model` option overrides the JSON `model` field. State can be text, an
object or an array. Each named question needs a nonempty instruction string
in `instructions`. The supported judgment types are

| Type | Criteria | Answer |
| --- | --- | --- |
| `choice` | Two or more named descriptions | One option in `choice` |
| `multi_choice` | Two or more named descriptions | An array in `choices` |
| `score` | Ordered descriptions from lowest to highest | A potentially fractional, zero-based `score` |
| `noul` | Optional descriptions keyed by `true` and `false` | Probability of true in `noul` |

For a compatible [System One endpoint](https://docs.system-one.dev/en/docs/api),
provide the full URL and explicitly name the credential variable. Claux
never selects the saved OpenRouter key for a custom destination.

```sh
claux systemone request.json --endpoint https://router.huggingface.co/v1/systemone --api-key-env HF_TOKEN
```

Successful responses go to stdout as JSON. Look up the answer by name
(e.g. `answers.triage.choice`) and handle `type: refusal` explicitly.
Optional probabilities, confidence, cost and usage are preserved when
reported. Invalid answers fail with exit 15. Authentication failures exit
12 and network failures exit 17. Request and response bodies are each
limited to 2 MiB. Requests time out after 60 seconds without automatic
retries or redirects. HTTPS is required except on loopback.

## Auth

OpenRouter users can authorize Claux without manually copying an API key:

```bash
claux auth login openrouter
```

The command uses OAuth PKCE, opens OpenRouter in the browser, and receives the
result through a temporary localhost callback. On a remote or headless host,
use `claux auth login openrouter --headless`; OpenRouter will display a
single-use code to paste into the terminal. The resulting user-controlled API
key is stored outside `config.toml` in Claux's platform configuration directory
(`~/.config/claux/credentials/openrouter` on Linux) with user-only permissions. Use
`claux auth status openrouter` or `claux auth logout openrouter` to inspect or
remove it.

For local integrations that must supply the saved key to another process,
`claux auth token openrouter` prints it to standard output. Treat that output
as a secret. Replaybook can use this command on the host while continuing to
keep the real credential out of VM snapshots and benchmark artifacts.

To compare the native tokenization behavior of two or more OpenRouter models:

```bash
claux tokenizer-fingerprint stealth/ox-alpha z-ai/glm-5.3
```

The command sends a fixed multilingual, source-code, whitespace, emoji, and
Unicode probe corpus with one-token completions. It compares prompt-token
deltas rather than absolute counts to reduce chat-template overhead. Matching
fingerprints are evidence of shared tokenization behavior, not proof that two
model identifiers serve the same model. Pass `--format json` for structured
data or `--format markdown` for a readable report with the complete probe
vectors. The existing `--json` shorthand remains supported.

Use `--output FILE` to write the completed report atomically without relying
on shell redirection. Claux checkpoints each completed model in its platform
cache directory. If a provider becomes unavailable after some models finish,
rerun the same ordered model list with `--resume`; completed fingerprints are
reused and can also be rendered into another format without new inference:

```bash
claux tokenizer-fingerprint stealth/ox-alpha z-ai/glm-5.3 \
  --format markdown --output ox-vs-glm.md

# If the provider interrupts the run, repeat it with:
claux tokenizer-fingerprint stealth/ox-alpha z-ai/glm-5.3 \
  --format markdown --output ox-vs-glm.md --resume
```

Before the first inference request, Claux validates every supplied model ID
against OpenRouter's catalog. Typos and accidentally passed shell operators
therefore fail without spending credits.

To check provider-reported spending and key limits without making an inference
request:

```bash
claux usage status                 # OpenRouter by default
claux usage status openrouter --json
```

OpenRouter reports key usage, an optional spending limit, remaining allowance,
and daily/weekly/monthly counters through its read-only key endpoint. Account-
wide credits require a management key and are not queried. Providers without a
configured usage endpoint are reported as unavailable; Claux never renders an
unknown balance as zero.

OpenCode Go can be queried explicitly with `claux usage status opencode-go` when
`OPENCODE_GO_API_KEY` (or `OPENCODE_API_KEY`) is set, or a key was saved with
`claux auth login opencode-go`. It reports the account-wide
rolling 5-hour, weekly, and monthly usage windows and reset times. OpenCode Go's
credit-wallet balance is separate and is not exposed by that endpoint.

OpenCode Go and Vercel AI Gateway use API keys rather than Claux's OpenRouter
OAuth flow. Save either key securely with an interactive prompt:

```bash
claux auth login opencode-go
claux auth login vercel
```

Use `claux auth status`, `claux auth token`, or `claux auth logout` with the
same provider name to inspect, export, or remove a saved key. The keys are
stored separately with user-only permissions and are used as a fallback after
the configured `api_key`, `api_key_cmd`, and environment variable.

For each named provider, claux resolves authentication in order:

1. `api_key` in its provider table
2. `api_key_cmd` (shell command that returns a key)
3. The provider's `api_key_env` environment variable
4. A credential saved by `claux auth login` for that provider

Provider usage commands also prefer a nonblank environment key over a saved
credential. OpenCode Go accepts its legacy `OPENCODE_API_KEY` variable after
`OPENCODE_GO_API_KEY` when using the built-in key environment.

Claude Free, Pro, and Max subscription credentials are not supported. Use an
Anthropic API key or an OpenAI-compatible endpoint such as OpenRouter.

### Legacy single-provider configuration

Existing flat configuration remains supported:

```toml
model = "llama3"
openai_base_url = "http://localhost:11434/v1"
openai_provider_name = "ollama"
```

API keys via command also remain supported (works with 1Password, Vault, etc.).
The command runs through `sh -c` (`cmd /C` on Windows) with no stdin and is
killed after 30 seconds, so a secret manager waiting for an interactive unlock
fails with a warning and claux falls back to the environment variable:

```toml
model = "gpt-4o"
openai_base_url = "https://api.openai.com/v1"
openai_api_key_cmd = "op read 'op://vault/OpenAI/key'"
openai_provider_name = "openai"
```

## Structured worker handoffs

Managed tasks started with `--structured-report` use the validated `TaskReport`
tool rather than JSON extracted from assistant prose. A valid handoff ends the
worker turn; model readiness remains advisory, not proof that tests passed.
See [structured task reports](docs/structured-task-reports.md).

## Experimental background tasks

For a bounded change to one through eight files, [persistent objectives](docs/objectives.md) link
an implementation session to independent baseline-aware verification and an explicit human decision.
Run `claux task objective --help` to inspect the experimental CLI.

The [managed agent spike](docs/managed-agent-spike.md) adds `claux task` commands
for detached tasks, isolated worktrees, JSON events, and conversational follow-ups,
with an example llm-mux workflow.

## Usage

```bash
# Interactive REPL (default)
claux

# Full-screen TUI
claux --tui

# One-shot
claux -p "explain this error"

# One-shot with one or more images
claux -p "compare these screenshots" --image before.png --image after.png

# Machine-readable one-shot result with usage and cost
claux -p "explain this error" --output-format json

# Also retain the conversation and every tool input/result for evaluation
claux -p "repair the service" --output-format json \
  --transcript ./artifacts/claux-transcript.json

# Persist a one-shot session; JSON output includes session_id.
claux -p "inspect this repository" --persist-session --output-format json
claux -p "continue the investigation" --resume SESSION_ID --output-format json

# Resume a session
claux --resume 20260401-143022
```

Headless continuation uses the saved session's model binding and original
working directory; it rejects an explicit `--model` override or a changed
working directory. History is saved after each one-shot turn, including a
failed turn when possible. A hard interruption before that save can leave the
session behind the partial `--transcript` checkpoint; inspect the transcript
and any tool effects before retrying. Interactive resume also requires the
original workspace. Only one writer can open a session at a time. Close the
other chat or wait for its turn to finish before resuming.

If a final transcript, session or lifecycle write fails, Claux attempts the
remaining saves and exits nonzero. JSON output preserves the model outcome
and includes an `artifact_errors` array when any of those writes fail.

For a supervised one-shot run, `--permission-gate /absolute/path/to/gate`
requires an external decision for each otherwise-permitted tool call. Claux
sends one JSON object on stdin containing `schema_version`, a unique
`request_id`, `tool`, exact `input`, `cwd`, `read_only`, and
`proposed_decision`. The executable must return exactly one JSON object such as
`{"request_id":"<same id>","decision":"deny"}`; `allow` and `deny` are the
only accepted decisions. A response applies only to that request. Missing,
invalid, mismatched, oversized, failed, or timed-out responses deny the call.
The gate has a 10-second deadline, receives an empty environment, and is a
trusted operator-supplied executable. It does not bypass an existing deny rule
or filesystem containment.

Gate mode currently refuses plugins and configured MCP servers and blocks
`Agent`, `TaskManage`, and `McpManage`: their nested execution is not yet
wired through the gate. The gate is a synchronous decision interface, not a
durable human approval queue, and it does not itself isolate network or host
resources. Supervised deployments must enforce those boundaries separately.

`--event-log FILE` adds a private, metadata-only JSON Lines lifecycle log to a
one-shot run. The file must not already exist and must differ from the
transcript. Records contain `schema_version`, a zero-based `sequence`,
monotonic `elapsed_ms`, `event`, and event-specific `details`. Events cover
turn start/finish, model requests and retries, and tool start/running/finish
and result status. Prompts, model text, tool inputs and tool outputs are not
included. Unknown tool names are reported as `other`.

The log is flushed as events arrive but is not a transactional journal or a
replacement for the transcript. A missing final event means the turn's
outcome is unknown. If writing fails, Claux cancels the turn; a tool may
already have changed state, so inspect the transcript and effects before
retrying. The final event is emitted after session and transcript saves.

JSON output has a versioned contract suitable for CI, agent evaluations, and
other automation:

```json
{
  "schema_version": 1,
  "result": "...",
  "model": "deepseek/deepseek-v4-flash",
  "usage": {
    "input_tokens": 123,
    "output_tokens": 45,
    "cache_read_tokens": 67,
    "cache_creation_tokens": 0,
    "cost_usd": 0.00123
  },
  "outcome": { "status": "completed", "result": "..." }
}
```

`cost_usd` uses provider-reported cost when available, otherwise configured or
built-in model pricing. It is `null` when neither source is available.

The JSON document is written on failure too, so a supervisor never has to
parse stderr. `result` is then `null` and `outcome` classifies what happened:

```json
{
  "schema_version": 1,
  "result": null,
  "model": "deepseek/deepseek-v4-flash",
  "usage": { "input_tokens": 9000, "output_tokens": 300, "cache_read_tokens": 0, "cache_creation_tokens": 0, "cost_usd": null },
  "outcome": {
    "status": "error",
    "message": "API error: openrouter API error (429 Too Many Requests) ...",
    "failure": { "kind": "rate_limited", "retryable": true, "http_status": 429, "retry_after_ms": 20000, "attempts": 4 }
  }
}
```

`failure.kind` is one of `context_exceeded`, `output_limit_exceeded`,
`malformed_tool_arguments`, `malformed_tool_markup`, `rate_limited`,
`unavailable`, `authentication`,
`model_not_found`, `policy_rejection`, `protocol_error`, `network`,
`cancelled`, or `other`. The same object appears under `outcome.failure` in
the transcript. Both additions are backwards compatible with the existing
schema versions.

Rate limits, provider 5xx responses, and transport failures are retried up to
three times with exponential backoff before the turn fails, honoring a capped
`Retry-After` when the provider sends one. Retries never reissue a request
after a tool call has been surfaced, and waiting stops immediately on `SIGINT`
or `SIGTERM`. Each retry is recorded as a model round with `status: "retry"`
and its failure kind in the transcript.

If assistant text ends inside an unquoted tool invocation for an advertised
tool and no structured call arrived, Claux requests a structured correction
once within the round limit. This shares the retry budget for malformed
arguments. Claux never runs commands parsed from assistant text. Repeated
incomplete markup fails with `malformed_tool_markup`.

The one-shot exit status encodes the failure kind so a caller that does not
read JSON can still tell a rate limit from a bad credential:

| Exit code | Meaning |
|-----------|---------|
| `0` | completed |
| `1` | unclassified error, including configuration errors before the engine starts |
| `2` | usage error (invalid arguments) |
| `10` | cancelled by `SIGINT` or `SIGTERM` |
| `11` | provider rate limited or unavailable after retries |
| `12` | authentication or billing rejected |
| `13` | context window exceeded after compaction attempts |
| `14` | provider policy rejection |
| `15` | protocol error, including malformed tool arguments, incomplete tool markup and empty completions |
| `16` | model or endpoint not found |
| `17` | network failure after retries |
| `18` | output token limit reached at the maximum budget |

Codes `10` through `18` never collide with SSH's `255` or the shell's `126`,
`127`, and `128+signal` codes, so a supervisor running claux over SSH can
attribute a failure correctly.

`--transcript FILE` writes a separate, versioned JSON artifact containing the
final conversation state, outcome, usage, and a complete ordered tool trace.
While a turn is running, Claux atomically checkpoints the artifact after model
rounds and tool batches with `outcome.status` set to `running`. Normal
completion replaces that checkpoint with the final completed or error outcome.
The tool trace is retained independently of context compaction, so earlier
tool calls are not lost when the model's active history is summarized.
Transcript schema version 2 also records total turn duration, each streamed
provider round with its usage and duration, and each tool call's monotonic
start offset, duration, and read-only classification. These monotonic timings
measure elapsed execution without depending on the host wall clock. Failed
turns write the partial transcript before returning the error. Failures before
the engine starts, such as invalid configuration, cannot produce a transcript.
Claux creates transcript files with private permissions on Unix.

### Inspecting and pinning context

In the REPL or TUI, run `/context` for token estimates, headroom, active and archived message counts, and a guide to the views. Inspecting context runs locally and adds nothing to the model conversation.

| View | What it shows |
| --- | --- |
| `/context messages` · `/context show 3` | Active messages with sources and token estimates, or the contents of message 3 |
| `/context summary` | Current automatic or manual handoff, including how many messages were summarized and retained |
| `/context archive` · `/context archived 3` | Original saved events, including messages that left active context |
| `/context system` · `/context harness` | Base system prompt and the temporary instructions added to the most recent chat request in this run |
| `/context tools` | Tool definitions currently visible to the provider |
| `/context tools mcp` | Active and deferred MCP names, with optional page number |
| `/context find TEXT` | Search original user and model text in this session |
| `/context pins` | Numbered instructions kept across compaction |

Append a page number to a view, for example `/context show 3 2`. The inspector labels user input, model replies, tool results, and Claux-generated messages separately. Older sessions without source metadata fall back to provider roles and content types. Images and private provider reasoning appear as placeholders. The views can contain sensitive project text or tool output.

Use `/pin Preserve the public API` to keep an instruction at the front of the session as a user message. Pins count toward the context budget and stay outside the summarizer. Each session allows up to 16 pins of up to 4,096 bytes each, together limited to 4,096 estimated tokens or one eighth of the model window, whichever is smaller. Use `/pin` to list them and `/unpin 1` to remove the first one. Removing a pin leaves its original archive entry and any later references intact.

### Deferred MCP discovery

Claux connects configured servers as usual. With `tool_discovery = "auto"` (default), Claux sends small MCP catalogs directly. Above 24 eligible tools or 32 KiB of combined names, descriptions and JSON input schemas, it initially sends a `ToolSearch` definition in their place. Native tools stay available. This can save input tokens while adding a model round for the first lookup.

Set `tool_discovery` at the top of the global configuration or under a named model profile. A profile setting takes precedence. Choose `"eager"` for providers that need a fixed tool list or `"deferred"` to search even a small catalog.

```toml
tool_discovery = "auto"

[model_profiles.local]
provider = "local"
model = "example"
tool_discovery = "eager"
```

Search ranks names and descriptions locally. An exact exposed name selects just that tool. Each page activates up to five schemas for the next request. Claux keeps up to 16 recently selected schemas and clears the selection on session reload. Unloading an MCP server removes its tools. Discovery changes what is advertised. Every call still goes through permission checks, including direct calls by name. Unconditionally denied tools are excluded. If policy denies `ToolSearch`, eligible MCP schemas stay eager.

### Conversation recall

Use `/context find violet` to search the current session's original user and model text before or after compaction. Open hit #3 with `/context archived 3`. To search older events, use `/context find before ID violet` with the reference printed after the results. Search matches literal text ignoring ASCII case, newest first, with up to five hits per page. Each scan stops after 2,000 events or about 4 MiB and considers the first 256 KiB of each message.

After a successful compaction, Claux makes the read-only `Recall` tool available to the model. Restricted background workers keep their fixed allowlist. It can search by `query` or request a passage by stable `id` and optional byte `offset`. Passages show neighboring messages so the model can check later corrections. Recall omits harness instructions, mixed verification prompts, reasoning, images, tool arguments and results. It cannot select another session or retrieve a fork's discarded turns. A configured deny rule for `Recall` disables model access.

### Saved tool results

In interactive chat, Claux saves captured text over 8 KiB in the session database and sends a short head and tail preview with an artifact ID to the model. Both you and the model can retrieve pages or matching lines. Inspection commands stay local. Model requests use the read-only `Artifact` tool under the usual permission rules.

| Command | Result |
| --- | --- |
| `/artifacts` | List saved results, newest first, with tool, status and byte count |
| `/artifact ID 2` | Read the second page of captured text |
| `/artifact ID find timeout` | Find literal, case-sensitive matches with original line numbers and nearby text |
| `/artifact ID table failed` | Filter a table of log lines or a JSON array of objects |
| `/artifact ID 2 table failed` | Show the next 12 matching rows, keeping original row numbers |

Table cells are abbreviated and JSON tables show up to five columns. Use raw pages for full values. Claux keeps the newest 64 results within a 16 MiB budget per session. Each artifact holds up to 1 MiB, with an explicit omission marker for larger results. Tool-specific capture limits still apply. Results survive compaction and resume. Deleting the session deletes its artifacts. Treat the database as sensitive because captured outputs can contain private project data. One-shot runs retain their existing output limits.

### Forking and editing a conversation

Use `/context messages` to find active message numbers. `/fork` opens a new session with the active conversation. `/fork 6` keeps messages through number 6, including that message. Choose the result after a tool call so the pair stays together. `/edit 3 Preserve the public API` opens a fork through user message 3, replaces its text, and keeps its attachments. Send a follow-up to continue. Neither command calls the model or rolls back workspace changes.

The fork starts its own archive from the selected messages and copies only available artifacts referenced by retained tool results. The original session and its complete archive remain available via `/resume`. Finish background jobs and send queued images before forking.

### Conversation compaction and archives

Auto-compaction budgets the incoming prompt, system prompt, tool schemas, and
reserved response tokens before a model request. The default threshold is 80%
of the configured context window; `auto_compact_threshold = 0` disables proactive
compaction. `/compact` runs it manually. Summary requests retry output-limit
failures with a larger generation budget, bounded by three attempts and context
headroom, while keeping the handoff text within its original token budget. `/context` reports the input estimate;
the response budget is additional headroom used by the compaction decision.

Compaction keeps a recent tail of up to four user turns, bounded by the smaller
of 16,000 tokens, one eighth of the context window, and one third of the current
history. Long tool loops can retain a suffix at a boundary with no outstanding
tool calls. The older prefix becomes a task handoff describing the current
objective; the first request is no longer pinned indefinitely. Recent images
remain intact. Older images are represented as attachment markers in summaries.

Summaries use independent provider requests with no tools and at most 4,096
output tokens, also bounded by the configured response budget and context
window. Oversized excerpts are folded in chronological chunks. A summary
overflow halves the chunk budget and retries, with at most three attempts and
32 chunks per attempt. The active history changes only after all chunks succeed
and the result reduces context. Repeated summarization remains lossy; older
requirements depend on the handoff's accuracy.

Interactive sessions store original conversation events in a separate append-only
SQLite archive. Saving the archive and active context is atomic; compaction does
not add synthetic handoffs to the archive. Resume restores both. Existing
sessions seed their archives from the messages still stored at migration time;
previously discarded history cannot be recovered. Deleting a session deletes
its archive too. Export a session's archive as JSON with:

```bash
claux archive <session-id-or-prefix>
```

One-shot `--transcript` artifacts include an `archive` field alongside the active
`messages` and tool trace. Tool outputs are still capped before entering model
history and the archive. Interactive previews link to separately stored artifacts while available.

In one-shot mode, `SIGINT` and `SIGTERM` cancel the active provider request or
tool, pair interrupted tool calls with results, and write the partial
transcript before the process exits. This lets supervisors enforce a deadline
without discarding the investigation that occurred before it.

Transcripts contain raw tool inputs and the exact results returned to the
model. They may therefore include source code, command output, or credentials
the agent explicitly read. Capture is opt-in; store and share these artifacts
accordingly.

## Commands

| Command | Description |
|---------|-------------|
| `/help` | Show available commands |
| `/cost` | Token usage and estimated cost |
| `/compact` | Summarize conversation to free context |
| `/auto` | Toggle auto permission mode for this session |
| `/context [view]` | [Inspect active context, summaries, and history](#inspecting-and-pinning-context) |
| `/pin [instruction]` | Pin an instruction or list session pins |
| `/unpin N` | Remove pin N from active context |
| `/artifacts` · `/artifact ID` | [Browse, search or filter saved tool results](#saved-tool-results) |
| `/fork [N]` | [Branch from active history](#forking-and-editing-a-conversation) |
| `/edit N text` | Replace a user message in a new fork |
| `/diff` | Show file changes made by the last turn |
| `/undo-turn` | Safely undo the last turn's file changes |
| `/image <path>` | Attach an image to the next prompt (repeatable) |
| `/model [profile]` | Show configured models or safely switch provider/model profile |
| `/voice` | Toggle voice mode: Ctrl+T records and transcribes, replies are spoken (TUI only) |
| `/resume [id]` | List or resume past sessions |
| `/clear` | Clear screen, keeping conversation context |
| `/exit` | Exit |

Turn checkpoints cover Git-tracked files and non-ignored untracked files.
Ignored files and paths outside the repository are deliberately excluded.
`/undo-turn` first verifies that every affected file still matches the end of
the turn; if anything changed afterward, it refuses the entire undo.
Replacements are staged beside their targets before restoration. If a rename
or removal fails partway through, the in-memory checkpoint records completed
restores. Correct the reported problem and retry `/undo-turn`; already-restored
files are verified against their restored contents, so later edits remain protected.
This is recoverable within the running session, not a crash-persistent transaction.

## Config

`--resume ID` accepts an exact session ID or a unique prefix. Missing and
ambiguous IDs are errors. This flag resumes the REPL; it cannot be combined
with `--print` or `--tui` (use the TUI session browser instead). `/resume`
lists stored metadata without loading full conversations. Session saves retain
unchanged rows, including inline images, and replace only the changed suffix.

Headless invocations can use `--config PATH` (or `CLAUX_CONFIG`, with the flag
taking precedence), `--base-url URL`, `--protocol chat_completions|openrouter|responses|anthropic`,
and `--reasoning-effort LEVEL`. These transport overrides apply to the selected
model for this invocation and do not rewrite configuration. Credentials still
come from the selected provider. A missing explicitly selected config is an error.
`--native-fs-policy workspace_only|unrestricted` and
`--bash-fs-policy auto|workspace_write|unrestricted` apply the same trust checks
as project configuration; loosening containment requires `--trust-project` or
an already trusted project.

Chat Completions uses `reasoning_effort` for generic endpoints. OpenRouter's
reasoning replay, effort, and cache extensions are enabled for `openrouter.ai`
or an explicit `protocol = "openrouter"` / `--protocol openrouter`. Use the
explicit protocol when a local credential proxy forwards to OpenRouter;
changing the endpoint must not discard reasoning between tool rounds. OpenAI's
endpoint uses `max_completion_tokens`. Anthropic thinking is not yet supported:
setting `reasoning_effort` there produces a warning rather than enabling thinking.

Turns are limited to 200 model rounds by default (`max_rounds` in config,
minimum 1). Sub-agents have a 50-round limit and a ten-minute deadline.
Provider streams have a 120-second idle timeout. Context commands have a
three-second deadline and a 16 KiB output cap. Instruction and memory files
are read up to 40,000 bytes each; combined instructions are capped at 160,000
bytes, reserving space for user-global instructions.

Global: `~/.config/claux/config.toml`

```toml
default_profile = "sonnet"
permission_mode = "default"  # default | accept-edits | auto | bypass | plan
native_tool_filesystem_policy = "workspace_only" # workspace_only | unrestricted
bash_filesystem_policy = "auto" # auto | workspace_write | unrestricted

# Project-local .claux.toml files may tighten permission and filesystem
# policies without trust, but cannot loosen them unless their directory is
# listed here or --trust-project is passed for the invocation.
# Project-local .mcp.json uses the same boundary.
# CLAUDE.md instructions checked into a project (in the working directory and
# its ancestors) are also only loaded for trusted projects; the user's own
# ~/.claude/CLAUDE.md is always loaded. Each CLAUDE.md is capped at 40k chars.
trusted_projects = ["/absolute/path/to/a/trusted/project"]

[providers.anthropic]
type = "anthropic"
api_key_env = "ANTHROPIC_API_KEY"

[providers.openai]
type = "openai"
base_url = "https://api.openai.com/v1"
name = "openai"
protocol = "responses"
api_key_env = "OPENAI_API_KEY"
# Compatibility escape hatch for endpoints that close a complete SSE stream
# without a finish_reason or [DONE]. Keep false unless the endpoint requires it.
allow_eof_without_finish_reason = false

[model_profiles.sonnet]
provider = "anthropic"
model = "claude-sonnet-5"
display_name = "Sonnet"

[model_profiles.openai-coder]
provider = "openai"
model = "gpt-5.6-sol"
display_name = "OpenAI Coder"
reasoning_effort = "medium"

# `reasoning_effort` also works with compatible Chat Completions providers
# such as OpenRouter. Returned reasoning state is preserved across tool rounds
# but is not rendered as assistant text.

# Optional per-profile metadata overrides. OpenRouter context windows are
# discovered automatically and cached locally; an explicit value takes
# precedence. Other compatible providers use built-in knowledge or this
# override because their model-catalog APIs are not standardized.
# context_window = 1050000
# [model_profiles.openai-coder.pricing]
# input = 5.0
# output = 30.0
# cache_read = 0.5
# cache_write = 6.25

# Optional pricing overrides, in USD per million tokens. Built-in prices are
# used for known models; unknown models display "Cost: unavailable". This
# model-ID keyed form remains supported for shared or legacy configuration.
# [model_pricing."gpt-5.6-sol"]
# input = 5.0
# output = 30.0
# cache_read = 0.5
# cache_write = 6.25
```

Per-project: `.claux.toml` in the project root (overrides global).

### Native tool filesystem policy

`native_tool_filesystem_policy` controls Claux's built-in Read, Write, Edit,
Glob, and Grep tools. The default, `workspace_only`, resolves paths and symlinks
before allowing access and rejects paths outside the directory where Claux was
started. It also rejects search patterns which traverse to a parent directory.

Set the global value to `unrestricted` when native tools must work across the
filesystem. A project-local `.claux.toml` may tighten this policy without trust,
but may only loosen it for a trusted project.

This is application-level containment for native file tools. MCP tools are not
contained by this setting and continue to use Claux's project-trust boundary.

### Bash filesystem policy

`bash_filesystem_policy` controls operating-system containment for commands
spawned by the Bash tool:

- `auto` (the default) uses Linux Landlock workspace-write containment when
  fully available. Otherwise it emits a warning and preserves unrestricted
  behavior.
- `workspace_write` requires Linux Landlock and fails closed when the kernel
  cannot completely enforce the policy.
- `unrestricted` runs Bash with the user's normal filesystem access.

Workspace-write commands can read the filesystem but may only write beneath the
directory where Claux started, system temporary directories, `/dev/null`, and
the repository's Git metadata. Allowing temporary paths keeps compilers and
other development tools functional. Symlink traversal does not grant access to
targets outside these writable roots.

Run `claux doctor` to see the effective Bash policy on the current system.

The Bash permission prompt and `permission_mode` remain separate from
containment: approving a command authorizes it to run, but does not disable the
sandbox. Claux never retries a sandbox-denied command unrestricted. A trusted
project may explicitly select `unrestricted`; an untrusted project may only
tighten the global policy.

### Child process environment

Bash, hooks, voice commands and MCP servers inherit only selected variables.
This example shows the default global `config.toml` list on Unix. Windows
also includes SystemRoot, COMSPEC, PATHEXT, TEMP, TMP and USERPROFILE.

```toml
[environment]
allow = ["PATH", "HOME", "USER", "LANG", "TERM", "TMPDIR", "SHELL", "PWD"]
```

Setting `allow` replaces the defaults. Only list values you are comfortable
sharing with both tools and the model. Protocol fields and explicitly configured
MCP server variables are supplied separately. Provider credential names,
variables ending in `_API_KEY`, the protected provider prefixes and names
from `secrets.toml` remain blocked from inheritance. To share `SSH_AUTH_SOCK`
or `DOCKER_HOST`, also set the top-level `strip_agent_sockets = false` globally.

In `.claux.toml`, `environment.allow` can only narrow the global list. A
trusted project can ask for additional variables at interactive startup.

```toml
[environment]
request = ["BUILD_TARGET"]
```

Each approval applies to child processes until Claux exits. Automatic text
filtering still applies to the requested value. Noninteractive runs and
detached workers ignore requests. Processes can read other data permitted by
their filesystem policy, including user configuration under HOME.

### Voice mode

The TUI can take input from a microphone and read replies aloud. Nothing is
linked in; each stage is a command you configure, so any local engine works
and claux never ships audio or model code. Voice settings are global only. A
project `.claux.toml` cannot set them even when trusted, because a command
claux runs on every reply is arbitrary code execution.

```toml
[voice]
enabled = false        # /voice toggles it per session
record_cmd = "pw-record --rate 16000 --channels 1 --format s16 {file}"
transcribe_cmd = "whisper-cli -m ~/models/ggml-medium.bin -l auto -nt -np -f {file}"
auto_submit = false    # true sends the transcript without a review step
speak_default = "en"
transcribe_timeout_secs = 60

[voice.speak]
en = "piper -m ~/voices/en_US-lessac-medium.onnx --output-raw | aplay -q -r 22050 -f S16_LE -t raw -"
cs = "piper -m ~/voices/cs_CZ-jirka-medium.onnx --output-raw | aplay -q -r 22050 -f S16_LE -t raw -"
```

- `record_cmd` runs until it receives SIGINT and must leave audio at
  `{file}` (quoted for you). Ctrl+T starts it; Ctrl+T again stops it.
- `transcribe_cmd` is given the same `{file}` and prints the text. The
  transcript lands in the input line for you to check and edit before Enter,
  unless `auto_submit` is on.
- `[voice.speak]` maps a language code to a command that reads text on stdin
  and plays it. A reply can mix languages: the model wraps target-language
  spans in `[cs]...[/cs]` style tags and each span goes to that language's
  command; untagged text uses `speak_default`. Any key stops playback.

Voice commands run with the same scrubbed environment as Bash commands and
hooks, so they never see provider credentials. The REPL and one-shot modes do
not use voice.

## Hooks

Run a command on a lifecycle event. Each `[[plugins]]` entry runs its
`command` when the matching `trigger` fires. Nothing about the command lives
in claux - it's your config, so a hook can drive anything: a status light, a
notification, a logger, a metrics counter.

```toml
[[plugins]]
name = "lamp-idle"
command = "glow-hook"
args = ["purple"]
trigger = "on_session_start"

[[plugins]]
name = "lamp-working"
command = "glow-hook"
args = ["blue"]
trigger = "on_tool_start"

[[plugins]]
name = "lamp-your-turn"
command = "glow-hook"
args = ["green"]
trigger = "on_turn_end"

[[plugins]]
name = "lamp-needs-you"
command = "glow-hook"
args = ["orange"]
trigger = "on_permission_request"
```

| Trigger | Fires when |
|---------|-----------|
| `on_context_build` | building the system prompt (stdout is injected as context) |
| `on_session_start` | a session starts |
| `on_tool_start` | a tool call begins |
| `on_tool_complete` | a tool call finishes |
| `on_turn_end` | the agent finishes a turn and control returns to you |
| `on_permission_request` | the agent blocks on a permission prompt (it needs you) |
| `on_permission_check` | before every tool call; stdout can allow, deny, or ask (see below) |

The example above is a [glow](https://github.com/ducks/glow) status lamp: your
keyboard's RGB tracks what claux is doing. `on_context_build` is special - its
stdout is added to the system prompt; the rest are bounded side effects. Hook
commands run concurrently with a 10-second timeout and bounded captured output.

### Permission check hooks

An `on_permission_check` hook runs before every tool call, after the mode and
`[permissions]` rules have produced a proposed decision. It receives:

| Variable | Value |
|----------|-------|
| `CLAUX_TOOL_NAME` | the tool, e.g. `Bash` |
| `CLAUX_TOOL_INPUT` | the raw tool input as JSON |
| `CLAUX_TOOL_READ_ONLY` | `true` or `false` |
| `CLAUX_PERMISSION_MODE` | the active mode |
| `CLAUX_PERMISSION_DECISION` | the proposed decision: `allow`, `ask`, or `deny` |

Print nothing to accept the proposal, or print one JSON object:

```json
{"decision": "deny", "reason": "no network installs on this host"}
```

The most restrictive answer wins across hooks: any `deny` denies, any `ask`
turns an allow into a prompt, and `allow` clears a prompt. A deny from a rule
or from `plan` mode is final; no hook can lift it. Hooks run with the same
10-second timeout and credential-free environment as other hooks, and a hook
that fails or prints something other than the JSON object is ignored with a
warning.

## Permission Modes

| Mode | Reads | File edits | Bash |
|------|-------|------------|------|
| `default` | auto | prompt | prompt |
| `accept-edits` | auto | auto | prompt |
| `auto` | auto | auto | recognized development commands auto; other commands prompt |
| `bypass` | auto | auto | auto |
| `plan` | auto | denied | denied |

In `accept-edits` mode, Agent, MCP, and other non-read-only tools still require
explicit approval. Globally configured MCP tools marked `readOnlyHint: true` are
treated as read-only and auto-allowed in every mode except `plan`. Project-local
and model-loaded MCP tools are always treated as mutating, regardless of the
server's hint; project-local servers also use the Bash filesystem policy at
startup and on live load, and must omit `env`. Move a server that needs explicit
environment variables into owner-controlled global configuration. Permission
hints affect prompting, not containment. Sub-agents inherit the parent permission
mode; because they are non-interactive, operations requiring a prompt are denied.

`auto` mode also runs sandboxed development commands, including compound local
workflows, without prompting. It allows sub-agents, which inherit the same
policy. Destructive or privileged commands, remote and publishing actions,
MCP tools, and future mutating tools still require approval. Use `bypass` only
when every tool call should run without a prompt. Permission rules and
filesystem containment continue to apply in every mode.

### Permission rules

Rules refine a mode per tool and per call. Each entry is a tool name, or a
tool name with a glob matched against the call's subject: the command for
Bash, the path for Read, Write, and Edit, the path or pattern for Glob and
Grep, the URL for WebFetch, the prompt for Agent. `*` matches every tool.

```toml
[permissions]
allow = ["Bash(cargo *)", "Bash(git status)", "Edit(src/**)"]
deny  = ["Bash(sudo *)", "Bash(rm -rf *)", "Write(.git/**)"]
ask   = ["Edit(Cargo.toml)", "Read(.env*)"]
```

Evaluation order for each call:

1. Plan mode rejects mutating tools and MCP calls before any grant or
   prompt. WebFetch requires approval by default in Plan and Default modes.
   `deny` rules always win, even in `bypass` mode and over a session
   "always allow".
2. A session "always allow" from an earlier prompt.
3. `ask` rules force a prompt where the mode would auto-allow.
4. `allow` rules skip the prompt the mode would show. They never override
   `plan` mode's write denial.
5. Otherwise the mode decides.

A project `.claux.toml` may add `deny` and `ask` rules without trust. It may
only add `allow` rules when the project is trusted. A malformed rule is a
configuration error, so a typo in a deny rule cannot be silently skipped.
Sub-agents inherit the parent's rules.

## Agent evaluations

Claux has fixture-driven behavioral evaluations for complete multi-round turns,
including real tool execution in isolated workspaces, permissions, steering,
file outcomes, recovery, and provider stream failures:

```bash
cargo test evals::deterministic_agent_contracts -- --nocapture
```

They require no credentials or network and run as a dedicated CI check.
An ignored paid-provider smoke test and manual workflow are also available;
see [`evals/README.md`](evals/README.md).

## Troubleshooting

### Runtime diagnostics

Claux writes content-free runtime diagnostics to
`~/.local/share/claux/diagnostics/` on Linux (under `XDG_DATA_HOME` when set).
Other platforms use their local application-data directory. Each run has its own
`PID-UUID.jsonl` file, with private directory/file permissions on Unix.

The startup record includes the PID, version, executable path, file size,
modification time, and Unix device/inode identity. Lifecycle records show the
home/chat/turn state, terminal
input errors, received TUI shutdown signals, restoration, and orderly exit. A
separate OS thread writes a heartbeat every 30 seconds with cumulative process
CPU time on Unix, terminal poll/read state, progress count, and dropped diagnostic
event count. It does not depend on the UI loop or Tokio making progress.

A rising CPU counter with unchanged terminal progress points toward a stuck input
operation. The log is diagnostic evidence, not a stack trace. If a process gets
stuck, retain its log and capture its executable path and stack before killing it.
`SIGKILL` cannot write an exit record, but records already written remain on disk.

These logs do not include prompts, responses, tool arguments, environment values,
API keys, or arbitrary error text. Verbose/debug console logging remains separate.
Each file rotates at 1 MiB, retaining one `.previous.jsonl` file and repeating the
startup identity in the new file. On Unix, startup cleanup retains at most 40
inactive log files and removes inactive logs older than seven days; live processes
are excluded. Platforms without process-liveness checks retain old runs for manual
cleanup. Diagnostic events use a bounded queue; a full queue drops events rather
than blocking the UI. File failures produce a warning and stop diagnostic writing.

### Filesystem search limits

Glob and Grep use bounded blocking workers with cancellation checks, a five-second
cooperative budget, entry/result limits, and explicit partial-results notices.
Grep also bounds file reads. See [filesystem search limits](docs/filesystem-search-limits.md)
for defaults and filesystem I/O limitations.

## Website

[claux.getmoist.dev](https://claux.getmoist.dev/) is a static Zola site.
See the [site development guide](docs/website.md) for local builds, browser
checks and GitHub Pages deployment. The CLI builds independently of the site.

## License

Claux is released under the MIT license. The website’s fonts and artwork
have separate rights. See the [colophon](https://claux.getmoist.dev/colophon/).
