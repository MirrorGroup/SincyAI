# -*- coding: utf-8 -*-
"""X 日运营编排器 (发帖 / 互关获客 / 留言回复 三条工作流, 带节奏控制与持久化)。

运行:  先 `source scripts/xops.env` (gitignored, 模板见 xops.env.example) 或设下方
SINCY_* 环境变量, 再 PYTHONIOENCODING=utf-8 python3 scripts/x_ops_loop.py
连接与凭据一律走环境变量, 禁止写进脚本:
  SINCY_DB_URL            postgres://user:pass@127.0.0.1:15432/sincy_prod (经网关隧道)
  SINCY_ADMIN_EMAIL / SINCY_ADMIN_PASSWORD   控制台登录账号
  SINCY_API_BASE          http://127.0.0.1:18081/api/v1
  SINCY_PSQL              psql 可执行文件路径
  SINCY_ADB_SERIAL        adb 设备序列号 (可选, 默认空=单设备)
  SINCY_AGENCY_ID / SINCY_BRAND_ID / SINCY_DEVICE_ID / SINCY_EMPLOYEE_ID / SINCY_X_ACCOUNT
环境变量可调:
  POSTS_PER_DAY=25          每日发帖目标 (20-30)
  ACTIVE_START=8 ACTIVE_END=23   活跃时段 (中国时区小时)
  FOLLOW_GOAL=300           累计互关目标
  FOLLOW_DAILY_CAP=75       每日关注上限 (保守节奏, 远低于平台 400/日硬限)
  FOLLOW_GAP_MIN=360 FOLLOW_GAP_MAX=840   关注间隔随机范围 (秒)
  MENTION_GAP_MIN=5400 MENTION_GAP_MAX=9000  留言巡检间隔随机范围 (秒)
  REPLY_COOLDOWN_H=12       同一用户 12 小时内只回复一次

状态全部落在 Postgres (多租户口径与现有表一致):
  account_activity_ledger  每日计数 (post/follow)
  action_ledger            去重 + 冷却 (follow / reply_mention 按 target_handle)
  ops_campaign_state       运行态 (已用内容包、各循环上次执行时间)
  social_mentions          提及/留言 (replied, replied_at)
设备动作全部走 device_tasks + 签名适配器 (x.publish_post v11 / x.follow_profile v3 /
x.mutual_reply v19 / x.reply_mention v1 / x.read_mentions v1), 与云端执行路由一致。
"""
import json, os, random, re, subprocess, sys, time, urllib.request, uuid
from datetime import datetime, timedelta, timezone
from zoneinfo import ZoneInfo

ENV = dict(os.environ)
ENV["MSYS_NO_PATHCONV"] = "1"
ENV["PYTHONIOENCODING"] = "utf-8"

def _need(name, default=""):
    v = os.environ.get(name, default)
    if not v:
        sys.exit(f"missing env {name} — see scripts/xops.env.example")
    return v


DB = _need("SINCY_DB_URL")                                   # 经网关隧道到 VPS
PSQL = [_need("SINCY_PSQL", "psql"), DB]
ADB = [_need("SINCY_ADB", "adb")] + (["-s", os.environ["SINCY_ADB_SERIAL"]] if os.environ.get("SINCY_ADB_SERIAL") else [])
BASE = _need("SINCY_API_BASE")
ADMIN_EMAIL = _need("SINCY_ADMIN_EMAIL")
ADMIN_PASSWORD = _need("SINCY_ADMIN_PASSWORD")

AGENCY = _need("SINCY_AGENCY_ID")
BRAND = _need("SINCY_BRAND_ID")                               # account_id 口径沿用 brand uuid
DEVICE = _need("SINCY_DEVICE_ID")
EMP = _need("SINCY_EMPLOYEE_ID")
ACCOUNT = _need("SINCY_X_ACCOUNT")

POSTS_PER_DAY = int(os.environ.get("POSTS_PER_DAY", "25"))
ACTIVE_START = int(os.environ.get("ACTIVE_START", "8"))
ACTIVE_END = int(os.environ.get("ACTIVE_END", "23"))
FOLLOW_GOAL = int(os.environ.get("FOLLOW_GOAL", "300"))
FOLLOW_DAILY_CAP = int(os.environ.get("FOLLOW_DAILY_CAP", "75"))
FOLLOW_GAP = (int(os.environ.get("FOLLOW_GAP_MIN", "360")), int(os.environ.get("FOLLOW_GAP_MAX", "840")))
# 人类突发式节奏: 一波连续关注 BURST_MIN..BURST_MAX 个, 波内间隔 30-120s, 波间休息 8-25 分钟(刷帖子)
BURST_MIN = int(os.environ.get("BURST_MIN", "2"))
BURST_MAX = int(os.environ.get("BURST_MAX", "5"))
BURST_REST = (int(os.environ.get("BURST_REST_MIN", "8")), int(os.environ.get("BURST_REST_MAX", "25")))
MENTION_GAP = (int(os.environ.get("MENTION_GAP_MIN", "5400")), int(os.environ.get("MENTION_GAP_MAX", "9000")))
REPLY_COOLDOWN_H = int(os.environ.get("REPLY_COOLDOWN_H", "12"))
# 回帖策略 (VPN 营销): 种子期搜索 VPN 回满 VPN_SEED_COUNT 帖后转时间线模式 (主回 VPN 相关帖)
VPN_SEED_COUNT = int(os.environ.get("VPN_SEED_COUNT", "15"))
VPN_QUERY = os.environ.get("VPN_QUERY", "VPN")
# 回帖活跃时段 8:00-24:00 (本地=中国时区); 节奏完全随机: 工作窗 15-60min / 休息 5-30min / 波内 45-150s
REPLY_HOURS = (int(os.environ.get("REPLY_START", "8")), int(os.environ.get("REPLY_END", "24")))
REPLY_WORK = (int(os.environ.get("REPLY_WORK_MIN", "15")), int(os.environ.get("REPLY_WORK_MAX", "60")))
REPLY_REST = (int(os.environ.get("REPLY_REST_MIN", "5")), int(os.environ.get("REPLY_REST_MAX", "30")))
REPLY_GAP = (int(os.environ.get("REPLY_GAP_MIN", "45")), int(os.environ.get("REPLY_GAP_MAX", "150")))
VPN_RE = re.compile(r"(vpn|加速器?|梯子|翻墙|科学上网|节点|机场|分流|网速|延迟|丢包|解锁|流媒体|奈飞|netflix|youtube|油管|外网|代理|proxy|chatgpt|claude)", re.I)

