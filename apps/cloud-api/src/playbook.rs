//! 目标/KPI 控制器 + Playbook 库与执行器 (operation-execution-framework.md §2/§6/§8)。
//!
//! 控制器主循环 (controller_loop, main.rs spawn, 周期 SINCY_PLAYBOOK_INTERVAL_SECS 默认 30min):
//!   for 每个 RUNNING 员工的绑定账号:
//!     组装 可用 playbooks = 通用集(scope='generic') + 该平台特有集(scope='channel:<platform>')
//!     按"学习给的 success_metric 排序 + 探索预算"选下一个 playbook
//!     run_playbook: discover → per_item(dedup 查 action_ledger → KPI 压顶 → 派发签名适配器设备任务
//!                   → 写 action_ledger 行 outcome_state=pending*) → 按 max_per_tick 配速
//!   outcome_check_pass: 到期的 pending 行回采 outcome → 更新 ledger → 聚合 success_rate 写学习
//!
//! 优先级硬约束: 健康止损(D) > 合规(B) > 配额(A) > 增长(C) —— 派发前先查 KPI guardrail,
//! blocked 即停派该账号 (与 kpi.rs record_action 口径一致)。
//!
//! 边界: side-effect 一律走已签名适配器经设备任务下发; 本模块只做编排与记账, 不碰屏幕。
//! action_ledger / playbooks 不上 FORCE RLS, 显式 agency_id scope (同 0048 口径)。

use axum::{
    Json,
    extract::{Extension, Path, Query, State},
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::Row;

use crate::auth::AuthCtx;
use crate::state::AppState;

fn err(e: impl ToString) -> axum::response::Response {
    crate::api::app_error_response(sincy_common::AppError::retryable("db", e.to_string()))
}

pub fn routes() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/playbooks", get(list_playbooks))
        .route("/playbooks/{id}", get(get_playbook).put(update_playbook))
        .route("/playbooks/{id}/run", post(run_playbook_now))
        .route("/employees/{id}/actions", get(list_actions))
        .route("/controller/status", get(controller_status))
}

// ---------------------------------------------------------------------------
// 后台控制器
// ---------------------------------------------------------------------------

pub async fn controller_loop(pool: sqlx::PgPool) {
    let interval_secs: u64 = std::env::var("SINCY_PLAYBOOK_INTERVAL_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30 * 60);
    tracing::info!(interval_secs, "playbook controller_loop started");
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval_secs.max(60)));
    loop {
        tick.tick().await;
        controller_pass(&pool).await;
        outcome_check_pass(&pool).await;
    }
}

struct AccountRow {
    agency_id: uuid::Uuid,
    employee_id: uuid::Uuid,
    brand_id: uuid::Uuid,
    platform: String,
    account_id: String,
}

/// 一轮控制器 pass: 每个活跃账号选一个 playbook 跑一轮。
async fn controller_pass(pool: &sqlx::PgPool) {
    let accounts = match sqlx::query(
        "SELECT ea.agency_id, ea.employee_id, e.brand_id, ea.platform, ea.account_id
         FROM employee_accounts ea
         JOIN digital_employees e ON e.id = ea.employee_id
         WHERE e.status = 'RUNNING'",
    )
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "controller: load accounts failed");
            return;
        }
    };
    for r in accounts {
        let acct = AccountRow {
            agency_id: r.get("agency_id"),
            employee_id: r.get("employee_id"),
            brand_id: r.get("brand_id"),
            platform: r.get("platform"),
            account_id: r.get("account_id"),
        };
        run_controller_for_account(pool, &acct).await;
    }
}

