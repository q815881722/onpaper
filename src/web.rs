use std::io::SeekFrom;

use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use minijinja::context;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

use crate::model::*;
use crate::{markdown, media, render, util, AppState};

#[derive(Debug, Deserialize)]
pub struct PageQuery {
    pub page: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: Option<String>,
}

/* --------------------------- 视图转换 --------------------------- */

fn tag_refs(data: &SiteData, names: &[String]) -> Vec<TagRef> {
    names
        .iter()
        .map(|name| {
            let slug = markdown::slugify(name);
            let count = data.tags.iter().find(|t| &t.name == name).map(|t| t.count).unwrap_or(0);
            TagRef { name: name.clone(), slug, count }
        })
        .collect()
}

fn to_card(post: &Post, data: &SiteData, lang: crate::i18n::Lang) -> PostCard {
    PostCard {
        id: post.id.clone(),
        slug: post.slug.clone(),
        title: post.title.clone(),
        excerpt: post.excerpt.clone(),
        date_text: util::fmt_date(post.sort_ts(), lang),
        date_iso: util::fmt_iso(post.sort_ts()),
        date_short: util::fmt_short(post.sort_ts()),
        // 阅读时长用建索引时算好的：归档页以前每张卡片都把全文 Markdown
        // 重新剥一遍纯文本，一页 50 张就是 50 次全量解析。
        minutes: data.metrics_of(&post.id).minutes,
        tags: tag_refs(data, &post.tags),
        views: post.views,
    }
}

fn build_pager(page: usize, total_pages: usize, total: usize) -> Pager {
    let url = |n: usize| -> String {
        if n <= 1 {
            "/".to_string()
        } else {
            format!("/page/{n}")
        }
    };
    let start = page.saturating_sub(2).max(1);
    let end = (page + 2).min(total_pages);
    Pager {
        page,
        total_pages,
        total,
        has_prev: page > 1,
        has_next: page < total_pages,
        prev_url: url(page.saturating_sub(1).max(1)),
        next_url: url((page + 1).min(total_pages)),
        numbers: (start..=end).map(|n| n as u32).collect(),
    }
}

fn last_modified(data: &SiteData) -> i64 {
    data.posts
        .iter()
        .map(|p| p.updated_at)
        .chain(std::iter::once(data.settings.updated_at))
        .max()
        .unwrap_or(0)
}

pub fn not_found(st: &AppState, headers: &HeaderMap, lang: crate::i18n::Lang) -> Response {
    // 404 页也要按语言分开缓存，否则日语访客会拿到中文那份
    let key = if lang == crate::i18n::Lang::Zh {
        "404:zh".to_string()
    } else {
        format!("404:{}", lang.code())
    };
    if let Some(page) = st.cache.peek(&key) {
        let mut res = page.respond(headers);
        *res.status_mut() = StatusCode::NOT_FOUND;
        return res;
    }
    let data = st.data.load();
    let html = render::render(
        st,
        lang,
        "404.html",
        context! { site => &data.settings, nav => "" },
    )
    .unwrap_or_else(|_| "<h1>404</h1>".to_string());
    let page = std::sync::Arc::new(render::CachedPage::new(html, 0, "public, max-age=60"));
    st.cache.insert(key, page.clone());
    let mut res = page.respond(headers);
    *res.status_mut() = StatusCode::NOT_FOUND;
    res
}

/* ----------------------------- 首页 ----------------------------- */

/// 首页的「缓存键 + 构建闭包」。
///
/// 抽出来是为了让两条路径复用同一份渲染逻辑：访客请求走异步
/// singleflight（等锁不占 worker），启动/改稿预热走同步无锁入口
/// （`prewarm` 在 `spawn_blocking` 里单线程跑，本来就没有并发）。
#[inline]
fn index_spec<'a>(
    st: &'a AppState,
    data: &'a SiteData,
    page: usize,
    lang: crate::i18n::Lang,
) -> (
    std::borrow::Cow<'static, str>,
    impl FnOnce() -> anyhow::Result<(String, i64, &'static str)> + 'a,
) {
    // 缓存键必须带语言。以前只有「en / 非 en」两档，八种语言一上来，
    // 日语访客会命中中文那份缓存 —— 页面语言是 zh-CN，日期也是中文格式。
    // 中文第一页仍然借用常量键，省掉一次堆分配。
    let key: std::borrow::Cow<'static, str> = match (page, lang) {
        (1, crate::i18n::Lang::Zh) => std::borrow::Cow::Borrowed("index:1"),
        (n, l) => std::borrow::Cow::Owned(format!("index:{n}:{}", l.code())),
    };
    let build = move || {
        let per = data.settings.per_page.max(1);
        let total = data.posts.len();
        let total_pages = if total == 0 { 1 } else { total.div_ceil(per) };
        let start = (page - 1) * per;
        let end = (start + per).min(total);
        let cards: Vec<PostCard> = data.posts[start..end].iter().map(|p| to_card(p, data, lang)).collect();
        let pager = build_pager(page, total_pages, total);
        // 首页 canonical：分页页各自 canonical 到自己，避免第 2 页被判成重复内容
        let canonical = if page == 1 {
            absolute_url(st, "/")
        } else {
            absolute_url(st, &format!("/page/{page}"))
        };
        let html = render::render(
            st,
            lang,
            "index.html",
            context! {
                site => &data.settings,
                posts => cards,
                pager => pager,
                show_hero => page == 1,
                tag_count => data.tags.len(),
                updated => util::fmt_date(last_modified(data), lang),
                nav => "home",
                canonical => canonical,
            },
        )?;
        Ok((html, last_modified(data), "public, max-age=60, stale-while-revalidate=600"))
    };
    (key, build)
}

pub async fn index(
    State(st): State<AppState>,
    headers: HeaderMap,
    path_page: Option<Path<String>>,
    Query(q): Query<PageQuery>,
) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let per = data.settings.per_page.max(1);
    let total = data.posts.len();
    let total_pages = if total == 0 { 1 } else { total.div_ceil(per) };
    // 分页参数按字符串收，自己解析：/page/abc 应该是 404，
    // 让类型提取器直接回 400 对搜索引擎和用户都不友好
    let raw = path_page.map(|p| p.0).or(q.page).unwrap_or_else(|| "1".to_string());
    let requested = match raw.trim().parse::<usize>() {
        Ok(n) => n,
        Err(_) => return not_found(&st, &headers, lang),
    };
    if requested == 0 || requested > total_pages {
        return not_found(&st, &headers, lang);
    }
    let (key, build) = index_spec(&st, &data, requested, lang);
    render::cached(&st, key.as_ref(), &headers, build)
}

/* ----------------------------- 文章 ----------------------------- */

