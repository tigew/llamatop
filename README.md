# llamatop

A terminal dashboard for [llama.cpp](https://github.com/ggml-org/llama.cpp)'s `llama-server`: speed, slots, requests, GPU, memory and logs on one screen.

[![CI](https://github.com/tigew/llamatop/actions/workflows/ci.yml/badge.svg)](https://github.com/tigew/llamatop/actions/workflows/ci.yml)

![The Overview tab: speed charts, GPU and memory, slots and the last requests](docs/overview.png)

- **Nothing to set up.** It finds running servers by itself and reads their address, flags and log from the process.
- **It only watches.** Only GET requests are sent, and an idle server is left alone so that it can go to sleep.
- **Every request.** Tokens, cache hits, wait, speed, draft acceptance and result, taken from the server log.

## Install

Linux only. GPU numbers need an NVIDIA card; everything else works without one.

**Ready-made binary** for x86_64 and aarch64 (glibc 2.35 or newer, such as Ubuntu 22.04):

```sh
curl -L https://github.com/tigew/llamatop/releases/download/v0.1.0/llamatop-v0.1.0-$(uname -m)-unknown-linux-gnu.tar.gz | tar xz
install -Dm755 llamatop-v0.1.0-*/llamatop ~/.local/bin/llamatop
```

**From source**, with Rust 1.89 or newer:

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
| 4 Config | flags, environment, sampling defaults (API keys and tokens are hidden) |

| Key | |
|---|---|
| `1`-`4`, `Tab` | switch the tab |
| `←` `→` | switch the server |
| `↑` `↓` `PgUp` `PgDn` `Home` `End` | scroll |
| `z` | seconds per column in the charts |
| `space` | hold the screen still |
| `r` | read the slots now |
| `?` | help |
| `q` | quit |

![The Requests tab: totals and a table of every request](docs/requests.png)

## Where the data comes from

- **Servers**: `/proc`. A server of another user can be seen, but its environment and log cannot be read.
- **Requests**: the server log, found through the process: `--log-file`, a redirected file, or the systemd journal.
  A server that writes to a terminal or a pipe has no request list; start it with `--log-file`.
- **Slots**: `GET /slots`.
- **Totals since the start**: `GET /metrics`, only if the server runs with `--metrics`.
- **GPU**: NVML, the library behind `nvidia-smi`.

A server given by URL shows its speed and slots, but no request list and no hardware: the hardware panel is always this machine.

## Why slots are not read all the time

`/slots` counts as activity in llama-server: it restarts the timer of `--sleep-idle-seconds` and wakes a sleeping server.
So it is read only while the log, the CPU use or the metrics show work, and never while the server sleeps.
For a server elsewhere without `--metrics` nothing shows that, so idle slots are read once a minute and a request can take
that long to show up. `r` reads them at once.

`/metrics` averages reset at each read. llamatop does not use those, but another reader of them would notice.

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
