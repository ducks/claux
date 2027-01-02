# Persistent objectives and evidence-bound review

Experimental CLI for small, supervised changes on Linux with working Landlock
ABI V3. One objective has one implementation attempt, one independently
authorized verification attempt and at most one recorded human decision.
Acceptance records a judgment about retained artifacts. The operator separately
owns any application, integration, release or deployment.

## Run the entire example offline

From this checkout, use the pinned shell. Nix and Cargo need their inputs cached
for a fully offline run. The integration test needs loopback sockets, Git, sh
and grep. No credentials or external inference are involved.

```sh
nix-shell --run 'cargo test --locked --test objectives multi_file_regression_review_and_exact_acceptance -- --nocapture'
nix-shell --run 'cargo test --locked --test objectives --test bash_sandbox'
nix-shell --run 'make lint'
nix-shell --run 'make build && target/release/claux task objective --help'
```

The first test is a complete executable example. It creates an isolated home
and clean Git repository with README.md and a second tracked file for a
regression script. It runs actual CLI processes with scripted Chat Completions
responses. The maker changes both files. The source checkout then changes
independently. The test authorizes the saved candidate, inspects both versions
of both files through the second session and attempts a forbidden repair.
It checks that the independent verifier receives no maker claim. The same
grep command returns 1 on the baseline and 0 on the candidate. The new script
returns 0 on the candidate. The test repeats all three commands directly,
records a simulated local acceptance, confirms that the source edit survived,
then modifies a retained file and demonstrates stale acceptance. The temporary
fixture is removed on exit. Production records persist.

## Authorized operator example

Only proceed with explicit authorization for the repository revision, the files,
both provider profiles, disclosure of workspace context and tool results, the
commands, independent review and resource limits. If a hard aggregate budget
is required, enforce it externally before starting. Use an inspected repository
and preconfigured profiles. The following example assumes tracked policy.sh
and test-policy.sh, a bug where policy.sh prints allowed instead of denied for
a blocked input, and an existing test script. Review all original scripts first.

Save this plan outside the repository as a private file. Set PLAN to its absolute
path. Check numbers and criterion numbers start at one, in listed order.

```toml
criteria = [
  "Blocked input produces denied and normal input still produces allowed.",
  "The regression script checks both cases and rejects incorrect output."
]
checks = [
  { target = "baseline", command = "sh policy.sh blocked | grep -qx denied", expected_exit = 1 },
  { target = "candidate", command = "sh policy.sh blocked | grep -qx denied" },
  { target = "baseline", command = "sh policy.sh normal | grep -qx allowed" },
  { target = "candidate", command = "sh policy.sh normal | grep -qx allowed" },
  { target = "candidate", command = "sh test-policy.sh" }
]
```

Review permissions in the existing configuration. The maker needs Read and
appropriate Edit or Write permissions for the two paths. The verifier needs
Read and the coordinator needs permission to execute each listed command.
Detached workers deny interactive requests. Preserve existing deny and ask rules.
No command is authorized solely by appearing in the plan.

```sh
# From the clean project root, with PLAN and both approved profiles configured
claux task objective start 'Fix the blocked policy result and add a regression test' \
  --file policy.sh --file test-policy.sh --acceptance "$PLAN" \
  --model maker --verifier reviewer --timeout 300

# Enter the returned id, also available as objective_id in claux task list
read -r id
claux task objective status "$id"
claux task objective review "$id"
# Wait for awaiting_verification. Inspect both full files, the diff, the
# captured plan and anything its commands could run before continuing.
# Enter the reviewed candidate_id
read -r candidate
claux task objective resume "$id" --candidate "$candidate"
claux task objective review "$id"
# Wait for can_accept. Inspect findings, limitations, check outputs and
# identities. Enter the evidence_id only after reviewing those exact results.
read -r evidence
claux task objective accept "$id" --candidate "$candidate" \
  --evidence "$evidence" --reason 'Reviewed both cases and the regression script'
claux task objective review "$id"
```

To reject instead, when can_reject is true, use the same reviewed IDs and
supply a reason. A rejected candidate and its evidence remain available.

```sh
claux task objective reject "$id" --candidate "$candidate" \
  --evidence "$evidence" --reason 'The new test misses the empty argument case'
```

Use `claux task objective cancel "$id"` while running or awaiting authorization.
Use `claux task attach TASK_ID` for events from either stage. The original task
and SQLite session references remain available in implementation and verification.
The short status command emits compact JSON. Review pretty-prints JSON and
omits duplicated model prose. A successful inspection command only means it
could report status. Check the state and action flags.

## Scope, identity and workspace semantics

* Repeat --file one to eight times. Supply distinct, tracked, existing regular
  files, exact case, slash-separated paths and simple ASCII names using letters,
  digits, dots, underscores or hyphens. Hidden components, aliases such as ./,
  traversal, absolute paths, directories, symlinks and submodules are unsupported.
  The maker may change a subset. At least one file must change.
