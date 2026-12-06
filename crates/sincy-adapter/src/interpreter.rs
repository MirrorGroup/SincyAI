//! Adapter interpreter: the TDD 9.1 execution loop, platform-neutral.
//! The Android runtime supplies a ScreenSnapshot (accessibility tree + OCR)
//! and an action sink; this crate drives the loop and the safety guards:
//! challenge screens => WAITING_USER; unknown screens => whitelisted safe
//! recovery at most N times then WAITING_USER; side_effect steps are tracked
//! so the caller can forbid retry/degrade afterwards.

use std::collections::BTreeMap as Map;
#[allow(unused_imports)]
use std::collections::HashMap;

use crate::drift::{DriftVerdict, anchor_match_rate, judge};
use crate::schema::{ActionKind, AdapterDefinition, Anchor, FlowStep, ScreenDef};
use crate::version_range::VersionRange;

/// A platform-neutral view of the current screen.
pub trait ScreenSnapshot {
    fn has_node_with_id(&self, id: &str) -> bool;
    fn has_text(&self, text: &str) -> bool;
    /// Foreground package of the snapshot; empty when the runtime doesn't expose it.
    /// Used to scope challenge detection to the target app (settings/launcher pages
    /// can carry labels like 安全验证 that would otherwise false-positive).
    fn fg_package(&self) -> String {
        String::new()
    }
    /// Human/LLM-readable summary of the current screen (ids/texts/bounds), redacted.
    fn describe(&self) -> String {
        String::new()
    }
    /// Base64-encoded screenshot (jpeg) for vision LLMs; None when unavailable.
    fn image_base64(&self) -> Option<String> {
        None
    }
    /// Mobilerun-style numbered interactive elements: "idx=3 id=... text=... bounds=[l,t,r,b]" lines.
    fn elements_summary(&self) -> String {
        String::new()
    }
    /// Bounds of the interactive element with the given 1-based index.
    fn element_bounds(&self, _idx: u32) -> Option<(i32, i32, i32, i32)> {
        None
    }
    /// Full node list for the opportunity scanner (read-only). Default empty:
    /// runtimes that don't expose nodes simply make scan() return nothing.
    fn nodes(&self) -> Vec<crate::scanner::NodeView> {
        Vec::new()
    }
}

/// Test/mock snapshot.
pub struct MockSnapshot {
    node_ids: Vec<String>,
    texts: Vec<String>,
    nodes: Vec<crate::scanner::NodeView>,
    fg: String,
}

impl MockSnapshot {
    pub fn new(node_ids: Vec<String>, texts: Vec<String>) -> Self {
        Self {
            node_ids,
            texts,
            nodes: Vec::new(),
            fg: String::new(),
        }
    }
    pub fn with_nodes(nodes: Vec<crate::scanner::NodeView>) -> Self {
        let node_ids = nodes.iter().map(|n| n.id.clone()).collect();
        let texts = nodes.iter().map(|n| n.text.clone()).collect();
        Self {
            node_ids,
            texts,
            nodes,
            fg: String::new(),
        }
    }
    pub fn with_fg(mut self, fg: &str) -> Self {
        self.fg = fg.to_string();
        self
    }
}

impl ScreenSnapshot for MockSnapshot {
    fn has_node_with_id(&self, id: &str) -> bool {
        self.node_ids.iter().any(|n| n == id)
    }
    fn has_text(&self, text: &str) -> bool {
        self.texts.iter().any(|t| t == text)
    }
    fn describe(&self) -> String {
        format!("ids={:?} texts={:?}", self.node_ids, self.texts)
    }
    fn nodes(&self) -> Vec<crate::scanner::NodeView> {
        self.nodes.clone()
    }
    fn fg_package(&self) -> String {
        self.fg.clone()
    }
}