#[inline]
fn post_spec<'a>(
    st: &'a AppState,
    data: &'a SiteData,
    post: &'a Post,
    lang: crate::i18n::Lang,
) -> (String, impl FnOnce() -> anyhow::Result<(String, i64, &'static str)> + 'a) {
    let key = if lang == crate::i18n::Lang::Zh {
        format!("post:{}", post.slug)
    } else {
        format!("post:{}:{}", post.slug, lang.code())
    };
    let build = move || {
        let (html, toc) = markdown::render(&post.content);
        let html = media::enhance(&html, &st.media);
        // 字数/阅读分钟在建索引时就算好了，这里不再把全文重剥一遍纯文本。
        let metrics = data.metrics_of(&post.id);
        let position = data.posts.iter().position(|p| p.id == post.id);
        let (prev, next) = match position {
            Some(idx) => (
                data.posts.get(idx + 1).map(|p| NavLink { slug: p.slug.clone(), title: p.title.clone() }),
                if idx == 0 {
                    None
                } else {
                    data.posts.get(idx - 1).map(|p| NavLink { slug: p.slug.clone(), title: p.title.clone() })
                },
            ),
            None => (None, None),
        };
        // SEO：canonical / og:url / og:image / JSON-LD。
        // 没有这些，文章分享到微信、Twitter 就是无图卡片，搜索结果也拿不到富摘要。
        let path = format!("/post/{}", post.slug);
        let canonical = absolute_url(st, &path);
        let og_image = media::first_image(&html)
            .map(|src| absolute_url(st, &src))
            .filter(|url| !url.is_empty());
        let published_iso = util::fmt_rfc3339(post.sort_ts());
        // 结构化数据要按 Google 富摘要的要求拼，之前那版虽然语法上是合法 JSON，
        // 但三处会被判无效：① image 为空数组（Article 必须有图）；
        // ② 缺 publisher.logo（Article 必填）；③ headline 超过 110 字被截断。
        let headline: String = post.title.chars().take(110).collect();
        let mut node = serde_json::json!({
            "@context": "https://schema.org",
            "@type": "BlogPosting",
            "headline": headline,
            "description": post.excerpt,
            "datePublished": published_iso,
            "dateModified": util::fmt_rfc3339(post.updated_at.max(post.sort_ts())),
            "author": { "@type": "Person", "name": data.settings.author },
            "publisher": { "@type": "Organization", "name": data.settings.title },
            "mainEntityOfPage": { "@type": "WebPage", "@id": canonical },
            "url": canonical,
        });
        // image 只在真有图时出现。空数组不是「没有图」，是「无效数据」。
        if let Some(img) = &og_image {
            node["image"] = serde_json::json!([img]);
        }
        // 站点图标作 publisher.logo（绝对地址才算数，相对地址会被判无效）。
        let logo = absolute_url(st, "/assets/icon-512.png");
        if logo.starts_with("http") {
            node["publisher"]["logo"] = serde_json::json!({
                "@type": "ImageObject",
                "url": logo,
                "width": 512,
                "height": 512,
            });
        }
        // serde_json 不转义 `<` `>` `&`，而标题/摘要原样来自后台与导入（og:title
        // 是别人站点的原文）。一个 `</script>` 就能提前闭合脚本块——输出前统一转成
        // JSON 的 \u003c 形式，既保持语义又不可能破坏标签边界。
        let jsonld = script_json(&node);
        let view = PostPage {
            id: post.id.clone(),
            slug: post.slug.clone(),
            title: post.title.clone(),
            html,
            toc,
            date_text: util::fmt_date(post.sort_ts(), lang),
            date_iso: util::fmt_iso(post.sort_ts()),
            minutes: metrics.minutes,
            characters: metrics.chars,
            views: post.views + st.views.of(&post.id),
            tags: tag_refs(data, &post.tags),
            prev,
            next,
        };
        let html = render::render(
            st,
            lang,
            "post.html",
            context! {
                site => &data.settings,
                post => view,
                nav => "home",
                description => post.excerpt.clone(),
                canonical => canonical,
                og_image => og_image,
                published_iso => published_iso,
                jsonld => jsonld,
            },
        )?;
        Ok((html, post.updated_at, "public, max-age=60, stale-while-revalidate=600"))
    };
    (key, build)
}

/// 把站内路径拼成对外绝对地址。后台没配「站点地址」时保持相对路径，
/// 绝不回落到监听地址（那等于把服务器 IP/端口写进分享卡片）。
fn absolute_url(st: &AppState, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        return clean_url(path);
    }
    let base = st.base_url();
    if base.is_empty() {
        return clean_url(path);
    }
    clean_url(&format!("{}/{}", base.trim_end_matches('/'), path.trim_start_matches('/')))
}

/// canonical / og:url 直接进 HTML 属性，模板里用 `|safe` 才不会被转义成
/// `&#x2f;`。为了能安全地跳过转义，这里把带引号、尖括号、& 的地址直接丢掉：
/// 宁可少一个 canonical，也不能给属性注入开一条缝。
fn clean_url(url: &str) -> String {
    if url.chars().any(|c| matches!(c, '"' | '\'' | '<' | '>' | '&')) {
        String::new()
    } else {
        url.to_string()
    }
}

/// 把 serde_json 的输出变成「放进 `<script>` 里绝对安全」的形式。
///
/// serde_json 只转义会破坏 JSON 自身的字符，`<` `>` `&` 原样输出——而
/// `</script>` 在 HTML 解析器眼里就是脚本结束，标题里带一个就能提前闭合
/// 标签、把后面的 JSON 当页面内容渲染。转成 `\u003c` 这类等价写法，
/// 解析器读到的字符串完全一致，但字节流里再不会出现 `<`。
fn script_json(value: &serde_json::Value) -> String {
    let raw = value.to_string();
    let mut out = String::with_capacity(raw.len() + 16);
    for ch in raw.chars() {
        match ch {
            '<' => out.push_str("\\u003c"),
            '>' => out.push_str("\\u003e"),
            '&' => out.push_str("\\u0026"),
            _ => out.push(ch),
        }
    }
    out
}

/// 静态页（关于页等）的 canonical：同一个地址按语言区分，避免重复内容。
fn page_url(st: &AppState, post: &Post, lang: crate::i18n::Lang) -> String {
    let path = format!("/p/{}", post.slug);
    let url = absolute_url(st, &path);
    if lang == crate::i18n::Lang::Zh {
        url
    } else {
        format!("{url}?lang={}", lang.code())
    }
}

pub async fn post_detail(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    // 借用索引里的那篇，不复制。Post 带着全文正文，clone 一次就是几 MB 的拷贝；
    // data 是 Arc，活到函数结束，引用完全够用。
    //
    // 只认 `posts` 区：索引重建时就按「当前时间」分好了区，草稿与待发稿
    // 根本不在 `posts` 里，所以不必每请求再取一次时间来比 `published_at`。
    let post = match data.live_post_by_slug(&slug) {
        Some(p) => p,
        None => return not_found(&st, &headers, lang),
    };
    // 浏览量按「访客 + 文章」两小时去重：刷新不再涨，但换个人看仍然算。
    // 以前这里是无条件 `bump`，作者自己都没法判断真实阅读量。
    st.views
        .bump_visitor(&post.id, visitor_key(&headers, addr.ip(), &st), util::now_secs());
    let (key, build) = post_spec(&st, &data, post, lang);
    render::cached(&st, &key, &headers, build)
}

/// 访客标识：真实来源 IP + User-Agent 的 64 位散列。
///
/// 只在内存里参与去重槽位的键，不落盘、不进日志、不写 Cookie。
/// 用 UA 是为了区分同一个 NAT 出口后面的不同设备，避免把一家人的
/// 浏览都算成一次。
fn visitor_key(headers: &HeaderMap, addr: std::net::IpAddr, st: &AppState) -> u64 {
    let ip = crate::guard::real_ip(
        headers,
        std::net::SocketAddr::new(addr, 0),
        st.cfg.trust_proxy,
        st.cfg.trusted_hops,
    );
    let mut h = crate::guard::bucket_of(ip);
    if let Some(ua) = headers.get(header::USER_AGENT).and_then(|v| v.to_str().ok()) {
        for b in ua.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100_0000_01b3);
        }
    }
    h
}

