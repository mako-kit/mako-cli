# mako-cli MVP — 设计（design）

> 对应 requirements。读薄，只给骨架。核心一句话：**CLI 是一个 while 循环的壳，循环里只做"读一行 → 调 core → 画事件 → 收确认"，状态和推进全在 core。**

## 1. 工程形态

- 独立仓 `mako-cli`，`cargo init` 一个二进制 crate。
- 依赖：`path = "../mako-core"`（本地源码依赖，新特性第一时间验证，不发布、不走 crates.io）。
- 异步运行时 tokio（与 core 一致），行输入用 `tokio::task::spawn_blocking` 读 stdin（沿用验收宿主已验证的方式）。

## 2. 核心骨架（最小核心，约几十行意图）

```rust
// main：只做参数/环境装配 + 起会话层。零业务逻辑、零可测性负担。
async fn main() {
    let cfg = parse_args_and_env();           // base_url/model/taskdir/workspace/system_prompt（api_key 只读 MAKO_API_KEY）
    let engine = build_engine(&cfg);          // EngineConfig + OpenAiClient + default_registry → Engine
    let input  = StdinLines::spawn();         // 唯一的长期 stdin 读源（专用线程 + channel）
    let cancel = CtrlC::install();            // 可控取消触发（生产接 ctrl_c；测试接 channel）
    Session::new(engine, cfg, input, cancel, stdout_sink())   // 可测会话层：四个注入点
        .run().await;
}

// 会话层：一轮 = 读输入 → 按 status 选入口 → drive 到终态 → 回到读输入。
// 注入点全在构造参数里，测试可换 fake engine / 脚本输入 / 捕获 sink / 手动 cancel。
impl Session {
  async fn run(&mut self) {
    loop {
        let line = self.input.next().await;    // 从唯一读源取一行；None(EOF/Ctrl-D) → 退出
        match classify(line) {
            Exit => break,                      // /exit 或 EOF
            Empty => continue,                  // 空行忽略
            Resume => self.drive(self.engine.resume().await),   // /resume：仅 status==Running 合法，否则报错留 REPL
            Goal(text) => {
                let handle = self.start_turn(text).await;       // 读 status 选 submit / continue_task
                self.drive(handle).await;
            }
        }
    }
  }

  // 跑一轮：drain 事件到终态。取消是"发信号 + 继续 drain 到终态"，不是"发信号就返回"。
  async fn drive(&mut self, (handle, mut events): (RunHandle, EventStream)) {
    let mut cancelling = false;
    loop {
        tokio::select! {
            // Ctrl-C：只发一次 cancel，然后继续 drain（不 break）。core 的 cancel 只发信号、不等终态。
            _ = self.cancel.recv(), if !cancelling => { handle.cancel().await; cancelling = true; }
            ev = events.next() => match ev {
                Some(e) => self.render(&handle, e).await,       // 含 NeedConfirm → 读 y/n → decide
                None => {                                        // 流关闭
                    // 必须是收到终态事件后才到这里；未见终态就关 → 明确报错回 REPL，不静默成功
                    if !self.saw_terminal { eprintln!("事件流在终态前关闭"); }
                    break;
                }
            }
        }
    }
  }
}
```

**P0 取消闭环（code review 定稿口径）**：
- `cancel()` 只发信号、不等终态；壳收到 Ctrl-C 后 `cancel()` 并**继续 drain 事件直到终态**，才回 REPL。否则下一轮撞 `RunAlreadyActive` / 旧 `Running`。
- **drain 必然终止（已核 core engine.rs）**：core 的 cancel 最终必 append `RunFinished{Cancelled}` 并发 `Event::Error{message:"run cancelled"}`。即**取消在事件流里表现为 `Error`，不是独立的 cancel 事件**。壳的 drain 终止条件就是收到 `Done` 或 `Error`，取消走 `Error` 分支，不会卡死。
- 整个会话只有**一个长期 stdin 读源**（`StdinLines` 专用线程 + channel）。确认提示也从这个读源取行，绝不在每轮/每次确认 `spawn_blocking(read_line)` 另起并发阻塞读——那会在 Ctrl-C 丢 future 后吞掉下一行。
- 未见终态事件就流关闭 → 明确报错回 REPL，不静默成功。

