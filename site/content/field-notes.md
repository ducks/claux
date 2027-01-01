+++
title = "Field Notes"
description = "Notes from the Claux terminal, including Windows key releases and a draft that stays editable during tool calls."
+++

## One tap, two rows

A [Windows report](https://github.com/ducks/claux/issues/51) gave us a useful clue. The highlight passed through the middle row before stopping on the third. The same thing happened with arrow keys and with **j** and **k**, across three terminals.

The home screen handled both halves of a keystroke. A press moved the cursor. Releasing the key moved it again. Worse, pressing Enter could open a naming prompt and releasing Enter could submit it.

The [home screen fix](https://github.com/ducks/claux/commit/b36435a) discards releases before choosing which screen receives the event. Held keys can still repeat. Regression tests replay the event pairs on Linux. Native Windows confirmation remains open.

## Keep the draft

Typing while a tool runs used to put the next message at risk when the turn ended. [Continuous input](https://github.com/ducks/claux/commit/e18a2e8) keeps the draft and cursor in place. You can wait for the response or press Enter to steer the current turn.

Both changes are on the development branch after the December 28 release. Check [Releases](https://github.com/ducks/claux/releases) for packaged builds.