async fn run_controller_for_account(pool: &sqlx::PgPool, acct: &AccountRow) {
    // 组装可用 playbook 集
    let pbs = match sqlx::query(
        "SELECT playbook_id, scope, goal, success_metric, recipe, caps FROM playbooks
         WHERE enabled = true AND (scope = 'generic' OR scope = $1)
         ORDER BY playbook_id",
    )
    .bind(format!("channel:{}", acct.platform))
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(_) => return,
    };
    if pbs.is_empty() {
        return;
    }
    // 学习排序: 取该员工最近一条 playbook:<id> 学习的 success_rate; 无样本的给探索随机分
    let mut scored: Vec<(f64, Value)> = Vec::new();
    for pb in &pbs {
        let pid: String = pb.get("playbook_id");
        let rate: Option<f64> = sqlx::query_scalar(
            "SELECT (result->>'success_rate')::float8 FROM employee_experiments
             WHERE employee_id = $1 AND variable = $2 AND result ? 'success_rate'
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(acct.employee_id)
        .bind(format!("playbook:{pid}"))
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        let score = rate.unwrap_or_else(|| {
            // 探索预算: 无学习的 playbook 给 0..1 随机分 (确定性种子不可用, 用行数抖动)
            use std::time::{SystemTime, UNIX_EPOCH};
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            (nanos % 1000) as f64 / 1000.0
        });
        scored.push((
            score,
            json!({
                "playbook_id": pid,
                "scope": pb.get::<String, _>("scope"),
                "goal": pb.get::<String, _>("goal"),
                "success_metric": pb.get::<String, _>("success_metric"),
                "recipe": pb.get::<Value, _>("recipe"),
                "caps": pb.get::<Value, _>("caps"),
            }),
        ));
    }
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));

    for (_, pb) in scored {
        let pid = pb["playbook_id"].as_str().unwrap_or("").to_string();
        // community_reply 由 interaction_loop 承担派发, 控制器只记账不重复派发
        if pid == "community_reply" {
            continue;
        }
        let budget = pb["caps"]["max_per_tick"].as_i64().unwrap_or(5).max(1) as usize;
        let done = run_playbook(pool, acct, &pb, budget).await;
        if done > 0 {
            tracing::info!(employee = %acct.employee_id, playbook = %pid, done, "controller ran playbook");
            break; // 每轮每账号跑一个 playbook (主循环语义)
        }
    }
}

/// 执行一个 playbook 一轮, 返回本轮实际派发的动作数。
async fn run_playbook(pool: &sqlx::PgPool, acct: &AccountRow, pb: &Value, budget: usize) -> usize {
    let pid = pb["playbook_id"].as_str().unwrap_or("");
    let recipe = &pb["recipe"];
    match pid {
        "read_metrics" => run_read_metrics(pool, acct, pb).await.min(budget),
        "publish" => run_publish(pool, acct, pb, budget).await,
        "follow_niche" | "x.mutual_follow_threads" => run_follow_like(pool, acct, pb, budget).await,
        _ => {
            // 通用 recipe 驱动兜底: 按 composite 里声明的原语逐个派发 (适配器齐的才执行)
            run_generic_recipe(pool, acct, pb, recipe, budget).await
        }
    }
}

// ---------------------------------------------------------------------------
// 各 playbook 实现
// ---------------------------------------------------------------------------

/// read_metrics: 派发 <platform>.read_followers 设备任务 (幂等小时桶), 回执由 account_metrics harvest。
async fn run_read_metrics(pool: &sqlx::PgPool, acct: &AccountRow, pb: &Value) -> usize {
    let adapter_id = format!("{}.read_followers", acct.platform);
    let hour_bucket = chrono::Utc::now().format("%Y%m%d%H").to_string();
    let idem = format!(
        "pb-{}-{}-{}-{}",
        pb["playbook_id"], acct.platform, acct.account_id, hour_bucket
    );
    let ok = dispatch_device_task(
        pool,
        acct,
        "read_followers",
        &adapter_id,
        json!({}),
        &idem,
        None,
    )
    .await;
    if ok {
        let _ = record_ledger(
            pool,
            acct,
            pb,
            "read_followers",
            Some(&acct.account_id),
            None,
            None,
            "done",
        )
        .await;
        1
    } else {
        0
    }
}

