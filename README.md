# Drake

A keyboard-first file manager for Linux, written in Rust and GTK4.

Every hotkey can be rebound. Copies, moves, renames and moves to the trash can
be undone and redone, and an operation interrupted by a crash is offered for
recovery on the next start; permanent deletion asks first and has no undo.
Previews cover images, video, audio, PDF, Markdown, HTML, CSV, office
documents and syntax-highlighted source code. A flat view walks a folder tree
recursively, and git status shows in the status bar and the detail view.

Licensed under either of the [MIT license](LICENSE-MIT) or the
[Apache License 2.0](LICENSE-APACHE), at your option. A binary built with the
default `preview-rich` feature links poppler, which is licensed under the GPL,
so such a binary is distributed under the GPL's terms.

## Before you use it

- Developed and tested on Arch Linux under Wayland. Other distributions and
  compositors are untested.
- Version 0.1: configuration, keymaps and the automation protocol may still
  change between releases.

## Usage

```sh
drake                       # opens your home folder
drake ~/Documents           # opens a folder
drake ~/Documents/notes.md  # opens its folder with the file selected
```

`drake --help` lists all options. `drake --debug` stays in the foreground and
mirrors the log to the terminal.

The optional `draked` service coordinates windows and lets other programs drive
them; closing the last window while operations run hands them to it to finish
in the background. `drake-mcp` is an MCP server on stdio for AI assistants; it
needs `draked` running.

## Install

Needs a Rust toolchain and GTK4. The default build also links WebKitGTK and
poppler-glib for its HTML, Markdown, text, CSV and PDF previews.

```sh
sudo pacman -S --needed gtk4 glib2 wayland gstreamer gst-plugins-base dav1d \
                        webkitgtk-6.0 poppler-glib rust pkgconf base-devel
cargo xtask install          # drake, drake-fsio, desktop file and themes into ~/.local
cargo xtask install-daemon   # optional: draked, drake-mcp and the user service
```

`install-daemon` installs `drake` and `draked` together: a window hands its
running operations only to a `draked` of the same build. `draked` reports a
handed-over operation that fails through the desktop's notification service.

The rest of the previews and integrations use these, each detected at runtime:

```sh
sudo pacman -S --needed gst-plugins-good gst-plugins-bad gst-plugins-ugly gst-libav \
                        pandoc libreoffice-fresh git ffmpeg ffmpegthumbnailer poppler \
                        xdg-utils zoxide adwaita-icon-theme
```

Without `webkitgtk-6.0` and `poppler-glib`, install the lean build instead; it
previews images, SVG, audio and video, and the other formats say what they need:

```sh
cargo xtask install --lean
```

## Uninstall

```sh
cargo xtask uninstall
```

## Test

```sh
cargo xtask test           # unit and integration tests
cargo xtask test-crash     # real helper processes with fault injection
cargo xtask test-wayland   # real windows in a private headless Sway
```

`cargo xtask test-wayland` starts its own headless Sway, so no window appears on
your screen and Sway need not be your desktop. It needs `sway`, `swaymsg` (sway),
`wtype`, `wlrctl`, `grim`, `gdbus` (glib2), `fusermount3` (fuse3) and `wl-paste`
(wl-clipboard) on `PATH`, and `/dev/fuse` for its hung-mount scenarios. An
argument filters the tests by name (`cargo xtask test-wayland transfer`); each
run prints the directory it keeps its records, logs and screenshots in.
