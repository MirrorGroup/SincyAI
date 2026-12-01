# X 平台 Action Registry (操作注册表)

来源: 真机实测 UI 地图 (docs/x-ui-map.md, 1080x2184, X 12.45.1-prod.01 zh)
+ 首页截图功能级操作树 (12 大模块)。坐标均为点击中心, 锚点优先用 resource-id。

## 设计原则

1. **三级风险**: low(浏览/搜索/刷新) / medium(点赞/关注/收藏/回复/转发) / high(发布/批量关注/私信/删除/屏蔽/举报/退出登录)。high 一律人工确认或审批门。
2. **每个 Action 必带**: action_id, page, element, 坐标/id, precondition, expected_result, verification, reversible, risk_level。
3. **幂等与可撤销**: 点赞/关注/收藏/转发必须支持"再点一次恢复"; 发布/私信不可撤销, 走审批门 (FR-024)。
4. **健康红线优先于配额**: X 官方上限 400 关注/天不是安全额度; 禁止脚本批量关注/互fo; 短时大量关注会触发反垃圾。配额由 KPI健康红线(D)压顶, 不能突破。
5. **challenge 一律 WAITING_USER**, 绝不自动过人机验证。

## 12 大模块 × Action 清单

### 01 Navigation (low)
| action_id | page | 入口 | 坐标/id | 状态 |
|---|---|---|---|---|
| nav.drawer | home | 左上头像 | (85,177), desc=显示导航栏 | UI已定位, adapter 待建 |
| nav.home | 任意 | 底栏主页 | (320,2156) | ✅ x.publish_post 路径已用 |
| nav.search | 任意 | 底栏探索 | (540,2156) | ✅ 搜索页已实测 |
| nav.grok | 任意 | 底栏Grok | (760,2156) | 待建 |
| nav.notifications | 任意 | 底栏通知 | (980,2156) | 待建 (x.read_mentions 类似) |
| nav.dm | 任意 | 底栏私信 | (私信 tab) | 待建 |
| nav.back | 详情/资料 | 顶栏返回 | (86,177) | ✅ interpreter BACK 兜底 |
| tab.foryou / tab.following | home | tabs y≈314 | (457/678,314) | 待建 |

### 02 Timeline (low)
scroll/下拉刷新/点帖子进详情 (卡片正文 (540,y_card)) — 详情入口 ✅ 已实测 (x.mutual_reply step1)

### 03 Post Interaction (medium, 可撤销)
帖子卡操作栏 x=223/408/593/777/914/1020:
| action_id | 功能 | 坐标 | adapter | 状态 |
|---|---|---|---|---|
| post.reply | 回复 | (223,·) / 详情内联栏 (540,2166)+(1022,2166) | x.mutual_reply v4 / x.reply_open_post v4 | ✅ 已实测成功 |
| post.repost | 转帖 | (408,·) | 待建 | ⬜ |
| post.like | 点赞(可撤销) | (593,·) | 待建 | ⬜ |
| post.views | 展示量 | (777,·) | 只读, 不做 | — |
| post.bookmark | 收藏(可撤销) | (914,·) | 待建 | ⬜ |
| post.share | 分享/复制链接 | (1020,·) | 待建 | ⬜ |
| post.more | ⋮ 菜单(静音/屏蔽/举报/复制链接/翻译) | 卡片右上 | 待建, high 风险项走人工 | ⬜ |
| post.grok_explain | Grok 解释 | 卡片内 desc=让 Grok 解释此帖子 | 待建 | ⬜ |

### 04 Post Publishing (high, 审批门)
| action_id | 功能 | 入口 | adapter | 状态 |
|---|---|---|---|---|
| post.create | 发帖 | FAB (964,2012) → ComposerRoot → (964,176) 发布 | x.publish_post v11 | ✅ 已实测成功 |
| post.reply_publish | 回复发布 | 详情内联 (1022,2166) | x.mutual_reply v4 | ✅ 已实测成功 |
| post.quote | 引用转帖 | 转帖菜单→Quote | 待建 | ⬜ |
| post.media / gif / poll / thread | 带媒体/投票/线程 | 编辑器工具栏 | 待建 | ⬜ |

### 05 Profile (medium)
| action_id | 功能 | 坐标 | adapter | 状态 |
|---|---|---|---|---|
| profile.follow | 关注(可撤销) | 资料页 (799,1121) / 详情页 (908,355) | x.follow_profile v1 | ✅ 已实测成功 |
| profile.dm | 私信 | 资料页 Message | 待建, high | ⬜ |
| profile.tabs | Posts/Replies/Media/Likes | y≈1128 | 待建 | ⬜ |
| profile.read_followers | 读粉丝数 | 资料页 | x.read_followers v1 | ✅ 骨架已接, 设备 read/capture 待 Kotlin 侧 |

### 06 Search (low)
搜索框 (556,176), tabs 最新/用户/媒体/列表 (y≈323), filter 运算符 (filter:images, since:, -广告 等) — ✅ 搜索页已实测 (#互关/#互关帖), 用户 tab 路径 x.follow v16 已有

### 07 Notification (low)
底栏通知 (980,2156) → 提及/回复/点赞/转发/新粉丝分类 — x.read_mentions v1 骨架已接

### 08 Direct Message (high)
底栏私信 → 会话列表/新建/发送/撤回 — ⬜ 待建, 全部人工确认

### 09 Spaces (low/medium)
首页顶部紫色房间条 → 加入/参与者/请求发言/分享/离开 — ⬜ 待建

### 10 Account Settings (high)
导航抽屉 → Settings and privacy / Premium / Lists / Bookmarks / 退出登录 — ⬜ 待建, 退出登录/删除类一律人工

### 11 Moderation (high, 人工确认)
帖子 ⋮ 菜单: 不感兴趣/不再推荐/静音/屏蔽/举报 — ⬜ 待建, 屏蔽举报一律 WAITING_USER

### 12 Creator/Business (low 查看, high 操作)
Premium/变现/广告 — ⬜ 只读查看

## 好友发现 (Friend Discovery) 流程约束

搜索 互关/互fo/新人求关注 → 最新 tab → 打开帖子 → 资料页人工审核 → 关注 → 记录(action_ledger)。
**不自动批量关注**: Sincy 负责发现/整理/分析, 关注由人工确认; 关注配额受健康红线压顶, 不设"一天300关注"这类硬指标。
