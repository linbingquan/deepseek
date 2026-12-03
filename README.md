# deepseek

A small, script-friendly CLI for the DeepSeek chat-completions API (and any OpenAI-compatible provider you configure). Streaming by default, reasoning-aware, and safe to use inside pipelines: only the model response goes to stdout, everything else goes to stderr.

## Features

- **Streaming or one-shot** — token-by-token output by default, `--no-stream` for the complete response.
- **Reasoning-aware** — when the model emits `reasoning_content` (or the OpenRouter-compatible `reasoning` field), it goes to **stderr** in dim italic, never touching stdout. Use `--no-thinking` to disable thinking at the request level.
- **Prompt from argument or stdin** — pass it as a positional argument, or pipe it in.
- **Multi-provider** — configure several endpoints in `config.toml` and pick one with `--provider`.
- **Pipe-safe** — the model response is the only thing on stdout; diagnostics, warnings and `--dry-run` output go to stderr. A closed downstream pipe (`| head`) is treated as user intent and exits `0`.
- **Predictable exit codes** — see the table below.

## Installation

```bash
cargo build --release
# binary at target/release/deepseek
```

## Quick start

```bash
export DEEPSEEK_API_KEY=sk-xxxxxxxxxxxxxxxx

deepseek "Explain the difference between HashMap and BTreeMap in Rust"
```

Prompt via stdin:

```bash
cat notes.md | deepseek "Summarize the above"
git diff | deepseek "Review these changes for potential bugs"
```

## Usage

```bash
deepseek [OPTIONS] [PROMPT]
```

If `PROMPT` is omitted and stdin is not a TTY, the entire stdin is read as the prompt. If stdin is a TTY and no `PROMPT` is given, the command exits with an error. Whitespace-only prompts are rejected; the prompt itself is never trimmed (leading indentation matters for Markdown and code).

### Examples

```bash
# Replace the system prompt to steer behavior
deepseek --system-prompt "You are a senior Rust architect" "Review this module"

# Append instructions to the system prompt (repeatable)
deepseek --append-system-prompt "Reply in Simplified Chinese." "Review this module"

# Full response in one shot
deepseek --no-stream "Draft a changelog entry for v0.2.0"

# Disable model thinking at the request level (no reasoning is generated)
deepseek --no-thinking "What does this error mean?"

# Override the model or the provider from the config file
deepseek --model deepseek-v4-pro "…"
deepseek --provider openrouter "…"

# Inspect the effective configuration without sending a request
deepseek --verbose --dry-run "hello"

# Point at an alternate config file
deepseek --config ./my-config.toml "hello"
```

## Configuration

Default path: `~/.config/deepseek/config.toml` (`$XDG_CONFIG_HOME` is honored). If the file does not exist, built-in defaults are used:

| Field | Default |
|---|---|
| provider | `deepseek` |
| base URL | `https://api.deepseek.com` |
| model | `deepseek-flash` |
| API key env var | `DEEPSEEK_API_KEY` |
| system prompt | *(unset — chat has none, -e/describe use built-in)* |
| append system prompt | *(unset)* |

### Config file

```toml
default_provider = "deepseek"
# Whole replacement for the base system prompt (optional). In -e mode this
# overrides the built-in command-only prompt — see the warning below.
# system_prompt = "You are a senior Rust architect."
# Text appended after the base system prompt (optional). CLI
# --append-system-prompt segments are appended after this one.
# append_system_prompt = "Reply in Simplified Chinese."

[[providers]]
name = "deepseek"
base_url = "https://api.deepseek.com"
env_key = "DEEPSEEK_API_KEY"
default_model = "deepseek-flash"
# api_key = "sk-..."   # optional: hard-code instead of using an env var
```

To use another provider, append a second `[[providers]]` block, for example:

```toml
[[providers]]
name = "openrouter"
base_url = "https://openrouter.ai/api/v1"
env_key = "OPENROUTER_API_KEY"
default_model = "openrouter/free"
```

Select it with `--provider openrouter`, or make it the default with
`default_provider = "openrouter"`. Setting both `api_key` and `env_key` is
allowed; `api_key` takes precedence.

`base_url` is normalized: surrounding whitespace is trimmed, and trailing slashes are stripped before `/chat/completions` is appended. If the value already ends with `/chat/completions`, it is used as-is (no duplicate path segment). Empty or slash-only values are rejected at load time. Unknown fields in the config file are rejected with a parse error.

### System prompt

There are three system-prompt inputs, resolved once and applied to all three scenes (plain chat, `-e` command generation, and the `-e` `describe` action):

| Input | Effect |
|---|---|
| `system_prompt` in config / `--system-prompt <text>` | **Replaces** the scene's base prompt entirely. CLI wins over config. |
| `append_system_prompt` in config / `--append-system-prompt <text>` | **Appends** after the base (or its replacement). Config segment first, then CLI segments in the order given; `--append-system-prompt` is repeatable. |

