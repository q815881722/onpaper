use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use arc_swap::ArcSwap;
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use bytes::Bytes;
use minijinja::{AutoEscape, Environment, UndefinedBehavior};

use crate::AppState;

/* --------------------------- 安全响应头 --------------------------- */

/// 全站 CSP。前后台共用一份：内联脚本与内联样式都已外置，
/// `style-src` 不需要 `unsafe-inline`。
/// `img-src` 放开外部图片：从别的博客导入的文章，图片几乎都在第三方图床上，
/// 只允许 'self' 会让它们全部变成裂图（实测用户的 Kite 导入包 12 张全被 CSP 拦）。
/// 只放图片，不碰 script/style/connect；HTTPS 站上的 http 图仍会被浏览器
/// 按混合内容规则拦下，无需在 CSP 里额外收紧。
pub const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self'; \
     img-src 'self' data: blob: https: http:; media-src 'self' blob:; font-src 'self'; \
     connect-src 'self'; object-src 'none'; frame-src 'none'; \
     worker-src 'none'; manifest-src 'self'; base-uri 'none'; \
     form-action 'self'; frame-ancestors 'self'";

/// 实际写进响应头的 CSP。默认等于上面的常量；站长配置外部统计脚本时，
/// 只放行脚本自身域名（script-src + connect-src），不放行内联脚本。
/// 只在启动与缓存重建时更新，不在请求热路径上读锁。
static CSP_VALUE: OnceLock<ArcSwap<String>> = OnceLock::new();

fn csp_cell() -> &'static ArcSwap<String> {
    CSP_VALUE.get_or_init(|| ArcSwap::from_pointee(CSP.to_string()))
}

/// 从一段 `<script>` 代码里取出所有 http(s) 源，用于放行 CSP。
///
/// 只认 `src` / `data-api` 两个属性：Umami 的脚本就是靠这两个地址加载和上报。
/// 返回 `scheme://host[:port]`，不带路径，避免把 token 之类的查询参数写进响应头。
pub fn tracking_origins(code: &str) -> Vec<String> {
    let lower = code.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    for key in ["src=\"", "src='", "data-api=\"", "data-api='"] {
        let mut from = 0usize;
        while from < lower.len() {
            let Some(rel) = lower[from..].find(key) else { break };
            let start = from + rel + key.len();
            let quote = if key.as_bytes()[key.len() - 1] == b'\'' { '\'' } else { '"' };
            let Some(rel_end) = code[start..].find(quote) else { break };
            let end = start + rel_end;
            if let Some(origin) = http_origin(&code[start..end]) {
                if !out.contains(&origin) {
                    out.push(origin);
                }
            }
            from = end + 1;
        }
    }
    out
}

fn http_origin(url: &str) -> Option<String> {
    let (scheme, rest) = url.split_once("://")?;
    if scheme != "http" && scheme != "https" {
        return None;
    }
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() || host.len() > 253 {
        return None;
    }
    if !host.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']')
    }) {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}

/// 根据当前跟踪代码重建 CSP。只做两次字符串替换，调用点在冷路径。
pub fn set_tracking_csp(code: &str) {
    let extra = tracking_origins(code)
        .iter()
        .map(|o| format!(" {o}"))
        .collect::<String>();
    let value = CSP
        .replace("script-src 'self';", &format!("script-src 'self'{extra};"))
        .replace("connect-src 'self';", &format!("connect-src 'self'{extra};"));
    csp_cell().store(Arc::new(value));
}

/// 是否给 Cookie 加 Secure / 响应加 HSTS。启动时定一次，之后只读。
static SECURE: AtomicBool = AtomicBool::new(false);

pub fn set_secure(secure: bool) {
    SECURE.store(secure, Ordering::Relaxed);
}

/// 站点是否以 HTTPS 对外服务（启动配置或后台站点地址）
#[inline]
pub fn secure_flag() -> bool {
    SECURE.load(Ordering::Relaxed)
}

#[inline]
fn secure() -> bool {
    SECURE.load(Ordering::Relaxed)
}

/// 把文档级安全头直接烘进缓存的响应头模板。
///
/// 以前这些头由中间件在**每个**请求上逐个 `insert`：10 次名字哈希 +
/// 值校验，命中路径 45k req/s 时纯属白烧。缓存页的响应头本来就是
/// 一次 `HeaderMap::clone`，多拷十个静态头等于零成本。
fn bake_security_headers(h: &mut HeaderMap, doc: bool) {
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if doc {
        // 页面正文随语言变化（Cookie），共享缓存必须知道这件事
        h.insert(
            header::VARY,
            HeaderValue::from_static("Accept-Encoding, Cookie"),
        );
        // 只给文档加：媒体文件要允许站外引用，否则 RSS 阅读器里的图全裂
        h.insert(
            HeaderName::from_static("cross-origin-resource-policy"),
            HeaderValue::from_static("same-origin"),
        );
    }
    h.insert(
        HeaderName::from_static("x-permitted-cross-domain-policies"),
        HeaderValue::from_static("none"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    h.insert(
        HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("geolocation=(), microphone=(), camera=(), payment=()"),
    );
    h.insert(
        HeaderName::from_static("cross-origin-opener-policy"),
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        HeaderName::from_static("x-dns-prefetch-control"),
        HeaderValue::from_static("off"),
    );
    // CSP 在缓存页构造时烘进来。跟踪代码变更会触发缓存重建，
    // 所以这里读到的永远是和页面正文同一代际的 CSP。
    if let Ok(value) = HeaderValue::from_str(&csp_cell().load_full()) {
        h.insert(header::CONTENT_SECURITY_POLICY, value);
    }
    if secure() {
        h.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
}

/* ----------------------------- 压缩 ----------------------------- */

pub fn brotli_compress(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    let mut out = Vec::with_capacity(data.len() / 3 + 64);
    {
        // 质量 5 / 窗口 22：压缩比与耗时的平衡点
        let mut writer = brotli::CompressorWriter::new(&mut out, 8192, 5, 22);
        let _ = writer.write_all(data);
        let _ = writer.flush();
    }
    out
}

pub fn gzip_compress(data: &[u8]) -> Vec<u8> {
    use std::io::Write as _;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    let mut encoder = GzEncoder::new(Vec::with_capacity(data.len() / 3 + 64), Compression::new(6));
    let _ = encoder.write_all(data);
    encoder.finish().unwrap_or_default()
}

fn etag_of(data: &[u8]) -> String {
    // 用本文件里的 FastHasher 而不是 DefaultHasher：后者是 SipHash，
    // 每篇正文都要过一遍，改稿后的全量预热里这一项能占到肉眼可见的比例。
    // ETag 只用于协商，不做安全边界，抗碰撞强度按 64 位足够。
    let mut hasher = FastHasher::default();
    hasher.write(data);
    hasher.write_u64(data.len() as u64);
    format!("\"{:x}-{:x}\"", hasher.finish(), data.len())
}

/// HTTP-date（IMF-fixdate）。`Last-Modified` / `If-Modified-Since` 用的就是它。
/// 只在页面构建时算一次，烘进响应头模板，命中路径零开销。
fn http_date(ts: i64) -> String {
    use chrono::TimeZone;
    match chrono::Utc.timestamp_opt(ts, 0).single() {
        Some(dt) => dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string(),
        None => String::new(),
    }
}

fn pick_encoding(headers: &HeaderMap) -> &'static str {
    let raw = match headers.get(header::ACCEPT_ENCODING).and_then(|v| v.to_str().ok()) {
        Some(v) => v,
        None => return "identity",
    };
    // 浏览器实际发出来的就这几种，先做常数次比较，省掉 split 与浮点解析
    match raw.trim() {
        "gzip" => return "gzip",
        "br" => return "br",
        "identity" | "" => return "identity",
        "gzip, deflate" => return "gzip",
        "gzip, deflate, br" | "gzip, br" | "br, gzip" | "gzip, deflate, br, zstd" => return "br",
        _ => {}
    }

    // 完整解析：按 q 值取**偏好最高**的那个。
    // 旧写法只判断「出现过」，于是 `gzip;q=1.0, br;q=0.1` 也会选 br ——
    // 声明了偏好却被无视，慢的一方反而赢。
    let mut br_q = 0.0f32;
    let mut gzip_q = 0.0f32;
    let mut star_q = 0.0f32;
    for part in raw.split(',') {
        let mut pieces = part.trim().split(';');
        let name = pieces.next().unwrap_or("").trim();
        let mut q = 1.0f32;
        for attr in pieces {
            if let Some(v) = attr.trim().strip_prefix("q=") {
                q = v.parse().unwrap_or(1.0);
            }
        }
        if q <= 0.0 {
            continue;
        }
        match name {
            "br" => br_q = br_q.max(q),
            "gzip" => gzip_q = gzip_q.max(q),
            "*" => star_q = star_q.max(q),
            _ => {}
        }
    }
    let br = if br_q > 0.0 { br_q } else { star_q };
    let gzip = if gzip_q > 0.0 { gzip_q } else { star_q };
    // 打平时选 br：同样的内容它比 gzip 小一截
    if br > 0.0 && br >= gzip {
        "br"
    } else if gzip > 0.0 {
        "gzip"
    } else {
        "identity"
    }
}

fn if_none_match(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok())
}

/* --------------------------- 缓存页面 --------------------------- */

/// 短键快速哈希（FxHash 变体）。
/// 缓存键只有几十字节，SipHash 的抗碰撞强度在这里没有意义，
/// 而它的开销正好落在每一次请求上。
#[derive(Default, Clone, Copy)]
pub struct FastHash;

pub struct FastHasher(u64);

impl Default for FastHasher {
    #[inline]
    fn default() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mut h = self.0;
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            let v = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8]));
            h = (h.rotate_left(5) ^ v).wrapping_mul(K);
        }
        let mut tail: u64 = 0;
        for (i, b) in chunks.remainder().iter().enumerate() {
            tail |= (*b as u64) << (i * 8);
        }
        self.0 = (h.rotate_left(5) ^ tail).wrapping_mul(K);
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.write(&[n]);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