/// follow 类 playbook: 从情报实体里发现候选作者 (focus 过滤 + ledger 去重), 派发 <platform>.follow。
async fn run_follow_like(
    pool: &sqlx::PgPool,
    acct: &AccountRow,
    pb: &Value,
    budget: usize,
) -> usize {
    let pid = pb["playbook_id"].as_str().unwrap_or("");
    // discover: 优先 <platform>.search 适配器 (x.mutual_follow_threads 的 #互关 搜索);
    // 当前无独立 search 适配器时, 落回情报实体里的社交账号 (pulse 产出), 口径与 follow_niche 一致。
    let adapter_id = format!("{}.follow", acct.platform);
    if active_adapter_version(pool, &adapter_id).await.is_none() {
        return 0;
    }
    // 员工 focus (用于相关性过滤; general = 全量)
    let focus = load_focus_of(pool, acct.agency_id, acct.employee_id).await;

    // handle 优先取 payload.handle, 否则从 canonical_url/url 路径最后一段派生 (如 https://x.com/ScarletKc)
    let cand = match sqlx::query(
        "SELECT payload->>'handle' AS handle,
                COALESCE(payload->>'canonical_url', payload->>'url', '') AS url,
                payload->>'display_name' AS name,
                industry_tags, payload
         FROM intelligence_entities
         WHERE entity_type IN ('social_account', 'creator')
           AND (payload ? 'handle' OR payload ? 'canonical_url' OR payload ? 'url')
           AND observed_at > now() - interval '7 days'
         ORDER BY observed_at DESC
         LIMIT 200",
    )
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(_) => return 0,
    };
    let mut done = 0usize;
    for c in cand {
        if done >= budget {
            break;
        }
        let raw_handle: Option<String> = c
            .get::<Option<String>, _>("handle")
            .filter(|h| !h.is_empty());
        let url: String = c.get::<Option<String>, _>("url").unwrap_or_default();
        let handle: String = match raw_handle {
            Some(h) => h.trim_start_matches('@').to_string(),
            None => {
                // 从 URL 路径最后一段派生 handle (去掉 query/fragment)
                url.trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .map(|seg| seg.split(['?', '#']).next().unwrap_or("").to_string())
                    .filter(|seg| !seg.is_empty() && seg.len() <= 30)
                    .map(|seg| seg.trim_start_matches('@').to_string())
                    .unwrap_or_default()
            }
        };
        if handle.is_empty() {
            continue;
        }
        // focus 硬过滤 (与 WS2 口径一致)
        if let Some(f) = &focus
            && !f.is_general()
        {
            let tags: Vec<String> = c
                .get::<Option<Value>, _>("industry_tags")
                .map(|v| {
                    v.as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            let name = c.get::<Option<String>, _>("name").unwrap_or_default();
            let payload = c.get::<Option<Value>, _>("payload").unwrap_or(json!({}));
            let text = format!(
                "{name} {}",
                payload.get("bio").and_then(|v| v.as_str()).unwrap_or("")
            );
            if f.excluded_hit(&text) {
                continue;
            }
            if !tags.is_empty() && !f.tags_intersect(&tags) {
                continue;
            }
            if tags.is_empty() && !f.keyword_hit(&text) {
                continue;
            }
        }
        // ledger 去重: 同账号同动作同 target 做过即跳 (唯一索引兜底)
        let exists: Option<(uuid::Uuid,)> = sqlx::query_as(
            "SELECT id FROM action_ledger
             WHERE platform = $1 AND account_id = $2 AND action = 'follow' AND target_handle = $3
             LIMIT 1",
        )
        .bind(&acct.platform)
        .bind(&acct.account_id)
        .bind(&handle)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        if exists.is_some() {
            continue;
        }
        // KPI 配额压顶 (A) — 达额即停派本账号
        match crate::kpi::record_action(
            pool,
            acct.agency_id,
            Some(acct.employee_id),
            &acct.platform,
            &acct.account_id,
            "follow",
            None,
        )
        .await
        {
            Ok(v) if v["blocked"].as_bool().unwrap_or(false) => {
                tracing::info!(platform = %acct.platform, account = %acct.account_id, reason = %v["reason"], "playbook follow blocked by quota/guardrail");
                break;
            }
            Err(_) => break,
            _ => {}
        }
        let hour_bucket = chrono::Utc::now().format("%Y%m%d%H").to_string();
        let idem = format!(
            "pb-{pid}-follow-{}-{}-{}",
            acct.account_id, handle, hour_bucket
        );
        let ctx = json!({"target_handle": handle});
        let ok = dispatch_device_task(pool, acct, "follow", &adapter_id, ctx, &idem, None).await;
        if !ok {
            continue;
        }
        if record_ledger(
            pool,
            acct,
            pb,
            "follow",
            Some(&handle),
            None,
            None,
            "pending_followback",
        )
        .await
        .is_some()
        {
            done += 1;
        }
    }
    done
}

/// publish: 取已 approve 且未发过的内容包, 走设备 publish_post 任务 (包文本由网关注入 package_text)。
async fn run_publish(pool: &sqlx::PgPool, acct: &AccountRow, pb: &Value, budget: usize) -> usize {
    let pid = pb["playbook_id"].as_str().unwrap_or("");
    let adapter_id = format!("{}.publish_post", acct.platform);
    if active_adapter_version(pool, &adapter_id).await.is_none() {
        return 0;
    }
    let pkgs = match sqlx::query(
        "SELECT id, version, action FROM publishing_packages
         WHERE agency_id = $1 AND brand_id = $2 AND platform = $3
           AND approval_status IN ('approved', 'auto_approved')
         ORDER BY created_at DESC LIMIT 50",
    )
    .bind(acct.agency_id)
    .bind(acct.brand_id)
    .bind(&acct.platform)
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(_) => return 0,
    };
    let mut done = 0usize;
    for p in pkgs {
        if done >= budget {
            break;
        }
        let pkg_id: uuid::Uuid = p.get("id");
        let pkg_ver: i32 = p.get("version");
        let action: String = p.get("action");
        let target_ref = format!("{pkg_id}:{pkg_ver}");
        let exists: Option<(uuid::Uuid,)> = sqlx::query_as(
            "SELECT id FROM action_ledger
             WHERE platform = $1 AND account_id = $2 AND action = 'post' AND target_ref = $3 LIMIT 1",
        )
        .bind(&acct.platform)
        .bind(&acct.account_id)
        .bind(&target_ref)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        if exists.is_some() {
            continue;
        }
        match crate::kpi::record_action(
            pool,
            acct.agency_id,
            Some(acct.employee_id),
            &acct.platform,
            &acct.account_id,
            "post",
            None,
        )
        .await
        {
            Ok(v) if v["blocked"].as_bool().unwrap_or(false) => break,
            Err(_) => break,
            _ => {}
        }
        let hour_bucket = chrono::Utc::now().format("%Y%m%d%H").to_string();
        let idem = format!(
            "pb-{pid}-post-{}-{}-{}",
            acct.account_id, target_ref, hour_bucket
        );
        let ok = dispatch_device_task(
            pool,
            acct,
            &action,
            &adapter_id,
            json!({}),
            &idem,
            Some((pkg_id, pkg_ver)),
        )
        .await;
        if ok
            && record_ledger(
                pool,
                acct,
                pb,
                "post",
                None,
                Some(&target_ref),
                None,
                "pending_outcome",
            )
            .await
            .is_some()
        {
            done += 1;
        }
    }
    done
}

