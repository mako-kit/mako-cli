# mako-cli MVP — 任务（tasks）

> 对应 requirements / design。一份 spec 三文件。
> **前置已满足**：core v2（`continue_task`）已落地并提交（`d313675`）。CLI 全部任务可开工，无 pending、无待对齐的 core 入口。
> 验证门槛：fake 模型端到端用例全绿；壳零业务逻辑经 review 门禁。

- [ ] 1. 工程骨架 + 装配
  - [ ] 1.1 `cargo init` 二进制 crate；`Cargo.toml` 加 `mako-core = { path = "../mako-core" }`、tokio
  - [ ] 1.2 `parse_args_and_env`：base_url/model/taskdir/workspace/system_prompt（参数 > 环境变量）；**api_key 只读 `MAKO_API_KEY`，不设 `--api-key`**
  - [ ] 1.3 `build_engine`：`EngineConfig`(+system_prompt) + `OpenAiClient` + `default_registry` → `Engine`
  - [ ] 1.4 缺 `MAKO_API_KEY` → 启动即清晰报错退出
  - _需求：3、4_

- [ ] 2. 可测会话层 + 四个注入点
  - [ ] 2.1 会话层结构：构造时注入 `Engine`（model 可 fake）、逐行输入源、输出 sink、可控取消触发；`main.rs` 只做装配
  - [ ] 2.2 `StdinLines`：唯一的长期 stdin 读源（专用线程 + channel）；确认提示也从此读源取行，不另起并发阻塞读
  - [ ] 2.3 取消触发：生产接 `ctrl_c()`，测试接 channel/Notify
  - [ ] 2.4 **不在 CLI 回放/判状态**：状态判定只读 core 的 `task_view().status`
  - _需求：1、2、硬约束"可测会话层接缝"_

- [ ] 3. 会话循环（REPL）+ 入口判定
  - [ ] 3.1 读一行：空行忽略；`/exit` 与 EOF/Ctrl-D 退出
  - [ ] 3.2 `start_turn`：读 status 选 `submit`（task 空）或 `continue_task`（上一轮终态）；统一返回 `(RunHandle, EventStream)`
  - [ ] 3.3 `/resume`：status==Running 接 `resume()`；**非 Running 打印明确错误、留 REPL**
  - [ ] 3.4 普通 goal 但 status==Running：提示用 `/resume`，不调 submit/continue_task
  - [ ] 3.5 一轮终态后回到输入提示，不退进程
  - _需求：1、2_

- [ ] 4. 事件渲染 + 取消 drain
  - [ ] 4.1 逐类打印 Text/ActionRequest/ActionResult/Done/Error（纯文本）；Done/Error → 结束本轮回 REPL
  - [ ] 4.2 `NeedConfirm` → 打印 + 读 y/n（从唯一读源）→ `decide(Approve/Reject)`
  - [ ] 4.3 **Ctrl-C → `cancel()` 后继续 drain 事件直到终态事件，才回 REPL**（不是发信号就返回）
  - [ ] 4.4 事件流未见终态即关闭 → 明确报错回 REPL，不静默成功
  - [ ] 4.5 不自判确认（用 core 的 `Tool::needs_confirm`）、不自实现工具
  - _需求：1、5_

- [ ] 5. 验收（fake 模型，轻验证）
  - [ ] 5.1 两轮对话共享上下文（fake 模型断言第二轮 prompt 含第一轮内容，经 `continue_task`）
  - [ ] 5.2 启动 Running → `/resume` 到终态
  - [ ] 5.3 缺 `MAKO_API_KEY` 启动报错退出
  - [ ] 5.4 `NeedConfirm` y / n 两路
  - [ ] 5.5 **Ctrl-C 取消本轮后立即输入下一轮能成功启动**（断言 drain 到终态、不撞 RunAlreadyActive）
  - [ ] 5.6 `/resume` 非 Running 报错留 REPL
  - [ ] 5.7 密钥不出现在任何写入文件
  - [ ] 5.8 壳零业务逻辑：`rg` 门禁（不自建会话状态/不自拼模型消息/不自判确认）+ review
  - _需求：全部_

## 实现顺序

- 任务 1 → 2 建起装配 + 可测会话层骨架（四注入点先立，后续全部用它测）。
- 任务 3 → 4 填会话循环与事件/取消。
- 任务 5 收尾验收。
- 全部不依赖任何未落地的 core 能力，可一气做到完。

## 边界 / 不做

- 多模态图片入口、MCP/Skills、花哨 TUI：本期不做（归后续版本）。
- 不扩展 `mako-core/src/bin/mako.rs`；产品壳在本仓。
- 工具/状态/模型协议全用 core，CLI 不造。

## 实现细节自决（不进 spec，按原则第十一条）

以下按合理默认实现、交付时说明，不回合：taskdir 默认 `.mako-task`、workspace 默认 cwd、默认 system prompt 文案、确认输入 `y/yes` 批准其余拒绝、EOF 视作取消当前轮并退出、Done 是否重复打印 answer。