QUERIES = ["%23%E4%BA%92%E5%85%B3", "%23%E4%BA%92%E7%B2%89", "%23%E4%BA%92fo",
           "%23%E4%BA%A4%E5%8F%8B", "%23%E6%96%B0%E4%BA%BA%E6%B1%82%E5%85%B3%E6%AC%A2",
           "%23%E8%93%9DV%E4%BA%92%E5%85%B3"]

ADAPTERS = {"publish": ("publish_post", 15), "follow": ("follow_profile", 4),
            "reply": ("mutual_reply", 21), "reply_mention": ("reply_mention", 2),
            "read_mentions": ("read_mentions", 6)}


AGENCY_TZ = os.environ.get("SINCY_TIMEZONE") or ""  # env 可固定覆盖; 否则启动时从 /agencies/me 拉取
_TZ_OBJ = None


def agency_tz():
    """机构时区 (IANA): SaaS 租户在设置页自选。env SINCY_TIMEZONE > /agencies/me > 兜底。"""
    global AGENCY_TZ
    if not AGENCY_TZ:
        try:
            AGENCY_TZ = api("/agencies/me").get("timezone") or "Asia/Shanghai"
        except Exception:
            AGENCY_TZ = "Asia/Shanghai"
        log(f"agency timezone = {AGENCY_TZ}")
    return AGENCY_TZ


def cn_now():
    """机构时区当前时间 (naive)。所有活跃时段/节奏调度统一用它,
    不依赖本机时区 — 本机在 UTC+1, 曾导致 8:00-24:00 窗口整体错位。"""
    global _TZ_OBJ
    if _TZ_OBJ is None:
        try:
            _TZ_OBJ = ZoneInfo(agency_tz())
        except Exception:
            _TZ_OBJ = ZoneInfo("Asia/Shanghai")
    return datetime.now(_TZ_OBJ).replace(tzinfo=None)


def log(msg):
    print(f"{cn_now():%H:%M:%S} {msg}", flush=True)


_QFILE = f"D:/tmp/xops_q_{os.getpid()}.sql"  # 按 PID 隔离, 防多实例并发时查询串台


def psql(sql):
    """psql 走文件 stdin (中文/引号安全), 返回 stdout 文本。"""
    with open(_QFILE, "w", encoding="utf-8") as f:
        f.write("SET client_encoding TO 'UTF8';\n" + sql)
    with open(_QFILE, "rb") as fin:
        out = subprocess.run([PSQL[0], "-v", "ON_ERROR_STOP=1", PSQL[1]], stdin=fin, capture_output=True, env=ENV)
    if out.returncode != 0:
        raise RuntimeError(out.stderr.decode("utf-8", "replace")[:400])
    return out.stdout.decode("utf-8", "replace")


def q1(sql):
    """单值查询 (tuples-only)。"""
    with open(_QFILE, "w", encoding="utf-8") as f:
        f.write("SET client_encoding TO 'UTF8';\n" + sql)
    with open(_QFILE, "rb") as fin:
        out = subprocess.run([PSQL[0], "-t", "-A", PSQL[1]], stdin=fin, capture_output=True, env=ENV)
    if out.returncode != 0:
        raise RuntimeError(out.stderr.decode("utf-8", "replace")[:400])
    lines = [l.strip() for l in out.stdout.decode("utf-8", "replace").splitlines()
             if l.strip() and l.strip() != "SET"]
    return lines[0] if lines else ""


def token():
    try:
        req = urllib.request.Request(BASE + "/auth/login", data=json.dumps(
            {"email": ADMIN_EMAIL, "password": ADMIN_PASSWORD}).encode(),
            headers={"Content-Type": "application/json"})
        tok = json.loads(urllib.request.urlopen(req, timeout=10).read())["token"]
        open("D:/tmp/bearer.txt", "w").write(tok)
        return tok
    except Exception as e:
        log(f"login failed: {e}")
        return open("D:/tmp/bearer.txt").read().strip()


def api(path, body=None, retry=True):
    tok = open("D:/tmp/bearer.txt").read().strip()
    req = urllib.request.Request(BASE + path,
                                 data=json.dumps(body).encode() if body is not None else None,
                                 headers={"Content-Type": "application/json", "Authorization": "Bearer " + tok})
    try:
        return json.loads(urllib.request.urlopen(req, timeout=30).read())
    except urllib.error.HTTPError as e:
        if e.code == 401 and retry:
            token()
            return api(path, body, retry=False)
        raise


def adb(*args):
    return subprocess.run(ADB + ["shell"] + list(args), capture_output=True, env=ENV)


def dispatch(action, ver, package_id, ctx, idem):
    tid, rid = str(uuid.uuid4()), str(uuid.uuid4())
    ctx = dict(ctx)
    ctx.update({"action": action, "platform": "x", "account_id": BRAND, "employee_id": EMP})
    cj = json.dumps(ctx, ensure_ascii=False).replace("'", "''")
    pkg = f"'{package_id}'" if package_id else "NULL"
    psql(f"""INSERT INTO execution_routes (id, agency_id, task_id, platform, action, selected_route, capability_status, priority, decided_at)
VALUES ('{rid}','{AGENCY}','{tid}','x','{action}','device','verified',50,now());
INSERT INTO device_tasks (id, agency_id, brand_id, idempotency_key, state, route_id, package_id, package_version, adapter_version, context, assigned_device_id)
VALUES ('{tid}','{AGENCY}','{BRAND}','{idem}','QUEUED','{rid}',{pkg},1,{ver},'{cj}','{DEVICE}');""")
    return tid


