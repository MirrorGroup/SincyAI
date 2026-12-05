"use client";

// 🏭 内容工厂与审批 — 按内容生命周期 Tab: 待我审批 / 全部内容 / 已发布。
// 待审支持逐条或批量通过。

import { useEffect, useState } from "react";
import { api, type PackageItem } from "@/lib/api";
import { Loading, Err, Badge } from "@/components/ui";

type Tab = "pending" | "all" | "approved";

export default function WorkspaceStudio() {
  const [tab, setTab] = useState<Tab>("pending");
  const [items, setItems] = useState<PackageItem[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);

  async function load() {
    try {
      const r = await api.listPackages();
      setItems(r.items || []);
    } catch (e) { setErr(String(e)); }
  }
  useEffect(() => { load(); }, []);

  const pending = (items || []).filter((p) => p.approval_status === "pending");
  const approved = (items || []).filter((p) => p.approval_status === "approved");
  const shown = tab === "pending" ? pending : tab === "approved" ? approved : (items || []);

  async function approve(id: string) {
    setBusy(true);
    try {
      await api.approvePackage(id);
      await load();
    } catch (e) { setErr(String(e)); }
    setBusy(false);
  }

  async function approveAll() {
    setBusy(true);
    try {
      for (const id of picked) await api.approvePackage(id);
      setPicked(new Set());
      await load();
    } catch (e) { setErr(String(e)); }
    setBusy(false);
  }

  return (
    <div>
      <h1>🏭 内容工厂与审批</h1>
      <p className="sub">数字员工产出的内容在这里等你放行</p>

      {err && <Err e={err} />}

      <div className="tabs">
        <button className={`tab ${tab === "pending" ? "on" : ""}`} onClick={() => setTab("pending")}>
          待我审批 {pending.length > 0 && <span className="pill">{pending.length}</span>}
        </button>
        <button className={`tab ${tab === "all" ? "on" : ""}`} onClick={() => setTab("all")}>全部内容</button>
        <button className={`tab ${tab === "approved" ? "on" : ""}`} onClick={() => setTab("approved")}>已放行</button>
      </div>

      {tab === "pending" && pending.length > 1 && (
        <div className="panel mt" style={{ display: "flex", gap: 8, alignItems: "center" }}>
          <span className="sub">已选 {picked.size} 条</span>
          <button className="btn sm" onClick={() => setPicked(new Set(pending.map((p) => p.id)))}>全选</button>
          <button className="btn sm" disabled={picked.size === 0 || busy} onClick={approveAll}>批量通过</button>
        </div>
      )}

      {items === null ? <Loading /> : (
        <div className="panel mt">
          <table>
            <thead>
              <tr>
                {tab === "pending" && <th style={{ width: 30 }}></th>}
                <th>内容</th><th>平台</th><th>类型</th><th>时间</th><th>状态</th><th></th>
              </tr>
            </thead>
            <tbody>
              {shown.length === 0 && <tr><td colSpan={7} className="sub">暂无内容</td></tr>}
              {shown.slice(0, 50).map((p) => (
                <tr key={p.id}>
                  {tab === "pending" && (
                    <td>
                      <input
                        type="checkbox"
                        checked={picked.has(p.id)}
                        onChange={(e) => {
                          const n = new Set(picked);
                          if (e.target.checked) n.add(p.id); else n.delete(p.id);
                          setPicked(n);
                        }}
                      />
                    </td>
                  )}
                  <td style={{ maxWidth: 480, whiteSpace: "pre-wrap" }}>{p.text_preview || p.text_content?.slice(0, 120)}</td>
                  <td>{p.platform}</td>
                  <td>{p.action}</td>
                  <td className="sub">{p.created_at?.slice(0, 16).replace("T", " ")}</td>
                  <td><Badge kind={p.approval_status === "approved" ? "ok" : p.approval_status === "pending" ? "pend" : "warn"}>{p.approval_status}</Badge></td>
                  <td>
                    {p.approval_status === "pending" && (
                      <button className="btn sm" disabled={busy} onClick={() => approve(p.id)}>通过</button>
                    )}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </div>
  );
}