* The prompt names the authorized paths. The native tool registry allows Read
  plus Edit and Write restricted to exact paths for the maker. Workspace-only
  native containment and the configured permission policy still apply. Read
  can inspect other files in the snapshot. Approval to share that context is
  essential. A final checkpoint comparison rejects any out-of-scope change,
  creation, missing scoped file or unsupported entry. New files and deletions
  would require different preconditions and recovery rules. Commission a new
  objective for a different scope.
* Claux captures the full Git revision and materialized checkout bytes from
  the clean root. The initial checkpoint excludes ignored untracked files.
  Limits are 10,000 files, 4 MiB per file and 64 MiB total per snapshot.
  Baseline files are exported before dispatch and retained separately from
  the editable copy. Source HEAD is never used to reconstruct the baseline.
* The location-independent content ID hashes sorted relative paths, file
  contents, read-only flags and Unix modes with length framing. It excludes
  timestamps, owners, empty directories, ACLs, extended attributes and Git
  history. All regular files in retained copies count, even newly ignored
  files. A bounded, sanitized diff is a preview. Inspect the complete artifacts.
  The full baseline and candidate paths are baseline_path and implementation.cwd.
* No .git directory is copied. Direct Git commands are rejected conservatively.
  History-dependent recipes, including indirect calls in build scripts, are
  unsupported. Audit them before handoff. A shell exit code alone cannot establish
  why a test failed. Inspect diagnostics and avoid ambiguous negative controls.

## What a review binds

The original objective, revision, scope, criteria, normalized plan, task IDs,
session references, configured provider bindings and policy are pinned by
spec_id. The operator authorizes a particular candidate content ID. Claux
copies the verified bytes of that snapshot into a separate verifier workspace.
The verifier starts with empty conversation history. Its Read calls must use
the original relative file_path and an explicit artifact of baseline or
candidate. The two roots have separate native read policies. All scoped files
require nonempty Read results for both versions. A zero-line request cannot
satisfy inspection. Evidence records the first qualifying Read per file and
artifact in `verification.evidence.reads`, including the requested offset and
limit (null when omitted) and the byte count of the returned tool text.
For images that count describes the tool message, excluding image data.
These receipts demonstrate access only. They cannot establish full coverage,
comprehension or correctness. Earlier experimental passes without these
receipts remain historical and cannot support current acceptance.

For each immutable criterion the verifier may return a TaskReport finding.
The original wording and scope are joined by Claux. Example finding for the
first criterion above follows.

```json
{
  "criterion": 1,
  "disposition": "satisfied",
  "observation": "The changed branch returns denied for blocked input.",
  "checks": [1, 2, 3, 4],
  "limitations": "Only the two named inputs were inspected."
}
```

Findings are advisory inspection results. Their references point to planned
checks executed separately after the report. A positive report alone cannot
pass. Unknown, duplicate, malformed, missing or unsupported findings prevent
acceptance. Missing rows are not_evaluated. Only a complete set of satisfied
rows with observations and valid references can reach human acceptance.
partial, inconclusive and not_satisfied require resolution outside the attempt.
A negative check overrides positive findings. The operator can still reject a
fully passing review.

Each of one to eight ordered checks targets one artifact. Repeat a command
for both targets. At least one candidate check is required. The default expected
exit is zero. Exact exit values 0–124 are supported. A string entry remains
a candidate check expecting zero. Shell status and bounded output belong to
verification.evidence.checks. Each row records the target, identity, command,
expectation, observed code, classification, elapsed milliseconds and output
artifact with a digest of the captured text when available. Output paths are
relative to verification.artifacts. Check output is bounded and may be scrubbed.
The digest describes the retained text rather than a byte-for-byte raw stream.

The coordinator uses a fresh, content-checked disposable copy for each command.
Commands run under existing Bash permission evaluation with a tighter Landlock
write boundary for that copy and /dev/null. Shared temporary directories and
the retained trees receive no extra write grant. Commands may write build
products inside their copy. Subsequent checks do not inherit them. Outcomes
distinguish expected_success, expected_failure, unexpected_success,
unexpected_failure, blocked, inconclusive and not_executed. Checks stop at
the first mismatch or unavailable result. A sandbox setup failure cannot count
as an expected test failure.

The evidence_id binds authorization, implementation result, verifier attempt,
session, report, findings and observed checks. Inspection rechecks both task
receipts, artifacts and output digests. Decision records reference those IDs,
the original baseline, rationale, time, review state, findings and limitations.
Authority is an explicit local CLI invocation. There is no authenticated operator
identity or cryptographic proof of authorship. Review assumes trusted local
storage and a cooperative operator. Same-user replacement of all records is
outside this trust model.

## Lifecycle and recovery

| State | Permitted action |
| --- | --- |
| implementing, verifying | Inspect, wait or request cooperative cancellation. Closing the CLI leaves the worker running. |
| awaiting_verification | Review the exact proposed contents and commands, then authorize once or cancel. |
| needs_input, implementation_stopped, verification_stopped | Inspect the question, failure step, events and checkpoint. No automatic replay or repair. |
| verification_failed, blocked, inconclusive | Inspect missing reads, check results and disputed findings. Reject only if can_reject is true. No acceptance. |
| awaiting_human_review | Accept or reject using both IDs. No implicit decision. |
| cancel_requested, cancelled | Check liveness and partial effects. No continuation. |
| accepted, rejected | Terminal. Further decisions and handoffs fail, including identical repeats. |
| stale | Withhold acceptance. Inspect retained records, drift or an interrupted decision. |

