"use client";

// 📱 账号与资源中心 — 三块: 执行设备 / 团队与成员 / 套餐与配额。
// 多租户核心: 邀请成员 + 角色分配 (owner/manager/member)。

import { useEffect, useState } from "react";
import { api, type DeviceItem, type MemberItem } from "@/lib/api";
import { Loading, Err, Badge } from "@/components/ui";

export default function WorkspaceResources() {
  const [devices, setDevices] = useState<DeviceItem[] | null>(null);
  const [members, setMembers] = useState<MemberItem[] | null>(null);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [invEmail, setInvEmail] = useState("");
  const [invPass, setInvPass] = useState("");
  const [invRole, setInvRole] = useState("member");

  async function load() {
    try {
      const [d, m] = await Promise.all([api.listDevices(), api.listMembers()]);
      setDevices(d.items || []);
      setMembers(m.items || []);
    } catch (e) { setErr(String(e)); }
  }
  useEffect(() => { load(); }, []);

  async function invite() {
    if (!invEmail.trim() || invPass.length < 8) {
      setErr("邮箱必填, 密码至少 8 位 (这是给成员的初始密码)");
      return;
    }
    setBusy(true);
    try {
      await api.createMember({ email: invEmail.trim(), password: invPass, role: invRole });
      setInvEmail(""); setInvPass("");
      await load();
    } catch (e) { setErr(String(e)); }
    setBusy(false);
  }

  async function setMember(m: MemberItem, patch: { role?: string; active?: boolean }) {
    setBusy(true);
    try {
      await api.updateMember(m.id, patch);
      await load();
    } catch (e) { setErr(String(e)); }
    setBusy(false);
  }

  return (
    <div>
      <h1>📱 账号与资源中心</h1>
      <p className="sub">执行设备、团队成员、套餐配额都在这里管理</p>

      {err && <Err e={err} />}

      <div className="panel mt">
        <h3>执行设备</h3>
        {devices === null ? <Loading /> : (
          <table>
            <thead><tr><th>设备</th><th>平台</th><th>状态</th></tr></thead>
            <tbody>
              {devices.length === 0 && <tr><td colSpan={3} className="sub">暂无设备 — 插上手机并运行本地网关后会自动出现</td></tr>}
              {devices.map((d) => (
                <tr key={d.id}>
                  <td><b>{d.name || d.id.slice(0, 8)}</b></td>
                  <td>{d.platform}</td>
                  <td>
                    {(d.state || "").toLowerCase().includes("online")
                      ? <Badge kind="ok">在线</Badge>
                      : (d.state || "").toLowerCase().includes("executing")
                        ? <Badge kind="run">执行中</Badge>
                        : <Badge kind="bad">离线 / 需重新验证</Badge>}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      <div className="panel mt">
        <h3>团队与成员</h3>
        <div className="form-row" style={{ marginBottom: 10 }}>
          <input placeholder="成员邮箱" value={invEmail} onChange={(e) => setInvEmail(e.target.value)} />
          <input placeholder="初始密码 (≥8位)" type="password" value={invPass} onChange={(e) => setInvPass(e.target.value)} />
          <select value={invRole} onChange={(e) => setInvRole(e.target.value)}>
            <option value="member">成员 (只能创建草稿)</option>
            <option value="manager">主管 (可审批)</option>
            <option value="owner">管理员</option>
          </select>
          <button className="btn" disabled={busy} onClick={invite}>邀请成员</button>
        </div>
        {members === null ? <Loading /> : (
          <table>
            <thead><tr><th>成员</th><th>角色</th><th>状态</th><th>加入时间</th><th></th></tr></thead>
            <tbody>
              {members.map((m) => (
                <tr key={m.id}>
                  <td>{m.email}</td>
                  <td>
                    <select value={m.role} disabled={busy} onChange={(e) => setMember(m, { role: e.target.value })}>
                      <option value="owner">管理员</option>
                      <option value="manager">主管</option>
                      <option value="member">成员</option>
                    </select>
                  </td>
                  <td>{m.active ? <Badge kind="ok">正常</Badge> : <Badge kind="bad">已停用</Badge>}</td>
                  <td className="sub">{m.created_at?.slice(0, 10)}</td>
                  <td>
                    <button className="btn sm" disabled={busy} onClick={() => setMember(m, { active: !m.active })}>
                      {m.active ? "停用" : "恢复"}
                    </button>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        )}
      </div>

      <div className="panel mt">
        <h3>套餐与配额</h3>
        <p className="sub">当前套餐: free — 数字员工上限、发布次数、AI 算力消耗的计量与充值入口 (计费接入后开放)</p>
      </div>
    </div>
  );
}
