"use client";

// 🧑‍🚀 数字员工 (租户视角) — 列表/状态/启停 + 创建。
// 产品化: 平台/模式/绑定账号, 隐藏技术细节 (config_version 等)。

import { useEffect, useState } from "react";
import { api, type EmployeeItem } from "@/lib/api";
import { Loading, Err, Badge } from "@/components/ui";

export default function WorkspaceEmployees() {
  const [items, setItems] = useState<EmployeeItem[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [showCreate, setShowCreate] = useState(false);
  const [name, setName] = useState("");
  const [role, setRole] = useState("content_creator");
  const [channel, setChannel] = useState("x");

  async function load() {
    try {
      const r = await api.listEmployees();
      setItems(r.items || []);
    } catch (e) {
      setErr(String(e));
    }
  }
  useEffect(() => { load(); }, []);

  async function toggle(e: EmployeeItem) {
    setBusy(e.id);
    try {
      const running = e.status === "running" || e.status === "active";
      await api.employeeAction(e.id, running ? "pause" : "start");
      await load();
    } catch (ex) { setErr(String(ex)); }
    setBusy(null);
  }

  async function create() {
    if (!name.trim()) return;
    try {
      await api.createEmployee({ name: name.trim(), role, channel, auto_publish: true });
      setName("");
      setShowCreate(false);
      await load();
    } catch (ex) { setErr(String(ex)); }
  }

  return (
    <div>
      <div style={{ display: "flex", justifyContent: "space-between", alignItems: "center" }}>
        <div>
          <h1>🧑‍🚀 数字员工</h1>
          <p className="sub">你的 AI 运营员工 — 24 小时自动观察、创作、发布、复盘</p>
        </div>
        <button className="btn" onClick={() => setShowCreate(!showCreate)}>＋ 雇佣新员工</button>
      </div>

      {err && <Err e={err} />}
      {showCreate && (
        <div className="panel mt">
          <h3>雇佣新数字员工</h3>
          <div className="form-row">
            <input placeholder="员工名字 (如: 小编阿珍)" value={name} onChange={(e) => setName(e.target.value)} />
            <select value={channel} onChange={(e) => setChannel(e.target.value)}>
              <option value="x">X (Twitter)</option>
              <option value="reddit">Reddit</option>
              <option value="youtube">YouTube</option>
            </select>
            <select value={role} onChange={(e) => setRole(e.target.value)}>
              <option value="content_creator">内容创作</option>
              <option value="growth_manager">增长运营</option>
              <option value="community_manager">社群维护</option>
            </select>
            <button className="btn" onClick={create}>创建</button>
          </div>
        </div>
      )}

      {items === null ? <Loading /> : (
        <div className="panel mt">
          <table>
            <thead>
              <tr><th>员工</th><th>定位</th><th>平台</th><th>状态</th><th>模式</th><th></th></tr>
            </thead>
            <tbody>
              {items.length === 0 && (
                <tr><td colSpan={6} className="sub">还没有数字员工 — 点右上角「雇佣新员工」开始</td></tr>
              )}
              {items.map((e) => (
                <tr key={e.id}>
                  <td><b>{e.name}</b></td>
                  <td>{e.role}</td>
                  <td>{e.channel}</td>
                  <td>
                    {e.status === "running" || e.status === "active"
                      ? <Badge kind="run">运行中</Badge>
                      : e.status === "paused"
                        ? <Badge kind="pend">已暂停</Badge>
                        : <Badge kind="warn">{e.status}</Badge>}
                  </td>
                  <td>{e.auto_publish ? "自动发布" : "进待审队列"}</td>
                  <td>
                    <button className="btn sm" disabled={busy === e.id} onClick={() => toggle(e)}>
                      {e.status === "running" || e.status === "active" ? "暂停" : "启动"}
                    </button>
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
