# mcp manager (`mcpm`)

A small CLI that manages local MCP (Model Context Protocol) servers on macOS.
Instead of hunting for folders and opening many terminals, keep every server in
one config file, start/stop them with one command, and inspect their tools and
logs from the shell.

Written in Rust as a single static binary — no Python, no runtime dependencies.

## Install

With [cargo](https://rust-lang.org/tools/install):

```bash
cargo install --path .
```

This installs the `mcpm` command. To upgrade after pulling changes, run the
same command again. Prebuilt release binaries are attached to the GitHub
releases page once available.

## Configuration

Servers live in `~/.mcpm/servers.yaml`:

```yaml
servers:
  filesystem:
    command: npx
    args: ["-y", "@modelcontextprotocol/server-filesystem", "/Users/me/projects"]
    transport: stdio
  my-api:
    command: python
    args: ["server.py", "--port", "8123"]
    cwd: ~/code/my-api
    env: { API_KEY: "abc" }
    transport: http
    url: http://localhost:8123/mcp
```

Each entry has a `command` and `args`, an optional `cwd` and `env`, and a
`transport` of `stdio` or `http` (http entries also need a `url`). `~` is
expanded in paths. State (pids, log locations) is kept separately in
`~/.mcpm/state.json`, and logs in `~/.mcpm/logs/<name>.log`.

## Usage

```bash
mcpm ls                 # table of all servers: name, transport, status, PID
mcpm up my-api          # start one server detached, logging to ~/.mcpm/logs/
mcpm up my-api staging  # start with a runtime parameter (this run only)
mcpm up --all           # start every configured server
mcpm down my-api        # stop one server (SIGTERM, then SIGKILL after 5s)
mcpm down --all         # stop every running server
mcpm tools my-api       # list a server's tools (name + description)
mcpm logs my-api        # print the last 50 lines of a server's log
mcpm add                # register the MCP server project in the current folder
mcpm add --opencode     # register here and also add to OpenCode's config
mcpm add --claude       # ...and/or --claudecode for Claude Code
mcpm edit               # edit the config in your editor
```

### Adding a server

`cd` into the folder of an MCP server project and run `mcpm add` — no manual
config editing required. `add` looks for a project marker in the current
folder and infers how to launch it:

- **Python** (`pyproject.toml`): an `mcp`/`fastmcp` dependency marks it as an
  MCP server; the command comes from a top-level `*.py` file that runs a
  server (`__main__` guard), or from `[project.scripts]` (`uv run <script>`).
  When a launch file calls `mcp.run(transport="streamable-http" | "sse",
  port=...)`, the entry is registered as an **http** server with the detected
  port (`url: http://127.0.0.1:<port>/mcp`, or `/sse`); otherwise it's `stdio`.
- **Node** (`package.json`): an `@modelcontextprotocol/*` dependency marks it
  as an MCP server; the command comes from `bin`, `main`, `dist/index.js`, or
  `npm start`.

If several launch commands are possible you get a numbered choice (http ones
are annotated); `--yes` picks the http-marked candidate when there is exactly
one, and errors cleanly when the choice is genuinely ambiguous.

The server name defaults to the (sanitized) folder name — override it with
`mcpm add <name>`. The entry's `cwd` is the folder you ran the command in.
Detection is a best guess — tweak anything it got wrong with `mcpm edit`.

`add` shows the proposed entry and asks before writing:

- `y` — write it to `~/.mcpm/servers.yaml`
- `n` — cancel, nothing changes
- `e` — write it, then open the file in your editor to tweak it

`--yes` (`-y`) skips the prompt for scripting; a name collision with `--yes`
is a clean error (without it, you can overwrite or rename). The write is a
targeted edit that preserves every comment and byte you already have, and it
is validated before being kept.

`mcpm edit` remains the manual route: it opens `~/.mcpm/servers.yaml` in
`$EDITOR` when that variable is set; otherwise, on macOS, the file opens in
**TextEdit** (a GUI window — save with Cmd+S to apply changes).

`mcpm ls` verifies each recorded PID and silently cleans up stale entries, so
it always reflects what is actually running.

Parameters given after the server name (`mcpm up <name> <param>`) are appended
to the server's `args` **for that launch only** — they are never written to
`~/.mcpm/servers.yaml` or to the state file. Handy for values that change per
run, such as a port, an environment name, or a project folder. Use `--` to
pass parameters that begin with a dash.

#### Adding to other apps

`mcpm add` can mirror the same server definition into other apps' MCP
configs. The flags are long-only and combinable: `--opencode`, `--claude`
(Claude Desktop), `--claudecode` (Claude Code).

Run inside a server repo, `mcpm add --opencode` writes `~/.mcpm/servers.yaml`
and the app config — the confirmation preview lists every file that will be
touched, and `--yes` covers both. From any other folder, `mcpm add <name>`
with a flag copies an already-configured server into the app config(s) only,
leaving `servers.yaml` untouched; an unknown name is a clean error. (A
detectable project in the current folder always registers normally.)

Where the entries land:

- **OpenCode** — `~/.config/opencode/opencode.json`, under `mcp.servers`:
  local entries are `{type: "local", command, cwd?, environment?}`, remote
  entries `{type: "remote", url}`.
- **Claude Desktop** — under `mcpServers` of
  `~/Library/Application Support/Claude/claude_desktop_config.json`: stdio
  only, `{command, args, env?}`. An http server is rejected with a clean
  error before anything is written — that file takes no URL entries, and
  remote servers belong in Claude Desktop's Connectors UI.
- **Claude Code** — `~/.claude.json` (the file `claude mcp add --scope user`
  writes to), under top-level `mcpServers`: the same stdio shape, remote
  entries `{type: "http", url}`.

Claude Desktop and Claude Code have no native `cwd` field, so an entry with
a `cwd` becomes `sh -c "cd '<cwd>' && exec ..."` (with POSIX quote
escaping); OpenCode gets the native `cwd`. `env` is written only when
non-empty.

All writes merge, never regenerate: a same-name entry is overwritten, every
other key and entry is preserved, and a missing file is created from `{}`. A
corrupt file fails cleanly and is left untouched. On success each write
prints `Added '<name>' to ...`. `servers.yaml` goes first, then the app
configs in order opencode → Claude Desktop → claude code; if a later write
fails, the error names what was already written.

### Listing tools

`mcpm tools <name>` opens a temporary MCP session with the official Rust MCP
SDK ([rmcp](https://github.com/modelcontextprotocol/rust-sdk)):

- **http** servers are contacted at their configured `url`.
- **stdio** servers are spawned as a child process for the duration of the
  call, queried, and shut down again.

Failures (connection refused, missing command, timeouts) are reported as clear
one-line errors.

### A note on stdio servers

A stdio server cannot stay alive without an MCP client holding the pipe open,
so `mcpm up <stdio-server>` prints a warning and suggests wrapping it in an
http bridge such as [`mcp-proxy`](https://github.com/use-unchained/mcp-proxy)
or `supergateway`, e.g.:

```yaml
servers:
  filesystem:
    command: npx
    args: ["-y", "mcp-proxy", "--port", "8989", "--", "npx", "-y",
           "@modelcontextprotocol/server-filesystem", "/Users/me/projects"]
    transport: http
    url: http://localhost:8989/mcp
```

## Development

```bash
cargo test              # run the test suite
cargo run -- ls         # run the CLI directly
```
