"use client";

// 🎛️ 指挥台 — 租户视角的核心指标 + 待办 + 快捷入口。
// 原则: 只展示业务结果 (发布/审批/员工), 不暴露平台底层 (信源/实体/管线)。

import Link from "next/link";
import { useEffect, useState } from "react";
import { api } from "@/lib/api";
import { Loading, Err, Badge, Spark } from "@/components/ui";

interface Dash {
  employees: { total: number; running: number };
  pendingApprovals: number;
  packagesToday: number;
  devicesOnline: number;
  devicesTotal: number;
  err: string | null;
}

export default function WorkspaceHome() {
  const [d, setD] = useState<Dash | null>(null);
  const [posts, setPosts] = useState<number[]>([]);

  useEffect(() => {
    (async () => {
      try {
        const [emps, pkgs, devices] = await Promise.all([
          api.listEmployees(),
          api.listPackages(),
          api.listDevices(),
        ]);
        const now = new Date();
        const todayPkgs = (pkgs.items || []).filter((p) => {
          const c = p.created_at ? new Date(p.created_at) : null;
          return c && now.getTime() - c.getTime() < 24 * 3600 * 1000;
        });
        setD({
          employees: {
            total: (emps.items || []).length,
            running: (emps.items || []).filter((e) => e.status === "running" || e.status === "active").length,
          },
          pendingApprovals: (pkgs.items || []).filter((p) => p.approval_status === "pending").length,
          packagesToday: todayPkgs.length,
          devicesOnline: (devices.items || []).filter((x) => (x.state || "").toLowerCase().includes("online")).length,
          devicesTotal: (devices.items || []).length,
          err: null,
        });
      } catch (e) {
        setD({
          employees: { total: 0, running: 0 },
          pendingApprovals: 0,
          packagesToday: 0,
          devicesOnline: 0,
          devicesTotal: 0,
          err: String(e),
        });
      }
    })();
  }, []);

  return (
    <div>
      <h1>🎛️ 指挥台</h1>
      <p className="sub">你的数字员工与内容增长总览</p>

      {d === null ? (
        <Loading />
      ) : (
        <>
          {d.err && <Err e={d.err} />}
          <div className="cards">
            <div className="card">
              <div className="big">{d.employees.running}<span className="dim">/{d.employees.total}</span></div>
              <div className="sub">运行中的数字员工</div>
              <Link href="/workspace/employees" className="lnk">管理员工 →</Link>
            </div>
            <div className="card">
              <div className="big">{d.pendingApprovals > 0 ? d.pendingApprovals : "✓"}</div>
              <div className="sub">待你审批的内容</div>
              {d.pendingApprovals > 0 && <Link href="/workspace/studio" className="lnk hot">去审批 →</Link>}
            </div>
            <div className="card">
              <div className="big">{d.packagesToday}</div>
              <div className="sub">近 24h 产出的内容</div>
              <Link href="/workspace/studio" className="lnk">查看内容 →</Link>
            </div>
            <div className="card">
              <div className="big">{d.devicesOnline}<span className="dim">/{d.devicesTotal}</span></div>
              <div className="sub">在线执行设备</div>
              <Link href="/workspace/resources" className="lnk">账号与资源 →</Link>
            </div>
          </div>

          <div className="panel mt">
            <h3>今日建议动作</h3>
            <ul className="todo">
              <li>
                {d.pendingApprovals > 0
                  ? <>有 <b>{d.pendingApprovals}</b> 条内容等待审批 <Link href="/workspace/studio" className="lnk">立即处理 →</Link></>
                  : <>没有待审批内容，数字员工正常运转中 <Badge kind="ok">良好</Badge></>}
              </li>
              <li>
                到 📡 <Link href="/workspace/intel" className="lnk">专属情报站</Link> 看看今天领域里有什么热点可以追
              </li>
              <li>
                数字员工跑了一段时间了？去 🎮 <Link href="/workspace/playbooks" className="lnk">增长打法库</Link> 换个打法试试
              </li>
            </ul>
          </div>

          <div className="panel mt">
            <h3>粉丝增长趋势</h3>
            <Spark points={posts} />
            <p className="sub">接入粉丝读数后这里会展示按天的涨粉曲线 (当前为占位)</p>
          </div>
        </>
      )}
    </div>
  );
}
