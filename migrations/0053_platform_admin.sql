-- 0053: 平台管理员标志 — 控制台(平台管理后台)与租户工作台的权限隔离。
-- 仅内部运维账号置 true; 租户 owner/manager/member 一律 false。
ALTER TABLE agency_members ADD COLUMN IF NOT EXISTS platform_admin boolean NOT NULL DEFAULT false;