The implementation task directory holds objective.json, spec-id.json, the
baseline, authorization.json at handoff and the decision files. Each worker
uses the managed inbox, state, events, task report, per-input result, result
digest and SQLite session. A reserved verifier has a session reference but no
execution. There is one authorized input per stage. The implementation control
lock serializes handoffs, cancellation and decisions. The second worker also
uses its ordinary task lock. Single-use creation, synced temporary files, an
intent digest and no-clobber persistence prevent silent decision replacement.
An incomplete intent or malformed decision fails closed.

Status can resume the operator's inspection after any interruption. The only
safe execution continuation is an untouched reserved handoff. A partially
staged workspace, ambiguous launch or claimed input cannot be automatically
replayed. Generic task send, retry, recover and resume cannot inject follow-ups.
Existing bounded provider request retries still apply. An interrupted worker
may leave partial outputs. Preserve the old ID and inspect effects before any
new objective.

A changed candidate, verifier copy, baseline, plan, task binding, result or
output cannot carry forward a current decision. A historical decision may
remain visible with decision_current and human_accepted false. Restoring exact
bytes and metadata can restore the original relationship. The external plan
file is read once. Editing that source file does not change the stored plan.
There is no editing or supersession of a pinned objective.

### Migration from experimental M0

One-file starts and legacy string checks remain available. New objectives use
schema version 2 and require both labeled reads plus criterion findings. Old
version 1 storage lacks a pristine baseline and decision proof. It is available
for inspection only and cannot be promoted into a verified acceptance.
Ordinary managed tasks, TUI, REPL and provider protocols retain their interfaces.

## Capability audit and limits

| Existing path | Use or gap |
| --- | --- |
| main, cli, session, db, tests/headless_session.rs | Programmatic one-shot and bound SQLite resumption already exist. Explicit workspace binding at creation preserves resume checks for disposable copies. |
| managed, tests/managed_tasks.rs | Reuse detached task slots, control and worker locks, durable inbox receipts, cancellation, structured results, branch-free task directories. Add one objective record and a one-use handoff. |
| query, context, cost, output, api/provider | Reuse turns, paired tool results, compaction, provider stream cancellation, optional accounting and failure classification. No model-specific workflow code. |
| tools/task_report, api/decisions, tests/decisions.rs | Typed tool reports are advisory. The separate typed decision endpoint is optional and cannot confer operator authority. |
| checkpoint, managed/verification, permissions, sandbox, tests/bash_sandbox.rs | Reuse snapshot limits, diffs, acceptance plans and real checks. Extend snapshots with location-independent comparison and regular-file export. Narrow model tools per stage. |
| TUI and REPL | Existing conversations, managed task inspection and interactive approvals remain available. Objective control is CLI-only. |

| Transport | Programmatic start, saved history and independent session | Structured handoff and tools | Accounting and cancellation | Evidence |
| --- | --- | --- | --- | --- |
| OpenAI-compatible Chat Completions | Yes through the engine | Requires working streamed tool calls | Usage and cost optional, local stream cancellation | Two configured fixture providers, separate models, one loopback server |
| OpenRouter chat extensions | Same client lifecycle | Conditional on routed model | Optional usage and cost, local cancellation | Adapter coverage only |
| OpenAI Responses | Fresh engine per role, saved messages and separate response cursor | Responses tool translation | Usage events and cancellation cursor reset | Adapter tests only |
| Anthropic Messages | Fresh engine per role, local history | Native tool blocks | Usage events, local cancellation | Adapter coverage only |
| Standalone decision endpoint | No chat sessions | Typed questions only | Separate HTTP request | Ineligible as a worker |

JSON-schema output is not assumed. A deployment must actually support the
required tool calls. Tool and provider adapters have deterministic coverage.
No production provider has been certified for this workflow.

The pinned Nix shell includes Rust, Git and OpenSSL. Unsupported Landlock
environments fail closed. The model has no shell access, nested agents, MCP,
secret tools or repair authorization. Hook configurations and bypass mode are
rejected. Workers re-resolve pinned bindings and enforce the recorded permission
mode and rules. Changing them can stop execution. An approved command can still
read host files, access networks and cause external effects. Never authorize
untrusted commands, deployment recipes or commands that expose credentials.
Treat retained artifacts as sensitive.

Turn limits are 1–3600 seconds per stage, default 300, plus provider constraints,
configured round and output limits, a 120-second check bound and four shared
worker slots. Startup and handoff have separate overhead. Each retained copy
can consume the snapshot limit, plus check scratch space, logs and SQLite.
artifact_bytes sums visible regular file lengths in both task directories at
inspection time. It excludes SQLite, peak scratch usage and filesystem overhead.
Each stage reports turn duration, model rounds and available usage on completed
receipts. Provider transport retries may add network attempts. Missing cost
is unknown. Aggregate spend, disk, host-read and network limits require external
controls. There is no automatic repair, integration or release.
