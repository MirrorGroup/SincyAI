-- 0049: 行级 action_ledger (per-target 去重 + 延迟 outcome 回采) + playbook 库
-- 对应 operation-execution-framework.md §6/§8:
--   action_ledger 记录每一次 side-effect 动作的"对象级"行 (谁、对谁、哪个 playbook、结果状态),
--   与 account_activity_ledger (按日计数的配额台账) 互补: 前者管去重与 outcome, 后者管配额压顶。
--
-- 口径: 与 cycle_measurements / employee_accounts / opportunity_claims 一致,
-- 不单独上 FORCE RLS, 用 agency_id 列显式 scope, 避免后台控制器缺租户上下文时 fail-closed。

CREATE TABLE IF NOT EXISTS action_ledger (
    id                UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    agency_id         UUID NOT NULL,
    employee_id       UUID REFERENCES digital_employees(id) ON DELETE CASCADE,
    platform          TEXT NOT NULL,
    account_id        TEXT NOT NULL,
    playbook          TEXT NOT NULL,              -- 产生该动作的 playbook
    action            TEXT NOT NULL,              -- follow / comment / reply / post / read ...
    target_handle     TEXT,                       -- 去重键: 被关注者/被回复者 handle
    target_ref        TEXT,                       -- 帖子/评论 id 等引用
    device_task_id    UUID,                       -- 执行该动作的设备任务
    done_at           TIMESTAMPTZ NOT NULL DEFAULT now(),
    outcome_state     TEXT NOT NULL DEFAULT 'pending',  -- pending / pending_followback / followed_back / no_followback / checked_no_signal / failed
    outcome_checked_at TIMESTAMPTZ,
    outcome_detail    JSONB NOT NULL DEFAULT '{}'::jsonb,
    day_bucket        DATE NOT NULL DEFAULT CURRENT_DATE
);
-- 跨 playbook/跨来源去重: 同一账号对同一 target 的同一动作只做一次
CREATE UNIQUE INDEX IF NOT EXISTS idx_action_ledger_dedup
    ON action_ledger (platform, account_id, action, target_handle)
    WHERE target_handle IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_action_ledger_pending
    ON action_ledger (outcome_state, done_at)
    WHERE outcome_state LIKE 'pending%';
CREATE INDEX IF NOT EXISTS idx_action_ledger_employee ON action_ledger (employee_id, done_at DESC);
CREATE INDEX IF NOT EXISTS idx_action_ledger_agency ON action_ledger (agency_id, done_at DESC);

-- playbook 库: 通用集 (scope='generic') + 平台特有集 (scope='channel:<platform>')
CREATE TABLE IF NOT EXISTS playbooks (
    playbook_id     TEXT PRIMARY KEY,
    scope           TEXT NOT NULL,                -- 'generic' | 'channel:x' | ...
    goal            TEXT NOT NULL,                -- gain_followers | engagement | reach | maintain
    success_metric  TEXT NOT NULL,                -- followback_rate | reply_rate | completion_rate ...
    recipe          JSONB NOT NULL,               -- {discover, per_item:{dedup_by, composite[], record}, outcome_check?}
    caps            JSONB NOT NULL DEFAULT '{}'::jsonb,  -- 覆盖账号级 health_guardrails 的额外限制
    enabled         BOOLEAN NOT NULL DEFAULT true,
    description     TEXT NOT NULL DEFAULT '',
    updated_at      TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO playbooks (playbook_id, scope, goal, success_metric, recipe, caps, description) VALUES
('read_metrics', 'generic', 'maintain', 'completion_rate',
 '{"discover":{"kind":"self"},"per_item":{"dedup_by":"self","composite":["read_followers"],"record":{"state":"done"}},"note":"读本账号粉丝/互动指标, 喂 account_metric_samples 时间序列"}'::jsonb,
 '{"max_per_tick":1}'::jsonb,
 '读粉丝/互动指标 (喂测量)'),
('community_reply', 'generic', 'engagement', 'reply_rate',
 '{"discover":{"kind":"read_mentions"},"per_item":{"dedup_by":"author_handle|post_id","composite":["reply"],"record":{"state":"pending_outcome"}},"outcome_check":{"after_hours":24,"measure":"replied_back"},"note":"回自己帖下的评论/提及; 实际派发由 interaction_loop 承担, 此 playbook 负责 ledger 记账与 outcome"}'::jsonb,
 '{"max_per_tick":5}'::jsonb,
 '回评论/提及 (维护)'),
('follow_niche', 'generic', 'gain_followers', 'followback_rate',
 '{"discover":{"kind":"intel_accounts","source":"intelligence_entities where entity_type in (social_account, creator) and industry_tags intersect focus"},
  "per_item":{"dedup_by":"author_handle","composite":["follow"],"record":{"state":"pending_followback"}},
  "outcome_check":{"after_hours":48,"measure":"followed_back"}}'::jsonb,
 '{"max_per_tick":10}'::jsonb,
 '关注领域相关账号'),
('publish', 'generic', 'reach', 'completion_rate',
 '{"discover":{"kind":"factory"},"per_item":{"dedup_by":"package_id","composite":["post"],"record":{"state":"pending_outcome"}},"outcome_check":{"after_hours":6,"measure":"engagement"},"note":"内容工厂产出 → 发布; 与员工 cycle 的 Execute 步互补, 由控制器按配额决定是否加塞发布"}'::jsonb,
 '{"max_per_tick":3}'::jsonb,
 '发布内容'),
('x.mutual_follow_threads', 'channel:x', 'gain_followers', 'followback_rate',
 '{"discover":{"kind":"search","keywords":["#互关","#followback","#gaintrain","互关","follow train"]},
  "per_item":{"dedup_by":"author_handle","composite":["comment","follow"],"record":{"state":"pending_followback"}},
  "outcome_check":{"after_hours":48,"measure":"followed_back","on_fail":"optional unfollow to keep ratio"}}'::jsonb,
 '{"max_per_tick":8}'::jsonb,
 'X 互关帖: 评论+关注发帖作者 (comment 原语待 x.comment 适配器落地后自动补齐)')
ON CONFLICT (playbook_id) DO UPDATE SET recipe=EXCLUDED.recipe, caps=EXCLUDED.caps, description=EXCLUDED.description, updated_at=now();
