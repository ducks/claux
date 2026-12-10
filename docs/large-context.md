# Large-context readiness

Claux can use a configured multi-million-token context window without adding
model-specific branches to the engine. This is harness support, not evidence
that a particular model retrieves or reasons correctly over that window.

## Configuration

See [examples/large-context.toml](../examples/large-context.toml) for a named
Vercel AI Gateway provider and SubQ Savant profile. It is an example, not an
installed configuration or a verified live integration. The advertised window
was checked against the [model page](https://vercel.com/ai-gateway/models/subquadratic/subq-savant-1.4).
Confirm current availability and limits before a live run. Pricing is deliberately
omitted; use provider-reported charges when available.

The model profile's `context_window` overrides discovery and built-in fallback
metadata. Discovery currently queries OpenRouter only; an unfamiliar model on
another gateway otherwise gets the conservative 128K fallback. Profile overrides
also survive resume through resolution against the current configuration.

Provider `timeouts.headers_seconds` covers upload and waiting for response
headers, including prefill when the server delays headers. `stream_idle_seconds`
bounds silence between response-body chunks, including the first chunk. SSE
heartbeats reset that idle clock; it is not a maximum whole-turn duration.
Both accept 1–3600 seconds. Omitted settings retain 60 seconds for headers and
120 seconds for stream idle. They apply to Anthropic Messages, OpenAI Chat
Completions, and OpenAI Responses, including workers using the same binding.
Cancellation and dropping the stream still stop the reader. Existing retry and
failure classifications are unchanged. Gateways and outer harness deadlines can
still impose shorter limits.

Claux saves these non-secret bounds in session bindings. Normal resume resolves
current profile settings; old sessions without the fields retain defaults.

## Budgeting and compaction

The engine budgets conversation, system prompt, tool definitions, pending
instructions, and reserved output against the selected window. The default
proactive compaction threshold remains 80%, so a 4,194,304-token profile does
not try to fill every token. `auto_compact_threshold` is the existing global
setting; raising it is an explicit experiment, not required for this profile.
Tool results are still bounded individually. A larger model window does not
silently increase tool-output limits, output-token limits, or task deadlines.

Provider usage anchors the next estimate; newly appended messages supply the
delta. Without usage, the local tokenizer remains an estimate, not SubQ's actual
tokenizer. Message estimates are cached for immutable history and invalidated on
replacement/compaction. Restored histories and pre-request budget checks warm
uncached estimates on a blocking worker, with cancellation checks between
bounded tokenizer slices. Dropping preparation cancels the worker cooperatively.
The first estimate still consumes CPU proportional to history size.

Compaction retains recent turns and archives original messages as before. No
failed or cancelled estimate removes conversation history. Compaction still has
bounded summary requests and can fail rather than discard history.

## Storage, transport, and terminal

SQLite preserves full active history, archives, and credential-free bindings.
Saves only replace the changed active suffix, but still scan/serialize existing
messages and validate archived events. Resume loads full active history and the
archive. These are linear costs, not constant-time operations.

Provider adapters still materialize request JSON, and several copies of history
can coexist in the engine, archive, UI, and request. Large-context support does
not imply constant memory use. JSON preparation and database saves can still
pause the calling task; measure these with representative histories.

Transcript row totals and scroll positions use `usize` rather than overflowing
at 65,535 rows. Pathologically long logical display lines are split into bounded
styled segments so Ratatui's local `u16` scroll offset remains valid. All text
is retained; this is display wrapping only. Normal-width snapshots are unchanged.
The UI caches rendered history, but first rendering and cache rebuilds after a
history/width change still cost time proportional to the displayed transcript.

## Offline validation

Normal tests cover profile/resume compatibility, invalid timeout configuration,
all three provider protocols against silent local HTTP/SSE servers, cancellation,
provider-anchored estimates, compaction boundaries, and transcripts above 65K
rows. No live inference is needed.

Run explicit scale probes with:

```sh
cargo test --release --bin claux large_context_ -- --ignored --nocapture
```

The probes exercise approximately 128K, 1M, and 4M **locally estimated** tokens:
initial/cached token counting, SQLite save/re-save/resume with exact content
comparison, actual Chat Completions request JSON construction/encoding, and
initial/cached transcript rendering. Synthetic repeated service text makes these
repeatable; it is not a model-quality or retrieval benchmark. No credentials,
production session database, external API, or VM is used. Timings are reported,
not enforced as flaky performance thresholds.

A real model trial still needs to verify server-reported token counts, request
acceptance, tool-call round trips, long-prefill behavior, charges, memory use,
and retrieval/repair quality as input length increases. Keep that separate from
Replaybook's ordinary infra-repair scores.

### Local scale results

A release-profile run on the development machine (2026-12-09) produced the
following observations. The two probes ran concurrently, so these are practical
spot measurements, not controlled latency comparisons. The full-history fixture
at the largest size encoded to approximately 22 MB of request JSON.

| Approximate tokens | First estimate | Save | Re-save | Load | Encode request | First draw | Cached draw |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 128K | 97 ms | 4 ms | 2 ms | 1 ms | 24 ms | 52 ms | 0.56 ms |
| 1M | 774 ms | 35 ms | 17 ms | 9 ms | 21 ms | 331 ms | 0.51 ms |
| 4M | 2,680 ms | 151 ms | 60 ms | 33 ms | 67 ms | 1,370 ms | 0.71 ms |

Cached estimates averaged below one microsecond at the timer's reporting
precision. The 4M fixture rendered 293,039 rows without integer overflow.
Database loading above measures active messages only, not complete interactive
session startup or archive loading. Request encoding includes adapter body
construction but not HTTP transfer. No peak-memory or live inference result is
claimed. Debug builds were substantially slower; use release builds for practical
large-context trials.
