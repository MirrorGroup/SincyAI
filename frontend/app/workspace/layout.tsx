"use client";

// 用户工作台 (Tenant Workspace) — 租户视角: 业务增长 + 数字员工
// 与平台管理后台 (根路径 Console) 分离: 精简 6 个板块, 隐藏技术细节。

import Link from "next/link";
import { usePathname, useRouter } from "next/navigation";
import { useEffect, useState } from "react";
import { getToken, api } from "@/lib/api";

const NAV = [
  { href: "/workspace", label: "🎛️ 指挥台" },
  { href: "/workspace/employees", label: "🧑‍🚀 数字员工" },
  { href: "/workspace/studio", label: "🏭 内容工厂" },
  { href: "/workspace/intel", label: "📡 专属情报站" },
  { href: "/workspace/playbooks", label: "🎮 增长打法库" },
  { href: "/workspace/resources", label: "📱 账号与资源" },
];

export default function WorkspaceLayout({ children }: { children: React.ReactNode }) {
  const path = usePathname();
  const router = useRouter();
  const [me, setMe] = useState<{ name: string; plan: string; role: string; platform_admin?: boolean } | null>(null);

  useEffect(() => {
    if (!getToken()) {
      router.replace("/login");
      return;
    }
    api.me().then(setMe).catch(() => {});
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">
          <div className="logo">S</div>
          <div>
            <div className="brand-name">Sincy 工作台</div>
            <div className="sub">{me ? `${me.name} · ${me.plan}` : "…"}</div>
          </div>
        </div>
        <nav>
          {NAV.map((n) => (
            <Link key={n.href} href={n.href} className={path === n.href ? "active" : ""}>
              {n.label}
            </Link>
          ))}
        </nav>
        <div className="sidebar-foot">
          {me?.platform_admin && <Link href="/" className="sub">⚙️ 平台管理后台 →</Link>}
          <button
            className="btn sm"
            onClick={() => {
              localStorage.removeItem("sincy_token");
              router.replace("/login");
            }}
          >
            退出登录
          </button>
        </div>
      </aside>
      <main className="main">{children}</main>
    </div>
  );
}