The scene's base prompt is: none in plain chat, the built-in command-only prompt in `-e`, and `EXPLAIN_SHELL_PROMPT` in `describe`. If something is appended with no base (plain chat), the appended text itself becomes the system prompt. Values are trimmed; blank values are ignored. `--show-system-prompt` and `--record` both show/log the **effective** composed prompt.

For example, to make the model reply in Chinese while keeping `-e` output a runnable command, use append rather than replace:

```toml
append_system_prompt = "Think and reply in Simplified Chinese. Keep commands, code, file paths and identifiers unchanged."
```

> **Warning for `-e`:** `--system-prompt` (or `system_prompt`) replaces the built-in "output only a command" prompt. If you replace it, the "command only" guarantee is yours to keep — the model may emit prose and stdout will no longer be pipe-safe. To *add* rules while keeping that guarantee, use `--append-system-prompt` instead.

### Resolution precedence

| Field | Order |
|---|---|
| provider | `--provider` → `default_provider` in config → built-in `deepseek` |
| model | `--model` → `providers[].default_model` → built-in `deepseek-flash` |
| api_key | `providers[].api_key` → env var named by `providers[].env_key` → error |
| system prompt (replace) | `--system-prompt` → `system_prompt` in config → scene built-in |
| appends | `append_system_prompt` in config, then each `--append-system-prompt` in order |

Empty values are skipped during resolution. Empty strings from the config, from environment variables, or from `--model` are treated as "not set" or rejected accordingly.

## CLI options

| Option | Purpose |
|---|---|
| `--system-prompt <TEXT>` | Replace the scene's base system prompt entirely (CLI wins over config) |
| `--append-system-prompt <TEXT>` | Append text to the system prompt; repeatable, applied after the config segment |
| `-e`, `--execute` | Generate a shell command from the prompt, ask before running it (see below) |
| `--no-thinking` | Disable thinking entirely: sends `thinking: {type: "disabled"}`, so no reasoning is generated. Default: thinking is on and reasoning goes to stderr. |
| `--no-stream` | Wait for the full response and print it in one shot |
| `--model <NAME>` | Override the model |
| `--provider <NAME>` | Override the provider |
| `--config <PATH>` | Use an alternate config file |
| `--dry-run` | Print the effective config to stderr, then exit. With `-e`, print the generated command without running it |
| `--verbose` | Print diagnostics (config path, provider, base URL, source chain on errors) to stderr |
| `--show-system-prompt` | Print the effective system prompt to stderr, then continue (in `-e`, shows the generated shell prompt; prints `(no system prompt)` in chat mode when none is set) |
| `--record` | Append each full turn (request + response + reasoning) to a JSONL log in the state directory |
| `--no-record-reasoning` | With `--record`, omit the reasoning text from the log entry |

`--no-thinking` is a CLI flag only; it is never stored in `config.toml`. The legacy `--no-reasoning` and `--stream <BOOL>` flags have been removed. `--system` was renamed to `--system-prompt` (no alias) in this breaking change.

## Execute mode (`-e` / `--execute`)

Ask the model for a shell command in natural language, then run it after confirmation:

```bash
deepseek -e "list all txt files sorted by size"
# Generated (orange on stderr):  ls -lt *.txt
# execute | revise | describe | copy | quit:
```

The menu mirrors aichat: full option names with the first letter highlighted (cyan on a colour terminal), separated by ` | `. Press **Enter** to execute (the default), or the highlighted letter.

- **System prompt**: a strict built-in prompt tells the model to output only a command for the detected shell and OS. `--system-prompt` replaces it entirely (you then own the "command only" guarantee); `--append-system-prompt` adds rules while keeping it. The `describe` action honours the same replace/append spec, using its own built-in explain prompt as the base.
- **Shell detection**: `DEEPSEEK_SHELL` → `$SHELL` (`PSModulePath` / `COMSPEC` on Windows) → `/bin/sh -c` (or `cmd.exe /C`). E.g. `DEEPSEEK_SHELL=/bin/zsh`.
- **Cleaning**: `<think>…</think>` blocks and markdown fenced blocks are stripped; the result is trimmed. Empty output is an error (exit `1`).
- **Streaming**: on by default — reasoning reaches stderr token-by-token while the model thinks, so a long generation does not look like a hang. The command text itself is only shown after generation completes (it is captured from the answer, never streamed to stdout). Pass `--no-stream` to wait for the whole reply instead.
- **Confirmation (TTY)**: `e` runs the command and exits with the command's status; `r` asks for a revision and regenerates (appending your note to the original prompt); `d` makes a second API call to describe the command on stderr, then returns to the same menu; `c` copies the command to the system clipboard and exits; `q` cancels. Ctrl-C also cancels. The command is shown on **stderr** in orange, so stdout stays clean for the command's own output.
- **Clipboard (`c`)**: uses a native platform command — `wl-copy` → `xclip` → `xsel` on Linux, `pbcopy` on macOS, `clip` on Windows. A tool that is missing **or present but failing** (e.g. `xclip` with no `$DISPLAY`) is skipped; if none works, it reports that on stderr without failing the command.
- **Non-TTY**: the command is printed to stdout and **never executed**, so it composes safely: `deepseek -e "list txt files" | sh`. This path is taken unless stdin, stdout **and stderr** are all terminals — so a redirected stderr (e.g. `2>/dev/null`) also disables the menu, never running a command you cannot see.
- **`--dry-run` with `-e`**: still calls the API to generate the command, prints it to stderr, and does not execute.
- **Exit codes**: the executed command's exit code is passed through; see the table below.

