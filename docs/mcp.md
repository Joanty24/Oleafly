# MCP server

Oleafly can act as an MCP (Model Context Protocol) server. Any MCP client (Claude Desktop, Claude Code, Cursor, Codex CLI, Grok CLI, and others) can read, edit, search, and compile the project you have open, using the same tools and the same approval prompts as Oleafly's built-in assistant. You do not need an API key in Oleafly for this. The external app brings its own model.

This is useful when you already have a Claude (or similar) subscription and want that chat app to drive Oleafly, without pasting an API key into Settings.

Oleafly can also be the client. Settings → AI Assistant → MCP lists the MCP servers the assistant can use. Add one by hand, bring in the ones you already use with **Import from other tools**, or search the official MCP registry with **Browse registry**. alphaXiv connects from Settings → Integrations with an API key, and the assistant asks you before each alphaXiv call.

## Choose how Oleafly starts

| What you want | Set up once | When the client connects |
|---|---|---|
| Read, search and compile the current folder | Install the [terminal command](cli.md) and configure your client to run `oleafly mcp`. | Works with the app closed. If the same project is already open with MCP enabled, the client uses the desktop tools. Use `--bridge never` to stay in the folder. |
| Choose a library project and use the desktop tools on demand | Enable the desktop server, install the terminal command and copy the **Start on demand** setup below. | `oleafly mcp --bridge launch` reuses Oleafly or starts it in the background. It waits up to 20 seconds and leaves sign-in settings unchanged. |
| Keep the desktop server ready for an HTTP client | Enable the desktop server and **Start Oleafly at sign-in**. Copy the **Already running (HTTP)** setup. | Oleafly starts when you sign in. HTTP alone cannot start a stopped app. |

You can combine sign-in and on-demand startup. Starting in the background
skips session restore and opens no folder. If the app is already running,
the client shares the active desktop project, even when its working directory
is different.

Closing the last window keeps the app running when sign-in is enabled or the
app was started on demand. A pending approval brings the hidden window back.
You can also open Oleafly from the tray or menu bar, or launch it normally
if your desktop has no tray. Choose **Quit**
to stop the server. Disabling MCP also clears its sign-in preference. Quick
capture can still keep the app running through the same login item.

## Enable the desktop server

1. Open **Settings → Integrations → Oleafly MCP**.
2. Toggle **Enable MCP server** on.

The server runs only while the Oleafly application process is open. It listens
on `127.0.0.1` only (this computer), never on the network. When you turn it off
or quit Oleafly, the endpoint disappears. Native project tools remain available
if the renderer window closes while the application process stays active.

Oleafly prefers port `5323` (`http://127.0.0.1:5323/mcp`). If it is unavailable, the server automatically binds another free local port and saves it for the next launch. Settings shows the active URL. Its restart button reuses the current port when possible or selects another free one.

## Connect your client

Under **Connect your apps**, select your client. The connection choice
changes the example only. Copy the example into the client's configuration
and reconnect. Replace any previous `oleafly` entry to avoid duplicates.