/// 通用 recipe 兜底: composite 里声明的原语, 适配器 active 的才派发。
async fn run_generic_recipe(
    pool: &sqlx::PgPool,
    acct: &AccountRow,
    pb: &Value,
    recipe: &Value,
    budget: usize,
) -> usize {
    let pid = pb["playbook_id"].as_str().unwrap_or("");
    let composite = recipe["per_item"]["composite"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let mut done = 0usize;
    for prim in composite {
        if done >= budget {
            break;
        }
        let prim = prim.as_str().unwrap_or("");
        let adapter_id = format!("{}.{prim}", acct.platform);
        if active_adapter_version(pool, &adapter_id).await.is_none() {
            tracing::info!(playbook = %pid, primitive = %prim, "no active adapter, skip");
            continue;
        }
        match crate::kpi::record_action(
            pool,
            acct.agency_id,
            Some(acct.employee_id),
            &acct.platform,
            &acct.account_id,
            prim,
            None,
        )
        .await
        {
            Ok(v) if v["blocked"].as_bool().unwrap_or(false) => break,
            Err(_) => break,
            _ => {}
        }
        let hour_bucket = chrono::Utc::now().format("%Y%m%d%H").to_string();
        let idem = format!("pb-{pid}-{prim}-{}-{}", acct.account_id, hour_bucket);
        if dispatch_device_task(pool, acct, prim, &adapter_id, json!({}), &idem, None).await {
            if record_ledger(
                pool,
                acct,
                pb,
                prim,
                Some(&acct.account_id),
                None,
                None,
                "pending_outcome",
            )
            .await
            .is_some()
            {
                done += 1;
            }
        }
    }
    done
}

// ---------------------------------------------------------------------------
// 延迟 outcome 回采 (§8): pending 行到期 → 评估 → 更新 ledger → 喂学习
// ---------------------------------------------------------------------------

async fn outcome_check_pass(pool: &sqlx::PgPool) {
    // 取到期 pending 行 (默认 24h, 可被 recipe.outcome_check.after_hours 覆盖, 这里统一按 24h 扫描)
    let rows = match sqlx::query(
        "SELECT l.id, l.agency_id, l.employee_id, l.platform, l.account_id, l.playbook,
                l.action, l.target_handle, l.target_ref, l.device_task_id, l.done_at
         FROM action_ledger l
         WHERE l.outcome_state LIKE 'pending%'
           AND l.done_at < now() - interval '24 hours'
         ORDER BY l.done_at ASC
         LIMIT 100",
    )
    .fetch_all(pool)
    .await
    {
        Ok(r) => r,
        Err(_) => return,
    };
    for r in rows {
        let id: uuid::Uuid = r.get("id");
        let action: String = r.get("action");
        let platform: String = r.get("platform");
        let account_id: String = r.get("account_id");
        let playbook: String = r.get("playbook");
        let employee_id: Option<uuid::Uuid> = r.get("employee_id");
        let task_id: Option<uuid::Uuid> = r.get("device_task_id");

        let (state, detail) = match action.as_str() {
            "read_followers" | "read_mentions" | "read_timeline" => {
                ("done".to_string(), json!({"note": "read-only action"}))
            }
            "follow" | "comment" | "reply" => {
                // 回关/互动回采: 无 per-author 设备读数时, 用粉丝数时间序列差分做批量启发式
                // (account_metric_samples), 明确标注 heuristic, 不伪造精确值。
                let delta = follower_delta(pool, &platform, &account_id).await;
                let (st, extra) = if delta > 0 {
                    (
                        "followed_back".to_string(),
                        json!({"followers_delta": delta}),
                    )
                } else {
                    (
                        "no_followback".to_string(),
                        json!({"followers_delta": delta}),
                    )
                };
                (
                    st,
                    json!({"heuristic": "account_follower_delta", "detail": extra}),
                )
            }
            "post" => {
                // 任务终态以 device_tasks 为准 (measurement drain 持续回写 engagement 指标)
                (
                    "posted".to_string(),
                    json!({"task_id": task_id, "note": "engagement via cycle_measurements drain"}),
                )
            }
            _ => ("checked_no_signal".to_string(), json!({})),
        };
        let _ = sqlx::query(
            "UPDATE action_ledger
             SET outcome_state = $2, outcome_checked_at = now(), outcome_detail = $3
             WHERE id = $1",
        )
        .bind(id)
        .bind(&state)
        .bind(&detail)
        .execute(pool)
        .await;

        // 聚合该 playbook 近期回采成功率 → 写一条学习 (供下轮控制器排序消费)
        if let Some(eid) = employee_id {
            let stats: Option<(i64, i64)> = sqlx::query_as(
                "SELECT
                   count(*) FILTER (WHERE outcome_state IN ('followed_back','posted'))::bigint AS wins,
                   count(*) FILTER (WHERE outcome_state IN ('followed_back','posted','no_followback','checked_no_signal'))::bigint AS total
                 FROM action_ledger
                 WHERE employee_id = $1 AND playbook = $2 AND outcome_checked_at IS NOT NULL
                   AND outcome_checked_at > now() - interval '7 days'",
            )
            .bind(eid)
            .bind(&playbook)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
            if let Some((wins, total)) = stats
                && total >= 3
            {
                let rate = wins as f64 / total as f64;
                let _ = sqlx::query(
                    "INSERT INTO employee_experiments (employee_id, hypothesis, variable, status, result, adjustment)
                     VALUES ($1, $2, $3, 'DONE', $4, $5)",
                )
                .bind(eid)
                .bind(format!("playbook {playbook} success_rate={rate:.2} (wins {wins}/{total}, heuristic outcome)"))
                .bind(format!("playbook:{playbook}"))
                .bind(json!({"success_rate": rate, "wins": wins, "total": total, "source": "action_ledger_outcome"}))
                .bind(json!({"source": "playbook_outcome", "playbook": playbook}))
                .execute(pool)
                .await;
            }
        }
    }
}

/// 粉丝数时间序列差分 (最新 vs 48h 前), 无样本返回 0。
async fn follower_delta(pool: &sqlx::PgPool, platform: &str, account_id: &str) -> i64 {
    let latest: Option<(i64,)> = sqlx::query_as(
        "SELECT followers FROM account_metric_samples
         WHERE platform = $1 AND account_id = $2 AND followers IS NOT NULL
         ORDER BY observed_at DESC LIMIT 1",
    )
    .bind(platform)
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let prev: Option<(i64,)> = sqlx::query_as(
        "SELECT followers FROM account_metric_samples
         WHERE platform = $1 AND account_id = $2 AND followers IS NOT NULL
           AND observed_at < now() - interval '24 hours'
         ORDER BY observed_at DESC LIMIT 1",
    )
    .bind(platform)
    .bind(account_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    match (latest, prev) {
        (Some(a), Some(b)) => a.0 - b.0,
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// 派发 / 记账 / 查询辅助
// ---------------------------------------------------------------------------

async fn active_adapter_version(pool: &sqlx::PgPool, adapter_id: &str) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT v.version FROM app_adapter_versions v
         WHERE v.adapter_id = $1 AND v.state = 'active' ORDER BY v.version DESC LIMIT 1",
    )
    .bind(adapter_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
}

/// 派发一个设备任务 (execution_routes + device_tasks, 租户事务内, 小时桶幂等键)。
async fn dispatch_device_task(
    pool: &sqlx::PgPool,
    acct: &AccountRow,
    action: &str,
    adapter_id: &str,
    extra_ctx: Value,
    idem: &str,
    package: Option<(uuid::Uuid, i32)>,
) -> bool {
    let Some(version) = active_adapter_version(pool, adapter_id).await else {
        return false;
    };
    let task_id = uuid::Uuid::new_v4();
    let route_id = uuid::Uuid::new_v4();
    let mut ctx = json!({
        "platform": acct.platform,
        "account_id": acct.account_id,
        "action": action,
        "adapter": adapter_id,
        "employee_id": acct.employee_id.to_string(),
    });
    if let Value::Object(m) = &mut ctx {
        if let Value::Object(e) = extra_ctx {
            for (k, v) in e {
                m.insert(k.clone(), v.clone());
            }
        }
    }
    let mut tx = match pool.begin().await {
        Ok(t) => t,
        Err(_) => return false,
    };
    if sqlx::query(&format!(
        "SET LOCAL app.current_agency_id = '{}'",
        acct.agency_id
    ))
    .execute(&mut *tx)
    .await
    .is_err()
    {
        return false;
    }
    let r = sqlx::query(
        "INSERT INTO execution_routes (id, agency_id, task_id, platform, action, selected_route, capability_status, priority)
         VALUES ($1, $2, $3, $4, $5, 'device', 'verified', 50)
         ON CONFLICT DO NOTHING",
    )
    .bind(route_id)
    .bind(acct.agency_id)
    .bind(task_id)
    .bind(&acct.platform)
    .bind(action)
    .execute(&mut *tx)
    .await;
    if r.is_err() {
        return false;
    }
    let (pkg_id, pkg_ver) = match package {
        Some((a, b)) => (Some(a), Some(b)),
        None => (None, None),
    };
    let r = sqlx::query(
        "INSERT INTO device_tasks (id, agency_id, brand_id, idempotency_key, state, route_id, package_id, package_version, adapter_version, context)
         VALUES ($1, $2, $3, $4, 'QUEUED', $5, $6, $7, $8, $9)
         ON CONFLICT (agency_id, idempotency_key) DO NOTHING",
    )
    .bind(task_id)
    .bind(acct.agency_id)
    .bind(acct.brand_id)
    .bind(idem)
    .bind(route_id)
    .bind(pkg_id)
    .bind(pkg_ver)
    .bind(version)
    .bind(ctx)
    .execute(&mut *tx)
    .await;
    match r {
        Ok(res) if res.rows_affected() == 1 => {
            let _ = tx.commit().await;
            true
        }
        _ => {
            let _ = tx.rollback().await;
            false
        }
    }
}

/// 写一条 action_ledger 行 (唯一索引兜底去重, 命中重复返回 None)。
async fn record_ledger(
    pool: &sqlx::PgPool,
    acct: &AccountRow,
    pb: &Value,
    action: &str,
    target_handle: Option<&str>,
    target_ref: Option<&str>,
    task_id: Option<uuid::Uuid>,
    outcome_state: &str,
) -> Option<uuid::Uuid> {
    let pid = pb["playbook_id"].as_str().unwrap_or("");
    let r = sqlx::query_scalar(
        "INSERT INTO action_ledger
           (agency_id, employee_id, platform, account_id, playbook, action,
            target_handle, target_ref, device_task_id, outcome_state)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
         ON CONFLICT DO NOTHING
         RETURNING id",
    )
    .bind(acct.agency_id)
    .bind(acct.employee_id)
    .bind(&acct.platform)
    .bind(&acct.account_id)
    .bind(pid)
    .bind(action)
    .bind(target_handle)
    .bind(target_ref)
    .bind(task_id)
    .bind(outcome_state)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    r
}

async fn load_focus_of(
    pool: &sqlx::PgPool,
    _agency_id: uuid::Uuid,
    employee_id: uuid::Uuid,
) -> Option<crate::focus::Focus> {
    let identity: Option<Value> = sqlx::query_scalar(
        "SELECT v.identity FROM employee_identity_versions v
         WHERE v.employee_id = $1 AND v.status = 'active'
         ORDER BY v.version DESC LIMIT 1",
    )
    .bind(employee_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    identity.map(|i| crate::focus::focus_from_identity(&i))
}

// ---------------------------------------------------------------------------
// HTTP 端点
// ---------------------------------------------------------------------------

/// GET /playbooks — playbook 库 + 各自最近学习到的 success_rate
async fn list_playbooks(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthCtx>,
) -> Result<Json<Value>, axum::response::Response> {
    let pool = state.pool().map_err(crate::api::app_error_response)?;
    let rows = sqlx::query(
        "SELECT p.playbook_id, p.scope, p.goal, p.success_metric, p.recipe, p.caps, p.enabled, p.description, p.updated_at,
                (SELECT (e.result->>'success_rate')::float8 FROM employee_experiments e
                 JOIN digital_employees de ON de.id = e.employee_id
                 WHERE e.variable = 'playbook:' || p.playbook_id AND e.result ? 'success_rate'
                   AND de.agency_id = $1
                 ORDER BY e.created_at DESC LIMIT 1) AS learned_rate
         FROM playbooks p ORDER BY p.scope, p.playbook_id",
    )
    .bind(auth.agency_id.as_uuid())
    .fetch_all(pool)
    .await
    .map_err(err)?;
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "playbook_id": r.get::<String, _>("playbook_id"),
                "scope": r.get::<String, _>("scope"),
                "goal": r.get::<String, _>("goal"),
                "success_metric": r.get::<String, _>("success_metric"),
                "recipe": r.get::<Value, _>("recipe"),
                "caps": r.get::<Value, _>("caps"),
                "enabled": r.get::<bool, _>("enabled"),
                "description": r.get::<String, _>("description"),
                "learned_success_rate": r.try_get::<Option<f64>, _>("learned_rate").ok().flatten(),
                "updated_at": r.get::<chrono::DateTime<chrono::Utc>, _>("updated_at"),
            })
        })
        .collect();
    Ok(Json(json!({"playbooks": list})))
}