impl BuildHasher for FastHash {
    type Hasher = FastHasher;

    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher::default()
    }
}

pub struct CachedPage {
    pub etag: String,
    pub modified: i64,
    /// `Last-Modified` 的头部形态。以前 `modified` 只存不输出，
    /// 那套 `updated_at` 计算纯属白算，客户端也少了一层不依赖 ETag 的协商。
    last_modified: Option<HeaderValue>,
    /// 构建这份页面时站点的数据代际。改稿会 `bump_generation()`，
    /// 旧代际的页面在 `insert` 时被丢弃 —— 否则「请求在 clear 之前
    /// 拿到旧数据、渲染完才写回」会把刚发布的新内容覆盖成旧的。
    gen: u64,
    identity: Bytes,
    br: Bytes,
    gzip: Bytes,
    /// 太小的页面不做预压缩；此时必须回退 identity，否则会声明 gzip 却发原文
    compressed: bool,
    /// 三种编码下的完整响应头，构造时一次算好。
    /// 命中路径原本要做 4 次 `HeaderMap::insert`（每次哈希 + 值校验 + 可能的扩容），
    /// 现在只做一次 `HeaderMap::clone`（一次分配 + 连续拷贝）。
    /// 安全头也一并烘进来，省掉中间件每请求十几次插入。
    headers: [HeaderMap; 3],
    /// 304 的响应头（同样的安全头，但去掉 Content-Type/Content-Encoding）
    not_modified: HeaderMap,
}

/// 站点数据代际。每次改稿 / 清缓存 +1，旧代际的页面禁止写回缓存。
static GENERATION: AtomicU64 = AtomicU64::new(1);

#[inline]
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// 让所有正在构建中的旧页面失效。必须在重建索引**之前**调用。
#[inline]
pub fn bump_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::AcqRel) + 1
}

impl CachedPage {
    pub fn new(html: String, modified: i64, cache_control: &'static str) -> Self {
        Self::typed(html, modified, cache_control, "text/html; charset=utf-8")
    }

    /// 同 `new`，但允许指定 Content-Type（RSS / sitemap 这类非 HTML 响应）
    pub fn typed(
        html: String,
        modified: i64,
        cache_control: &'static str,
        content_type: &'static str,
    ) -> Self {
        let identity = Bytes::from(html.into_bytes());
        let compressed = identity.len() >= 1024;
        let (br, gzip) = if compressed {
            (Bytes::from(brotli_compress(&identity)), Bytes::from(gzip_compress(&identity)))
        } else {
            (identity.clone(), identity.clone())
        };
        let etag = etag_of(&identity);
        let etag_value = HeaderValue::from_str(&etag)
            .unwrap_or_else(|_| HeaderValue::from_static("\"0\""));
        // modified == 0 表示「没有可靠时间戳」（搜索页、robots 之类），此时不发 Last-Modified
        let last_modified = if modified > 0 {
            HeaderValue::from_str(&http_date(modified)).ok()
        } else {
            None
        };
        let doc = content_type.starts_with("text/html");
        let headers = {
            let build = |encoding: Option<&'static str>| {
                // 6 = Content-Type/ETag/Cache-Control/Vary + X-Content-Type-Options + 其余安全头
                let mut h = HeaderMap::with_capacity(12);
                h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
                h.insert(header::ETAG, etag_value.clone());
                h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
                h.insert(
                    header::VARY,
                    HeaderValue::from_static(if doc {
                        "Accept-Encoding, Cookie"
                    } else {
                        "Accept-Encoding"
                    }),
                );
                if let Some(e) = encoding {
                    h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(e));
                }
                if let Some(lm) = &last_modified {
                    h.insert(header::LAST_MODIFIED, lm.clone());
                }
                bake_security_headers(&mut h, doc);
                h
            };
            [build(None), build(Some("br")), build(Some("gzip"))]
        };
        // 304 不带正文，也不该带 Content-Encoding；安全头照样要有
        let not_modified = {
            let mut h = HeaderMap::with_capacity(12);
            h.insert(header::ETAG, etag_value.clone());
            h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
            if let Some(lm) = &last_modified {
                h.insert(header::LAST_MODIFIED, lm.clone());
            }
            bake_security_headers(&mut h, doc);
            h
        };
        Self {
            etag,
            modified,
            last_modified,
            gen: generation(),
            identity,
            br,
            gzip,
            compressed,
            headers,
            not_modified,
        }
    }

    pub fn respond(&self, headers: &HeaderMap) -> Response {
        self.respond_status(StatusCode::OK, headers)
    }

    pub fn respond_status(&self, status: StatusCode, headers: &HeaderMap) -> Response {
        if let Some(inm) = if_none_match(headers) {
            let clean = inm.trim().trim_start_matches("W/");
            if clean == self.etag {
                return self.not_modified_response();
            }
        } else if self.ims_matches(headers) {
            // 客户端没带 ETag、但回传了我们发的 Last-Modified：同样可以 304。
            // RFC 9110 规定 If-None-Match 优先，所以只在 INM 缺失时才看它。
            return self.not_modified_response();
        }

        let encoding = if self.compressed { pick_encoding(headers) } else { "identity" };
        let (body, tmpl) = match encoding {
            "br" => (self.br.clone(), &self.headers[1]),
            "gzip" => (self.gzip.clone(), &self.headers[2]),
            _ => (self.identity.clone(), &self.headers[0]),
        };

        let mut res = Response::new(Body::from(body));
        *res.status_mut() = status;
        *res.headers_mut() = tmpl.clone();
        res
    }

    /// `If-Modified-Since` 只做**逐字节精确匹配**。
    ///
    /// 客户端/反代回传的就是我们发出的那串 Last-Modified，比较字符串即可，
    /// 不需要在命中路径上解析日期（解析要建 `DateTime`、做时区换算）。
    /// 格式不同但语义相同的日期只会退化成 200 —— 少一次 304，永远不会错。
    fn ims_matches(&self, headers: &HeaderMap) -> bool {
        let Some(lm) = self.last_modified.as_ref() else {
            return false;
        };
        match headers
            .get(header::IF_MODIFIED_SINCE)
            .and_then(|v| v.to_str().ok())
        {
            Some(raw) => raw.trim().as_bytes() == lm.as_bytes(),
            None => false,
        }
    }

    #[inline]
    fn not_modified_response(&self) -> Response {
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::NOT_MODIFIED;
        *res.headers_mut() = self.not_modified.clone();
        res
    }
}