/// 单篇的实时浏览量。
///
/// 文章页是整页缓存的，把 `views` 烘进 HTML 就等于把它冻在渲染那一刻：
/// 改稿之后数字才跳一次，读者看到的永远是旧的。页面里留一个占位，
/// 由前端的 defer 脚本问一次这个接口，数字才是活的。
///
/// 只认**已发布的文章**：以前直接 `by_id.get()`，草稿也会返回一个计数，
/// 等于给未发布的标题开了一个存在性探测口；未知 id 还返回 200 + `{"n":0}`，
/// 让扫描器无法区分「没有这篇」和「有但没人看」。现在统一 404。
pub async fn views_json(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    let data = st.data.load();
    let n = match data.live_post_by_id(&id) {
        Some(post) => post.views + st.views.of(&post.id),
        _ => {
            let mut res = Response::new(Body::from("{\"error\":\"not found\"}"));
            *res.status_mut() = StatusCode::NOT_FOUND;
            res.headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
            res.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return res;
        }
    };
    let mut res = Response::new(Body::from(format!("{{\"n\":{n}}}")));
    let h = res.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json"));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/* ----------------------------- 标签 ----------------------------- */

pub async fn tag_detail(State(st): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    // 只借不 clone：标签名和 slug 都在 data 里活得够久
    let Some(tag) = data.tags.iter().find(|t| t.slug == slug) else {
        return not_found(&st, &headers, lang);
    };

    let key = if lang == crate::i18n::Lang::Zh {
        format!("tag:{slug}")
    } else {
        format!("tag:{slug}:{}", lang.code())
    };
    render::cached(&st, &key, &headers, || {
        // 卡片必须在缓存闭包里构造：放到外面的话，每次命中都要先把整库遍历一遍、
        // 给每篇文章生成一张 PostCard（含 plain_text 抠字），缓存等于白做。
        let posts: Vec<PostCard> = data
            .posts
            .iter()
            .filter(|p| p.tags.iter().any(|t| t == &tag.name))
            .map(|p| to_card(p, &data, lang))
            .collect();
        let html = render::render(
            &st,
            lang,
            "tag.html",
            context! {
                site => &data.settings,
                tag => tag,
                posts => posts,
                nav => "tags",
                description => format!("标签「{}」下的全部文章", tag.name),
            },
        )?;
        Ok((html, last_modified(&data), "public, max-age=60"))
    })
}

pub async fn tags_index(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let key = if lang == crate::i18n::Lang::Zh {
        "tags".to_string()
    } else {
        format!("tags:{}", lang.code())
    };
    render::cached(&st, &key, &headers, || {
        let html = render::render(
            &st,
            lang,
            "tags.html",
            context! { site => &data.settings, tags => &data.tags, total => data.posts.len(), nav => "tags" },
        )?;
        Ok((html, last_modified(&data), "public, max-age=60"))
    })
}

/* ----------------------------- 友链 ----------------------------- */

pub async fn links_page(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let key = if lang == crate::i18n::Lang::Zh {
        "links".to_string()
    } else {
        format!("links:{}", lang.code())
    };
    render::cached(&st, &key, &headers, || {
        let links = crate::comments::public_links(&st);
        let html = render::render(
            &st,
            lang,
            "links.html",
            context! { site => &data.settings, links => links, nav => "links" },
        )?;
        Ok((html, 0, "public, max-age=300"))
    })
}

/* ----------------------------- 归档 ----------------------------- */

pub async fn archive(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let key = if lang == crate::i18n::Lang::Zh {
        "archive".to_string()
    } else {
        format!("archive:{}", lang.code())
    };
    render::cached(&st, &key, &headers, || {
        let mut years: Vec<ArchiveYear> = Vec::new();
        for post in &data.posts {
            let year = util::year_of_lang(post.sort_ts(), lang);
            match years.last_mut() {
                Some(current) if current.year == year => {
                    current.count += 1;
                    current.posts.push(to_card(post, &data, lang));
                }
                _ => years.push(ArchiveYear { year, count: 1, posts: vec![to_card(post, &data, lang)] }),
            }
        }
        let html = render::render(
            &st,
            lang,
            "archive.html",
            context! { site => &data.settings, years => years, total => data.posts.len(), nav => "archive" },
        )?;
        Ok((html, last_modified(&data), "public, max-age=300"))
    })
}

/* ----------------------------- 搜索 ----------------------------- */

/// 搜索自带一档只读额度，与全站 600/min 分开算。
///
/// 全站额度对「全库正文线性扫描 + 整页渲染 + identity/brotli/gzip 三份编码」
/// 太宽松：`?q=aaa1`、`aaa2`… 每次都是缓存 miss，256 条的 SearchCache
/// 几秒就被垃圾词冲刷干净，同时还吃掉三份缓存内存。命中缓存后成本才低，
/// 所以这里拦的是「制造 miss 的速度」。
static SEARCH_LIMIT: std::sync::OnceLock<crate::guard::RateLimiter> = std::sync::OnceLock::new();

fn search_limiter() -> &'static crate::guard::RateLimiter {
    SEARCH_LIMIT.get_or_init(|| {
        // 真人一分钟搜不了几次；脚本才是这条额度要拦的对象。
        let limit = crate::env_or("ONPAPER_RATE_SEARCH", "30")
            .trim()
            .parse()
            .unwrap_or(30);
        crate::guard::RateLimiter::new(limit, std::time::Duration::from_secs(60))
    })
}