async fn get_playbook(
    State(state): State<AppState>,
    Extension(_auth): Extension<AuthCtx>,
    Path(id): Path<String>,
) -> Result<Json<Value>, axum::response::Response> {
    let pool = state.pool().map_err(crate::api::app_error_response)?;
    let r = sqlx::query("SELECT * FROM playbooks WHERE playbook_id = $1")
        .bind(&id)
        .fetch_optional(pool)
        .await
        .map_err(err)?;
    match r {
        Some(r) => Ok(Json(json!({
            "playbook_id": r.get::<String, _>("playbook_id"),
            "scope": r.get::<String, _>("scope"),
            "goal": r.get::<String, _>("goal"),
            "success_metric": r.get::<String, _>("success_metric"),
            "recipe": r.get::<Value, _>("recipe"),
            "caps": r.get::<Value, _>("caps"),
            "enabled": r.get::<bool, _>("enabled"),
            "description": r.get::<String, _>("description"),
        }))),
        None => Ok(Json(json!({"error": "not_found"}))),
    }
}

/// PUT /playbooks/{id} — {enabled?, caps?, description?}
async fn update_playbook(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthCtx>,
    Path(id): Path<String>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, axum::response::Response> {
    crate::api::require_manager(&auth)?;
    let pool = state.pool().map_err(crate::api::app_error_response)?;
    let enabled = body.get("enabled").and_then(|v| v.as_bool());
    let caps = body.get("caps").cloned();
    let desc = body.get("description").and_then(|v| v.as_str());
    let r = sqlx::query(
        "UPDATE playbooks SET
           enabled = COALESCE($2, enabled),
           caps = COALESCE($3, caps),
           description = COALESCE($4, description),
           updated_at = now()
         WHERE playbook_id = $1 RETURNING playbook_id",
    )
    .bind(&id)
    .bind(enabled)
    .bind(caps)
    .bind(desc)
    .fetch_optional(pool)
    .await
    .map_err(err)?;
    let _ = auth;
    match r {
        Some(row) => Ok(Json(
            json!({"updated": row.get::<String, _>("playbook_id")}),
        )),
        None => Ok(Json(json!({"error": "not_found"}))),
    }
}

/// POST /playbooks/{id}/run?employee_id= — 手动触发一轮 (便于调试)
async fn run_playbook_now(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthCtx>,
    Path(id): Path<String>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, axum::response::Response> {
    crate::api::require_manager(&auth)?;
    let pool = state.pool().map_err(crate::api::app_error_response)?;
    let agency = *auth.agency_id.as_uuid();
    let Some(emp_str) = q.get("employee_id") else {
        return Ok(Json(json!({"error": "employee_id required"})));
    };
    let Ok(employee_id) = uuid::Uuid::parse_str(emp_str) else {
        return Ok(Json(json!({"error": "bad employee_id"})));
    };
    let r = sqlx::query(
        "SELECT ea.platform, ea.account_id, e.brand_id
         FROM employee_accounts ea JOIN digital_employees e ON e.id = ea.employee_id
         WHERE ea.employee_id = $1 AND e.agency_id = $2 LIMIT 1",
    )
    .bind(employee_id)
    .bind(agency)
    .fetch_optional(pool)
    .await
    .map_err(err)?;
    let Some(r) = r else {
        return Ok(Json(json!({"error": "no bound account for employee"})));
    };
    let acct = AccountRow {
        agency_id: agency,
        employee_id,
        brand_id: r.get("brand_id"),
        platform: r.get("platform"),
        account_id: r.get("account_id"),
    };
    let pb = sqlx::query(
        "SELECT playbook_id, recipe, caps FROM playbooks WHERE playbook_id = $1 AND enabled = true",
    )
    .bind(&id)
    .fetch_optional(pool)
    .await
    .map_err(err)?;
    let Some(pb) = pb else {
        return Ok(Json(json!({"error": "playbook not found or disabled"})));
    };
    let pbv = json!({
        "playbook_id": pb.get::<String, _>("playbook_id"),
        "recipe": pb.get::<Value, _>("recipe"),
        "caps": pb.get::<Value, _>("caps"),
    });
    let budget = pbv["caps"]["max_per_tick"].as_i64().unwrap_or(5).max(1) as usize;
    let done = run_playbook(pool, &acct, &pbv, budget).await;
    Ok(Json(json!({"playbook": id, "dispatched": done})))
}

/// GET /employees/{id}/actions?limit= — 该员工的 action_ledger 行 (租户 scope)
async fn list_actions(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthCtx>,
    Path(id): Path<uuid::Uuid>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Result<Json<Value>, axum::response::Response> {
    let pool = state.pool().map_err(crate::api::app_error_response)?;
    let limit: i64 = q
        .get("limit")
        .and_then(|s| s.parse().ok())
        .unwrap_or(50)
        .clamp(1, 500);
    let rows = sqlx::query(
        "SELECT l.id, l.playbook, l.action, l.target_handle, l.target_ref, l.outcome_state,
                l.done_at, l.outcome_checked_at, l.outcome_detail
         FROM action_ledger l
         JOIN digital_employees e ON e.id = l.employee_id
         WHERE l.employee_id = $1 AND e.agency_id = $2
         ORDER BY l.done_at DESC LIMIT $3",
    )
    .bind(id)
    .bind(auth.agency_id.as_uuid())
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(err)?;
    let list: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": r.get::<uuid::Uuid, _>("id"),
                "playbook": r.get::<String, _>("playbook"),
                "action": r.get::<String, _>("action"),
                "target_handle": r.get::<Option<String>, _>("target_handle"),
                "target_ref": r.get::<Option<String>, _>("target_ref"),
                "outcome_state": r.get::<String, _>("outcome_state"),
                "done_at": r.get::<chrono::DateTime<chrono::Utc>, _>("done_at"),
                "outcome_checked_at": r.get::<Option<chrono::DateTime<chrono::Utc>>, _>("outcome_checked_at"),
                "outcome_detail": r.get::<Value, _>("outcome_detail"),
            })
        })
        .collect();
    Ok(Json(json!({"actions": list})))
}

/// GET /controller/status — 控制器概览 (playbook 数 / 今日动作数 / pending 回采数)
async fn controller_status(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthCtx>,
) -> Result<Json<Value>, axum::response::Response> {
    let pool = state.pool().map_err(crate::api::app_error_response)?;
    let agency = *auth.agency_id.as_uuid();
    let pbs: (i64,) = sqlx::query_as("SELECT count(*) FROM playbooks WHERE enabled = true")
        .fetch_one(pool)
        .await
        .map_err(err)?;
    let today: (i64,) = sqlx::query_as(
        "SELECT count(*) FROM action_ledger WHERE agency_id = $1 AND day_bucket = CURRENT_DATE",
    )
    .bind(agency)
    .fetch_one(pool)
    .await
    .map_err(err)?;
    let pending: (i64,) = sqlx::query_as(
        "SELECT count(*) FROM action_ledger WHERE agency_id = $1 AND outcome_state LIKE 'pending%'",
    )
    .bind(agency)
    .fetch_one(pool)
    .await
    .map_err(err)?;
    Ok(Json(json!({
        "enabled_playbooks": pbs.0,
        "actions_today": today.0,
        "pending_outcomes": pending.0,
    })))
}