def poll(tid, timeout=180):
    t0 = time.time()
    while time.time() - t0 < timeout:
        out = psql(f"SELECT state FROM device_tasks WHERE id='{tid}';")
        m = re.search(r"\b(COMPLETED|FAILED|FAILED_FINAL|WAITING_USER|VERIFICATIONPENDING|CANCELLED|EXECUTING|QUEUED|RECEIVED)\b", out)
        if m and m.group(1) not in ("EXECUTING", "QUEUED", "RECEIVED"):
            return m.group(1)
        time.sleep(4)
    return "TIMEOUT"


def task_captured(tid):
    out = psql(f"SELECT detail->>'captured' FROM task_events WHERE task_id='{tid}' AND event='task.result';")
    m = re.search(r"\{.*\}", out, re.S)
    return json.loads(m.group(0)) if m else {}


def bump_ledger(action):
    psql(f"""INSERT INTO account_activity_ledger (agency_id, employee_id, platform, account_id, date, action, count)
VALUES ('{AGENCY}','{EMP}','x','{BRAND}',(now() AT TIME ZONE '{agency_tz()}')::date,'{action}',1)
ON CONFLICT (platform, account_id, date, action) DO UPDATE SET count = account_activity_ledger.count + 1;""")


def today_count(action):
    return int(q1(f"SELECT count FROM account_activity_ledger WHERE platform='x' AND account_id='{BRAND}' AND date=(now() AT TIME ZONE '{agency_tz()}')::date AND action='{action}';") or 0)


def ledger_has(action, handle):
    return q1(f"SELECT 1 FROM action_ledger WHERE platform='x' AND account_id='{BRAND}' AND action='{action}' AND target_handle='{handle}' LIMIT 1;") == "1"


def ledger_add(action, handle, task_id, ref=None):
    ref = f"'{ref}'" if ref else "NULL"
    psql(f"""INSERT INTO action_ledger (agency_id, employee_id, platform, account_id, playbook, action, target_handle, target_ref, device_task_id, done_at, day_bucket)
VALUES ('{AGENCY}','{EMP}','x','{BRAND}','x_ops','{action}','{handle}',{ref},'{task_id}',now(),(now() AT TIME ZONE '{agency_tz()}')::date)
ON CONFLICT (platform, account_id, action, target_handle) WHERE target_handle IS NOT NULL DO NOTHING;""")


def recent_reply_to(handle, hours):
    return q1(f"SELECT 1 FROM action_ledger WHERE platform='x' AND account_id='{BRAND}' AND action='reply_mention' AND target_handle='{handle}' AND done_at > now() - interval '{hours} hours' LIMIT 1;") == "1"


def campaign_state():
    out = psql(f"SELECT value::text FROM ops_campaign_state WHERE agency_id='{AGENCY}' AND key='x_ops';")
    m = re.search(r"\{.*\}", out, re.S)
    return json.loads(m.group(0)) if m else {}


def save_campaign_state(st):
    v = json.dumps(st, ensure_ascii=False).replace("'", "''")
    psql(f"""INSERT INTO ops_campaign_state (agency_id, key, value, updated_at)
VALUES ('{AGENCY}','x_ops','{v}',now())
ON CONFLICT (agency_id, key) DO UPDATE SET value=EXCLUDED.value, updated_at=now();""")


def wait_fg_twitter(timeout=30):
    """以 a11y 服务视角为准 (logcat SincyA11y snapshot 的 fg=), 与设备端看到的一致。"""
    t0 = time.time()
    while time.time() - t0 < timeout:
        out = subprocess.run(ADB + ["logcat", "-d", "-s", "SincyA11y"], capture_output=True, env=ENV)
        lines = [l for l in out.stdout.decode("utf-8", "replace").splitlines() if "snapshot windows" in l]
        if lines and "fg=com.twitter.android" in lines[-1]:
            return True
        out2 = subprocess.run(ADB + ["shell", "dumpsys", "window"], capture_output=True, env=ENV)
        line = [l for l in out2.stdout.decode("utf-8", "replace").splitlines() if "mCurrentFocus" in l]
        if not (line and "com.twitter.android" in line[0]):
            adb("am", "start", "-a", "android.intent.action.VIEW", "-d", "https://x.com/home",
                "-p", "com.twitter.android")
        time.sleep(2)
    return False


def open_url(url):
    adb("am", "start", "-a", "android.intent.action.VIEW", "-d", url, "-p", "com.twitter.android")


