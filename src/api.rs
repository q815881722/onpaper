//! 开放只读 API。对标 Halo 的 RESTful API，但刻意只做读取：
//! 写入仍然全部走后台表单，避免多一套鉴权面。
//!
//! 全部走内存索引 `SiteData`，不碰页面缓存、不影响命中路径。

use axum::extract::{Query, State};
use axum::http::{header, HeaderValue, StatusCode};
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
        "url": format!("/post/{}", post.slug),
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
    let filtered = data
        .posts
        .iter()
        .filter(|p| tag.is_empty() || p.tags.iter().any(|t| t.to_lowercase() == tag));
    let total = if tag.is_empty() { data.posts.len() } else { filtered.clone().count() };
    let items: Vec<_> = filtered.skip(start).take(per).map(|p| card(p, &data)).collect();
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
pub async fn search(State(st): State<AppState>, Query(q): Query<SearchQuery>) -> Response {
    let keyword = q.q.trim();
    if keyword.is_empty() || keyword.chars().count() > 80 {
        return json(StatusCode::BAD_REQUEST, json!({"error": "invalid query"}));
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
        .filter_map(|d| data.post_by_slug(&d.slug).map(|p| card(p, &data)))
        .collect();
    json(StatusCode::OK, json!({"query": keyword, "total": total, "results": items}))
}

/// GET /api/v1/links —— 公开友链列表。
pub async fn links(State(st): State<AppState>) -> Response {
    let links = crate::comments::public_links(&st);
    json(StatusCode::OK, json!({"links": links}))
}
