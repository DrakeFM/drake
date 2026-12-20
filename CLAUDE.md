# Working on Drake with Claude Code

Read [AGENTS.md](AGENTS.md) first. It is the canonical contributor contract and
contains the architecture boundaries, safety rules, focus and binding rules,
validation workflow and where the documentation lives. Do not maintain a second
copy of those rules here.

Drake is named after Frank Drake and the Drake Equation: searching through vast
unknown space for something. Windows Explorer's interaction quality is the
reference, rather than feature parity with another file manager.

When observing the app, always use `--debug` and capture stderr for the whole run:

```sh
DRAKE_LOG=debug target/release/drake --debug /path/to/testbench 2>drake-debug.log
```

A rebuild does not update the installed executable; use the launch path and the
title's build marker to identify what is being tested.