**判准自查（每段逻辑过一遍"换 desktop 要不要重写"）**：
- `StdinLines` / 打印事件 / 读 y/n / Ctrl-C 装配：纯 I/O 与生命周期纪律，desktop 换 GUI 重写 → 留壳。✅
- 走 submit 还是 continue_task：由 core 的 `task_view().status` 决定，CLI 只读状态分发、不自己回放 → 判定在 core，壳只转发。✅
- 多轮上下文怎么续：core `continue_task` 内部做（回放 + 追加 goal）→ 不在壳。✅
- drain 到终态才回 REPL：这是壳的会话生命周期纪律（换 desktop 也得守，不能让 core 替它决定"等不等"），属壳，不下放 core。✅

## 3. 会话入口判定（需求 0/2 落地）

CLI 不自己回放 TaskMemo，入口选择读 core 暴露的状态：

| 场景 | CLI 读到的状态 | 调用 |
|---|---|---|
| 启动时 task 空 | `task_view()` 无历史 | 首条输入 → `submit(goal)` |
| 上一轮已终结，发新输入 | status ∈ 终态（Done/Failed/Cancelled/BudgetExceeded/Interrupted） | `continue_task(goal)` |
| `/resume` 且上一轮 `Running` | status == Running | `resume()` |
| `/resume` 但非 Running | status ∉ Running | **打印明确错误、留在 REPL，不调用任何入口** |
| 普通 goal 但上一轮 `Running` | status == Running | 提示用 `/resume`，不调 submit/continue_task |

> 以 core `src/engine.rs` 真实签名为准（已核对：`submit`/`continue_task`/`resume` 均 async、返回 `(RunHandle, EventStream)`）。`start_turn(goal)` 内部读 status 选 `submit` 或 `continue_task`，对上层统一返回 `(RunHandle, EventStream)`。这层只是"读状态→选 core 调用"的转发，不含状态逻辑本身。

## 4. 事件渲染（复用验收宿主已验证的消费逻辑）

消费 `Event`，逐类打印（纯文本，不加花哨 TUI）：

| Event | 行为 |
|---|---|
| `Text{text}` | 打印助手文本 |
| `ActionRequest{tool,args}` | 打印将执行的动作 |
| `NeedConfirm{call_id,tool,args}` | 打印 + 读 y/n → `decide(Approve/Reject)` |
| `ActionResult{summary,is_error}` | 打印结果（标注 error） |
| `Done{answer,turns}` | 打印完成，本轮结束，返回 REPL |
| `Error{message}` | 打印错误，本轮结束，返回 REPL（不退进程） |

与 `mako-core/src/bin/mako.rs` 的 `consume_events` 骨架一致，差异只在：验收宿主消费完一轮即退进程，CLI 消费完回到 REPL。

## 5. 配置（需求 3/4）

- `base_url`/`model`：参数 > 环境变量。
- **`api_key` 只读环境变量 `MAKO_API_KEY`，不提供 `--api-key` 参数**（安全裁决，见 requirements 需求 3.2）；缺失启动即退。
- `system_prompt`：内置默认（收敛 reasoning 模型啰嗦），可被参数/环境变量覆盖，经 `EngineConfig.system_prompt` 传给 core，CLI 不拼进消息。
- 密钥只在内存，不落盘、不进 journal/仓库。

## 6. 对 core 的依赖面（全部已具备，无需另起回合）

CLI MVP 依赖的 core API **均已在 v2 落地并提交**（`d313675`）：
- `Engine::{submit, continue_task, resume}`：三入口，async，返回 `(RunHandle, EventStream)`。
- `RunHandle::{decide, cancel, status, export}`。
- `EngineConfig.system_prompt`、`default_registry`、`OpenAiClient`、`Event` 全集、`task_view().status`。

无"需补"项。多轮续写入口 `continue_task` 曾是 CLI MVP 的前置依赖，现已满足。

## 7. 不做 / 边界

- 多模态图片入口、MCP/Skills、花哨 TUI：本期不做。
- 不扩展 `mako-core/src/bin/mako.rs`；它仍是 core 的临时验收宿主，与本产品壳无关。
- CLI 不做工具实现、不做模型协议、不做状态持久化——全在 core。

## 8. 验证（轻）

经 §2 的可测会话层注入 fake model + 脚本输入源 + 捕获 sink + 手动取消触发，端到端验证：
- 两轮对话共享上下文（fake 模型断言第二轮 prompt 含第一轮内容，经 core `continue_task`）。
- 启动 Running → `/resume` 到终态。
- `NeedConfirm` → y / n 两路。
- **Ctrl-C 取消本轮后立即输入下一轮能成功启动**（断言取消 drain 到终态、下一轮不撞 RunAlreadyActive），不止"出现取消提示"。
- `/resume` 在非 Running 时报明确错误、留 REPL。
- 不写临时脚本、不截图；真实模型只手动 dogfood。