type PageMap = HashMap<String, Arc<CachedPage>, FastHash>;

/// 分片数。16 片意味着一次写入只需复制 1/16 的表，
/// 而读路径依然是「一次原子装载 + 一次哈希查找」，没有锁。
const CACHE_SHARDS: usize = 16;

/// singleflight 用的构建锁数量：按 key 取模，固定大小，
/// 不会像 `HashMap<String, Mutex>` 那样被随机键撑爆内存。
const BUILD_LOCKS: usize = 64;

struct Shard {
    map: arc_swap::ArcSwap<PageMap>,
    write: Mutex<()>,
    /// 命中计数按分片放：全局一个 AtomicU64 时，46k req/s 的每次命中
    /// 都要跨核抢同一条缓存行，反而成了新的串行点。
    hits: AtomicU64,
}

/// 读路径完全无锁：命中时只做一次原子装载 + 一次哈希查找。
/// 写路径（渲染新页面）按 key 分片串行化。
///
/// 早先是**一张表一把锁**：每次 insert 都把整张表 clone 一遍再换上去，
/// 缓存里几百个页面时一次渲染要多复制几百个 Arc，还把全部写者串成一队。
/// 分片之后复制量降到 1/16，不同分片之间也不再互相等待。
pub struct PageCache {
    shards: Box<[Shard]>,
    /// per-key singleflight：未命中时先按 key 拿构建锁，再双检缓存。
    /// 于是改稿 / 清缓存后涌进来的 N 个请求，只有一个真正渲染 + 压缩。
    /// 锁本身是普通 `std::sync::Mutex`（会阻塞当前线程），但整个
    /// miss 路径被 `block_in_place` 移交到 blocking 线程执行 —— 等待者
    /// 不会占住 tokio worker，2 worker 部署也不会被一个慢构建拖垮。
    build_locks: Box<[Mutex<()>]>,
    /// miss 很罕见，一个全局计数器就够了
    pub misses: AtomicU64,
}

impl PageCache {
    pub fn new() -> Arc<Self> {
        let shards: Vec<Shard> = (0..CACHE_SHARDS)
            .map(|_| Shard {
                map: arc_swap::ArcSwap::from_pointee(PageMap::default()),
                write: Mutex::new(()),
                hits: AtomicU64::new(0),
            })
            .collect();
        let build_locks: Vec<Mutex<()>> = (0..BUILD_LOCKS).map(|_| Mutex::new(())).collect();
        Arc::new(Self {
            shards: shards.into_boxed_slice(),
            build_locks: build_locks.into_boxed_slice(),
            misses: AtomicU64::new(0),
        })
    }

    #[inline]
    fn shard_of(&self, key: &str) -> &Shard {
        // 缓存键只有几十字节，且 `HashMap::get` 内部本来就会再算一次完整哈希。
        // 分片只需要「够散」而不需要抗碰撞，用首/尾字节 + 长度几次整数运算就够，
        // 省掉命中路径上一整轮 FxHash。
        let b = key.as_bytes();
        let mut x = b.len();
        if let Some(&first) = b.first() {
            x = x.wrapping_mul(31).wrapping_add(first as usize);
        }
        if let Some(&last) = b.last() {
            x = x.wrapping_mul(31).wrapping_add(last as usize);
        }
        &self.shards[x & (CACHE_SHARDS - 1)]
    }

    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| s.map.load().len()).sum()
    }

    /// 命中计数版本（对外服务）
    #[inline]
    pub fn get(&self, key: &str, headers: &HeaderMap) -> Option<Response> {
        // 先把 Arc 取出来再释放装载守卫，避免守卫在 respond 期间一直占着
        let shard = self.shard_of(key);
        let page = shard.map.load().get(key)?.clone();
        shard.hits.fetch_add(1, Ordering::Relaxed);
        Some(page.respond(headers))
    }

    /// singleflight 的锁：与分片表用同一套廉价 key 散列，只是取模不同。
    #[inline]
    fn build_lock(&self, key: &str) -> &Mutex<()> {
        let b = key.as_bytes();
        let mut x = b.len().wrapping_mul(131);
        for &c in b.iter().take(32) {
            x = x.wrapping_mul(33).wrapping_add(c as usize);
        }
        &self.build_locks[x & (BUILD_LOCKS - 1)]
    }

    /// 命中直接返回；未命中时同一个 key 只执行一次 `build`。
    /// 同步阻塞锁，但调用方（`cached`）会把这段放进 `block_in_place`，
    /// 所以等待发生在被移交的线程上，不占 tokio worker。
    /// 返回 `None` 表示构建失败（由调用方决定如何出错误页）。
    pub fn get_or_build<F>(&self, key: &str, headers: &HeaderMap, build: F) -> Option<Response>
    where
        F: FnOnce() -> Option<Arc<CachedPage>>,
    {
        if let Some(res) = self.get(key, headers) {
            return Some(res);
        }
        // 锁被污染时（构建线程 panic）照样继续，不能让一个 panic 卡死整个键
        let _guard = match self.build_lock(key).lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        // 双检：等锁的这段时间里，前一个构建者可能已经把页面放好了
        if let Some(res) = self.get(key, headers) {
            return Some(res);
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        let page = build()?;
        let res = page.respond(headers);
        self.insert(key.to_string(), page);
        Some(res)
    }

    /// 静默读取（404 这类不该计入命中率的页面）
    pub fn peek(&self, key: &str) -> Option<Arc<CachedPage>> {
        self.shard_of(key).map.load().get(key).cloned()
    }

    /// 写回缓存。**旧代际的页面一律丢弃**：一个请求可能在改稿前
    /// 拿到 `D_old`，渲染完才走到这里；此时新索引已经装好，把它写进去
    /// 就等于用旧内容覆盖新内容（而且会一直错到下次改稿）。
    /// 正常情况下 g 与当前代际相同，只多一次原子读。
    pub fn insert(&self, key: String, page: Arc<CachedPage>) {
        if page.gen != generation() {
            return;
        }
        let shard = self.shard_of(&key);
        let _guard = shard.write.lock();
        // 拿到写锁后再确认一次：等锁期间可能又改过稿
        if page.gen != generation() {
            return;
        }
        let mut next = (**shard.map.load()).clone();
        next.insert(key, page);
        shard.map.store(Arc::new(next));
    }

    /// 只有代际仍然有效时才写入（预热用：它在 blocking 线程里跑，
    /// 改稿恰好发生在预热中途时，剩余页面就不要再塞进去了）
    pub fn insert_if_current(&self, key: String, page: Arc<CachedPage>) -> bool {
        if page.gen != generation() {
            return false;
        }
        self.insert(key, page);
        true
    }

    pub fn clear(&self) {
        for shard in self.shards.iter() {
            let _guard = shard.write.lock();
            shard.map.store(Arc::new(PageMap::default()));
        }
    }

    pub fn stats(&self) -> (u64, u64, usize) {
        let hits = self
            .shards
            .iter()
            .map(|s| s.hits.load(Ordering::Relaxed))
            .sum();
        (hits, self.misses.load(Ordering::Relaxed), self.len())
    }
}

