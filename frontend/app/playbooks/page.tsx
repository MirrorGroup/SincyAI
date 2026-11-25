"use client";

import { useEffect, useState } from "react";

import { api, getToken, type Playbook, type ActionRow, type ControllerStatus, type EmployeeItem } from "@/lib/api";

// Playbook 控制器视图 (operation-execution-framework.md §2/§6/§8):
// 控制器状态 + playbook 库 (启停/学习成功率/手动跑一轮) + 员工 action_ledger (去重 + outcome 回采)。

export default function PlaybooksPage() {
  const [pbs, setPbs] = useState<Playbook[]>([]);
  const [status, setStatus] = useState<ControllerStatus | null>(null);
  const [emps, setEmps] = useState<EmployeeItem[]>([]);
  const [selEmp, setSelEmp] = useState("");
  const [actions, setActions] = useState<ActionRow[]>([]);
  const [msg, setMsg] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function load() {
    if (!getToken()) return;
    try {
      const [p, s, e] = await Promise.all([api.listPlaybooks(), api.controllerStatus(), api.listEmployees()]);
      setPbs(p.playbooks);
      setStatus(s);
      setEmps(e.items);
      if (!selEmp && e.items.length > 0) setSelEmp(e.items[0].id);
      setError(null);
    } catch (err) {
      setError(String(err));
    }
  }

  async function loadActions(empId: string) {
    if (!empId) return;
    try {
      const r = await api.employeeActions(empId, 50);
      setActions(r.actions);
    } catch (err) {
      setError(String(err));
    }
  }

  useEffect(() => {
    load();
  }, []);

  useEffect(() => {
    loadActions(selEmp);
  }, [selEmp]);

  async function toggle(pb: Playbook) {
    try {
      await api.updatePlaybook(pb.playbook_id, { enabled: !pb.enabled });
      setMsg(`${pb.playbook_id} 已${pb.enabled ? "停用" : "启用"}`);
      await load();
    } catch (err) {
      setError(String(err));
    }
  }

  async function runNow(pb: Playbook) {
    if (!selEmp) {
      setError("先选一个员工");
      return;
    }
    try {
      const r = await api.runPlaybook(pb.playbook_id, selEmp);
      setMsg(`${pb.playbook_id} 本轮派发 ${r.dispatched ?? 0} 个动作${r.error ? ` (${r.error})` : ""}`);
      await load();
      await loadActions(selEmp);
    } catch (err) {
      setError(String(err));
    }
  }

  return (
    <div>
      <h1>🎮 运营打法 (Playbook 控制器)</h1>
      <p className="sub">
        目标/KPI 控制器每 30 分钟为每个 RUNNING 员工的绑定账号选一个 playbook 执行：健康止损 &gt; 合规 &gt; 配额 &gt;
        增长。side-effect 一律走签名适配器设备任务；action_ledger 按 (账号, 动作, 目标) 去重并延迟回采 outcome 喂学习排序。
      </p>

      {status && (
        <div className="panel" style={{ display: "flex", gap: 24 }}>
          <div><b>{status.enabled_playbooks}</b><div className="sub">启用 playbook</div></div>
          <div><b>{status.actions_today}</b><div className="sub">今日动作 (ledger)</div></div>
          <div><b>{status.pending_outcomes}</b><div className="sub">待回采 outcome</div></div>
        </div>
      )}

      <div className="panel">
        <h3>打法库</h3>
        {msg && <p className="sub">✅ {msg}</p>}
        {error && <p style={{ color: "var(--danger)" }}>{error}</p>}
        <div style={{ marginBottom: 8 }}>
          <label className="sub">手动跑一轮所属员工: </label>
          <select value={selEmp} onChange={(e) => setSelEmp(e.target.value)}>
            {emps.map((e) => (
              <option key={e.id} value={e.id}>{e.name} ({e.status})</option>
            ))}
          </select>
        </div>
        <table>
          <thead>
            <tr>
              <th>playbook</th><th>scope</th><th>目标</th><th>成功指标</th><th>学习成功率</th><th>每轮上限</th><th>状态</th><th></th>
            </tr>
          </thead>
          <tbody>
            {pbs.map((pb) => (
              <tr key={pb.playbook_id}>
                <td><b>{pb.playbook_id}</b><div className="sub">{pb.description}</div></td>
                <td>{pb.scope}</td>
                <td>{pb.goal}</td>
                <td>{pb.success_metric}</td>
                <td>{pb.learned_success_rate != null ? `${(pb.learned_success_rate * 100).toFixed(0)}%` : "—"}</td>
                <td>{String(pb.caps?.max_per_tick ?? "—")}</td>
                <td>{pb.enabled ? "启用" : "停用"}</td>
                <td>
                  <button className="btn sm" onClick={() => toggle(pb)}>{pb.enabled ? "停用" : "启用"}</button>
                  <button className="btn sm" style={{ marginLeft: 6 }} onClick={() => runNow(pb)}>▶ 跑一轮</button>
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>

      <div className="panel">
        <h3>员工动作台账 (action_ledger)</h3>
        <table>
          <thead>
            <tr><th>时间</th><th>playbook</th><th>动作</th><th>目标</th><th>outcome</th><th>详情</th></tr>
          </thead>
          <tbody>
            {actions.length === 0 && <tr><td colSpan={6} className="sub">暂无动作 — 控制器跑一轮或点「▶ 跑一轮」</td></tr>}
            {actions.map((a) => (
              <tr key={a.id}>
                <td className="sub">{a.done_at.slice(0, 16).replace("T", " ")}</td>
                <td>{a.playbook}</td>
                <td>{a.action}</td>
                <td>{a.target_handle ?? a.target_ref ?? "—"}</td>
                <td>{a.outcome_state}{a.outcome_checked_at ? "" : " ⏳"}</td>
                <td className="sub">{JSON.stringify(a.outcome_detail).slice(0, 80)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </div>
  );
}
