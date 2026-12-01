# system.agentic — DroidRun 风格设备端 agentic 闭环（已合入）

借鉴 DroidRun/Mobilerun 的"a11y 树 +（可选）截图 → LLM 每步返回一个结构化动作 → 设备执行"的方案，
合入咱们现有管道（不另起炉灶）：

```
云端派发 device_tasks (platform=system, action=agentic, context={goal, app_package})
  → WSS device.task.assign → agent 拉 brief（system.agentic 最新 active 签名版本）
  → Rust run_agentic_loop: 每步 snapshot(a11y 树, VLM 时带截图)
      → JNI llmDecide → Kotlin POST /api/v1/ai/generate（设备 token, 预算熔断）
      → LLM 返回单个动作 JSON（白名单由签名 params 固定）
      → performAction 注入真实手势 → 循环直到 done / challenge / max_steps
  → device.task.result 上报 outcome（success / waiting_user / ui_drift / failure）
```

## 与确定性适配器的分工

- 日常运营动作（发帖/回复/关注/点赞/书签）走**签名 YAML 适配器**：确定、可审计、可灰度；
- 探索性/长尾目标（找帖、读帖、复杂导航）走 **system.agentic**：LLM 自由决策，白名单禁止高危动作。

## 安全边界（签名 params 固定, 设备端强制）

- allowed_actions 白名单: tap/tap_element/tap_xy/scroll/swipe_xy/set_text/back/close_dialog/wait/launch_app；
  不在白名单的 LLM 动作直接失败（no install / no pay / no post）；
- challenge 扫描限定在目标 app 前台（fg == app_package），避免设置页/启动器标签误触发；
  真挑战屏一律 WAITING_USER，绝不自动过；
- 连续 5 次动作执行失败、或相同决策+屏幕不变 3 次 → 失败退出，不烧满 max_steps；
- 单次动作失败记入 HISTORY 喂给 LLM 换目标，不杀死闭环（v4 修复点）；
- launch_app 重复 2 次无效果会在 HISTORY 里明确告警，防止死循环（v4 修复点）。

## 已知限制（2026-11-29 真机验证）

- MIUI 系统 photo picker 对第三方 a11y 不可见（见 x-ui-map.md），agentic 模式同样点不到选图器；
- 当前云端 LLM（mistral-medium）不支持视觉，走纯 a11y 树；截图通道已通，换 vision 模型即可启用；
- MIUI 会周期性杀 agent 进程/重置无障碍开关，断线重派由 gateway 的 requeue 机制兜底。

## 相关代码

- crates/sincy-agent/src/execute.rs `run_agentic_loop`（闭环 + 韧性 + 挑战限域）
- android/rust-core/src/lib.rs JniBridge（snapshot/performAction/llmDecide 桥接, fg_package）
- android .../adapter/AdapterRuntime.kt `llmDecide`（prompt + /api/v1/ai/generate）
- adapters/system.agentic.yaml v4（签名白名单 + 精确 challenge_texts）
- 测试: crates/sincy-agent/src/execute.rs tests（agentic_action_failure_recovers / challenge scoping）
