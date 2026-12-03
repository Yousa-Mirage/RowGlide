# Rowglide 开发约定

@/Users/yousa-mirage/.codex/RTK.md

## 项目目标

Rowglide 是使用 Rust、GPUI 和 gpui-kit 构建的桌面 Parquet 查看器。核心体验是快速浏览表格、展开嵌套单元格、按列排序、筛选和执行基础 SQL。

开发路线与阶段验收保存在本地 `dev.md`（已在 `.gitignore` 中忽略，不纳入版本管理）。已接入 DuckDB 真实后端，模拟后端保留用于测试。不要引入第二个真实查询引擎。

## Workspace 与依赖边界

采用三个 crate，程序入口位于 app：

```text
crates/rowglide-app/        程序入口、具体后端构造与应用组装
crates/rowglide-ui/         GPUI 启动、界面与交互状态
crates/rowglide-core/       共享模型、查询接口、分页及 DuckDB / Mock 后端

rowglide-app -> rowglide-ui -> rowglide-core
rowglide-app ----------------> rowglide-core
```

- `app` 是可执行 crate，解析启动文件参数并通过 `rowglide_ui::run(backend, results, preferences, files)` 启动界面；具体引擎与偏好存储位置（`Preferences::for_user()`）的选择和构造仅在此进行，UI 不自行解析平台目录。UI 复用后台文件打开流程处理启动路径，不在 app 同步读取文件。
- `ui` 是库 crate，只公开启动函数；Workspace、表格和交互模块保持私有。组件通过 `core::Backend` 接口工作，不直接调用 DuckDB / Mock 实现。
- `core` 不依赖 app、UI 或 GPUI，不持有 GUI 对象。`model` 保存共享数据模型，`backend` 保存接口、取消与错误，`pagination` 保存分页规则，`parquet` 保存文件概要与逻辑字段定义，`duckdb` / `mock` 保存具体实现。
- `duckdb` 内部的连接、SQL 构造、传输模块保持私有，内部协作使用最小可见性。对外通过 core 根模块重导出稳定类型与接口。
- 包之间不得出现循环依赖；共享模型不能重新放回依赖 UI 的 app。
- 打开的文件使用 gpui-kit Folder Tabs 在顶部展示与切换，不使用左侧文件侧栏。
- 实现前核实 gpui-kit 的实际上游地址、API、版本和平台支持，不用其他组件库静默替代。

## 数据与交互约定

- 保留类型信息，优先以 Arrow schema / RecordBatch 表达表格结果；不要将整个数据集转换为字符串矩阵。
- 区分源文件信息、查询结果和当前视图状态。文本列中的 JSON 字符串不是原生嵌套类型，JSON 查看须保留原文。
- 嵌套查看支持列表、结构体和键值映射；Arrow dictionary encoding 不等同于键值映射。
- UI 颜色通过 `ActiveTheme` / `cx.theme()` 读取 gpui-kit 语义 token；不要在 `rowglide-ui` 中硬编码颜色。主题跟随窗口系统外观，通过 `Window::observe_window_appearance` 更新，不维护独立 dark 状态或轮询系统主题。
- 表格和长列表使用虚拟化；数据加载与缓存也必须有界，不能只优化绘制。
- 文件读取、扫描、SQL、排序和筛选离开 GUI 线程。查询接口支持分批交付、背压或按需拉取、取消和明确结束状态。
- 使用请求标识阻止旧查询覆盖新结果。取消与错误路径均须释放后台资源。
- SQL 结果预算通过 app 创建并注入 UI，各 tab 不得各自创建独立预算。文件部分写入也计入全局磁盘配额，成功删除后才释放配额。
- SQL 结果文件和 DuckDB 溢出目录通过 core 的 temporary 模块管理；持有文件锁保护活动资源，后台释放，启动时回收遗留缓存。不要按 PID 或年龄判定可删除，不扫描删除未标记的系统临时文件。
- 排序和筛选作用于完整查询数据，不能只处理当前屏幕或已加载批次。
- Browse 使用显式 Limit / Offset 分页，Limit 是每页行数；不通过滚动自动递增 OFFSET。深分页可能重复扫描，排序并列值须有确定顺序。不假设任意 SQL 结果顺序稳定。
- Browse 不得静默截断用户的 Limit；超过资源预算时明确报错。SQL 不添加隐藏行数上限，不能将 Browse 分页参数应用到用户 SQL；后台连续读取 Arrow 批次，界面逐批显示。所有 SQL 结果共享 ResultStore，优先保留内存；预算不足时先淘汰可回读缓存，再逐批将较久未访问的结果写入 Arrow IPC。缓存和磁盘预算耗尽必须明确报错，取消或失败时标记部分结果。
- SQL 构造必须正确引用标识符，并对筛选值使用参数绑定。不要通过字符串拼接插入文件路径或用户输入。
- 首屏预览不等待全表计数；Parquet 原文件准确总行数读取 footer，状态栏明确标记 Source，不能当作筛选或 SQL 结果总数。未知、估算与准确行数必须区别展示。
- Parquet 详情限于 Overview 和 Schema，按需加载；Schema 在元信息预算内完整展示并虚拟化渲染，不分页。详情请求使用独立取消和请求标识，不得覆盖 Browse/SQL 的结果与错误状态。
- 模拟 SQL 只演示明确的预设结果和状态，不自行实现 SQL 解析器，不伪装成真实执行。

