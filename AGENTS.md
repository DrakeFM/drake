# Working on Drake

This is the canonical contributor and agent contract. `CLAUDE.md` is a short
companion; keep shared rules here rather than duplicating them. If other guidance
disagrees, preserve this contract and correct the stale document.

## Project

Drake is a Wayland-native Linux file manager written in Rust with GTK4. Arch
Linux is the primary target; integration follows freedesktop.org conventions.
Windows Explorer's interaction quality is the reference: predictable keyboard
and mouse behavior, responsive browsing, useful previews, and dependable undo.

The GUI earns its place through preview, discovery, visual selection, and undo.
Cooperate with shell tools where their composition and automation are stronger.
Keep user-facing explanations clear and useful, including errors in the window.

Drake is for keyboard-first power users. Keyboard paths stay short, every
hotkey is user-bindable, and power features are not removed to simplify the UI.

## Read first

The design, architecture, protocols and contributor guides live in the wiki,
which is a separate git repository. Clone it next to this one:

```sh
git clone https://github.com/DrakeFM/drake.wiki.git ../drake.wiki
```

Read its design and architecture overview before changing behavior, and the
protocol page of the area you work in (focus, modes, bindings, popups, previews,
file engine). Its contributing pages cover validation and performance
measurement; its Install page lists the dependencies.

Documentation sometimes lags the code. Check the actual code and Cargo features
before claiming a feature is built or missing, and correct the page that is wrong.

## Code map

A Cargo workspace of seven crates under `crates/`. Five of them make up Drake
and build its four binaries; `drake-wayland-tests` holds the real-Wayland
suites and `xtask` the repository tasks (see "Build, run, and validate"):

- `drake` (`crates/drake`): GUI and CLI, with the `gui` feature.
- `drake-fsio` (`crates/drake-fsio`): slim, GTK-free host of the killable helper
  children (probe, listing, stat, walk, mutate, transfer, reversal). Built and
  installed with `drake` and version-locked to it by an ABI hash; without a
  matching one, `drake` runs those children from itself. The build fails if it
  links a GUI library.
- `draked` (`crates/drake-daemon`): optional window coordinator and automation
  service; it finishes the operations a closing last window hands over, so it
  links `drake-fsio` and is installed together with `drake`.
- `drake-mcp` (`crates/drake-mcp`): MCP server on stdio, a client of the daemon
  protocol.

The desktop app works without the daemon.

| Crate | Responsibility |
| --- | --- |
| `drake-core` | Commands, events, state snapshots, effects, scheduler, daemon protocol and client, logging |
| `drake-fsio` | File engine: transfers, mutations, reversal, crash recovery, helper modes |
| `drake` | Window dispatcher, bindings, undo history, jobs, views, focus, popups, previews, configuration, themes |
| `drake-daemon` | Window registry, command routing, jobs handed over by a closing window |
| `drake-mcp` | MCP tools over the daemon protocol |

Dependencies point one way: `drake-core` ← `drake-fsio` ← `drake`,
`drake-fsio` ← `drake-daemon`, and `drake-core` ← `drake-mcp`. Nothing below
`drake` links GTK.

Adapters express actions as `Command`s through the shared dispatcher. `Event`s
report changes and `StateView` exposes state. Keep shared behavior behind this
contract rather than reimplementing it separately in GUI, CLI, or MCP handlers.

## Non-negotiable constraints

### Safe Rust

No `unsafe` in first-party code. A safety comment is not an exception. Use safe
crate APIs, GObject subclass fields, or helper processes as appropriate.
Cargo enforces this with `unsafe_code = "forbid"` for every crate.

### Fail without losing data

Malformed files, invalid CLI/MCP parameters, corrupt configuration, unavailable
mounts, permission errors and full disks must produce actionable errors, not
panic paths or silent success. Data integrity and recovery take precedence over
feature completion. Use `Result` with useful context at fallible boundaries;
unfinished operations report unsupported behavior explicitly.

Do not add `unwrap`, `expect`, `panic!`, `unreachable!`, `todo!` or
`unimplemented!` for input-dependent failures. A local invariant must be
demonstrable from the code, not assumed from a filename, widget lifecycle or
external response. Failing tests may still assert and panic.

Validate input-derived indices, lengths, offsets and counts. Use checked
arithmetic when overflow means invalid input; saturate only when saturation
is semantically correct. Preserve non-UTF-8 paths, respect string boundaries,
reject invalid numeric values, and bound allocation, recursion and traversal.

Worker failure must reach a terminal job state and a useful error. Do not
blindly recover poisoned locks or wrap mutations in `catch_unwind` and continue:
first establish which invariants remain valid and how partial work is recovered.
Every crash or data-loss fix needs a focused regression reproducing its cause.

