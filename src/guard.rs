//! 请求防护层。
//!
//! 三层防御，互相独立：
//!
//! 1. **全站限速**（`RateLimiter`）：按来源 IP 分片计数，挡住 CC、爬虫风暴与
//!    扫目录脚本。静态资源不计入，避免正常访客被误伤。
//! 2. **登录防爆破**（`LoginGuard`）：IP、账号、全局三个维度各自计数。
//!    只按 IP 计数是不够的 —— 攻击者用 IPv6 轮换地址就能绕开，
//!    而对固定账号撞库又必须能在账号维度封停。
//! 3. **Argon2 并发闸门**：单次校验约占 19MB 内存，不设闸门时 100 个并发登录
//!    就是 1.9GB 内存放大攻击，2GB 的机器会被直接打爆。
//!
//! 所有拦截都会写一条 `security` 目标的结构化日志，方便事后回溯。

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;

use crate::AppState;

/* --------------------------- 客户端地址 --------------------------- */

/// 中间件算出来的真实客户端地址，放进 request extensions 供下游复用。
///
/// 解析 XFF 要拆字符串 + 解析 IP，不是免费的：`/search` 上重复算一次
/// 就让命中 QPS 掉了 6%，而文章页的请求量比搜索高一个量级。
/// 中间件本来就为限速算过一遍，直接传给 handler 就行。
#[derive(Clone, Copy, Debug)]
pub struct RealIp(pub IpAddr);

/// 取真实客户端 IP。只有显式开启 `ONPAPER_TRUST_PROXY` 时才信任转发头，
/// 否则任何人都能用伪造的 X-Forwarded-For 绕过所有限流。
///
/// **从右往左数第 `hops` 个才是客户端**，不是最左边那个。
/// Nginx 的 `$proxy_add_x_forwarded_for` 是「原有 XFF + 真实地址」，
/// 也就是**追加**：最左边那条完全由访客自己写，拿它当身份等于把限流开关交给对手。
/// 默认 `hops = 1`（前面有一层反代）；两层反代时设 2，以此类推。
pub fn real_ip(headers: &HeaderMap, addr: SocketAddr, trust_proxy: bool, hops: usize) -> IpAddr {
    if trust_proxy {
        // Cloudflare / 多数 CDN 会把访客真实 IP 放进自己的专用头，
        // 这个头由 CDN 整条覆盖，客户端无法追加，比 XFF 更可信。
        for name in ["cf-connecting-ip", "x-real-client-ip", "true-client-ip"] {
            if let Some(ip) = headers.get(name).and_then(|v| v.to_str().ok())
                .and_then(|raw| raw.trim().parse::<IpAddr>().ok()) {
                return normalise(ip);
            }
        }
        if let Some(ip) = forwarded_ip(headers, hops) {
            return normalise(ip);
        }
        // XFF 缺失或格式不对时，才看 X-Real-IP（它由反代整条覆盖，不可追加）
        if let Some(raw) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
            if let Ok(ip) = raw.trim().parse::<IpAddr>() {
                return normalise(ip);
            }
        }
    }
    normalise(addr.ip())
}

/// 从 X-Forwarded-For 里取名次为 `hops` 的地址（自右向左，1 = 最右）。
///
/// 右侧超出跳数的部分都是我们自己的反代写进去的，可信；
/// 左侧多出来的条目一律不看。
fn forwarded_ip(headers: &HeaderMap, hops: usize) -> Option<IpAddr> {
    let raw = headers.get("x-forwarded-for")?.to_str().ok()?;
    let parts: Vec<&str> = raw
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let hops = hops.max(1);
    // 条目比跳数少时退回最左边那条（单层反代却被写成裸地址的兼容情况）
    let idx = parts.len().saturating_sub(hops);
    parts.get(idx)?.parse::<IpAddr>().ok()
}

