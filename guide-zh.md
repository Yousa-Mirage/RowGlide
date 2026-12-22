# Rowglide 使用指南

[English](guide.md) · **简体中文** · [返回 README](README-zh.md)

## 安装

在 [Releases](https://github.com/Yousa-Mirage/RowGlide/releases) 页面下载对应平台的文件。

| 平台                | 文件                                       |
| ------------------- | ------------------------------------------ |
| macOS（Apple 芯片） | `rowglide-aarch64-apple-darwin.dmg`        |
| macOS（Intel）      | `rowglide-x86_64-apple-darwin.dmg`         |
| Windows x64         | `rowglide-x86_64-pc-windows-msvc.exe`      |
| Linux x64           | `rowglide-x86_64-unknown-linux-gnu.tar.gz` |

- **macOS**：打开磁盘映像，把 `RowGlide.app` 拖到「应用程序」。应用未经公证，首次启动需在 **系统设置 → 隐私与安全性 → 仍要打开** 中放行。
- **Windows**：直接运行可执行文件。SmartScreen 可能提示未签名。
- **Linux**：解压后运行 `rowglide`。构建面向 Ubuntu 24.04。

### 命令行

```sh
rowglide sales.parquet ../exports/orders.csv ~/data/events/
```

每个路径在单独的标签页中打开，文件夹作为一个 Parquet 数据集打开。不存在的路径在终端报错并跳过。

把 `rowglide` 加入 `PATH`：

```sh
# macOS
sudo ln -sf /Applications/RowGlide.app/Contents/MacOS/rowglide /usr/local/bin/rowglide
# Linux
install -m 755 rowglide ~/.local/bin/rowglide
```

Windows 上将文件重命名为 `rowglide.exe`，放到 `PATH` 中的目录即可。

## 打开文件

| 格式       | 扩展名                            |
| ---------- | --------------------------------- |
| Parquet    | `.parquet`、`.pq`，或数据集文件夹 |
| CSV / TSV  | `.csv`、`.tsv`                    |
| JSON Lines | `.jsonl`、`.ndjson`               |

文本格式还可以带 `.gz` 或 `.zst` 压缩后缀。每个文件一个标签页，各自保留 Browse 与 SQL 会话；再次打开已打开的文件会直接切换到它的标签页。

- **Parquet 数据集**：文件夹作为一张表打开。分片按名称顺序读取，`key=value` 目录成为分区列；所有分片的列和类型必须与第一个分片一致（最多 10,000 个分片）。不支持 Delta 和 Iceberg 表。
- **默认打开方式**：**文件 → 设为 Parquet、CSV、JSON Lines 的默认打开方式**会在 macOS 和 Linux 桌面上直接更改默认应用。Windows 会打开系统设置的默认应用页面，由你选择 RowGlide。
- **大型 Parquet 文件**：超过 1 GiB 时先选择要加载的顶层列，并可为该文件记住选择。
- **行数**：Parquet 的行数读自文件 footer，在状态栏标为 **Source**。文本文件在查询统计之前不显示总行数。

## 浏览数据

Browse 一次显示一页。**每页行数**（Limit，默认 1,000）是页面大小，**偏移量**（Offset）是从 0 开始的起始行；修改后点击 **应用**，或用 **上一页 / 下一页** 翻页。Rowglide 不会截断你请求的页面，因此一页的内存占用随行数和行宽增长。

- **排序**：右键列名。排序覆盖整个文件并回到第一页，相同值保持文件中的原有顺序。
- **快捷搜索**：在所有**文本列**中不区分大小写地搜索包含输入文本的值。
- **筛选**：点击 **筛选（0）** 为顶层列添加条件，各条件须同时满足。条件右侧的 **+ 或** 在其下方添加一个分支，满足组内任一条件即可。嵌套字段以及「(A 且 B) 或 (C 且 D)」这类组合请使用 SQL。
- **按单元格筛选**：右键单元格，选择 **仅显示此值** 或 **排除此值**（空值单元格为 **仅显示空值 / 排除空值**），会在该列加上一个精确匹配的条件并应用。
- **列统计**：右键列名，选择 **列统计**，在侧边面板中查看行数、空值数与占比、独立值个数、数值和日期时间列的最小值与最大值、数值列的直方图，以及出现最多的 10 个值。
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

- 只接受一条以 `SELECT`、`WITH`、`FROM`、`VALUES`、`TABLE`、`PIVOT`、`UNPIVOT`、`SUMMARIZE`、`DESCRIBE` 或 `SHOW` 开头的只读语句。
- **Cmd/Ctrl+Enter** 执行查询。结果随批次到达逐步显示，滚动不会重新执行查询。取消或失败的查询保留已收到的行，并标记为**部分结果**。
- 编辑器可补全关键字、DuckDB 函数和列名（**Tab** 或 **Cmd/Ctrl+Space**）。
- **帮助 → SQL 速查** 提供可搜索、可复制的示例。

## 查看与复制

双击单元格或按 **Enter**，在侧边面板中查看。长文本完整显示，嵌套值以树形展开：值本身及其直接子项默认展开，因此对象列表会直接显示每个对象的字段。

右键单元格或面板中的节点，选择 **复制值** 或 **复制为 JSON**。复制使用原始值而非截断的显示内容。拖动或 Shift 点击可选择区域，复制为带列名的制表符表格，或「列名 → 值数组」的 JSON 对象。单次复制上限为 16 MiB。

## 导出

工具栏中的 **导出** 可将当前结果保存为 **CSV**、**Parquet**（zstd 压缩）或 **JSON Lines** 文件：

- Browse 下写入符合已应用搜索和筛选的全部行，按当前排序，不限于当前页；忽略每页行数和偏移量。
- SQL 下重新执行上次运行的语句并写入完整结果，因此文件不受结果显示所用内存和磁盘预算的限制。

## 文本文件（CSV、TSV、JSON Lines）

- **列类型**：打开时推断。16 MiB 以内（压缩文件 4 MiB）按全部行推断，更大的文件按前 20,480 行。后面出现不符合类型的值时，Rowglide 会提供修复：CSV 将相关列作为文本读取，JSON Lines 改为按全部行推断。
- **编码**：自动检测。GBK 等非 UTF-8 文件会转换成临时的 UTF-8 副本读取，不会修改原文件。
- **不规则行**：字段少于表头的行用 NULL 补齐；超出表头的字段保留在表头之后新增的文本列（`column3`、`column4`……）中。
- **JSON Lines**：对象读为结构体，数组读为列表；混有多种取值的列按 JSON 文本读取。

## 文件变更

Rowglide 每三秒按大小和修改时间检查已打开的文件。文件变化后，标签页标为**已变更**：已加载的数据仍可查看，正在进行的读取会停止，新查询要等点击 **重新加载文件** 后才能执行。

## 外观

- **主题**：默认跟随系统，可在「主题」菜单中选择浅色或深色。
- **语言**：在「主题」菜单中切换 English 或中文，默认跟随系统。
- **缩放**：「视图」菜单可将整个界面缩放到 50%–200%，并列出常用比例。

## 检查更新

**帮助 → 检查更新…** 会向 GitHub 查询最新的正式发布版本，并与当前版本比较。有新版本时显示更新说明，并提供 **下载并安装**：

## 快捷键

macOS 使用 **Cmd**，Windows 和 Linux 使用 **Ctrl**。

| 快捷键                  | 作用                       |
| ----------------------- | -------------------------- |
| Cmd/Ctrl+O              | 打开文件                   |
| Cmd/Ctrl+Shift+O        | 打开文件夹                 |
| Cmd/Ctrl+W              | 关闭当前标签页             |
| Cmd/Ctrl+F              | 打开筛选并聚焦快捷搜索     |
| Cmd/Ctrl+Enter          | 执行 SQL                   |
| Cmd/Ctrl+C              | 复制所选单元格             |
| Cmd/Ctrl+Shift+C        | 将所选单元格复制为 JSON    |
| Cmd/Ctrl+= / Cmd/Ctrl+- | 放大 / 缩小                |
| Cmd/Ctrl+0              | 实际大小                   |
| 方向键                  | 移动单元格选择             |
| Enter / Space           | 在侧边面板中查看所选单元格 |
| Escape                  | 依次关闭菜单、面板和选择   |
| Tab / Shift+Tab         | 在控件间移动               |

## 内存与磁盘

| 资源                                                   | 默认上限                       |
| ------------------------------------------------------ | ------------------------------ |
| DuckDB 工作内存                                        | 系统内存的 3/4（至少 512 MiB） |
| DuckDB 溢出到磁盘                                      | 2 GB                           |
| SQL 结果内存（所有标签页共享）                         | 系统内存的 1/4，最多 4 GiB     |
| 临时文件：转存到磁盘的 SQL 结果和文本文件的 UTF-8 副本 | 32 GiB                         |

结果内存用满时，较早的 SQL 结果会转存到临时文件。非 UTF-8 编码的 CSV、TSV 和 JSON Lines 文件会先转换成 UTF-8 副本，同样占用磁盘预算。磁盘预算用尽时，查询或打开文件会报错。状态栏显示整个程序的内存占用。

临时文件位于用户缓存目录下的 `rowglide/temporary-v1`（可用 `ROWGLIDE_CACHE_DIR` 更改位置），在后台删除；异常退出留下的文件会在下次启动时清理。

## 项目结构

| Crate           | 职责                                      |
| --------------- | ----------------------------------------- |
| `rowglide-app`  | 可执行程序：命令行解析、资源上限与启动    |
| `rowglide-ui`   | GPUI 界面：工作区、表格、面板、菜单与翻译 |
| `rowglide-core` | 数据模型、后端接口、DuckDB 引擎与结果存储 |