/* --------------------------- 搜索页缓存 --------------------------- */

/// 搜索页的键是访客随手输入的词，**不能**直接塞进 `PageCache`：
/// 那是无界的，一个爬虫换着关键词刷就能把内存顶到天花板。
/// 这里给一个固定容量、按 key 分片的近似 LRU。
///
/// 读路径与 `PageCache` 一样是「一次原子装载 + 一次哈希查找」：
/// 没有全局锁，也不在几百个词里线性找当前 key。旧实现每次命中都要
/// 拿全局 `Mutex` 并遍历 256 个词来维护淘汰顺序，46k req/s 下等于
/// 把所有搜索请求串到一把锁上，省下来的 CPU 又被锁竞争吃回去。
const SEARCH_SHARDS: usize = 16;

type SearchMap = HashMap<String, Arc<SearchEntry>, FastHash>;

struct SearchEntry {
    page: Arc<CachedPage>,
    /// 插入序号，淘汰时挑该分片里最早进来的。
    /// 刻意**不在读路径上更新热度**：那需要一次全局原子写，
    /// 46k req/s 下所有核会抢同一条缓存行，把无锁读的优势全赔进去。
    seq: u64,
}

struct SearchShard {
    map: arc_swap::ArcSwap<SearchMap>,
    write: Mutex<()>,
}

pub struct SearchCache {
    cap: usize,
    shards: Box<[SearchShard]>,
    /// 只在 put（缓存未命中）时递增，读路径完全不碰它
    seq: AtomicU64,
    /// 按 key 的构建锁。搜索 miss 要扫全库正文 + 渲染 + 双份压缩，
    /// 一个热搜词在清缓存后涌进 N 个并发请求时，只该有一个真干活。
    build_locks: Box<[Mutex<()>]>,
}

impl SearchCache {
    pub fn new(cap: usize) -> Self {
        let shards: Vec<SearchShard> = (0..SEARCH_SHARDS)
            .map(|_| SearchShard {
                map: arc_swap::ArcSwap::from_pointee(SearchMap::default()),
                write: Mutex::new(()),
            })
            .collect();
        let build_locks: Vec<Mutex<()>> = (0..BUILD_LOCKS).map(|_| Mutex::new(())).collect();
        Self {
            cap,
            shards: shards.into_boxed_slice(),
            seq: AtomicU64::new(0),
            build_locks: build_locks.into_boxed_slice(),
        }
    }

    #[inline]
    fn shard_of(&self, key: &str) -> &SearchShard {
        // 与 PageCache 同一套廉价散列：缓存键只有几十字节，只需「够散」
        let b = key.as_bytes();
        let mut x = b.len();
        if let Some(&first) = b.first() {
            x = x.wrapping_mul(31).wrapping_add(first as usize);
        }
        if let Some(&last) = b.last() {
            x = x.wrapping_mul(31).wrapping_add(last as usize);
        }
        &self.shards[x & (SEARCH_SHARDS - 1)]
    }

    #[inline]
    fn build_lock(&self, key: &str) -> &Mutex<()> {
        let b = key.as_bytes();
        let mut x = b.len().wrapping_mul(131);
        for &c in b.iter().take(32) {
            x = x.wrapping_mul(33).wrapping_add(c as usize);
        }
        &self.build_locks[x & (BUILD_LOCKS - 1)]
    }

    /// 命中：完全无锁、O(1)、零原子写。
    pub fn get(&self, key: &str, headers: &HeaderMap) -> Option<Response> {
        let entry = self.shard_of(key).map.load().get(key)?.clone();
        Some(entry.page.respond(headers))
    }

    /// singleflight 构建：同一个词并发只渲染一次。
    /// 同步阻塞锁，调用方负责放进 `block_in_place`，别占 tokio worker。
    pub fn get_or_build<F>(&self, key: &str, headers: &HeaderMap, build: F) -> Option<Response>
    where
        F: FnOnce() -> Option<Arc<CachedPage>>,
    {
        if let Some(res) = self.get(key, headers) {
            return Some(res);
        }
        let _guard = match self.build_lock(key).lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(res) = self.get(key, headers) {
            return Some(res);
        }
        let page = build()?;
        let res = page.respond(headers);
        self.put(key.to_string(), page);
        Some(res)
    }

    /// 写入只锁一个分片（1/16 的表），淘汰也只在这一片里做。
    /// 片内约 `cap/16` 项，扫描成本可忽略，而且只在 miss 时发生。
    pub fn put(&self, key: String, page: Arc<CachedPage>) {
        if page.gen != generation() {
            return;
        }
        let shard = self.shard_of(&key);
        let _guard = match shard.write.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let per = (self.cap / SEARCH_SHARDS).max(1);
        let mut next = (**shard.map.load()).clone();
        if !next.contains_key(&key) && next.len() >= per {
            let drop_n = next.len() - per + 1;
            let mut victims: Vec<(u64, String)> = next
                .iter()
                .map(|(k, v)| (v.seq, k.clone()))
                .collect();
            victims.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            for (_, k) in victims.iter().take(drop_n) {
                next.remove(k);
            }
        }
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        next.insert(key, Arc::new(SearchEntry { page, seq }));
        shard.map.store(Arc::new(next));
    }

    /// 改稿 / 手动清缓存时必须和 PageCache 一起清，
    /// 否则搜索结果会一直是旧内容，直到进程重启。
    pub fn clear(&self) {
        for shard in self.shards.iter() {
            let _guard = match shard.write.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            shard.map.store(Arc::new(SearchMap::default()));
        }
    }

    pub fn len(&self) -> usize {
        self.shards.iter().map(|s| s.map.load().len()).sum()
    }
}

/* ---------------------------- 静态资源 ---------------------------- */

/// 值得预压缩的资源类型：文本、脚本、样式、JSON、SVG、XML。
/// 图片 / 字体 / 音视频已经是压缩格式，再套一层只会白占内存。
fn is_compressible(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime.ends_with("json")
        || mime.ends_with("javascript")
        || mime.ends_with("xml")
        || mime.ends_with("svg+xml")
        || mime.ends_with("ld+json")
}

pub struct Asset {
    pub mime: String,
    pub etag: String,
    etag_value: HeaderValue,
    mime_value: HeaderValue,
    identity: Bytes,
    br: Bytes,
    gzip: Bytes,
    /// 小于阈值不预压缩；声明编码时必须与真实字节一致
    compressed: bool,
}

impl Asset {
    fn new(data: Vec<u8>, mime: String) -> Self {
        let identity = Bytes::from(data);
        // 只压真的能被压小的类型。图标、图片本身就是压缩格式，
        // 对它们同时留 brotli + gzip 两份副本，等于把 4.6 MB 的资源
        // 撑成 13 MB 常驻内存，压缩比还接近 1:1。
        let compressed = identity.len() >= 512 && is_compressible(&mime);
        let (br, gzip) = if compressed {
            (Bytes::from(brotli_compress(&identity)), Bytes::from(gzip_compress(&identity)))
        } else {
            (identity.clone(), identity.clone())
        };
        let etag = etag_of(&identity);
        Self {
            etag_value: HeaderValue::from_str(&etag)
                .unwrap_or_else(|_| HeaderValue::from_static("\"0\"")),
            mime_value: HeaderValue::from_str(&mime).unwrap_or_else(|_| {
                HeaderValue::from_static("application/octet-stream")
            }),
            etag,
            mime,
            identity,
            br,
            gzip,
            compressed,
        }
    }