/// Platform I/O the device runtime provides.
pub trait PlatformIo {
    fn snapshot(&mut self) -> Box<dyn ScreenSnapshot>;
    /// Perform a step action (tap / set text / pick media / back ...).
    fn perform(&mut self, step: &FlowStep) -> Result<(), String>;
    /// 只读感知 (read 动作): 读取 target 锚点 (或 near_text_any 标签) 旁的文本值。
    /// 默认拒绝 — 运行时不支持 read 时 fail-closed, 绝不猜值。
    fn read(&mut self, target: &Anchor) -> Result<Option<String>, String> {
        let _ = target;
        Err("read unsupported on this io".into())
    }
    /// Execute one native system op (system.* adapters only: download+verify,
    /// fire install intent, poll installed, verify signer, launch app).
    /// Default refuses so a runtime that cannot do system ops fails closed.
    /// Returns a short result string ("ok" / details) on success.
    fn perform_system_op(&mut self, op: &SystemOp) -> Result<String, String> {
        let _ = op;
        Err("system ops unsupported on this io".into())
    }
    /// LLM 决策回调 (system.agentic 闭环): 输入 {goal, step, max_steps, allowed_actions,
    /// screen, history}, 输出 {"action": "tap"|"set_text"|"scroll"|"back"|"close_dialog"|"done"|"challenge", ...}
    /// 默认拒绝, 防止无 LLM 能力的运行时误入 agentic 模式。
    fn llm_decide(&mut self, req: &serde_json::Value) -> Result<serde_json::Value, String> {
        let _ = req;
        Err("llm_decide unsupported on this io".into())
    }
}

/// Native device operations for signed `system.*` adapters.
/// Params come from the signed adapter definition, so they are tamper-proof.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SystemOp {
    /// 下载文件到设备私有目录并校验 SHA-256; 不匹配必须失败。
    DownloadFile {
        url: String,
        sha256: String,
    },
    /// 调起系统安装器 (人手确认弹窗是 Android 硬要求, 不可跳过)。
    InstallApk,
    /// 轮询直到目标包安装完成或超时。
    WaitInstalled {
        package: String,
        timeout_ms: u64,
    },
    /// 校验已安装应用的签名证书 SHA-256 (防篡改替换)。
    VerifySigner {
        package: String,
        cert_sha256: String,
    },
    /// 启动目标 app。
    LaunchApp {
        package: String,
    },
    WaitMs {
        ms: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Tap(Anchor),
    SetText {
        target: Anchor,
        value: String,
    },
    PickMedia {
        index: usize,
    },
    Scroll,
    Back,
    CloseDialog,
    /// coordinate tap (vision agents); value JSON {"x","y"}
    TapAt {
        x: i32,
        y: i32,
    },
    /// coordinate swipe (vision agents); value JSON {"x1","y1","x2","y2","ms"?}
    SwipePath {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        ms: u64,
    },
    /// sleep ms (no injection)
    Wait {
        ms: u64,
    },
    /// 只读: 读取锚点(或 near_text_any 标签)旁的文本 — 纯感知, 无副作用
    Read {
        target: Anchor,
    },
    /// 导航到自己的资料页
    OpenSelfProfile,
}

impl FlowStep {
    pub fn to_action(&self, media_count: usize) -> Option<Action> {
        match self.action {
            ActionKind::Tap => self.target.clone().map(Action::Tap),
            ActionKind::SetText => match (&self.target, &self.value) {
                (Some(t), Some(v)) => Some(Action::SetText {
                    target: t.clone(),
                    value: v.clone(),
                }),
                _ => None,
            },
            ActionKind::PickMedia => Some(Action::PickMedia { index: media_count }),
            ActionKind::Scroll => Some(Action::Scroll),
            ActionKind::Back => Some(Action::Back),
            ActionKind::CloseDialog => Some(Action::CloseDialog),
            ActionKind::TapAt => {
                let v = self.value.clone()?;
                let o: serde_json::Value = serde_json::from_str(&v).ok()?;
                Some(Action::TapAt {
                    x: o["x"].as_i64()? as i32,
                    y: o["y"].as_i64()? as i32,
                })
            }
            ActionKind::SwipePath => {
                let v = self.value.clone()?;
                let o: serde_json::Value = serde_json::from_str(&v).ok()?;
                Some(Action::SwipePath {
                    x1: o["x1"].as_i64()? as i32,
                    y1: o["y1"].as_i64()? as i32,
                    x2: o["x2"].as_i64()? as i32,
                    y2: o["y2"].as_i64()? as i32,
                    ms: o["ms"].as_u64().unwrap_or(350),
                })
            }
            ActionKind::Wait => {
                let v = self.value.clone()?;
                let ms = v.parse::<u64>().ok()?;
                Some(Action::Wait { ms })
            }
            ActionKind::Read => self.target.clone().map(|t| Action::Read { target: t }),
            ActionKind::OpenSelfProfile => Some(Action::OpenSelfProfile),
        }
    }
}