pub async fn search(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    Query(q): Query<SearchQuery>,
) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let raw = q.q.unwrap_or_default();
    // 关键词长度封顶：搜索是对全部正文做子串扫描，
    // 一个 10MB 的 q 参数能让这台 2 核机器直接跪。
    let query: String = raw.chars().take(64).collect();
    let keyword = query.trim().to_lowercase();
    // 同一个词被反复搜是常态（有人会刷新、有人从历史记录点回来），
    // 而每次搜索都要扫全库正文、给每条命中抠摘要。缓存放在有界 LRU 里。
    let key = format!("q:{}:{keyword}", lang.code());

    if keyword.is_empty() {
        let html = match render_search(&st, &data, lang, &query, Vec::new()) {
            Ok(html) => html,
            Err(err) => {
                tracing::error!("搜索页渲染失败: {err:#}");
                return render::error_page_lang(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    lang,
                    crate::i18n::t(lang, "err.search_down"),
                );
            }
        };
        return render::html_response(html, "no-store");
    }

    // 命中就直接回那一份（带 ETag / 压缩 / 304）；miss 时同一个词只构建一次。
    // 命中路径**绝不能**进 `block_in_place`：那会把当前 worker 线程整个
    // 借给 blocking 池再等它回来，2 worker 部署下等于把一个核交给排队，
    // 实测搜索页 QPS 掉 3~5%。所以先做一次纯同步的命中检查，
    // 只有真 miss 才移交（见 `render::cached` 的同一套做法）。
    if let Some(res) = st.search.get(&key, &headers) {
        return res;
    }
    // 额度只在 **miss** 时才查：命中缓存的搜索是一次预压缩字节的拷贝，
    // 成本跟普通静态页差不多；真正会吃掉 2 核的是「新关键词全库扫描」。
    // 放在这里也是压测结论：放在 hit 路径上要给 `real_ip` 再算一遍
    // （中间件已经算过一次），/search 命中 QPS 掉 6%，超出 2 核噪声。
    let ip = crate::guard::real_ip(
        &headers,
        std::net::SocketAddr::new(addr.ip(), 0),
        st.cfg.trust_proxy,
        st.cfg.trusted_hops,
    );
    if let Err(secs) = search_limiter().check(crate::guard::bucket_of(ip)) {
        return crate::guard::too_many(secs, lang);
    }
    let built = tokio::task::block_in_place(|| {
        st.search.get_or_build(&key, &headers, || {
            let mut hits: Vec<SearchHit> = Vec::new();
            // 索引里的 haystack 已经折叠成小写，这里只做一次子串扫描
            for doc in &data.search {
                if !doc.haystack.contains(&keyword) {
                    continue;
                }
                let in_title = doc.title_lower.contains(&keyword);
                let snippet = if in_title {
                    doc.excerpt.clone()
                } else {
                    make_snippet(doc, &keyword)
                };
                hits.push(SearchHit {
                    slug: doc.slug.clone(),
                    path: doc.path.clone(),
                    title: doc.title.clone(),
                    excerpt: doc.excerpt.clone(),
                    date_text: util::fmt_date(doc.ts, lang),
                    snippet,
                });
                if hits.len() >= 50 {
                    break;
                }
            }
            match render_search(&st, &data, lang, &query, hits) {
                Ok(html) => Some(std::sync::Arc::new(render::CachedPage::new(
                    html,
                    0,
                    "no-store",
                ))),
                Err(err) => {
                    tracing::error!("搜索页渲染失败: {err:#}");
                    None
                }
            }
        })
    });
    match built {
        Some(res) => res,
        None => render::error_page_lang(
            StatusCode::INTERNAL_SERVER_ERROR,
            lang,
            crate::i18n::t(lang, "err.search_down"),
        ),
    }
}

fn render_search(
    st: &AppState,
    data: &SiteData,
    lang: crate::i18n::Lang,
    query: &str,
    hits: Vec<SearchHit>,
) -> anyhow::Result<String> {
    render::render(
        st,
        lang,
        "search.html",
        context! {
            site => &data.settings,
            q => query,
            hits => hits,
            count => hits.len(),
            nav => "",
        },
    )
}

/// 摘要窗口。
///
/// `SearchDoc` 里已经存了整篇正文的小写副本（`haystack` 的尾部），
/// 旧实现每次命中都再 `plain.to_lowercase()` 一遍全文——一页 50 条命中
/// 就是 50 次全文小写化，长尾词只搜一次时纯属浪费 CPU。
/// 这里直接在索引文档上找位置：先在小写串里定位，再用同一字符偏移
/// 去原文切片（小写只改变少数语言的大小写映射，中文/英文下偏移一致）。
fn make_snippet(doc: &SearchDoc, keyword: &str) -> String {
    let plain = doc.plain.as_str();
    if plain.is_empty() {
        return String::new();
    }
    // haystack = "{title_lower} {tags_lower} {body_lower}"，正文从 body_offset 开始
    let body_lower = doc.haystack.get(doc.body_offset..).unwrap_or("");
    if body_lower.is_empty() {
        return plain.chars().take(120).collect();
    }
    let byte_pos = body_lower.find(keyword).unwrap_or(0);
    let char_pos = body_lower[..byte_pos].chars().count();
    let total = plain.chars().count();
    let start = char_pos.saturating_sub(40);
    let end = (char_pos + 90).min(total);
    if start >= end {
        return plain.chars().take(120).collect();
    }
    let mut text: String = plain.chars().skip(start).take(end - start).collect();
    if start > 0 {
        text.insert(0, '…');
    }
    if end < total {
        text.push('…');
    }
    text
}

/* ----------------------------- 独立页面 ----------------------------- */