fn normalise(ip: IpAddr) -> IpAddr {
    match ip {
        // ::ffff:1.2.3.4 与 1.2.3.4 必须算作同一个来源
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
        v4 => v4,
    }
}

/// 计数键。IPv6 按 /64 聚合：一个 /64 里有 2^64 个可用地址，
/// 不聚合的话「按 IP 限流」形同虚设。
pub fn bucket_of(ip: IpAddr) -> u64 {
    match ip {
        IpAddr::V4(v4) => u32::from(v4) as u64,
        IpAddr::V6(v6) => {
            let s = v6.segments();
            let prefix = ((s[0] as u64) << 48) | ((s[1] as u64) << 32) | ((s[2] as u64) << 16) | s[3] as u64;
            prefix ^ 0x8000_0000_0000_0000
        }
    }
}

/* ---------------------------- 限速器 ---------------------------- */

const SHARDS: usize = 32;

/// 每个来源一个计数器：热路径只做原子加法，不抢锁。
struct Bucket {
    hits: AtomicU32,
    reset_ms: AtomicU64,
}

/// 进程启动后的毫秒数。`Instant` 单调，不受系统时间调整影响。
#[inline]
fn mono_ms() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

thread_local! {
    /// 最近的「(限速器编号, 来源键)」→ 计数器。同一个 IP 的连续请求不必再走分片锁。
    ///
    /// 键里必须带限速器编号：以前只按来源键缓存，全站动态、静态资源、登录、评论
    /// 这些**不同的**限速器会互相命中同一条缓存，于是共用同一个计数桶——静态资源
    /// 的请求吃掉动态额度、评论列表的请求顶掉登录额度，600/min 实际只有两三百。
    static RECENT: std::cell::RefCell<Vec<((u64, u64), Arc<Bucket>)>> =
        std::cell::RefCell::new(Vec::with_capacity(8));
}

/// 给每个限速器发一个进程内唯一编号，用来把线程本地缓存按实例隔开。
static LIMITER_SEQ: AtomicU64 = AtomicU64::new(1);

/// 分片计数限速器。
///
/// 只有「某个来源第一次出现」才抢一把分片锁；之后同一来源的计数是原子的，
/// 每个线程还缓存最近八个来源。压测与真实流量都落在同一条无锁路径上。
pub struct RateLimiter {
    shards: Vec<Mutex<HashMap<u64, Arc<Bucket>>>>,
    limit: u32,
    window_ms: u64,
    ticks: AtomicU64,
    /// 线程本地缓存的身份标签，见 `RECENT` 的注释
    id: u64,
}

impl RateLimiter {
    pub fn new(limit: u32, window: Duration) -> Self {
        Self {
            shards: (0..SHARDS).map(|_| Mutex::new(HashMap::new())).collect(),
            limit,
            window_ms: window.as_millis().max(1) as u64,
            ticks: AtomicU64::new(0),
            id: LIMITER_SEQ.fetch_add(1, Ordering::Relaxed),
        }
    }

    #[inline]
    fn shard_of(key: u64) -> usize {
        // 乘一个奇数再取高位，避免低位规律的键全挤进同一个分片
        (key.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 59) as usize % SHARDS
    }

    /// 取出（或建好）这个来源的计数器。线程本地命中时不加锁。
    fn bucket_for(&self, key: u64) -> Arc<Bucket> {
        RECENT.with(|cell| {
            let mut recent = cell.borrow_mut();
            // 缓存键是 (本限速器编号, 来源键)：不同限速器即使算到同一个来源，
            // 也必须各记各的账。
            let tag = (self.id, key);
            if let Some((_, bucket)) = recent.iter().find(|(k, _)| *k == tag) {
                return bucket.clone();
            }
            let bucket = {
                let mut map = match self.shards[Self::shard_of(key)].lock() {
                    Ok(m) => m,
                    Err(poisoned) => poisoned.into_inner(),
                };
                map.entry(key)
                    .or_insert_with(|| {
                        Arc::new(Bucket {
                            hits: AtomicU32::new(0),
                            reset_ms: AtomicU64::new(0),
                        })
                    })
                    .clone()
            };
            if recent.len() >= 8 {
                recent.remove(0);
            }
            recent.push((tag, bucket.clone()));
            bucket
        })
    }