- **Start on demand** uses the terminal command and finds the URL and token
  automatically. If the client cannot find `oleafly`, use
  [`mcp config`](cli.md#oleafly-mcp) with `--scope user --bridge launch`
  to print a setup with the full executable path.
- **Already running (HTTP)** uses the live URL and bearer token from
  Settings. In the examples below replace `<token>` and check the port,
  which can differ from `5323`.

### Claude Code

Run one command in a terminal. To start on demand, use

```bash
claude mcp add --scope user oleafly -- oleafly mcp --bridge launch
```

For an already running server, use

```bash
claude mcp add --transport http oleafly http://127.0.0.1:5323/mcp --header "Authorization: Bearer <token>"
```

### Claude Desktop and Cursor on demand

Add this entry to `claude_desktop_config.json` or `.cursor/mcp.json`.

```json
{
  "mcpServers": {
    "oleafly": {
      "command": "oleafly",
      "args": ["mcp", "--bridge", "launch"]
    }
  }
}
```

### Claude Desktop

For an already running server, add this entry to `claude_desktop_config.json`.

```json
{
  "mcpServers": {
    "oleafly": {
      "command": "npx",
      "args": [
        "-y",
        "mcp-remote@latest",
        "http://127.0.0.1:5323/mcp",
        "--header",
        "Authorization: Bearer <token>",
        "--transport",
        "http-only"
      ]
    }
  }
}
```

### Cursor / VS Code

For an already running server, use this entry in `.cursor/mcp.json` or your client's MCP config.

```json
{
  "mcpServers": {
    "oleafly": {
      "url": "http://127.0.0.1:5323/mcp",
      "headers": {
        "Authorization": "Bearer <token>"
      }
    }
  }
}
```

### Codex CLI

With the terminal command on your PATH, use this entry in
`~/.codex/config.toml` for the full desktop tools on demand.

```toml
[mcp_servers.oleafly]
command = "oleafly"
args = ["mcp", "--bridge", "launch"]
startup_timeout_sec = 30
tool_timeout_sec = 300
```

For the standalone folder tools, use `args = ["mcp", "--bridge", "never"]`.
Run `oleafly mcp config --client codex --scope user --bridge launch` to print
an entry with the full executable path. Restart the client after editing its
configuration.

Alternatively, connect to an already running HTTP server.

```toml
[mcp_servers.oleafly]
command = "npx"
args = ["-y", "mcp-remote@latest", "http://127.0.0.1:5323/mcp", "--header", "Authorization: Bearer <token>", "--transport", "http-only"]
```

### Grok CLI

In `~/.grok/config.toml`:

```toml
[mcp_servers.oleafly]
url = "http://127.0.0.1:5323/mcp"
headers = { Authorization = "Bearer <token>" }
```

The `mcp.json` file next to your Oleafly data (shown in Settings) contains the same URL and token if you prefer to script your setup. It is written only while the server is running (mode `0600` on Unix) and deleted when the server stops. Treat it like any other local secret.

## Check the connection and choose a project

Try asking your agent “Which Oleafly project have you selected? If none is selected,
show me my library and wait for me to choose.” A successful connection can
have no selected project.

1. Call `get_status`. If it returns `project_root`, you are working directly
   in that folder. A null `project_id` is normal here. Check the path and
   use `project_map` or `compile`. The remaining steps apply to the desktop
   server only.
2. On desktop, continue if the intended project is already selected. If
   `project_id` is null or points to another project, call `list_projects`.
   Ask the user when the target is ambiguous. If the library is empty, ask
   them to open or create a project in Oleafly.
3. Use the returned `id` as `project_id` in `open_project`, for example
   `{"project_id":"my-paper"}`. This selects the project for this connection
   and may require approval. In read-only mode ask the user to open the
   project in Oleafly, then reconnect.
4. Verify the selection with `get_status` before editing or compiling.
   File tools take paths relative to the selected project.

### Working with multiple agents

Give each agent its own MCP connection. For example, start two clients with
`oleafly mcp --bridge launch`. In one, select the thesis. In the other,
select the paper. Both can now edit `main.tex` and compile at the same time.
Switching focus or selecting another project in one client leaves the other
client's selection alone. Agents sharing one MCP connection share its selection.

- With `launch`, choose a project even if Oleafly is already running. A
  direct HTTP connection, `--bridge always` or a read-only session starts
  with the project reported by the desktop server at connection time, if any.
- Oleafly reuses the project's editor or opens a separate window. Background
  windows stay hidden until needed for approval. Selecting the **same**
  project in two clients gives both access to the same files and editor.
  The library, Notes and app preferences are still shared.
- Wait for pending calls to finish before changing a connection's project.
  A declined or failed selection leaves the previous selection in place.
  If the project closes, calls stop until it is open again. Check
  `get_status` before retrying an edit.

### When an agent finishes

The CLI ends its session when its input closes. After the last session
leaves a project, Oleafly waits about 30 seconds before closing an extra
editor it opened in the background. Selecting the project again during
that time keeps it open. You can also keep a window by revealing it.
Windows you opened yourself stay open.

Cleanup waits for pending changes, approvals and compilations. The window
coordinating the desktop server keeps its project while another project
is in use. Once idle, the tray host can unload its project and stay ready
for the next agent. Choose **Quit** to stop Oleafly.

### Older clients and HTTP sessions

For the simplest setup, use `oleafly mcp --bridge launch` over stdio.
The CLI manages the desktop session for you.

If you connect over HTTP, send the bearer token with every request. Keep
the `Mcp-Session-Id` response header from `initialize` and return it with
subsequent requests. Send `DELETE` to the same URL with both headers when
finished. Sessions expire after 30 minutes without requests.

Older HTTP clients that ignore the session header can use one dedicated
HTTP/1.1 connection per agent. Run `initialize` on that connection and
keep it open for all tool calls. Closing the connection ends its implicit
session. If your client pools connections or opens a new one per request,
use the CLI or send the session header. Oleafly never infers an agent's
project from the shared bearer token.

## What the tools can do

The MCP tool list is registered from the same tool objects as the in-app
assistant, so names, descriptions, and schemas stay in lockstep. File reads,
listing, and search execute in Rust. File writes, replacement, creation,
renaming, and deletion use the renderer coordinator while a window is active so
dirty editor buffers cannot overwrite an external change. A window hidden
in the tray can still handle these requests. If the renderer disconnects,
only native read tools remain available.

### Orientation

| Tool | What it does |
|---|---|
| `get_status` | Oleafly version, selected project, engine, main document, last compile status and any `failure_reason`. With no available project it returns `project_id: null` and a `next_step`. |
| `list_projects` | Projects in your library (id and name) |
| `open_project` | Select a project by id for this connection. Unavailable in read-only mode. |
| `list_files` | Project file tree |
| `project_map` | Outline, labels, citations, macros, input graph, unresolved refs |
| `search_project` | Search text in the current project |

### Reading

| Tool | What it does |
|---|---|
| `read_file` | Read a project file |
| `get_log` | Last compile log |
| `get_pdf_text` | Text extracted from the compiled PDF |
| `verify_pdf_pages` | Check rendered PDF pages for layout problems, using page images or page text |

`get_pdf_text` and `verify_pdf_pages` read the last PDF Oleafly has. If the last compile failed or couldn't run, the result adds `stale: true` and a `stale_reason`, because that PDF is from an earlier compile or is a partial PDF from the failed one. `get_log` adds the same two fields when the last compile couldn't run, because its log is then from an earlier compile.

### Editing

| Tool | What it does |
|---|---|
| `write_file` | Write or overwrite a file |
| `replace_in_file` | Find and replace within a file |
| `create_file` | Create a file or folder |
| `rename_file` | Rename or move a path |
| `delete_file` | Delete a file or folder |
| `set_main_doc` | Set the compile entry document |

### Compile and figures

| Tool | What it does |
|---|---|
| `compile` | Compile the project to PDF |
| `preview_figure` | Render a figure on its own and return a PNG image |
| `insert_figure` | Insert the last previewed figure into the document |
| `load_image` | Load an image from the project for figure work |

`compile` returns `success`, `errors`, `has_pdf` and `log_tail`. It adds these fields when they apply:

| Field | What it means |
|---|---|
| `diagnostics` | The build's warnings and other diagnostics, without info messages |
| `reason` | The build couldn't run, didn't finish, or needs something outside the source. Tell the user and leave the source alone. |
| `offer` | The kind of fix Oleafly is offering the user, such as `tex-missing` or `typst-version-missing` |
| `stopped` | The compile was stopped on request |

`preview_figure` and `insert_figure` work in LaTeX and Typst projects. A LaTeX figure is TikZ code that compiles in a small standalone document, and `insert_figure` wraps it in a `figure` environment. A Typst figure is Typst markup, such as a CeTZ canvas or a fletcher diagram, rendered with the project's Typst version. Packages from `@preview` load the same way they do in a normal Typst compile. `insert_figure` wraps the code in `#figure`, puts the label after it, and moves the figure's `#import` lines above it. In a Markdown project both tools return an error and change nothing. `load_image` works in every project.

### App

| Tool | What it does |
|---|---|
| `toggle_theme` | Toggle light / dark mode |

### Skills

| Tool | What it does |
|---|---|
| `list_skills` | List installed skills with id, name, description, phase, tier, and whether they are enabled |
| `load_skill` | Load one skill's full instructions, its folder path, and its file list |
| `read_skill_file` | Read a reference or script from a skill folder |

### Notes

These appear only while Notes is switched on in Settings > Experimentation.
They work on your knowledge base, so they don't need an open project. A note is
named by its id or its link id, as `list_knowledge_notes` and `search_notes`
return them.

| Tool | What it does |
|---|---|
| `list_knowledge_notes` | Notes newest first, with id, link id, title, tags, linked project and a summary. Filter by tag or project |
| `search_notes` | Search every note. All words must match, and the query takes `"exact phrase"`, `-word`, `tag:name`, `title:word` and `project:<id>` |
| `read_note_by_id` | Read a note as Markdown with its front matter |
| `today_note` | Read today's daily note, or say there isn't one yet |
| `list_note_tasks` | Checkbox tasks across your notes, open ones by default, with the note and line they're on |
| `note_backlinks` | The notes that link to a note, with the text around each link |
| `create_note` | Create a note. Oleafly shows you the title, tags and text and asks first |
| `append_to_note` | Add Markdown to the end of a note, or to today's note (created from your daily note settings if needed, once you approve it) |
| `edit_note_section` | Rewrite the part of a note under one heading, or add to the end of it |

`append_to_note` and `edit_note_section` never write the file themselves. The
change shows up in the note as a suggestion, the same way the in-app assistant's
edits do, and nothing is saved until you accept it. If the note is open, the
suggestion appears there right away. If it's closed, the suggestion waits and
appears the next time you open the note, and until then the note shows a mark
in the Notes library and on Home. This holds under every approval policy.
Reads return the text you see in the editor, unsaved typing and waiting
suggestions included, so an agent's next edit lines up with it.

Note text is returned as untrusted data, because an agent should never follow
instructions it finds inside a note. Notes shared through a collaboration
server can be read but not changed. Read-only mode removes `create_note`,
`append_to_note` and `edit_note_section`.

## Skills over MCP

An external agent connected over MCP gets the same three skill tools the
built-in assistant uses: `list_skills`, `load_skill`, and `read_skill_file`.
They work without opening a project first, so a client can call `list_skills`
right after connecting. Unlike the file-editing tools above, they also stay
available with no Oleafly renderer window connected. A client sees every valid
skill whatever its switch says in Settings: the `enabled` and `projectEnabled`
state governs which skills Oleafly's own assistant loads by itself, not what an
external client is allowed to read. See [Skills](Skills.md) for the skill
format and the bundled research pack.

Some agents read their skills straight from a local folder instead of calling
tools. For those, the other route is the "Share skills with other agents on
this computer" setting in Settings → AI Assistant → Skills. It symlinks every
valid Oleafly skill into that agent's own `skills/` subfolder (`~/.claude/skills`,
`~/.codex/skills`, `~/.agents/skills`, `~/.cursor/skills`, or
`~/.gemini/skills`, whichever of those already exist on this machine), so a
skill written once in Oleafly is available from disk with no MCP connection
involved. Turning the setting off removes the symlinks again.