#[inline]
fn static_spec<'a>(
    st: &'a AppState,
    data: &'a SiteData,
    post: &'a Post,
    lang: crate::i18n::Lang,
) -> (String, impl FnOnce() -> anyhow::Result<(String, i64, &'static str)> + 'a) {
    let key = if lang == crate::i18n::Lang::Zh {
        format!("page:{}", post.slug)
    } else {
        format!("page:{}:{}", post.slug, lang.code())
    };
    let build = move || {
        let (html, toc) = markdown::render(&post.content);
        let html = media::enhance(&html, &st.media);
        let metrics = data.metrics_of(&post.id);
        let view = PostPage {
            id: post.id.clone(),
            slug: post.slug.clone(),
            title: post.title.clone(),
            html,
            toc,
            date_text: util::fmt_date(post.sort_ts(), lang),
            date_iso: util::fmt_iso(post.sort_ts()),
            minutes: metrics.minutes,
            characters: metrics.chars,
            views: 0,
            tags: tag_refs(data, &post.tags),
            prev: None,
            next: None,
        };
        let html = render::render(
            st,
            lang,
            "page.html",
            context! {
                site => &data.settings,
                post => view,
                nav => "about",
                canonical => page_url(st, post, lang),
            },
        )?;
        Ok((html, post.updated_at, "public, max-age=300, stale-while-revalidate=3600"))
    };
    (key, build)
}

pub async fn page_detail(State(st): State<AppState>, headers: HeaderMap, Path(slug): Path<String>) -> Response {
    let data = st.data.load();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    let post = match data.live_page_by_slug(&slug) {
        Some(p) => p,
        None => return not_found(&st, &headers, lang),
    };
    let (key, build) = static_spec(&st, &data, post, lang);
    render::cached(&st, &key, &headers, build)
}

/* ----------------------------- 缓存预热 ----------------------------- */

/// 启动与每次改稿后，把公开页面提前渲染好并预压缩。
/// 访客永远命中缓存，冷启动的首字节延迟归零。
/// 上限 200 篇：超大站点交给按需渲染，避免重启时长时间占 CPU。
pub fn prewarm(st: &AppState) {
    let started = std::time::Instant::now();
    let data = st.data.load();
    let headers = HeaderMap::new();

    let per = data.settings.per_page.max(1);
    let total_pages = if data.posts.is_empty() { 1 } else { data.posts.len().div_ceil(per) };
    // 只预热「站点默认语言 + 英文」：八种语言全量预热等于把启动成本乘八，
    // 而实际流量几乎全落在这两门上。其余语言第一次访问时按需渲染，之后照样命中。
    let default_lang = crate::i18n::site_default(&data.settings.language);
    let mut langs = vec![default_lang];
    if default_lang != crate::i18n::Lang::En {
        langs.push(crate::i18n::Lang::En);
    }
    for lang in langs {
        for page in 1..=total_pages {
            let (key, build) = index_spec(st, &data, page, lang);
            render::cache_sync(&st.cache, key.as_ref(), build);
        }
        for post in data.posts.iter().take(200) {
            let (key, build) = post_spec(st, &data, post, lang);
            render::cache_sync(&st.cache, &key, build);
        }
        for page in data.pages.iter().take(20) {
            let (key, build) = static_spec(st, &data, page, lang);
            render::cache_sync(&st.cache, &key, build);
        }
        not_found(st, &headers, lang);
    }
    // 订阅与索引页也预热：改动前它们每请求都要重渲染 20 篇 Markdown
    prewarm_syndication(st, &data);

    tracing::info!(
        "缓存预热完成：{} 个页面 / {:.0} ms",
        st.cache.len(),
        started.elapsed().as_secs_f64() * 1000.0
    );
}

/// 把订阅 / 索引类响应也预热进缓存。
/// 这些页面同样要遍历全部文章拼 XML，改稿后第一次访问会明显卡一下。
fn prewarm_syndication(st: &AppState, data: &SiteData) {
    let st2 = st.clone();
    let feed_build = {
        let _ = data;
        move || feed_body(&st2)
    };
    render::cache_sync_typed(
        &st.cache,
        "feed",
        "application/rss+xml; charset=utf-8",
        feed_build,
    );

    let st3 = st.clone();
    render::cache_sync_typed(
        &st.cache,
        "sitemap",
        "application/xml; charset=utf-8",
        move || sitemap_body(&st3),
    );

    let st4 = st.clone();
    render::cache_sync_typed(
        &st.cache,
        "robots",
        "text/plain; charset=utf-8",
        move || Ok((robots_body(&st4), 0, "public, max-age=3600")),
    );

    let st5 = st.clone();
    render::cache_sync_typed(
        &st.cache,
        "manifest",
        "application/manifest+json; charset=utf-8",
        move || Ok((manifest_body(&st5), 0, "public, max-age=3600")),
    );
}

/* ----------------------------- 界面语言 ----------------------------- */
/// 切换界面语言：把选择写进 Cookie，然后回到来源页面。
/// 只接受站内路径，协议相对地址（`//host`）一律拒绝，避免变成开放重定向。
///
/// 光看 `starts_with('/')` 还不够：浏览器会把 `/\evil.com` 和 `\/evil.com`
/// 都当成 `//evil.com` 解析，反斜杠必须一起排掉。
fn safe_local_path(raw: &str) -> Option<String> {
    let rest = raw.split_once("://").map(|(_, tail)| tail).unwrap_or(raw);
    let idx = rest.find('/')?;
    let path = &rest[idx..];
    if !path.starts_with('/') || path.starts_with("//") || path.starts_with("/\\") {
        return None;
    }
    if path.contains('\\') || path.chars().any(|c| c.is_control()) {
        return None;
    }
    Some(path.to_string())
}

pub async fn set_lang(
    State(st): State<AppState>,
    Path(code): Path<String>,
    headers: HeaderMap,
) -> Response {
    let lang = crate::i18n::Lang::from_code(&code).unwrap_or(crate::i18n::Lang::Zh);
    let mut target = headers
        .get(header::REFERER)
        .and_then(|value| value.to_str().ok())
        .and_then(safe_local_path)
        .unwrap_or_else(|| "/".to_string());
    // 头里放不下的字符不做转义，直接回首页，别让一次跳转变成 500
    if HeaderValue::from_str(&target).is_err() {
        target = "/".to_string();
    }
    // 站点跑在 HTTPS 上时必须带 Secure，否则这条偏好会在明文连接里裸奔。
    // 判断按当前请求来，后台刚改成 https 时不用重启就生效。
    let cookie = crate::i18n::lang_cookie(lang.code(), st.is_secure(&headers));
    let mut res = Redirect::to(&target).into_response();
    if let Ok(value) = HeaderValue::from_str(&cookie) {
        res.headers_mut().append(header::SET_COOKIE, value);
    }
    res
}

/* ----------------------------- 订阅与索引 ----------------------------- */

pub async fn feed(State(st): State<AppState>, headers: HeaderMap) -> Response {
    // 后台可以整关 RSS；关掉后地址直接 404，不输出任何内容。
    if !st.data.load_full().settings.feed_enabled {
        return file_missing(&headers);
    }
    // 命中直接出字节；miss 时并发只让一个请求渲染正文 + 双份压缩。
    let st2 = st.clone();
    render::cached_typed(
        &st,
        "feed",
        &headers,
        "application/rss+xml; charset=utf-8",
        move || feed_body(&st2),
    )
}

fn feed_body(st: &AppState) -> anyhow::Result<(String, i64, &'static str)> {
    let data = st.data.load();
    let base_url = st.base_url();
    let base = base_url.as_ref();
    let mut items = String::new();
    let limit = data.settings.feed_limit.clamp(0, 50);
    for post in data.posts.iter().take(limit) {
        // 关掉全文时只留摘要，订阅器拿不到整站正文。
        // 渲染必须放进分支里：以前无条件跑 `markdown::render` + `media::enhance`，
        // 关掉全文的站每次重建 feed 都白算 50 篇正文（pulldown-cmark 全量解析
        // 加图片重写），结果算完直接丢掉。
        let encoded = if data.settings.feed_full_text {
            let (html, _) = markdown::render(&post.content);
            let full = media::enhance(&html, &st.media);
            format!("<content:encoded><![CDATA[{}]]></content:encoded>", full.replace("]]>", "]]&gt;"))
        } else {
            String::new()
        };
        items.push_str(&format!(
            "<item><title>{}</title><link>{}/post/{}</link><guid isPermaLink=\"true\">{}/post/{}</guid>{}{}{}</item>",
            xml_escape(&post.title),
            base,
            post.slug,
            base,
            post.slug,
            if data.settings.feed_include_dates {
                format!("<pubDate>{}</pubDate>", chrono_pubdate(post.sort_ts()))
            } else {
                String::new()
            },
            format!("<description>{}</description>", xml_escape(&post.excerpt)),
            format!(
                "{}{}",
                encoded,
                post.tags
                    .iter()
                    .map(|t| format!("<category>{}</category>", xml_escape(t)))
                    .collect::<String>()
            )
        ));
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\
         <rss version=\"2.0\" xmlns:atom=\"http://www.w3.org/2005/Atom\" \
         xmlns:content=\"http://purl.org/rss/1.0/modules/content/\"><channel>\
         <title>{title}</title><link>{base}/</link><description>{desc}</description>\
         <language>{lang}</language>{lastbuild}\
         <atom:link href=\"{base}/feed.xml\" rel=\"self\" type=\"application/rss+xml\"/>\
         {items}</channel></rss>",
        title = xml_escape(&data.settings.title),
        desc = xml_escape(&data.settings.description),
        lang = crate::i18n::site_default(&data.settings.language).code(),
        lastbuild = if data.settings.feed_include_dates {
            format!("<lastBuildDate>{}</lastBuildDate>", chrono_pubdate(util::now_secs()))
        } else {
            String::new()
        },
        items = items
    );
    Ok((xml, last_modified(&data), "public, max-age=600"))
}

pub async fn sitemap(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if !st.data.load_full().settings.sitemap_enabled {
        return file_missing(&headers);
    }
    let st2 = st.clone();
    render::cached_typed(
        &st,
        "sitemap",
        &headers,
        "application/xml; charset=utf-8",
        move || sitemap_body(&st2),
    )
}

fn sitemap_body(st: &AppState) -> anyhow::Result<(String, i64, &'static str)> {
    let data = st.data.load();
    let base_url = st.base_url();
    let base = base_url.as_ref();
    // 站长可在后台关掉 <lastmod>：它与 UUIDv7 时间前缀叠加会完整暴露发文节奏。
    let show_lastmod = data.settings.sitemap_lastmod;
    let put_lastmod = |ts: i64| -> String {
        if show_lastmod {
            format!("<lastmod>{}</lastmod>", util::fmt_iso(ts))
        } else {
            String::new()
        }
    };
    let mut urls = String::new();
    let mut push = |loc: String, lastmod: String, priority: &str| {
        urls.push_str(&format!(
            "<url><loc>{loc}</loc>{lastmod}<priority>{priority}</priority></url>"
        ));
    };
    push(format!("{base}/"), put_lastmod(last_modified(&data)), "1.0");
    if data.settings.sitemap_include_posts {
        for post in &data.posts {
            push(format!("{base}/post/{}", post.slug), put_lastmod(post.updated_at), "0.8");
        }
    }
    for page in &data.pages {
        push(format!("{base}/p/{}", page.slug), put_lastmod(page.updated_at), "0.6");
    }
    if data.settings.sitemap_include_posts {
        for tag in &data.tags {
            let last = data
                .posts
                .iter()
                .filter(|p| p.tags.iter().any(|t| t == &tag.name))
                .map(|p| p.updated_at)
                .max()
                .unwrap_or(0);
            push(format!("{base}/tag/{}", tag.slug), put_lastmod(last), "0.4");
        }
    }
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">{urls}</urlset>"
    );
    Ok((xml, last_modified(&data), "public, max-age=600"))
}