    /// `Ok(())` 放行；`Err(剩余秒数)` 拒绝。
    pub fn check(&self, key: u64) -> Result<(), u64> {
        let now = mono_ms();
        let bucket = self.bucket_for(key);
        let mut reset = bucket.reset_ms.load(Ordering::Relaxed);

        let hits = if now >= reset {
            let next = now + self.window_ms;
            if bucket
                .reset_ms
                .compare_exchange(reset, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                // 这一轮的第一个请求：直接把计数置 1，不必再加一次
                bucket.hits.store(1, Ordering::Relaxed);
                reset = next;
                1
            } else {
                bucket.hits.fetch_add(1, Ordering::Relaxed).saturating_add(1)
            }
        } else {
            bucket.hits.fetch_add(1, Ordering::Relaxed).saturating_add(1)
        };
        let left = (reset.saturating_sub(now) / 1000).max(1);

        // 每 4096 次请求顺手清扫一个分片，长期运行也不会无限增长
        if self.ticks.fetch_add(1, Ordering::Relaxed) % 4096 == 0 {
            self.sweep(now);
        }
        if hits > self.limit {
            Err(left)
        } else {
            Ok(())
        }
    }

    fn sweep(&self, now: u64) {
        let idx = (self.ticks.load(Ordering::Relaxed) / 4096) as usize % SHARDS;
        if let Ok(mut map) = self.shards[idx].lock() {
            map.retain(|_, b| b.reset_ms.load(Ordering::Relaxed) > now);
        }
    }

    pub fn entries(&self) -> usize {
        self.shards
            .iter()
            .map(|s| s.lock().map(|m| m.len()).unwrap_or(0))
            .sum()
    }

    pub fn limit(&self) -> u32 {
        self.limit
    }
}

/* ------------------------ 失败计数（登录） ------------------------ */

struct Fail {
    count: u32,
    first: Instant,
    until: Instant,
}

struct FailureLog {
    map: Mutex<HashMap<String, Fail>>,
    limit: u32,
    window: Duration,
    lockout: Duration,
    cap: usize,
}

impl FailureLog {
    fn new(limit: u32, window: Duration, lockout: Duration, cap: usize) -> Self {
        Self { map: Mutex::new(HashMap::new()), limit, window, lockout, cap }
    }

    /// 还在封禁期内则返回剩余秒数
    fn blocked(&self, key: &str) -> Option<u64> {
        let now = Instant::now();
        let mut map = match self.map.lock() {
            Ok(m) => m,
            Err(p) => p.into_inner(),
        };
        let entry = map.get_mut(key)?;
        if entry.until > now {
            return Some(entry.until.saturating_duration_since(now).as_secs().max(1));
        }
        if now.duration_since(entry.first) >= self.window {
            map.remove(key);
        }
        None
    }

    fn record(&self, key: &str) -> u32 {
        let now = Instant::now();
        let mut map = match self.map.lock() {
            Ok(m) => m,
            Err(p) => p.into_inner(),
        };
        if map.len() > self.cap {
            map.retain(|_, f| f.until > now || now.duration_since(f.first) < self.window);
        }
        let entry = map
            .entry(key.to_string())
            .or_insert(Fail { count: 0, first: now, until: now });
        if now.duration_since(entry.first) >= self.window {
            entry.count = 0;
            entry.first = now;
            entry.until = now;
        }
        entry.count = entry.count.saturating_add(1);
        if entry.count >= self.limit {
            entry.until = now + self.lockout;
        }
        entry.count
    }

    fn clear(&self, key: &str) {
        if let Ok(mut map) = self.map.lock() {
            map.remove(key);
        }
    }

