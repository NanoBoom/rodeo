# `rodeo` CLI 开发设计文档（Herdr CLI 第一阶段复刻）

> 状态：设计定稿（待实施）
> 目标基准：`https://herdr.dev/zh-cn/tui/docs/cli-reference/` 及本地参考仓库 `herdr/src/cli/`、`herdr/src/api/schema/`
> 适用仓库：`rodeo`（`edition = "2024"`, `rust-version = "1.99"`, `unsafe_code = "deny"`）

---

## 1. 背景、目标与已确认决策

### 1.1 第一阶段范围

在 `rodeo` 中复刻原版 `herdr` CLI 接口，第一阶段覆盖 **5 个完整命令组** 及 **2 个全局路由参数**：

| 类别 | 命令 / 参数 | 子命令数 |
| :--- | :--- | :---: |
| 全局前缀 | `--session <name>`、`--machine <name>` | - |
| `workspace` | `list`、`create`、`get`、`focus`、`rename`、`report-metadata`、`close` | 7 |
| `worktree` | `list`、`create`、`open`、`remove` | 4 |
| `tab` | `list`、`create`、`get`、`focus`、`rename`、`close` | 6 |
| `pane` | `list`、`current`、`get`、`layout`、`process-info`、`neighbor`、`edges`、`focus`、`resize`、`zoom`、`rename`、`input`、`split`、`swap`、`move`、`close`、`read`、`send-text`、`send-keys`、`run`、`wait-output`、`report-agent`、`report-agent-session`、`release-agent`、`report-metadata` | 25 |
| `agent` | `list`、`get`、`read`、`send-keys`、`prompt`、`rename`、`focus`、`wait`、`attach`、`start`、`explain` | 11 |

### 1.2 后续阶段（不在本期实现，预留扩展点）

- `terminal`（`attach`、`session control`、`session observe`、`title set/clear`）
- `notification show`
- `session`（`list`、`attach`、`stop`、`delete`）
- `server`（无头服务、`stop`、`reload-config`、manifest 管理）
- `api`（`snapshot`、`schema`）
- `status`（`server`、`client`）
- `completion` / `completions`（`zsh`、`bash`、`fish`、`powershell`、`elvish`）
- `agent explain --file` 离线清单检测引擎（26 个 TOML manifest）

### 1.3 已确认的核心决策

1. **ID 格式**：直接输出与接受 `herdr-app` 原生 ID（`sp...`、`tb...`、`p...`）以及 `hc` 终端地址（`t12`、`machine/t12`），不引入 `w1` / `w1:t1` / `w1:p1` 合成别名层。这样可 100% 兼容 Herdr Desktop App，避免多客户端并发编辑时编号漂移，且跨工作区 `pane move` 后 `pane_id` 保持稳定。`--current` 与默认调用方解析优先读取 `HERDR_PANE_ID`，回退读取 `HC_TERMINAL_ID` 并通过 `doc.pane_of_terminal()` 反查 `pane_id`。
2. **智能体检测与 `agent explain` 范围**：第一阶段采用轻量化模型，围绕 `hc` OSC 7501（`terminal.status` / `turn` / `herdr.seen`）+ `pane report-agent` hook 标签 + `terminal.foreground` 前台进程识别。不移植原版 `herdr` 的 26 个 TOML 屏幕检测 manifest。`agent explain <target>` 输出完整的 `hc` / hook / 前台进程可观测证据（支持 `--json` / `--format json|text` / `--verbose`）；`agent explain --file PATH --agent LABEL` 返回结构化错误 `unsupported_operation`（标注第二阶段计划）。
3. **命令范围**：第一阶段同步完成完整的 `workspace`（7）、`worktree`（4）、`tab`（6）、`pane`（25）、`agent`（11）五个子命令组。

### 1.4 工程约束与原则

