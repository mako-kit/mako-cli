# mako-cli MVP — 需求（requirements）

> 范围：mako-cli 的第一版产品壳。把 core 自带的"单发最小验收宿主"升级为"可持续对话"的命令行 Agent，供用户日常 dogfood 替代 kiro/codex。
> 上位依据：`../../../../docs/arch/review原则.md`（§二 壳零业务逻辑、§六 分仓 path 依赖、§十 安全密钥、§十一 回合粒度）、`../../../../mako-core/docs/spec/v2-multi-turn/`（core 多轮续写对外 API）。
> 前置：core MVP / v1（tools + multimodal）/ v2（multi-turn）均已验收并提交（`d313675`）。多轮续写入口 `continue_task` 已在 core 落地，**不再是对 core 的期望、而是已具备的依赖**。

## 目标

做一个**零业务逻辑的壳**：解析输入 → 调 core API → 画事件流 → 收确认。推进逻辑、状态、ReAct 全在 core。CLI 的价值是把 core 的能力变成人能持续对话的终端。

## 核心升级：持续多轮对话

MVP 的核心是把 core 现在的"一个 run 一个 goal、跑完即止"升级为"一个会话里连续发多条、共享上下文"。

本质判断（已和架构确认）：**多轮 = 同一 TaskMemo 上追加第 N 个 goal 并基于回放出的上下文继续 ReAct。这是 TaskMemo 状态模型的事，owner 在 core，壳无权实现。** CLI 层硬绕（换 taskdir 则上下文丢失；CLI 自拼历史 messages 则把"上下文怎么构造"这段核心逻辑搬进了壳，违反 §二判准）。

**这个能力的 owner 在 core，已由 core v2 落地**：core 现有 `submit`（首轮）/ `continue_task`（终态后续轮）/ `resume`（Running 轮）三入口，按 `task_view().status` 分流。CLI 只消费，不实现多轮语义。

## 明确不做

- ❌ 多模态图片输入（等 core v1 多模态在产品壳落地后再加，CLI MVP 不碰）。
- ❌ MCP、Skills。
- ❌ 花哨 TUI（颜色/面板/进度条等，纯文本行输出即可）。
- ❌ 把 `mako-core/src/bin/mako.rs`（临时验收宿主）当产品壳扩展；产品 CLI 在本仓独立实现。

---

## 需求 0：core 多轮入口（已具备的依赖，非 CLI 实现）

**说明**：CLI 消费 core v2 已落地的三入口，不实现多轮语义本身。以下是依赖面的事实，CLI 据此编码：

- `submit(goal) -> (RunHandle, EventStream)`：task 空（无历史）时的第一轮。
- `continue_task(goal) -> (RunHandle, EventStream)`：上一轮已终结（Done/Failed/Cancelled/BudgetExceeded/Interrupted）后追加新 goal，`run_number + 1`，回放带全部历史上下文。
- `resume() -> (RunHandle, EventStream)`：上一轮仍 `Running` 时恢复该轮。

三入口判据同一个 `task_view().status`，正交无重叠，返回同形。续写轮共享同一 `taskdir` / TaskMemo。CLI 只读 status 选入口、零回放。以 core `src/engine.rs` 真实签名为准。

## 需求 1：会话循环（REPL）

**用户故事**：作为用户，我启动 mako，能一条接一条地对话，每轮看到 Agent 的推进过程，直到我退出。

验收标准：
1. 启动后 SHALL 进入读-执行循环：读一行用户输入 → 首轮调 `submit`/后续轮调 core 续写入口 → 消费事件流到本轮终态 → 回到读输入。
2. 每轮 run 的事件流（文本/动作/结果/完成/错误）SHALL 实时打到终端。
3. 一轮结束（`Done`/`Error`/预算耗尽/取消）SHALL 回到输入提示，不退出进程。
4. 空输入 SHALL 忽略并重新提示，不发给 core。
5. 退出 SHALL 支持显式命令（`/exit` 或 EOF/Ctrl-D）。

## 需求 2：会话启动与 /resume 恢复

**用户故事**：作为用户，我能指定任务目录；若上次有未完成的 run，我能恢复它继续。

验收标准：
1. SHALL 支持指定 `taskdir`（默认约定一个路径）与 `workspace`（默认 cwd）。
2. 启动时 WHEN 指定 `taskdir` 已有未完成（`Running`）的 run THEN SHALL 支持 `/resume` 接 core 已有 `resume()` 恢复该 run。
3. 启动时 WHEN `taskdir` 的 TaskMemo 已有历史且上一轮已终结 THEN 新输入 SHALL 走 `continue_task`（而非 `resume`）。
4. CLI SHALL NOT 自己判断/回放 TaskMemo 状态来决定走 submit/resume/续写；状态判定由 core 暴露（如 `task_view()` 的 status）驱动，CLI 只读结果分发。

