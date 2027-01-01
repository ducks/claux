# What Claux can borrow from term-llm

I reviewed [term-llm at 312a8f3](https://github.com/term-llm/term-llm/tree/312a8f36219e9e9191a97a00cc5f6c4458d41fe2) against Claux at `441526c`. I read the upstream implementation and tests. I ran Claux locally with a mock provider. I did not run term-llm or compare model quality.

**Start with deferred MCP discovery for large catalogs.** For users without much MCP, the strongest feature is searchable recall after compaction. Both can use the existing context inspector to show what the model can access.

## 1. Load MCP schemas when the model needs them

I ran the Claux REPL in fresh temporary homes against a local OpenAI Chat Completions fixture. I varied the number of tools on one stdio MCP server, using copies of [the slugify example](../examples/live-mcp/server.py) named `slugify_0`, `slugify_1`, etc. For each run I recorded the schema estimate from `/context`, sent `hello`, and counted definitions and compact UTF-8 JSON bytes in the first request's tools array.

| Extra MCP tools | Definitions sent | Tools JSON bytes | Claux estimated schema tokens including overhead |
| ---: | ---: | ---: | ---: |
| 0 | 13 | 9,529 | 2,021 |
| 10 | 23 | 11,849 | 2,490 |
| 25 | 38 | 15,344 | 3,199 |
| 100 | 113 | 32,819 | 6,740 |

At 100 tools the marginal cost was 23,290 JSON bytes and 4,719 estimated tokens. Actual billing depends on provider encoding and caching. A search tool, a catalog description and an extra model round can offset savings on short tasks.

[term-llm's discovery policy](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/docs-site/content/guides/mcp-servers.md#deferred-tool-discovery) defaults to eager loading through 24 MCP tools. Above that, the model can search authorized tools and activate specific definitions. The [planner tests](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/tooldiscovery/planner_integration_test.go#L118) cover ambiguity, pins and eviction. The [retrieval test](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/tooldiscovery/retrieval_test.go#L10) checks that a multi-operation request finds all four necessary tools in its first five results.

**Claux experiment.** Build a local name and description index in [ToolRegistry](../src/tools/mod.rs). Keep native tools and small catalogs eager. Add a portable `ToolSearch` behind a profile setting, starting with stable ordering and a per-session active set. Use serialized schema size as well as tool count. Filter by existing policy before discovery and check permissions again at execution. Clear stale entries on MCP unload, invalidate incompatible provider cursors, and show active versus available definitions in `/context tools`.

**Ship gate.** Replay the same tasks under eager and deferred modes. Measure success, extra model rounds, uncached input, elapsed time and top-five recall. Include duplicate names, revoked access, reconnects, multi-tool requests and an irrelevant large catalog. Keep eager mode available until the quality and latency tradeoff is measured.

## 2. Let the model recover a correction after compaction

Today a user can page through the [archive](../src/query/inspector.rs), while the [Artifact tool](../src/tools/artifact.rs) retrieves captured tool output. Neither gives the model a way to search the user's exact earlier words.

term-llm separates [search from passage reading](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/tools/sessionrecall/schema.go#L27). Its [current-chat mode](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/docs-site/content/reference/sessions.md#session-recall) limits searches to 4 KiB and reads to 12 KiB. Its [tests](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/llm/engine/session_recall_test.go#L152) cover changes in availability after compaction and rechecking scope on resume.

**Claux experiment.** Add `/context find` and one read-only recall tool after the first committed compaction. Return short hits with speaker, chronology and stable archive IDs. Fetch neighboring messages by ID so the model sees later corrections. Exclude reasoning, raw tool arguments, images and tool output. Keep searches within the current session. Treat retrieved text as historical evidence. A child must never search its parent's omitted turns.

**Test.** Give a task, reverse one requirement, compact twice, reopen and ask for the final constraint. Repeat in a fork from before the correction. The two answers should differ.

## 3. Make forks navigable and let users bring evidence forward

[Conversation paths](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/docs-site/content/reference/sessions.md#conversation-paths) allow a clean fork or optional notes about discarded turns. [The helper](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/llm/engine/path_notes.go#L154) makes a single isolated request with tools and web fetching disabled. Its [tests](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/llm/engine/path_notes_test.go) cover empty input, file operations and misleading transcript delimiters.

**Claux experiment.** The [current fork](../src/db/artifacts.rs) stores the parent in a display name. Persist parent ID, branch point and creation reason separately. Add `/tree` and a jump back to the parent. Then offer an opt-in preview listing files touched, checks run and failure locations after the cut. Start with deterministic tool receipts. Only selected evidence enters the child as labeled context. Keep clean forks as the default, with no access to discarded artifacts. Never imply that the disk reverted.

## 4. Separate changes Claux made from changes it observed

[term-llm's tracking policy](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/docs-site/content/reference/sessions.md#file-change-history) distinguishes witnessed edits from declared shell output and observations. Its [attribution tests](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/filetrack/attribution_test.go) enforce that distinction. [Per-path locking](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/tools/edit_lock_test.go) also protects edits within a process.

[Claux checkpoints](../src/checkpoint.rs) compare the worktree at two times. Undo already checks for changes after the checkpoint. An unrelated edit made *during* the turn can still enter the diff and be mistaken for agent work.

**Claux experiment.** Record before and after fingerprints around native edits. Label other changes as observed and require explicit selection before reverting them. For concurrent edits, combine a per-path lock with a stale-content check at the existing sandboxed write boundary. Preserve exact matching. Test an editor saving another file during a turn and two sessions editing the same file.

## 5. Give questions a separate lane

[term-llm's side-question builder](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/sidequestion/sidequestion.go#L59) creates a coherent snapshot. It trims at turn boundaries and [tests rejection of tool calls](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/sidequestion/sidequestion_test.go#L401). In Claux, typing during execution normally steers the active task.

**Claux experiment.** Route `/side Why did that check fail?` before the steering queue on both surfaces. Use a separate cancellable request, no tools, no provider cursor reuse, and a visible cost entry. Keep the answer out of task history unless the user promotes it. Verify that the main request, checkpoint, permissions and pending approvals stay unchanged. Start with a local status view for questions the engine can answer without inference.

## 6. Evaluate System One without handing it control

The [stall guard](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/llm/engine/stall_guard.go#L179) combines deterministic checks with an optional classifier, a continuation budget and a final check for steering. [Shadow mode](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/llm/engine/stall_guard_test.go#L544) records what it would have done. [Grep reranking](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/internal/greprerank/doc.go) uses a shared deadline, validation and a circuit breaker.

**Claux experiment.** Keep [goal decisions](../src/query/goal.rs) authoritative. On opt-in offline [eval fixtures](../src/evals.rs), ask the existing [decision client](../src/api/decisions.rs) whether a stop looks premature. Score misses and false continuations separately. Include genuine questions, cancellation, denial, no progress and failed verification. Do not send workspace evidence to a second provider by default. If reranking is useful later, reorder only already-authorized grep hits and preserve the original order on timeout or invalid output.

## What to defer

- Cross-project recall expands the data accessible to every model request. Prove same-session recall first.
- [Code mode](https://github.com/term-llm/term-llm/blob/312a8f36219e9e9191a97a00cc5f6c4458d41fe2/docs-site/content/guides/code-mode.md) offers useful local data reduction but introduces a script runtime, capability controls and more cancellation paths. Try field selection and aggregation on artifacts first.
- Automatic continuation after a model says it will act can amplify mistakes. Start with observation and measure false positives before changing live behavior.
