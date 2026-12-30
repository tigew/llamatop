# Changelog

## 0.6.0 - 2026-12-30

- A tree at the left of the Live, Context, Runs and History tabs: programs, their sessions, and the subagents in those, each with what it is
  doing. The tab shows only the part that is chosen. `t` goes to the tree, `T` hides it.
- The history file also keeps the name of the program and the ids of its session and subagent.
- Fixed: on the Runs tab a request could be listed twice, or with the times of another one, if the next one began right after it or if the
  server took long to start.

## 0.5.0 - 2026-12-30

- New Runs tab: the requests of one task together, with a timeline of when each of them waited, read, thought, wrote and called tools,
  and which other request it waited for. `Enter` shows its text on the Live tab.
- Live tab: edits are shown as a diff while the model writes them.
- Config tab: advice on settings that do not fit what the server is used for, with the numbers behind it.
- History tab: how often servers start, how long the loading takes, and what a longer idle time would save.

## 0.4.0 - 2026-12-30

- New Context tab: what fills the context, what came from the cache, and at which place a prompt changed so that it had to be read again.
  The Live tab marks such requests with `↻`.
- New History tab: read and write speed of each model with each of its settings, kept in `~/.local/share/llamatop/history.jsonl`.
  Only numbers and flags are written. `--no-history` switches it off.
- Notifications: a long answer is finished, a server crashed or hangs, VRAM or RAM is nearly full, a model repeats itself.
  `a` or `--no-notify` switches them off, `--notify-after` sets how long an answer has to take.
- A warning when a model repeats itself, or calls the same tool three times in a row.
- Live tab: `c` copies code, `y` a message or answer, the right mouse button what is under it, and `S` saves the conversation as Markdown.
- Tool calls in the XML forms of Qwen, GLM, DeepSeek, MiniMax and others are laid out as fields, like those in JSON.
- Fixed: the request list of a server stayed empty if llamatop saw it before it had made its log file.

## 0.3.0 - 2026-12-29

- Live tab: an outline of all requests and their parts, a scroll bar that shows them, and words, lines and time for each part.
- Long lines of code are no longer wrapped, but scroll sideways (`H` `L` `0` `$`). `w` wraps them. The Log tab scrolls sideways too.
- Live tab: the marks of chat templates (`<|im_start|>`, `<|channel|>`, `[INST]`, …) become headings, for the templates of all common models.
- Mouse: wheel, scroll bars, tabs, servers, outline and the keys in the last line. `m` or `--no-mouse` leaves it to the terminal.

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
