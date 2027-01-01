# Changelog

## Unreleased

The text log, to find what the Live tab does not show well:

- `llamatop log on` keeps the text that goes through the servers. It is off until then. Each message is kept once, however often a program
  sends it again, and is compressed: 41 GB and 772 million lines of real requests took 24 MB. It has a limit (1 GB at first), after which
  the oldest text goes, and stops when the disk is nearly full. `log off`, `log pack` and `log delete` do what they say.
- `llamatop gaps` formats all of it again and lists what probably went wrong: code shown as text, unknown languages, marks of templates,
  broken calls, text that looks different once it is finished. It also reads session files of oh-my-pi, Pi and Claude Code. `--save` and
  `--against` compare two versions of llamatop.
- `x` on the Live tab shows in front of each row which rule made it, and in yellow what looks wrong.

Windows on the Live tab:

- Each session and subagent that is at work has its own window, on all servers that are shown. Their number and places follow the size of the
  terminal: side by side, one above the other, or both, with a column for each server where that fits. Who works has more room than who
  pauses.
- Those without a window have a line below: what they do, for how long, and their last words. A click on it opens it.
- `.` and `,`, `Ctrl-w` with `h j k l`, the wheel or a click choose a window; `Enter` or a click on its title gives it all the room; `v`
  shows everything as one text, as before.
- Each window scrolls on its own. Nothing is rearranged while you look back in one text, and a window in which you look back stays.

Live tab:

- JSON that a tool returns in one long line, and the definitions of the tools, are shown as fields with real line breaks.
- A file with numbered lines that the model reads is shown as what it is, by its name: Markdown with its headings, lists, tables and code,
  and code with its colours to the last line.
- `$a` and `$(…)` of a shell are no longer taken for a formula, which swallowed the `$` and what was between two of them.
- Code without a language gets its colours while it is written, and its heading stands before the first line. A file name in a sentence
  before it no longer decides the language.
- Titles, the outline and the footer leave out whole words if there is no room, and name the program instead of its HTTP user agent.
- Long paths break at a `/`. Fields of a list start behind its mark. Earlier thinking looks like the thinking of now.
- A server without a request so far no longer says that its text is not kept any more.
- Search results show their line numbers in grey and the lines in the colours of the file they come from, also the lines around a hit.
- A diff is recognised between other lines and has one heading. Diffs and edits of Markdown files wrap, and code blocks in them do not
  break them up. An edit has no extra empty row at its end.
- A shell script that is printed keeps its colours to the end. Numbered text files are shown as text.
- Sentences in a block of code without a language wrap.
- Wrapped code has its line number once and breaks at a space where it can.
- Text with several lines in the fields of a tool call is shown as Markdown, and JSON inside a text as fields.
- Sessions whose first line is a note in brackets are named after what follows it.
- With several commands at once, output is no longer shown under a command that it does not fit.
- The language of code without a name is recognised far more often, now also TypeScript, Kotlin, Swift, CMake, TOML, CSS, Lua, Gradle,
  Dockerfiles and assembler. Logs, listings and prose are no longer taken for code.
- Numbered lines are recognised in more forms, such as `*12:`, `+12ab|` and `12#VK|`, with gaps between them, and several files in one
  result have their own languages.
- Edits of oh-my-pi with `§path` and `≔N..M` are shown as diffs.
- Messages of a compiler show the place, the code and the marks below it in colours.
- The language or the path of a tool call also counts if it comes after the code.
- No more crashes on a `$ ` before a wide sign and on an open text whose lines change to another language. A line number of many digits no
  longer makes the program hang.

All tabs:

- What does not fit ends in `…` instead of being cut without a sign: names, titles of panels, settings, tasks. Tables leave out whole
  columns in a narrow window instead of squeezing them, so that the headings and the time of day stay whole.
- The chosen row of a table has one colour instead of a patchwork.
- Overview: in a narrow window the slots show their numbers whole.
- Requests: the waiting times have a line of their own if there is no room. A running request has no `0` for what is not known yet.
- Log: long lines end in `›`. Lines that begin with `WARNING:` or `ERROR:` are coloured and counted as such.
- Config: paths break at a `/`, the reason of an advice goes on below it, and fields without a value say so.
- Context: programs have their names, tool descriptions a colour of their own, and messages show more than their first line. Small shares
  are `<1%` instead of `0%`.
- History: the end of the path is shown, all settings in a small window, and `-m` before the file of the model.
- Runs: the task has most of the room, programs have their names.
- The list of keys (`?`) scrolls in a small window.

## 0.7.0 - 2026-12-31

- Servers on other machines: an SSH tunnel to a llama-server is found by itself, and the server is shown beside the local ones, with its
  text, graphics card, memory, processes and log. Nothing has to be installed there. It is also found if it runs on another port than the
  tunnel leads to, then without its text.
- `libllamatop_copy.so`: a llama-server on another machine that is started with it (`LD_PRELOAD`) passes on the text of all its requests,
  also of those that do not go through the tunnel. For rented containers, where network traffic cannot be read.
- With several servers the tree begins with a line for each of them, and the Live, Context, Runs and History tabs can show all of them
  together. The Overview tab lists them all.
- The helper `llamatop-tap` has changed, as it can read an SSH tunnel now. It needs `sudo setcap` once more.
- Live tab: a command that the model runs shows what it prints while it is running, in a box with the last lines and the time. This works at
  once for Claude Code and OpenCode, and for oh-my-pi, Pi and Kilo after `llamatop --connect omp` (or `pi`, `kilo`). For Codex and others it
  shows the command and how long it has been running.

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
