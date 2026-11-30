-- 0050: X 日运营活动状态 (发帖/互关/留言回复 三条工作流的编排与节奏控制)
-- account_activity_ledger 已有每日计数 (platform, account_id, date, action, count)
-- action_ledger 已有去重 (platform, account_id, action, target_handle 唯一)
-- 这里补: campaign 运行态 + social_mentions 回复时间戳

CREATE TABLE IF NOT EXISTS ops_campaign_state (
  agency_id   UUID NOT NULL,
  key         TEXT NOT NULL,          -- 'x_ops' 单行 jsonb 运行态
  value       JSONB NOT NULL DEFAULT '{}',
  updated_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
  PRIMARY KEY (agency_id, key)
);

ALTER TABLE social_mentions ADD COLUMN IF NOT EXISTS replied_at TIMESTAMPTZ;

CREATE INDEX IF NOT EXISTS idx_social_mentions_unreplied
  ON social_mentions (platform, account_id, replied, observed_at DESC);