pub async fn robots(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let st2 = st.clone();
    render::cached_typed(
        &st,
        "robots",
        &headers,
        "text/plain; charset=utf-8",
        move || Ok((robots_body(&st2), 0, "public, max-age=3600")),
    )
}

fn robots_body(st: &AppState) -> String {
    let base = st.base_url();
    // robots.txt 的 Sitemap 只接受绝对地址。没配置对外地址时宁可不写，
    // 也不要写一条带内网端口的地址把源站暴露出去。
    if base.is_empty() || !st.data.load_full().settings.sitemap_enabled {
        "User-agent: *\nAllow: /\nDisallow: /admin\n".to_string()
    } else {
        format!(
            "User-agent: *\nAllow: /\nDisallow: /admin\nSitemap: {}/sitemap.xml\n",
            base.trim_end_matches('/')
        )
    }
}

pub async fn manifest(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let st2 = st.clone();
    render::cached_typed(
        &st,
        "manifest",
        &headers,
        "application/manifest+json; charset=utf-8",
        move || Ok((manifest_body(&st2), 0, "public, max-age=3600")),
    )
}

fn manifest_body(st: &AppState) -> String {
    let data = st.data.load();
    let body = serde_json::json!({
        "name": data.settings.title,
        "short_name": data.settings.title,
        "description": data.settings.description,
        "start_url": "/",
        "scope": "/",
        "display": "standalone",
        "background_color": "#faf8f4",
        "theme_color": "#faf8f4",
        "lang": crate::i18n::site_default(&data.settings.language).code(),
        "icons": [
            { "src": "/assets/icon-192.png", "sizes": "192x192", "type": "image/png", "purpose": "any" },
            { "src": "/assets/icon-512.png", "sizes": "512x512", "type": "image/png", "purpose": "any" },
            { "src": "/favicon.svg", "sizes": "any", "type": "image/svg+xml" }
        ],
    });
    body.to_string()
}

const FAVICON: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 64 64">
<rect width="64" height="64" rx="14" fill="#faf8f4"/>
<rect x="0.75" y="0.75" width="62.5" height="62.5" rx="13.5" fill="none" stroke="#e2dccd" stroke-width="1.5"/>
<path d="M20 17h18l8 8v22a3 3 0 0 1-3 3H20a3 3 0 0 1-3-3V20a3 3 0 0 1 3-3z" fill="none" stroke="#a4471c" stroke-width="3" stroke-linejoin="round"/>
<path d="M37 17v9h9" fill="none" stroke="#a4471c" stroke-width="3" stroke-linejoin="round"/>
<path d="M24 34h16M24 41h11" stroke="#a4471c" stroke-width="3" stroke-linecap="round" opacity="0.55"/>
</svg>"##;

pub async fn favicon() -> Response {
    let mut res = Response::new(Body::from(FAVICON));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("image/svg+xml"));
    res.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=86400"),
    );
    res
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn chrono_pubdate(ts: i64) -> String {
    use chrono::{TimeZone, Utc};
    Utc.timestamp_opt(ts, 0)
        .single()
        .map(|d| d.to_rfc2822())
        .unwrap_or_default()
}

/* ----------------------------- 静态文件 ----------------------------- */

/// 文件找不到时的错误页：跟着访客的 Cookie 语言走，站点默认这里拿不到就按中文
fn file_missing(headers: &HeaderMap) -> Response {
    let lang = crate::i18n::from_headers(headers, "zh-CN");
    render::error_page_lang(StatusCode::NOT_FOUND, lang, crate::i18n::t(lang, "err.file_missing"))
}

pub async fn asset(
    State(st): State<AppState>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    Path(path): Path<String>,
) -> Response {
    match st.assets.get(&path) {
        Some(asset) => asset.respond(&headers, asset_immutable(&uri, &path)),
        None => file_missing(&headers),
    }
}

/// URL 里的 `?v=` 正好等于当前内容哈希时，这个地址的内容以后不会再变，
/// 可以给一年 `immutable`（省掉每次的 304 往返）。版本号不匹配的
/// （旧页面、手写参数、无参数）继续按一小时走，避免把过期副本钉在浏览器里。
fn asset_immutable(uri: &axum::http::Uri, path: &str) -> bool {
    let Some(expected) = render::asset_ver_for(path) else {
        return false;
    };
    let Some(query) = uri.query() else {
        return false;
    };
    query
        .split('&')
        .any(|kv| matches!(kv.strip_prefix("v="), Some(v) if v == expected))
}