    pub fn respond(&self, headers: &HeaderMap, immutable: bool) -> Response {
        if let Some(inm) = if_none_match(headers) {
            if inm.trim().trim_start_matches("W/") == self.etag {
                let mut res = Response::new(Body::empty());
                *res.status_mut() = StatusCode::NOT_MODIFIED;
                let h = res.headers_mut();
                h.reserve(2);
                h.insert(header::ETAG, self.etag_value.clone());
                h.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static(if immutable { "public, max-age=31536000, immutable" } else { "public, max-age=3600" }),
                );
                return res;
            }
        }
        let encoding = if self.compressed { pick_encoding(headers) } else { "identity" };
        let body = match encoding {
            "br" => self.br.clone(),
            "gzip" => self.gzip.clone(),
            _ => self.identity.clone(),
        };
        let mut res = Response::new(Body::from(body));
        let h = res.headers_mut();
        h.reserve(5);
        h.insert(header::CONTENT_TYPE, self.mime_value.clone());
        h.insert(header::ETAG, self.etag_value.clone());
        h.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(if immutable { "public, max-age=31536000, immutable" } else { "public, max-age=3600" }),
        );
        h.insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        if encoding != "identity" {
            h.insert(header::CONTENT_ENCODING, HeaderValue::from_static(encoding));
        }
        res
    }
}

pub struct Assets {
    map: HashMap<String, Asset>,
}

impl Assets {
    pub fn load(dir: &Path) -> Result<Self> {
        let mut map = HashMap::new();
        if dir.exists() {
            collect_assets(dir, dir, &mut map)?;
        }
        // 版本号由内容算出来：改完 CSS/JS 不再需要手改模板里的 `?v=412`。
        // 忘了改就是全站读者继续用旧样式（缓存一小时），排障时特别费时间。
        let _ = ASSET_VER.set((
            asset_version(&map, &["style.css", "app.js"]),
            asset_version(&map, &["admin.css", "admin.js"]),
        ));
        Ok(Self { map })
    }

    pub fn get(&self, path: &str) -> Option<&Asset> {
        self.map.get(path)
    }

    pub fn count(&self) -> usize {
        self.map.len()
    }
}

/// 静态资源版本号（内容哈希），供模板拼 `?v=`。
///
/// 两份：前台是 `style.css` + `app.js`，后台是 `admin.css` + `admin.js`。
/// 分开是因为前后台的缓存周期与发布节奏不同，混在一起等于每次改后台
/// 也把全站读者的样式缓存作废一次。
static ASSET_VER: OnceLock<(String, String)> = OnceLock::new();

/// FNV-1a。只要「内容变则值变」，不需要密码学性质。
fn asset_version(map: &HashMap<String, Asset>, names: &[&str]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for name in names {
        if let Some(asset) = map.get(*name) {
            for b in asset.identity.iter() {
                h ^= *b as u64;
                h = h.wrapping_mul(0x100_0000_01b3);
            }
        }
    }
    // 折成 8 位十六进制：URL 短，碰撞概率对「缓存失效」这个用途绰绰有余
    format!("{:08x}", (h ^ (h >> 32)) as u32)
}

/// 取版本号；`admin` 为真时返回后台那份。未初始化时回落到 `1`，
/// 保证模板（包括单测里直接构建的环境）永远拿得到可用的字符串。
fn asset_ver(admin: bool) -> String {
    match ASSET_VER.get() {
        Some((public, admin_ver)) => {
            if admin {
                admin_ver.clone()
            } else {
                public.clone()
            }
        }
        None => "1".to_string(),
    }
}

/// 某个资源对应的版本号，用于判断 URL 里的 `?v=` 是不是当前内容。
/// 非样式/脚本资源返回 `None`（它们不该被当成可长期缓存的目标）。
pub fn asset_ver_for(path: &str) -> Option<String> {
    match path {
        "style.css" | "app.js" => Some(asset_ver(false)),
        "admin.css" | "admin.js" => Some(asset_ver(true)),
        _ => None,
    }
}

fn collect_assets(root: &Path, dir: &Path, map: &mut HashMap<String, Asset>) -> Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_assets(root, &path, map)?;
            continue;
        }
        let rel = path
            .strip_prefix(root)?
            .to_string_lossy()
            .replace('\\', "/");
        let data = std::fs::read(&path)?;
        let mime = mime_guess::from_path(&path)
            .first_or_octet_stream()
            .to_string();
        map.insert(rel, Asset::new(data, mime));
    }
    Ok(())
}

/* ---------------------------- 模板 ---------------------------- */

/// 语言菜单的一项。`active` 由当前环境所属的语言决定。
#[derive(serde::Serialize)]
struct LangOption {
    code: &'static str,
    label: &'static str,
    short: &'static str,
    active: bool,
}

/// 一门语言一套模板环境：`t` 在环境里绑定到那门语言。
///
/// **按需构建**：八门语言一次性全编译，等于把八份模板 AST 常驻内存，
/// 而实际流量几乎只落在「站点默认语言 + 英文」上。改成 `OnceLock` 后
/// 预热构建两门，其余六门等第一次有人切换过去才编译，内存与启动时间都省下来。
pub struct Envs {
    /// 下标就是 `Lang::index()`
    slots: [OnceLock<Environment<'static>>; 8],
    dir: PathBuf,
}

impl Envs {
    pub fn of(&self, lang: crate::i18n::Lang) -> &Environment<'static> {
        self.slots[lang.index()].get_or_init(|| {
            build_env(&self.dir, lang)
                .unwrap_or_else(|e| panic!("模板环境构建失败 ({:?}): {e:#}", lang))
        })
    }
}

pub fn templates(dir: &PathBuf) -> Result<Envs> {
    // 启动时先验证目录，之后按需构建就不会再因路径问题失败
    if !dir.is_dir() {
        return Err(anyhow!("模板目录不存在: {}", dir.display()));
    }
    let slots: [OnceLock<Environment<'static>>; 8] = std::array::from_fn(|_| OnceLock::new());
    Ok(Envs { slots, dir: dir.clone() })
}

fn build_env(dir: &PathBuf, lang: crate::i18n::Lang) -> Result<Environment<'static>> {
    let mut env = Environment::new();
    let root = dir.clone();
    env.set_loader(move |name: &str| {
        let path = root.join(name);
        match std::fs::read_to_string(&path) {
            Ok(source) => Ok(Some(source)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(minijinja::Error::new(
                minijinja::ErrorKind::InvalidOperation,
                format!("读取模板 {name} 失败: {err}"),
            )),
        }
    });
    env.set_auto_escape_callback(|name| {
        if name.ends_with(".html") || name.ends_with(".xml") {
            AutoEscape::Html
        } else {
            AutoEscape::None
        }
    });
    env.set_undefined_behavior(UndefinedBehavior::Lenient);
    env.set_trim_blocks(true);
    env.set_lstrip_blocks(true);
    env.add_function("t", move |key: String| -> &'static str {
        crate::i18n::t(lang, &key)
    });
    env.add_global("lang", lang.code());
    env.add_global("lang_short", lang.short());
    // 语言菜单：每门语言自己的名字，当前这门打上 active
    let langs: Vec<minijinja::Value> = crate::i18n::Lang::ALL
        .iter()
        .map(|&l| {
            minijinja::Value::from_serialize(LangOption {
                code: l.code(),
                label: l.label(),
                short: l.short(),
                active: l == lang,
            })
        })
        .collect();
    env.add_global("langs", langs);
    // 静态资源版本：模板里 `?v={{ asset_ver }}`，改完 css/js 自动失效浏览器缓存
    env.add_global("asset_ver", asset_ver(false));
    env.add_global("admin_asset_ver", asset_ver(true));
    env.add_filter("striptags", |value: String| -> String {
        strip_tags(&value)
    });
    env.add_filter("plain", |value: String| -> String {
        // 先去标签，再把残留的 [文字](链接) 语法收敛成纯文字
        crate::markdown::plain_text(&strip_tags(&value))
    });
    env.add_filter("excerpt", |value: String, limit: usize| -> String {
        let chars: Vec<char> = value.chars().collect();
        if chars.len() <= limit {
            value
        } else {
            let mut out: String = chars[..limit].iter().collect();
            out.push('…');
            out
        }
    });
    Ok(env)
}

