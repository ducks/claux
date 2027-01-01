+++
title = "Operator’s Manual"
description = "Install Claux, connect a model, review tool requests and run your first verification check."
+++

## Install Claux

Install the command with Cargo, the Rust package manager.

```sh
cargo install claux
```

Prefer a binary? [GitHub Releases](https://github.com/ducks/claux/releases/latest) provides x86-64 executables for Linux and Windows. Compare the download’s SHA-256 digest with the entry in `SHA256SUMS`. On macOS, use Cargo.

## Connect a model

For Anthropic, set `ANTHROPIC_API_KEY` in your environment. Create a starter configuration and check connectivity before opening a session.

```sh
claux config init --provider anthropic
claux doctor
```

The `config init` command also supports OpenAI, OpenRouter, OpenCode Go, Vercel AI Gateway and Ollama. Browser login is provider-specific. For example, use `claux auth login openrouter` for OpenRouter. See the **Config** section of the [README](https://github.com/ducks/claux/blob/main/README.md) for model profiles and compatible endpoints.

## Start in a repository

Run this from the project directory. Choose a model, name the session and ask Claux to trace a failing test before editing anything.

```sh
claux --tui
```

Review the proposed command or edit. At an empty permission prompt, press **y** to allow it once or **n** to stop the turn. Type `/diff` to inspect the last turn’s changes. Use `/resume` to return to a saved session.

**Check your version before pressing Enter.** In the [20261228.0.0 TUI](https://github.com/ducks/claux/blob/v20261228.0.0/src/tui/chat.rs), Enter on an empty prompt approves the action. On `main`, Enter keeps the prompt open and **s** skips the action. See **Reviewing an action** in the README for the full list of shortcuts.

## Check a change

In a Rust project with a test suite, save this as `acceptance.toml`. Review the project’s build scripts before approving any command.

```toml
criteria = ["The existing tests pass"]
checks = ["cargo test"]
repairs = 0
```

In chat, arm the check for your next request.

```
/verify acceptance.toml
```

Send the request, review the command and inspect the results with `/verify`. A green run only covers what the tests exercise. [See how a later edit affects verification](/evidence/).
