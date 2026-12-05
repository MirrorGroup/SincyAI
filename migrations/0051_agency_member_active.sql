-- 0051: agency_members 增加停用开关 (租户管理员可停用成员, 不删除保留审计)
ALTER TABLE agency_members ADD COLUMN IF NOT EXISTS active boolean NOT NULL DEFAULT true;