/// 去掉 HTML 标签，压缩空白，供 meta 描述使用
pub fn strip_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    let mut last_space = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                if !last_space {
                    out.push(' ');
                    last_space = true;
                }
            }
            _ if in_tag => {}
            c if c.is_whitespace() => {
                if !last_space && !out.is_empty() {
                    out.push(' ');
                    last_space = true;
                }
            }
            c => {
                out.push(c);
                last_space = false;
            }
        }
    }
    out.trim().to_string()
}

pub fn render(
    st: &AppState,
    lang: crate::i18n::Lang,
    name: &str,
    ctx: minijinja::Value,
) -> Result<String> {
    let template = st
        .env
        .of(lang)
        .get_template(name)
        .map_err(|e| anyhow!("模板 {name} 加载失败: {e}"))?;
    template
        .render(ctx)
        .map_err(|e| anyhow!("模板 {name} 渲染失败: {e}"))
}

/* ---------------------------- 响应构造 ---------------------------- */

/// **同步**函数：handler 里不出现 `.await`，future 状态机保持最小，
/// 命中路径与优化前完全一致（一次调用 + 一次无锁哈希查找）。
/// 只有 miss 时才用 `block_in_place` 把「等锁 + 渲染 + 压缩」整体
/// 移交到 blocking 线程：等待者不占 tokio worker，2 worker 也不会
/// 被一个慢构建拖垮。预热走 `cache_sync`，不经过这里。
pub fn cached(
    st: &AppState,
    key: &str,
    headers: &HeaderMap,
    build: impl FnOnce() -> Result<(String, i64, &'static str)>,
) -> Response {
    cached_typed(st, key, headers, "", build)
}

/// 同 `cached`，但允许指定 Content-Type（RSS / sitemap 这类非 HTML 响应）；
/// 传空串表示按 HTML 处理。
pub fn cached_typed(
    st: &AppState,
    key: &str,
    headers: &HeaderMap,
    content_type: &'static str,
    build: impl FnOnce() -> Result<(String, i64, &'static str)>,
) -> Response {
    if let Some(res) = st.cache.get(key, headers) {
        return res;
    }
    let built = tokio::task::block_in_place(|| {
        st.cache.get_or_build(key, headers, || match build() {
            Ok((html, modified, cache_control)) => {
                let page = if content_type.is_empty() {
                    CachedPage::new(html, modified, cache_control)
                } else {
                    CachedPage::typed(html, modified, cache_control, content_type)
                };
                Some(Arc::new(page))
            }
            Err(err) => {
                tracing::error!("渲染失败 {key}: {err:#}");
                None
            }
        })
    });
    match built {
        Some(res) => res,
        None => error_page(StatusCode::INTERNAL_SERVER_ERROR, "服务器内部错误"),
    }
}

/// 预热专用同步入口。`prewarm` 在 `spawn_blocking` 里单线程顺序跑，
/// 本来就没有并发，不需要 singleflight，更不该在 blocking 线程里碰异步锁。
/// 命中就跳过，未命中直接构建并写入。
pub fn cache_sync(
    cache: &PageCache,
    key: &str,
    build: impl FnOnce() -> Result<(String, i64, &'static str)>,
) {
    cache_sync_typed(cache, key, "", build)
}

/// 同上，允许指定 Content-Type（RSS / sitemap 预热用）。
pub fn cache_sync_typed(
    cache: &PageCache,
    key: &str,
    content_type: &'static str,
    build: impl FnOnce() -> Result<(String, i64, &'static str)>,
) {
    if cache.peek(key).is_some() {
        return;
    }
    match build() {
        Ok((html, modified, cache_control)) => {
            let page = if content_type.is_empty() {
                CachedPage::new(html, modified, cache_control)
            } else {
                CachedPage::typed(html, modified, cache_control, content_type)
            };
            cache.insert(key.to_string(), Arc::new(page));
        }
        Err(err) => tracing::error!("预热渲染失败 {key}: {err:#}"),
    }
}

pub fn html_response(html: String, cache_control: &'static str) -> Response {
    let mut res = Response::new(Body::from(html));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    res
}

pub fn error_page(status: StatusCode, message: &str) -> Response {
    error_page_lang(status, crate::i18n::Lang::Zh, message)
}

/// 错误页也分语言。样式走外置的 /assets/error.css——
/// 内联 <style> 在 style-src 'self' 的 CSP 下会被拦掉，页面会变成一篇裸文本。
pub fn error_page_lang(
    status: StatusCode,
    lang: crate::i18n::Lang,
    message: &str,
) -> Response {
    // 5xx 在这里留一行日志：这是唯一「知道真实原因」的地方，
    // 而它天然是冷路径（正常请求不会进来），不必在中间件里为每个
    // 命中请求多付一次 `Uri` 克隆。
    if status.is_server_error() {
        tracing::error!(target: "onpaper::http", status = status.as_u16(), "{message}");
    }
    let body = format!(
        "<!DOCTYPE html><html lang=\"{lang}\"><head><meta charset=\"utf-8\"><title>{code}</title>\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <link rel=\"stylesheet\" href=\"/assets/error.css\">\
         </head><body><main><h1>{code}</h1><p>{message}</p><a href=\"/\">{home}</a></main></body></html>",
        lang = lang.code(),
        code = status.as_u16(),
        home = crate::i18n::t(lang, "notfound.home"),
        // 消息即便当前全是常量也做一次转义：这条路径以后难免会带上动态内容
        message = escape_html(message)
    );
    let mut res = Response::new(Body::from(body));
    *res.status_mut() = status;
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/html; charset=utf-8"));
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn escape_html(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;

    fn accept(value: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_str(value).unwrap());
        h
    }

    #[test]
    fn tracking_origins_are_extracted_and_deduplicated() {
        let code = r#"<script defer src="https://umami.520613.xyz/script.js" data-website-id="e5ae59b9-bfc1-4933-9abe-839c1e7d72fb" data-api="https://umami.520613.xyz/api/send"></script>"#;
        let origins = super::tracking_origins(code);
        assert_eq!(origins, vec!["https://umami.520613.xyz".to_string()]);
    }

    #[test]
    fn tracking_origins_reject_inline_code_and_javascript_urls() {
        assert!(super::tracking_origins("<script>alert(1)</script>").is_empty());
        assert!(super::tracking_origins(r#"<script src="javascript:alert(1)"></script>"#).is_empty());
        assert!(super::tracking_origins(r#"<script src="https://evil.com/a?token=secret"></script>"#)
            == vec!["https://evil.com".to_string()]);
    }

    /// 导入文章的图在第三方图床上，CSP 必须放行外链图片；
    /// 但脚本、样式、连接仍只允许站内，不能因为图就整体放宽。
    #[test]
    fn csp_allows_remote_images_without_opening_scripts() {
        assert!(CSP.contains("img-src 'self' data: blob: https: http:"), "{CSP}");
        assert!(CSP.contains("script-src 'self';"), "{CSP}");
        assert!(CSP.contains("style-src 'self';"), "{CSP}");
        assert!(CSP.contains("connect-src 'self';"), "{CSP}");
    }

    /// 小资源不预压缩，绝不能声明 Content-Encoding（浏览器会 ERR_CONTENT_DECODING_FAILED）
    #[test]
    fn small_asset_never_claims_an_encoding() {
        let asset = Asset::new(b"(function(){})".to_vec(), "text/javascript".to_string());
        for ae in ["gzip", "br", "gzip, deflate, br"] {
            let res = asset.respond(&accept(ae), false);
            assert!(
                res.headers().get(header::CONTENT_ENCODING).is_none(),
                "AE={ae} 不该带 content-encoding"
            );
            assert_eq!(res.headers().get(header::VARY).unwrap(), "Accept-Encoding");
        }
    }

    #[tokio::test]
    async fn large_asset_body_matches_declared_encoding() {
        let raw = "<p>正文段落</p>".repeat(200).into_bytes();
        let asset = Asset::new(raw.clone(), "text/html".to_string());

        let plain = asset.respond(&accept("identity"), false);
        let plain_body = to_bytes(plain.into_body(), usize::MAX).await.unwrap();
        assert_eq!(&plain_body[..], &raw[..]);

        let gz = asset.respond(&accept("gzip"), false);
        assert_eq!(gz.headers().get(header::CONTENT_ENCODING).unwrap(), "gzip");
        let gz_body = to_bytes(gz.into_body(), usize::MAX).await.unwrap();
        let mut decoder = flate2::read::GzDecoder::new(&gz_body[..]);
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut decoder, &mut out).unwrap();
        assert_eq!(out, raw);
    }

    /// 极短页面走 CachedPage 也要回退 identity
    #[test]
    fn tiny_page_never_claims_an_encoding() {
        let page = CachedPage::new("ok".to_string(), 0, "no-cache");
        let res = page.respond(&accept("br"));
        assert!(res.headers().get(header::CONTENT_ENCODING).is_none());
    }

    /// 32 个请求同时撞上一个空缓存：只允许渲染一次。
    /// 旧实现没有 singleflight，这里会渲染 32 遍（含 32 次 brotli + gzip）。
    /// 阻塞锁的等待发生在 `block_in_place` 移交的线程上，不占 tokio worker。
    #[test]
    fn singleflight_builds_only_once_under_a_stampede() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use std::sync::Barrier;
        use std::time::Duration;

        const N: usize = 32;
        let cache = PageCache::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(Barrier::new(N));
        let mut handles = Vec::with_capacity(N);
        for _ in 0..N {
            let cache = cache.clone();
            let calls = calls.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                cache.get_or_build("index:1", &HeaderMap::new(), || {
                    calls.fetch_add(1, AtomicOrdering::SeqCst);
                    // 故意放大构建窗口，确保所有线程都撞进 miss 分支
                    std::thread::sleep(Duration::from_millis(25));
                    Some(Arc::new(CachedPage::new(
                        "<p>首页内容</p>".repeat(200),
                        0,
                        "public, max-age=60",
                    )))
                })
            }));
        }
        for h in handles {
            assert!(h.join().unwrap().is_some());
        }
        assert_eq!(calls.load(AtomicOrdering::SeqCst), 1);
        // 后续全部命中，miss 只记了一次
        assert_eq!(cache.misses.load(Ordering::Relaxed), 1);
    }

    /// 不同 key 不该全被同一把构建锁串成一队（64 把锁按 key 散列）。
    #[test]
    fn build_locks_are_spread_across_keys() {
        let cache = PageCache::new();
        let mut seen = std::collections::HashSet::new();
        for i in 0..128 {
            seen.insert(cache.build_lock(&format!("post:{i}")) as *const Mutex<()>);
        }
        assert!(seen.len() > 1, "所有 key 都落到同一把锁上了");
    }

    /// 预构建的头模板必须覆盖三种编码，且命中路径不再遗漏 Vary。
    #[test]
    fn header_templates_cover_all_encodings() {
        let page = CachedPage::new("<p>正文</p>".repeat(200), 0, "public, max-age=60");
        for (enc, expect) in [("identity", None), ("br", Some("br")), ("gzip", Some("gzip"))] {
            let res = page.respond(&accept(enc));
            let h = res.headers();
            assert_eq!(h.get(header::CONTENT_TYPE).unwrap(), "text/html; charset=utf-8");
            // HTML 页面正文随语言变化（Cookie），Vary 必须带上 Cookie
            assert_eq!(h.get(header::VARY).unwrap(), "Accept-Encoding, Cookie");
            assert_eq!(h.get(header::CACHE_CONTROL).unwrap(), "public, max-age=60");
            assert!(h.get(header::ETAG).is_some());
            assert_eq!(h.get(header::CONTENT_ENCODING).map(|v| v.to_str().unwrap()), expect);
            // 安全头已经烘进模板：命中路径不再依赖中间件逐个 insert
            assert_eq!(h.get(header::X_CONTENT_TYPE_OPTIONS).unwrap(), "nosniff");
            assert_eq!(h.get(header::X_FRAME_OPTIONS).unwrap(), "SAMEORIGIN");
            assert!(h.get(header::CONTENT_SECURITY_POLICY).is_some());
        }
    }

    /// 非 HTML（RSS / sitemap）的 Vary 只该有 Accept-Encoding：
    /// 它们不随 Cookie 变，多写一个 Cookie 会让 CDN 白白分叉。
    #[test]
    fn non_html_vary_omits_cookie() {
        let page = CachedPage::typed(
            "<rss/>".repeat(300),
            0,
            "public, max-age=600",
            "application/rss+xml; charset=utf-8",
        );
        let res = page.respond(&accept("gzip"));
        assert_eq!(res.headers().get(header::VARY).unwrap(), "Accept-Encoding");
        // 安全头照样要有
        assert!(res.headers().get(header::X_FRAME_OPTIONS).is_some());
    }

    /// 旧代际的页面绝不能写回缓存：改稿前拿到的数据渲染完时，
    /// 新索引可能已经装好了，写进去就是把新内容覆盖成旧的。
    #[test]
    fn stale_generation_never_lands_in_cache() {
        let cache = PageCache::new();
        let stale_gen = generation();
        let page = Arc::new(CachedPage::new("<p>旧内容</p>".to_string(), 0, "public, max-age=60"));
        // 先放入当前代际，确认能命中
        cache.insert("post:x".to_string(), page.clone());
        assert!(cache.peek("post:x").is_some());

        // 换代际后，同代际的新页能进，旧代际的进不来
        bump_generation();
        let mut old_page = CachedPage::new("<p>更旧</p>".to_string(), 0, "public, max-age=60");
        old_page.gen = stale_gen;
        cache.insert("post:y".to_string(), Arc::new(old_page));
        assert!(cache.peek("post:y").is_none(), "旧代际的页面被写进了缓存");

        let fresh = Arc::new(CachedPage::new("<p>新内容</p>".to_string(), 0, "public, max-age=60"));
        cache.insert("post:z".to_string(), fresh);
        assert!(cache.peek("post:z").is_some());

        // 搜索缓存同样受代际约束
        let sc = SearchCache::new(64);
        let mut stale = CachedPage::new("<p>旧搜索</p>".to_string(), 0, "no-store");
        stale.gen = stale_gen;
        sc.put("q:zh:旧".to_string(), Arc::new(stale));
        assert_eq!(sc.len(), 0);
    }

    /// q 值是「偏好」，不是「出现过」。旧实现只要出现过 br 就选 br，
    /// 于是 `gzip;q=1.0, br;q=0.1` 也会被无视偏好压成 br。
    #[test]
    fn honours_quality_values() {
        assert_eq!(pick_encoding(&accept("gzip;q=1.0, br;q=0.2")), "gzip");
        assert_eq!(pick_encoding(&accept("br;q=0.2, gzip;q=1.0")), "gzip");
        assert_eq!(pick_encoding(&accept("br;q=1.0, gzip;q=0.2")), "br");
        assert_eq!(pick_encoding(&accept("br;q=0, gzip")), "gzip");
        assert_eq!(pick_encoding(&accept("br;q=0")), "identity");
        assert_eq!(pick_encoding(&accept("*")), "br");
        // 浏览器真实发出来的那几种走快路径
        assert_eq!(pick_encoding(&accept("gzip, deflate, br")), "br");
        assert_eq!(pick_encoding(&accept("gzip, deflate")), "gzip");
        assert_eq!(pick_encoding(&accept("identity")), "identity");
    }

    /// 改稿 / 手动清缓存时，搜索缓存必须和 PageCache 一起清干净：
    /// 清之前能命中，清之后所有分片都空。旧实现没有 clear()，
    /// 结果会一直吐旧搜索结果到进程重启。
    #[test]
    fn search_cache_clear_empties_every_shard() {
        let c = SearchCache::new(256);
        for i in 0..64 {
            c.put(
                format!("q:zh:term{i}"),
                Arc::new(CachedPage::new(format!("<p>{i}</p>"), 0, "no-store")),
            );
        }
        assert!(c.len() > 0);
        assert!(c.get("q:zh:term0", &HeaderMap::new()).is_some());
        c.clear();
        assert_eq!(c.len(), 0);
        assert!(c.get("q:zh:term0", &HeaderMap::new()).is_none());
    }

    /// 爬虫换着关键词刷也顶不穿：每个分片独立封顶。
    #[test]
    fn search_cache_stays_bounded_under_key_flood() {
        let c = SearchCache::new(256);
        for i in 0..1000 {
            c.put(
                format!("q:en:word{i}"),
                Arc::new(CachedPage::new("<p>x</p>".to_string(), 0, "no-store")),
            );
        }
        assert!(c.len() <= 256, "实际条目 {}", c.len());
    }

    /// 命中路径不碰互斥量，连续读同一词不会互相影响。
    #[test]
    fn search_cache_hits_are_independent_and_lock_free() {
        let c = SearchCache::new(64);
        c.put(
            "q:zh:a".to_string(),
            Arc::new(CachedPage::new("<p>A</p>".to_string(), 0, "no-store")),
        );
        for _ in 0..200 {
            assert!(c.get("q:zh:a", &HeaderMap::new()).is_some());
        }
        assert!(c.get("q:zh:missing", &HeaderMap::new()).is_none());
    }

    /// 把「搜索缓存读路径」的提升量化成不受机器负载影响的硬数字：
    /// 旧实现是全局 Mutex + 在 256 个词里线性找 key + 队列搬动，
    /// 新实现是 16 分片无锁读。32 线程并发读，两边各跑两轮取最好。
    #[test]
    /// 图片/字体不预压缩：它们已经是压缩格式，留两份副本只是白占内存。
    #[test]
    fn only_text_like_assets_are_precompressed() {
        assert!(super::is_compressible("text/css; charset=utf-8"));
        assert!(super::is_compressible("application/javascript"));
        assert!(super::is_compressible("application/json"));
        assert!(super::is_compressible("image/svg+xml"));
        assert!(!super::is_compressible("image/png"));
        assert!(!super::is_compressible("image/jpeg"));
        assert!(!super::is_compressible("image/webp"));
        assert!(!super::is_compressible("font/woff2"));
        assert!(!super::is_compressible("application/octet-stream"));
    }

    fn search_cache_read_scales_without_a_global_lock() {
        use std::collections::VecDeque;
        use std::time::Instant;

        const THREADS: usize = 32;
        const PER: usize = 20_000;

        // 旧算法：一张表、一把锁、命中后在队列里线性扫一遍
        struct Old {
            inner: Mutex<(VecDeque<String>, HashMap<String, Arc<String>, FastHash>)>,
        }
        let mut order = VecDeque::new();
        let mut map: HashMap<String, Arc<String>, FastHash> = HashMap::default();
        for i in 0..256 {
            let k = format!("q:zh:term{i}");
            order.push_back(k.clone());
            map.insert(k, Arc::new("x".to_string()));
        }
        let old = Arc::new(Old { inner: Mutex::new((order, map)) });

        // 新实现：分片 arc-swap，读路径只做一次装载 + 一次哈希查找
        let new = Arc::new(SearchCache::new(256));
        for i in 0..256 {
            new.put(
                format!("q:zh:term{i}"),
                Arc::new(CachedPage::new("<p>x</p>".to_string(), 0, "no-store")),
            );
        }

        let run_old = || {
            let t = Instant::now();
            let mut hs = Vec::with_capacity(THREADS);
            for _ in 0..THREADS {
                let o = old.clone();
                hs.push(std::thread::spawn(move || {
                    for n in 0..PER {
                        let key = format!("q:zh:term{}", n & 255);
                        let mut g = o.inner.lock().unwrap();
                        let (order, map) = &mut *g;
                        if map.get(&key).is_some() {
                            if let Some(pos) = order.iter().position(|k| k == &key) {
                                if let Some(k) = order.remove(pos) {
                                    order.push_back(k);
                                }
                            }
                        }
                    }
                }));
            }
            for h in hs { h.join().unwrap(); }
            t.elapsed().as_secs_f64()
        };
        let run_new = || {
            let t = Instant::now();
            let mut hs = Vec::with_capacity(THREADS);
            for _ in 0..THREADS {
                let nw = new.clone();
                hs.push(std::thread::spawn(move || {
                    for n in 0..PER {
                        let key = format!("q:zh:term{}", n & 255);
                        let _ = nw.shard_of(&key).map.load().get(&key).cloned();
                    }
                }));
            }
            for h in hs { h.join().unwrap(); }
            t.elapsed().as_secs_f64()
        };

        let (o, n) = (run_old().min(run_old()), run_new().min(run_new()));
        println!(
            "搜索缓存读 {} 线程 × {} 次：旧 {:.3}s / 新 {:.3}s → {:.1}×",
            THREADS, PER, o, n, o / n
        );
        assert!(n < o * 2.0, "分片无锁读不应比全局锁更慢");
    }

    /// `modified` 以前只存不输出，那套 `updated_at` 计算纯属白算。
    /// 现在必须真的写进 Last-Modified，并在客户端回传时给出 304。
    #[test]
    fn last_modified_is_emitted_and_honoured() {
        let page = CachedPage::new(
            "<p>正文</p>".to_string(),
            1_700_000_000,
            "public, max-age=60",
        );
        let res = page.respond(&HeaderMap::new());
        let lm = res
            .headers()
            .get(header::LAST_MODIFIED)
            .expect("响应必须带 Last-Modified")
            .clone();
        assert_eq!(lm.to_str().unwrap(), "Tue, 14 Nov 2023 22:13:20 GMT");

        // 客户端原样回传 → 304
        let mut h = HeaderMap::new();
        h.insert(header::IF_MODIFIED_SINCE, lm);
        assert_eq!(page.respond(&h).status(), StatusCode::NOT_MODIFIED);

        // 时间不同 → 老实回 200（宁可少一次 304，也不能给错内容）
        let mut h2 = HeaderMap::new();
        h2.insert(
            header::IF_MODIFIED_SINCE,
            HeaderValue::from_static("Wed, 15 Nov 2023 00:00:00 GMT"),
        );
        assert_eq!(page.respond(&h2).status(), StatusCode::OK);
    }

    /// If-None-Match 优先于 If-Modified-Since（RFC 9110）。
    #[test]
    fn etag_wins_over_modified_since() {
        let page = CachedPage::new("<p>正文</p>".to_string(), 1_700_000_000, "public, max-age=60");
        let mut h = HeaderMap::new();
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("\"nope\""));
        h.insert(
            header::IF_MODIFIED_SINCE,
            HeaderValue::from_static("Tue, 14 Nov 2023 22:13:20 GMT"),
        );
        // ETag 对不上就该回 200，不能因为时间戳撞上就 304
        assert_eq!(page.respond(&h).status(), StatusCode::OK);
    }

    /// 没有可靠时间戳的页面（搜索页、robots）不发 Last-Modified。
    #[test]
    fn last_modified_absent_when_unknown() {
        let page = CachedPage::new("<p>搜索</p>".to_string(), 0, "no-store");
        assert!(page
            .respond(&HeaderMap::new())
            .headers()
            .get(header::LAST_MODIFIED)
            .is_none());
    }
}