    fn gc(&self) {
        let now = Instant::now();
        if let Ok(mut map) = self.map.lock() {
            map.retain(|_, f| f.until > now || now.duration_since(f.first) < self.window);
        }
    }
}

/// 全局失败闸：海量 IP 同时撞库时，整体冷却登录入口
struct GlobalGate {
    fails: u32,
    window_start: Instant,
    until: Instant,
}

/* ---------------------------- 登录守卫 ---------------------------- */

pub struct LoginGuard {
    by_ip: FailureLog,
    by_user: FailureLog,
    global: Mutex<GlobalGate>,
    /// 同时进行的 Argon2 校验数（每个约 19MB）
    verify: tokio::sync::Semaphore,
    /// 用户名不存在时用来跑一次等价开销的校验，消除时序差异（防账号枚举）
    dummy: String,
}

pub struct Verdict {
    /// 被判封禁时的剩余秒数
    pub retry_after: Option<u64>,
    /// 触发了哪一维度（写日志用）
    pub reason: &'static str,
}

impl LoginGuard {
    pub fn new() -> Arc<Self> {
        // 启动时算一次哑哈希：之后每次「用户不存在」都拿它跑一遍同样的 Argon2，
        // 攻击者便无法用响应快慢来枚举账号是否存在。
        let dummy = crate::security::hash_password("onpaper/timing-equaliser")
            .unwrap_or_else(|_| String::from("$argon2id$v=19$m=19456,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"));
        Arc::new(Self {
            // 同一 IP：10 分钟内失败 10 次 → 封 15 分钟
            by_ip: FailureLog::new(10, Duration::from_secs(600), Duration::from_secs(900), 20_000),
            // 同一账号：10 分钟内失败 6 次 → 封 15 分钟（抵御分布式撞库）
            by_user: FailureLog::new(6, Duration::from_secs(600), Duration::from_secs(900), 20_000),
            global: Mutex::new(GlobalGate {
                fails: 0,
                window_start: Instant::now(),
                until: Instant::now(),
            }),
            // 2 个并发 = 峰值约 38MB，2GB 机器完全扛得住
            verify: tokio::sync::Semaphore::new(2),
            dummy,
        })
    }

    /// 用户名不存在时调用：跑一次等价开销的校验，返回值恒为 false
    pub fn fake_verify(&self, password: &str) -> bool {
        let _ = crate::security::verify_password(&self.dummy, password);
        false
    }

    /// 登录尝试前先问一句：这个来源 / 这个账号还能不能试
    pub fn check(&self, ip_key: &str, user: &str) -> Verdict {
        if let Some(secs) = self.by_ip.blocked(ip_key) {
            return Verdict { retry_after: Some(secs), reason: "ip" };
        }
        if let Some(secs) = self.by_user.blocked(&user.to_ascii_lowercase()) {
            return Verdict { retry_after: Some(secs), reason: "account" };
        }
        let now = Instant::now();
        let mut gate = match self.global.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if gate.until > now {
            return Verdict {
                retry_after: Some(gate.until.saturating_duration_since(now).as_secs().max(1)),
                reason: "global",
            };
        }
        if now.duration_since(gate.window_start) >= Duration::from_secs(60) {
            gate.fails = 0;
            gate.window_start = now;
        }
        Verdict { retry_after: None, reason: "" }
    }

