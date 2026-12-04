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

fn card(post: &Post, _data: &SiteData) -> serde_json::Value {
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
        "word_count": crate::markdown::char_count(&crate::markdown::plain_text(&post.content)),
    })
}

/// GET /api/v1/posts?page=1&per_page=10&tag=xxx
pub async fn posts(State(st): State<AppState>, Query(q): Query<ListQuery>) -> Response {
    let data = st.data.load();
    let page = q.page.unwrap_or(1).max(1);
    let per = q.per_page.unwrap_or(10).clamp(1, 50);
    let tag = q.tag.as_deref().unwrap_or("").trim().to_lowercase();
    let mut list: Vec<&Post> = data
        .posts
        .iter()
        .filter(|p| p.is_published() && (tag.is_empty() || p.tags.iter().any(|t| t.to_lowercase() == tag)))
        .collect();
    list.sort_by_key(|p| std::cmp::Reverse(p.sort_ts()));
    let total = list.len();
    let start = (page - 1).saturating_mul(per).min(total);
    let end = start.saturating_add(per).min(total);
    let items: Vec<_> = list[start..end].iter().map(|p| card(p, &data)).collect();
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
    match data.by_slug.get(&slug) {
        Some(p) if p.is_published() && !p.is_page() => {
            let (html, _toc) = crate::markdown::render(&p.content);
            let html = crate::media::enhance(&html, &st.media);
            json(
                StatusCode::OK,
                json!({
                    "post": card(p, &data),
                    "content": html,
                    "reading_minutes": crate::markdown::reading_minutes(&crate::markdown::plain_text(&p.content)),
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
        .filter(|d| d.haystack.to_lowercase().contains(&lower))
        .collect();
    hits.sort_by_key(|d| std::cmp::Reverse(d.ts));
    let total = hits.len();
    let page = q.page.unwrap_or(1).max(1);
    let start = (page - 1).saturating_mul(10).min(total);
    let end = start.saturating_add(10).min(total);
    let items: Vec<_> = hits[start..end]
        .iter()
        .filter_map(|d| data.by_slug.get(&d.slug).map(|p| card(p, &data)))
        .collect();
    json(StatusCode::OK, json!({"query": keyword, "total": total, "results": items}))
}

/// GET /api/v1/links —— 公开友链列表。
pub async fn links(State(st): State<AppState>) -> Response {
    let links = crate::comments::public_links(&st);
    json(StatusCode::OK, json!({"links": links}))
}
