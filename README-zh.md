<h1 align="center">
  <img src="assets/logo/rowglide.svg" width="96" alt="Rowglide logo"><br>
  Rowglide
</h1>

<p align="center">
  快速的原生桌面数据查看器，支持 Parquet、CSV/TSV 和 JSON Lines。<br>
  基于 Rust、<a href="https://github.com/longbridge/gpui-kit">GPUI Kit</a> 与 DuckDB 构建。
</p>

<p align="center">
  <a href="README.md">English</a> · <b>简体中文</b>
</p>

---

## 功能

- **即开即看**：支持 Parquet 文件和数据集文件夹（含 Hive 分区）、CSV/TSV 与 JSON Lines，文本格式可为 gzip / zstd 压缩。
- **浏览完整文件**：用 Limit / Offset 显式分页；排序、快捷搜索和类型化筛选作用于整个文件，而不只是屏幕上的行。
- **SQL 查询**：对 `current_file` 执行只读的 DuckDB SQL，结果逐批显示，不加隐藏的行数上限。
- **查看嵌套值**：在侧边面板中展开列表、结构体和键值映射；任意单元格或选区都能以纯文本或 JSON 完整精度复制。
- **导出结果**：将筛选、排序后的视图或 SQL 结果保存为 CSV、Parquet 或 JSON Lines。
- **列统计**：在完整结果上统计任意列的空值、独立值、取值范围、直方图和最常见的值。
- **始终流畅**：读取、排序、筛选和复制都在后台进行；表格虚拟化渲染，内存占用有上限。
- **用得顺手**：浅色 / 深色主题、中英文界面、界面缩放和完整的键盘操作。

## 安装