- **100% 兼容 Herdr Desktop App**：不向 `herdr-app` 文档写入未知或破坏性字段。工作区自定义元数据存储在独立的 `rodeo-meta` 文档中。
- **代码规范**：遵循根 [Cargo.toml](file:///Users/fanlz/Projects/NanoBoom/rodeo/Cargo.toml) 约束：`edition = "2024"`、`rust-version = "1.99"`、`unsafe_code = "deny"`、`clippy::all = "deny"`、`clippy::pedantic = "warn"`。
- **零新增外部依赖**：复用 workspace `Cargo.lock` 中已存在的 `serde`、`serde_json`、`regex`；CLI 解析延续 `rodeo` 与 `herdr` 的手写解析器风格，不引入 `clap`。其中 `regex = "1"` **仅**用于 `pane wait-output --regex` 的用户自定义正则，token key、source ID、agent name 等内部固定规则一律采用纯 Rust 字节/字符判定，避免编译与运行时开销。
- **测试隔离**：所有自动化测试必须针对隔离的 `hc::testing::TestCore` 或独立 temp 环境（`HOME`、`HC_SESSION`、`XDG_RUNTIME_DIR`、`XDG_STATE_HOME`、`XDG_CONFIG_HOME`、`HC_SETTLE_MS=0`），绝不触碰用户真实终端。

---

## 2. 现状分析：`rodeo` Pane 切换与状态架构

### 2.1 与原版一体化 `herdr` 的本质差异

原版 `herdr` 由单个守护进程同时持有 PTY、布局树、VT 屏幕状态、智能体检测器与客户端焦点。而 `rodeo` 采用彻底的 **状态/视图分离** 架构（参见 [architecture.md](file:///Users/fanlz/Projects/NanoBoom/rodeo/docs/architecture.md)、[plan.md](file:///Users/fanlz/Projects/NanoBoom/rodeo/docs/plan.md)）：

| 维度 | `herdr-core` (`hc`) 持有（跨客户端共享） | `rodeo` 客户端持有（进程私有） |
| :--- | :--- | :--- |
| 进程与 PTY | 所有终端进程（`tN`、`machine/tN`）、`pid`、`foreground`、`title`、OSC 7501 `status`/`turn`、自由键值 `labels` | `Panes`（[panes.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/panes.rs)）：每个终端块的 `vt::Terminal` 与 `AttachWriter` |
| 布局拓扑 | 共享文档 `herdr-app`（`doc.get`/`doc.set` CAS 乐观锁，`events.subscribe` 推送 `Change::Doc`），结构为 `Document -> Space(sp...) -> Tab(tb...) -> Node(Row/Column/Stack/Block(p...))` | `Machines`（[machines.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/machines.rs)）：本地及已连接远端机器的 `Document` 缓存与 `Slot` 写入队列 |
| 焦点与视图 | **不持有**（`herdr-app` 无 active/focus/zoom 字段） | `View`（[view.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/view.rs)）：`space`、`tabs`、`focus`、`zoomed`、`previous`、`want_focus`、`mode`；仅在退出时写入 `<session>.view.json`（[resume.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/resume.rs)） |
| 几何计算 | 仅知每个终端最新 `cols`/`rows` | `geoms: HashMap<String, TabGeom>`（[layout.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/layout.rs)）：按宿主屏幕尺寸与边框/缩放规则计算的实时布局矩形 |

### 2.2 当前 Pane 切换完整链路

```text
触发源（快捷键 / 鼠标 / Goto / Navigate / Switcher / 通知跳转 / 新建分屏）
  │
  ▼
actions.rs 动作分发
  ├─ 方向切换 focus_direction() ──► 查缓存 self.geoms[tab].neighbor(pane, dir)
  │                                  └─ doc::neighbor()（gap >= 0, overlap > 0, 按间距/重叠/中心距排序）
  ├─ 顺序循环 cycle_pane()      ──► tab.root.visible_panes() 深度优先遍历
  ├─ 上一窗格 last_pane()       ──► 读取 self.view.previous
  ├─ 空间切换 focus_space()     ──► view.show_space(space)（保留该 space 记忆的 tab 与 focus）
  ├─ 标签切换 focus_tab()       ──► view.show_tab(space, tab)（保留该 tab 记忆的 focus）
  └─ 精准聚焦 focus_pane()      ──► view.show_tab(space, tab) + view.focus.insert(tab, pane)
  │
  ▼
after_focus_change(before)  [crates/rodeo/src/actions.rs]
  ├─ 更新 view.previous = before
  ├─ 清除选区 view.selection = None；若离开 Copy 所在终端则退出 Copy Mode
  └─ 调用 self.relayout()
  │
  ▼
relayout()                  [crates/rodeo/src/app/attach.rs]
  ├─ 重算所有 tab 的 TabGeom（zoomed 时 geom.panes 仅保留单个放大窗格）
  ├─ 调整各 pane 的 libghostty-vt 尺寸 pane.resize(size, cell_px)
  ├─ 更新 pane.shown
  │   ├─ 可见窗格：pane.lead() 向 hc 发送 Kind::Resize 帧，成为尺寸 leader
  │   └─ 隐藏窗格：保持 attach（避免退回 hc headless 200x120 尺寸），清空 pane.led
  ├─ 同步焦点帧 pane.focus(is_focused && host_focused)（DEC \x1b[I / \x1b[O）
  └─ 按新聚焦窗格 VT 模式刷新宿主鼠标捕获 update_mouse_capture()
  │
  ▼
异步收尾（tick / FocusGained）
  └─ write_seen()           [crates/rodeo/src/app/reconcile.rs]
      └─ 聚焦窗格可见、宿主有焦点、无 overlay 且为 agent 时，写 hc label `herdr.seen=<turn>`（done → idle）
```

### 2.3 CLI 实现必须解决的 5 个现状限制

1. **无外部控制通道**：`View` 完全私有，[cli.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/cli.rs) 仅支持 `Run`/`Help`/`Version`/`DefaultConfig`/`ConfigCheck`/`ResetKeys`，运行中的 `rodeo` 未监听任何 IPC。
2. **Zoom 状态下的邻居查询语义**：[layout.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/layout.rs) 在 `zoom` 时 `geom.panes` 仅含单个放大窗格，导致 `geom.neighbor()` 返回 `None`。必须在 CLI `pane layout` / `pane neighbor` / `pane edges` / `pane focus` 中明确缩放态语义（与 `herdr` 保持一致：`zoomed` 快照仅暴露放大窗格，方向邻居为 `None`；`pane zoom` 返回 `zoomed` 与布局快照）。
3. **新建窗格焦点策略差异**：[spawn.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/spawn.rs) 的 `App::open_pane()` 固定服务于交互式 TUI（始终聚焦新窗格）。在单一 CLI 引擎下，CLI 创建 `workspace`/`tab`/`split` 直接调用 `hc.run()` + `doc_edit_cas()`，**不经过 `App::open_pane()`**，因此无需为 `open_pane()` 增加 `focus: bool`、`extra_env` 或 `extra_labels`；仅需按需在 CLI 成功后调 `ViewBackend::apply_view`（CLI 默认 `--no-focus`，`pane move` 默认 `--focus`）。
4. **未向终端注入 `HERDR_*` 环境变量**：当前新建终端仅写入 `herdr.space`、`herdr.tab`、`herdr.seen` 标签，未注入 `HERDR_ENV`、`HERDR_WORKSPACE_ID`、`HERDR_TAB_ID`、`HERDR_PANE_ID`。
5. **`hc` 发送/按键 API 的静默延迟**：`hc` schema 中 `terminal.keys` 与 `terminal.send` 默认带有约 3s quiet 等待（`terminal.send` 还会等待用户未发送草稿最多 60s），而运行中的 `rodeo` TUI 可通过已有 `AttachWriter` 零等待直写。因此本期**不封装也不使用** `terminal.send`、`terminal.keys`、`terminal.wait`、`terminal.interrupt`；所有终端按键/文本发送统一由 `api/keys.rs` 解析校验为 `crossterm::event::KeyEvent`，并基于目标终端实时 VT 模式（DECCKM / Kitty Keyboard / Bracketed Paste）通过 `vt::Terminal::key()` 与 `bracketed_paste()` 编码后，经 `AttachWriter::input()` 发送（有 TUI 走 `ctl` `write_pane(pane_id, PaneInput)`，无 TUI 走短生命周期 `resumed: true` attach），确保 Live 与 Headless 零延迟且模式行为完全一致。

---

## 3. 总体架构：单一 CLI 执行引擎 + 极简视图后端

基于第一性原理，在 `rodeo + hc` 架构中 **`hc` 已经是布局拓扑、PTY、标签、进程状态与 `exec` 的唯一事实来源**。运行中的 TUI 真正独有的私有状态仅有 3 项：内存里的 `View`（焦点/缩放）、真实宿主视口 `Rect`，以及已挂载的 `vt::Terminal` / `AttachWriter`。

因此，CLI **不实现** Live/Headless 两套命令处理器，而是采用**单一 CLI 执行引擎 + 极简 4 原语 `ViewBackend`**：

```text
rodeo [--session <name>] [--machine <name>] <workspace|worktree|tab|pane|agent> ...
  │
  ├─ 解析全局参数与子命令（支持 --flag value 与 --flag=value；语法错误 -> stderr 纯文本，exit 2）
  ├─ 解析调用方窗格：HERDR_PANE_ID -> HC_TERMINAL_ID 反查 doc（--machine 远端模式禁读本地 env）
  │
  ├─ 唯一一套命令处理器（全部在 CLI 进程自己的 tokio runtime 内直连 hc::Client）
  │   ├─ 布局与元数据：doc.get -> doc::plan -> doc.set（共用 CAS 重试，上限 16 次）
  │   ├─ 终端与等待：hc.run / kill / label / exec / events.subscribe
  │   └─ 私有视图/内存 I/O：统一调用极简 ViewBackend（仅 4 个原语）
  │        │
  │        ├─ 【CtlBackend（存在活跃 TUI socket）】
  │        │   └─ 连接 RODEO_CTL_SOCKET -> active.json（短哈希路径，恒 < 103 字节）
  │        │       └─ Runner 主循环纯同步执行 4 个原语（零异步任务、零阻塞）：
  │        │           1. get_view()                         -> ViewSnapshot
  │        │           2. apply_view(ViewMutation)           -> FocusSpace/Tab/Pane/SetZoom
  │        │           3. read_pane(pane, src, lines, fmt)   -> Option<ReadSnapshot>
  │        │           4. write_pane(pane, input: PaneInput) -> bool (实时 VT 编码 + AttachWriter::input)
  │        │
  │        └─ 【FileBackend（无 TUI 回退）】
  │            ├─ 读写 <session>.view.json（唯一临时文件原子替换）
  │            ├─ 虚拟默认视口 Rect(0, 0, 120, 40) + Cell(8, 16)
  │            ├─ read_pane 回退 hc.read / observe: true 短 attach（30–50ms 静默停止）
  │            └─ write_pane 回退复用目标尺寸的 resumed: true 短 attach（实时 VT 编码）
```

### 3.1 `CtlBackend`：运行中 TUI 控制面（4 个纯同步原语）

- **短路径规划（从根源消除 macOS 103 字节 `sun_path` 截断）**（扩展 [crates/config/src/paths.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/config/src/paths.rs)）：
  - `<hash8>`：对规范化 session 名计算的确定性 8 位 hex 哈希。
  - 会话目录：优先 `$XDG_RUNTIME_DIR/rodeo/ctl/<hash8>/`（要求存在且完整 socket 路径安全低于 103 字节）；否则回退 `/tmp/rodeo-<uid>/<hash8>/`（权限 `0700`）。
  - 实例 socket：`<pid>.sock`（完整 `sun_path` 恒在 ~40–65 字节，无需超长降级逻辑）。
  - 活跃客户端指针：`active.json`（先写带 `<pid>.<seq>` 的唯一临时文件再 `rename` 原子替换）：
    ```json
    { "pid": 12345, "socket": "/.../12345.sock", "updated_ms": 1766380000000 }
    ```
  - 精准寻址：TUI 启动终端时通过 `spawn.rs` 自动向子终端注入当前实例的 `RODEO_CTL_SOCKET`。CLI 连接顺序为：**显式 `RODEO_CTL_SOCKET` 环境变量 → 读 `active.json`（连接失败自动清理死 socket 并按 mtime 倒序尝试同目录其余 `<pid>.sock`）→ 回退 `FileBackend`**。
- **生命周期与非阻塞保证**：
  - `Runner` 启动时绑定 `UnixListener` 并原子写入 `active.json`；收到 `Event::FocusGained` 时刷新 `active.json`；`shutdown()` 时删除自身 `<pid>.sock`（若 `active.json` 指向自身则一并清理）。
  - **NDJSON 线协议**：每条连接单请求单响应（一行 JSON 请求 + 换行，一行 JSON 响应 + 换行），仅承载 4 个原语：
    1. `get_view` → `{ space, tabs, focus, zoomed, area, cell_px }`
    2. `apply_view` → `FocusSpace` / `FocusTab` / `FocusPane` / `SetZoom`（若目标 pane 刚由 CLI 写入 `hc` 而 TUI 尚未收到 `Change::Doc`，直接复用 `app/docs.rs` 既有的 `self.view.want_focus` + `slot.refresh()`，**无需改动 `app/docs.rs`**）
    3. `read_pane` → 直接读内存 `vt::Terminal::read_snapshot(...)`（未挂载时返回 `None`，由 CLI 自动回退 `hc.read`/短 attach）
    4. `write_pane(pane_id, PaneInput)` → `PaneInput = RawText(String) | Keys(Vec<KeySpec>) | Paste { text: String, submit_enter: bool }`。TUI 侧直接读取实时 `pane.term` 模式：`Keys` 调 `pane.term.key(&ev)`（自动适配 DECCKM / Kitty Keyboard），`Paste` 读 `pane.term.bracketed_paste()` 决定是否包裹 `\x1b[200~...\x1b[201~`，并统一通过 `AttachWriter::input()` 零等待直写（`automatic_input()` 仅留给 VT 协议自动应答，与 [panes.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/panes.rs) 一致）；未挂载或失败返回 `false`，由 CLI 自动回退短 attach。
  - **天然零阻塞**：全部 4 个 `ctl` 原语均为纯内存同步操作，经 `Msg::Apply` + `oneshot` 即时返回。`LocalSet` 主循环**不承载任何** `git worktree`、`wait-output`、`agent start/prompt/wait` 异步状态机或 `Slot` 写盘回调。

### 3.2 `FileBackend` 与公共 `hc` 操作层

- **CLI 进程直连 `hc`**：无论是否存在运行中的 TUI，CLI 进程都直接调用 `hc::Client::connect_env(&env)`（按 `--session` 设置 `HC_SESSION`），所有业务编排只有唯一一套代码路径。
- **CAS 写入循环**（位于 `src/api/hc_ops.rs`）：封装 `doc_edit_cas(client, doc_name, on, edit_fn)`：执行 `doc.get` → `doc::plan` → 无变化直接返回 → `doc.set(version)`；遇到 `HcError::Conflict` 重试，上限 16 次，超过返回 `doc_conflict`。同时服务于 `herdr-app` 与 `rodeo-meta`。
- **视图状态持久化与并发安全**：无 TUI 时 `FileBackend` 读写 [resume.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/resume.rs) 对应的 `<session>.view.json`（`space`、`tabs`、`focus`、`zoomed`）。同时修复 `Resume::save()` 原先写死 `path.with_extension("tmp")` 的并发竞态，改为带 `<pid>.<seq>` 的唯一临时文件后原子 `rename`，保证多进程并发调用 `focus`/`zoom` 安全，下次启动 `rodeo` 自动恢复。
- **默认虚拟视口**：无 TUI 时 `layout` / `neighbor` / `edges` / `resize` 使用 `Rect::new(0, 0, 120, 40)` 与默认 `Cell { width: 8, height: 16 }` 调用 `layout::tab()`。
- **终端创建防抢收养与回滚协议**（规避 TUI `reconcile::adopt_orphans()` 的 2s 抢收养竞态）：
  1. CLI 调用 `hc.run` 创建终端时**先不写 `herdr.space` / `herdr.tab` label**；
  2. 执行 `doc_edit_cas`（内部带 `doc.pane_of_terminal(&addr)` 幂等检查）将新 pane 写入 `herdr-app`；
  3. CAS 成功后，补打 `herdr.space`、`herdr.tab`、`herdr.seen=0` label；
  4. 若 CAS 失败（如目标 tab 已被删除或重试超限），CLI 立即调用 `hc.kill(&addr)` 回滚，不留幽灵终端。
- **终端 I/O 回退与 `wait-output` 机制**：
  - **防误改尺寸与只读观察**：`hc::AttachOptions` 必传 `cols`/`rows`。纯读与监听必须先 `hc.get` 取目标当前 `terminal.cols/rows`（下限 `(2, 1)`）并设 `observe: true`，零 resize 副作用。
  - `read_pane` 纯文本（无 `--ansi`/`--raw` 且为 `recent`）直接走 `hc.read(addr, lines)`；`visible`、`recent-unwrapped`、`--ansi`、`--raw` 或 `detection` 需准确折行/样式时，建立短生命周期 `observe: true` attach，将初始回放块喂给一次性 `vt::Terminal`，在收到初始回放后经 **30–50ms 短静默窗口**即视为首帧完整并关闭。
  - `write_pane`（`send-text`、`send-keys`、`run`、`agent prompt`）：先 `hc.get` 复用目标当前 `terminal.cols/rows`（下限 `(2, 1)`）建立 `resumed: true` 短 attach。`RawText` 可设 `history: 0` 直写；`Keys` / `Paste` 先读取首帧（30–50ms 静默）喂给一次性 `vt::Terminal` 以获知实时 DECCKM / Kitty Keyboard / Bracketed Paste 模式，再分别调用 `term.key()` / `term.bracketed_paste()` 编码；所有写入统一调用 `AttachWriter::input()` 后关闭（彻底避免 `hc terminal.keys/send` 的 3s quiet 与 60s 草稿等待）。
  - `pane wait-output`：在单一 CLI 引擎下（无论是否存在 TUI）均由 CLI 进程直接建立 `hc.attach(observe: true, history: ..., cols, rows)`，流式喂给进程内局部 `vt::Terminal`，每次 `Output::Bytes` 检查 `read_snapshot` 匹配行，直至命中或 `--timeout` 到期自动关闭。

### 3.3 全局参数与环境变量

#### 全局前缀选项与 `--machine` ID 契约
- `--session <name>` / `--session=<name>`：选择 `hc` 会话与 `rodeo` ctl 目录；优先级：`--session` > `HC_SESSION` > `HERDR_SESSION` > `"default"`。
- `--machine <name>` / `--machine=<name>`：将命令路由到 `hc` 已连接的远端机器（通过 `on: Some(name)`）。
  - **ID 形态契约**：未传 `--machine` 时，按 `rodeo` 既有 `ids::qualify` 约定处理本地与远端对象；显式传入 `--machine <name>` 时，所有查询/变更限定在目标机器的 `herdr-app` 文档，入参兼容裸 ID（`p123`）与匹配前缀（`<name>/p123`），不匹配前缀返回 `invalid_target`，JSON 输出统一为该机器文档内的规范裸 ID（`sp...` / `tb...` / `p...` / `tN`）。
  - 与 `agent attach`、`agent explain --file` 互斥，混用返回退出码 `2`。
  - 远端模式下不继承本地 `HERDR_PANE_ID` / `HC_TERMINAL_ID` / `RODEO_CTL_SOCKET`；`--current` 若无可用目标直接报错。
  - 远端 `worktree` 路径必须为绝对路径、`~` 或以 `~/` 开头，由远端展开。
  - 若目标机器未连接或不可达，返回 `machine_unavailable`。
- 所有带值参数同时支持 `--flag value` 和 `--flag=value`（复用 `herdr` 的 `expand_equals_args` 模式）。

#### 调用方窗格解析链
```text
显式 <pane_id> 或 --pane ID
  └─ 未提供时：--current 要求存在调用方窗格，否则报错退出
       └─ 调用方窗格来源：HERDR_PANE_ID（非空） -> HC_TERMINAL_ID（经 doc.pane_of_terminal() 反查）
            └─ 非 --current 且仍无调用方窗格：回退到当前聚焦窗格（ViewSnapshot.focused_pane）
```

#### 新建终端环境清理与注入
抽取共享纯函数模块 `crates/rodeo/src/terminal_env.rs`（同时由 TUI `app/spawn.rs` 与 CLI `api/hc_ops.rs` 单向调用），在构建 `RunParams.env` 时严格执行以下顺序：
1. 标记/清理继承的外层终端与智能体会话变量（iTerm2 `ITERM_*`/`LC_TERMINAL*`、WezTerm `WEZTERM_*`、Kitty `KITTY_*`、Windows Terminal `WT_*`、tmux `TMUX*`、screen `STY`、Zellij `ZELLIJ*`、Claude Code / Codex / OMP 会话标记）。若 `hc` 支持通过空值/不继承清理则按 `hc` 语义处理，否则显式覆盖为空字符串。
2. 写入默认标识（若调用方未显式设置）：`TERM_PROGRAM=herdr`、`TERM_PROGRAM_VERSION=<rodeo version>`、`fish_handle_reflow=0`（注：运行时 `hc` 可能将 `TERM_PROGRAM` 覆写为 `ghostty`，`HERDR_*` 与 `RODEO_CTL_SOCKET` 始终为权威标识）。
3. 应用 CLI 传入的 `--env KEY=VALUE`（校验非空 key 且无 NUL 字节）。
4. 最后写入权威管理变量（不可被 `--env` 覆盖）：
   - `HERDR_ENV=1`
   - `HERDR_WORKSPACE_ID=<sp_id>`
   - `HERDR_TAB_ID=<tb_id>`
   - `HERDR_PANE_ID=<p_id>`
   - `RODEO_CTL_SOCKET=<current_tui_socket>`（当宿主 TUI 已绑定 ctl socket 时写入，使内部终端触发的 CLI 精准命中当前窗口）

### 3.4 统一 JSON 响应、特殊输出规则与退出码

| 情况 | 输出流 | 格式 | 退出码 |
| :--- | :--- | :--- | :---: |
| 常规成功 | `stdout` | `{"id":"cli:<group>:<cmd>","result":{"type":"<variant>","...":...}}` | `0` |
| `pane read` / `agent read` 成功 | `stdout` | 原始 UTF-8 / ANSI 文本（无 JSON 包裹） | `0` |
| 静默操作成功（`workspace report-metadata`、`pane send-text`、`pane send-keys`、`pane run`、`pane report-agent`、`pane report-agent-session`、`pane release-agent`、`pane report-metadata`） | 无 | 空输出 | `0` |
| `agent explain` 成功 | `stdout` | 默认人类可读文本；`--json` / `--format json` 输出 JSON；`--verbose` 展示完整证据 | `0` |
| 运行时 / API / 超时错误 | `stderr` | `{"id":"cli:<group>:<cmd>","error":{"code":"<code>","message":"<msg>"}}` | `1` |
| CLI 用法 / 参数解析错误 | `stderr` | 人类可读错误与 `usage:` | `2` |
| `--help` / `-h` / `help` | `stdout` / `stderr` | 帮助文本 | `0` |

> 说明：`worktree` 命令始终输出 JSON，`--json` 作为隐藏兼容空操作保留（对齐 `herdr/src/cli/worktree.rs`）。

---

## 4. 状态存储与元数据持久化设计

为避免破坏 Herdr Desktop App 对 `herdr-app` 的解析，所有新增元数据按以下分层存储：

### 4.1 布局文档：`herdr-app`（保持原有 Schema）

- 仅读写既有字段：`spaces[] { id, name, folder, tabs[] { id, name, root } }`、`Node { id, kind, size, title, ... }`。
- `pane_id` = `Node.id`（`p...`），`tab_id` = `Tab.id`（`tb...`），`workspace_id` = `Space.id`（`sp...`），`terminal_id` = `Content::Terminal.terminal`（`tN` 或 `machine/tN`）。

### 4.2 终端标签：`hc` `terminal.label`

既有兼容标签（保持原义）：
- `herdr.space=<sp_id>`、`herdr.tab=<tb_id>`、`herdr.seen=<turn>`、`where=<space> / <tab>`、`herdr.right-click=program|menu`

新增命名空间标签（JSON 字符串）：

| 标签名 | JSON 结构 | 用途与失效规则 |
| :--- | :--- | :--- |
| `rodeo.agent.name` | `{ "name": "reviewer", "owner_app": "claude", "owner_pid": 12345 }` | 实时智能体唯一名称。绑定当前占用者（`owner_pid` / `owner_app`），进程退出、`release-agent` 或占用者变更时自动失效；短暂检测不确定不清除。 |
| `rodeo.agent.hook` | `{ "source": "claude-hook", "agent": "claude", "state": "working", "message": "...", "seq": 7, "updated_ms": 1766380000000 }` | `pane report-agent` 写入的外部生命周期权威。带 `source`/`seq` 单调递增防过期覆盖；`release-agent` 仅在匹配 `source`（且 `seq` 不旧）时清除。 |
| `rodeo.agent.session` | `{ "source": "...", "agent": "claude", "kind": "id", "value": "...", "session_start_source": "...", "resume_argv": ["claude", "--resume", "..."], "seq": 3 }` | `report-agent` / `report-agent-session` 写入的原生会话引用与重启恢复命令。`resume_argv` 首元素须为 `PATH` 上的普通命令名，且任何参数不得含单引号 `'`。 |
| `rodeo.meta` | `{ "title": {...}, "display_agent": {...}, "state_labels": {...}, "tokens": { "<k>": { "source": "...", "expires_ms": 1766380060000 } }, "seqs": { "<src>": 12 } }` | `pane report-metadata` 展示元数据信封。支持 `agent`/`applies_to_source` 守卫（仅守卫 `title`/`display_agent`/`state_labels`，不守卫 `tokens`）、`seq` 去重和 `ttl_ms` 过期清理。 |

- **Pane 用户令牌直通侧边栏（保留键保护 + TTL 一致性）**：
  - `pane report-metadata --token NAME=VALUE` 同步将 `<NAME>=<VALUE>` 写入 `hc` 普通 label（`--clear-token` 或规范化为空时传 `""` 删除），从而复用 `rodeo` 现有侧边栏 `$name` 令牌渲染能力。
  - **保留键黑名单**：禁止使用内部保留键 `where`（以及任何含 `.` 的键，正则已排除 `herdr.*`/`rodeo.*`），命中返回 `invalid_argument`，防止覆盖 `rodeo` 自写的 `where=<space> / <tab>` label。
  - **TTL 过期一致性**：提供统一视图函数 `metadata::effective_tokens(terminal, now_ms)`，同时供 CLI（`PaneInfo.tokens`）与 TUI 侧边栏 `$name` 渲染使用，过滤 `rodeo.meta` 中已过期的令牌，避免裸 `hc` label 残留幽灵值；下次写入元数据时顺带以 `""` 清理过期裸 label。

### 4.3 工作区元数据文档：`rodeo-meta`（独立 `hc` 文档）

- 通过 `hc` `doc.get("rodeo-meta", on)` / `doc.set("rodeo-meta", ..., on)` 读写，经现有 `events.subscribe` 的 `Change::Doc` 事件自动同步。
- **垃圾回收**：`workspace close`（以及连带关闭最后一个 tab 的 `tab close` / `worktree remove`）删除目标 space 时，同步清理 `rodeo-meta` 中对应的 `workspace_id` 条目，避免长期累积孤儿数据。
- 结构：
  ```json
  {
    "workspaces": {
      "sp...": {
        "tokens": {
          "env": { "value": "staging", "expires_ms": 1766383600000 }
        },
        "seqs": {
          "ci-plugin": 42
        }
      }
    }
  }
  ```
- **统一元数据校验规则**（工作区与窗格共用 `src/api/metadata.rs`，严格对齐 `herdr`；固定格式校验全部采用纯 Rust 字符/字节判定）：
  - `--source` / `--applies-to-source`：长度 `1..=80`，仅允许 `[A-Za-z0-9:._-]`。
  - Token key：匹配 `^[A-Za-z0-9_-]{1,32}$`；单次 patch 最多 16 个键；每个资源最多 32 个活跃令牌。
  - 文本规范化：去首尾空白、移除控制字符、截断至最多 80 个字符；规范化后为空的令牌值视作清除。
  - `--ttl-ms`：取值范围 `1..=86_400_000`；省略则永久保留至被替换/清除/资源关闭。
  - `--seq`：同 `--source` 过期上报被静默接受（返回 `Ok {}`）但忽略；每个资源生命周期内最多追踪 32 个不同的带序号来源，清除或过期**不释放**来源名额（超限返回 `metadata_sequence_source_limit`）。

---

## 5. 五大子命令完整接口规范

### 5.1 `rodeo workspace`（7 个子命令）

| 子命令 | 语法 | 响应 `result.type` / 输出 | 核心行为与错误码 |
| :--- | :--- | :--- | :--- |
| `list` | `rodeo workspace list` | `workspace_list { workspaces: [WorkspaceInfo] }` | 按本地优先、远端按名称、文档内顺序输出。 |
| `create` | `rodeo workspace create [--cwd PATH] [--label TEXT] [--env KEY=VALUE]... [--focus] [--no-focus]` | `workspace_created { workspace, tab, root_pane }` | 默认 `--no-focus`。省略 `--cwd` 时遵循 `terminal.new_cwd`（`follow` 取聚焦窗格 cwd）。同时创建首个 tab 与根 pane。 |
| `get` | `rodeo workspace get <workspace_id>` | `workspace_info { workspace }` | 不存在返回 `workspace_not_found`。 |
| `focus` | `rodeo workspace focus <workspace_id>` | `workspace_info { workspace }` | 经 `ViewBackend::apply_view(FocusSpace)` 更新焦点（`CtlBackend` 实时重绘，`FileBackend` 更新 `.view.json`）。 |
| `rename` | `rodeo workspace rename <workspace_id> <label>` | `workspace_info { workspace }` | 支持多词 label（`args[1..].join(" ")`），调 `doc.rename_space()`。 |
| `report-metadata` | `rodeo workspace report-metadata <workspace_id> --source ID [--token NAME=VALUE]... [--clear-token NAME]... [--seq N] [--ttl-ms N]` | 静默 `Ok {}` | 写入 `rodeo-meta` 文档；校验规则见 §4.3。 |
| `close` | `rodeo workspace close <workspace_id> [--group]` | 静默 `Ok {}` | 若目标为含已打开子 worktree 的父仓库工作区且未传 `--group`，保留整个组并返回 `workspace_group_close_required`。**CLI 关闭最后一个工作区不自动补充新 shell**。 |

`WorkspaceInfo` 字段：`workspace_id`、`number`（1-based）、`label`、`focused`、`pane_count`、`tab_count`、`active_tab_id`、`agent_status`（`idle|working|blocked|done|unknown`）、`tokens`、`worktree`（可选 `{ repo_key, repo_name, repo_root, checkout_path, is_linked_worktree }`）。

---

### 5.2 `rodeo worktree`（4 个子命令）

共享约束：所有子命令隐藏接受 `--json` 作为兼容空操作；`--workspace` 与 `--cwd` 互斥；`--trust-repository` 仅在当次 git 命令传入 `-c safe.directory=<resolved_repo_path>`，不修改全局 git 配置。

| 子命令 | 语法 | 响应 `result.type` | 核心行为与错误码 |
| :--- | :--- | :--- | :--- |
| `list` | `rodeo worktree list [--workspace ID \| --cwd PATH] [--trust-repository]` | `worktree_list { source: WorktreeSourceInfo, worktrees: [WorktreeInfo] }` | 复用 `LOOK` 与 `parse_porcelain`；非 git 仓库返回 `not_git_worktree`；linked worktree 作源返回 `linked_worktree_source`。 |
| `create` | `rodeo worktree create [--workspace ID \| --cwd PATH] [--branch NAME] [--base REF] [--path PATH] [--label TEXT] [--focus] [--no-focus] [--trust-repository]` | `worktree_created { workspace, tab, root_pane, worktree }` | 默认 `--no-focus`。`--branch` 省略时自动生成 `worktree/<adj>-<noun>-<hex>`；本地已存在分支直接检出，否则从 `--base`（默认 `HEAD`）新建。省略 `--path` 时置于 `<worktrees.directory>/<repo>/<branch-slug>`。 |
| `open` | `rodeo worktree open [--workspace ID \| --cwd PATH] (--path PATH \| --branch NAME) [--label TEXT] [--focus] [--no-focus] [--trust-repository]` | `worktree_opened { workspace, tab, root_pane, worktree, already_open }` | `--path` 与 `--branch` 互斥且必选其一。拒绝 bare/prunable（`worktree_not_found`）。若已有对应 space 则复用并返回 `already_open: true`（仅 `--focus` 时切焦点）。 |
| `remove` | `rodeo worktree remove --workspace ID [--force] [--trust-repository]` | `worktree_removed { workspace_id, path, forced }` | 校验目标为 linked worktree（否则返回 `not_linked_worktree`）。执行 `git -C <main> worktree remove [--force] <path>`，**从不删除分支**；脏检出未加 `--force` 返回明确错误。成功后关闭对应 space 并 kill 其终端。 |

---

### 5.3 `rodeo tab`（6 个子命令）

| 子命令 | 语法 | 响应 `result.type` / 输出 | 核心行为与错误码 |
| :--- | :--- | :--- | :--- |
| `list` | `rodeo tab list [--workspace <workspace_id>]` | `tab_list { tabs: [TabInfo] }` | 省略 `--workspace` 时返回所有工作区标签页。 |
| `create` | `rodeo tab create [--workspace <workspace_id>] [--cwd PATH] [--label TEXT] [--env KEY=VALUE]... [--focus] [--no-focus]` | `tab_created { tab, root_pane }` | 默认 `--no-focus`。省略 `--workspace` 取当前活动工作区，无则报 `workspace_not_found`。 |
| `get` | `rodeo tab get <tab_id>` | `tab_info { tab }` | 不存在返回 `tab_not_found`。 |
| `focus` | `rodeo tab focus <tab_id>` | `tab_info { tab }` | 经 `ViewBackend::apply_view(FocusTab)` 更新焦点（`CtlBackend` 实时重绘，`FileBackend` 更新 `.view.json`）。 |
| `rename` | `rodeo tab rename <tab_id> <label>` | `tab_info { tab }` | 支持多词 label，调 `doc.rename_tab()`。 |
| `close` | `rodeo tab close <tab_id>` | 静默 `Ok {}` | 关闭最后标签页会连带关闭工作区；若启用 `ui.confirm_close` 且该工作区是含已打开子 worktree 的父仓库（复用 [groups.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/groups.rs) `close_group()`），返回 `confirmation_required`。 |

`TabInfo` 字段：`tab_id`、`workspace_id`、`number`（1-based）、`label`、`focused`、`pane_count`、`agent_status`。

---

### 5.4 `rodeo pane`（25 个子命令）

#### A. 查询与几何类（7 个）

| 子命令 | 语法 | 响应 `result.type` | 说明 |
| :--- | :--- | :--- | :--- |
| `list` | `rodeo pane list [--workspace <workspace_id>]` | `pane_list { panes: [PaneInfo] }` | 含 `pane_id`、`terminal_id`、`workspace_id`、`tab_id`、`focused`、`cwd`、`foreground_cwd`、`label`、`agent`、`title`、`terminal_title`、`terminal_title_stripped`、`display_agent`、`agent_status`、`state_labels`、`tokens`、`agent_session`、`scroll`、`revision`。 |
| `current` | `rodeo pane current [--pane ID \| --current]` | `pane_current { pane }` | 按 §3.3 调用方窗格解析链返回。 |
| `get` | `rodeo pane get <pane_id>` | `pane_info { pane }` | 不存在返回 `pane_not_found`。 |
| `layout` | `rodeo pane layout [--pane ID \| --current]` | `pane_layout { layout: PaneLayoutSnapshot }` | 从 `TabGeom` 映射 `{ workspace_id, tab_id, zoomed, area, focused_pane_id, panes, splits }`。 |
| `process-info` | `rodeo pane process-info [--pane ID \| --current]` | `pane_process_info { process_info }` | 由 `hc::Terminal.pid` + `foreground { pid, name, argv, cwd }` 构建（跨机原生支持）。 |
| `neighbor` | `rodeo pane neighbor --direction left\|right\|up\|down [--pane ID \| --current]` | `pane_neighbor { neighbor }` | 调用 `TabGeom::neighbor()`；zoom 状态下仅单窗格，`neighbor_pane_id` 为 `null`。 |
| `edges` | `rodeo pane edges [--pane ID \| --current]` | `pane_edges { edges }` | 4 个方向分别取 `neighbor().is_none()`，附带 `layout`。 |

#### B. 焦点、缩放、调整、重命名与输入策略类（5 个）

| 子命令 | 语法 | 响应 `result.type` | 说明 |
| :--- | :--- | :--- | :--- |
| `focus` | `rodeo pane focus --direction left\|right\|up\|down [--pane ID \| --current]` | `pane_focus_direction { focus }` | 有邻居则经 `ViewBackend::apply_view` 切焦点，并**由 CLI 直接调用 `hc.label` 写入 `herdr.seen=<turn>`**（不依赖 TUI `reconcile::write_seen()` 或宿主 `host_focused` 状态）；无邻居返回 `changed: false, reason: "no_neighbor"`。 |
| `resize` | `rodeo pane resize --direction left\|right\|up\|down [--amount FLOAT] [--pane ID \| --current]` | `pane_resize { resize }` | 默认 `amount = RESIZE_STEP`（`0.05`）；校验有限正数；调 `doc.resize_pane()`。无变化返回 `changed: false, reason: "unchanged"`。 |
| `zoom` | `rodeo pane zoom [<pane_id> \| --pane ID \| --current] [--toggle \| --on \| --off]` | `pane_zoom { zoom }` | 三模式互斥（默认 `--toggle`）；准确返回 `single_pane` / `already_zoomed` / `already_unzoomed`。 |
| `rename` | `rodeo pane rename <pane_id> <label> \| --clear` | `pane_info { pane }` | 写入/清空 `Node.title`。 |
| `input` | `rodeo pane input [<pane_id> \| --pane ID \| --current] --right-click herdr\|pane` | `pane_info { pane }` | 写 `hc` label `herdr.right-click=menu|program`；`--current` 无调用方窗格时报错。 |

#### C. 布局变更类（4 个）

| 子命令 | 语法 | 响应 `result.type` | 说明 |
| :--- | :--- | :--- | :--- |
| `split` | `rodeo pane split [<pane_id> \| --pane ID \| --current] --direction right\|down [--ratio FLOAT] [--cwd PATH] [--env KEY=VALUE]... [--right-click herdr\|pane] [--focus] [--no-focus]` | `pane_info { pane }` | 默认 `--no-focus`；`right` → `Axis::Row`，`down` → `Axis::Column`。`--ratio` 限定 `(0.1..=0.9)`（clamp 或拒非有限值）。`--current` 无调用方窗格时报错。 |
| `swap` | `rodeo pane swap --direction left\|right\|up\|down [--pane ID \| --current]`<br>`rodeo pane swap --source-pane ID --target-pane ID` | `pane_swap { swap }` | 两种形式互斥。支持 `no_neighbor` / `same_pane` / `not_found` / `cross_tab` 原因返回。 |
| `move` | `rodeo pane move <pane_id> --tab <tab_id> --split right\|down [--target-pane ID] [--ratio FLOAT] [--focus \| --no-focus]`<br>`rodeo pane move <pane_id> --new-tab [--workspace ID] [--label TEXT] [--focus \| --no-focus]`<br>`rodeo pane move <pane_id> --new-workspace [--label TEXT] [--tab-label TEXT] [--focus \| --no-focus]` | `pane_move { move_result }` | **注意：默认 `--focus` 为 `true`**（对齐 `herdr`）。目标必选其一。移动后保持 `pane_id` 不变，同步更新终端 `herdr.space` / `herdr.tab` labels，自动折叠源侧空容器/空 tab/空 space；`previous_pane_id` 记录原 ID。跨工作区/跨机器说明：一期 `move` 仅限同机器 `herdr-app` 文档内移动（跨机器返回 `cross_machine_move_unsupported`）。 |
| `close` | `rodeo pane close <pane_id>` | 静默 `Ok {}` | 校验 `node.closable()`；调 `doc.close_pane()` 并 `hc.kill()` 终端。 |

#### D. 终端 I/O 与输出等待类（5 个）

| 子命令 | 语法 | 输出 | 说明 |
| :--- | :--- | :--- | :--- |
| `read` | `rodeo pane read <pane_id> [--source visible\|recent\|recent-unwrapped\|detection] [--lines N] [--format text\|ansi] [--ansi] [--raw]` | 原始文本 `stdout` | 默认 `--source recent`、`--format text`、`--lines 80`（仅对 `recent`/`recent-unwrapped` 默认 80 行；`visible`/`detection` 省略 `--lines` 返回完整快照）。`--ansi` 设 `format=ansi`；`--raw` 设 `format=ansi, strip_ansi=false`；`detection` 始终返回纯文本。 |
| `send-text` | `rodeo pane send-text <pane_id> <text>` | 静默 | 多参数空格拼接；写入原始文本，不附加 Enter。 |
| `send-keys` | `rodeo pane send-keys <pane_id> <key> [key ...]` | 静默 | **写入前全量校验所有按键**，任一非法返回 `invalid_key` 且不写任何字节。 |
| `run` | `rodeo pane run <pane_id> <command>` | 静默 | 遵循当前 bracketed paste 模式，原子写入粘贴文本 + Enter。 |
| `wait-output` | `rodeo pane wait-output <pane_id> (--match TEXT \| --regex PATTERN) [--source visible\|recent\|recent-unwrapped] [--lines N] [--timeout MS] [--raw]` | `output_matched { pane_id, revision, matched_line, read }` | 先立即检查当前快照；否则由 CLI 进程直接开 `hc.attach(observe: true, history: ..., cols, rows)` 流式喂给进程内局部 `vt::Terminal`，每次 `Output::Bytes` 检视匹配直至单行子串或 Rust `regex` 命中。省略 `--timeout` 无限等待。超时返回 `timeout`（退出码 `1`）。 |

**读取来源语义表**：

| `--source` | `pane read` / `agent read` 含义 | `pane wait-output` 含义 |
| :--- | :--- | :--- |
| `visible` | 当前渲染视口屏幕 | 当前渲染视口屏幕 |
| `recent`（默认） | 带终端软折行的最近回滚内容（默认 80 行） | 搜索未折行最近回滚内容（默认 80 行） |
| `recent-unwrapped` | 合并软折行后的最近回滚内容（默认 80 行） | 搜索未折行最近回滚内容（默认 80 行） |
| `detection` | 底部检测缓冲区纯文本快照 | （不支持作为 `wait-output` 来源） |

**按键语法规范（`src/api/keys.rs`）**：

- 普通可打印字符：单字符 `a`、`Z`、`0`、`/` 等。
- 特殊键：`enter`、`tab`、`esc`（兼容别名 `escape`）、`backspace`、`delete`、`insert`、`space`、`left`、`right`、`up`、`down`、`home`、`end`、`pageup`、`pagedown`。
- 功能键：`f1`..`f24`（大小写不敏感）。
- 命名标点：`minus`（`-`）、`plus`（`+`）、`equal`（`=`）、`backtick`（`` ` ``）、`comma`、`.`/`period`、`slash`、`backslash`、`semicolon`、`quote`、`lbracket`/`rbracket`。
- 修饰键前缀（可组合，大小写不敏感）：`ctrl+` / `control+`、`alt+` / `meta+`、`shift+`（如 `ctrl+h`、`control+j`、`alt+x`、`shift+tab`）。
- 旧式别名：`C-c`、`c-c`、`M-x`、`S-tab` 等归一化为标准修饰组合。

#### E. Hook 上报与元数据类（4 个）

| 子命令 | 语法 | 输出 |
| :--- | :--- | :--- |
| `report-agent` | `rodeo pane report-agent <pane_id> --source ID --agent LABEL --state idle\|working\|blocked\|unknown [--message TEXT] [--seq N] [--agent-session-id ID] [--agent-session-path PATH] [-- RESUME_COMMAND...]` | 静默 |
| `report-agent-session` | `rodeo pane report-agent-session <pane_id> --source ID --agent LABEL [--seq N] [--agent-session-id ID] [--agent-session-path PATH] [--session-start-source SOURCE] [-- RESUME_COMMAND...]` | 静默 |
| `release-agent` | `rodeo pane release-agent <pane_id> --source ID --agent LABEL [--seq N]` | 静默 |
| `report-metadata` | `rodeo pane report-metadata <pane_id> --source ID [--agent LABEL] [--applies-to-source ID] [--title TEXT\|--clear-title] [--display-agent TEXT\|--clear-display-agent] [--state-label STATUS=TEXT]... [--clear-state-labels] [--token NAME=VALUE]... [--clear-token NAME]... [--seq N] [--ttl-ms N]` | 静默 |

---

### 5.5 `rodeo agent`（11 个子命令）

#### 目标解析与命名规范
- `<target>` 仅接受：
  1. 实时唯一的智能体名称（存 `rodeo.agent.name` label，须匹配 `^[a-z][a-z0-9_-]{0,31}$`）；
  2. 当前承载智能体的 `pane_id`。
- 明确拒绝裸 `terminal_id` 与单独的 `kind` 标签；不满足返回 `agent_not_found` 或 `agent_not_ready`。

#### 三源状态融合优先级真值表（防退回壳残留与多源冲突）

| 优先级 | 条件 | 判定结果 | `source_authority` |
| :---: | :--- | :--- | :--- |
| 1 | `foreground.name` 为交互式 shell（`sh`/`bash`/`zsh`/`fish`/`nu`/`pwsh`/`dash`/`ksh`/`tcsh`/`csh`）**且**无匹配当前占用者的活跃非释放 `rodeo.agent.hook` | 忽略残留 OSC 7501 状态（不计入活跃 agent，同时使 `rodeo.agent.name` 失效） | — |
| 2 | 存在未释放且匹配当前占用者的 `rodeo.agent.hook` | 由 hook 决定 `working` / `blocked` / `idle` / `unknown`；若 hook 为 `idle` 且 `turn > herdr.seen`，则展示为 `done` 直至 `focus` 抬升 `herdr.seen` | `"hook"`（若同时有有效 OSC 7501 则为 `"combined"`） |
| 3 | 非 shell 前台、无 hook、存在 OSC 7501 `terminal.status` | 沿用 `agents::state()`：`working`、`blocked`/`error` → `blocked`，否则 `turn > herdr.seen` → `done`，否则 `idle` | `"osc7501"` |
| 4 | 前台进程名匹配下方 24 种已知 agent 可执行名，但既无 hook 也无 OSC 7501 | 识别为对应 `kind`，`state = unknown` | `"foreground"` |

#### 支持的 24 种 `kind` 及默认可执行命令

| `kind` | 默认命令 | `kind` | 默认命令 | `kind` | 默认命令 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `pi` | `pi` | `omp` | `omp` | `droid` | `droid` |
| `claude` | `claude` | `mastracode` | `mastracode` | `amp` | `amp` |
| `codex` | `codex` | `opencode` | `opencode` | `grok` | `grok` |
| `gemini` | `gemini` | `copilot` | `copilot` | `hermes` | `hermes` |
| `cursor` | `cursor-agent` | `kimi` | `kimi` | `kilo` | `kilo` |
| `devin` | `devin` | `kiro` | `kiro-cli` | `qodercli` | `qodercli` |
| `agy` | `agy` | `qwen` | `qwen` | `letta` | `letta` |
| `cline` | `cline` | `maki` | `maki` | `muse` | `muse` |

#### 子命令一览

| 子命令 | 语法 | 响应 `result.type` / 输出 | 核心行为与错误码 |
| :--- | :--- | :--- | :--- |
| `list` | `rodeo agent list` | `agent_list { agents: [AgentInfo] }` | 汇总所有承载活跃智能体（`hook` / `osc7501` / `foreground`）的窗格。 |
| `get` | `rodeo agent get <target>` | `agent_info { agent }` | 含 `terminal_id`, `name`, `agent`, `agent_status`, `workspace_id`, `tab_id`, `pane_id`, `focused`, `cwd`, `foreground_cwd`, `agent_session`, `tokens` 等。 |
| `read` | `rodeo agent read <target> [--source visible\|recent\|recent-unwrapped\|detection] [--lines N] [--format text\|ansi] [--ansi]` | 原始文本 `stdout` | 解析 `<target>` → `pane_id` 后复用 `pane read`。 |
| `send-keys` | `rodeo agent send-keys <target> <key> [key ...]` | `ok {}`（或对齐 `pane send-keys` 错误 JSON） | 解析并校验目标当前仍承载智能体，全量校验按键后复用 `pane send-keys`。 |
| `prompt` | `rodeo agent prompt <target> <text> [--wait] [--until STATUS]... [--timeout MS]` | `agent_prompted { agent }` | 校验非空；`--until`/`--timeout` 无 `--wait` 时报用法错误（exit 2）；当前 `blocked` 拒写并返回 `agent_blocked`。全部在 CLI 进程异步任务中完成：经 `ViewBackend::write_pane`（Live TUI 走 `AttachWriter`，无 TUI 走短 attach）按 bracketed paste + **300ms 延迟 Enter** 提交。带 `--wait` 时状态机：<br>1. 若起始为非 `working`，提交后 5s 内未观察到 `working`/`blocked` → 返回 `agent_prompt_stalled`（若 `--timeout` 先到则返回 `timeout`）；<br>2. 观察到活动后（或起始已 `working`），等待首个匹配 `--until`（默认 `[idle, done, blocked]`）的状态。 |
| `rename` | `rodeo agent rename <target> <name> \| --clear` | `agent_info { agent }` | 校验名称正则与实时唯一性，写/清 `rodeo.agent.name` label。 |
| `focus` | `rodeo agent focus <target>` | `agent_info { agent }` | 经 `ViewBackend::apply_view` 聚焦目标 pane，并**由 CLI 直接调用 `hc.label` 将 `herdr.seen` 抬升至 `turn`**（不受宿主窗口是否聚焦限制）。 |
| `wait` | `rodeo agent wait <target> [--until STATUS]... [--timeout MS]` | `wait_matched` / `agent_info` | 默认 `--until [idle, done, blocked]`（须显式传 `--until unknown` 才匹配 `unknown`）；先查当前状态，命中即返回，否则订阅 `hc` `events.subscribe` 等待。省略 `--timeout` 无限等待。 |
| `attach` | `rodeo agent attach <target> [--takeover]` | 交互式终端流 | 解析 `<target>` → `terminal_id`，进入 raw mode 直连 `hc.attach`。支持 `ctrl+b q` 分离、`ctrl+b ctrl+b` 透传字面 `ctrl+b`；拒绝与 `--machine` 混用。 |
| `start` | `rodeo agent start <name> --kind KIND --pane ID [--timeout MS] [-- <agent-args...>]` | `agent_started { agent, argv }` | 校验 `name` 格式与唯一性、24 种 `KIND`、`timeout` 范围 `(3000, 300000]`（默认 `30000`）。检查前台为交互式 shell（若 shell 正在初始化最多重试 2s，否则返回 `agent_pane_busy`）。启动命令并写 `rodeo.agent.name`，等待预期 `kind` 成为当前占用者且状态就绪；启动期间若检测到 `blocked` 立即返回 `agent_not_ready`（保留名称以便 `read`/`send-keys`）；超时或失败清理/报告 `timeout`/`agent_start_failed`。 |
| `explain` | `rodeo agent explain <target> [--json \| --format text\|json] [--verbose]`<br>`rodeo agent explain --file PATH --agent LABEL [--json \| --format text\|json] [--verbose]` | 文本或 JSON | 实时模式返回 `{ agent, state, source_authority: "osc7501"|"hook"|"combined"|"foreground", osc7501_status, turn, herdr_seen, hook, session, foreground, warning }`。第一阶段 `--file` 返回 `error.code = "unsupported_operation"`（提示离线 manifest 检测将在后续阶段评估）。 |

---

## 6. 各 Crate 模块划分与精确改造清单

### 6.1 `crates/hc`
- **本期无需修改**：直接复用既有 `doc_get`、`doc_set`、`run`、`kill`、`label`、`read`、`exec`、`attach`、`events.subscribe`。
- 不再封装 `terminal.send` / `terminal.keys` / `terminal.wait` / `terminal.interrupt`（规避 `hc` 默认 quiet/草稿等待与死代码，确保 Live 与 Headless 按键/文本发送行为一致）。

### 6.2 `crates/doc`
- 文件：[crates/doc/src/tree.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/doc/src/tree.rs)、[crates/doc/src/edit.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/doc/src/edit.rs)
- 新增原语与单元测试：
  - `split_pane_with_ratio(&mut self, target: &str, axis: Axis, pane: Node, ratio: f32) -> Result<Option<String>, Error>`（按 `ratio` 分配权重，范围校验 `0.1..=0.9`，其余逻辑复用 `split_pane`）
  - `Moved { closed_tab: Option<String>, closed_space: Option<String>, created_tab: Option<String>, created_space: Option<String>, pane_id: String }`
  - `move_pane_to_tab(&mut self, pane: &str, tab: &str, target_pane: Option<&str>, axis: Axis, ratio: Option<f32>) -> Result<Moved, Error>`
  - `move_pane_to_new_tab(&mut self, pane: &str, space: Option<&str>, tab_id: &str, tab_label: &str) -> Result<Moved, Error>`
  - `move_pane_to_new_workspace(&mut self, pane: &str, space_id: &str, space_label: &str, folder: &str, tab_id: &str, tab_label: &str) -> Result<Moved, Error>`
  - 不变量：从原位置移除后自动 `collapse`；源 tab 变空自动删除源 tab；源 space 变空自动删除源 space；若目标就是源所在唯一单窗格 tab 则返回无变更（`same_tab`）。

### 6.3 `crates/vt`
- 文件：新建 `crates/vt/src/export.rs`，修改 [crates/vt/src/term.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/vt/src/term.rs) 与 `crates/vt/src/lib.rs`
- 新增公开 API：
  ```rust
  pub enum ReadSource { Visible, Recent, RecentUnwrapped, Detection }
  pub enum ReadFormat { Text, Ansi }
  pub struct ReadSnapshot { pub text: String, pub truncated: bool }

  impl Terminal {
      pub fn read_snapshot(
          &self,
          source: ReadSource,
          lines: Option<usize>,
          format: ReadFormat,
      ) -> ReadSnapshot;
  }
  ```
- 复用现有 `Grid` / `TextRow.wrapped`：
  - `Visible`：仅当前视口行；省略 `lines` 返回全视口，指定则返回最后 `lines` 行。
  - `Recent`：从回滚+屏幕末尾选取最后 `lines.unwrap_or(80)` 个已渲染行，保留软折行。
  - `RecentUnwrapped`：先取最后 `lines.unwrap_or(80)` 个已渲染行，再按 `wrapped` 标志拼接逻辑行。
  - `Detection`：底部检测缓冲区纯文本（忽略 `format`）。
  - `ReadFormat::Ansi`：根据单元格 fg/bg（默认/索引/RGB）与属性（bold/dim/italic/underline/blink/reverse/strike）生成最小化 SGR 序列并在行尾 reset。

### 6.4 `crates/config`
- 文件：[crates/config/src/paths.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/config/src/paths.rs)
- 新增路径辅助：
  - `Paths::ctl_dir(&self, session: &str) -> PathBuf`（对 session 名做确定性 8 位 hex 哈希 `<hash8>`；优先 `$XDG_RUNTIME_DIR/rodeo/ctl/<hash8>`，未设置或路径偏长时回退 `/tmp/rodeo-<uid>/<hash8>`，确保 `sun_path` 恒安全低于 macOS 103 字节上限）
  - `Paths::ctl_socket(&self, session: &str, pid: u32) -> PathBuf`
  - `Paths::ctl_active(&self, session: &str) -> PathBuf`
  - 提供 `RODEO_CTL_SOCKET` 覆盖判断。

### 6.5 `crates/rodeo`
- [crates/rodeo/Cargo.toml](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/Cargo.toml)：增加 `serde = { version = "1", features = ["derive"] }`、`regex = "1"`（仅用于 `pane wait-output --regex`），并为 `tokio` 增加 `"net"` feature（供 `ctl.rs` 使用 `UnixListener`/`UnixStream`；三者均已在 `Cargo.lock` 中，零新增外部依赖）。
- 新增核心纯函数模块 `crates/rodeo/src/terminal_env.rs`（与 `groups.rs`、`agents.rs` 平级）：环境清理 + `HERDR_*` / `TERM_PROGRAM` / `fish_handle_reflow` / `RODEO_CTL_SOCKET` 注入 + 共享 `shell_argv` / `expand`，由 `app/spawn.rs` 与 `api/hc_ops.rs` 单向复用。
- 新增核心领域模块 `crates/rodeo/src/worktree.rs`（与 `groups.rs`、`agents.rs` 平级）：共享 Git worktree 操作层（`LOOK`、`ADD`、`REMOVE`、`-c safe.directory`、porcelain 解析），由 `overlay/worktree.rs`、`app/worktree.rs` 与 `api/handlers/worktree.rs` 单向依赖，避免外层 `api/` 反向渗透核心层。
- 新增模块树 `crates/rodeo/src/api/`：
  - `mod.rs`：共享分发入口、错误码常量、`CtlRequest`/`CtlResponse`、`PaneInput`
  - `schema.rs`：**仅冻结公共响应信封 + 5 大核心实体**（`SuccessResponse`、`ErrorResponse`、`WorkspaceInfo`、`WorktreeInfo`、`TabInfo`、`PaneInfo`、`AgentInfo`、`RodeoMetaDoc`）；命令组专有 DTO（如 `PaneLayoutSnapshot`、`WorktreeSourceInfo`、`ExplainResult`）下沉到各自 handler 模块
  - `backend.rs`：极简 4 原语 `ViewBackend` trait 及其两种实现 `CtlBackend`（Live TUI）与 `FileBackend`（`.view.json` + 默认 `120x40`）
  - `ctl.rs`：TUI 端 `UnixListener` 服务端（仅处理 `get_view`/`apply_view`/`read_pane`/`write_pane(PaneInput)` 4 个同步原语）与 CLI 端连接/死 socket 清理客户端
  - `hc_ops.rs`：共享 `hc` 底座与低层原语（`doc_edit_cas`、防抢收养两阶段创建+失败回滚、`observe: true`/`resumed: true` 短 attach、`resolve_pane_target`、`build_pane_info`、`read_pane`、`send_keys_to_pane`、`send_paste_to_pane`、`focus_pane_and_mark_seen`）
  - `keys.rs`：原版 `herdr` 按键语法解析与校验器，输出 `crossterm::event::KeyEvent`（实际字节编码统一复用 `vt::Terminal::key()`，适配实时 DECCKM / Kitty Keyboard）
  - `metadata.rs`：`rodeo-meta` 文档模型、纯 Rust 校验/规范化/TTL 过期逻辑、保留键 `where` 黑名单与统一视图函数 `effective_tokens()`
  - `attach.rs`：`agent attach` 交互式 raw mode 转发（处理 `ctrl+b q` 分离与 `ctrl+b ctrl+b` 透传）
  - `handlers/{mod,workspace,tab,worktree,pane,pane_layout,pane_io,agent}.rs`：五大命令组处理器（`handlers/pane.rs` 为轻量顶层分发壳与 `--help`，委托 `pane_layout.rs` 与 `pane_io.rs`）
- 修改既有文件：
  - [cli.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/cli.rs) 与 [main.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/main.rs)：扩展 `--session`、`--machine`、`workspace`/`worktree`/`tab`/`pane`/`agent` 命令组路由、帮助文本与退出码 `0/1/2`。
  - [app/resume.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/resume.rs)：将 `Resume::save()` 的固定临时文件 `path.with_extension("tmp")` 改为带 `<pid>.<seq>` 的唯一临时文件后原子 `rename`，消除多进程并发写 `.view.json` 竞态。
  - [runtime.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/runtime.rs) 与 [app/mod.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/mod.rs)：启动/关闭 `ctl` listener，在 `FocusGained` 时更新 `active.json`，仅挂接 4 个纯同步 `ctl` 原语（其中 `write_pane` 使用实时 `pane.term` 编码 `PaneInput` 并调 `AttachWriter::input()`）与 `rodeo-meta` 缓存（**不新增异步业务任务，不改动 `app/docs.rs`**，聚焦未到达 pane 直接复用既有 `view.want_focus`）。
  - [app/spawn.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/spawn.rs)：仅在 `Spawn` 中补传 `pane_id` 并调用 `terminal_env::build_env(...)` 注入并清理 `HERDR_*`、`TERM_PROGRAM=herdr`、`fish_handle_reflow=0` 与宿主 `RODEO_CTL_SOCKET`（**保持 `open_pane` 既有签名与聚焦行为不变**）。
  - [app/worktree.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/worktree.rs)：复用 `crate::worktree` 共享实现。
  - [agents.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/agents.rs)：按 §5.5 三源状态融合真值表融合 `rodeo.agent.hook`、退回交互式 shell 守卫、`rodeo.agent.name` 与 `rodeo.agent.session`。
  - [app/conn.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/conn.rs) & `crates/rodeo/src/sidebar/`：订阅 `Change::Doc` 时同时响应 `name == "rodeo-meta"`；侧边栏 `$name` 令牌经 `metadata::effective_tokens()` 过滤过期项。

---

## 7. 里程碑拆分、关键风险与验证方案

### 7.1 分阶段里程碑

| 里程碑 | 交付内容 | 完成标准 |
| :--- | :--- | :--- |
| **M0 — 基础设施底座** | `crates/doc` 布局原语（`split_pane_with_ratio`/`move_pane_*`）、`crates/vt` 快照导出、`crates/config` 短哈希 ctl 路径、`app/resume.rs` 唯一临时文件修复、`crate::worktree` 核心领域层、`crate::terminal_env` 纯函数模块、`api/{schema,backend,ctl,hc_ops,metadata,keys,attach}`、`cli.rs`/`main.rs` 路由框架、`spawn.rs` 补传 `pane_id` 并调用 `terminal_env`（`crates/hc` 与 `app/docs.rs` **零改动**，`open_pane` 签名不变） | 单测全部通过；`CtlBackend` 与 `FileBackend` 均通过 4 原语契约验证 |
| **M1 — `workspace` + `tab` + `worktree`** | `workspace`（7 子命令 + `rodeo-meta` 文档与 GC）、`tab`（6 子命令）、`worktree`（4 子命令 + 复用 `crate::worktree`） | 双后端集成测试通过；worktree group close 保护与 `--trust-repository` 验证通过 |
| **M2 — `pane` 全量（25 个子命令）** | 查询/几何、焦点/缩放/调整/重命名/输入策略、拆分/交换/移动/关闭、`read`/`send-text`/`send-keys`/`run`/`wait-output`、`report-*`/`release-agent` | 双后端集成测试通过；按键全量校验、zoom 语义、`wait-output` 匹配/超时验证通过 |
| **M3 — `agent` 全量（11 个子命令）+ 回归** | `list`/`get`/`read`/`send-keys`/`prompt`/`rename`/`focus`/`wait`/`attach`/`start`/`explain`、文档更新（同步修订 `docs/parity.md`） | `cargo clippy --workspace --all-targets` 与 `cargo test --workspace` 全绿；隔离环境 E2E 全通过 |

### 7.2 关键风险与对策

| 风险 | 影响 | 对策 |
| :--- | :--- | :--- |
| macOS `sun_path` 103 字节上限 | 路径超长导致 `UnixListener::bind` 失败并静默降级 | session 名做 8 位 hex 短哈希，必要时回退 `/tmp/rodeo-<uid>/<hash8>/<pid>.sock`（`0700`），路径恒 < 65 字节；子终端注入 `RODEO_CTL_SOCKET` 精准命中宿主。 |
| 在 `LocalSet` 主循环内阻塞等待 I/O | 冻结 TUI 渲染与按键响应 | `ctl` 仅暴露 4 个纯内存同步原语，所有异步 RPC/git/等待全部在 CLI 进程自己的 tokio runtime 内执行，天然零阻塞。 |
| `herdr-app` 多客户端并发写冲突 | CLI 与 Desktop App 同时修改布局导致编辑丢失 | CLI 统一走 `hc_ops::doc_edit_cas`（上限 16 次重试），TUI 走 `Slot` 冲突合并队列，并以回归测试验证往返兼容。 |
| `.view.json` 多进程并发写竞态 | 多个 CLI 同时 `focus`/`zoom` 覆盖固定 `.tmp` 触发 `ENOENT` | `Resume::save()` 改用 `<stem>.<pid>.<seq>.tmp` 唯一临时文件后原子 `rename`。 |
| CLI 新建终端与 TUI `adopt_orphans()` 竞态 | CAS 冲突/延迟 >2s 被抢收养生成错乱 `pane_id`，或 CAS 失败留幽灵终端 | `hc.run` 先不写 `herdr.space`/`herdr.tab`，CAS 成功后补打 labels；CAS 失败立即 `hc.kill` 回滚。 |
| 盲编字节丢失实时 VT 模式 | `send-keys up`/`shift+tab`/`run`/`prompt` 在 TUI 程序中错乱 | `ctl` `write_pane` 传语义化 `PaneInput`，统一复用目标实时 `vt::Terminal::key()` / `bracketed_paste()` 与 `AttachWriter::input()`。 |
| 元数据保留键冲突与 TTL 幽灵令牌 | 覆盖 `where` label 或过期令牌仍显示在侧边栏 | 禁止 `where` 保留键；侧边栏与 CLI 统一调用 `metadata::effective_tokens()` 过滤过期项；`workspace close` 同步清理 `rodeo-meta`。 |
| `--no-focus` / `--focus` 默认值不一致 | 脚本自动化意外抢焦点或移动后未跟随 | `workspace create`、`worktree create/open`、`tab create`、`pane split` 默认 `--no-focus`；`pane move` 默认 `--focus`。 |
| 陈旧 `rodeo.agent.name` 与 OSC 7501 残留 | 进程退回 shell 后仍误判为智能体 | 执行 §5.5 三源状态融合真值表：交互式 shell 且无活跃 hook 时忽略残留 OSC 7501 并失效 `rodeo.agent.name`。 |
| 父工作树误关闭连带毁掉子 worktree | 丢失工作树上下文 | `workspace close` 未带 `--group` 强制返回 `workspace_group_close_required`；`tab close` 在 `ui.confirm_close` 开启时返回 `confirmation_required`。 |
| `pane read` 与 `wait-output` 折行语义差异 | 日志正则匹配被软折行打断 | 严格按 §5.4D 表：`wait-output` 下 `recent` 与 `recent-unwrapped` 均搜索未折行快照。 |

### 7.3 测试与验收矩阵

1. **单元测试**：
   - `cargo test -p rodeo-doc -p rodeo-vt -p rodeo-config`
   - 覆盖：`split_pane_with_ratio` / `move_pane_*` 折叠与边界、`vt::read_snapshot` 四来源与 ANSI SGR、`api/keys.rs` 按键语法、`api/metadata.rs` 规范化/TTL/保留键/32 来源上限、`agents.rs` 三源状态融合真值表、`Resume::save()` 并发原子写、CLI 参数解析与 `--flag=value` 展开。
2. **双后端集成测试（基于隔离 `hc::testing::TestCore`）**：
   - **`CtlBackend`（Live TUI）**：启动 `Runner` 绑定隔离 `RODEO_CTL_SOCKET`，调用 CLI 验证 4 个原语、焦点/缩放实时同步、`herdr.seen` 标记、真实 `TabGeom`、`AttachWriter` 即时输入、非阻塞渲染。
   - **`FileBackend`（Headless）**：无 TUI 运行时执行 `workspace`/`worktree`/`tab`/`pane`/`agent` 全命令组，验证 `herdr-app` doc 变更、`.view.json` 更新、`rodeo-meta` CAS 重试与 GC、短 attach 零延迟发送、Desktop App Schema 兼容性。
3. **端到端测试**：
   - 独立 temp 根目录设置 `HOME`、`HC_SESSION`、`XDG_RUNTIME_DIR`、`XDG_STATE_HOME`、`XDG_CONFIG_HOME`、`RODEO_CTL_SOCKET`、`HC_SETTLE_MS=0`。
   - 覆盖：`agent prompt --wait`（含 5s `agent_prompt_stalled` 与 `agent_blocked`）、`agent start`（2s shell init 重试与 `agent_not_ready`）、`worktree create/open/remove --force`、`pane wait-output --match/--regex/--timeout`、`agent attach` 分离。
4. **质量门禁**：
   - `cargo clippy --workspace --all-targets`（零 error、遵守 `unsafe_code = "deny"` 与 `clippy::all = "deny"`）
   - `cargo test --workspace` 全通过。

---

## 8. 并行开发方案

### 8.1 依赖 DAG 与并行可行性分析

精简重构后，`crates/hc` 本期 **0 改动**；其余底层 crate `rodeo-doc`、`rodeo-vt`、`rodeo-config` 彼此零依赖，Wave 1 从原先 5 条不均衡轨道收敛为 **4 条均衡且零冲突的并行轨道**。

在 `crates/rodeo` 内部，依靠 **3 个解耦点** 实现 5 个命令组无冲突并行开发：

1. **CLI 参数解析按命令组下沉**：在 Wave 0 的 [cli.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/cli.rs) 中，只解析全局参数（`--session`、`--machine`）并分发顶层命令组（`workspace`/`worktree`/`tab`/`pane`/`agent`），各命令组的参数解析与帮助文本下沉到各自的 handler 模块，避免 5 条轨道抢改 `cli.rs`。
2. **核心实体先冻结、专有 DTO 下沉**：Wave 0 的 `api/schema.rs` 只冻结公共信封、`RodeoMetaDoc` 与 5 大核心实体（`WorkspaceInfo` / `WorktreeInfo` / `TabInfo` / `PaneInfo` / `AgentInfo`），命令组专有结构（`PaneLayoutSnapshot`、`WorktreeSourceInfo`、`ExplainResult`）留在各自 handler 模块，大幅减少中心文件修订。
3. **单一引擎 + `ViewBackend` + `api/hc_ops.rs` 解除所有重复与串行依赖**：CLI 全部复用同一套 `hc_ops.rs`（`doc_edit_cas`、短 attach、`resolve_pane_target`、`build_pane_info`、`read_pane`、`send_keys_to_pane`、`send_paste_to_pane`、`focus_pane_and_mark_seen`）与 4 原语 `ViewBackend`。Wave 2 的 `agent`（11 子命令）无需等待 `pane`（25 子命令）合入即可完全并行，将关键路径压缩为 `Wave 1 + Wave 2` 两个核心并行波次。

```text
Wave 0: 契约冻结与骨架搭建（单人串行短冲刺）
  │   Cargo.toml / config::paths / app/resume.rs / lib.rs / cli.rs / main.rs / api::{mod,schema} / handlers::mod 桩
  ▼
Wave 1: 底层原语与运行时底座（4 条均衡零冲突轨道并行；crates/hc 与 app/docs.rs 零改动）
  ├─ W1-A: crates/doc/src/{tree,edit}.rs
  ├─ W1-B: crates/vt/src/{export,term,lib}.rs
  ├─ W1-C: crates/rodeo/src/worktree.rs + api/{keys,metadata,attach}.rs
  └─ W1-D: api/{ctl,backend}.rs + terminal_env.rs + runtime.rs + app/{mod,spawn,conn}.rs + agents.rs + crates/rodeo/src/sidebar/
  │
  ▼
Wave 1 合流门禁（Integrator 单点执行）
  │   合并 W1-A..D + 补齐 api/hc_ops.rs + api/handlers/pane.rs 顶层分发壳 + handlers/mod.rs 接线
  │   门禁: cargo clippy --workspace --all-targets && cargo test --workspace
  ▼
Wave 2: 五大命令组处理器（5 条零冲突轨道并行，全部为单一引擎实现）
  ├─ W2-A: api/handlers/{workspace,tab}.rs + tests/cli_workspace_tab.rs
  ├─ W2-B: api/handlers/worktree.rs + app/worktree.rs + tests/cli_worktree.rs
  ├─ W2-C1: api/handlers/pane_layout.rs + tests/cli_pane_layout.rs   (16 个子命令)
  ├─ W2-C2: api/handlers/pane_io.rs + tests/cli_pane_io.rs           (9 个子命令)
  └─ W2-D: api/handlers/agent.rs + tests/cli_agent.rs                (11 个子命令)
  │
  ▼
Wave 2 合流门禁（Integrator 单点执行）
  │   合并 W2-A..D + 最终路由核验
  │   门禁: cargo clippy --workspace --all-targets && cargo test --workspace
  ▼
Wave 3: 跨组联调、回归与文档（2 条并行）
  ├─ W3-A: crates/rodeo/tests/cli_e2e.rs
  └─ W3-B: docs/parity.md
```

### 8.2 高冲突中心文件治理规则

以下中心文件禁止两条及以上并行轨道同时修改，统一实行**单点修改原则**——仅在 **Wave 0 契约冻结** 或各波次 **Integrator 合流收口** 阶段由单一负责人编辑，其余并行轨道严禁越界修改：

- [crates/rodeo/Cargo.toml](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/Cargo.toml) 与 [Cargo.lock](file:///Users/fanlz/Projects/NanoBoom/rodeo/Cargo.lock)
- [crates/rodeo/src/lib.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/lib.rs)
- [crates/rodeo/src/cli.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/cli.rs) 与 [crates/rodeo/src/main.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/main.rs)
- `crates/rodeo/src/api/mod.rs`、`crates/rodeo/src/api/schema.rs`、`crates/rodeo/src/api/handlers/mod.rs`、`crates/rodeo/src/api/handlers/pane.rs`
- [crates/rodeo/src/app/mod.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/mod.rs) 与 [crates/rodeo/src/runtime.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/runtime.rs)

> 因 `api/schema.rs` 仅承载公共信封与 5 大核心实体（专有 DTO 下沉到各 handler），Wave 2 期间几乎无需回改中心契约文件。若确需新增错误码或字段，须在合流阶段由 Integrator 统一合入。

### 8.3 四波次并行拆分与独占文件所有权矩阵

#### Wave 0 — 契约冻结与骨架搭建（单人/协调者串行短冲刺）

- **独占文件**：
  - [crates/rodeo/Cargo.toml](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/Cargo.toml)（新增 `serde` derive、`regex`，为 `tokio` 开启 `"net"` feature）
  - [crates/config/src/paths.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/config/src/paths.rs)（短哈希 `ctl_dir` / `ctl_socket` / `ctl_active` 与 `RODEO_CTL_SOCKET` 覆盖）
  - [crates/rodeo/src/app/resume.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/app/resume.rs)（修复 `Resume::save()` 固定 `.tmp` 并发写竞态）
  - [crates/rodeo/src/lib.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/lib.rs)（导出 `pub mod api;` 与 `pub mod worktree;`）
  - [crates/rodeo/src/cli.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/cli.rs) 与 [crates/rodeo/src/main.rs](file:///Users/fanlz/Projects/NanoBoom/rodeo/crates/rodeo/src/main.rs)（全局 `--session`/`--machine` 与 5 个命令组顶层路由、`0/1/2` 退出码外壳）
  - `crates/rodeo/src/api/{mod,schema}.rs`、`crates/rodeo/src/api/handlers/mod.rs`（冻结公共信封、5 大核心实体、`RodeoMetaDoc`、错误码及空路由桩）
- **出口门禁**：`cargo check --workspace --all-targets` 全绿后合并，解锁 Wave 1。

#### Wave 1 — 底层原语与运行时底座（4 条均衡零冲突轨道并行）

| 轨道 | 独占文件 | 交付内容 | 独立验证命令 |
| :--- | :--- | :--- | :--- |
| **W1-A** | `crates/doc/src/{tree,edit}.rs` | `split_pane_with_ratio`、`Moved`、`move_pane_to_tab` / `move_pane_to_new_tab` / `move_pane_to_new_workspace`（含折叠与空 tab/space 清理）与单元测试 | `cargo test -p rodeo-doc` |
| **W1-B** | `crates/vt/src/export.rs`（新建）、`crates/vt/src/{term,lib}.rs` | `ReadSource`、`ReadFormat`、`ReadSnapshot`、`Terminal::read_snapshot`（四来源与最小化 ANSI SGR 重建）与单元测试 | `cargo test -p rodeo-vt` |
| **W1-C** | `crates/rodeo/src/worktree.rs`（新建）、`crates/rodeo/src/api/{keys,metadata,attach}.rs` | 核心 Git worktree 共享层、按键语法解析校验器（输出 `crossterm::event::KeyEvent`）、元数据纯 Rust 校验/TTL/保留键 `where` 黑名单与 `effective_tokens()`、`agent attach` 原始模式转发 | `cargo test -p rodeo worktree api::` |
| **W1-D** | `crates/rodeo/src/api/{ctl,backend}.rs`、`crates/rodeo/src/terminal_env.rs`（新建）、`runtime.rs`、`app/{mod,spawn,conn}.rs`、`agents.rs`、`crates/rodeo/src/sidebar/` | 4 原语 `ViewBackend`（`CtlBackend` + `FileBackend`，`write_pane` 接收 `PaneInput` 并调实时 `vt::Terminal` 编码）、Live TUI `ctl` listener 与 `active.json`、`terminal_env.rs` 共享环境注入（`spawn.rs` 仅补传 `pane_id` 并调用，`open_pane` 签名不变）、`rodeo-meta` 同步、侧边栏过期令牌过滤、`agents.rs` 三源融合真值表（**`app/docs.rs` 零改动**） | `cargo test -p rodeo` |

#### Wave 1 合流门禁 & 收口（Integrator 单点执行）

1. 依次合并 `W1-A` ~ `W1-D` 分支。
2. 新增共享 `hc` 底座与低层原语 `crates/rodeo/src/api/hc_ops.rs`（`doc_edit_cas`、短 `resumed: true` attach、`resolve_pane_target`、`build_pane_info`、`read_pane`、`send_keys_to_pane`、`send_paste_to_pane`、`focus_pane_and_mark_seen`）。
3. 建立轻量顶层分发壳 `crates/rodeo/src/api/handlers/pane.rs`（仅做参数分发与 `--help`，分别委托 `pane_layout` 与 `pane_io`），并在 `handlers/mod.rs` 接通五大命令组签名。
4. **出口门禁**：`cargo clippy --workspace --all-targets && cargo test --workspace` 全绿，解锁 Wave 2。

#### Wave 2 — 五大命令组处理器（5 条零冲突轨道并行）

| 轨道 | 独占文件 | 交付内容 | 独立验证命令 |
| :--- | :--- | :--- | :--- |
| **W2-A** | `api/handlers/{workspace,tab}.rs`、`crates/rodeo/tests/cli_workspace_tab.rs` | `workspace`（7 个子命令，含 `rodeo-meta` 读写与 close GC、`workspace_group_close_required`）+ `tab`（6 个子命令，含 `confirmation_required`）单一引擎实现与双后端测试 | `cargo test -p rodeo --test cli_workspace_tab` |
| **W2-B** | `api/handlers/worktree.rs`、`app/worktree.rs`（切换复用 `crate::worktree`）、`crates/rodeo/tests/cli_worktree.rs` | `worktree`（4 个子命令，含 `--base`/`--path`/`--trust-repository`/`--force` 与 `already_open`）完整实现与集成测试 | `cargo test -p rodeo --test cli_worktree` |
| **W2-C1** | `api/handlers/pane_layout.rs`、`crates/rodeo/tests/cli_pane_layout.rs` | `pane` 查询/几何/焦点/缩放/调整/重命名/输入策略/布局变更（16 个子命令：`list`、`current`、`get`、`layout`、`process-info`、`neighbor`、`edges`、`focus`、`resize`、`zoom`、`rename`、`input`、`split`、`swap`、`move`、`close`） | `cargo test -p rodeo --test cli_pane_layout` |
| **W2-C2** | `api/handlers/pane_io.rs`、`crates/rodeo/tests/cli_pane_io.rs` | `pane` I/O、输出等待与 Hook/元数据（9 个子命令：`read`、`send-text`、`send-keys`、`run`、`wait-output`、`report-agent`、`report-agent-session`、`release-agent`、`report-metadata`） | `cargo test -p rodeo --test cli_pane_io` |
| **W2-D** | `api/handlers/agent.rs`、`crates/rodeo/tests/cli_agent.rs` | `agent` 全部 11 个子命令（复用 `api/hc_ops.rs`、`api/attach.rs` 与 `agents.rs`；含 24 种 kind、`prompt --wait` 5s stalled 检测、`start` 2s shell init 重试与 `blocked` → `agent_not_ready`、`explain`） | `cargo test -p rodeo --test cli_agent` |

#### Wave 2 合流门禁（Integrator 单点执行）

合并 `W2-A` ~ `W2-D`，核验 `handlers/mod.rs` 与 `handlers/pane.rs` 路由完整性，执行 `cargo clippy --workspace --all-targets && cargo test --workspace` 并确保全绿。

#### Wave 3 — 跨组联调、回归与文档（2 条并行）

| 轨道 | 独占文件 | 交付内容 |
| :--- | :--- | :--- |
| **W3-A** | `crates/rodeo/tests/cli_e2e.rs` | 跨命令组端到端流程测试（`worktree create → pane split → agent start → agent prompt --wait → pane read → worktree remove`）、Herdr Desktop App `herdr-app` 兼容往返回归、退出码 `0/1/2` 与静默输出契约全检 |
| **W3-B** | [docs/parity.md](file:///Users/fanlz/Projects/NanoBoom/rodeo/docs/parity.md) | 更新 CLI 支持矩阵，并逐条核对所有子命令 `--help` 文案与本文档 §5 一致 |

### 8.4 并行工位隔离与测试防串台规范

1. **Git Worktree 物理隔离**：每条并行轨道独占一个 `git worktree` 与独立分支（命名规范：`feat/cli-w1-doc`、`feat/cli-w1-vt`、`feat/cli-w2-agent` 等），避免工作区文件相互覆盖以及并行 `cargo` 构建争用同一把锁。
2. **编译缓存优化**：`libghostty-vt-sys` 首次编译耗时较长；`W1-A`/`W1-B` 阶段只执行定向包测试（`cargo test -p rodeo-doc` / `-p rodeo-vt`），避免触发无关 crate 重建；多 worktree 并行编译 `rodeo` 时建议开启 `sccache` 或为各工位配置独立 `CARGO_TARGET_DIR`。
3. **测试环境严格隔离**：所有并行集成与 E2E 测试必须为每个用例创建独立 `tempfile::TempDir`，并显式注入唯一环境变量组合：
   - `HC_SESSION`（包含 PID + 测试名后缀，确保绝不串台）
   - `HOME`、`XDG_RUNTIME_DIR`、`XDG_STATE_HOME`、`XDG_CONFIG_HOME`
   - `RODEO_CTL_SOCKET`（指向该用例 temp 目录下的短路径 socket）
   - `HC_SETTLE_MS=0`
   - 严禁触碰默认 session 或宿主机运行中的 `hc` / `rodeo` 实例。

### 8.5 弹性并行编排与里程碑映射

可根据团队规模或 Agent 并发能力选择两档编排：

- **2–3 路轻量并行**（适合小团队或低并发会话）：
  - Wave 1 合并为 2 路：**底层 crates 底座**（`W1-A + W1-B`）+ **rodeo 底座**（`W1-C + W1-D`）。
  - Wave 2 合并为 3 路：**`workspace + tab + worktree`**（`W2-A + W2-B`）+ **`pane` 全量**（`W2-C1 + W2-C2`）+ **`agent` 全量**（`W2-D`）。
- **4–5 路满速并行**（适合多工程师协作或多 Agent 并行）：Wave 1 按 4 轨、Wave 2 按 5 轨同时展开。

**与 §7.1 里程碑（M0–M3）的对应关系**：

| §7.1 里程碑 | 对应并行波次 | 说明 |
| :--- | :--- | :--- |
| **M0 — 基础设施底座** | Wave 0 + Wave 1 + Wave 1 合流收口 | 冻结核心契约后 4 轨均衡并发完成全部底座（`crates/hc` 与 `app/docs.rs` 零改动），合流时产出 `api/hc_ops.rs` 与 `handlers/pane.rs` |
| **M1 — `workspace` + `tab` + `worktree`** | Wave 2 中的 `W2-A`、`W2-B` | 单一引擎实现，与 `pane`、`agent` 同步并行 |
| **M2 — `pane` 全量（25 个子命令）** | Wave 2 中的 `W2-C1`、`W2-C2` | 按布局（16）与 I/O/Hook（9）拆成双轨并发，平衡单轨工作量 |
| **M3 — `agent` 全量（11 个子命令）+ 回归** | Wave 2 中的 `W2-D` + Wave 3（`W3-A`、`W3-B`） | `agent` 依托 `api/hc_ops.rs` 与 `pane` 并行实施，合流后统一完成 E2E 与文档收口 |