/// 上传文件：支持 Range 请求（视频拖动进度条必需）、ETag 协商与流式输出
pub async fn upload_file(State(st): State<AppState>, headers: HeaderMap, Path(path): Path<String>) -> Response {
    let Some(rel) = media::safe_rel_path(&path) else {
        return file_missing(&headers);
    };
    let full = st.cfg.data_dir.join("uploads").join(&rel);

    let meta = match tokio::fs::metadata(&full).await {
        Ok(meta) if meta.is_file() => meta,
        _ => return file_missing(&headers),
    };
    let size = meta.len();
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let etag = format!("\"{:x}-{:x}\"", size, modified);

    if let Some(inm) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) {
        if inm.trim().trim_start_matches("W/") == etag {
            let mut res = Response::new(Body::empty());
            *res.status_mut() = StatusCode::NOT_MODIFIED;
            if let Ok(value) = HeaderValue::from_str(&etag) {
                res.headers_mut().insert(header::ETAG, value);
            }
            res.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=31536000, immutable"),
            );
            return res;
        }
    }

    let mime = st
        .media
        .get(&rel)
        .map(|m| m.mime)
        .unwrap_or_else(|| mime_guess::from_path(&full).first_or_octet_stream().to_string());

    let mut file = match tokio::fs::File::open(&full).await {
        Ok(f) => f,
        Err(_) => return file_missing(&headers),
    };

    let range = parse_range(&headers, size);
    // 区间不可满足要回 416（带 Content-Range: bytes */size），
    // 而不是悄悄回整文件 200：播放器会以为服务器不支持 seek。
    if range == Some(None) {
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
        if let Ok(value) = HeaderValue::from_str(&format!("bytes */{size}")) {
            res.headers_mut().insert(header::CONTENT_RANGE, value);
        }
        res.headers_mut()
            .insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        return res;
    }
    let (status, start, len) = match range {
        Some(Some((start, end))) if start < size => (StatusCode::PARTIAL_CONTENT, start, end - start + 1),
        _ => (StatusCode::OK, 0, size),
    };

    if start > 0 {
        if file.seek(SeekFrom::Start(start)).await.is_err() {
            let lang = crate::i18n::from_headers(&headers, "zh-CN");
            return render::error_page_lang(
                StatusCode::INTERNAL_SERVER_ERROR,
                lang,
                crate::i18n::t(lang, "err.read_failed"),
            );
        }
    }
    let stream = ReaderStream::with_capacity(file.take(len), 64 * 1024);

    let mut res = Response::new(Body::from_stream(stream));
    *res.status_mut() = status;
    let h = res.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&mime).unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Ok(value) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, value);
    }
    if let Ok(value) = HeaderValue::from_str(&etag) {
        h.insert(header::ETAG, value);
    }
    if modified > 0 {
        if let Ok(value) = HeaderValue::from_str(&httpdate(modified)) {
            h.insert(header::LAST_MODIFIED, value);
        }
    }
    h.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=31536000, immutable"),
    );
    if status == StatusCode::PARTIAL_CONTENT {
        if let Some(Some((start, end))) = range {
            if let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}")) {
                h.insert(header::CONTENT_RANGE, value);
            }
        }
    }

    // 能内联的只有「浏览器只会当成子资源渲染」的三类。
    // PDF 不在此列：它可以在同源里跑脚本，内联打开等于把站点交给一个文档格式。
    // SVG 同理，而且它必须是图片里唯一被强制下载的。
    h.insert(header::CONTENT_DISPOSITION, content_disposition(&mime, &rel));
    // SVG 直接打开时可能执行脚本，单独加沙箱（PDF 不需要，阅读器自己有沙箱）
    if mime == "image/svg+xml" {
        h.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'; sandbox"),
        );
    }
    res
}

/// 上传文件的 Content-Disposition。
///
/// 规则只有一条：**能内联的只有浏览器只会当子资源渲染的图片/音视频**，
/// 而且 SVG 还得强制下载（它被直接打开就是一张能跑脚本的网页）。
/// PDF 明确在下载之列 —— 早先这里写过两次同一个头，后写的 `inline`
/// 把前面的 `attachment; filename=…` 覆盖掉了，PDF 一直是内联打开的。
fn content_disposition(mime: &str, rel: &str) -> HeaderValue {
    let inline = mime.starts_with("image/")
        || mime.starts_with("video/")
        || mime.starts_with("audio/");
    let force_download = mime == "image/svg+xml" || mime == "application/pdf";
    if inline && !force_download {
        return HeaderValue::from_static("inline");
    }
    if force_download {
        let raw = rel.rsplit('/').next().unwrap_or("file");
        // 纯 ASCII 且不带引号/反斜杠：直接给文件名
        let simple = raw
            .chars()
            .all(|c| c.is_ascii() && !c.is_ascii_control() && c != '"' && c != '\\');
        let value = if simple {
            format!("attachment; filename=\"{raw}\"")
        } else {
            // 非 ASCII 文件名按 RFC 5987 再给一份 filename*，
            // 老浏览器退回一个安全的 ASCII 名字（保留扩展名）
            let ext = raw.rsplit_once('.').map(|(_, e)| e).filter(|e| e.is_ascii()).unwrap_or("");
            let fallback = if ext.is_empty() { "download".to_string() } else { format!("download.{ext}") };
            let mut encoded = String::with_capacity(raw.len() * 3);
            for b in raw.bytes() {
                if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'~') {
                    encoded.push(b as char);
                } else {
                    encoded.push_str(&format!("%{b:02X}"));
                }
            }
            format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
        };
        if let Ok(header) = HeaderValue::from_str(&value) {
            return header;
        }
    }
    HeaderValue::from_static("attachment")
}

/// 只接受单段 `bytes=` 范围。
///
/// 返回 `None` 表示没有 Range 头（按整文件回）；
/// `Some(None)` 表示有 Range 但**不可满足**（必须回 416）；
/// `Some(Some((start, end)))` 是能给出的区间。
fn parse_range(headers: &HeaderMap, size: u64) -> Option<Option<(u64, u64)>> {
    let raw = headers.get(header::RANGE)?.to_str().ok()?.trim();
    let spec = raw.strip_prefix("bytes=")?;
    if size == 0 {
        return Some(None);
    }
    if spec.contains(',') {
        return None;
    }
    let (start_raw, end_raw) = match spec.split_once('-') {
        Some(v) => v,
        None => return None,
    };
    if start_raw.is_empty() {
        // 后缀范围：最后 N 字节
        let suffix: u64 = match end_raw.trim().parse() {
            Ok(n) => n,
            Err(_) => return None,
        };
        if suffix == 0 {
            return Some(None);
        }
        let start = size.saturating_sub(suffix);
        return Some(Some((start, size.saturating_sub(1))));
    }
    let start: u64 = match start_raw.trim().parse() {
        Ok(n) => n,
        Err(_) => return None,
    };
    // 起点越界要在算 end 之前判：`bytes=9999-` 的 end 会被夹成 size-1，
    // 先比 start > end 会把它误判成「没有 Range」，结果回整文件 200。
    if start >= size {
        return Some(None);
    }
    let end: u64 = if end_raw.trim().is_empty() {
        size.saturating_sub(1)
    } else {
        match end_raw.trim().parse() {
            Ok(n) => n,
            Err(_) => return None,
        }
    };
    if start > end {
        return None;
    }
    Some(Some((start, end.min(size.saturating_sub(1)))))
}

