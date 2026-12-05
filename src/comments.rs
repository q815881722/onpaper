//! 访客评论：前台异步接口 + 后台审核。
//!
//! 设计原则：
//! 1. **不碰文章页缓存**。文章页只多一个空容器，评论由 `app.js` 单独拉
//!    `/api/comments/{post_id}`；命中路径的 handler、缓存键、预热全部不变。
//! 2. **内容一律纯文本**。服务端不渲染任何标记，前端用 `textContent` 写 DOM，
//!    链接属性只允许 http(s)，从源头掐断 XSS。
//! 3. **审核默认开启**。新评论进 pending，站长在后台放行后才公开。
//! 4. **限流 + 蜜罐**。接口走独立的 RateLimiter，撞到就 429；
//!    机器人填了隐藏字段直接静默丢弃。

use std::net::IpAddr;
use std::time::Duration;

use axum::extract::{ConnectInfo, Path, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::guard::{self, RateLimiter};
use crate::model::{Comment, Link};
use crate::{security, AppState};

/// 评论提交限速：每 IP 10 分钟最多 5 条。与全站 shield 分开，
/// 避免调大评论额度时把整站限流一起放松。
static SUBMIT_LIMIT: std::sync::OnceLock<RateLimiter> = std::sync::OnceLock::new();

fn submit_limiter() -> &'static RateLimiter {
    SUBMIT_LIMIT.get_or_init(|| RateLimiter::new(5, Duration::from_secs(600)))
}

/// 评论列表限流：每 (IP, 文章) 每分钟 120 次，分片与全站额度独立。
///
/// **必须按文章分桶，不能只按 IP**：校园网、公司出口、运营商 CGNAT 后面
/// 几十个读者共用一个公网 IP，纯 IP 分桶等于让整栋楼共享 120 次/分钟，
/// 超过就直接返回 429、评论区一片空白。按文章分桶后，只有「同一个人
/// 反复刷同一篇文章」才会被拦，正常读者几乎不可能撞上。
static LIST_LIMIT: std::sync::OnceLock<RateLimiter> = std::sync::OnceLock::new();