The single-key menu and clipboard copy use `crossterm` / platform tools and are enabled by the default `interactive` feature. Build with `--no-default-features` to drop the `crossterm` dependency entirely — the menu then falls back to a line-based `e`/`r`/`d`/`q` prompt (press Enter), and `copy` is not offered. `describe` works in both builds since it reuses the API client.

## Inspecting and recording requests

Two opt-in helpers make it easy to see exactly what the model received and replied — useful when tuning prompts or the built-in shell prompt. Both write to **stderr / a log file only**; stdout stays byte-clean.

- **`--show-system-prompt`** prints the effective system prompt to stderr and then runs normally. In `-e` mode this is the composed prompt (built-in command prompt or `--system-prompt` replacement, with any appends; shell/OS interpolated). In chat mode with no system and no appends, it prints `(no system prompt)` so the absence is explicit.
- **`--record`** appends one JSON line per turn to `<state-dir>/deepseek/requests.jsonl` — the XDG **state** directory (`$XDG_STATE_HOME`, default `~/.local/state` on Linux), not the config directory: a request log is state, not user-editable config. The file is created with owner-only permissions (`0o600` on Unix). Each line contains `ts` (unix seconds), `mode` (`chat`/`execute`), `model`, `system`, `user`, `reasoning`, `answer` (raw response), and — for execute mode — `command`, `action` (`execute`/`copy`/`quit`/`printed`/`dry-run`; a `revise` request is not logged, only the decision on the regenerated command) and `exit`. Add `--no-record-reasoning` to leave the `reasoning` field empty (reasoning is still shown on stderr as usual). Permissions are reset to `0o600` on the file and `0o700` on its directory on every append, so a manual `chmod` will not persist.

```bash
deepseek --show-system-prompt --record -e "list txt files"
# stderr: System prompt: ...
#         execute | revise | describe | copy | quit:
# ~/.local/state/deepseek/requests.jsonl gets one line with system/user/reasoning/answer/command/action/exit

# Inspect recent turns
jq . ~/.local/state/deepseek/requests.jsonl | less
```

Note: prompts may contain secrets; the log is plaintext, so keep the file private and clear it when no longer needed.

## Output conventions

- **stdout**: the model response only (`delta.content` / `message.content`). No reasoning text, no tags, no ANSI colour codes — byte-for-byte safe to `> out.md` or pipe into other tools.
- **stderr**: reasoning/thinking content (dim italic when stderr is a terminal), plus `--verbose` diagnostics, `--dry-run` output, warnings and errors. ANSI colour is emitted **only** here, and only for a TTY.
- **Reasoning**: with thinking on (the default), reasoning is written to stderr and the final answer to stdout. With `--no-thinking`, no reasoning is requested or shown. Streaming and non-streaming produce **byte-identical stdout** for the same model response.

## Piping and redirection

Because stdout carries only the answer, the CLI composes cleanly with Unix pipes:

```bash
# Interactive terminal: answer on screen, thinking in grey on stderr
deepseek "Write a guide to Rust error handling"

# Answer to a file, thinking saved to think.log and echoed back to the terminal
deepseek "Write a guide to Rust error handling" 2> >(tee think.log >&2) > out.md

# Fully silent about thinking; only the answer is produced
deepseek --no-thinking "Write a guide to Rust error handling" > out.md
```

Piping stdout to a reader that closes early (`deepseek ... | head -n 5`) is treated as user intent: the process exits `0` without a broken-pipe error.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | Success (including `--dry-run`, and a closed downstream pipe) |
| 1 | Configuration error, empty prompt (including whitespace-only input) |
| 2 | API key invalid or insufficient permission |
| 3 | Rate limited |
| 4 | Network error, HTTP 5xx or other HTTP error, stdout write failure |
| 5 | Response parsing failure |
| *other* | In `--execute` mode: the exit code of the command that was run |

A closed downstream pipe (for example `deepseek … | head -n 5`) is treated as user-initiated truncation: the process exits `0` without printing an error.

## Development

```bash
cargo build
cargo test
cargo clippy --all-targets
cargo build --release

# Without the single-key menu (no crossterm dependency):
cargo build --no-default-features
cargo test --no-default-features
```