在 [Releases](https://github.com/Yousa-Mirage/RowGlide/releases) 页面下载对应平台的文件，每个版本都附带 `SHA256SUMS.txt` 校验文件。

| 平台 | 文件 |
| --- | --- |
| macOS（Apple 芯片） | `rowglide-aarch64-apple-darwin.dmg` |
| macOS（Intel） | `rowglide-x86_64-apple-darwin.dmg` |
| Windows x64 | `rowglide-x86_64-pc-windows-msvc.exe` |
| Linux x64 | `rowglide-x86_64-unknown-linux-gnu.tar.gz` |

- **macOS**：打开磁盘映像，把 `RowGlide.app` 拖到「应用程序」。应用未经公证，首次启动需在 **系统设置 → 隐私与安全性 → 仍要打开** 中放行，或执行 `xattr -dr com.apple.quarantine /Applications/RowGlide.app`。
- **Windows**：直接运行可执行文件。SmartScreen 可能提示未签名；部分系统需要安装 Microsoft Visual C++ Redistributable（x64）。
- **Linux**：解压后运行 `rowglide`。构建面向 Ubuntu 24.04，使用系统图形驱动，不是自包含的 AppImage。

### 命令行

```sh
rowglide sales.parquet ../exports/orders.csv ~/data/events/
```

每个路径在单独的标签页中打开，文件夹作为一个 Parquet 数据集打开。相对路径和开头的 `~` 会自动解析。不存在的路径在终端报错并跳过（退出状态为 1）。在 macOS 或 Linux 终端中启动时，命令立即返回。以 `-` 开头的路径前请加 `--`；`--help` 和 `--version` 只打印信息，不打开窗口。

把 `rowglide` 加入 `PATH`：

```sh
# macOS
sudo ln -sf /Applications/RowGlide.app/Contents/MacOS/rowglide /usr/local/bin/rowglide
# Linux
install -m 755 rowglide ~/.local/bin/rowglide
```

Windows 上将文件重命名为 `rowglide.exe`，放到 `PATH` 中的目录即可。Windows 版本是图形程序，原本输出到终端的提示会显示在窗口中。

## 打开文件

| 格式 | 扩展名 |
| --- | --- |
| Parquet | `.parquet`、`.pq`，或数据集文件夹 |
| CSV / TSV | `.csv`、`.tsv` |
| JSON Lines | `.jsonl`、`.ndjson` |

文本格式还可以带 `.gz` 或 `.zst` 后缀。可以通过 **文件 → 打开文件… / 打开文件夹…**、拖放到窗口、首页的五个**最近文件**、命令行或文件管理器（见下文**默认打开方式**）打开。每个文件占一个标签页，各自保留 Browse 与 SQL 会话；再次打开已打开的文件会直接切换到它的标签页。

- **Parquet 数据集**：文件夹作为一张表打开。分片按名称顺序读取，`key=value` 目录成为分区列；所有分片的列和类型必须与第一个分片一致（最多 10,000 个分片）。不支持 Delta 和 Iceberg 表。
- **默认打开方式**：**文件 → 设为 Parquet、CSV、JSON Lines 的默认打开方式**会在 macOS 和 Linux 桌面上直接更改默认应用（Linux 需要 `xdg-utils` 和 `shared-mime-info`，移动程序后请重新执行一次）。Windows 只允许用户自己更改，因此该命令会打开系统设置的默认应用页面，由你选择 RowGlide。也可以单独设置某类文件：macOS 的访达会在 Parquet、CSV、TSV 和 JSON Lines 文件的**打开方式**中列出 RowGlide；要双击即用 RowGlide 打开某类文件，选择**显示简介 → 打开方式 → RowGlide → 全部更改…**。RowGlide 运行时从访达打开的文件会作为标签页出现在其窗口中。Windows 上 RowGlide 每次启动都会为当前用户登记这些文件类型（不需要管理员权限），之后它会出现在**打开方式**和**设置 → 应用 → 默认应用**中；没有其他程序关联的 Parquet 文件双击即可用它打开。移动 `.exe` 后重新启动一次，登记会随之更新。
- **大型 Parquet 文件**：超过 1 GiB 时先选择要加载的顶层列，并可为该文件记住选择。
- **行数**：Parquet 的行数读自文件 footer，在状态栏标为 **Source**。文本文件在查询统计之前不显示总行数。

## 浏览数据

Browse 一次显示一页。**每页行数**（Limit，默认 1,000）是页面大小，**偏移量**（Offset）是从 0 开始的起始行；修改后点击 **应用**，或用 **上一页 / 下一页** 翻页。Rowglide 不会截断你请求的页面，因此一页的内存占用随行数和行宽增长。

- **排序**：右键列名。排序覆盖整个文件并回到第一页，相同值保持文件中的原有顺序。排序后翻页会从上一页结束的位置继续读取，因此即使偏移量很大，下一页也和第一页差不多快。
- **快捷搜索**：在所有文本列中不区分大小写地搜索。
- **筛选**：点击 **筛选（0）** 为顶层列添加条件，各条件须同时满足。条件右侧的 **+ 或** 在其下方添加一个分支，满足组内任一条件即可（例如 `year < 1999` 或 `year > 2020`），分支可以用同一列或其他列。条件按类型提供：文本（包含、开头 / 结尾、等于、通配符匹配）、整数、小数、浮点数、布尔值、日期和时间戳（带日历选择），以及 **为空值 / 非空值**。执行前会按列类型校验输入值。嵌套字段以及「(A 且 B) 或 (C 且 D)」这类组合请使用 SQL。
- **按单元格筛选**：右键单元格，选择 **仅显示此值** 或 **排除此值**（空值单元格为 **仅显示空值 / 排除空值**），会在该列加上一个精确匹配的条件并应用。「排除此值」与「≠」相同，也不保留空值。
- **列统计**：右键列名，选择 **列统计**，在侧边面板中查看行数、空值数与占比、独立值个数、数值和日期时间列的最小值与最大值、数值列的直方图，以及出现最多的 10 个值。Browse 下统计覆盖已应用搜索和筛选匹配的全部行（不限于当前页），搜索或筛选改变时自动更新；SQL 下统计上次执行语句的完整结果（会重新执行）。将鼠标悬停在直方图的柱上可查看区间和行数。NaN 与无穷值单独计数，不计入范围和直方图。
- **列**：在列名菜单中隐藏列；按住 Shift 或 Cmd/Ctrl 可多选，并可在工具栏中恢复。

**重置** 会清除搜索和筛选并回到第一页。新页面加载期间旧页面保持可见；请求失败或取消时也保留旧页面。

## SQL

把标签页切换到 **SQL**，查询 `current_file`：

```sql
SELECT city, count(*) AS orders, sum(amount) AS total
FROM current_file
GROUP BY city
ORDER BY total DESC;
```

- 只接受一条以 `SELECT`、`WITH`、`FROM`、`VALUES`、`TABLE`、`PIVOT`、`UNPIVOT`、`SUMMARIZE`、`DESCRIBE` 或 `SHOW` 开头的只读语句。语句原样执行，DuckDB 语法都可使用。这是查看器，不是运行不可信 SQL 的沙箱。
- **Cmd/Ctrl+Enter** 执行查询。结果随批次到达逐步显示，滚动不会重新执行查询。取消或失败的查询保留已收到的行，并标记为**部分结果**。
- 编辑器可补全关键字、DuckDB 函数和列名（**Tab** 或 **Cmd/Ctrl+Space**）。
- **帮助 → SQL 速查** 提供可搜索、可复制的示例。

## 查看与复制

双击单元格或按 **Enter**，在侧边面板中查看。长文本完整显示，嵌套值以树形展开：值本身及其直接子项默认展开，因此对象列表会直接显示每个对象的字段。

右键单元格或面板中的节点，选择 **复制值** 或 **复制为 JSON**。复制使用原始值而非截断的显示内容：完整字符串、完整数值精度、空值为 `null`、二进制为十六进制，键值映射为 `{"key": …, "value": …}` 条目列表。拖动或 Shift 点击可选择区域，复制为带列名的制表符表格，或「列名 → 值数组」的 JSON 对象。单次复制上限为 16 MiB。

## 导出

工具栏中的 **导出** 可将当前结果保存为 **CSV**、**Parquet**（zstd 压缩）或 **JSON Lines** 文件：

- Browse 下写入符合已应用搜索和筛选的全部行，按当前排序，不限于当前页；忽略每页行数和偏移量。
- SQL 下重新执行上次运行的语句并写入完整结果，因此文件不受结果显示所用内存和磁盘预算的限制。

导出包含所有列（含已隐藏的列）。CSV 带表头，嵌套值写为文本；JSON Lines 中嵌套值保持为 JSON 数组和对象。CSV 或 JSON Lines 的文件名以 `.gz` 或 `.zst` 结尾时会相应压缩。文件写完后才出现在目标位置，并替换同名文件；导出失败或取消不会留下不完整的文件。不能选择源文件本身作为导出目标。

## 文本文件（CSV、TSV、JSON Lines）

- **类型**：打开时推断。16 MiB 以内（压缩文件 4 MiB）按全部行推断，更大的文件按前 20,480 行。后面出现不符合类型的值时，Rowglide 会提供修复：CSV 将相关列改为文本，JSON Lines 改为按全部行推断。
- **编码**：自动检测。GBK 等非 UTF-8 文件会转换成临时的 UTF-8 副本读取，不会修改原文件。
- **不规则行**：字段少于表头的行用 NULL 补齐；超出表头的字段保留在表头之后新增的文本列（`column3`、`column4`……）中。大文件后面出现更宽的行时，Rowglide 会扫描一遍整个文件找出最宽的行，再补上所需的列。数据不会被丢弃，补齐或新增列时都会提示。超过 DuckDB 默认长度上限的行最长可放宽到 1 GiB。
- **JSON Lines**：对象读为结构体，数组读为列表；混有多种取值的列按 JSON 文本读取。只在抽样行之后才出现的键不会成为列。出错时会指出读取失败的行号。

## 文件详情

**文件详情** 为 Parquet 文件和数据集打开侧边面板。**概览** 显示行数、大小、写入程序和分片；**结构** 列出每一列的类型、Parquet 物理类型和可空性，包括嵌套字段。

## 文件变更

Rowglide 每三秒按大小和修改时间检查已打开的文件。文件变化后，标签页标为**已变更**：已加载的数据仍可查看，正在进行的读取会停止，新查询要等点击 **重新加载文件** 后才能执行。这只是尽力检查，请避免打开其他程序仍在写入的文件。

## 外观

- **主题**：默认跟随系统，可在「主题」菜单中选择浅色或深色。
- **语言**：在「主题」菜单中切换 English 或中文，默认跟随系统。
- **缩放**：「视图」菜单可将整个界面缩放到 50%–200%，并列出常用比例。

三项设置都会保存，下次启动时恢复。

## 检查更新

**帮助 → 检查更新…** 会向 GitHub 查询最新的正式发布版本（不含预发布版本），并与当前版本比较。有新版本时显示更新说明，并提供 **下载并安装**：

- 当前平台的发布文件下载到已安装程序所在的文件夹，下载时显示进度，可以取消或转到后台。
- 下载结果必须与 GitHub 为该版本公布的大小和 SHA-256 校验值一致。这能发现损坏或不完整的下载；发布文件没有签名，因此无法识别在 GitHub 上被替换的版本。
- 下载完成后，**立即重启** 会换上新程序并启动；也可以在退出 RowGlide 时安装。旧程序会先移到一旁，下次启动时删除；替换失败时会放回旧程序。

被替换的是 Windows 上的 `.exe`、Linux 上的 `rowglide` 程序和 macOS 上的 `RowGlide.app`，并沿用其当前文件名：如果你把它重命名（例如改为 `RowGlide.exe`），新版本仍使用这个名字。所在文件夹必须可由当前用户写入；安装在受保护文件夹（如 `Program Files`）中时只提供发布页面。macOS 上请先把 RowGlide 移到“应用程序”文件夹再更新：直接从下载位置打开的应用运行在只读的临时副本中，无法替换自身。

**帮助 → 启动时检查更新** 会在每次启动时自动检查，默认关闭；自动检查只在有新版本时提示，你选择后才会下载。请求发往 `api.github.com` 和 GitHub 的下载服务器，只带通用的 User-Agent，不包含任何关于你或你的文件的信息；使用系统代理设置以及 `HTTPS_PROXY` / `NO_PROXY` 环境变量。

## 快捷键

macOS 使用 **Cmd**，Windows 和 Linux 使用 **Ctrl**。

| 快捷键 | 作用 |
| --- | --- |
| Cmd/Ctrl+O | 打开文件 |
| Cmd/Ctrl+Shift+O | 打开文件夹 |
| Cmd/Ctrl+W | 关闭当前标签页 |
| Cmd/Ctrl+F | 打开筛选并聚焦快捷搜索 |
| Cmd/Ctrl+Enter | 执行 SQL |
| Cmd/Ctrl+C | 复制所选单元格 |
| Cmd/Ctrl+Shift+C | 将所选单元格复制为 JSON |
| Cmd/Ctrl+= / Cmd/Ctrl+- | 放大 / 缩小 |
| Cmd/Ctrl+0 | 实际大小 |
| 方向键 | 移动单元格选择 |
| Enter / Space | 在侧边面板中查看所选单元格 |
| Escape | 依次关闭菜单、面板和选择 |
| Tab / Shift+Tab | 在控件间移动 |

## 内存与磁盘

| 资源 | 默认上限 |
| --- | --- |
| DuckDB 工作内存 | 系统内存的 3/4（至少 512 MiB） |
| DuckDB 溢出到磁盘 | 2 GB |
| SQL 结果内存（所有标签页共享） | 系统内存的 1/4，最多 4 GiB |
| 临时文件：转存到磁盘的 SQL 结果和文本文件的 UTF-8 副本 | 32 GiB |

结果内存用满时，较早的 SQL 结果会转存到临时文件。非 UTF-8 编码的 CSV、TSV 和 JSON Lines 文件会先转换成 UTF-8 副本，同样占用这份磁盘预算。磁盘预算用尽时，查询或打开文件会明确报错，不会悄悄丢弃行。Browse 页面不计入这些预算。状态栏显示整个程序的内存占用。

可用环境变量调整这些结果与磁盘上限：

```sh
ROWGLIDE_MEMORY_LIMIT_MIB=8192 ROWGLIDE_DISK_LIMIT_GIB=64 rowglide data.parquet
```

临时文件位于用户缓存目录下的 `rowglide/temporary-v1`（可用 `ROWGLIDE_CACHE_DIR` 更改位置），在后台删除；异常退出留下的文件会在下次启动时清理。

## 开发

### 构建与运行

需要 Rust 1.100 及以上版本和 C++ 工具链（DuckDB 从源码编译，首次构建较慢）。

```sh
cargo run -p rowglide-app --bin rowglide            # 调试版本
cargo build --release -p rowglide-app               # 优化版本
sh scripts/bundle-macos.sh && open target/RowGlide.app   # macOS 应用包
```

常用任务可通过 [`just`](https://github.com/casey/just) 执行：

| 命令 | 作用 |
| --- | --- |
| `just dev` / `just release` | 运行调试 / 发布版本 |
| `just test` | 运行全部测试 |
| `just lint` | 格式化代码并运行严格的 Clippy |
| `just document` | 生成 API 文档 |
| `just bundle-macos` | 构建 `target/RowGlide.app` |
| `just icons` | 从 `assets/logo/rowglide.svg` 重新生成应用图标 |

### 检查

CI 在每次推送到 `main` 时运行这些检查。`just lint` 会改写格式，只读检查请用以下命令：

```sh
cargo fmt --all -- --check
cargo check --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items
```

工作区禁止 `unsafe`、`unwrap()` 和 `expect()`，所有代码项都有英文文档注释。

### 项目结构

| Crate | 职责 |
| --- | --- |
| `rowglide-app` | 可执行程序：命令行解析、资源上限与启动 |
| `rowglide-ui` | GPUI 界面：工作区、表格、面板、菜单与翻译 |
| `rowglide-core` | 数据模型、后端接口、DuckDB 引擎与结果存储 |

依赖单向：app → ui → core，以及 app → core。core 不依赖任何 GUI，界面只通过 core 的 `Backend` 接口访问数据。内部实现可运行 `cargo doc --workspace --no-deps --document-private-items` 查看。

### 发布

推送与工作区版本一致的 `vX.Y.Z` 标签后，CI 会构建四个平台并发布 GitHub Release，发布说明取自 [changelog.md](changelog.md) 中对应版本的章节。

## 许可证

Copyright 2026 Yousa-Mirage。基于 [Apache License 2.0](LICENSE) 授权。
