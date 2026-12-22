<h1 align="center">
  <img src="assets/logo/rowglide.svg" width="96" alt="Rowglide logo"><br>
  Rowglide
</h1>

<p align="center">
  A fast, native desktop viewer for Parquet, CSV/TSV and JSON Lines files.<br>
  Built with Rust, <a href="https://github.com/longbridge/gpui-kit">GPUI Kit</a> and DuckDB.
</p>

<p align="center">
  <b>English</b> · <a href="README-zh.md">简体中文</a>
</p>

---

## Features

- **Open data files instantly**: Parquet files and dataset folders (including Hive
  partitions), CSV/TSV and JSON Lines, plain or gzip/zstd compressed.
- **Browse whole files**: explicit pages with Limit/Offset, sorting, Quick Search
  and typed filters that apply to the complete file, not just the visible rows.
- **Query with SQL**: run read-only DuckDB SQL against `current_file`; results
  stream in batch by batch, with no hidden row limit.
- **Inspect nested values**: open lists, structs and maps in a side panel, and copy
  any cell or selection as plain text or JSON at full precision.
- **Export results**: save a filtered and sorted view or a SQL result as CSV,
  Parquet or JSON Lines.
- **Column statistics**: nulls, distinct values, range, a histogram and the most
  common values of any column, computed over the whole result.
- **Stay responsive**: reading, sorting, filtering and copying run off the UI thread;
  the table is virtualized and memory use is bounded.
- **Feel at home**: light/dark themes, English and Chinese, interface zoom and full
  keyboard navigation.

## Install

