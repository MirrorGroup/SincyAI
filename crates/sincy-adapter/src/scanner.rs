//! 机会扫描器 (operation-execution-framework.md §7): 通用接口, 平台填 affordance 模式。
//!
//! scan(nodes, want, patterns) -> 候选列表, 每条带:
//!   - locator: 交给原语"就地模式"的 target (节点 id 或坐标)
//!   - entity_handle: 用于 action_ledger 去重
//!   - text: 命中节点文案 (供相关性打分 / LLM 判断)
//!
//! 红线: 扫描器只做"定位"(只读), 真正的 side-effect 永远走签名适配器。

use serde::{Deserialize, Serialize};

/// 屏幕节点的平台无关视图 (由 ScreenSnapshot::nodes() 提供)。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeView {
    pub id: String,
    pub text: String,
    pub content_desc: String,
    /// (left, top, right, bottom) 屏幕像素坐标
    pub bounds: (i32, i32, i32, i32),
    pub clickable: bool,
    pub editable: bool,
}

impl NodeView {
    pub fn haystack(&self) -> String {
        format!("{} {} {}", self.text, self.content_desc, self.id).to_lowercase()
    }
}

/// 想找的 affordance 类型 (原语的"就地目标")。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Affordance {
    Follow,
    Like,
    ReplyTarget,
    CommentTarget,
    UserCard,
    PostCard,
}

/// 交给原语的定位符。NodeId 优先 (稳定), 坐标兜底。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Locator {
    NodeId { id: String },
    Bounds { x: i32, y: i32 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScanHit {
    pub affordance: Affordance,
    pub locator: Locator,
    /// 从节点/相邻节点抓到的 @handle (用于 ledger 去重), 抓不到为 None
    pub entity_handle: Option<String>,
    pub text: String,
}

/// 平台特有的 affordance 模式 ("X 的关注按钮长啥样")。默认给通用中英文文案。
#[derive(Debug, Clone)]
pub struct PlatformPatterns {
    pub follow_texts: Vec<String>,
    /// 已关注态文案: 命中则跳过 (不重复关注)
    pub followed_texts: Vec<String>,
    pub like_texts: Vec<String>,
    pub reply_texts: Vec<String>,
    pub comment_texts: Vec<String>,
    pub user_card_ids: Vec<String>,
    pub post_card_ids: Vec<String>,
}

impl Default for PlatformPatterns {
    fn default() -> Self {
        Self {
            follow_texts: vec!["关注".into(), "follow".into()],
            followed_texts: vec!["已关注".into(), "following".into(), "已请求".into()],
            like_texts: vec!["赞".into(), "like".into()],
            reply_texts: vec!["回复".into(), "reply".into()],
            comment_texts: vec!["评论".into(), "comment".into()],
            user_card_ids: vec![
                "usercell".into(),
                "user_profile".into(),
                "usercellcontainer".into(),
            ],
            post_card_ids: vec![
                "cellinnerlayout".into(),
                "postdetail".into(),
                "tweet".into(),
            ],
        }
    }
}

/// 从一段文本里抓 @handle (手写扫描, 不引 regex 依赖)。
pub fn extract_handle(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'@' {
            let start = i + 1;
            let mut end = start;
            while end < b.len()
                && (b[end].is_ascii_alphanumeric() || b[end] == b'_')
                && end - start < 30
            {
                end += 1;
            }
            if end > start {
                return Some(text[start..end].to_string());
            }
            i = end.max(i + 1);
        } else {
            i += 1;
        }
    }
    None
}

fn hit_affordance(
    node: &NodeView,
    want: &[Affordance],
    p: &PlatformPatterns,
) -> Option<Affordance> {
    let hay = node.haystack();
    let clickable_ok = node.clickable || node.editable;
    for a in want {
        match a {
            Affordance::Follow => {
                if clickable_ok
                    && p.follow_texts
                        .iter()
                        .any(|t| hay.contains(&t.to_lowercase()))
                    && !p
                        .followed_texts
                        .iter()
                        .any(|t| hay.contains(&t.to_lowercase()))
                {
                    return Some(Affordance::Follow);
                }
            }
            Affordance::Like => {
                if clickable_ok && p.like_texts.iter().any(|t| hay.contains(&t.to_lowercase())) {
                    return Some(Affordance::Like);
                }
            }
            Affordance::ReplyTarget => {
                if clickable_ok
                    && p.reply_texts
                        .iter()
                        .any(|t| hay.contains(&t.to_lowercase()))
                {
                    return Some(Affordance::ReplyTarget);
                }
            }
            Affordance::CommentTarget => {
                if clickable_ok
                    && p.comment_texts
                        .iter()
                        .any(|t| hay.contains(&t.to_lowercase()))
                {
                    return Some(Affordance::CommentTarget);
                }
            }
            Affordance::UserCard => {
                if p.user_card_ids
                    .iter()
                    .any(|t| hay.contains(&t.to_lowercase()))
                {
                    return Some(Affordance::UserCard);
                }
            }
            Affordance::PostCard => {
                if p.post_card_ids
                    .iter()
                    .any(|t| hay.contains(&t.to_lowercase()))
                {
                    return Some(Affordance::PostCard);
                }
            }
        }
    }
    None
}

