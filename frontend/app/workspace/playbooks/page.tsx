"use client";

// 🎮 增长打法库 — 可一键套用的涨粉策略模板, 附学习到的成功率。

import { useEffect, useState } from "react";
import { api, type Playbook } from "@/lib/api";
import { Loading, Err, Badge } from "@/components/ui";

export default function WorkspacePlaybooks() {
  const [pbs, setPbs] = useState<Playbook[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);

  const [empId, setEmpId] = useState<string>("");

  async function load() {
    try {
      const [r, emps] = await Promise.all([api.listPlaybooks(), api.listEmployees()]);
      setPbs(r.playbooks || []);
      if ((emps.items || []).length > 0) setEmpId(emps.items[0].id);
    } catch (e) { setErr(String(e)); }
  }
  useEffect(() => { load(); }, []);

  async function toggle(pb: Playbook) {
    setBusy(pb.playbook_id);
    try {
      await api.updatePlaybook(pb.playbook_id, { enabled: !pb.enabled });
      await load();
    } catch (e) { setErr(String(e)); }
    setBusy(null);
  }

  async function runNow(pb: Playbook) {
    setBusy(pb.playbook_id);
    try {
      if (!empId) { setErr("先到「数字员工」页创建一个员工"); setBusy(null); return; }
      await api.runPlaybook(pb.playbook_id, empId);
      await load();
    } catch (e) { setErr(String(e)); }
    setBusy(null);
  }

  return (
    <div>
      <h1>🎮 增长打法库</h1>
      <p className="sub">经过验证的涨粉打法 — 启用后数字员工自动按节奏执行</p>

      {err && <Err e={err} />}
      {pbs === null ? <Loading /> : (
        <div className="cards mt">
          {pbs.map((pb) => (
            <div key={pb.playbook_id} className="card" style={{ textAlign: "left" }}>
              <b>{pb.description || pb.playbook_id}</b>
              <div className="sub">{pb.goal}</div>
              <div style={{ margin: "8px 0" }}>
                {pb.enabled ? <Badge kind="ok">已启用</Badge> : <Badge kind="pend">未启用</Badge>}
                {pb.learned_success_rate != null && (
                  <Badge kind="run">学习成功率 {(pb.learned_success_rate * 100).toFixed(0)}%</Badge>
                )}
              </div>
              <div style={{ display: "flex", gap: 6 }}>
                <button className="btn sm" disabled={busy === pb.playbook_id} onClick={() => toggle(pb)}>
                  {pb.enabled ? "停用" : "启用"}
                </button>
                <button className="btn sm" disabled={busy === pb.playbook_id} onClick={() => runNow(pb)}>▶ 跑一轮</button>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
