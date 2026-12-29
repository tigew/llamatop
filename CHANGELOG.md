# Changelog

## 0.2.0 - 2026-12-29

- New Live tab: the prompt, the thinking and the answer as text, while they go through the server.
  Markdown, code, LaTeX math, diffs and tool calls are formatted; `f` shows the raw text.
  Code is found by its looks too: without marks, without a language, or cut in the middle.
  Pictures are shown too, sharp in Konsole, kitty and Ghostty.
  It reads the network traffic with a small helper, `llamatop-tap`, that needs a permission once (see the README).
  The server does no extra work for it and needs no setting. `--no-live` switches it off.
- Keys of vim: `j` `k`, `Ctrl-d` `Ctrl-u`, `Ctrl-f` `Ctrl-b`, `Ctrl-e` `Ctrl-y`, `gg` `G`, `gt` `gT`, `h` `l` for the server,
  and on the Live tab `{` `}`, `[[` `]]` and a search with `/` `n` `N`.
- `h` no longer opens the help, `?` does. `PgUp` and `PgDn` go by the height of the screen instead of 15 lines.

## 0.1.0 - 2026-12-28

First release.

- Finds the llama-server processes of the machine, or watches servers by URL.
- Four tabs: Overview, Requests, Log, Config.
- Never sends anything but GET requests, and does not keep an idle server awake.
- Linux only. GPU numbers for NVIDIA cards.
