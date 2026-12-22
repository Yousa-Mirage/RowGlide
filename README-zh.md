<h1 align="center">
  <img src="assets/logo/rowglide.svg" width="96" alt="Rowglide logo"><br>
  Rowglide
</h1>

<p align="center">
  高性能原生数据查看器，支持 Parquet、CSV/TSV 和 JSON Lines。<br>
  基于 Rust、<a href="https://github.com/longbridge/gpui-kit">GPUI Kit</a> 与 DuckDB 构建。
</p>

<p align="center">
  <a href="README.md">English</a> · <b>简体中文</b>
</p>

---

![浏览 5000 万行数据，并在侧边面板中查看嵌套值](assets/screenshots/zh-hero.webp)

## 安装

在 [Releases](https://github.com/Yousa-Mirage/RowGlide/releases/latest) 页面下载对应平台的文件。

| 平台 | 文件 |
| --- | --- |
| macOS（Apple 芯片） | `rowglide-aarch64-apple-darwin.dmg` |
| macOS（Intel） | `rowglide-x86_64-apple-darwin.dmg` |
| Windows x64 | `rowglide-x86_64-pc-windows-msvc.exe` |
| Linux x64 | `rowglide-x86_64-unknown-linux-gnu.tar.gz` |

macOS 也可以用 Homebrew 安装：

```sh
brew install --cask yousa-mirage/tap/rowglide
```

然后把文件拖进窗口即可；也可以选择**文件 → 设为 Parquet、CSV、JSON Lines 的默认打开方式**，以后双击就能打开数据文件。

命令行、快捷键、格式细节、内存上限等内容，见[使用指南](guide-zh.md)。

## 性能

5000 万行的 Parquet 文件 **26 毫秒**打开，对全部数据排序只需 **0.6 秒**。打开文件并显示第一页时，整个程序占用的内存**约 200 MB**。

| 操作 | Parquet，5000 万行（624 MB） | CSV，1000 万行（529 MB） |
| --- | ---: | ---: |
| 打开并读取前 1,000 行 | **26 毫秒** | **0.42 秒** |
| 按小数列对整个文件排序 | **0.62 秒** | **1.31 秒** |
| 筛选：（城市 A 或城市 B）且金额 > 500 | **0.35 秒** | **0.45 秒** |
| 跳到最后 1,000 行 | **74 毫秒** | **1.29 秒** |
| SQL：按城市分组，计数、求和、求平均 | **0.12 秒** | **0.33 秒** |
| 列统计（含直方图和常见值） | **0.33 秒** | **1.12 秒** |

<sub>测试环境：Rowglide 0.4.0，Apple M5，24 GB 内存。数值为查询引擎运行五次的中位数。数据为合成订单：Parquet 9 列，含结构体和列表；CSV 7 列。</sub>

## 功能

### 快速筛选

用**且** / **或**组合类型化条件，也可以右键单元格，直接保留或排除它的值。筛选、快捷搜索和排序都作用于整个文件，而不只是屏幕上的行。

![按两个城市和金额筛选](assets/screenshots/zh-filter.webp)

### 自动列统计

空值、独立值、取值范围、直方图和最常见的值，统计范围是符合当前筛选的全部行。

![amount 列的统计与直方图](assets/screenshots/zh-stats.webp)

### 原生 SQL 查询

对 `current_file` 执行任意只读的 DuckDB 查询，支持函数和列名补全。结果边查边显示，没有隐藏的行数上限。

![用 SQL 汇总 5000 万行数据](assets/screenshots/zh-sql.webp)

### 还有这些

- **多种格式**：Parquet 文件和数据集文件夹（含 Hive 分区）、CSV/TSV、JSON Lines，文本格式可为 gzip / zstd 压缩。自动识别 GBK 等编码。
- **嵌套值**：以树形展开列表、结构体和键值映射；任意单元格或选区都能以文本或 JSON 完整精度复制。
- **导出**：将筛选后的视图或 SQL 结果保存为 CSV、Parquet 或 JSON Lines。
- **用得顺手**：多标签页、浅色 / 深色主题、中英文界面、界面缩放、键盘操作和内置更新。

## 项目结构

| Crate | 职责 |
| --- | --- |
| `rowglide-app` | 可执行程序：命令行解析、资源上限与启动 |
| `rowglide-ui` | GPUI 界面：工作区、表格、面板、菜单与翻译 |
| `rowglide-core` | 数据模型、后端接口、DuckDB 引擎与结果存储 |

## 许可证

Copyright 2026 Yousa-Mirage。基于 [Apache License 2.0](LICENSE) 授权。
