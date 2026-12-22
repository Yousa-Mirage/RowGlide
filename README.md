<h1 align="center">
  <img src="assets/logo/rowglide.svg" width="96" alt="Rowglide logo"><br>
  Rowglide
</h1>

<p align="center">
  A high-performance native data viewer for Parquet, CSV/TSV and JSON Lines.<br>
  Built with Rust, <a href="https://github.com/longbridge/gpui-kit">GPUI Kit</a> and DuckDB.
</p>

<p align="center">
  <b>English</b> · <a href="README-zh.md">简体中文</a>
</p>

---

![Browsing 50 million rows with a nested value open in the side panel](assets/screenshots/en-hero.webp)

## Install

Download the file for your platform from
[Releases](https://github.com/Yousa-Mirage/RowGlide/releases/latest).

| Platform | File |
| --- | --- |
| macOS (Apple silicon) | `rowglide-aarch64-apple-darwin.dmg` |
| macOS (Intel) | `rowglide-x86_64-apple-darwin.dmg` |
| Windows x64 | `rowglide-x86_64-pc-windows-msvc.exe` |
| Linux x64 | `rowglide-x86_64-unknown-linux-gnu.tar.gz` |

On macOS you can also install with Homebrew:

```sh
brew install --cask yousa-mirage/tap/rowglide
```

Then drop a file onto the window, or choose **File → Make Default App for Parquet, CSV
and JSON Lines** to open data files with a double-click.

See the [user guide](guide.md) for the command line, keyboard shortcuts, format details,
memory limits and more.

## Performance

A 50-million-row Parquet file opens in **26 ms**, and sorting all of it takes
**0.6 s**. With the file open and its first page loaded, the whole app uses
**about 200 MB** of memory.

| Operation | Parquet, 50 million rows (624 MB) | CSV, 10 million rows (529 MB) |
| --- | ---: | ---: |
| Open and read the first 1,000 rows | **26 ms** | **0.42 s** |
| Sort the whole file by a decimal column | **0.62 s** | **1.31 s** |
| Filter: (city A or city B) and amount > 500 | **0.35 s** | **0.45 s** |
| Jump to the last 1,000 rows | **74 ms** | **1.29 s** |
| SQL: group by city with count, sum and average | **0.12 s** | **0.33 s** |
| Column statistics (with histogram and common values) | **0.33 s** | **1.12 s** |

<sub>Rowglide 0.4.0 on an Apple M5 with 24 GB of memory. Median of five runs of the query
engine. Synthetic order data: 9 columns in Parquet including a struct and a list, 7 in CSV.</sub>

## Features

### Quick filtering

Combine typed conditions with **and** / **or**, or right-click a cell to keep or exclude
its value. Filters, Quick Search and sorting cover the complete file, not just the rows
on screen.

![Filtering by two cities and an amount](assets/screenshots/en-filter.webp)

### Automatic column statistics

Nulls, distinct values, range, a histogram and the most common values, computed over
every row that matches the current filters.

![Statistics and histogram of the amount column](assets/screenshots/en-stats.webp)

### Native SQL queries

Run any read-only DuckDB query against `current_file`, with completion for functions and
column names. Results appear as they arrive, with no hidden row limit.

![Aggregating 50 million rows with SQL](assets/screenshots/en-sql.webp)

### And more

- **Many formats**: Parquet files and dataset folders (including Hive partitions),
  CSV/TSV and JSON Lines, plain or gzip/zstd compressed. Text encodings such as GBK are
  detected automatically.
- **Nested values**: open lists, structs and maps as a tree, and copy any cell or
  selection as text or JSON at full precision.
- **Export**: save a filtered view or a SQL result as CSV, Parquet or JSON Lines.
- **At home on your desktop**: tabs, light and dark themes, English and Chinese,
  interface zoom, keyboard navigation and built-in updates.

## Project layout

| Crate | Role |
| --- | --- |
| `rowglide-app` | Executable: command-line parsing, resource limits and startup |
| `rowglide-ui` | GPUI interface: workspace, table, panels, menus and translations |
| `rowglide-core` | Data models, the backend interface, the DuckDB engine and result storage |

## License

Copyright 2026 Yousa-Mirage. Licensed under the [Apache License 2.0](LICENSE).