    /// 一次失败：三个维度同时记一笔
    ///
    /// 全局闸门**只统计「刚被自己的配额判死」的 IP**，不是统计失败次数。
    /// 早先按失败次数算，八个 IP 各试十次就能凑够 80，把站长自己锁在门外 60 秒，
    /// 而且可以无限续期 —— 那就是一个用八行脚本就能触发的登录拒绝服务。
    /// 现在要触发全网冷却，得凑够 80 个**不同来源**同时打到各自上限，
    /// 那才是真的分布式撞库。
    pub fn fail(&self, ip_key: &str, user: &str) -> (u32, u32) {
        let ip_hits = self.by_ip.record(ip_key);
        let user_hits = self.by_user.record(&user.to_ascii_lowercase());
        let now = Instant::now();
        if ip_hits == self.by_ip.limit {
            if let Ok(mut gate) = self.global.lock() {
                if now.duration_since(gate.window_start) >= Duration::from_secs(60) {
                    gate.fails = 0;
                    gate.window_start = now;
                }
                gate.fails = gate.fails.saturating_add(1);
                // 一分钟内 80 个不同来源各自耗尽配额，说明正在被大规模撞库
                if gate.fails >= 80 {
                    gate.until = now + Duration::from_secs(60);
                    gate.fails = 0;
                    gate.window_start = now;
                }
            }
        }
        (ip_hits, user_hits)
    }

    /// 登录成功：清掉这个 IP 与账号的失败记录
    pub fn success(&self, ip_key: &str, user: &str) {
        self.by_ip.clear(ip_key);
        self.by_user.clear(&user.to_ascii_lowercase());
    }

    /// Argon2 闸门。拿不到就说明并发太高，直接让对手排队失败。
    pub fn permit(&self) -> Option<tokio::sync::SemaphorePermit<'_>> {
        self.verify.try_acquire().ok()
    }

    pub fn gc(&self) {
        self.by_ip.gc();
        self.by_user.gc();
    }
}

/* ---------------------------- 组合防护 ---------------------------- */

pub struct Shield {
    /// 动态请求：每 IP 每分钟 600 次
    pub dynamic: RateLimiter,
    /// 静态与媒体文件：每 IP 每分钟 2400 次（视频拖动会连发 Range 请求）
    pub assets: RateLimiter,
    /// 换行 / 请求头异常等低级探测的累计次数
    pub suspicious: AtomicU64,
}

impl Shield {
    /// 阈值可由环境变量覆盖：本机压测时可临时调高，生产默认保持严格。
    pub fn new(dynamic_limit: u32, assets_limit: u32) -> Arc<Self> {
        Arc::new(Self {
            dynamic: RateLimiter::new(dynamic_limit, Duration::from_secs(60)),
            assets: RateLimiter::new(assets_limit, Duration::from_secs(60)),
            suspicious: AtomicU64::new(0),
        })
    }
}

pub(crate) fn too_many(retry_after: u64, lang: crate::i18n::Lang) -> Response {
    let title = crate::i18n::t(lang, "err.rate_title");
    let message = crate::i18n::t(lang, "err.rate_body").replace("{n}", &retry_after.to_string());
    // 这一段内联样式是有意为之：限速层在最外层，被拦下的请求不该再额外拉一个 CSS，
    // 而且本响应的 CSP 是 default-src 'none' + sandbox + style-src 'unsafe-inline'，
    // 除了这点样式什么都不能执行。
    let body = format!(
        "<!DOCTYPE html><html lang=\"{code}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>{title}</title><style>\
         html{{background:#f1eae0}}body{{margin:0;min-height:100vh;display:grid;place-items:center;\
         font-family:-apple-system,\"PingFang SC\",sans-serif;color:#1c1a16}}\
         main{{text-align:center;padding:48px 28px;border-radius:22px;\
         background:rgba(255,253,249,.7);border:1px solid rgba(255,255,255,.75);\
         box-shadow:0 24px 60px -32px rgba(48,38,26,.5);backdrop-filter:blur(18px)}}\
         h1{{font-family:Georgia,serif;font-size:2.4rem;margin:0 0 8px;color:#a8491d}}\
         p{{margin:0;color:#4b453b}}em{{font-style:normal;color:#a8491d;font-variant-numeric:tabular-nums}}\
         </style></head><body><main><h1>{title}</h1><p>{message}</p></main></body></html>",
        code = lang.code()
    );
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = StatusCode::TOO_MANY_REQUESTS;
    if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, value);
    }
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // 限速层在最外层，被拦下的响应不会再经过 security_headers，这里自己带上基础头
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    h.insert(
        HeaderName::from_static("content-security-policy"),
        HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
    );
    res
}

