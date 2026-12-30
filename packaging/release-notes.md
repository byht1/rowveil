Rowveil 0.5.7 **encrypts the saved passwords** (DPAPI on Windows, the Keychain on macOS, the Secret Service on Linux) and lets AI tools **add connections** through MCP. It also has 0.5.6 (the **MCP server**: AI tools query your databases without seeing the passwords), 0.5.5 (the ▶ run marker in the SQL console is **easy to see** again), 0.5.4 (**select and copy part of a Redis console result**), the fix of 0.5.3 (a crash when you delete a Redis key) and everything from 0.5.2: the ▶ marker that runs **one SQL statement from several**, **readable Redis console results** and more. See below for 0.5.1 and 0.5.0, the **new desktop app**.

## Downloads

| System | File | Notes |
|---|---|---|
| **Windows 10/11** | **`Rowveil-Setup-x64.msi`** | Installer. It shows where the program and your data are stored. |
| Windows | `rowveil.exe` | Portable: a single file, no installation. |
| **macOS 11+** | **`Rowveil-macOS-universal.dmg`** | Apple Silicon and Intel. |
| **Linux (Debian/Ubuntu)** | **`rowveil-linux-amd64.deb`** | `sudo apt install ./rowveil-linux-amd64.deb` |
| Linux (other) | `rowveil-linux-x86_64.tar.gz` | Needs Vulkan, xkbcommon and fontconfig; see README.txt inside. |
| Server | `rowveil-server-*` | The web UI for a browser or a server (Windows, macOS, Linux). |
| | `SHA256SUMS.txt` | Checksums. |

## New in 0.5.7

- **Saved passwords are encrypted.** `connections.json` no longer keeps connection URLs as plain text. Windows uses DPAPI: only your Windows account on this computer can decrypt them. macOS keeps the key in the Keychain, Linux in the Secret Service (GNOME Keyring, KWallet); without one (a server, Docker) the key is in `secret.key`, readable by you only. Your existing connections are encrypted at the first start of 0.5.7. A `connections.json` copied from another computer cannot be decrypted: such a connection shows "(cannot decrypt)", enter its URL again.
- **MCP: AI tools can add connections.** The new `add_connection` tool tests a connection URL and saves the connection. The connection is read-only for AI tools until you turn **MCP read-only** off. An open Rowveil window shows the new connection when it gets focus.

## New in 0.5.6

- **MCP server for AI tools.** `rowveil mcp` gives Claude Code, Claude Desktop, Cursor and others access to your saved connections: they list tables, read the schema and run SQL or Redis commands. They never receive the connection URLs and passwords. To set it up in Claude Code: `claude mcp add rowveil -- "C:\Program Files\Rowveil\rowveil.exe" mcp`. The README has the details.
- **New connection setting: MCP read-only.** It is on by default, also for your existing connections, so AI tools can only read data. Turn it off for a connection to let them run any SQL there. A **Read-only** connection is always read-only for AI tools.
- **BigQuery: the SELECT template has a limit.** Right-click a table, **New SQL: SELECT … FROM**: the query now ends with `LIMIT 1000`.

## Fixed in 0.5.5

- **SQL console: the ▶ run marker is easy to see.** It is a filled green triangle again, as before the new desktop app. It was a dim outline.

## New in 0.5.4

- **Redis console: copy a part of a result.** Drag over the result text to select a part, then press Ctrl+C. The copy button and the right-click menu still copy the whole result.

## Fixed in 0.5.3

- **Redis: deleting a key no longer crashes the app.** In 0.5.x, the app closed after you confirmed **Delete key**. Now the key is deleted, its tab closes and the key list updates.

## New in 0.5.2

- **SQL editor: run one statement.** Each statement has a ▶ marker next to its first line. Click it to run only this statement. The rows that run flash briefly. Ctrl+Enter still runs the selection or the statement at the cursor.
- **Redis console: readable results.** JSON values (from `GET`, `JSON.GET`, a hash field and others) are formatted with indents. Multi-line replies such as `INFO` show as lines, without `
`.
- **Redis key search with "*": "Next" is at the top.** During a search, the scan progress and the **Next** button stay above the key list, so you do not scroll down to continue.
- **Redis console: copy a result.** In 0.5.x, the text of a result could not be selected. Each command now has a copy button next to its duration. Right-click a command for **Copy result**, **Copy command** or **Copy command and result**.
- **Updated UI library** (gpui-kit 0.12).

## Fixed in 0.5.1

- **SQL autocomplete: Tab accepts the suggestion again.** In 0.5.0, Tab inserted an indent and closed the list. Now Tab inserts the selected suggestion, as Enter does. Without the list, Tab indents as before.
- **JSON: Collapse and Expand are back.** 0.5.0 did not have them. In the cell dialog and for a Redis JSON value, Collapse folds every block inside the top-level value, so the top-level keys stay visible. Expand opens all blocks.

## New in 0.5.0

The desktop app is drawn on the GPU with [GPUI](https://www.gpui.rs/) instead of a web view: it starts faster and uses much less memory. The features and the look stay the same.

- **A native desktop app.** One process instead of a web view with its helper processes. On Windows: the window is ready in about 0.3 s (0.4.7: about 0.5 s), and the app uses about 100 MB of memory (0.4.7: about 430 MB).
- **The same features**: tables with filters, sorting, editing and export; the SQL console; the Schema tab; Redis; BigQuery; saved queries; the 8 themes.
- **No WebView2 / WebKitGTK.** On Linux the app needs Vulkan instead (see the table above).
- **Updates.** Rowveil 0.4.x and 0.5.x offer this version through the **Update** button in the sidebar footer.

## Before you update from 0.4.x

- Your connections and saved queries stay. The desktop app starts with the default theme and no open tabs: its settings are now in `desktop-prefs.json`.
- The cell editor opens as a dialog in the middle of the window (0.4.x: next to the cell).
- One window per app: "Open in a new window" is not available yet.
- The browser version (`rowveil-server`, Docker) has not changed.

## Where your data is stored

| System | Folder |
|---|---|
| Windows | `%APPDATA%\rowveil\` |
| macOS | `~/Library/Application Support/rowveil/` |
| Linux | `~/.config/rowveil/` |

The folder holds `connections.json` with your saved connections, `saved-queries.json` with your saved queries, and `desktop-prefs.json` with the settings of the desktop app. Passwords are stored as plain text inside the connection URLs.

## Notes

- **The builds are not code-signed yet.**
  - Windows SmartScreen: choose *More info → Run anyway*.
  - macOS: right-click the app → *Open*, or run `xattr -dr com.apple.quarantine /Applications/Rowveil.app`.
