# Rowglide user guide

**English** · [简体中文](guide-zh.md) · [Back to README](README.md)

## Install

Download the file for your platform from the
[Releases](https://github.com/Yousa-Mirage/RowGlide/releases) page.

| Platform              | File                                       |
| --------------------- | ------------------------------------------ |
| macOS (Apple silicon) | `rowglide-aarch64-apple-darwin.dmg`        |
| macOS (Intel)         | `rowglide-x86_64-apple-darwin.dmg`         |
| Windows x64           | `rowglide-x86_64-pc-windows-msvc.exe`      |
| Linux x64             | `rowglide-x86_64-unknown-linux-gnu.tar.gz` |

- **macOS**: open the disk image and drag `RowGlide.app` to Applications. The app is
  not notarized, so allow the first launch in **System Settings → Privacy & Security
  → Open Anyway**.
- **Windows**: run the executable directly. SmartScreen may warn about the unsigned
  file.
- **Linux**: extract the archive and run `rowglide`. Builds target Ubuntu 24.04.

### Command line

```sh
rowglide sales.parquet ../exports/orders.csv ~/data/events/
```

Every path opens in its own tab; a folder opens as one Parquet dataset. Missing paths
are reported in the terminal and skipped.

To put `rowglide` on your `PATH`:

```sh
# macOS
sudo ln -sf /Applications/RowGlide.app/Contents/MacOS/rowglide /usr/local/bin/rowglide
# Linux
install -m 755 rowglide ~/.local/bin/rowglide
```

On Windows, rename the file to `rowglide.exe` and place it in a folder on `PATH`.

## Opening files

| Format     | Extensions                             |
| ---------- | -------------------------------------- |
| Parquet    | `.parquet`, `.pq`, or a dataset folder |
| CSV / TSV  | `.csv`, `.tsv`                         |
| JSON Lines | `.jsonl`, `.ndjson`                    |

Text formats may also be compressed, ending in `.gz` or `.zst`. Each file gets its own
tab with separate Browse and SQL sessions; opening a file that is already open switches
to its tab.

- **Parquet datasets**: a folder opens as one table. Shards are read in name order,
  `key=value` folders become partition columns, and every shard must share the
  first shard's columns and types (up to 10,000 shards). Delta and Iceberg tables
  are not supported.
- **Default app**: **File → Make Default App for Parquet, CSV and JSON Lines** changes
  the default directly on macOS and on Linux desktops. On Windows it opens the Default
  apps settings page, where you pick RowGlide.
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
  to the first page; ties keep the file order.
- **Quick Search**: finds values containing the text you type, ignoring case, in all
  **text columns**.
- **Filters**: open **Filters (0)** to add conditions on top-level columns. A row
  must match all of them; **+ Or** to the right of a condition adds an alternative
  below it, and any one condition of such a group is enough. Use SQL for nested fields
  and for combinations such as (A and B) or (C and D).
- **Filter by a cell**: right-click a cell and choose **Filter to this value** or
  **Exclude this value** (**Show only null values / Exclude null values** for a null
  cell) to add an exact condition on that column and apply it.
- **Column statistics**: right-click a column header and choose **Column
  statistics** to open a side panel with the row, null and distinct counts, the
  minimum and maximum of numeric and date/time columns, a histogram of numeric
  columns and the ten most common values.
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
  `PIVOT`, `UNPIVOT`, `SUMMARIZE`, `DESCRIBE` or `SHOW`.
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
use the original value, never the truncated display. Drag or Shift-click to select a
range, which copies as a tab-separated table with headers or as a JSON object of column
arrays. Copies are limited to 16 MiB.

## Exporting

**Export** in the toolbar saves the current result to a file as **CSV**,
**Parquet** (zstd-compressed) or **JSON Lines**:

- In Browse it writes every row matching the applied search and filters, in the
  current sort order, not only the displayed page; Limit and Offset are ignored.
- In SQL it runs the last executed statement again and writes its whole result, so
  the file is not limited by the memory or disk budget for displayed results.

## Text files (CSV, TSV, JSON Lines)

- **Column types**: inferred when the file opens, from every row for files up to 16 MiB
  (4 MiB compressed) and from the first 20,480 rows otherwise. If a later value does
  not fit, Rowglide offers to fix it: CSV reads the affected columns as text; JSON
  Lines infers types from every line.
- **Encoding**: detected automatically. Non-UTF-8 files such as GBK are converted to
  a temporary UTF-8 copy; the original file is never changed.
- **Irregular rows**: rows with fewer fields than the header are padded with NULL.
  Fields beyond the header are kept in extra text columns (`column3`, `column4`, …)
  added after the header's.
- **JSON Lines**: objects become structs and arrays become lists; columns that mix
  kinds of values are read as JSON text.

## When a file changes

Rowglide checks open files every three seconds by size and modification time. A
changed file's tab is marked **Changed**: loaded data stays visible, running reads
stop, and new queries wait until you press **Reload file**.

## Appearance

- **Theme**: follows the system by default; choose Light or Dark from the Theme menu.
- **Language**: English or Chinese, from the Theme menu; the default follows the
  system.
- **Zoom**: the View menu scales the whole interface from 50% to 200% and lists
  common levels.

## Updates

**Help → Check for Updates…** asks GitHub for the latest published release and compares
it with the running version. If a newer one exists, RowGlide shows its notes and offers
**Download and Install**.

## Keyboard shortcuts

**Cmd** on macOS, **Ctrl** on Windows and Linux.

| Shortcut                | Action                                         |
| ----------------------- | ---------------------------------------------- |
| Cmd/Ctrl+O              | Open files                                     |
| Cmd/Ctrl+Shift+O        | Open a folder                                  |
| Cmd/Ctrl+W              | Close the current tab                          |
| Cmd/Ctrl+F              | Open Filters and focus Quick Search            |
| Cmd/Ctrl+Enter          | Run SQL                                        |
| Cmd/Ctrl+C              | Copy the selected cells                        |
| Cmd/Ctrl+Shift+C        | Copy the selected cells as JSON                |
| Cmd/Ctrl+= / Cmd/Ctrl+- | Zoom in / out                                  |
| Cmd/Ctrl+0              | Actual size                                    |
| Arrow keys              | Move the cell selection                        |
| Enter / Space           | Open the selected cell in the inspector        |
| Escape                  | Close a menu, then a panel, then the selection |
| Tab / Shift+Tab         | Move between controls                          |

## Memory and disk

| Resource                                                                    | Default limit                        |
| --------------------------------------------------------------------------- | ------------------------------------ |
| DuckDB working memory                                                       | 3/4 of system RAM (at least 512 MiB) |
| DuckDB spill to disk                                                        | 2 GB                                 |
| SQL results kept in memory, shared by all tabs                              | 1/4 of RAM, at most 4 GiB            |
| Temporary files: SQL results written to disk and UTF-8 copies of text files | 32 GiB                               |

When the result memory fills up, older SQL results move to temporary files. CSV, TSV
and JSON Lines files in encodings other than UTF-8 are converted to a UTF-8 copy that
draws on the same disk budget. When the disk budget runs out, the query or the file
fails with an error. The status bar shows the whole program's memory use.

Temporary files live in `rowglide/temporary-v1` inside the user cache directory
(set `ROWGLIDE_CACHE_DIR` to move it). They are removed in the background, and
leftovers from a crash are cleaned up at the next launch.

## Project layout

| Crate           | Role                                                                     |
| --------------- | ------------------------------------------------------------------------ |
| `rowglide-app`  | Executable: command-line parsing, resource limits and startup            |
| `rowglide-ui`   | GPUI interface: workspace, table, panels, menus and translations         |
| `rowglide-core` | Data models, the backend interface, the DuckDB engine and result storage |
