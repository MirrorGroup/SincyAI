"use client";

// 📡 专属情报站 — 只展示与你领域相关的机会/信号, 隐藏平台底层管线。
// 每条机会可一键「派发给数字员工」变成内容工厂 Brief。

import { useEffect, useState } from "react";
import { api, type OpportunityItem } from "@/lib/api";
import { Loading, Err, Badge } from "@/components/ui";

export default function WorkspaceIntel() {
  const [ops, setOps] = useState<OpportunityItem[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [sent, setSent] = useState<Set<string>>(new Set());

  useEffect(() => {
    api
      .listOpportunities(20)
      .then((r: { items: OpportunityItem[] }) => setOps(r.items || []))
      .catch((e: unknown) => setErr(String(e)));
  }, []);

  async function dispatch(op: OpportunityItem) {
    setBusy(op.id);
    try {
      const brands = await api.listBrands();
      const brand = (brands.items || [])[0];
      if (!brand) throw new Error("请先在资源中心创建一个品牌/账号");
      await api.createFactoryBrief({
        trigger: "opportunity_driven",
        brand_id: brand.id,
        opportunity_id: op.id,
        topic: op.topic,
        platforms: ["x"],
        goal: "把这条领域机会变成自然口吻的社媒内容",
      });
      setSent((s) => new Set(s).add(op.id));
    } catch (e) { setErr(String(e)); }
    setBusy(null);
  }

  return (
    <div>
      <h1>📡 专属情报站</h1>
      <p className="sub">你所在领域正在发生什么 — 追热点、补选题缺口</p>

      {err && <Err e={err} />}
      {ops === null ? <Loading /> : (
        <div className="panel mt">
          {ops.length === 0 && <p className="sub">暂无领域机会 — 系统会持续从你的内容支柱里挖掘</p>}
          {ops.map((op) => (
            <div key={op.id} className="row-item" style={{ borderBottom: "1px solid var(--line)", padding: "12px 0" }}>
              <div style={{ display: "flex", justifyContent: "space-between", gap: 12 }}>
                <div>
                  <b>{op.topic}</b>
                  <span style={{ marginLeft: 8 }}><Badge kind={op.status === "new" ? "run" : "pend"}>{op.status}</Badge></span>
                  <div className="sub">机会分 {op.score?.slice(0, 4)} · {op.created_at?.slice(0, 10)}</div>
                  {op.evidence?.length > 0 && <div className="sub">证据: {op.evidence[0].slice(0, 90)}</div>}
                </div>
                <div style={{ minWidth: 130, textAlign: "right" }}>
                  {sent.has(op.id) ? (
                    <Badge kind="ok">已派发 ✓</Badge>
                  ) : (
                    <button className="btn sm" disabled={busy === op.id} onClick={() => dispatch(op)}>
                      派发给数字员工 →
                    </button>
                  )}
                </div>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