## 版本管理：jj

- 使用 `jj` 管理版本；仓库已有 `.jj` 和 `.git` 时，`.git` 可以是 jj 的底层存储，不代表改用 Git 工作流。
- 开始修改前检查 `jj status`、`jj log -r 'ancestors(@, 5)'` 和必要的 `jj diff`，识别已有工作。
- 每个独立的修改都视为独立的 jj change。开始下一项独立修改前使用 `jj new`，不要把互不相关的修改混入同一个 change；同一修改所需的实现、测试和文档可以放在同一个 change 中。
- 使用 `jj diff` 审阅变更，使用 `jj describe -m "..."` 描述 change。
- 不使用 `git add`、`git commit`、`git checkout`、`git reset` 或 `git stash` 管理工作区。
- 不擅自执行 `jj abandon`、`jj restore`、历史重写或远端推送；尤其不得覆盖或丢弃用户已有修改。
- 默认不创建 bookmark、不推送；确有发布或协作需求时遵循用户授权。
- `dev.md` 是本地开发记录，不纳入版本管理；不要将其加入版本控制，也不要把版本管理流程依赖在它的提交上。
- 文档和实现保持小步、可审阅的变更，描述说明实际目的，避免夹带无关重构。

## 验证与交付

- 根据改动执行必要检查。建立 Rust workspace 后，常规基线为 `cargo fmt --all -- --check`、`cargo check --workspace` 和相关测试。
- 对取消、过期结果、空值排序、嵌套路径和缓存边界等行为编写有价值的测试；纯布局调整优先实际运行检查。
- UI 验证覆盖空数据、加载、错误、取消、宽表、长文本和嵌套数据。自动检查通过不等于视觉验收通过。
- 未运行的检查必须明确说明，不能报告为通过。
- 改变架构、阶段范围或已确认选择时同步更新本地 `dev.md`（不纳入版本管理）。未经用户要求，不扩大到数据编辑、云端服务或完整数据库管理功能。

## 代码文档

- 每个结构体、枚举和具名函数都必须有准确的英文 `///` 文档注释，包括私有项、trait 方法、trait 实现和测试辅助函数。
- 说明职责、参数与返回值的含义；有实际影响时说明错误、取消、阻塞、所有权、状态变化和资源边界。简单访问器简明说明含义，复杂生命周期方法详细解释契约，不仅重复名称。
- 为状态字段和枚举分支说明具体语义，明确区分源数据、保留结果、分页范围、未知总数与用户输入草稿。
- 注释必须描述当前实现，不能把未来计划写成已有能力；改变行为时同步修改相关文档。
- 文档改动使用 `cargo doc --workspace --no-deps --document-private-items` 检查生成结果；必要时以 `RUSTDOCFLAGS="-D warnings"` 检查文档警告。


## 开发命令与严格检查

- 使用 `just dev` 启动开发程序，`just test` 运行测试，`just lint` 执行格式化与 Clippy，`just document` 生成文档；`just` 列出所有命令。`just lint` 会先执行 `cargo fmt --all` 改写格式，不是只读检查。
- 完整检查直接运行 `cargo fmt --all -- --check`、`cargo check --workspace`、`cargo test --workspace` 和 `cargo clippy --workspace --all-targets -- -D warnings`。
- 项目代码和测试均禁止调用 `.unwrap()` 与 `.expect()`。通过 workspace Clippy lints 强制执行，各 crate 必须继承 `[lints] workspace = true`，不得用局部 allow 绕过。
- Clippy 使用 `--workspace --all-targets -- -D warnings`，所有警告视为错误。可恢复错误通过 Result 传播或明确处理，不能只将 unwrap / expect 改写为 panic。
- 共享错误使用 `thiserror` 定义；通过 `#[from]` / `#[source]` 保留底层原因，优先用 `?` 传播。不要提前把可拥有的底层错误转成字符串；UI 状态展示可格式化为文本。取消始终使用独立的 `QueryError::Cancelled`。 下层操作默认通过 `?` 传播；仅在 UI 展示、任务结束、取消归一化或资源清理边界显式处理，不为纯转发增加嵌套 match。

- Workspace Rust lints 禁止 `unsafe_code`（forbid）、`unused_qualifications` 和 `unreachable_pub`（deny）；UI 内部共享项使用 `pub(crate)`，不通过 allow 绕过。