Download the file for your platform from the
[Releases](https://github.com/Yousa-Mirage/RowGlide/releases) page. Each release also
includes `SHA256SUMS.txt`.

| Platform | File |
| --- | --- |
| macOS (Apple silicon) | `rowglide-aarch64-apple-darwin.dmg` |
| macOS (Intel) | `rowglide-x86_64-apple-darwin.dmg` |
| Windows x64 | `rowglide-x86_64-pc-windows-msvc.exe` |
| Linux x64 | `rowglide-x86_64-unknown-linux-gnu.tar.gz` |

- **macOS**: open the disk image and drag `RowGlide.app` to Applications. The app is
  not notarized, so allow the first launch in **System Settings → Privacy & Security
  → Open Anyway**, or run
  `xattr -dr com.apple.quarantine /Applications/RowGlide.app`.
- **Windows**: run the executable directly. SmartScreen may warn about the unsigned
  file, and the Microsoft Visual C++ Redistributable (x64) may be required.
- **Linux**: extract the archive and run `rowglide`. Builds target Ubuntu 24.04 and
  use the system's graphics drivers; they are not self-contained AppImages.

### Command line

```sh
rowglide sales.parquet ../exports/orders.csv ~/data/events/
```

Every path opens in its own tab; a folder opens as one Parquet dataset. Relative
paths and a leading `~` are resolved for you. Missing paths are reported in the
terminal and skipped (exit status 1). Started from a terminal on macOS or Linux,
Rowglide returns the prompt at once. Use `--` before a path that starts with `-`;
`--help` and `--version` print without opening a window.

To put `rowglide` on your `PATH`:

```sh
# macOS
sudo ln -sf /Applications/RowGlide.app/Contents/MacOS/rowglide /usr/local/bin/rowglide
# Linux
install -m 755 rowglide ~/.local/bin/rowglide
```

On Windows, rename the file to `rowglide.exe` and place it in a folder on `PATH`.
The Windows build is a GUI program, so terminal messages are shown in the window
instead.

## Opening files

| Format | Extensions |
| --- | --- |
| Parquet | `.parquet`, `.pq`, or a dataset folder |
| CSV / TSV | `.csv`, `.tsv` |
| JSON Lines | `.jsonl`, `.ndjson` |

Text formats may also end in `.gz` or `.zst`. Open files with **File → Open files…**
or **Open folder…**, by dropping them onto the window, from the five **recent files**
on the welcome page, from the command line, or from your file manager (see **Default
app** below). Each file gets its own tab with
separate Browse and SQL sessions; opening a file that is already open switches to
its tab.

- **Parquet datasets**: a folder opens as one table. Shards are read in name order,
  `key=value` folders become partition columns, and every shard must share the
  first shard's columns and types (up to 10,000 shards). Delta and Iceberg tables
  are not supported.
- **Default app**: **File → Make Default App for Parquet, CSV and JSON Lines** changes
  the default on macOS and on Linux desktops (which need `xdg-utils` and
  `shared-mime-info`; run it again after moving the program). Windows lets only you make
  that choice, so there the command opens the Default apps settings page to pick RowGlide.
  To change one type yourself: on macOS, Finder lists RowGlide under **Open With** for Parquet,
  CSV, TSV and JSON Lines files; to open a type with RowGlide on double-click, choose
  **Get Info → Open with → RowGlide → Change All…**. Files opened from Finder while
  RowGlide runs open as tabs in its window. On Windows, each start registers RowGlide
  for these file types for your user account (no administrator rights needed): it then
  appears under **Open with** and in **Settings → Apps → Default apps**, and opens
  Parquet files on double-click if no other program claims them. Start it again after
  moving the `.exe` so the registration follows it.
- **Large Parquet files**: above 1 GiB, Rowglide first asks which top-level columns to
  load and can remember the choice for that file.
- **Row counts**: Parquet row counts come from the file footer and are shown as
  **Source** in the status bar. Text files show no total until a query counts it.

## Browsing

Browse shows one page at a time. **Limit** is the page size (default 1,000) and
**Offset** the zero-based first row; edit them and press **Apply**, or use
**Previous / Next**. Rowglide never truncates a page you asked for, so a page's
memory grows with Limit and row width.

- **Sort**: right-click a column header. Sorting covers the whole file and returns
  to the first page; ties keep the file order. Paging through a sorted view
  continues from where the previous page ended, so the next page of a deep offset
  is about as fast as the first page.
- **Quick Search**: case-insensitive search across all text columns.
- **Filters**: open **Filters (0)** to add conditions on top-level columns. A row
  must match all of them; **+ Or** adds an alternative below a condition, and any one
  condition of such a group is enough (`year < 1999` or `year > 2020`), on the same
  column or another. Conditions are typed: text (contains, starts/ends with, equals, wildcard
  match), integers, decimals, floats, booleans, dates and timestamps (with a date
  picker), and **is null / is not null**. Values are checked against the column
  type before anything runs. Use SQL for nested
  fields and for combinations such as (A and B) or (C and D).
- **Filter by a cell**: right-click a cell and choose **Filter to this value** or
  **Exclude this value** (**Show only null values / Exclude null values** for a null
  cell) to add an exact condition on that column and apply it. Like `≠`, excluding a
  value also drops null rows.
- **Column statistics**: right-click a column header and choose **Column
  statistics** to open a side panel with the row, null and distinct counts, the
  minimum and maximum of numeric and date/time columns, a histogram of numeric
  columns and the ten most common values. In Browse the figures cover every row
  matching the applied search and filters (not only the page) and update when they
  change; in SQL they cover the whole result of the last executed statement, which
  runs again. Hover a histogram bar for its range and count. NaN and infinities are
  counted separately and left out of the range and histogram.
- **Columns**: hide columns from the header menu, select several with Shift or
  Cmd/Ctrl, and restore them from the toolbar.

**Reset** clears search and filters and returns to the first page. While a new page
loads, the current one stays visible; a failed or cancelled request keeps it.

## SQL

Switch a tab to **SQL** and query `current_file`:

```sql
SELECT city, count(*) AS orders, sum(amount) AS total
FROM current_file
GROUP BY city
ORDER BY total DESC;
```

- One read-only statement starting with `SELECT`, `WITH`, `FROM`, `VALUES`, `TABLE`,
  `PIVOT`, `UNPIVOT`, `SUMMARIZE`, `DESCRIBE` or `SHOW`. It runs unchanged, so all
  DuckDB syntax works. This is a viewer, not a sandbox for untrusted SQL.
- **Cmd/Ctrl+Enter** runs the query. Results appear as batches arrive; scrolling
  never re-runs the query. Cancelled or failed queries keep the rows received so
  far, marked **Partial result**.
- The editor completes keywords, DuckDB functions and column names
  (**Tab** or **Cmd/Ctrl+Space**).
- **Help → SQL quick reference** lists searchable, copyable examples.

## Inspecting and copying

Double-click a cell, or press **Enter**, to open it in the inspector. Long text is
shown in full, and nested values open as a tree: the value and its direct children
start expanded, so a list of objects shows each object's fields.

Right-click a cell or an inspector node for **Copy value** or **Copy as JSON**. Copies
use the original value, never the truncated display: full strings, full numeric
precision, `null` for nulls, hex for binary data, and maps as a list of
`{"key": …, "value": …}` entries. Drag or Shift-click to select a range, which copies as a tab-separated table
with headers or as a JSON object of column arrays. Copies are limited to 16 MiB.

## Exporting

**Export** in the toolbar saves the current result to a file as **CSV**,
**Parquet** (zstd-compressed) or **JSON Lines**:

- In Browse it writes every row matching the applied search and filters, in the
  current sort order, not only the displayed page; Limit and Offset are ignored.
- In SQL it runs the last executed statement again and writes its whole result, so
  the file is not limited by the memory or disk budget for displayed results.

All columns are written, including hidden ones. CSV has a header row, and nested values
are written as text; JSON Lines keeps them as JSON arrays and objects. A CSV or JSON
Lines file name ending in `.gz` or `.zst` is compressed accordingly. The file appears
only once it is complete and then replaces any existing file of that name; a failed
or cancelled export leaves no partial file. The source file itself cannot be chosen.

## Text files (CSV, TSV, JSON Lines)

- **Types**: inferred when the file opens, from every row for files up to 16 MiB
  (4 MiB compressed) and from the first 20,480 rows otherwise. If a later value does
  not fit, Rowglide offers to fix it: CSV turns the affected columns into text; JSON
  Lines infers types from every line.
- **Encoding**: detected automatically. Non-UTF-8 files such as GBK are converted to
  a temporary UTF-8 copy; the original file is never changed.
- **Irregular rows**: rows with fewer fields than the header are padded with NULL.
  Fields beyond the header are kept in extra text columns (`column3`, `column4`, …)
  added after the header's; when a wider row turns up later in a large file, Rowglide
  scans the whole file once for its widest row and adds the columns it needs. Nothing
  is dropped, and Rowglide tells you when it pads or adds columns.
  Lines longer than DuckDB's default limit are accepted up to 1 GiB.
- **JSON Lines**: objects become structs and arrays become lists; columns that mix
  kinds of values are read as JSON text. Keys that first appear after the sampled
  lines are not added as columns. Errors name the line where reading failed.

## File info

**File info** opens a side panel for Parquet files and datasets. **Overview** shows the
row count, size, writer and shards; **Schema** lists every column with its type,
Parquet physical type and nullability, including nested fields.

## When a file changes

Rowglide checks open files every three seconds by size and modification time. A
changed file's tab is marked **Changed**: loaded data stays visible, running reads
stop, and new queries wait until you press **Reload file**. This is a best-effort
check, so avoid opening files that another program is still writing.

## Appearance

- **Theme**: follows the system by default; choose Light or Dark from the Theme menu.
- **Language**: English or Chinese, from the Theme menu; the default follows the
  system.
- **Zoom**: the View menu scales the whole interface from 50% to 200% and lists
  common levels.

All three choices are saved for the next launch.

## Updates

**Help → Check for Updates…** asks GitHub for the latest published release
(prereleases are skipped) and compares it with the running version. If a newer one
exists, RowGlide shows its notes and offers **Download and Install**:

- The release file for your platform is downloaded next to the installed program,
  with a progress dialog that can be cancelled or sent to the background.
- The download must match the size and SHA-256 checksum GitHub publishes for the
  release. This catches damaged or incomplete downloads. Releases are not signed, so
  it cannot tell a release that was replaced on GitHub from a genuine one.
- When the download is ready, **Restart Now** swaps in the new program and starts
  it; otherwise it is installed when RowGlide quits. The old program is moved aside
  and removed at the next start; if the swap fails, the old program is put back.

What gets replaced is the `.exe` on Windows, the `rowglide` program on Linux and
`RowGlide.app` on macOS, under its current name: if you renamed it (say to
`RowGlide.exe`), the new version keeps that name. Its folder must be writable by you: an installation in a
protected folder (such as `Program Files`) is offered the release page instead. On
macOS, move RowGlide to Applications before updating; an app opened straight from
the download location runs from a temporary read-only copy and cannot replace
itself.

**Help → Check for Updates at Startup** repeats the check each time RowGlide starts.
It is off until you turn it on; the startup check stays quiet unless a newer release
exists, and nothing is downloaded until you choose to. Requests go to `api.github.com`
and GitHub's download servers with a generic user agent and no data about you or your
files; they use the system's proxy settings and the `HTTPS_PROXY` / `NO_PROXY`
environment variables.

## Keyboard shortcuts

**Cmd** on macOS, **Ctrl** on Windows and Linux.

| Shortcut | Action |
| --- | --- |
| Cmd/Ctrl+O | Open files |
| Cmd/Ctrl+Shift+O | Open a folder |
| Cmd/Ctrl+W | Close the current tab |
| Cmd/Ctrl+F | Open Filters and focus Quick Search |
| Cmd/Ctrl+Enter | Run SQL |
| Cmd/Ctrl+C | Copy the selected cells |
| Cmd/Ctrl+Shift+C | Copy the selected cells as JSON |
| Cmd/Ctrl+= / Cmd/Ctrl+- | Zoom in / out |
| Cmd/Ctrl+0 | Actual size |
| Arrow keys | Move the cell selection |
| Enter / Space | Open the selected cell in the inspector |
| Escape | Close a menu, then a panel, then the selection |
| Tab / Shift+Tab | Move between controls |

## Memory and disk

| Resource | Default limit |
| --- | --- |
| DuckDB working memory | 3/4 of system RAM (at least 512 MiB) |
| DuckDB spill to disk | 2 GB |
| SQL results kept in memory, shared by all tabs | 1/4 of RAM, at most 4 GiB |
| Temporary files: SQL results written to disk and UTF-8 copies of text files | 32 GiB |

When the result memory fills up, older SQL results move to temporary files. CSV, TSV
and JSON Lines files in encodings other than UTF-8 are converted to a UTF-8 copy that
draws on the same disk budget. When the disk budget runs out, the query or the file
fails with a clear error instead of silently dropping rows. Browse pages are not counted in these budgets. The status bar shows
the whole program's memory use.

Override these result and disk limits with environment variables:

```sh
ROWGLIDE_MEMORY_LIMIT_MIB=8192 ROWGLIDE_DISK_LIMIT_GIB=64 rowglide data.parquet
```

Temporary files live in `rowglide/temporary-v1` inside the user cache directory
(set `ROWGLIDE_CACHE_DIR` to move it). They are removed in the background, and
leftovers from a crash are cleaned up at the next launch.

## Development

### Build and run

Requirements: Rust 1.100 or newer and a C++ toolchain (DuckDB is compiled from
source, so the first build takes a while).

```sh
cargo run -p rowglide-app --bin rowglide            # debug build
cargo build --release -p rowglide-app               # optimized build
sh scripts/bundle-macos.sh && open target/RowGlide.app   # macOS app bundle
```

[`just`](https://github.com/casey/just) wraps the common tasks:

| Command | Does |
| --- | --- |
| `just dev` / `just release` | Run a debug / release build |
| `just test` | Run all tests |
| `just lint` | Format the code, then run strict Clippy |
| `just document` | Build the API documentation |
| `just bundle-macos` | Build `target/RowGlide.app` |
| `just icons` | Regenerate app icons from `assets/logo/rowglide.svg` |

### Checks

CI runs these checks on every push to `main`. `just lint` rewrites formatting, so
use the commands below for a read-only check:

```sh
cargo fmt --all -- --check
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items
```

The workspace forbids `unsafe`, `unwrap()` and `expect()`, and every item carries
English documentation.

### Project layout

| Crate | Role |
| --- | --- |
| `rowglide-app` | Executable: command-line parsing, resource limits and startup |
| `rowglide-ui` | GPUI interface: workspace, table, panels, menus and translations |
| `rowglide-core` | Data models, the backend interface, the DuckDB engine and result storage |

Dependencies point one way: app → ui → core, and app → core. Core has no GUI
dependency, and the UI talks to data only through core's `Backend` interface. Run
`cargo doc --workspace --no-deps --document-private-items` for the internals.

### Releases

Pushing a tag `vX.Y.Z` that matches the workspace version builds all four platforms
and publishes a GitHub Release, using the matching section of
[changelog.md](changelog.md) as release notes.

## License

Copyright 2026 Yousa-Mirage. Licensed under the [Apache License 2.0](LICENSE).