/// 列表额度键：IP 桶号再和文章 id 混一次。用它自己的限速器，
/// 与全站 `bucket_of` 的键空间互不影响。
fn list_bucket(ip: IpAddr, post_id: &str) -> u64 {
    let mut h = guard::bucket_of(ip) ^ 0xa076_1d64_78bd_642f;
    for b in post_id.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn list_limiter() -> &'static RateLimiter {
    LIST_LIMIT.get_or_init(|| {
        // 与全站额度同一套运维方式：ONPAPER_RATE_COMMENTS，默认 120 次/分钟。
        let limit = std::env::var("ONPAPER_RATE_COMMENTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(120);
        RateLimiter::new(limit, Duration::from_secs(60))
    })
}

fn json_response(status: StatusCode, value: serde_json::Value) -> Response {
    let mut res = (status, Json(value)).into_response();
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn ip_of(headers: &HeaderMap, addr: IpAddr, st: &AppState) -> String {
    guard::real_ip(headers, std::net::SocketAddr::new(addr, 0), st.cfg.trust_proxy, st.cfg.trusted_hops)
        .to_string()
}

/// IP 脱敏：保留前三段 / 前两段，够站长识别刷子，又不落到公网日志里。
fn mask_ip(ip: &str) -> String {
    if let Ok(addr) = ip.parse::<std::net::IpAddr>() {
        match addr {
            IpAddr::V4(v) => {
                let o = v.octets();
                format!("{}.{}.x.x", o[0], o[1])
            }
            IpAddr::V6(v) => {
                let s = v.to_string();
                s.chars().take(10).collect::<String>() + "…"
            }
        }
    } else {
        "unknown".to_string()
    }
}

#[derive(Debug, Deserialize)]
pub struct CommentForm {
    #[serde(default)]
    pub post_id: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub website: String,
    #[serde(default)]
    pub content: String,
    /// 蜜罐：正常用户看不到也不会填，填了就是机器人
    #[serde(default)]
    pub contact: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Serialize)]
pub struct PublicComment {
    pub id: String,
    pub author: String,
    pub website: String,
    pub content: String,
    pub date_text: String,
}

/// 前台读取：只返回已审核评论，按时间正序。
pub async fn list(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Path(post_id): Path<String>,
) -> Response {
    let lang = crate::i18n::from_headers(&headers, &st.data.load().settings.language);
    // 只允许真实存在的已发布文章，避免拿评论接口枚举任意 id
    {
        let data = st.data.load();
        if data.live_post_by_id(&post_id).is_none() {
            return json_response(StatusCode::NOT_FOUND, json!({"error": "not found"}));
        }
    }
    // 列表自带一档只读额度。全站 shield 现在只豁免提交，这里再收一道，
    // 免得一篇文章被脚本按秒刷。
    let ip = ip_of(&headers, addr.ip(), &st);
    let ip_key = ip.parse().unwrap_or(std::net::IpAddr::from([0, 0, 0, 0]));
    if let Err(secs) = list_limiter().check(list_bucket(ip_key, &post_id)) {
        return json_response(StatusCode::TOO_MANY_REQUESTS, json!({"error": "rate", "retry_after": secs}));
    }
    if !st.data.load().settings.comments_enabled {
        return json_response(StatusCode::OK, json!({"enabled": false, "comments": []}));
    }
    let mut comments = match st.store.comments_for_post(&post_id) {
        Ok(all) => all.into_iter().filter(|c| c.is_approved()).collect::<Vec<_>>(),
        Err(err) => {
            tracing::error!("读取评论失败: {err:#}");
            return json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "internal"}));
        }
    };
    comments.sort_by_key(|c| c.created_at);
    // 取**最新**的 300 条，再恢复正序。
    // 以前这里是 `take(300)`：索引本身按时间升序，取头部等于永远只给
    // 前 300 条，热门文章一过 300 条，新评论就再也进不了列表 ——
    // 访客看到的是三年前的对话，写完的新评论像被吞了。
    let out: Vec<PublicComment> = latest_n(comments, 300)
        .into_iter()
        .map(|c| PublicComment {
            id: c.id,
            author: c.author,
            website: safe_website(&c.website),
            content: c.content,
            date_text: crate::util::fmt_date(c.created_at, lang).to_string(),
        })
        .collect();
    let mut res = json_response(
        StatusCode::OK,
        json!({"enabled": true, "moderation": st.data.load().settings.comments_moderation, "comments": out}),
    );
    // 游客没有会话，双提交 CSRF 需要一个可读令牌。加载评论列表时顺带下发，
    // 不写进文章页缓存（那个响应对所有访客共享，烘一个令牌等于没保护）。
    // 已登录用户绝不能覆盖：他们的 op_csrf 必须等于 session.csrf。
    let has_session = security::cookie_str(&headers, security::SESSION_COOKIE)
        .map(|t| st.sessions.get(t).is_some())
        .unwrap_or(false);
    if !has_session && security::cookie_str(&headers, security::CSRF_COOKIE).is_none() {
        let token = security::random_hex(16);
        res.headers_mut().append(
            header::SET_COOKIE,
            security::cookie_header(security::CSRF_COOKIE, &token, 86400, false, st.is_secure(&headers)),
        );
    }
    res
}

/// 取最新的 `limit` 条，仍然按时间正序返回。
///
/// 入参必须已经按 `created_at` 升序排好（索引本身就是这个顺序）。
/// 列表是「最新 300 条」，不是「前 300 条」—— 两者的差别只在热门文章
/// 上暴露，正是那种文章最不该让新评论消失。
fn latest_n(comments: Vec<Comment>, limit: usize) -> Vec<Comment> {
    let skip = comments.len().saturating_sub(limit);
    comments.into_iter().skip(skip).collect()
}

/// 外链只接受 http(s)，其余一律去掉，防止 `javascript:` 进 href。
fn safe_website(raw: &str) -> String {
    let s = raw.trim();
    if s.starts_with("https://") || s.starts_with("http://") {
        if s.len() <= 200 {
            return s.to_string();
        }
    }
    String::new()
}

