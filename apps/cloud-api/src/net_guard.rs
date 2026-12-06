//! 出站 URL 安全校验 (SSRF 防线)。
//!
//! 所有"拿用户/外部输入 URL 去服务端抓取"的路径 (feed 导入、自定义 RSS 连接器)
//! 都必须先过 `validate_public_url`, 再用 `fetch_public` 做有界重定向抓取:
//! - 只允许 http/https, 禁止 userinfo、非标端口之外的隐式凭证;
//! - 字面 IP 或 DNS 解析结果落在私网/保留/回环段一律拒绝;
//! - 不自动跟随重定向 — 手工逐跳校验, 防"公网 URL 302 到内网";
//! - 响应体有大小上限, 防超大页面拖垮内存。

use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

const MAX_REDIRECTS: u32 = 5;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024; // 8 MiB 清单页/feed 上限
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub enum UrlRejection {
    NotAbsolute,
    BadScheme,
    EmbeddedCredentials,
    PrivateAddress(IpAddr),
    DnsFailed(String),
}

impl std::fmt::Display for UrlRejection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAbsolute => write!(f, "url must be absolute http(s)"),
            Self::BadScheme => write!(f, "only http/https allowed"),
            Self::EmbeddedCredentials => write!(f, "userinfo in url is not allowed"),
            Self::PrivateAddress(ip) => write!(f, "host resolves to non-public address {ip}"),
            Self::DnsFailed(e) => write!(f, "host resolution failed: {e}"),
        }
    }
}

/// 是否为"非公开"地址: 回环/私网/链路本地/CGNAT/保留/多播/文档示例段等。
/// 宁可误伤小众公网段, 也不放行任何能触达内网/元数据服务的地址。
pub fn is_non_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_non_public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_non_public_v4(mapped);
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_unique_local()                       // fc00::/7
                || v6.is_unicast_link_local()                 // fe80::/10
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80      // link-local 兜底
                || v6.segments()[0] == 0x2001 && v6.segments()[1] == 0x0db8 // 2001:db8::/32 文档段
        }
    }
}

fn is_non_public_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()                                          // 127/8
        || v4.is_private()                                    // 10/8, 172.16/12, 192.168/16
        || v4.is_link_local()                                 // 169.254/16 (云元数据!)
        || v4.is_unspecified()                                // 0.0.0.0
        || v4.is_broadcast()
        || v4.is_multicast()
        || (o[0] == 100 && (o[1] & 0xc0) == 64)               // 100.64/10 CGNAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0)            // 192.0.0/24 IETF
        || (o[0] == 192 && o[1] == 0 && o[2] == 2)            // 192.0.2/24 TEST-NET-1
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))        // 198.18/15 benchmark
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)         // TEST-NET-2
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)          // TEST-NET-3
        || o[0] >= 240 // 240/4 reserved + broadcast
}

/// 校验 URL 可以安全地从服务端抓取: scheme + 无 userinfo + 所有解析结果都是公网地址。
/// DNS 是阻塞调用, 用 tokio::task::spawn_blocking 包了一层在外部不需要感知。
pub async fn validate_public_url(raw: &str) -> Result<reqwest::Url, UrlRejection> {
    let url = reqwest::Url::parse(raw).map_err(|_| UrlRejection::NotAbsolute)?;
    match url.scheme() {
        "http" | "https" => {}
        _ => return Err(UrlRejection::BadScheme),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(UrlRejection::EmbeddedCredentials);
    }
    let host = url.host_str().ok_or(UrlRejection::NotAbsolute)?.to_string();
    let port = url.port_or_known_default().unwrap_or(443);

    // 字面 IP: 不查 DNS 直接分类
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_non_public(ip) {
            return Err(UrlRejection::PrivateAddress(ip));
        }
        return Ok(url);
    }

    let resolved = tokio::task::spawn_blocking(move || {
        use std::net::ToSocketAddrs;
        (host.as_str(), port)
            .to_socket_addrs()
            .map(|v| v.map(|a| a.ip()).collect::<Vec<_>>())
    })
    .await
    .map_err(|e| UrlRejection::DnsFailed(e.to_string()))?
    .map_err(|e| UrlRejection::DnsFailed(e.to_string()))?;
    if resolved.is_empty() {
        return Err(UrlRejection::DnsFailed("no addresses".into()));
    }
    for ip in &resolved {
        if is_non_public(*ip) {
            return Err(UrlRejection::PrivateAddress(*ip));
        }
    }
    Ok(url)
}

/// 带 SSRF 防线的抓取: 手工逐跳重定向(每跳都重新校验), 限大小, 无自动跟随。
/// 返回 (最终 URL, 状态码, body bytes)。3xx 无 Location 或非 2xx/3xx 直接返回给调用方判断。
pub async fn fetch_public(
    raw_url: &str,
    user_agent: &str,
    timeout: Duration,
) -> Result<(reqwest::Url, reqwest::StatusCode, Vec<u8>), String> {
    let client = reqwest::Client::builder()
        .user_agent(user_agent)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let mut url = validate_public_url(raw_url)
        .await
        .map_err(|e| e.to_string())?;
    let mut redirects = 0u32;
    loop {
        let resp = client
            .get(url.clone())
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        if status.is_redirection() && redirects < MAX_REDIRECTS {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "redirect without Location".to_string())?;
            let next = url.join(loc).map_err(|e| e.to_string())?;
            url = validate_public_url(next.as_str())
                .await
                .map_err(|e| e.to_string())?;
            redirects += 1;
            continue;
        }
        // 有界读 body: 先用 content-length 快速拒, 再流式截断
        if let Some(len) = resp.content_length()
            && len as usize > MAX_BODY_BYTES
        {
            return Err(format!("body too large ({len} bytes)"));
        }
        let mut body = Vec::new();
        let mut resp = resp;
        while let Some(chunk) = resp.chunk().await.map_err(|e| e.to_string())? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(format!("body exceeds {} bytes", MAX_BODY_BYTES));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok((url, status, body));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rejects(u: &str) -> bool {
        // validate_public_url 是 async, 测试里用运行时驱动
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(validate_public_url(u))
            .is_err()
    }

    #[test]
    fn blocks_private_and_reserved() {
        assert!(rejects("http://169.254.169.254/latest/meta-data"));
        assert!(rejects("http://192.168.1.1/admin"));
        assert!(rejects("http://10.0.0.4/"));
        assert!(rejects("http://172.16.0.10/"));
        assert!(rejects("http://127.0.0.1:8080/"));
        assert!(rejects("http://100.64.0.1/"));
        assert!(rejects("http://0.0.0.0/"));
        assert!(rejects("http://[::1]/"));
        assert!(rejects("http://[fe80::1]/"));
        assert!(rejects("ftp://example.com/x"));
        assert!(rejects("http://user:pass@example.com/x"));
        assert!(rejects("not-a-url"));
    }

    #[test]
    fn allows_public_ip_literal() {
        assert!(!rejects("http://1.1.1.1/"));
        assert!(!rejects("https://93.184.216.34/"));
    }
}