## Approvals and safety

Your MCP client (Claude Desktop, Claude Code, and others) already asks you to approve tool use on its side before it ever calls Oleafly. Oleafly's own approval is a second, deeper gate that shows the actual change, and it is the one that still protects you after you click "Always allow" in the client. Choose how much of it you want with the **approval policy** in Settings:

- **Confirm every change** (default): every write, rename, and delete asks first. An approval strip in the bottom right corner of the Oleafly window names the request, such as "File change approval · MCP client", with Decline and Approve, and a changed file opens in the editor at its first change. The arrow on the strip shows the whole request.
- **Auto-approve edits, confirm deletes**: writes and renames apply immediately while an Oleafly window owns the renderer session. Deletes still ask on the strip. **Always allow this session** in the strip's … menu turns this on for the rest of the session.
- **Trust this connection**: mutating tools do not prompt, but still require an active Oleafly renderer to enforce the policy. Use this only when you trust the client and its own approval controls.
- **Read-only mode** (separate toggle) removes mutating tools from `tools/list` entirely, so an external app can read and compile but never modify files, whatever the policy.
- **Notes**: changes to an existing note always arrive as suggestions you accept or reject in the note, whatever the policy. Creating a note asks first unless the policy is **Trust this connection**.
- **Bearer token**: 256-bit random value stored in authenticated encrypted
  local storage under `~/.oleafly/`. `get_config` never sends the token to the
  webview. Only Settings connection info exposes it while the server is
  running.