def dump_posts():
    adb("uiautomator", "dump", "/data/local/tmp/ui.xml")
    subprocess.run(ADB + ["pull", "/data/local/tmp/ui.xml", "D:/tmp/xops_ui.xml"], capture_output=True, env=ENV)
    t = open("D:/tmp/xops_ui.xml", encoding="utf-8", errors="replace").read()
    nodes = re.findall(r"<node[^>]*/?>", t)
    posts, cur = [], None
    skip = ("回复", "转帖", "喜欢", "展示量", "书签", "分享", "发帖选项", "热门", "最新", "用户", "媒体", "列表", "返回", "搜索")
    for n in nodes:
        rid = re.search(r'resource-id="([^"]*)"', n)
        rid = rid.group(1) if rid else ""
        txt = re.search(r'text="([^"]*)"', n)
        desc = re.search(r'content-desc="([^"]*)"', n)
        b = re.search(r'bounds="([^"]*)"', n)
        v = (txt.group(1) if txt else "") or (desc.group(1) if desc else "")
        if rid.endswith("timeline_post"):
            if cur:
                posts.append(cur)
            cur = {"handle": "", "cands": [], "reply_btn": ""}
        elif cur is not None and v:
            if v.startswith("@"):
                cur["handle"] = v
            elif v == "回复" and b:
                cur["reply_btn"] = b.group(1)  # action 行回复按钮: 点它直接开编辑器
            elif len(v) > 20 and "Grok" not in v and v not in skip:
                cur["cands"].append((len(v), v, b.group(1) if b else ""))
    if cur:
        posts.append(cur)
    out = []
    for p in posts:
        if not p["cands"] or not p["handle"]:
            continue
        p["cands"].sort(reverse=True)
        # 优先用 action 行「回复」按钮中心 — 点它直接弹出回复编辑器, 不依赖正文坐标
        m = re.match(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]", p["reply_btn"]) if p.get("reply_btn") else None
        if m:
            l, tp, r, bo = map(int, m.groups())
            pt = {"x": (l + r) // 2, "y": (tp + bo) // 2}
        else:
            m = re.match(r"\[(\d+),(\d+)\]\[(\d+),(\d+)\]", p["cands"][0][2])
            if not m:
                continue
            l, tp, r, bo = map(int, m.groups())
            pt = {"x": min(l + 80, r - 20), "y": (tp + bo) // 2}
        if not (200 < pt["y"] < 2100):  # 手势区以下不点
            continue
        out.append({"handle": p["handle"], "text": p["cands"][0][1][:300], "point": pt})
    return out


# ---------------- 三条工作流 ----------------

def x_len(text):
    """X 计权长度: CJK/全角/emoji 每字计 2, 其余计 1。280 权重 ≈ 140 汉字。"""
    w = 0
    for c in text:
        o = ord(c)
        if (0x1100 <= o <= 0x11FF or 0x2329 <= o <= 0x232A or 0x2E80 <= o <= 0x303E
                or 0x3041 <= o <= 0x33FF or 0x3400 <= o <= 0x4DBF or 0x4E00 <= o <= 0x9FFF
                or 0xA000 <= o <= 0xA4CF or 0xAC00 <= o <= 0xD7A3 or 0xF900 <= o <= 0xFAFF
                or 0xFE30 <= o <= 0xFE6F or 0xFF00 <= o <= 0xFF60 or 0xFFE0 <= o <= 0xFFE6
                or o >= 0x1F300):
            w += 2
        else:
            w += 1
    return w


def split_thread(text, limit=270):
    """把超 X 计权限额的内容按句子拆成串贴各段 (每段 <= limit 计权)。中文 140 字左右即超限。"""
    if x_len(text) <= limit:
        return [text]
    parts, cur = [], ""
    for seg in re.split(r"(?<=[。！？…\n])", text):
        if x_len(cur) + x_len(seg) > limit and cur:
            parts.append(cur.strip())
            cur = seg
        else:
            cur += seg
    if cur.strip():
        parts.append(cur.strip())
    return parts


def human_dwell(text, where):
    """模拟人类阅读停留: 停留时长与内容长度成正比 (中文休闲阅读约 3-4 字/秒), 加随机抖动。
    纯 sleep 不滚动——滚动会让已抓取的 post_point 坐标失效。时长分布本身就是反检测信号。"""
    n = len(text or "")
    secs = min(30.0, max(4.0, n / 3.5)) * random.uniform(0.7, 1.6)
    if random.random() < 0.25:  # 偶尔发呆走神
        secs += random.uniform(2, 10)
    log(f"dwell[{where}]: reading {n} chars ~{secs:.0f}s")
    time.sleep(secs)


def browse_home_first():
    """先回首页随便刷一会儿再干正事, 像真人打开 app 的习惯动作。"""
    open_url("https://x.com/home")
    time.sleep(random.uniform(5, 12))
    wait_fg_twitter(timeout=20)
    if random.random() < 0.7:
        tid = dispatch("scroll_any", 1, None, {"adapter": "x.scroll_any"}, f"ops-browse-{uuid.uuid4().hex[:8]}")
        poll(tid, timeout=60)
        time.sleep(random.uniform(3, 8))


def phase_post(st):
    """发帖: 每日 POSTS_PER_DAY 条, 在活跃时段内均匀摊开 + 随机抖动。"""
    now = cn_now()
    if not (ACTIVE_START <= now.hour < ACTIVE_END):
        return
    done = today_count("publish_post")
    if done >= POSTS_PER_DAY:
        return
    last = st.get("last_post_at")
    if last:
        remaining_posts = POSTS_PER_DAY - done
        day_start = now.replace(hour=ACTIVE_START, minute=0, second=0)
        day_end = now.replace(hour=ACTIVE_END, minute=0, second=0)
        window_left = max(600, int((day_end - now).total_seconds()))
        base_gap = window_left // max(1, remaining_posts)
        gap = int(base_gap * random.uniform(0.75, 1.25))
        if (now - datetime.fromisoformat(last)).total_seconds() < gap:
            return
    # 选一个未用过的 approved 工厂内容包; 测试/验证类内容一律跳过 (防封号)
    bad = re.compile(r"(测试|test|E2E|验证|验签|agent|sincy|发帖链路|publish test|我是AI|作为AI|AI机器人|我是机器人|AI助手|作为一个AI)", re.I)
    used = set(st.get("used_packages", []))
    with open(_QFILE, "w", encoding="utf-8") as f:
        f.write("SET client_encoding TO 'UTF8';\nSELECT id::text, text_content FROM publishing_packages\n"
                "WHERE platform='x' AND action='publish_post' AND approval_status='approved' ORDER BY created_at ASC;")
    with open(_QFILE, "rb") as fin:
        rows = subprocess.run([PSQL[0], "-t", "-A", "-F", "\t", PSQL[1]], stdin=fin, capture_output=True, env=ENV).stdout.decode("utf-8", "replace")
    cand = []
    for l in rows.splitlines():
        parts = l.split("\t")
        if len(parts) < 2 or parts[0] in ("SET", "") or parts[0] in used:
            continue
        if bad.search(parts[1]):
            continue
        cand.append(parts[0])
    if not cand:
        # 内容池见底: 用品牌口吻现生成一篇真实内容 (随机主题 + 排除已发内容防重复)
        log("post: approved pool empty/filtered, generating fresh content")
        topics = ["看剧卡顿终于解决了", "公共WiFi有多危险", "远程办公网络稳定心得", "游戏加速体验",
                  "出差旅行网络翻车经历", "网速慢到怀疑人生的瞬间", "隐私保护小习惯", "机场测速对比",
                  "在外面连陌生网络的一天", "打游戏延迟高被队友骂"]
        recent = st.get("recent_post_texts", [])
        prompt = ("你是X账号@%s (Mandy)，mirrorspeed.com 和 airlane.cloud 两家网络加速服务的销售代表，"
                  "说话像真人、口语化、有情绪，以用户视角分享真实体验和观点，自然地体现产品价值，软性种草不硬广。"
                  "150-400 字，讲完整的小故事或经验，不要用任何#话题标签。本次话题: %s。"
                  "禁止出现 测试/test/验证/agent 等字样；绝对不要说自己是AI/机器人/助手，不要提及任何自动化/系统身份；不要写得和以下已发内容雷同: %s。只输出正文。"
                  % (ACCOUNT, random.choice(topics), "；".join(recent[-5:])))
        r = api("/ai/generate", {"prompt": prompt, "max_tokens": 260,
                                 "save_as_package": {"brand_id": BRAND, "platform": "x", "action": "publish_post"}})
        pid = r.get("package_id")
        if not pid or bad.search(r.get("text", "")):
            log("post: generated content rejected by filter, skip this round")
            return
        psql(f"UPDATE publishing_packages SET approval_status='approved' WHERE id='{pid}';")
        log(f"post: generated fresh package {pid[:8]} text={r.get('text','')[:40]}")
    else:
        pid = cand[0]
    # 失败过的包 2 小时内不再选 (避免同一包反复打失败)
    failed = {k: v for k, v in st.get("failed_packages", {}).items()
              if datetime.fromisoformat(v) > now - timedelta(hours=2)}
    if pid in failed:
        log(f"post: package {pid[:8]} recently failed, generating fresh content instead")
        pid = None
    if not pid:
        log("post: generating fresh content")
        prompt = ("你是X账号@%s (Mandy)，mirrorspeed.com 和 airlane.cloud 两家网络加速服务的销售代表，"
                  "说话像真人、口语化、有情绪，以用户视角分享真实体验和观点，自然地体现产品价值，软性种草不硬广。"
                  "150-400 字，讲完整的小故事或经验，不要用任何#话题标签。本次话题: %s。"
                  "禁止出现 测试/test/验证/agent 等字样；绝对不要说自己是AI/机器人/助手，不要提及任何自动化/系统身份；不要写得和以下已发内容雷同: %s。只输出正文。"
                  % (ACCOUNT, random.choice(["看剧卡顿终于解决了", "公共WiFi有多危险", "远程办公网络稳定心得", "游戏加速体验",
                                             "出差旅行网络翻车经历", "网速慢到怀疑人生的瞬间", "隐私保护小习惯", "机场测速对比",
                                             "在外面连陌生网络的一天", "打游戏延迟高被队友骂"]),
                     "；".join(st.get("recent_post_texts", [])[-5:])))
        r = api("/ai/generate", {"prompt": prompt, "max_tokens": 260,
                                 "save_as_package": {"brand_id": BRAND, "platform": "x", "action": "publish_post"}})
        pid = r.get("package_id")
        if not pid or bad.search(r.get("text", "")):
            log("post: generated content rejected, skip this round")
            return
        psql(f"UPDATE publishing_packages SET approval_status='approved' WHERE id='{pid}';")
        log(f"post: generated fresh package {pid[:8]} text={r.get('text','')[:40]}")
    action, ver = ADAPTERS["publish"]
    # X 对 CJK/全角/emoji 双倍计权 (280 权重 ≈ 140 汉字): 超重内容必须先发首段,
    # 全文直发会让"发帖"按钮禁用, tap 白点 — v15 之前所有发帖失败的根因。
    full = q1(f"SELECT text_content FROM publishing_packages WHERE id='{pid}';") or ""
    parts = split_thread(full)
    if len(parts) > 1:
        psql(f"UPDATE publishing_packages SET text_content='{parts[0].replace(chr(39), chr(39)*2)}' WHERE id='{pid}';")
        log(f"post: {x_len(full)} weighted chars -> thread of {len(parts)} parts, first={parts[0][:30]}")
    s = "FAILED"
    for attempt in range(2):  # 清晨 a11y 可能还没就绪, 重试一次
        open_url("https://x.com/home")
        time.sleep(6)
        wait_fg_twitter()
        time.sleep(2)
        tid = dispatch(action, ver, pid, {"adapter": f"x.{action}"}, f"ops-post-{pid}-{uuid.uuid4().hex[:8]}")
        s = poll(tid)
        log(f"post package {pid[:8]} task (try {attempt+1}) -> {s}")
        if s in ("COMPLETED", "VERIFICATIONPENDING"):
            break
        time.sleep(10)
    if s in ("COMPLETED", "VERIFICATIONPENDING"):
        bump_ledger("publish_post")
        ledger_add("publish_post", None, tid, ref=pid) if False else None
        st.setdefault("used_packages", []).append(pid)
        st["last_post_at"] = now.isoformat()
        txt = q1(f"SELECT left(text_content,120) FROM publishing_packages WHERE id='{pid}';")
        st.setdefault("recent_post_texts", []).append(txt)
        st["recent_post_texts"] = st["recent_post_texts"][-8:]
        save_campaign_state(st)
        # 超 X 计权限额的内容已拆段: 在自己刚发的帖子下逐段自回复 = 串贴
        for i, part in enumerate(parts[1:], start=2):
            time.sleep(random.uniform(15, 30))  # 等首帖传播, 也像真人在打字
            open_url("https://x.com/" + ACCOUNT)
            time.sleep(6)
            wait_fg_twitter(timeout=20)
            mine = [x for x in dump_posts() if x["handle"] == "@" + ACCOUNT]
            if not mine:
                log(f"thread: cannot locate own post on profile, abort rest parts ({len(parts)-i+1} left)")
                break
            pp = mine[0]["point"]  # 自己最新帖的回复按钮
            psql("INSERT INTO publishing_packages (id, agency_id, brand_id, platform, account_id, action, text_content, approval_status, version) "
                 f"VALUES (gen_random_uuid(), '{AGENCY}', '{BRAND}', 'x', '{BRAND}', 'publish_post', "
                 "'{0}', 'approved', 1);".format(part.replace("'", "''")))
            cpid = q1(f"SELECT id::text FROM publishing_packages WHERE text_content='{part.replace(chr(39), chr(39)*2)}' AND action='publish_post' ORDER BY created_at DESC LIMIT 1;")
            action2, ver2 = ADAPTERS["reply"]
            tid2 = dispatch(action2, ver2, cpid, {"adapter": "x.mutual_reply",
                                                  "post_point": json.dumps(pp), "target_handle": "@" + ACCOUNT},
                            f"ops-thread-{i}-{uuid.uuid4().hex[:8]}")
            s2 = poll(tid2)
            log(f"thread part {i}/{len(parts)+1} -> {s2} text={part[:30]}")
            if s2 == "WAITING_USER":
                st["paused_until"] = (cn_now() + timedelta(minutes=20)).isoformat()
                save_campaign_state(st)
                break
            if s2 in ("COMPLETED", "VERIFICATIONPENDING"):
                bump_ledger("publish_post")
            else:
                break
    else:
        st.setdefault("failed_packages", {})[pid] = now.isoformat()
        save_campaign_state(st)


def phase_follow(st):
    """互关(人类突发式): 累计 FOLLOW_GOAL, 每日上限 FOLLOW_DAILY_CAP。
    一波连续关注 BURST_MIN..BURST_MAX 个 (波内间隔 30-120s), 波间休息 8-25 分钟再下一波,
    不机械定时。休息间隙由 browse_home_first 模拟刷帖子。"""
    total = int(q1(f"SELECT count(*) FROM action_ledger WHERE platform='x' AND account_id='{BRAND}' AND action='follow';") or 0)
    today = today_count("follow")
    if total >= FOLLOW_GOAL or today >= FOLLOW_DAILY_CAP:
        return
    now = cn_now()
    bpu = st.get("burst_pause_until")
    if bpu and datetime.fromisoformat(bpu) > now:
        return  # 波间休息中: 像真人一样刷帖子去了
    burst_left = int(st.get("burst_left", 0))
    if burst_left <= 0:
        burst_left = random.randint(BURST_MIN, BURST_MAX)
        st["burst_left"] = burst_left
        log(f"follow: new burst of {burst_left}")
    q = QUERIES[st.get("qidx", 0) % len(QUERIES)]
    browse_home_first()  # 先刷会儿首页, 再进搜索, 更像真人
    open_url("https://x.com/search?q=" + q)  # 不用 f=live: live 流会在顶部插新帖导致坐标漂移
    time.sleep(8)
    wait_fg_twitter()
    # 滚一屏让帖子落在屏幕中部可点击区 (顶/底边缘的帖子点击易落到动作行)
    tid = dispatch("scroll_any", 1, None, {"adapter": "x.scroll_any"}, f"ops-scroll-{uuid.uuid4().hex[:8]}")
    poll(tid, timeout=90)
    time.sleep(2)
    posts = dump_posts()
    random.shuffle(posts)
    did = 0
    for p in posts:
        if did >= burst_left or today_count("follow") >= FOLLOW_DAILY_CAP:
            break
        h = p["handle"]
        if h == "@" + ACCOUNT or ledger_has("follow", h):
            continue
        # 每个候选人都先回到搜索页 (上一轮回复完停在详情页), 再抓新坐标防漂移
        open_url("https://x.com/search?q=" + q)
        time.sleep(6)
        wait_fg_twitter(timeout=20)
        human_dwell(p["text"], f"mutual:{h}")  # 回复前先"读一会儿"这条帖子
        fresh = {x["handle"]: x for x in dump_posts()}
        if h in fresh:
            p = fresh[h]
        else:
            continue  # 目标帖已不在当前页, 跳过换下一个
        # 进其主页, 先"看一会儿"主页再关注 (关注按钮在锚点上, 停留不影响坐标)
        # (回帖已独立成 VPN 营销回帖阶段, 不再回互关帖)
        open_url("https://x.com/" + h.lstrip("@"))
        time.sleep(6)
        wait_fg_twitter()
        human_dwell("profile " + h, f"profile:{h}")
        time.sleep(2)
        action, ver = ADAPTERS["follow"]
        tid = dispatch(action, ver, None, {"adapter": "x.follow_profile", "target_handle": h},
                       f"ops-follow-{h}-{uuid.uuid4().hex[:8]}")
        s = poll(tid)
        log(f"follow {h} task -> {s}")
        if s in ("COMPLETED", "VERIFICATIONPENDING"):
            bump_ledger("follow")
            bump_ledger("reply_comment")
            ledger_add("follow", h, tid)
            st["last_follow_at"] = cn_now().isoformat()
            did += 1
            save_campaign_state(st)
            if did < burst_left and today_count("follow") < FOLLOW_DAILY_CAP:
                time.sleep(random.uniform(30, 120))  # 波内继续下一个
                continue
            break
        if s == "WAITING_USER":
            log(f"follow {h} hit challenge -> WAITING_USER, pause 20min")
            st["paused_until"] = (cn_now() + timedelta(minutes=20)).isoformat()
            save_campaign_state(st)
            return
    st["qidx"] = (st.get("qidx", 0) + 1) % len(QUERIES)
    st["burst_left"] = burst_left - did
    if st["burst_left"] <= 0:
        rest = random.uniform(*BURST_REST)
        st["burst_left"] = 0
        st["burst_pause_until"] = (cn_now() + timedelta(minutes=rest)).isoformat()
        log(f"follow: burst done ({did} followed), rest {rest:.0f}min")
    save_campaign_state(st)
    log(f"follow: round done did={did} scraped={len(posts)} query #{st['qidx']}")


def reply_window_ok(st):
    """拟人回帖节奏: 工作窗口内可回, 窗口结束随机休息, 再开新窗口; 时长全随机不固定模式。
    活跃时段 REPLY_HOURS (本地=中国时区 8:00-24:00) 之外不回。"""
    h = cn_now().hour
    if not (REPLY_HOURS[0] <= h < REPLY_HOURS[1]):
        return False
    now = cn_now()
    rest = st.get("reply_rest_until")
    if rest and datetime.fromisoformat(rest) > now:
        return False
    work = st.get("reply_work_until")
    if work:
        if datetime.fromisoformat(work) > now:
            return True  # 工作窗口内
        # 窗口刚结束 -> 进入随机休息
        st["reply_rest_until"] = (now + timedelta(minutes=random.uniform(*REPLY_REST))).isoformat()
        st["reply_work_until"] = None
        save_campaign_state(st)
        log(f"reply: work window done, rest until {st['reply_rest_until'][11:16]}")
        return False
    st["reply_work_until"] = (now + timedelta(minutes=random.uniform(*REPLY_WORK))).isoformat()
    save_campaign_state(st)
    log(f"reply: new work window until {st['reply_work_until'][11:16]}")
    return True


# 回帖话术风格配比 (~30/30/30/10): 防所有回复都带品牌词被识别为营销号
REPLY_STYLES = [
    ("brand", 30, "话题相关时自然提一句自己在用 MirrorSpeed(免费、无限流量、节点多, 用户看广告就能一直免费用)或 Airlane(按规则分流的客户端)"),
    ("profile", 30, "不要出现任何产品/品牌名, 只用'可以戳我主页了解'这类话术引导对方看你主页"),
    ("ours", 30, "话题相关时用'我们家的XXX'这种说法推荐产品(如'可以试试我们家的MirrorSpeed'或'我们家的Airlane'), 像朋友安利"),
    ("free", 10, "自由发挥: 可以纯科普不推产品, 或换个新角度分享经验, 话术自己定"),
]


def pick_reply_style():
    r = random.uniform(0, sum(w for _, w, _ in REPLY_STYLES))
    acc = 0
    for name, w, _ in REPLY_STYLES:
        acc += w
        if r <= acc:
            return name, next(d for n, _, d in REPLY_STYLES if n == name)
    name, _, desc = REPLY_STYLES[-1]
    return name, desc


def gen_reply(post_text, recent):
    """营销回帖生成: 科普/经验口吻回应帖子里的网络问题, 按加权随机选话术风格
    (30%带MirrorSpeed品牌词 / 30%引导看主页 / 30%我们家的XXX / 10%自由发挥)。
    不主动发链接、不重复近期回复、口语化防AI味。"""
    style, directive = pick_reply_style()
    prompt = ("你是X账号@%s (Mandy), 一个懂点网络的普通网友, 兼职给 MirrorSpeed 和 Airlane 做推广。"
              "看到这条帖子: 「%s」。写一条20-80字中文回复: 以科普或亲身经验的方式回应帖子里提到的网络问题"
              "(打不开、卡顿、延迟高、流媒体看不了、连不上外网之类), 像真网友分享自己踩坑经验。"
              "话术要求: %s。除非对方明确要链接否则不发任何网址。不要#话题标签, 口语化带点小情绪, 别有机器人腔。"
              "不要和以下最近的回复雷同: %s。只输出正文。"
              % (ACCOUNT, post_text[:220], directive, "；".join(recent[-6:])))
    r = api("/ai/generate", {"prompt": prompt, "max_tokens": 200,
                             "save_as_package": {"brand_id": BRAND, "platform": "x", "action": "reply_comment"}})
    return r.get("package_id"), r.get("text", ""), style


def phase_vpn_reply(st):
    """回帖主战场: 种子期搜索关键词 VPN 回满 VPN_SEED_COUNT 帖, 之后转时间线模式
    (优先回 VPN/网络相关帖, 偶尔回普通帖更像真人)。节奏由 reply_window_ok 全随机控制。"""
    if not reply_window_ok(st):
        return
    seeded = int(st.get("vpn_seed_replies", 0))
    search_mode = seeded < VPN_SEED_COUNT
    if search_mode:
        open_url("https://x.com/search?q=" + VPN_QUERY + "&src=typed_query")
        time.sleep(8)
        wait_fg_twitter()
        tid = dispatch("scroll_any", 1, None, {"adapter": "x.scroll_any"}, f"ops-vpn-scroll-{uuid.uuid4().hex[:8]}")
        poll(tid, timeout=90)
        time.sleep(2)
        posts = dump_posts()
        random.shuffle(posts)
        page = "https://x.com/search?q=" + VPN_QUERY + "&src=typed_query"
        quota = min(VPN_SEED_COUNT - seeded, random.randint(1, 3))
    else:
        browse_home_first()
        for _ in range(random.randint(1, 2)):
            tid = dispatch("scroll_any", 1, None, {"adapter": "x.scroll_any"}, f"ops-tl-scroll-{uuid.uuid4().hex[:8]}")
            poll(tid, timeout=90)
            time.sleep(random.uniform(3, 8))
        posts = dump_posts()
        vpn_posts = [p for p in posts if VPN_RE.search(p["text"])]
        others = [p for p in posts if not VPN_RE.search(p["text"])]
        random.shuffle(vpn_posts)
        random.shuffle(others)
        posts = vpn_posts + others[:1]  # 主回 VPN 相关, 搭一条普通帖不像机器人
        page = "https://x.com/home"
        quota = random.randint(1, 2)
    did = 0
    for p in posts:
        if did >= quota:
            break
        h = p["handle"]
        if h == "@" + ACCOUNT or ledger_has("reply_comment", h) or recent_reply_to(h, 24):
            continue
        # 回到列表页 (上次回复完停在详情页) 再抓新坐标防漂移
        open_url(page)
        time.sleep(6)
        wait_fg_twitter(timeout=20)
        human_dwell(p["text"], f"reply:{h}")
        fresh = {x["handle"]: x for x in dump_posts()}
        if h in fresh:
            p = fresh[h]
        else:
            continue  # 目标帖已滚出屏幕, 换下一个
        pid, text, style = gen_reply(p["text"], st.get("recent_reply_texts", []))
        if not pid:
            continue
        log(f"reply[{('search' if search_mode else 'tl')}/{style}] to {h} pkg={pid} text={text[:40]}")
        action, ver = ADAPTERS["reply"]
        tid = dispatch(action, ver, pid, {"adapter": "x.mutual_reply",
                                          "post_point": json.dumps(p["point"]), "target_handle": h},
                       f"ops-reply-{h}-{uuid.uuid4().hex[:8]}")
        s = poll(tid)
        log(f"reply {h} task -> {s}")
        if s in ("COMPLETED", "VERIFICATIONPENDING"):
            ledger_add("reply_comment", h, tid)
            bump_ledger("reply_comment")
            if search_mode:
                st["vpn_seed_replies"] = seeded + did + 1
            st.setdefault("recent_reply_texts", []).append(text[:120])
            st["recent_reply_texts"] = st["recent_reply_texts"][-10:]
            save_campaign_state(st)
            did += 1
            time.sleep(random.uniform(*REPLY_GAP))  # 波内间隔, 不机械
        elif s == "WAITING_USER":
            log(f"reply {h} hit challenge -> pause 20min")
            st["paused_until"] = (cn_now() + timedelta(minutes=20)).isoformat()
            save_campaign_state(st)
            return
    if search_mode and seeded + did >= VPN_SEED_COUNT:
        st["vpn_seed_replies"] = VPN_SEED_COUNT
        save_campaign_state(st)
        log(f"reply: {VPN_SEED_COUNT} seed replies done, switching to timeline mode")
    log(f"reply: round done replied={did} mode={'search' if search_mode else 'tl'} scraped={len(posts)}")


def phase_mentions(st):
    """留言巡检: read_mentions 抓取 -> 入 social_mentions -> 12h 内同一用户只回一次。"""
    if not (REPLY_HOURS[0] <= cn_now().hour < REPLY_HOURS[1]):
        return
    last = st.get("last_mentions_at")
    if last and (cn_now() - datetime.fromisoformat(last)).total_seconds() < random.uniform(*MENTION_GAP):
        return
    # 抓通知页 (uiautomator 直抓, 不走 a11y 快照, 避开 MIUI 滞后问题)
    open_url("https://x.com/notifications")
    time.sleep(9)
    wait_fg_twitter()
    time.sleep(2)
    # 先滚两屏, 把"回复了你"的通知滚进可视区再抓 (只抓顶部会漏)
    for _ in range(2):
        tid = dispatch("scroll_any", 1, None, {"adapter": "x.scroll_any"}, f"ops-scroll-{uuid.uuid4().hex[:8]}")
        poll(tid, timeout=90)
        time.sleep(2)
    mentions = dump_posts()
    if not mentions:  # 页面未加载好, 再等一次
        time.sleep(6)
        mentions = dump_posts()
    st["last_mentions_at"] = cn_now().isoformat()
    save_campaign_state(st)
    log(f"mentions scraped: {len(mentions)} posts")
    for m in mentions[:10]:
        handle, text, point = m["handle"], m["text"], m["point"]
        if handle == "@" + ACCOUNT or recent_reply_to(handle, REPLY_COOLDOWN_H):
            continue
        human_dwell(text, f"mention:{handle}")  # 回复前先"读"对方说的内容
        fresh = {x["handle"]: x for x in dump_posts()}  # 停留后坐标可能漂移, 按 handle 拿新坐标
        if handle in fresh:
            point = fresh[handle]["point"]
        try:
            psql(f"""INSERT INTO social_mentions (agency_id, employee_id, platform, account_id, author_handle, text, kind, observed_at)
VALUES ('{AGENCY}','{EMP}','x','{BRAND}','{handle}','{text[:180].replace(chr(39), chr(39)*2)}','mention',now())
ON CONFLICT DO NOTHING;""")
        except RuntimeError:
            pass
        pid, rtext, rstyle = gen_reply(text, st.get("recent_reply_texts", []))
        log(f"mention from {handle}: reply[{rstyle}] pkg={pid} text={rtext[:40]}")
        # 在搜索页点开该帖, 走已验证的 v19 回复链路
        action, ver = ADAPTERS["reply"]
        tid = dispatch(action, ver, pid, {"adapter": "x.mutual_reply",
                                          "post_point": json.dumps(point), "target_handle": handle},
                       f"ops-mention-reply-{handle}-{uuid.uuid4().hex[:8]}")
        s = poll(tid)
        log(f"reply_mention {handle} task -> {s}")
        if s in ("COMPLETED", "VERIFICATIONPENDING"):
            ledger_add("reply_mention", handle, tid)
            psql(f"""UPDATE social_mentions SET replied=true, replied_at=now(), task_id='{tid}'
WHERE platform='x' AND account_id='{BRAND}' AND author_handle='{handle}' AND replied=false;""")
            bump_ledger("reply_mention")
            st.setdefault("recent_reply_texts", []).append(rtext[:120])
            st["recent_reply_texts"] = st["recent_reply_texts"][-10:]
            save_campaign_state(st)
            time.sleep(random.uniform(20, 45))


def main():
    try:
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
        sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    except Exception:
        pass
    log(f"x_ops_loop start: posts/day={POSTS_PER_DAY} follow_goal={FOLLOW_GOAL} cap/day={FOLLOW_DAILY_CAP} cooldown={REPLY_COOLDOWN_H}h")
    while True:
        try:
            st = campaign_state()
            pu = st.get("paused_until")
            if pu and datetime.fromisoformat(pu).replace(tzinfo=None) > cn_now():
                time.sleep(60)
                continue
            phase_post(st)
            phase_follow(st)
            phase_vpn_reply(st)
            phase_mentions(st)
        except Exception as e:
            log(f"loop error: {e}")
        time.sleep(60)



if __name__ == "__main__":
    main()