#[derive(Debug, Clone)]
pub struct StepOutcome {
    pub step_index: usize,
    pub screen_id: String,
    pub action: Option<Action>,
    pub side_effect: bool,
    pub evidence: String, // redacted refs only; never raw screenshots here
}

#[derive(Debug, Clone)]
pub enum ExecEvent {
    Step(StepOutcome),
    ChallengeDetected {
        screen_id: String,
    },
    UnknownScreen {
        screen_id: String,
        recoveries_left: u32,
        /// 诊断用: 当前屏幕的 describe() 摘要 (ids/texts), 便于云端核验锚点
        screen: String,
    },
    UiDrift(DriftVerdict),
    Completed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecStatus {
    Completed,
    /// task must park for a human (challenge / unknown screen exhausted)
    WaitingUser(String),
    /// adapter/app mismatch: block + alert, no blind taps
    UiDrift(String),
    /// side effect may have happened; caller must verify before anything else
    VerificationPending(String),
    Failed(String),
}

/// 感知故障判定 (MIUI a11y 已知问题): 快照只剩 systemui 窗口或完全为空。
/// 这不是"屏幕未知", 是传感器读不到 App 窗口 — 绝不能按 UNKNOWN 处理
/// (那会在耗尽 recovery 后盲点 BACK, side_effect 之后按返回键是真实输入),
/// 只能纯等待重试。
/// 从 describe() 的 "ids=[a,b,c]" 段提取 id 列表 (真机 JsonSnapshot 序列化格式)。
fn describe_ids(snap: &dyn ScreenSnapshot) -> Vec<String> {
    let d = snap.describe();
    let Some(start) = d.find("ids=[") else {
        return Vec::new();
    };
    let rest = &d[start + 5..];
    let Some(end) = rest.find(']') else {
        return Vec::new();
    };
    rest[..end]
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn perception_broken(snap: &dyn ScreenSnapshot) -> bool {
    let nodes = snap.nodes();
    if nodes.is_empty() {
        // nodes 明细为空时降级看 ids 段:
        //  - ids 全空: a11y 完全没读到窗口 (screen WxH ids=[] texts=[] nodes=[])
        //  - ids 只剩 systemui/android: 窗口树陈旧, App 内容缺席
        // MockSnapshot.describe 是 "ids=[..] texts=[..]", 不含 "nodes=" 段, 不误伤。
        let d = snap.describe();
        if !d.contains("nodes=") {
            return false;
        }
        let ids = describe_ids(snap);
        if ids.is_empty() {
            return d.contains("texts=[]");
        }
        return ids
            .iter()
            .all(|i| i.starts_with("com.android.systemui") || i.starts_with("android:"));
    }
    let mut any_id = false;
    for n in &nodes {
        if n.id.is_empty() {
            continue;
        }
        any_id = true;
        if !n.id.starts_with("com.android.systemui") && !n.id.starts_with("android:") {
            return false;
        }
    }
    // 全空 id 的快照信息量同样为零
    any_id
}

/// verify 单快照在陈旧 a11y 树下必误判, 允许有限次重采样 (纯感知, 无动作)。
const VERIFY_OBSERVE_ATTEMPTS: u32 = 24;
/// 感知故障最多容忍 ~90s (120 × 700ms settle) 再判死刑。
const PERCEPTION_FAIL_LIMIT: u32 = 120;

/// Why a screen matched.
#[derive(Debug, Clone)]
pub struct ScreenMatch {
    pub screen_id: String,
    pub match_rate: f64,
}

pub fn identify_screen(
    snap: &dyn ScreenSnapshot,
    screens: &Map<String, ScreenDef>,
    challenge: Option<&str>,
) -> ScreenMatch {
    // challenge screen wins first (safety)
    if let Some(ch) = challenge
        && let Some(def) = screens.get(ch)
        && def
            .anchors
            .iter()
            .all(|a| crate::drift::anchor_matches(a, snap))
    {
        return ScreenMatch {
            screen_id: ch.to_string(),
            match_rate: anchor_match_rate(&def.anchors, snap),
        };
    }
    let mut best: Option<ScreenMatch> = None;
    for (name, def) in screens {
        if Some(name.as_str()) == challenge {
            continue;
        }
        if !def.anchors.is_empty()
            && def
                .anchors
                .iter()
                .all(|a| crate::drift::anchor_matches(a, snap))
        {
            let rate = anchor_match_rate(&def.anchors, snap);
            if best.as_ref().map(|b| rate > b.match_rate).unwrap_or(true) {
                best = Some(ScreenMatch {
                    screen_id: name.clone(),
                    match_rate: rate,
                });
            }
        }
    }
    best.unwrap_or(ScreenMatch {
        screen_id: "UNKNOWN".to_string(),
        match_rate: 0.0,
    })
}

/// The interpreter. Owns the loop state; the device runtime calls `run`.
pub struct Interpreter<'a> {
    pub def: &'a AdapterDefinition,
    pub app_version: &'a str,
    pub max_safe_recoveries: u32,
}

#[derive(Debug, Clone)]
pub struct AdapterRuntime {
    pub side_effect_done: bool,
    pub events: Vec<ExecEvent>,
    pub status: Option<ExecStatus>,
    /// read 动作 capture 到的值 (key 来自 FlowStep.capture), 纯文本, 供云端 harvest
    pub captured: Map<String, String>,
}

impl<'a> Interpreter<'a> {
    pub fn new(def: &'a AdapterDefinition, app_version: &'a str) -> Self {
        Self {
            def,
            app_version,
            max_safe_recoveries: 20,
        }
    }

