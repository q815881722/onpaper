//! 开放只读 API。对标 Halo 的 RESTful API，但刻意只做读取：
//! 写入仍然全部走后台表单，避免多一套鉴权面。
//!
//! 全部走内存索引 `SiteData`，不碰页面缓存、不影响命中路径。

use axum::extract::{ConnectInfo, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::model::{Post, SearchDoc, SiteData};
use crate::AppState;

/// 公开 API 的正文 HTML 缓存。
///
/// 只被 `/api/v1/posts/{slug}` 用到，不进页面缓存、不影响命中路径。
/// 键带 `updated_at`：改稿后时间戳变了，旧条目自然查不到。
pub struct RenderedCache {
    map: std::sync::Mutex<std::collections::HashMap<String, (i64, std::sync::Arc<String>)>>,
}

impl RenderedCache {
    pub fn new() -> Self {
        Self { map: std::sync::Mutex::new(std::collections::HashMap::new()) }
    }

    pub fn get(&self, slug: &str, updated_at: i64) -> Option<std::sync::Arc<String>> {
        let map = self.map.lock().ok()?;
        map.get(slug)
            .filter(|(ts, _)| *ts == updated_at)
            .map(|(_, html)| html.clone())
    }

    pub fn put(&self, slug: String, updated_at: i64, html: std::sync::Arc<String>) {
        let Ok(mut map) = self.map.lock() else { return };
        // 有界：公开接口不能变成内存持续增长的入口
        if map.len() >= 256 {
            map.clear();
        }
        map.insert(slug, (updated_at, html));
    }
}

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    #[serde(default)]
    pub page: Option<usize>,
    #[serde(default)]
    pub per_page: Option<usize>,
    #[serde(default)]
    pub tag: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    #[serde(default)]
    pub q: String,
    #[serde(default)]
    pub page: Option<usize>,
}

fn json(status: StatusCode, value: serde_json::Value) -> Response {
    let mut res = (status, Json(value)).into_response();
    let h = res.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=60"));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    res
}

/// 搜索额度用尽：JSON 而不是限速中间件那张 HTML 页，
/// 前端 `fetch` 才能把 `retry_after` 读出来。
fn rate_limited(seconds: u64) -> Response {
    let mut res = (
        StatusCode::TOO_MANY_REQUESTS,
        Json(json!({"error": "rate limited", "retry_after": seconds})),
    )
        .into_response();
    let h = res.headers_mut();
    let retry = HeaderValue::from_str(&seconds.to_string())
        .unwrap_or_else(|_| HeaderValue::from_static("30"));
    h.insert(header::RETRY_AFTER, retry);
    // 被限速的响应不能被任何一层缓存留住
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    h.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("retry-after"),
    );
    res
}

/// 卡片里对外的直达路径。独立页面在 `/p/{slug}`，文章在 `/post/{slug}`；
/// 以前这里一律拼 `/post/`，所以 API 搜到「关于」这类页面时给出的链接是 404。
fn card_url(post: &Post) -> String {
    if post.is_page() {
        format!("/p/{}", post.slug)
    } else {
        format!("/post/{}", post.slug)
    }
}

fn card(post: &Post, data: &SiteData) -> serde_json::Value {
    // 字数用建索引时算好的，别在请求里对全文重跑一次 Markdown 剥离。
    let metrics = data.metrics_of(&post.id);
    json!({
        "id": post.id,
        "slug": post.slug,
        "title": post.title,
        "excerpt": post.excerpt,
        "tags": post.tags,
        "published_at": post.sort_ts(),
        "updated_at": post.updated_at,
        "views": post.views,
        "url": card_url(post),
        "word_count": metrics.chars,
        "reading_minutes": metrics.minutes,
    })
}

/// GET /api/v1/posts?page=1&per_page=10&tag=xxx
pub async fn posts(State(st): State<AppState>, Query(q): Query<ListQuery>) -> Response {
    let data = st.data.load();
    let page = q.page.unwrap_or(1).max(1);
    let per = q.per_page.unwrap_or(10).clamp(1, 50);
    let tag = q.tag.as_deref().unwrap_or("").trim().to_lowercase();
    // `data.posts` 建索引时就排好了（置顶优先 + 时间倒序），
    // 而且只含「已发布且定时已到」的文章：过滤不会打乱顺序，
    // 以前每请求还做一次 N log N 排序纯属白烧。
    let start = (page - 1).saturating_mul(per);

    // 标签过滤走建索引时算好的 `tag_index`：
    // 以前是每篇文章的每个标签现场 `to_lowercase()` 分配 + 全表 count 再扫一遍，
    // 现在一次哈希查表拿到「命中哪些文章、一共几篇」，翻页只碰那一页。
    let (total, items): (usize, Vec<serde_json::Value>) = if tag.is_empty() {
        (
            data.posts.len(),
            data.posts.iter().skip(start).take(per).map(|p| card(p, &data)).collect(),
        )
    } else {
        match data.tag_index.get(&tag) {
            Some(list) => (
                list.len(),
                list.iter()
                    .skip(start)
                    .take(per)
                    .filter_map(|i| data.posts.get(*i as usize))
                    .map(|p| card(p, &data))
                    .collect(),
            ),
            None => (0, Vec::new()),
        }
    };
    let end = start.saturating_add(items.len());
    json(
        StatusCode::OK,
        json!({
            "posts": items,
            "total": total,
            "page": page,
            "per_page": per,
            "has_more": end < total,
        }),
    )
}