- **Localhost only**: bind address is `127.0.0.1`. Requests with a browser `Origin` header are rejected, and `Host` must be loopback.
- **Project paths** are relative to the connection's selected project. File tools cannot override the selection by passing a different project ID.

### Why claude.ai in the browser cannot connect

A cloud chat service cannot reach `127.0.0.1` on your machine. Use **Claude Desktop** (or Claude Code, Cursor, etc.) instead. Do not tunnel the MCP port to the public internet: that would let anyone with the URL edit and delete your local project files.

## Troubleshooting

| Symptom | What to try |
|---|---|
| No `list_projects` tool | Check `get_status`. If it returns `project_root`, the client is serving a folder directly. Use `--bridge launch` for the desktop library. |
| No `open_project` tool but `list_projects` works | In read-only mode, open the project yourself in Oleafly, reconnect and check `get_status`. |
| Empty tool list right after launch | The app registers tools a moment after startup. Retry `tools/list`. |
| Port changed from `5323` | The preferred port was unavailable, so Oleafly selected a free one. Copy the live URL from Settings. |
| HTTP 400 on a project tool | Initialize on the same connection, return the session header, or use the CLI over stdio. |
| HTTP 404 for a session | Reconnect and verify the project with `get_status` before retrying. An invalid ID never falls back to another project. |
| HTTP 401 | Token mismatch (e.g. after Regenerate). Copy the new token into the client. |
| HTTP 403 | Client sent an `Origin` header or a non-loopback `Host`. Use a native MCP client, not a browser tab. |
| Call timed out | Each tool call waits up to **5 minutes** (300 s) for compiles or for you to click Approve. Approve or reject pending cards, or retry. A compile can take longer, up to an hour for a Quarto or Calepin notebook. It keeps running in Oleafly after the call times out, and tools that need the Oleafly window wait behind it, so let it finish before you retry. |
| Tool requires an active window | The tool mutates state or needs UI context. Open an Oleafly window and retry. Only bounded read-only file tools remain available without the renderer. |
| Cannot connect to the desktop server | Check **Enable MCP server**. For automatic startup, use the sign-in option or configure a stdio client with `--bridge launch`. Allow at least 30 seconds for client startup. |
| Sign-in is unavailable | Use an installed desktop build. Development builds, isolated data directories and Flatpak do not register a login item. |

## Non-goals (for now)

MCP resources, prompts, SSE push notifications, per-tool enable toggles, multi-window routing and tunnel support are not in this release.
