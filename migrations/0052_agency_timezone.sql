-- 0052: 机构时区设置 (租户在设置页自选, 调度/活跃时段/每日计数均按该时区)
ALTER TABLE agencies ADD COLUMN IF NOT EXISTS timezone text NOT NULL DEFAULT 'Asia/Shanghai';
