# llamatop

A terminal dashboard for [llama.cpp](https://github.com/ggml-org/llama.cpp)'s `llama-server`: speed, slots, requests, GPU, memory and logs on one screen.

![The Overview tab: speed charts, GPU and memory, slots and the last requests](docs/overview.png)

- **Nothing to set up.** It finds running servers by itself and reads their address, flags and log from the process.
- **It only watches.** Only GET requests are sent, and an idle server is left alone so that it can go to sleep.
- **The text itself.** What a server reads, thinks and writes right now, without a server setting or a slowdown (needs a permission once).
- **Every request.** Tokens, cache hits, wait, speed, draft acceptance and result, taken from the server log.

## Install

Linux only. GPU numbers need an NVIDIA card; everything else works without one.

**Ready-made binary** for x86_64 (glibc 2.28 or newer, such as Debian 10 or Ubuntu 20.04):

```sh
curl -L https://github.com/tigew/llamatop/releases/download/v0.5.0/llamatop-v0.5.0-x86_64-unknown-linux-gnu.tar.gz | tar xz
install -Dm755 -t ~/.local/bin llamatop-v0.5.0-*/llamatop llamatop-v0.5.0-*/llamatop-tap
```

**From source**, with Rust 1.89 or newer and a C compiler:

```sh
cargo install --locked --git https://github.com/tigew/llamatop
```

## Use

```sh
llamatop                          # the servers of this machine, also ones that start later
llamatop http://host:8080         # also watch a server somewhere else
llamatop -k KEY http://host:8080  # a server that wants an API key (or set LLAMA_API_KEY)
llamatop --snapshot               # print one picture as text and exit
llamatop --help                   # all options
```

| Tab | What it shows |
|---|---|
| 1 Overview | generation and prompt speed over time, GPU, VRAM, PCIe, CPU, RAM, slots, last requests, problems |
| 2 Requests | every request in the log, with totals |
| 3 Log | the live server log, `e` for problems only, `/` to search |
| 4 Config | advice on the settings, flags, environment, sampling defaults (API keys and tokens are hidden) |
| 5 Live | the prompt, the thinking and the answer as text, while they happen |
| 6 Context | what fills the context: system prompt, tools, messages, tool results; what came from the cache, and why not more |
| 7 History | the speed of each model with each of its settings, also from earlier days; how often servers start and what that costs |
| 8 Runs | all requests of one task together, and when each of them waited, read, thought and wrote |

| Key | |
|---|---|
| `1`-`8`, `Tab`, `gt` `gT` | switch the tab |
| `h` `l`, `←` `→` | switch the server |
| `j` `k`, `↑` `↓`, `Ctrl-e` `Ctrl-y` | scroll by a line |
| `Ctrl-d` `Ctrl-u` | scroll by half a page |
| `Ctrl-f` `Ctrl-b`, `PgDn` `PgUp` | scroll by a page |
| `gg` `G`, `Home` `End` | go to the first or last line (on the Live tab `G` follows the text again) |
| `{` `}` | Live tab: the message, thinking or answer before or after; Runs tab: the request before or after |
| `Enter` | Runs tab: show the text of the request on the Live tab |
| `[[` `]]` | Live tab: the request before or after |
| `/`, then `n` `N` | Live tab: search, next and previous match; elsewhere: show only the log lines with this text |
| `Esc` | end the search |
| `t`, then `j` `k` `h` `l` | the tree: choose, fold and unfold; `Enter` goes back to the text |
| `T` | show or hide the tree |
| `H` `L`, `0` `$` | Live and Log tab: sideways, to the start, to the end of long lines |
| `z` | seconds per column in the charts |
| `space` | hold the screen still |
| `c` | Live tab: copy the code on the screen, or the last one before it |
| `y` | Live tab: copy the message, thinking or answer that is marked in the outline |
| `S` | Live and Context tab: save the conversation as a Markdown file in `~/Documents/llamatop` (or `~/llamatop`) |
| `a` | notifications on or off |
| `f` | Live tab: formatted or plain text |
| `i` | Live tab: load pictures from the web, until you quit |
| `o` | Live tab: show or hide the outline |
| `w` | Live tab: wrap long lines of code |
| `m` | give the mouse to the terminal and back, to select text |
| `r` | read the slots now |
| `?` | help |
| `q` | quit |

**Mouse:** the wheel scrolls, and on the lower border it goes sideways. Pull at the text to move it any way. Tabs, servers, scroll bars, the tree, the outline,
requests and the keys in the last line can be clicked. On the Live tab the right button copies the code or text under it. To select text, hold `Shift` in most terminals, press `m`, or start with `--no-mouse`.

![The Requests tab: totals and a table of every request](docs/requests.png)

## The Live tab

![The Live tab: an edit of a file as a diff, while the model writes it](docs/live.png)

The text comes from the network traffic between the server and the programs that use it. The server does not notice, which is
the point: `LLAMA_SERVER_SLOTS_DEBUG` would give the text too, but the server has to prepare it between two tokens.

Reading traffic needs a permission, so a small separate program does it, `llamatop-tap`. Put it next to `llamatop` and run once,
and again after each update of it:

```sh
sudo setcap cap_net_raw=ep ~/.local/bin/llamatop-tap    # or ~/.cargo/bin/llamatop-tap
```

Any program you run can start the helper, so it is limited: it takes the process id of a llama-server that you own, passes on only
the packets of that server's own address, and gives up the permission once its socket is open. The text stays in memory.

- Only for servers on this machine that you own, and only plain HTTP.
- A request that began before llamatop did is shown from that moment on, without its prompt.
- The place in the prompt is an estimate, and only shown if one prompt is read at a time and the log is in reach.
- An answer that is not streamed shows up when it is finished.
- Each part has its own colour at the edge, and its words, lines and time. The outline at the side lists all of them, and the scroll
  bar shows where they are, with `┤` for a new request, `◆` for a match of the search and `✖` for an error.
- The marks of chat templates become the headings of parts, in prompts of the plain completion API and in answers where the server
  let them through: `<|im_start|>`, `<|channel|>`, `<｜Assistant｜>`, `[INST]`, `<start_of_turn>`, `<think>` and so on. It knows the
  templates of Qwen, Llama, Mistral, Gemma, DeepSeek, gpt-oss, GLM, Kimi, MiniMax, Phi, Granite, Command, Hunyuan and most others that
  come with llama.cpp. An unknown `<|mark|>` stays in the text, in grey.
- Markdown is formatted: headings, lists, tables, quotes and links, code in colour for the common languages, LaTeX math as Unicode
  (`x²`, `∑ᵢ₌₁ⁿ`). Tool calls are laid out as fields, with the code in them in colour. `f` shows the text without this.
- Edits are shown as a diff while the model writes them: old lines in red, new ones in green, with line numbers and the changed words
  marked. It knows the patches of oh-my-pi and Codex, unified diffs, and calls with an old and a new text. The old lines come from what
  the model was shown of the file, so they are missing if it never read that part.
- Pictures are shown: those sent to the model, and those a text links to by a full path. They are sharp in terminals with the kitty
  graphics protocol (Konsole, kitty, Ghostty) and made of coloured blocks elsewhere, also in tmux. Pictures on the web are only loaded
  after you press `i`, because an address written by a model can carry data out.
- The text is one long scroll. A request that repeats an earlier conversation adds only its new messages. A long block runs by at a
  speed the eye can follow; `↑` looks back at it, up to 200 requests or 8 MB of text.

## The tree: who is asking

![The tree beside the Live tab: programs, sessions and subagents, and what each of them is doing](docs/tree.png)

At the left of the Live, Context, Runs and History tabs is a tree: the whole system, the programs (Claude Code, Codex, OpenCode, …), their
sessions, and the subagents in those. Each line says what is going on there: waiting for a slot, reading, thinking, writing, calling a tool,
running tools between two requests, or for how long it has been quiet. Choose a line, and the tab shows only that part, from everything down
to one subagent. A session with subagents has a line `main agent` for itself without them.

- Only what goes through this server is in it, not sessions that use another model.
- Claude Code, Codex, OpenCode and Kilo say in each request which session and subagent it is from. oh-my-pi names the session, and its
  subagents are found by the words of the `task` call that started them. Pi and Hermes name nothing, so their requests are put together by the
  conversation they go on with. Two subagents that are started with the same words can then be mixed up.
- On the History tab it has the requests since version 0.6. Older ones are only in the whole system. Names of sessions are text and
  not saved, so sessions from before the last start of llamatop are named by their time.
- On a terminal with less than 106 columns it only shows up while you use it (`t`).

## The Context tab

![The Context tab: a prompt split by kind, and the place where it changed](docs/context.png)

It splits the prompt of a request into system prompt, tool descriptions, messages, thinking, tool calls and tool results, and lists the
biggest messages. The sum is the server's own number, the shares are estimated from the length of the texts.

A server can reuse what it has read only up to the first difference to the prompt before. The tab names that place: a time of day in the
system prompt, a tool that was added, an old message that was removed, or a server that dropped its cache although nothing changed.
When a lot had to be read again, the Live tab says so too, with a `↻` at the start of the request.

It needs the same helper as the Live tab.

## The History tab

![The History tab: one model with three settings, and what differs between them](docs/history.png)

One row for each model with each set of flags, and below it which flags differ and what that did to the speed.

The Starts panel counts how often servers loaded their model in the last 14 days and how long that took. If a model is always stopped
after the same time without work, it also tells how many starts a longer time would have saved. Earlier starts are read from the systemd
journal; of a server with another log only those are known that happen while llamatop runs.

## The Runs tab

![The Runs tab: three tasks of two programs, and the timeline of one of them](docs/runs.png)

An agent sends many requests for one task. This tab puts them together, from the message of the user to the final answer, with the time,
the tokens and the tools they used. Below is a timeline of the chosen run: one bar for each request, split into waiting for a slot,
reading, thinking, writing and calling tools, with a row for what the server did for others at that time. For a request that had to
wait it names the one that had the slot.

It needs the same helper as the Live tab. Without it requests are put together by the pauses between them, and have no names.

## Advice

The top of the Config tab compares the settings with the use of the server: context size and the largest request, slots and how many
worked at once, accepted drafts, the cache, free VRAM, other settings that were faster, cold starts. Each line names the numbers it
rests on. A `➜` is worth a try, not a promise. It needs 20 requests with the same settings.

## Notifications

They come through `notify-send`, or through the terminal if that is missing, unless the terminal with llamatop has the focus:

- an answer that took a minute or longer is finished (`--notify-after SECONDS`). Steps that end in a tool call do not count
- a server crashed, was killed, or does not answer any more. One that was stopped properly is no news
- VRAM or RAM is nearly full
- a model repeats itself: the same words over and over, or the same tool call three times in a row

They name the model and numbers, never the text. `a` or `--no-notify` switches them off.

## Copying

Copied text goes to the desktop (Wayland, or X11 with `xclip` or `xsel`). Over SSH it goes to the terminal, and not every terminal
takes it: kitty and Ghostty do, Konsole does not.

## Where the data comes from

- **Servers**: `/proc`. A server of another user can be seen, but its environment and log cannot be read.
- **Requests**: the server log, found through the process: `--log-file`, a redirected file, or the systemd journal.
  A server that writes to a terminal or a pipe has no request list; start it with `--log-file`.
- **Slots**: `GET /slots`.
- **Totals since the start**: `GET /metrics`, only if the server runs with `--metrics`.
- **Live text**: the network traffic of the server, through `llamatop-tap`.
- **History**: the request list, or without a log the numbers at the end of each answer.
- **GPU**: NVML, the library behind `nvidia-smi`.

A server given by URL shows its speed and slots, but no request list and no hardware: the hardware panel is always this machine.

## Why slots are not read all the time

`/slots` counts as activity in llama-server: it restarts the timer of `--sleep-idle-seconds` and wakes a sleeping server.
So it is read only while the log, the CPU use or the metrics show work, and never while the server sleeps.
For a server elsewhere without `--metrics` nothing shows that, so idle slots are read once a minute and a request can take
that long to show up. `r` reads them at once.

`/metrics` averages reset at each read. llamatop does not use those, but another reader of them would notice.

## What it writes

- `~/.local/share/llamatop/history.jsonl`: for each finished request the time, token counts and speeds, with the name of the model and the
  flags of the server, and the name of the program with the ids of its session and subagent. No text, no addresses, no folders, no keys. `--no-history` keeps it from being written or read.
- A conversation, when you press `S`. Only you can read the file.

## Limits

- No GPU numbers for AMD, Intel or Apple.
- The charts start empty at each launch.
- The request list depends on the wording of the llama-server log. It was tested with llama.cpp from December 2026.
  If it stays empty on your version, please open an issue with a few lines of the log.

## Development

```sh
cargo test
cargo clippy --all-targets
```

## License

[MIT](LICENSE)
