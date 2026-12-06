//! Shared application state: DB pool (optional in local-no-db mode), JWT
//! issuer for console sessions, and product safety flags from config.

use sincy_config::AppConfig;
use sincy_security::JwtIssuer;
use sqlx::PgPool;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// 内存限流桶 (重启即重置; 规模上量后换 Redis)。
/// login: 按邮箱记连续失败次数; register: 全局限额防刷机构。
#[derive(Default)]
pub struct RateLimits {
    /// email -> (consecutive_failures, blocked_until)
    pub login_fails: HashMap<String, (u32, Instant)>,
    /// /agencies 注册时间戳滑动窗口 (全局, 反爬注册滥用)
    pub agency_signups: VecDeque<Instant>,
}

impl RateLimits {
    /// 连续 10 次失败后锁 15 分钟。
    pub const LOGIN_MAX_FAILS: u32 = 10;
    pub const LOGIN_LOCK_SECS: u64 = 15 * 60;
    /// 注册: 每小时最多 30 个新机构 (全局; 无可信 client IP, 隧道下 IP 恒为 loopback)。
    pub const SIGNUP_MAX_PER_HOUR: usize = 30;
}

#[derive(Clone)]
pub struct AppState {
    pub pool: Option<PgPool>,
    pub env: String,
    jwt: Arc<JwtIssuer>,
    jwt_secret: Vec<u8>,
    /// Mock channel adapters are forbidden unless this is explicitly true
    /// (local dev only; config validation rejects it outside local).
    pub allow_mock_adapters: bool,
    /// Monthly model-cost budget in USD (FR-026); None = unlimited (dev only).
    pub monthly_budget_usd: Option<f64>,
    pub rate_limits: Arc<Mutex<RateLimits>>,
}

impl AppState {
    pub fn new(pool: Option<PgPool>, env: String) -> Self {
        let production_like = env == "production" || env == "prod";
        let secret = std::env::var("SINCY_JWT_SECRET")
            .unwrap_or_else(|_| "dev-only-not-for-production".to_string());
        if production_like && secret == "dev-only-not-for-production" {
            panic!("SINCY_JWT_SECRET must be set to a real secret when SINCY_ENV={env}");
        }
        let ttl: i64 = std::env::var("SINCY_JWT_TTL_MINUTES")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        let mut allow_mock = std::env::var("SINCY_ALLOW_MOCK_ADAPTERS")
            .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if production_like && allow_mock {
            eprintln!("warning: SINCY_ALLOW_MOCK_ADAPTERS ignored because SINCY_ENV={env}");
            allow_mock = false;
        }
        let budget = std::env::var("SINCY_MONTHLY_BUDGET_USD")
            .ok()
            .and_then(|v| v.parse().ok());
        // middleware verifier (process-global)
        crate::auth::init_auth(secret.as_bytes(), ttl);
        let st = Self {
            pool,
            env,
            jwt_secret: secret.as_bytes().to_vec(),
            jwt: Arc::new(JwtIssuer::new(secret.as_bytes(), ttl)),
            allow_mock_adapters: allow_mock,
            monthly_budget_usd: budget,
            rate_limits: Arc::new(Mutex::new(RateLimits::default())),
        };
        // 成员停用即时生效: 中间件按请求复核 agency_members.active
        if let Some(p) = &st.pool {
            crate::auth::init_auth_pool(p.clone());
        }
        st
    }

    pub fn from_config(pool: Option<PgPool>, cfg: &AppConfig) -> Self {
        let production_like = cfg.env == "production" || cfg.env == "prod";
        let secret = if cfg.security.jwt_secret.is_empty() {
            "dev-only-not-for-production".to_string()
        } else {
            cfg.security.jwt_secret.clone()
        };
        if production_like && secret == "dev-only-not-for-production" {
            panic!(
                "SINCY_JWT_SECRET must be set to a real secret when SINCY_ENV={}",
                cfg.env
            );
        }
        // 生产环境强制禁 mock, 不信任配置文件里的开关
        let allow_mock = cfg.security.allow_mock_adapters && !production_like;
        // middleware verifier (process-global)
        crate::auth::init_auth(secret.as_bytes(), cfg.security.jwt_ttl_minutes);
        let state = Self {
            pool,
            env: cfg.env.clone(),
            jwt_secret: secret.as_bytes().to_vec(),
            jwt: Arc::new(JwtIssuer::new(
                secret.as_bytes(),
                cfg.security.jwt_ttl_minutes,
            )),
            allow_mock_adapters: allow_mock,
            monthly_budget_usd: cfg.security.monthly_budget_usd,
            rate_limits: Arc::new(Mutex::new(RateLimits::default())),
        };
        if let Some(p) = &state.pool {
            crate::auth::init_auth_pool(p.clone());
        }
        state
    }

    pub fn jwt_secret(&self) -> &[u8] {
        &self.jwt_secret
    }

    pub fn jwt(&self) -> &JwtIssuer {
        &self.jwt
    }

    pub fn pool(&self) -> Result<&PgPool, sincy_common::AppError> {
        self.pool.as_ref().ok_or_else(|| {
            sincy_common::AppError::non_retryable(
                "database_unavailable",
                "SINCY_DATABASE_URL not configured",
            )
        })
    }
}