/// RFC 7231 IMF-fixdate，例如 `Sun, 06 Nov 1994 08:49:37 GMT`
fn httpdate(ts: u64) -> String {
    use chrono::{TimeZone, Utc};
    Utc.timestamp_opt(ts as i64, 0)
        .single()
        .map(|d| d.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .unwrap_or_default()
}

/// 健康检查：公开端点上只回答「活着」，内部指标留在后台仪表盘。
/// 把文章数、缓存命中率、媒体体积、运行时长暴露给公网没有收益，
/// 只有信息收集价值——运行时长还能被用来判断服务何时重启过。
pub async fn health(State(_st): State<AppState>) -> Response {
    let mut res = Response::new(Body::from("{\"status\":\"ok\"}"));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub async fn fallback(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let lang = crate::i18n::from_headers(&headers, &st.data.load().settings.language);
    not_found(&st, &headers, lang)
}

#[allow(dead_code)]
fn _assert_into_response(marker: impl IntoResponse) -> Response {
    marker.into_response()
}

#[cfg(test)]
mod tests {
    use super::{content_disposition, parse_range, safe_local_path};
    use axum::http::{header, HeaderMap, HeaderValue};

    fn range_header(raw: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_str(raw).unwrap());
        h
    }

    /// 起点越界必须回 416，而不是悄悄回整文件 200。
    /// 播放器靠这个判断"服务器不支持 seek"，回 200 会让它以为能播却卡住。
    #[test]
    fn unsatisfiable_range_is_reported_as_416() {
        let h = range_header("bytes=9999-");
        assert_eq!(parse_range(&h, 100), Some(None));
        let h = range_header("bytes=-0");
        assert_eq!(parse_range(&h, 100), Some(None));
        // 文件长度为 0 时任何 Range 都不可满足
        let h = range_header("bytes=0-10");
        assert_eq!(parse_range(&h, 0), Some(None));
    }

    /// 正常区间、后缀区间、开区间都要能算对。
    #[test]
    fn satisfiable_ranges_are_clamped() {
        assert_eq!(parse_range(&range_header("bytes=0-9"), 100), Some(Some((0, 9))));
        assert_eq!(parse_range(&range_header("bytes=90-"), 100), Some(Some((90, 99))));
        assert_eq!(parse_range(&range_header("bytes=-10"), 100), Some(Some((90, 99))));
        // 终点超出文件尾要夹到 size-1
        assert_eq!(parse_range(&range_header("bytes=95-999"), 100), Some(Some((95, 99))));
        // 没有 Range 头 → None（按整文件回）
        assert_eq!(parse_range(&HeaderMap::new(), 100), None);
        // 多段范围不支持 → 退回整文件
        assert_eq!(parse_range(&range_header("bytes=0-1,5-6"), 100), None);
    }

    /// 搜索命中的独立页面必须给出 `/p/` 链接。
    /// 以前一律拼 `/post/`，「关于」这类页面点进去就是 404。
    #[test]
    fn search_doc_paths_match_their_routes() {
        use crate::model::{Post, SearchDoc, KIND_PAGE, KIND_POST, STATUS_PUBLISHED};
        let base = Post {
            id: "1".into(),
            slug: "about".into(),
            title: "关于".into(),
            excerpt: String::new(),
            content: "这是一篇关于页面的正文内容".into(),
            tags: vec![],
            status: STATUS_PUBLISHED.into(),
            kind: KIND_POST.into(),
            created_at: 1,
            updated_at: 1,
            published_at: 1,
            views: 0,
            lead: String::new(),
        };
        let post = SearchDoc::new(&base);
        assert_eq!(post.path, "/post/about");

        let mut page = base.clone();
        page.kind = KIND_PAGE.into();
        let doc = SearchDoc::new(&page);
        assert_eq!(doc.path, "/p/about");
    }

    /// 摘要要能在正文里定位到关键词并截出窗口，而且不能重复小写化全文。
    #[test]
    fn snippet_finds_keyword_in_body() {
        use crate::model::{Post, SearchDoc, KIND_POST, STATUS_PUBLISHED};
        let body = format!("{}关键词在这里{}", "前".repeat(200), "后".repeat(200));
        let post = Post {
            id: "1".into(),
            slug: "s".into(),
            title: "标题".into(),
            excerpt: String::new(),
            content: body,
            tags: vec!["标签".into()],
            status: STATUS_PUBLISHED.into(),
            kind: KIND_POST.into(),
            created_at: 1,
            updated_at: 1,
            published_at: 1,
            views: 0,
            lead: String::new(),
        };
        let doc = SearchDoc::new(&post);
        let snippet = super::make_snippet(&doc, "关键词");
        assert!(snippet.contains("关键词"), "摘要里没截到关键词: {snippet}");
        assert!(snippet.starts_with('…'), "窗口前面应该有省略号: {snippet}");
        assert!(snippet.ends_with('…'), "窗口后面应该有省略号: {snippet}");
        assert!(snippet.chars().count() <= 140, "摘要过长: {}", snippet.chars().count());
    }

    /// PDF 必须下载。这条曾经是坏的：同一个响应里先后写过两次
    /// Content-Disposition，后写的 inline 把 attachment 覆盖掉了。
    #[test]
    fn pdf_is_downloaded_not_inlined() {
        let value = content_disposition("application/pdf", "uploads/2026/a.pdf");
        let text = value.to_str().unwrap();
        assert!(text.starts_with("attachment"), "{text}");
        assert!(text.contains("a.pdf"), "{text}");
    }

    /// SVG 是唯一必须强制下载的图片格式；普通图片继续内联。
    #[test]
    fn svg_downloads_while_other_media_inline() {
        let svg = content_disposition("image/svg+xml", "a.svg");
        assert_eq!(svg.to_str().unwrap(), "attachment; filename=\"a.svg\"");
        assert_eq!(content_disposition("image/png", "a.png"), "inline");
        assert_eq!(content_disposition("video/mp4", "a.mp4"), "inline");
        assert_eq!(content_disposition("application/zip", "a.zip"), "attachment");
    }

    /// 非 ASCII 文件名要按 RFC 5987 给出 filename*，并保留一个 ASCII 兜底名。
    #[test]
    fn non_ascii_filename_uses_rfc5987() {
        let value = content_disposition("application/pdf", "报告.pdf");
        let text = value.to_str().unwrap();
        assert!(text.starts_with("attachment"), "{text}");
        assert!(text.contains("filename*=UTF-8''"), "{text}");
        assert!(text.contains("download.pdf"), "{text}");
        assert!(!text.contains("报告"), "头部里不该出现原始 UTF-8: {text}");

        assert_eq!(content_disposition("image/svg+xml", "a.svg"), "attachment; filename=\"a.svg\"");
    }

    #[test]
    /// 结构化数据必须能原样塞进 `<script>`：只要有一个 `<` 出现在字节流里，
    /// HTML 解析器就可能提前闭合脚本块。标题/摘要来自后台和导入，完全不可信。
    #[test]
    fn jsonld_cannot_break_out_of_the_script_tag() {
        let node = serde_json::json!({
            "@context": "https://schema.org",
            "@type": "BlogPosting",
            "headline": "</script><script>alert(1)</script>",
            "description": "a & b > c",
        });
        let out = super::script_json(&node);
        assert!(!out.contains('<'), "输出里不该出现 <: {out}");
        assert!(!out.contains('>'), "输出里不该出现 >: {out}");
        assert!(!out.contains('&'), "输出里不该出现 &: {out}");
        // 转义只影响字节流，解析回来的字符串必须一模一样
        let back: serde_json::Value = serde_json::from_str(&out).expect("必须仍是合法 JSON");
        assert_eq!(back["headline"], node["headline"]);
        assert_eq!(back["description"], node["description"]);
    }

    #[test]
    fn lang_switch_only_returns_local_paths() {
        assert_eq!(safe_local_path("https://blog.example/posts/a?x=1").as_deref(), Some("/posts/a?x=1"));
        assert_eq!(safe_local_path("http://127.0.0.1:8080/tag/rust").as_deref(), Some("/tag/rust"));
        assert_eq!(safe_local_path("/archive"), Some("/archive".to_string()));
        // 开放重定向的几种写法
        assert_eq!(safe_local_path("https://evil.com"), None);
        assert_eq!(safe_local_path("//evil.com/x"), None);
        assert_eq!(safe_local_path("https://evil.com//x"), None);
        assert_eq!(safe_local_path("/\\evil.com"), None);
        assert_eq!(safe_local_path("\\\\evil.com"), None);
        assert_eq!(safe_local_path("/a\r\nSet-Cookie: x=1"), None);
    }
}
