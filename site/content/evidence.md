+++
title = "Inspection Reports"
description = "A reproducible Claux integration test shows when a passing verification result becomes stale."
+++

## When a passing check expires

Linux fixture · 1 January 2027 · [afcc992](https://github.com/ducks/claux/commit/afcc99211fb085fcb218da6beacebdad7cfcb98e)

A managed task must put the word `fixed` in `fixed.txt`. The plan allows one repair. The test drives a real worker with scripted provider replies and runs `grep -q fixed fixed.txt` against the worker’s files.

**First attempt.** The file is missing. The command exits with status 2. Claux passes the observation back to the worker.

**After repair.** The file contains `fixed`. The check exits with status 0. The test confirms that the diff includes the file and the recorded status is `passed`.

**After another edit.** The test changes the file outside the worker. The next status inspection reports `stale`. The earlier pass no longer describes the working tree.

## Reproduce the observation

At the revision above, run the [managed task fixture](https://github.com/ducks/claux/blob/afcc99211fb085fcb218da6beacebdad7cfcb98e/tests/managed_tasks.rs) from the repository root on a supported Linux host.

```sh
cargo test --locked --test managed_tasks verification_repairs_and_invalidates_after_edit -- --exact
```

The fixture uses bypass permissions in a disposable workspace. A companion test checks that plan mode blocks verification. This run measures status handling. It supplies no live model evaluation, independent reviewer, immutable candidate ID or human acceptance record.