/// 不占动态额度的路径：监控健康检查，以及文章页附带的浏览量回填。
/// 抽成函数是为了能单测这条规则，免得以后改中间件时又被并回额度里。
#[inline]
fn rate_exempt(method: &axum::http::Method, path: &str) -> bool {
    path == "/healthz"
        || path.starts_with("/views/")
        // 评论「提交」自带独立限流（10 分钟 5 条），不必再吃全站额度。
        // 但「列表」是纯读接口，按路径前缀整段豁免就等于给它开了免限速通道：
        // 只要拿一个合法 post_id 狂刷，就能把 worker 打满（P1 读放大 DoS）。
        // 所以这里只豁免 POST。
        || (path.starts_with("/api/comments") && *method == axum::http::Method::POST)
}

/// 全站限速中间件。静态资源单独一档，命中缓存后成本极低，不该跟动态页共用额度。
pub async fn shield_middleware(
    State(st): State<AppState>,
    mut req: Request,
    next: Next,
) -> Response {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0)
        .unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
    let ip = real_ip(req.headers(), peer, st.cfg.trust_proxy, st.cfg.trusted_hops);
    let key = bucket_of(ip);
    let exempt = rate_exempt(req.method(), req.uri().path());
    // 健康检查给监控用，不能被限速挡住。
    // /views/{id} 是每篇文章附带的第二个请求：只读一个计数、不落盘、
    // 响应十几字节，跟页面共用额度等于把可浏览篇数直接砍半（600/min
    // 本来能看 600 篇，现在只能看 300 篇）。它是幂等只读，豁免是安全的。
    if exempt {
        return next.run(req).await;
    }
    // 文章页的访客去重键要用这个 IP，再解析一遍 XFF 纯属白花。
    // 只在 /post/ 上插：其它路径不消费它，每条请求一次 extension 分配
    // 属于「命中路径新增工作」，宁可不要。
    //
    // 这里三处都用 `req.uri().path()` 现取，不把 `&str` 存下来：
    // 存下来就借住了 `req`，后面 `extensions_mut()` 拿不到可变借用
    // （编译器会报 E0505），改成 `to_owned()` 又变成每请求一次分配。
    if req.uri().path().starts_with("/post/") {
        req.extensions_mut().insert(RealIp(ip));
    }
    let limiter = {
        let path = req.uri().path();
        if path.starts_with("/assets/") || path.starts_with("/uploads/") {
            &st.shield.assets
        } else {
            &st.shield.dynamic
        }
    };
    if let Err(retry_after) = limiter.check(key) {
        st.shield.suspicious.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            target: "security",
            ip = %ip,
            path = %req.uri().path(),
            retry_after,
            "请求被限速"
        );
        // 只有被拦下时才解析语言，正常请求不受影响
        let lang = crate::i18n::from_headers(req.headers(), "zh-CN");
        return too_many(retry_after, lang);
    }
    next.run(req).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::SocketAddr;

    fn peer() -> SocketAddr {
        "10.0.0.9:443".parse().unwrap()
    }

    fn xff(raw: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", raw.parse().unwrap());
        h
    }

    #[test]
    fn cloudflare_header_takes_priority_when_trusted() {
        let mut h = xff("1.2.3.4, 203.0.113.7");
        h.insert("cf-connecting-ip", "198.51.100.9".parse().unwrap());
        assert_eq!(real_ip(&h, peer(), true, 1), "198.51.100.9".parse::<IpAddr>().unwrap());
        // 没信任反代时 CDN 头一律忽略
        assert_eq!(real_ip(&h, peer(), false, 1), peer().ip());
    }

    /// 最左边那条是访客自己写的。Nginx 的 $proxy_add_x_forwarded_for 是追加，
    /// 拿最左的当身份等于把限流开关交给对手。
    #[test]
    fn takes_the_rightmost_hop_not_the_spoofable_leftmost() {
        let h = xff("1.2.3.4, 203.0.113.7");
        assert_eq!(real_ip(&h, peer(), true, 1), "203.0.113.7".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn two_proxies_skip_two_hops() {
        let h = xff("9.9.9.9, 1.2.3.4, 203.0.113.7");
        assert_eq!(real_ip(&h, peer(), true, 2), "1.2.3.4".parse::<IpAddr>().unwrap());
    }

    #[test]
    fn single_entry_still_works() {
        let h = xff("203.0.113.7");
        assert_eq!(real_ip(&h, peer(), true, 1), "203.0.113.7".parse::<IpAddr>().unwrap());
    }

    /// 没显式信任反代时，转发头一律不看，只认套接字地址。
    #[test]
    fn ignores_forwarded_headers_when_not_trusted() {
        let h = xff("1.2.3.4, 203.0.113.7");
        assert_eq!(real_ip(&h, peer(), false, 1), peer().ip());
    }

    /// IPv4-mapped 的 IPv6 必须与 IPv4 算同一个来源，否则换写法就能绕过计数。
    #[test]
    fn mapped_v6_normalises_to_v4() {
        let h = xff("::ffff:203.0.113.7");
        assert_eq!(real_ip(&h, peer(), true, 1), "203.0.113.7".parse::<IpAddr>().unwrap());
    }

    /// 文章页每打开一次会额外问一次 /views/{id}，把它算进 600/min
    /// 等于把访客能看的篇数砍半。豁免规则要精确，不能误伤正常页面。
    #[test]
    fn only_healthz_views_and_comment_submit_bypass_the_rate_limit() {
        use axum::http::Method;
        assert!(rate_exempt(&Method::GET, "/healthz"));
        assert!(rate_exempt(&Method::GET, "/views/post-01"));
        assert!(rate_exempt(&Method::GET, "/views/"));
        // 提交评论自带独立限流，可以豁免
        assert!(rate_exempt(&Method::POST, "/api/comments"));
        // 但读列表是纯读接口，必须吃全站额度，否则就是免限速的读放大器
        assert!(!rate_exempt(&Method::GET, "/api/comments/019f0876-3e66-779a-b02c-db82da029451-2"));
        assert!(!rate_exempt(&Method::GET, "/api/comments"));
        assert!(!rate_exempt(&Method::GET, "/post/media-in-post"));
        assert!(!rate_exempt(&Method::GET, "/search?q=rust"));
        assert!(!rate_exempt(&Method::GET, "/admin/views"));
        assert!(!rate_exempt(&Method::GET, "/healthz-extra"));
    }

    /// 两个限速器算到同一个来源键时必须各记各的账。
    /// 以前线程本地缓存只按来源键命中，全站动态、静态资源、登录、评论
    /// 会共用同一个计数桶——静态请求吃掉动态额度，600/min 实际两三百就打满。
    #[test]
    fn separate_limiters_keep_separate_counters() {
        let a = RateLimiter::new(2, Duration::from_secs(60));
        let b = RateLimiter::new(2, Duration::from_secs(60));
        let key = 0xDEAD_BEEF_u64;
        assert!(a.check(key).is_ok());
        assert!(a.check(key).is_ok());
        assert!(a.check(key).is_err(), "a 的第 3 次应被拦");
        // b 从一个干净的计数开始，不受 a 影响
        assert!(b.check(key).is_ok(), "b 的第一笔被 a 的计数拖累");
        assert!(b.check(key).is_ok());
        assert!(b.check(key).is_err(), "b 的第 3 次应被拦");
        // 换了来源键，a 仍然有自己的额度
        assert!(a.check(key + 1).is_ok());
    }
}