/// GET /api/v1/posts/{slug} —— 正文按 HTML 返回，与前台渲染一致。
pub async fn post_detail(State(st): State<AppState>, axum::extract::Path(slug): axum::extract::Path<String>) -> Response {
    let data = st.data.load();
    match data.live_post_by_slug(&slug) {
        Some(p) => {
            // 这是公开接口：600 次/分钟就能打出上千次全量 Markdown 渲染。
            // HTML 按 (slug, updated_at) 缓存，改稿后 updated_at 变了自然失效。
            let html = match st.api_html.get(&p.slug, p.updated_at) {
                Some(html) => html,
                None => {
                    let content = p.content.clone();
                    let media = st.media.clone();
                    let html = tokio::task::block_in_place(|| {
                        let (html, _toc) = crate::markdown::render(&content);
                        crate::media::enhance(&html, &media)
                    });
                    let html = std::sync::Arc::new(html);
                    st.api_html.put(p.slug.clone(), p.updated_at, html.clone());
                    html
                }
            };
            let metrics = data.metrics_of(&p.id);
            json(
                StatusCode::OK,
                json!({
                    "post": card(p, &data),
                    "content": html.as_str(),
                    "reading_minutes": metrics.minutes,
                }),
            )
        }
        _ => json(StatusCode::NOT_FOUND, json!({"error": "not found"})),
    }
}

/// GET /api/v1/tags
pub async fn tags(State(st): State<AppState>) -> Response {
    let data = st.data.load();
    let tags: Vec<_> = data
        .tags
        .iter()
        .map(|t| json!({"name": t.name, "slug": t.slug, "count": t.count}))
        .collect();
    json(StatusCode::OK, json!({"tags": tags}))
}

/// GET /api/v1/search?q=关键词
pub async fn search(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> Response {
    // 关键词长度与 HTML 版 `/search` 用同一条策略：截断到 64 个字符，
    // 而不是「80 字符才拒」——两处口径不一致，脚本只要多打几个字就能
    // 让这里比网页多扫一部分正文。
    let keyword: String = q.q.chars().take(64).collect();
    let keyword = keyword.trim();
    if keyword.is_empty() {
        return json(StatusCode::BAD_REQUEST, json!({"error": "invalid query"}));
    }
    // 这条接口和 HTML 的 /search 做的是同一件事：全库 haystack 子串扫描 +
    // 排序。只在网页那侧限流等于换个前缀就能继续打，额度还翻 20 倍
    // （全站 600/min vs 搜索 30/min）。共用同一个限速器实例，
    // 所以同一个访客在两边共用一份 30/min 的计数。
    let ip = crate::guard::real_ip(
        &headers,
        std::net::SocketAddr::new(addr.ip(), 0),
        st.cfg.trust_proxy,
        st.cfg.trusted_hops,
    );
    if let Err(secs) = crate::web::search_limiter().check(crate::guard::bucket_of(ip)) {
        return rate_limited(secs);
    }
    let data = st.data.load();
    let lower = keyword.to_lowercase();
    let mut hits: Vec<&SearchDoc> = data
        .search
        .iter()
        // `haystack` 在建索引时已经是小写，直接子串匹配即可。
        // 以前这里每请求给每篇文档分配一份全文小写副本，
        // 全站 500 篇就是每请求几 MB 的临时内存 + 一遍完整大小写转换。
        .filter(|d| d.haystack.contains(&lower))
        .collect();
    hits.sort_by_key(|d| std::cmp::Reverse(d.ts));
    let total = hits.len();
    let page = q.page.unwrap_or(1).max(1);
    let start = (page - 1).saturating_mul(10).min(total);
    let end = start.saturating_add(10).min(total);
    let items: Vec<_> = hits[start..end]
        .iter()
        // 按文档自己的类型取：文章和页面可能撞 slug，光用 slug 查会取错那一条。
        .filter_map(|d| {
            let p = if d.path.starts_with("/p/") {
                data.live_page_by_slug(&d.slug)
            } else {
                data.live_post_by_slug(&d.slug)
            }?;
            let mut v = card(p, &data);
            // 链接以搜索结果自己的路径为准，跟 `/search` 页面完全一致。
            v["url"] = json!(d.path);
            Some(v)
        })
        .collect();
    json(StatusCode::OK, json!({"query": keyword, "total": total, "results": items}))
}

/// GET /api/v1/links —— 公开友链列表。
pub async fn links(State(st): State<AppState>) -> Response {
    let links = crate::comments::public_links(&st);
    json(StatusCode::OK, json!({"links": links}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{KIND_PAGE, KIND_POST};

    fn sample(slug: &str, kind: &str) -> Post {
        Post {
            id: "1".into(),
            slug: slug.into(),
            title: "标题".into(),
            excerpt: String::new(),
            content: String::new(),
            tags: Vec::new(),
            status: "published".into(),
            kind: kind.into(),
            created_at: 1,
            updated_at: 1,
            published_at: 1,
            views: 0,
            lead: String::new(),
        }
    }

    /// API 里页面的链接必须是 `/p/`：以前一律拼 `/post/`，
    /// 搜到「关于」点进去就是 404。
    #[test]
    fn cards_link_pages_and_posts_to_their_own_routes() {
        assert_eq!(card_url(&sample("about", KIND_PAGE)), "/p/about");
        assert_eq!(card_url(&sample("hello", KIND_POST)), "/post/hello");
    }
}
