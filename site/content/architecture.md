+++
title = "Under the Hood"
description = "Follow a Claux turn from terminal input through provider streaming, tool approval, checkpoints and local storage."
+++

## One turn, two interfaces

Both the full-screen TUI and the line-oriented REPL feed the same Rust [query loop](https://github.com/ducks/claux/blob/afcc99211fb085fcb218da6beacebdad7cfcb98e/src/query.rs). Claux assembles project context, sends the request through the selected provider adapter and streams the response back. A model can request several tools in a turn.

## Where a command stops

A tool request carries arguments. Claux evaluates permissions before execution. If you redirect a turn, Claux pairs interrupted and skipped requests with results so the next model call can follow what happened.

Permission and filesystem containment answer different questions. Approving an edit lets the action proceed within the configured boundaries. A shell command can still have external effects. Review it before granting access.

## What survives

SQLite stores sessions, including tool calls and results. Compaction shortens the active context while keeping the original messages in an archive. A [turn checkpoint](https://github.com/ducks/claux/blob/afcc99211fb085fcb218da6beacebdad7cfcb98e/src/checkpoint.rs) supports diff inspection and guarded undo. Subsequent edits can block a restore.

## Who checks the work?

A verification plan names commands to run after a response. Chat repairs stay in the same conversation. For a second opinion, a background reviewer can use a separate model profile with read-only tools. Managed tasks are experimental. A model’s review and a command’s exit status are separate observations. You decide whether to integrate the change.