## 需求 3：配置与密钥

**用户故事**：作为用户，我用环境变量/参数配置 base_url/model，密钥只走环境变量、不落盘、不进进程列表。

验收标准：
1. `base_url` / `model` SHALL 支持命令行参数与环境变量（`MAKO_BASE_URL`/`MAKO_MODEL`），参数优先。
2. **api_key SHALL 只接受环境变量 `MAKO_API_KEY`，SHALL NOT 提供 `--api-key` 命令行参数**（裁决：命令行密钥会进 shell history 与进程列表，违反原则第十条；MVP 不开此口）。
3. 密钥 SHALL NOT 写入任何文件、SHALL NOT 进 journal/交换区/仓库。
4. WHEN 缺少 `MAKO_API_KEY` THEN SHALL 启动即报清晰错误并退出。

## 需求 4：system prompt 收敛 reasoning 模型

**用户故事**：作为用户，面对爱啰嗦的 reasoning 模型（deepseek-v4-pro），我要默认有一段收敛啰嗦、聚焦动作的 system prompt。

验收标准：
1. SHALL 内置一段默认 system prompt，约束模型：先动作、少铺垫、按 Tool 契约干活。
2. SHALL 支持用参数/环境变量覆盖默认 system prompt。
3. system prompt SHALL 通过 core 的既有配置入口（`EngineConfig.system_prompt`）传入，CLI 不自行拼进消息。

## 需求 5：确认流与取消

**用户故事**：作为用户，当 Agent 要执行需确认的动作时我能 y/n；我能随时 Ctrl-C 取消当前轮。

验收标准：
1. WHEN 收到 `Event::NeedConfirm` THEN SHALL 打印工具与参数、读取 y/n，调 `RunHandle::decide(Approve/Reject)`。
2. 确认判定逻辑 SHALL 全在 core（`Tool::needs_confirm`）；CLI 只转发决定，不自己决定哪些动作要确认。
3. WHEN 用户按 Ctrl-C THEN SHALL 调 `RunHandle::cancel()` **并继续消费事件流直到本轮终态事件（Done/Error/取消落账）**，之后才回到输入提示（不杀进程）。`cancel()` 只发信号、不等终态，壳必须 drain 到终态再接受下一轮输入，否则下一轮会撞 `RunAlreadyActive` / 旧 `Running`，取消闭环不成立。
4. 整个会话 SHALL 只维护一个长期的 stdin 读源（专用线程 + channel 或等价的取消安全方案），SHALL NOT 在每轮/每次确认时遗留并发阻塞读——否则 Ctrl-C 丢弃读 future 后，底层阻塞读仍可能吞掉下一行输入。
5. WHEN 事件流在未收到本轮终态事件前关闭 THEN SHALL 打印明确错误并回 REPL，SHALL NOT 静默视作成功。
6. 复用 core 现成工具（read_file/write_file/shell/http），CLI SHALL NOT 自实现工具。

## 硬约束（review 卡点，写进 design 并逐条可查）

- **壳零业务逻辑**：判准"这段逻辑换个壳（desktop）要不要重写？要 → 进 core"。会话多轮、状态判定、ReAct、确认判定、上下文构造一律不在 CLI。
- **依赖单向**：`cli → core`（`path = "../mako-core"`），core 绝不依赖 cli。
- **不造轮子**：工具/状态/模型协议全用 core 的；CLI 只做 I/O 与事件渲染。
- **可测会话层接缝**：crate 内 SHALL 有一个可测会话层，`main.rs` 只做参数/环境装配。会话层 SHALL 支持注入：已构造的 `Engine`（其 model 可为 fake）、逐行输入源、输出 sink、可控取消触发。这不是把 CLI 业务逻辑下放——会话层只做 **I/O 编排 + 生命周期纪律**（读一行 → 按 status 选入口 → drain 事件 → 收确认）；凡"多轮怎么拼、状态怎么判真相、模型消息怎么构造"一律在 core。**会话层的具体模块怎么切是实现细节，由 code 自决；spec 只钉上述注入点与边界判准。**

## 验收测试清单

- [ ] 会话循环：连续两轮输入，第二轮基于第一轮上下文（fake 模型端到端验证共享上下文经 core `continue_task`）。
- [ ] 启动有未完成 run → `/resume` 恢复到终态。
- [ ] 缺 `MAKO_API_KEY` 启动即报错退出。
- [ ] `NeedConfirm` → y 执行 / n 拒绝，各一路。
- [ ] Ctrl-C 取消当前轮后，**立即输入下一轮能成功启动**（断言取消 drain 到终态、不撞 RunAlreadyActive），不止"出现取消提示"。
- [ ] 密钥不出现在任何写入文件中。
- [ ] 壳零业务逻辑：`rg` 确认 cli 不自建会话状态/不自拼模型消息/不自判确认（review 门禁 + 评审）。