/// 扫描一屏节点。`want` 为空时返回空。每个节点最多产出一个 hit (按 want 顺序优先)。
/// handle 优先取节点自身文案, 其次在同屏文本里找最近的 @handle。
pub fn scan(nodes: &[NodeView], want: &[Affordance], patterns: &PlatformPatterns) -> Vec<ScanHit> {
    if want.is_empty() {
        return Vec::new();
    }
    let screen_text: String = nodes
        .iter()
        .map(|n| n.text.clone())
        .collect::<Vec<_>>()
        .join("\n");
    let screen_handle = extract_handle(&screen_text);
    let mut hits = Vec::new();
    for n in nodes {
        let Some(aff) = hit_affordance(n, want, patterns) else {
            continue;
        };
        let locator = if !n.id.is_empty() {
            Locator::NodeId { id: n.id.clone() }
        } else {
            let (l, t, r, b) = n.bounds;
            Locator::Bounds {
                x: (l + r) / 2,
                y: (t + b) / 2,
            }
        };
        let handle = extract_handle(&format!("{} {}", n.text, n.content_desc)).or_else(|| {
            // 用户卡场景: handle 常在卡片自己的文本里; 找不到时退化为整屏第一个 handle
            if aff == Affordance::UserCard {
                screen_handle.clone()
            } else {
                None
            }
        });
        hits.push(ScanHit {
            affordance: aff,
            locator,
            entity_handle: handle,
            text: n.text.clone(),
        });
    }
    hits
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, text: &str, clickable: bool) -> NodeView {
        NodeView {
            id: id.into(),
            text: text.into(),
            content_desc: String::new(),
            bounds: (0, 0, 100, 40),
            clickable,
            editable: false,
        }
    }

    #[test]
    fn finds_follow_button_by_text_and_id_locator() {
        let nodes = vec![
            node("user_cell_1", "@openai", false),
            node("follow_btn", "关注", true),
        ];
        let hits = scan(&nodes, &[Affordance::Follow], &PlatformPatterns::default());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].affordance, Affordance::Follow);
        assert_eq!(
            hits[0].locator,
            Locator::NodeId {
                id: "follow_btn".into()
            }
        );
        assert_eq!(hits[0].entity_handle, None); // 按钮自身不带 handle
    }

    #[test]
    fn skips_already_followed_and_non_clickable() {
        let nodes = vec![
            node("b1", "已关注", true),
            node("b2", "关注", false), // 不可点
        ];
        let hits = scan(&nodes, &[Affordance::Follow], &PlatformPatterns::default());
        assert!(hits.is_empty());
    }

    #[test]
    fn user_card_extracts_handle_from_card_text() {
        let nodes = vec![node("UserCellContainer", "@someone · 1.2万粉丝", false)];
        let hits = scan(
            &nodes,
            &[Affordance::UserCard],
            &PlatformPatterns::default(),
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].entity_handle.as_deref(), Some("someone"));
    }

    #[test]
    fn falls_back_to_bounds_when_no_id() {
        let mut n = node("", "Follow", true);
        n.bounds = (10, 20, 110, 60);
        let hits = scan(&[n], &[Affordance::Follow], &PlatformPatterns::default());
        assert_eq!(hits[0].locator, Locator::Bounds { x: 60, y: 40 });
    }

    #[test]
    fn extract_handle_basic() {
        assert_eq!(
            extract_handle("hi @OpenAI_2024!"),
            Some("OpenAI_2024".into())
        );
        assert_eq!(extract_handle("no handle"), None);
    }

    #[test]
    fn empty_want_returns_empty() {
        let nodes = vec![node("b", "关注", true)];
        assert!(scan(&nodes, &[], &PlatformPatterns::default()).is_empty());
    }
}