### Responsive main loop

No I/O on the GTK main loop, including a single `stat` or `read_dir`. Command
handlers declare work and return promptly. Slow work belongs in the existing
effect/job infrastructure, with results folded back into state on the main
thread. Do not add a parallel ad-hoc worker mechanism.

Preserve scheduler priorities, deadlines, cancellation, and stale-result
handling. Capture absolute operands when work is created; later navigation
must not change what an operation acts on. Preserve undo and recovery semantics
when changing mutations.

Bound queued work and realized widgets as well as concurrent workers. Request
viewport work on demand, cancel it when no longer relevant, and release retained
resources. Large in-memory scans and widget creation can stall GTK even without
I/O: slice, cache or move that work through the existing substrate.

### Window lifetime

Closed is a state, set when Drake accepts a window's close. Nothing new starts
from a closed window; late results are dropped by generation; running jobs
finish on the window's parked core.

A stored closure (a signal or controller handler, an action, a timer, a
callback field, an `Rc` closure a component keeps) must not strongly retain its
owner, directly or through its component graph (`downgrade()` /
`glib::clone!(#[weak] …)` where a path closes). Trace the ownership path before
weakening: a capture that forms no cycle may stay strong. Window action handlers
hold no widget strongly at all: the window's action group outlives the window.
The window-identity Wayland test (scenario `components`) checks that a closed window and every component it built are
freed.

### Keyboard, focus and bindings

Focus has two levels: F6/Shift+F6 cycles regions (Ctrl+Tab switches tabs); Tab cycles and wraps within
the current region through `focus::step_focus_within`, and
`focus::contain_modal_focus` keeps Tab and the arrow keys inside a modal dialog.
Read the focus protocol before changing input handling, including capture/bubble
propagation phases.

Keyboard-driven header controls remain focusable and participate in their
region's Tab order. Pointer-only chrome opts out: window min/max/close,
jobs-bar cancel, sidebar row-action popover buttons, preview toolbar toggles,
and path crumbs use `set_focusable(false)`. Read-only preview content (images,
CSV) uses `set_can_focus(false)`. The preview's text documents are the
exception: the WebView and the PDF view take focus on click and are a Tab stop
of the preview region, so a selection can be copied (Ctrl+C) and cleared (Esc);
the WebView also scrolls by key. Modal dialogs and transient popovers have their
own focus scopes.

Bindings:

- Everything Drake does is an action, and every action is bindable, including
  what Drake does inside fields (completion, rename stepping, a field's Escape
  and Enter). What GTK does in a field (caret motion, BackSpace/Delete, text
  selection, clipboard inside the text) is a GTK default and not an action.
- The action catalogue (`catalogue.rs` and `defaults.toml` in the bindings
  module) is the single source of truth for action names and default keys.
- Handlers ask for actions, never for chords; the keymap owns the chords.
  Library code that shows a hint or matches a key by action name uses a
  catalogue action.
- No leader key and no user-visible modes. Internal states are fine where they
  make behavior provable, as long as users can operate Drake without knowing
  them. A held key is a gesture, not a mode.
- Every action is reachable from the core by name (`Command::Action`), under
  the same scope, popup boundary and availability as its keys, so any adapter
  can trigger it without rebuilding the behavior.
- Safety boundaries such as modal focus containment never depend on
  user-configurable bindings.

### Dependencies and visuals

Update the wiki's Install page and the README's install section in the same
change whenever external dependencies change. This includes native-library
crates, subprocess tools, runtime plugin probes, codecs, and loaders required by
newly registered preview formats.

Use the existing semantic theme roles and shared popup components. Consult the
design system before introducing colors, widgets, or interaction conventions.

### Publication

This repository is public.

- Commit only as `HollowPhobos <269428148+HollowPhobos@users.noreply.github.com>`.
- No personal data in code, docs, fixtures, screenshots, logs or commit messages:
  no real names, email addresses, employers, host names or home paths. Test
  fixtures use neutral names such as `/home/user`.
- State decisions as plain rules, never as who decided when.

### Comments

A comment explains why the code is the way it is now. Never narrate
development history in code: no "renamed from", "used to", "after the
refactor". History belongs in commit messages.

## Plans and reviews

A plan is reviewed before code is written. Check it against these points first:

- A change that breaks a written contract (this file, a design or protocol page)
  updates that contract in the same change.
- Gate only what depends on a feature, never general behavior; the lean build
  keeps working.
- Async results carry a unique request id bound to one pending chain. Navigation,
  focus, mode and repeated keys make a result stale, and a stale result changes
  nothing.
- Deferred operations fix their absolute targets and selection version when the
  key is pressed; later navigation never redirects them.