    /// Check the App version against the adapter range (drift guard).
    pub fn version_ok(&self) -> Result<bool, crate::version_range::VersionRangeError> {
        VersionRange::parse(&self.def.app.version_range)?.contains(self.app_version)
    }

    /// Run the whole flow against a platform I/O. Returns the final status.
    pub fn run(&mut self, io: &mut dyn PlatformIo, media_count: usize) -> AdapterRuntime {
        let mut rt = AdapterRuntime {
            side_effect_done: false,
            events: Vec::new(),
            status: None,
            captured: Map::new(),
        };
        // version guard first: out of range => block, no blind taps
        match self.version_ok() {
            Ok(true) => {}
            Ok(false) => {
                let v = judge(1.0, 0, false);
                rt.events.push(ExecEvent::UiDrift(v.clone()));
                rt.status = Some(ExecStatus::UiDrift(format!(
                    "app version {} out of range {}",
                    self.app_version, self.def.app.version_range
                )));
                return rt;
            }
            Err(e) => {
                rt.status = Some(ExecStatus::Failed(format!("bad version_range: {e}")));
                return rt;
            }
        }

        let challenge = self.def.challenge_screen().map(|s| s.to_string());
        let mut recoveries_left = self.max_safe_recoveries;
        let mut consecutive_timeouts = 0u32;
        let mut consecutive_unknowns = 0u32;
        let mut perception_fails = 0u32;

        for (i, step) in self.def.flow.iter().enumerate() {
            // OBSERVE -> IDENTIFY -> GUARD: re-observe within the SAME step until
            // the expected screen appears, a challenge appears, or safe
            // recovery is exhausted.
            let m = loop {
                let snap = io.snapshot();
                let m = identify_screen(&*snap, &self.def.screens, challenge.as_deref());
                // challenge always wins
                if Some(m.screen_id.as_str()) == challenge.as_deref() {
                    rt.events.push(ExecEvent::ChallengeDetected {
                        screen_id: m.screen_id.clone(),
                    });
                    rt.status = Some(ExecStatus::WaitingUser(format!(
                        "challenge screen {} at step {i}",
                        m.screen_id
                    )));
                    return rt;
                }
                // 期望屏幕的锚点全匹配即视为到达 (避免多个屏幕锚点重叠时 identify 选错 winner)
                let expect_full_match = self
                    .def
                    .screens
                    .get(&step.expect)
                    .map(|d| !d.anchors.is_empty() && anchor_match_rate(&d.anchors, &*snap) >= 1.0)
                    .unwrap_or(false);
                if m.screen_id == step.expect || expect_full_match {
                    consecutive_unknowns = 0;
                    break m;
                }
                if m.screen_id == "UNKNOWN" {
                    // 感知故障 (a11y 只剩 systemui / 空快照): 只是传感器读不到,
                    // 屏幕本身可能完全正常 — 纯等待重试, 不消耗 recovery 不按 BACK。
                    if perception_broken(&*snap) {
                        perception_fails += 1;
                        if perception_fails > PERCEPTION_FAIL_LIMIT {
                            // 传感器死透: side_effect 之后的结论必须是不确定,
                            // 之前的步骤还没副作用, 直接失败可安全重试。
                            rt.status = Some(if rt.side_effect_done {
                                ExecStatus::VerificationPending(format!(
                                    "perception unavailable for {PERCEPTION_FAIL_LIMIT} polls at step {i}"
                                ))
                            } else {
                                ExecStatus::Failed(format!(
                                    "perception unavailable for {PERCEPTION_FAIL_LIMIT} polls at step {i}"
                                ))
                            });
                            return rt;
                        }
                        let settle = FlowStep {
                            expect: step.expect.clone(),
                            action: ActionKind::Wait,
                            target: None,
                            value: Some("700".into()),
                            side_effect: false,
                            verify: false,
                            capture: None,
                        };
                        let _ = io.perform(&settle);
                        continue; // re-observe
                    }
                    perception_fails = 0;
                    // whitelisted safe recovery first: only Back / CloseDialog.
                    // 冷启动加载屏 (如 X MainLanding) 会在几秒内渲染出目标屏, 此时
                    // 立即 BACK 会直接把 App 踢回启动器。因此先纯等待, 连续多次
                    // 仍未知才按 BACK (真正的错误屏需要 BACK 逃逸)。
                    if recoveries_left > 0 {
                        consecutive_unknowns += 1;
                        // 始终先等 700ms 再决定: 冷启动加载屏需要几秒渲染
                        let settle = FlowStep {
                            expect: step.expect.clone(),
                            action: ActionKind::Wait,
                            target: None,
                            value: Some("700".into()),
                            side_effect: false,
                            verify: false,
                            capture: None,
                        };
                        let _ = io.perform(&settle);
                        if consecutive_unknowns < 90 {
                            continue; // re-observe within the SAME step (纯等待, 不按键)
                        }
                        recoveries_left -= 1;
                        let mut desc = snap.describe();
                        if desc.len() > 600 {
                            let mut end = 600;
                            while !desc.is_char_boundary(end) {
                                end -= 1;
                            }
                            desc.truncate(end);
                        }
                        rt.events.push(ExecEvent::UnknownScreen {
                            screen_id: m.screen_id.clone(),
                            recoveries_left,
                            screen: desc,
                        });
                        let back = FlowStep {
                            expect: step.expect.clone(),
                            action: ActionKind::Back,
                            target: None,
                            value: None,
                            side_effect: false,
                            verify: false,
                            capture: None,
                        };
                        if io.perform(&back).is_err() {
                            consecutive_timeouts += 1;
                        }
                        continue; // re-observe within the SAME step
                    }
                    // safe recoveries exhausted: now judge as drift
                    if let Some(expected) = self.def.screens.get(&step.expect) {
                        let rate = anchor_match_rate(&expected.anchors, &*snap);
                        let verdict = judge(rate, consecutive_timeouts, true);
                        if verdict.drifted {
                            rt.events.push(ExecEvent::UiDrift(verdict.clone()));
                            rt.status = Some(ExecStatus::UiDrift(format!(
                                "{:?} at step {i} (anchor rate {:.2})",
                                verdict.reason, verdict.anchor_match_rate
                            )));
                            return rt;
                        }
                    }
                    rt.status = Some(ExecStatus::WaitingUser(format!(
                        "unknown screen at step {i}, safe recoveries exhausted"
                    )));
                    return rt;
                }
                // known interrupt?
                if let Some(intr) = self
                    .def
                    .known_interrupts
                    .iter()
                    .find(|intr| intr.screen == m.screen_id)
                {
                    let fake = FlowStep {
                        expect: intr.screen.clone(),
                        action: intr.action,
                        target: Some(intr.target.clone()),
                        value: None,
                        side_effect: false,
                        verify: false,
                        capture: None,
                    };
                    let _ = io.perform(&fake);
                    continue; // re-observe within the SAME step
                }
                // recognized but unexpected screen: 可能是上一步导航的转场延迟。
                // 只做"观察 + 等待" (绝不盲点), 消耗一次 recovery 后重试; 不得已才 block。
                if recoveries_left > 0 {
                    recoveries_left -= 1;
                    let mut desc = snap.describe();
                    if desc.len() > 600 {
                        let mut end = 600;
                        while !desc.is_char_boundary(end) {
                            end -= 1;
                        }
                        desc.truncate(end);
                    }
                    rt.events.push(ExecEvent::UnknownScreen {
                        screen_id: m.screen_id.clone(),
                        recoveries_left,
                        screen: desc,
                    });
                    let wait = FlowStep {
                        expect: step.expect.clone(),
                        action: ActionKind::Wait,
                        target: None,
                        value: Some("800".into()),
                        side_effect: false,
                        verify: false,
                        capture: None,
                    };
                    let _ = io.perform(&wait);
                    continue; // re-observe within the SAME step
                }
                rt.status = Some(ExecStatus::Failed(format!(
                    "expected screen {} but identified {} at step {i}",
                    step.expect, m.screen_id
                )));
                return rt;
            };

            // ACT
            if let Some(action) = step.to_action(media_count) {
                if step.side_effect {
                    // side-effect boundary: after this, results may be uncertain
                    rt.side_effect_done = true;
                }
                if let Err(e) = io.perform(step) {
                    if step.side_effect {
                        rt.status = Some(ExecStatus::VerificationPending(format!(
                            "side_effect step {i} failed after execution: {e}"
                        )));
                        return rt;
                    }
                    rt.status = Some(ExecStatus::Failed(format!("step {i} failed: {e}")));
                    return rt;
                }
                // read 动作: 纯感知, 把读到的值按 capture key 收进 rt.captured
                if let (Action::Read { target }, Some(key)) = (&action, &step.capture) {
                    match io.read(target) {
                        Ok(Some(v)) => {
                            rt.captured.insert(key.clone(), v);
                        }
                        Ok(None) => {
                            rt.status = Some(ExecStatus::Failed(format!(
                                "read step {i}: no value near target {:?}",
                                target
                            )));
                            return rt;
                        }
                        Err(e) => {
                            rt.status =
                                Some(ExecStatus::Failed(format!("read step {i} failed: {e}")));
                            return rt;
                        }
                    }
                }
                // set_text 的证据带上替换后的文本 (审计: 设备到底输入了什么);
                // tap 只带锚点摘要, 不带原始坐标; read 带 capture key (不带读到的原始值入证据流)
                let evidence = match &action {
                    Action::SetText { target, value } => format!(
                        "step={i} screen={} se={} set_text target={:?} value={:?}",
                        m.screen_id, step.side_effect, target, value
                    ),
                    Action::Read { .. } => format!(
                        "step={i} screen={} se={} read capture={:?}",
                        m.screen_id, step.side_effect, step.capture
                    ),
                    _ => format!("step={i} screen={} se={}", m.screen_id, step.side_effect),
                };
                rt.events.push(ExecEvent::Step(StepOutcome {
                    step_index: i,
                    screen_id: m.screen_id.clone(),
                    action: Some(action),
                    side_effect: step.side_effect,
                    evidence,
                }));
            }

            // VERIFY: post-condition — 有限次重采样, 一次陈旧 a11y 帧不能判定不确定。
            // UNKNOWN(含感知故障) 时纯等待重试; 一旦出现 challenge 立即 WAITING_USER。
            if step.verify {
                let mut pending = None;
                for _ in 0..VERIFY_OBSERVE_ATTEMPTS {
                    let snap2 = io.snapshot();
                    let m2 = identify_screen(&*snap2, &self.def.screens, challenge.as_deref());
                    if Some(m2.screen_id.as_str()) == challenge.as_deref() {
                        rt.events.push(ExecEvent::ChallengeDetected {
                            screen_id: m2.screen_id.clone(),
                        });
                        rt.status = Some(ExecStatus::WaitingUser(format!(
                            "challenge after side_effect step {i}"
                        )));
                        return rt;
                    }
                    if m2.screen_id != "UNKNOWN" {
                        pending = None;
                        break;
                    }
                    pending = Some(m2);
                    let settle = FlowStep {
                        expect: step.expect.clone(),
                        action: ActionKind::Wait,
                        target: None,
                        value: Some("1000".into()),
                        side_effect: false,
                        verify: false,
                        capture: None,
                    };
                    let _ = io.perform(&settle);
                }
                if pending.is_some() {
                    rt.status = Some(ExecStatus::VerificationPending(format!(
                        "post-condition of step {i} not met"
                    )));
                    return rt;
                }
            }
        }
        rt.events.push(ExecEvent::Completed);
        rt.status = Some(ExecStatus::Completed);
        rt
    }
}