/// 提交评论。游客用双提交 CSRF：GET 页面时下发 `op_csrf` Cookie，
/// JS 从 Cookie 读出放进表单；同源脚本才有读 Cookie 的权限。
pub async fn submit(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<CommentForm>,
) -> Response {
    let ip = ip_of(&headers, addr.ip(), &st);
    // 一、蜜罐 + 必填
    if !form.contact.trim().is_empty() {
        // 静默成功：机器人以为发上了，实际什么都没写
        return json_response(StatusCode::OK, json!({"ok": true}));
    }
    // 二、限流
    if let Err(secs) = submit_limiter().check(guard::bucket_of(ip.parse().unwrap_or(std::net::IpAddr::from([0, 0, 0, 0])))) {
        tracing::warn!(target: "security", %ip, "评论提交被限速");
        return json_response(StatusCode::TOO_MANY_REQUESTS, json!({"error": "rate", "retry_after": secs}));
    }
    // 三、目标文章必须存在且已发布
    {
        let data = st.data.load();
        if data.live_post_by_id(&form.post_id).is_none() {
            return json_response(StatusCode::NOT_FOUND, json!({"error": "not found"}));
        }
        if !data.settings.comments_enabled {
            return json_response(StatusCode::FORBIDDEN, json!({"error": "disabled"}));
        }
    }
    // 四、CSRF 双提交（未登录游客没有会话，读 op_csrf Cookie）
    let expected = security::cookie_str(&headers, security::CSRF_COOKIE).unwrap_or("");
    if expected.is_empty() || !security::constant_time_eq(expected, &form._csrf) {
        tracing::warn!(target: "security", %ip, "评论 CSRF 校验失败");
        return json_response(StatusCode::FORBIDDEN, json!({"error": "csrf"}));
    }
    // 五、字段长度与内容清洗：不渲染 HTML，只做空白归一
    let author = form.author.trim();
    let content = form.content.trim();
    if author.is_empty() || author.len() > 32 || content.len() < 2 || content.len() > 2000 {
        return json_response(StatusCode::BAD_REQUEST, json!({"error": "invalid"}));
    }
    let website = safe_website(&form.website);
    let now = crate::util::now_secs();
    let comment = Comment {
        id: crate::store::new_id(),
        post_id: form.post_id.clone(),
        author: crate::render::strip_tags(author).chars().take(32).collect(),
        website,
        content: normalize_text(content),
        created_at: now,
        status: if st.data.load().settings.comments_moderation {
            "pending".to_string()
        } else {
            "approved".to_string()
        },
        ip_masked: mask_ip(&ip),
    };
    if comment.author.trim().is_empty() || comment.content.trim().is_empty() {
        return json_response(StatusCode::BAD_REQUEST, json!({"error": "invalid"}));
    }
    if let Err(err) = st.store.put_comment(&comment) {
        tracing::error!("保存评论失败: {err:#}");
        return json_response(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": "internal"}));
    }
    let needs_moderation = comment.is_pending();
    json_response(
        StatusCode::OK,
        json!({"ok": true, "pending": needs_moderation}),
    )
}

/// 把换行收敛成 `\n`、压掉连续空白；不做任何 HTML 渲染。
/// 先剥掉所有标签再存：前端虽然用 textContent 已经安全，
/// 但 API 消费者可能把 content 当 HTML 渲染，服务端这一层不能省。
fn normalize_text(raw: &str) -> String {
    let raw = crate::render::strip_tags(raw);
    let mut out = String::with_capacity(raw.len());
    let mut newline = false;
    for ch in raw.chars() {
        match ch {
            '\r' => continue,
            '\n' => {
                if !newline {
                    out.push('\n');
                    newline = true;
                }
            }
            '\t' => out.push(' '),
            c if c.is_control() => continue,
            c => {
                out.push(c);
                newline = false;
            }
        }
    }
    out.chars().take(2000).collect()
}

/* ------------------------------ 后台 ------------------------------ */

/// 后台_batch：审核 / 屏蔽 / 删除。
#[derive(Debug, Deserialize)]
pub struct ModerateForm {
    #[serde(default)]
    pub ids: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub _csrf: String,
}

pub fn moderate(st: &AppState, headers: &HeaderMap, form: &ModerateForm) -> Result<(), StatusCode> {
    // 后台 CSRF 与文章保存同源：已登录时只认 session.csrf
    let token = security::cookie_str(headers, security::SESSION_COOKIE)
        .and_then(|t| st.sessions.get(t))
        .and_then(|s| if s.csrf.is_empty() { None } else { Some(s.csrf) })
        .or_else(|| security::cookie_str(headers, security::CSRF_COOKIE).map(|s| s.to_string()))
        .unwrap_or_default();
    if token.is_empty() || !security::constant_time_eq(&token, &form._csrf) {
        return Err(StatusCode::FORBIDDEN);
    }
    let ids: Vec<String> = form
        .ids
        .split(',')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && s.len() <= 64)
        .take(200)
        .map(|s| s.to_string())
        .collect();
    let result = match form.action.as_str() {
        "approve" => st.store.set_comment_status(&ids, "approved"),
        "spam" => st.store.set_comment_status(&ids, "spam"),
        "delete" => {
            let mut n = 0;
            for id in &ids {
                if st.store.delete_comment(id).unwrap_or(false) {
                    n += 1;
                }
            }
            Ok(n)
        }
        _ => return Err(StatusCode::BAD_REQUEST),
    };
    match result {
        Ok(_) => Ok(()),
        Err(err) => {
            tracing::error!("审核评论失败: {err:#}");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

/* ------------------------------ 友链 ------------------------------ */

#[derive(Debug, Serialize)]
pub struct PublicLink {
    pub name: String,
    pub url: String,
    pub description: String,
    pub logo: String,
}

/// 后台保存友链时的输入清洗：只接受站内相对路径或 http(s)。
pub fn clean_link_url(raw: &str) -> String {
    let s = raw.trim();
    if s.starts_with('/') && !s.starts_with("//") {
        return s.chars().take(300).collect();
    }
    if s.starts_with("https://") || s.starts_with("http://") {
        return s.chars().take(300).collect();
    }
    String::new()
}

pub fn public_links(st: &AppState) -> Vec<PublicLink> {
    let mut links: Vec<Link> = match st.store.all_links() {
        Ok(all) => all.into_iter().filter(|l| l.enabled).collect(),
        Err(_) => return Vec::new(),
    };
    links.sort_by(|a, b| a.sort.cmp(&b.sort).then(a.created_at.cmp(&b.created_at)));
    links
        .into_iter()
        .map(|l| PublicLink {
            name: crate::render::strip_tags(&l.name),
            url: clean_link_url(&l.url),
            description: crate::render::strip_tags(&l.description),
            logo: clean_link_url(&l.logo),
        })
        .filter(|l| !l.url.is_empty())
        .collect()
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Comment;

    fn comment(id: &str, ts: i64, post: &str) -> Comment {
        Comment {
            id: id.to_string(),
            post_id: post.to_string(),
            author: "a".to_string(),
            website: String::new(),
            content: format!("c{ts}"),
            created_at: ts,
            status: "approved".to_string(),
            ip_masked: String::new(),
        }
    }

    /// 热门文章超过上限时，留下的必须是**最新**的那批，且仍是正序。
    #[test]
    fn list_keeps_the_newest_comments() {
        let all: Vec<Comment> = (0..305).map(|i| comment(&format!("c{i}"), i, "p1")).collect();
        let kept = latest_n(all, 300);
        assert_eq!(kept.len(), 300);
        assert_eq!(kept.first().map(|c| c.created_at), Some(5));
        assert_eq!(kept.last().map(|c| c.created_at), Some(304));
        // 正序不受影响：前端依赖这个顺序追加 DOM
        assert!(kept.windows(2).all(|w| w[0].created_at <= w[1].created_at));
    }

    /// 不足上限时一条都不能丢（尤其是只有零星几条的新站）。
    #[test]
    fn list_keeps_everything_below_the_cap() {
        let all: Vec<Comment> = (0..3).map(|i| comment(&format!("c{i}"), i, "p1")).collect();
        assert_eq!(latest_n(all, 300).len(), 3);
        assert!(latest_n(Vec::new(), 300).is_empty());
    }

    /// 列表额度按 (IP, 文章) 分桶：同一篇文章同一来源继续共用计数，
    /// 换一篇就是新桶 —— 否则 CGNAT 后面几十个读者会互相挤掉额度。
    #[test]
    fn list_bucket_separates_posts_and_sources() {
        let ip: IpAddr = "203.0.113.9".parse().unwrap();
        let other: IpAddr = "203.0.113.10".parse().unwrap();
        assert_eq!(list_bucket(ip, "post-a"), list_bucket(ip, "post-a"));
        assert_ne!(list_bucket(ip, "post-a"), list_bucket(ip, "post-b"));
        assert_ne!(list_bucket(ip, "post-a"), list_bucket(other, "post-a"));
    }
}