- Every effect has exactly one terminal outcome, including timeout, cancellation
  and never-started.
- State event priority concretely: window capture, region capture, bubble.
- New core commands take a mandatory window id; no `Option` means "the active
  window".
- Security claims match the API's actual guarantee word for word.
- Name exact cost formulas for budgets and limits; counters backing an invariant
  use checked arithmetic and fail explicitly.
- Define the no-op cases (for example Ctrl+C with nothing selected).
- Verification sections list one `cargo test` command per name filter.

Safety-critical file code (reversal, journals, transfers, recovery) needs every
contradiction in its plan resolved as an explicit guarantee before
implementation: process death, blocked I/O, aborted compensation, unknown
outcome, ownership hand-over. Verify each claim against the code by symbol or
line, keep states distinguishable ("filesystem committed" is not "result
applied" is not "cleanup allowed"), and never promise what the code does not
give, such as SIGKILL timing or power-loss behavior.

Extend proven machinery before writing a new state machine. If review rounds
keep adding states, stop and re-check the goal against what the existing engine
already guarantees. Never simplify a protocol by making the user's case slower
or less capable.

A question whose wrong answer makes an operation hit the wrong target (close,
delete, routing) is a safety question, never a lookup.

Claims about runtime behavior that come from reading code are unverified until
a trace run confirms them; say so. GTK event delivery routinely defeats
source-reading conclusions. A new test that passes on the fixed build is a
behavior test; it becomes a regression test only after a counter-run on the
unfixed state fails.

## Build, run, and validate

The build workflow is Cargo plus the repository tasks in `crates/xtask`
(`cargo xtask` lists them):

```sh
cargo xtask check   # every crate and target
cargo xtask test    # unit and integration tests
cargo xtask lint    # rustfmt and clippy, warnings are errors
```

The repository holds Rust and Markdown only, plus the TOML data Cargo and Drake
read. Build steps, test harnesses and tools are written in Rust.

Choose checks relevant to the change; report what actually ran and any limits.
Use `cargo xtask test-crash` for file-operation and recovery changes,
`cargo xtask test-wayland` for GUI behavior, and `cargo xtask deny` for
dependency policy. Do not
claim a gate passes merely because it is documented.

`cargo xtask test-wayland` runs the ignored tests of `drake-wayland-tests` one
at a time in a private headless Sway. It needs `sway`, `swaymsg` (sway), `wtype`,
`wlrctl`, `grim`, `gdbus` (glib2), `fusermount3` (fuse3), `wl-paste`
(wl-clipboard) and `/dev/fuse`; it refuses to start without them.
`cargo xtask test` never needs a compositor.

GUI regression tests must exercise the real entry point and lifecycle, not just
an isolated helper. Cover first entry, repeated switches and relevant resize,
focus, zoom, cancellation or navigation transitions. Inspect the rendered result
with realistic filenames and appropriate narrow/wide layouts. A screenshot,
an automated assertion and a user's acceptance each establish different facts;
record which were checked.

Before a user-facing change goes to a hand test, walk every state of the
widget: empty, valid, each invalid input, edited back, async result pending or
failed. What the UI shows must be what the action then does. Put the decision
logic in a pure function with a unit test per state. Errors use the danger tone
and switch the action off; information uses the `info` tone.

Hand-test steps must be doable by one person with one keyboard and the Drake
window focused. Replace harness-only actions (socket commands, file writes while
a key is held) with a delayed shell command, name the visible confirmation to
watch for, and include a baseline step showing the old behavior. For steps
racing a timer, raise the timer in the test configuration first.

Generate small synthetic fixtures in disposable locations. For external corpora,
record provenance and license, pin a version and verify checksums; keep large
files out of git. Include adversarial inputs relevant to the change.

For hot-path changes, measure before and after in release on a stated fixture,
and record the numbers as the wiki's Performance page describes. Distinguish
command-handler time, worst main-loop turn, completion time and presentation
latency. 16 ms is the perception threshold, not a gate: a turn between 16 and
about 32 ms does not block a change; it becomes a follow-up.

Always run with `--debug` when observing output:

```sh
DRAKE_LOG=debug target/debug/drake --debug /path/to/testbench 2>drake-debug.log
```

Normal launches detach and discard stdout/stderr. `cargo xtask install` copies the GUI,
`drake-fsio`, desktop integration and themes into `~/.local`; a rebuild alone
does not update the installed binary, so check the build marker in the window
title. `cargo xtask install-daemon` installs `draked`, `drake-mcp` and the user service.

Keep changes focused. Update the relevant wiki page when behavior changes, and
distinguish source inspection, automated checks, and manual verification in the
handoff.
