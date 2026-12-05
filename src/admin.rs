use std::net::SocketAddr;
use std::sync::atomic::Ordering;

use axum::body::Body;
use axum::extract::{ConnectInfo, Extension, Multipart, Path, Query, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::Form;
use minijinja::context;
use serde::Deserialize;
use tokio::io::AsyncWriteExt;

use crate::model::*;
use crate::security::{self, CSRF_COOKIE, SESSION_COOKIE};
use crate::{backup, guard, importer, markdown, media, render, smart, store, util, AppState};

/// 单次上传上限（视频也够用）
const MAX_UPLOAD: u64 = 512 * 1024 * 1024;
/// 备份导入上限。超过这个体积的备份基本是打包了媒体文件的整站，应该走文件系统。
const MAX_IMPORT: usize = 90 * 1024 * 1024;
/// 单篇文章正文上限
const MAX_CONTENT: usize = 4 * 1024 * 1024;
/// 智能粘贴的正文上限
const MAX_PASTE: usize = 4 * 1024 * 1024;
/// 标题、摘要这类短字段的上限
const MAX_TITLE: usize = 200;
const MAX_EXCERPT: usize = 600;
const MAX_LEAD: usize = 1200;
const MAX_SETTING: usize = 400;

#[derive(Debug, Clone)]
pub struct AdminUser {
    pub username: String,
    pub token: String,
}

#[derive(Debug, Deserialize)]
pub struct LoginForm {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Deserialize)]
pub struct PostForm {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub lead: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tags: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub kind: String,
    /// `datetime-local` 提交的发布时间，留空表示「立即」。
    #[serde(default)]
    pub published_at: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct SettingsForm {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub tagline: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub footer: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub per_page: String,
    #[serde(default)]
    pub hero_kicker: String,
    #[serde(default)]
    pub hero_title: String,
    #[serde(default)]
    pub language: String,
    // 扩展设置：只有 ext=1（新表单）时才应用，旧缓存表单不会把开关全关掉
    #[serde(default)]
    pub settings_ext: String,
    #[serde(default)]
    pub announcement: String,
    #[serde(default)]
    pub footer_about_url: String,
    #[serde(default)]
    pub footer_show_rss: String,
    #[serde(default)]
    pub footer_show_sitemap: String,
    #[serde(default)]
    pub feed_enabled: String,
    #[serde(default)]
    pub feed_limit: String,
    #[serde(default)]
    pub feed_full_text: String,
    #[serde(default)]
    pub sitemap_enabled: String,
    #[serde(default)]
    pub sitemap_include_posts: String,
    #[serde(default)]
    pub sitemap_lastmod: String,
    #[serde(default)]
    pub feed_include_dates: String,
    #[serde(default)]
    pub comments_enabled: String,
    #[serde(default)]
    pub comments_moderation: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct PasswordForm {
    #[serde(default)]
    pub current: String,
    #[serde(default)]
    pub next: String,
    #[serde(default)]
    pub confirm: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct PreviewForm {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct MediaDeleteForm {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct AboutForm {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct BackupQuery {
    pub ok: Option<String>,
    pub error: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CsrfForm {
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct SmartForm {
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub _csrf: String,
}

#[derive(Debug, Deserialize)]
pub struct ImportQuery {
    pub ok: Option<String>,
    pub error: Option<String>,
    pub detail: Option<String>,
    pub source: Option<String>,
    pub added: Option<usize>,
    pub updated: Option<usize>,
    pub skipped: Option<usize>,
    pub media: Option<usize>,
    pub warn: Option<String>,
}

/* ---------------------------- 鉴权中间件 ---------------------------- */

pub async fn require_admin(State(st): State<AppState>, mut req: Request, next: Next) -> Response {
    let lang = crate::i18n::from_headers(req.headers(), &st.data.load().settings.language);
    // 先把令牌复制出来，再改 req：`cookie_str` 借的是 req.headers()，
    // 借用没结束就 `extensions_mut()` 会撞上借用检查。
    let token = security::cookie_str(req.headers(), SESSION_COOKIE).map(|t| t.to_string());
    if let Some(token) = token {
        if let Some(session) = st.sessions.get(&token) {
            req.extensions_mut().insert(AdminUser { username: session.user, token });
            return crate::i18n::LANG.scope(lang, next.run(req)).await;
        }
    }
    if req.method() == axum::http::Method::GET {
        Redirect::to("/admin/login").into_response()
    } else {
        render::error_page(StatusCode::UNAUTHORIZED, "登录已失效，请重新登录")
    }
}

/// 本次请求该用的 CSRF 令牌。
///
/// 已登录 → 会话里绑定的那一个。令牌与 op_session（HttpOnly）绑定，
/// 所以「在子域写一个自己知道值的 Cookie」这种投毒手法不再成立。
/// 未登录（登录页自身）→ 退回 Cookie 双提交，这一页还没有会话可用。
fn csrf_from(st: &AppState, headers: &HeaderMap) -> String {
    if let Some(token) = security::cookie_str(headers, SESSION_COOKIE) {
        if let Some(session) = st.sessions.get(token) {
            if !session.csrf.is_empty() {
                return session.csrf;
            }
        }
    }
    security::cookie_str(headers, CSRF_COOKIE).unwrap_or_default().to_string()
}

fn csrf_ok(st: &AppState, headers: &HeaderMap, token: &str) -> bool {
    let expected = csrf_from(st, headers);
    !expected.is_empty() && security::constant_time_eq(&expected, token)
}

/// 后台语言从 context 里的 `lang` 读；缺省用站点默认语言。
fn admin_page(st: &AppState, name: &str, ctx: minijinja::Value) -> Response {
    let lang = ctx
        .get_attr("lang")
        .ok()
        .and_then(|v| v.as_str().and_then(crate::i18n::Lang::from_code))
        .or_else(crate::i18n::current)
        .unwrap_or_else(|| crate::i18n::site_default(&st.data.load().settings.language));
    match render::render(st, lang, name, ctx) {
        Ok(html) => render::html_response(html, "no-store"),
        Err(err) => {
            tracing::error!("后台页面渲染失败 {name}: {err:#}");
            render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "后台页面渲染失败")
        }
    }
}

fn redirect_with(path: &str, ok: &str) -> Response {
    Redirect::to(&format!("{path}?ok={ok}")).into_response()
}

/* ------------------------------ 登录 ------------------------------ */

pub async fn login_page(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(token) = security::cookie_value(&headers, SESSION_COOKIE) {
        if st.sessions.get(&token).is_some() {
            return Redirect::to("/admin").into_response();
        }
    }
    let data = st.data.load_full();
    let lang = crate::i18n::from_headers(&headers, &data.settings.language);
    admin_page(
        &st,
        "admin/login.html",
        context! { site => &data.settings, error => false, lang => lang.code() },
    )
}

pub async fn login_submit(
    State(st): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    let ip = guard::real_ip(&headers, addr, st.cfg.trust_proxy, st.cfg.trusted_hops);
    let key = ip.to_string();
    let data = st.data.load_full();
    let settings = &data.settings;

    // 超长输入直接拒，不让它进入哈希计算
    if form.username.len() > 64 || form.password.len() > 256 || form.username.trim().is_empty() {
        tracing::warn!(target: "security", %ip, "登录字段格式异常");
        return login_reject(&st, settings, &headers, "admin.login.err.bad", None);
    }

    // 一、这个来源 / 这个账号还能不能试
    let verdict = st.login.check(&key, &form.username);
    if let Some(secs) = verdict.retry_after {
        tracing::warn!(
            target: "security",
            %ip,
            account = %form.username,
            reason = verdict.reason,
            retry_after = secs,
            "登录请求被拦截"
        );
        return login_reject(&st, settings, &headers, "admin.login.err.locked", Some(secs));
    }

    // 二、Argon2 并发闸门。每次校验 19MB 内存，不限并发就等于送对手一个内存炸弹。
    let Some(_permit) = st.login.permit() else {
        tracing::warn!(target: "security", %ip, "登录并发超限");
        return login_reject(&st, settings, &headers, "admin.login.err.busy", Some(2));
    };

    let username = form.username.trim().to_string();
    let password = form.password.clone();
    let store = st.store.clone();
    let guard_handle = st.login.clone();
    // Argon2 是 CPU + 内存密集操作，放到阻塞线程池，避免卡住运行时工作线程
    let (user, ok) = tokio::task::spawn_blocking(move || match store.user(&username) {
        Ok(Some(user)) => {
            let ok = security::verify_password(&user.password_hash, &password);
            (Some(user), ok)
        }
        // 账号不存在也跑一次等价开销的校验，响应时间不泄露账号是否存在
        _ => {
            guard_handle.fake_verify(&password);
            (None, false)
        }
    })
    .await
    .unwrap_or((None, false));

    if user.is_none() || !ok {
        let (ip_hits, user_hits) = st.login.fail(&key, &form.username);
        tracing::warn!(
            target: "security",
            %ip,
            account = %form.username,
            ip_failures = ip_hits,
            account_failures = user_hits,
            "登录失败"
        );
        return login_reject(&st, settings, &headers, "admin.login.err.bad", None);
    }

    st.login.success(&key, &form.username);
    let username = user.map(|u| u.username).unwrap_or_default();
    let token = match st.sessions.create(&username) {
        Ok(token) => token,
        Err(err) => {
            tracing::error!("创建会话失败: {err:#}");
            return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "登录失败，请稍后重试");
        }
    };
    // 必须与会话里绑定的那个值一致：csrf_ok 在已登录时只认 session.csrf，
    // 这里若另发一个随机 Cookie，后台所有表单都会校验失败。
    let csrf = st
        .sessions
        .csrf_of(&token)
        .unwrap_or_else(|| security::random_hex(24));
    tracing::info!(target: "security", %ip, account = %username, "登录成功");

    let mut res = Redirect::to("/admin").into_response();
    let h = res.headers_mut();
    // 按当前请求判断是否 https：后台刚把站点地址改成 https 时，
    // 不用等重启就能给 Cookie 带上 Secure
    let secure = st.is_secure(&headers);
    h.append(
        header::SET_COOKIE,
        security::cookie_header(SESSION_COOKIE, &token, security::SESSION_TTL, true, secure),
    );
    h.append(
        header::SET_COOKIE,
        security::cookie_header(CSRF_COOKIE, &csrf, security::SESSION_TTL, false, secure),
    );
    res
}

/// 登录失败统一出口：文案一致、状态码可带 Retry-After，不给探测者额外信息
fn login_reject(
    st: &AppState,
    settings: &Settings,
    headers: &HeaderMap,
    message_key: &str,
    retry_after: Option<u64>,
) -> Response {
    // 报错文案跟着访客选的语言走，不能固定按站点默认
    let lang = crate::i18n::from_headers(headers, &settings.language);
    let mut res = admin_page(
        st,
        "admin/login.html",
        context! {
            site => settings,
            error => true,
            message => crate::i18n::t(lang, message_key),
            lang => lang.code(),
        },
    );
    if let Some(secs) = retry_after {
        *res.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        if let Ok(value) = HeaderValue::from_str(&secs.to_string()) {
            res.headers_mut().insert(header::RETRY_AFTER, value);
        }
    }
    res
}

pub async fn logout(
    State(st): State<AppState>,
    Extension(user): Extension<AdminUser>,
    headers: HeaderMap,
    Form(form): Form<CsrfForm>,
) -> Response {
    // 退出同样是写操作：没有 CSRF 时，攻击者能用一张外部表单把管理员踢下线
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let mut res = Redirect::to("/admin/login").into_response();
    st.sessions.destroy(&user.token);
    let h = res.headers_mut();
    h.append(header::SET_COOKIE, security::clear_cookie(SESSION_COOKIE));
    h.append(header::SET_COOKIE, security::clear_cookie(CSRF_COOKIE));
    res
}

/* ----------------------------- 仪表盘 ----------------------------- */

pub async fn dashboard(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
) -> Response {
    let user = auth.username;
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    let (hits, misses, entries) = st.cache.stats();
    let hit_rate = if hits + misses > 0 { (hits * 100) / (hits + misses) } else { 0 };
    let (media_count, media_bytes, _, _) = st.media.stats();

    let recent: Vec<PostCard> = data
        .posts
        .iter()
        .take(5)
        .map(|p| PostCard {
            id: p.id.clone(),
            slug: p.slug.clone(),
            title: p.title.clone(),
            excerpt: p.excerpt.clone(),
            date_text: util::fmt_date(p.sort_ts(), crate::i18n::current().unwrap_or(crate::i18n::Lang::Zh)),
            date_iso: util::fmt_iso(p.sort_ts()),
            date_short: util::fmt_short(p.sort_ts()),
            minutes: markdown::reading_minutes(&markdown::plain_text(&p.content)),
            tags: vec![],
            views: st.views.of(&p.id),
        })
        .collect();

    let top: Vec<serde_json::Value> = st
        .views
        .top(5)
        .into_iter()
        .filter_map(|(id, count)| {
            data.post_by_id(&id).map(|p| {
                serde_json::json!({ "title": p.title, "slug": p.slug, "count": count })
            })
        })
        .collect();

    admin_page(
        &st,
        "admin/dashboard.html",
        context! {
            site => &data.settings,
            user => user,
            csrf => csrf,
            active => "dashboard",
            stats => context! {
                posts => data.posts.len(),
                drafts => data.drafts.len(),
                pages => data.pages.len(),
                tags => data.tags.len(),
                hits => hits,
                misses => misses,
                hit_rate => hit_rate,
                cached => entries,
                uptime => util::human_uptime(st.started.elapsed().as_secs()),
                views => st.views.total(),
                db_size => util::human_size(st.store.db_size()),
                media_count => media_count,
                media_size => util::human_size(media_bytes),
            },
            recent => recent,
            top => top,
        },
    )
}

/* ------------------------------ 文章 ------------------------------ */

#[derive(Debug, Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OkQuery {
    pub ok: Option<String>,
}

pub async fn posts_list(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Query(q): Query<ListQuery>,
) -> Response {
    let user = auth.username;
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    let filter = q.status.clone().unwrap_or_default();
    let pinned = st.store.pinned_ids().unwrap_or_default();

    let mut rows: Vec<serde_json::Value> = Vec::new();
    let iter: Vec<&Post> = match filter.as_str() {
        "draft" => data.drafts.iter().collect(),
        "page" => data.pages.iter().collect(),
        // 「已发布」列表里也要把定时待发的带出来，否则作者保存后再也找不到它。
        _ => data.posts.iter().chain(data.scheduled.iter()).collect(),
    };
    for post in iter {
        rows.push(serde_json::json!({
            "id": post.id,
            "slug": post.slug,
            "title": post.title,
            "status": post.status,
            "kind": post.kind,
            "date": util::fmt_datetime(post.sort_ts()),
            "tag_text": post.tags.join(" · "),
            "views": st.views.of(&post.id),
            "pinned": pinned.contains(&post.id),
        }));
    }

    admin_page(
        &st,
        "admin/posts.html",
        context! {
            site => &data.settings,
            user => user,
            csrf => csrf,
            active => "posts",
            rows => rows,
            filter => filter,
            counts => context! {
                published => data.posts.len() + data.scheduled.len(),
                drafts => data.drafts.len(),
                pages => data.pages.len(),
            },
        },
    )
}

#[derive(Deserialize)]
pub struct PinForm {
    #[serde(default)]
    pub pinned: String,
    #[serde(default)]
    pub _csrf: String,
}

/// 文章置顶。置顶标记单独存表，改完必须换代际清缓存：
/// 首页缓存的是排好序的卡片列表，不重建就看不到顺序变化。
pub async fn post_pin(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<PinForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "置顶操作 CSRF 校验失败");
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let id = limited(&id, 64);
    if !id.is_empty() {
        if let Err(err) = st.store.set_pinned(&id, form.pinned.trim() == "1") {
            tracing::error!("设置置顶失败: {err:#}");
            return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
        }
        st.reload().await;
    }
    Redirect::to("/admin/posts?ok=1").into_response()
}

pub async fn post_new(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
) -> Response {
    let user = auth.username;
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    admin_page(
        &st,
        "admin/edit.html",
        context! {
            site => &data.settings,
            user => user,
            csrf => csrf,
            active => "posts",
            post => serde_json::json!({
                "id": "", "title": "", "slug": "", "excerpt": "", "lead": "",
                "content": "", "tags": "", "status": "published", "kind": "post",
            }),
            published_at => "",
            is_new => true,
            message => "",
        },
    )
}

pub async fn post_edit(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Path(id): Path<String>,
    Query(q): Query<OkQuery>,
) -> Response {
    let user = auth.username;
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    let post = match data.post_by_id(&id) {
        Some(p) => p.clone(),
        None => return render::error_page(StatusCode::NOT_FOUND, "文章不存在"),
    };
    admin_page(
        &st,
        "admin/edit.html",
        context! {
            site => &data.settings,
            user => user,
            csrf => csrf,
            active => "posts",
            post => serde_json::json!({
                "id": post.id,
                "title": post.title,
                "slug": post.slug,
                "excerpt": post.excerpt,
                "lead": post.lead,
                "content": post.content,
                "tags": post.tags.join(", "),
                "status": post.status,
                "kind": post.kind,
            }),
            // 发布时间用 datetime-local 的本地格式回填；填未来时间即定时发布
            published_at => util::fmt_local_input(post.published_at),
            is_new => false,
            ok => q.ok.is_some(),
            message => "",
        },
    )
}

pub async fn post_save(State(st): State<AppState>, headers: HeaderMap, Form(form): Form<PostForm>) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "文章保存 CSRF 校验失败");
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    if form.title.trim().is_empty() {
        return render::error_page(StatusCode::BAD_REQUEST, "标题不能为空");
    }
    // 长度上限：防止一次表单把数据库撑爆，也让列表页渲染保持可控
    if form.title.chars().count() > MAX_TITLE {
        return render::error_page(StatusCode::BAD_REQUEST, "标题过长（上限 200 字）");
    }
    if form.slug.chars().count() > MAX_TITLE {
        return render::error_page(StatusCode::BAD_REQUEST, "别名过长（上限 200 字）");
    }
    if form.excerpt.len() > MAX_EXCERPT {
        return render::error_page(StatusCode::BAD_REQUEST, "摘要过长（上限 600 字节）");
    }
    if form.lead.len() > MAX_LEAD {
        return render::error_page(StatusCode::BAD_REQUEST, "引言过长（上限 1200 字节）");
    }
    if form.content.len() > MAX_CONTENT {
        return render::error_page(StatusCode::PAYLOAD_TOO_LARGE, "正文过长（上限 4MB）");
    }

    let now = util::now_secs();
    let mut post = if form.id.trim().is_empty() {
        Post {
            id: store::new_id(),
            slug: String::new(),
            title: String::new(),
            excerpt: String::new(),
            content: String::new(),
            tags: vec![],
            status: STATUS_PUBLISHED.into(),
            kind: KIND_POST.into(),
            created_at: now,
            updated_at: now,
            published_at: 0,
            views: 0,
            lead: String::new(),
        }
    } else {
        match st.store.get_post(form.id.trim()) {
            Ok(Some(p)) => p,
            _ => return render::error_page(StatusCode::NOT_FOUND, "文章不存在"),
        }
    };

    let desired_slug = if form.slug.trim().is_empty() { &form.title } else { &form.slug };
    let slug = match store::unique_slug(&st.store, desired_slug, Some(post.id.as_str())) {
        Ok(s) => s,
        Err(err) => {
            tracing::error!("生成 slug 失败: {err:#}");
            return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
        }
    };

    post.title = form.title.trim().to_string();
    post.slug = slug;
    post.content = form.content.clone();
    post.tags = store::parse_tags(&form.tags);
    post.lead = form.lead.trim().to_string();
    post.kind = store::kind_or_default(form.kind.trim()).to_string();
    post.status = store::status_or_default(form.status.trim()).to_string();
    post.updated_at = now;

    let plain = markdown::plain_text(&post.content);
    post.excerpt = if form.excerpt.trim().is_empty() {
        markdown::excerpt_from(&plain, 90)
    } else {
        form.excerpt.trim().to_string()
    };

    // 定时发布：填了未来时间就先存着，前台不可见，到点由后台任务自动上线。
    if let Some(ts) = util::parse_local_input(&form.published_at) {
        post.published_at = ts;
    }
    if post.status == STATUS_PUBLISHED && post.published_at == 0 {
        post.published_at = now;
    }

    if let Err(err) = st.store.put_post(&post) {
        tracing::error!("保存文章失败: {err:#}");
        return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
    }
    st.reload().await;

    Redirect::to(&format!("/admin/posts/{}/edit?ok=1", post.id)).into_response()
}

pub async fn post_delete(
    State(st): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Form(form): Form<PostForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    if let Ok(Some(post)) = st.store.get_post(&id) {
        if let Err(err) = st.store.delete_post(&post) {
            tracing::error!("删除文章失败: {err:#}");
        }
    }
    st.reload().await;
    Redirect::to("/admin/posts").into_response()
}

/// 编辑器实时预览：返回渲染后的 HTML 片段。
/// 虽然只有登录态能调用，但仍然校验 CSRF —— 预览会把用户输入渲染成 HTML，
/// 少了这一层就是一条「管理员会话 + 外部表单」的注入链。
pub async fn preview(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<PreviewForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    if form.content.len() > MAX_CONTENT {
        return render::error_page(StatusCode::PAYLOAD_TOO_LARGE, "正文过长（上限 4MB）");
    }
    let (html, _toc) = markdown::render(&form.content);
    let html = media::enhance(&html, &st.media);
    let body = serde_json::json!({ "html": html });
    let mut res = Response::new(Body::from(body.to_string()));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/* ------------------------------ 设置 ------------------------------ */

pub async fn settings_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Query(q): Query<OkQuery>,
) -> Response {
    let user = auth.username;
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    // 站点地址写成裸 IP 就等于把源站坐标公开（挂 CDN 后还能被直接绕过）
    let base_url_is_ip = host_of(&data.settings.base_url)
        .map(|host| host.parse::<std::net::IpAddr>().is_ok())
        .unwrap_or(false);
    admin_page(
        &st,
        "admin/settings.html",
        context! {
            site => &data.settings,
            user => user,
            csrf => csrf,
            active => "settings",
            ok => q.ok.is_some(),
            base_url_is_ip => base_url_is_ip,
            update => crate::updater::status(&st.cfg.data_dir),
        },
    )
}

/// 从 `https://host:port/path` 里取出 host（IPv6 的方括号会去掉）
fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, tail)| tail).unwrap_or(url);
    let host_port = rest.split(['/', '?', '#']).next()?;
    if let Some(stripped) = host_port.strip_prefix('[') {
        return stripped.split(']').next().map(|h| h.to_string());
    }
    Some(host_port.split(':').next()?.to_string())
}

/// 页脚「关于」链接只接受站内路径，避免被改成外链或 javascript: 之类。
/// 留空表示不显示这个链接。
fn sanitize_about_url(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    if !s.starts_with('/') || s.starts_with("//") || s.contains("://") || s.starts_with("/admin") {
        return "/p/about".to_string();
    }
    limited(s, MAX_SETTING)
}

pub async fn settings_save(State(st): State<AppState>, headers: HeaderMap, Form(form): Form<SettingsForm>) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "设置保存 CSRF 校验失败");
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    // 读失败必须直接报错：以前 `unwrap_or_default()` 会在读库出错时
    // 拿一整套默认设置顶上，然后把**默认值**写回库 —— 站点的标题、
    // 页脚、站点地址全被静默清空，比保存失败严重得多。
    let mut settings = match st.store.settings() {
        Ok(Some(s)) => s,
        Ok(None) => Settings::default(),
        Err(err) => {
            tracing::error!("读取设置失败，已拒绝保存以免覆盖: {err:#}");
            return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "读取当前设置失败，请稍后重试");
        }
    };
    // 设置项会进 <title>、meta description 与页脚，长度必须封顶
    settings.title = if form.title.trim().is_empty() {
        settings.title
    } else {
        limited(&form.title, 60)
    };
    settings.tagline = limited(&form.tagline, 120);
    settings.description = limited(&form.description, 300);
    settings.author = limited(&form.author, 40);
    settings.footer = limited(&form.footer, 120);
    settings.base_url = limited(&sanitize_base_url(&form.base_url), MAX_SETTING);
    settings.hero_kicker = limited(&form.hero_kicker, 60);
    settings.hero_title = limited(&form.hero_title, 120);
    settings.per_page = form.per_page.trim().parse::<usize>().unwrap_or(8).clamp(1, 50);
    // 八门语言都要能设成站点默认。以前只认 zh / en，
    // 后台选日语保存后会被静默改回中文——菜单里明明有日语的选项。
    let previous_language = settings.language.clone();
    let requested = form.language.trim();
    settings.language = match crate::i18n::Lang::from_code(requested) {
        Some(lang) => lang.code().to_string(),
        None => "zh-CN".to_string(),
    };

    // 旧页面缓存提交的表单没有这些字段，保持原值，别把开关全关掉。
    if form.settings_ext.trim() == "1" {
        settings.announcement = limited(&form.announcement, 200);
        settings.footer_about_url = sanitize_about_url(&form.footer_about_url);
        settings.footer_show_rss = form.footer_show_rss.trim() == "1";
        settings.footer_show_sitemap = form.footer_show_sitemap.trim() == "1";
        settings.feed_enabled = form.feed_enabled.trim() == "1";
        settings.feed_limit = form
            .feed_limit
            .trim()
            .parse::<usize>()
            .unwrap_or(20)
            .clamp(0, 50);
        settings.feed_full_text = form.feed_full_text.trim() == "1";
        settings.sitemap_enabled = form.sitemap_enabled.trim() == "1";
        settings.sitemap_include_posts = form.sitemap_include_posts.trim() == "1";
        settings.sitemap_lastmod = form.sitemap_lastmod.trim() == "1";
        settings.feed_include_dates = form.feed_include_dates.trim() == "1";
        settings.comments_enabled = form.comments_enabled.trim() == "1";
        settings.comments_moderation = form.comments_moderation.trim() == "1";
    }
    settings.updated_at = util::now_secs();

    if let Err(err) = st.store.save_settings(&settings) {
        tracing::error!("保存设置失败: {err:#}");
        return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
    }
    st.reload().await;
    let mut res = redirect_with("/admin/settings", "1");
    // 访客的 Cookie 优先级高于站点默认。站长刚改完默认语言却看不到变化，
    // 多半是自己以前点过切换、Cookie 还压着——顺手把这次改动同步到自己身上。
    if previous_language != settings.language {
        let cookie = crate::i18n::lang_cookie(&settings.language, st.is_secure(&headers));
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            res.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    res
}

/* --------------------------- 关于页 --------------------------- */

/// 页脚「关于」指向的独立页面。后台可以直接改它的正文，
/// 不必进文章列表找一个叫 about 的「文章」。
const ABOUT_SLUG: &str = "about";

fn find_about(st: &AppState) -> Option<Post> {
    st.data
        .load_full()
        .pages
        .iter()
        .find(|p| p.slug == ABOUT_SLUG)
        .cloned()
}

pub async fn about_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Query(q): Query<OkQuery>,
) -> Response {
    let csrf = csrf_from(&st, &headers);
    let page = find_about(&st);
    let missing = page.is_none();
    admin_page(
        &st,
        "admin/about.html",
        context! {
            site => &st.data.load_full().settings,
            user => auth.username,
            csrf => csrf,
            active => "about",
            ok => q.ok.is_some(),
            missing => missing,
            page => page.as_ref(),
        },
    )
}

pub async fn about_save(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<AboutForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "关于页保存 CSRF 校验失败");
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    if form.content.len() > MAX_CONTENT {
        return render::error_page(StatusCode::PAYLOAD_TOO_LARGE, "正文过长（上限 4MB）");
    }
    let now = util::now_secs();
    let mut page = find_about(&st).unwrap_or_else(|| Post {
        id: store::new_id(),
        slug: ABOUT_SLUG.to_string(),
        title: "关于".to_string(),
        excerpt: String::new(),
        content: String::new(),
        tags: vec![],
        status: STATUS_PUBLISHED.to_string(),
        kind: KIND_PAGE.to_string(),
        created_at: now,
        updated_at: now,
        published_at: now,
        views: 0,
        lead: String::new(),
    });
    page.title = if form.title.trim().is_empty() {
        "关于".to_string()
    } else {
        limited(&form.title, MAX_TITLE)
    };
    page.slug = ABOUT_SLUG.to_string();
    page.content = form.content;
    page.kind = KIND_PAGE.to_string();
    page.status = STATUS_PUBLISHED.to_string();
    page.updated_at = now;
    let plain = markdown::plain_text(&page.content);
    page.excerpt = markdown::excerpt_from(&plain, 90);
    if page.published_at == 0 {
        page.published_at = now;
    }
    if let Err(err) = st.store.put_post(&page) {
        tracing::error!("保存关于页失败: {err:#}");
        return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
    }
    st.reload().await;
    Redirect::to("/admin/about?ok=1").into_response()
}

fn sanitize_base_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    }
}

/// 按字符边界截断到 max 字节，绝不切坏多字节字符
fn limited(raw: &str, max: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.len() <= max {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(max);
    for ch in trimmed.chars() {
        if out.len() + ch.len_utf8() > max {
            break;
        }
        out.push(ch);
    }
    out
}

pub async fn password_save(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Form(form): Form<PasswordForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let username = auth.username;
    // 按**字符**判长，不是字节：`len()` 会让 4 个汉字的密码（12 字节）
    // 轻松通过「至少 8 位」的检查，实际熵远低于要求。
    if form.next.chars().count() < 8 {
        return render::error_page(StatusCode::BAD_REQUEST, "新密码至少 8 位");
    }
    if form.next.chars().count() > 128 {
        return render::error_page(StatusCode::BAD_REQUEST, "新密码过长（上限 128 字符）");
    }
    if form.next != form.confirm {
        return render::error_page(StatusCode::BAD_REQUEST, "两次输入的新密码不一致");
    }
    let user = match st.store.user(&username) {
        Ok(Some(u)) => u,
        _ => return render::error_page(StatusCode::NOT_FOUND, "账号不存在"),
    };
    let current = form.current.clone();
    let hash = user.password_hash.clone();
    let ok = tokio::task::spawn_blocking(move || security::verify_password(&hash, &current))
        .await
        .unwrap_or(false);
    if !ok {
        return render::error_page(StatusCode::BAD_REQUEST, "当前密码不正确");
    }
    let raw = form.next.clone();
    match tokio::task::spawn_blocking(move || security::hash_password(&raw)).await {
        Ok(Ok(new_hash)) => {
            let updated = User { password_hash: new_hash, ..user };
            if let Err(err) = st.store.save_user(&updated) {
                tracing::error!("修改密码失败: {err:#}");
                return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
            }
            // 改密后踢掉其它设备上的会话
            st.sessions.destroy_user(&username, Some(&auth.token));
        }
        _ => {
            tracing::error!("哈希密码失败");
            return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
        }
    }
    redirect_with("/admin/settings", "1")
}

/* ---------------------------- 程序更新 ---------------------------- */

#[derive(Debug, Deserialize)]
pub struct UpdateActionForm {
    #[serde(default)]
    pub _csrf: String,
    /// 只允许传版本号：下载链接一律由服务端重新向 GitHub 核对，
    /// 绝不接收客户端给的 URL，否则后台就成了打内网 / 云元数据的 SSRF 跳板。
    #[serde(default)]
    pub version: String,
}

fn json_ok(value: serde_json::Value) -> Response {
    let mut res = Response::new(Body::from(value.to_string()));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn update_token(st: &AppState, headers: &HeaderMap, form_token: &str) -> bool {
    if csrf_ok(st, headers, form_token) {
        return true;
    }
    headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .map(|t| csrf_ok(st, headers, t))
        .unwrap_or(false)
}

/// 检查 GitHub 上有没有新版本
pub async fn update_check(State(st): State<AppState>, headers: HeaderMap) -> Response {
    let token = headers.get("x-csrf-token").and_then(|v| v.to_str().ok()).unwrap_or("");
    if !update_token(&st, &headers, token) {
        tracing::warn!(target: "security", "检查更新 CSRF 校验失败");
        return json_error(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    match tokio::task::spawn_blocking(crate::updater::check_release).await {
        Ok(Ok(rel)) => {
            let current = crate::updater::Version::parse(crate::updater::current_version())
                .unwrap_or(crate::updater::Version { major: 0, minor: 0, patch: 0 });
            let newer = rel.version > current;
            json_ok(serde_json::json!({
                "version": rel.version.text(),
                "asset": rel.asset,
                "newer": newer,
            }))
        }
        Ok(Err(err)) => {
            // 打全链路：只有外层上下文的话，真实 errno 会永远看不到
            tracing::error!("更新操作失败: {err:#}");
            json_error(StatusCode::BAD_REQUEST, &format!("{err:#}"))
        }
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "检查更新任务失败"),
    }
}

/// 从官方 Release 下载更新包并暂存
pub async fn update_download(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<UpdateActionForm>,
) -> Response {
    if !update_token(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "下载更新包 CSRF 校验失败");
        return json_error(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    let wanted = form.version.trim().trim_start_matches(['v', 'V']).to_string();
    let data_dir = st.cfg.data_dir.clone();
    match tokio::task::spawn_blocking(move || {
        let release = crate::updater::check_release()?;
        if release.version.text() != wanted {
            anyhow::bail!("发现的版本与请求不一致，请重新检查更新");
        }
        crate::updater::stage_release(&release, &data_dir)
    }).await {
        Ok(Ok(info)) => json_ok(serde_json::json!({
            "ok": true,
            "version": info.version.text(),
            "files": info.files,
        })),
        Ok(Err(err)) => {
            // 打全链路：只有外层上下文的话，真实 errno 会永远看不到
            tracing::error!("更新操作失败: {err:#}");
            json_error(StatusCode::BAD_REQUEST, &format!("{err:#}"))
        }
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "下载任务失败"),
    }
}

/// 上传本地打包好的更新包。边收边写盘，超过 128 MB 立即断开。
pub async fn update_upload(
    State(st): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    const MAX: u64 = 128 * 1024 * 1024;
    let mut token = headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let dir = st.cfg.data_dir.join(".updates").join("incoming");
    let _ = std::fs::create_dir_all(&dir);
    let tmp = dir.join(format!("{}.zip", security::random_hex(12)));
    let mut wrote = false;
    let mut total = 0u64;
    let mut too_large = false;
    let mut read_failed = false;

    while let Ok(Some(mut field)) = multipart.next_field().await {
        match field.name().unwrap_or("") {
            "_csrf" => {
                token = field.text().await.unwrap_or_default();
            }
            "file" | "upload" => {
                wrote = true;
                let mut file = match tokio::fs::File::create(&tmp).await {
                    Ok(f) => f,
                    Err(_) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "写入临时文件失败"),
                };
                loop {
                    match field.chunk().await {
                        Ok(Some(chunk)) => {
                            total += chunk.len() as u64;
                            if total > MAX {
                                too_large = true;
                                break;
                            }
                            if file.write_all(&chunk).await.is_err() {
                                read_failed = true;
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(_) => {
                            read_failed = true;
                            break;
                        }
                    }
                }
                // 必须显式 flush 再关闭：tokio 的 File 在 drop 时只是把关闭丢给
                // 阻塞线程池，紧接着的 `std::fs::read(&tmp)` 可能读到还没落盘的
                // 尾巴。实测过一个 4MB 的更新包偶尔缺末尾的 EOCD，报「找不到
                // zip 目录」，隔几秒重传又好了——就是这条竞态。
                let _ = file.flush().await;
                drop(file);
                if too_large || read_failed {
                    break;
                }
            }
            _ => {}
        }
    }

    let result = (|| -> Result<serde_json::Value, (StatusCode, String)> {
        if !wrote {
            return Err((StatusCode::BAD_REQUEST, "请选择更新包".to_string()));
        }
        if too_large {
            return Err((StatusCode::BAD_REQUEST, "更新包超过 128 MB".to_string()));
        }
        if read_failed {
            return Err((StatusCode::BAD_REQUEST, "上传中断，请重试".to_string()));
        }
        if !update_token(&st, &headers, &token) {
            return Err((StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试".to_string()));
        }
        Ok(serde_json::Value::Null)
    })();
    if let Err((status, msg)) = result {
        let _ = std::fs::remove_file(&tmp);
        return json_error(status, &msg);
    }

    let bytes = match std::fs::read(&tmp) {
        Ok(b) => b,
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "读取更新包失败");
        }
    };
    let data_dir = st.cfg.data_dir.clone();
    let tmp_in_job = tmp.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let info = crate::updater::stage(&data_dir, &bytes)?;
        let _ = std::fs::remove_file(&tmp_in_job);
        Ok::<_, anyhow::Error>(info)
    }).await;
    match outcome {
        Ok(Ok(info)) => json_ok(serde_json::json!({
            "ok": true,
            "version": info.version.text(),
            "files": info.files,
        })),
        Ok(Err(err)) => {
            let _ = std::fs::remove_file(&tmp);
            {
                tracing::error!("更新包处理失败: {err:#}");
                json_error(StatusCode::BAD_REQUEST, &format!("{err:#}"))
            }
        }
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "校验更新包失败")
        }
    }
}

/// 安装暂存包并（若配置了 ONPAPER_RESTART_CMD）自动重启
pub async fn update_install(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<UpdateActionForm>,
) -> Response {
    if !update_token(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "安装更新 CSRF 校验失败");
        return json_error(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    let data_dir = st.cfg.data_dir.clone();
    match tokio::task::spawn_blocking(move || crate::updater::install(&data_dir)).await {
        Ok(Ok(info)) => {
            crate::updater::spawn_restart(st.shutdown.clone());
            json_ok(serde_json::json!({ "ok": true, "version": info.version.text() }))
        }
        // `{:#}` 才会把 anyhow 的上下文链一路打出来。以前只回 `to_string()`，
        // 界面上永远只有一个「替换 templates 失败」，底层 errno 被吞掉，
        // 变成彻底没法排查的黑盒。
        Ok(Err(err)) => {
            tracing::error!("安装更新失败: {err:#}");
            json_error(StatusCode::BAD_REQUEST, &format!("{err:#}"))
        }
        Err(err) => {
            tracing::error!("安装任务失败: {err}");
            json_error(StatusCode::INTERNAL_SERVER_ERROR, "安装任务失败")
        }
    }
}

pub async fn update_rollback(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<UpdateActionForm>,
) -> Response {
    if !update_token(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "回滚 CSRF 校验失败");
        return json_error(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    let data_dir = st.cfg.data_dir.clone();
    match tokio::task::spawn_blocking(move || crate::updater::rollback(&data_dir)).await {
        Ok(Ok(version)) => {
            crate::updater::spawn_restart(st.shutdown.clone());
            json_ok(serde_json::json!({ "ok": true, "version": version }))
        }
        Ok(Err(err)) => {
            // 打全链路：只有外层上下文的话，真实 errno 会永远看不到
            tracing::error!("更新操作失败: {err:#}");
            json_error(StatusCode::BAD_REQUEST, &format!("{err:#}"))
        }
        Err(_) => json_error(StatusCode::INTERNAL_SERVER_ERROR, "回滚任务失败"),
    }
}

pub async fn update_discard(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<UpdateActionForm>,
) -> Response {
    if !update_token(&st, &headers, &form._csrf) {
        return json_error(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    crate::updater::discard(&st.cfg.data_dir);
    json_ok(serde_json::json!({ "ok": true }))
}

/* ------------------------------ 上传 ------------------------------ */

/// 流式接收上传，边写盘边校验，避免大文件把内存顶爆
pub async fn upload(
    State(st): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    // 自定义头优先：跨域 HTML 表单无法伪造自定义头；表单字段作为兼容回退。
    // 上传也是写操作，少了这一层就给了「管理员会话 + 外部表单」一条写入链。
    let header_token = headers
        .get("x-csrf-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let mut verified = csrf_ok(&st, &headers, header_token);
    let mut saved: Vec<serde_json::Value> = Vec::new();
    let mut fields = 0usize;

    while let Ok(Some(mut field)) = multipart.next_field().await {
        fields += 1;
        // 一次请求最多带 16 个字段，防止用海量小字段拖慢解析
        if fields > 16 {
            return json_error(StatusCode::BAD_REQUEST, "一次最多上传 16 个文件");
        }
        let name = field.name().unwrap_or("").to_string();
        if name == "_csrf" {
            let token = field.text().await.unwrap_or_default();
            if csrf_ok(&st, &headers, &token) {
                verified = true;
            }
            continue;
        }
        if name != "file" && name != "upload" {
            continue;
        }
        // 必须在落盘之前确认令牌，否则一次伪造请求就能写入垃圾文件
        if !verified {
            return json_error(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
        }
        let stamp = util::fmt_iso(util::now_secs()).replace('-', "");
        let dir = st.cfg.data_dir.join("uploads").join(&stamp);
        if tokio::fs::create_dir_all(&dir).await.is_err() {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "创建上传目录失败");
        }
        let tmp = dir.join(format!(".{}.part", security::random_hex(8)));
        // 兜底清理：任何提前 return / panic 都会把这条守卫 drop 掉，
        // 把还没 rename 成正式文件的半成品删掉。以前「客户端断线」
        // 被当成正常结束，`.part` 就永久留在磁盘上，越积越多。
        struct PartGuard {
            path: std::path::PathBuf,
            armed: bool,
        }
        impl Drop for PartGuard {
            fn drop(&mut self) {
                if self.armed {
                    let _ = std::fs::remove_file(&self.path);
                }
            }
        }
        let mut guard = PartGuard { path: tmp.clone(), armed: true };

        let mut file = match tokio::fs::File::create(&tmp).await {
            Ok(f) => f,
            Err(_) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, "写入文件失败"),
        };

        let mut head: Vec<u8> = Vec::with_capacity(2048);
        let mut total: u64 = 0;
        let mut too_large = false;
        // 读取失败（客户端中断、连接被掐）和写盘失败必须区分对待：
        // 旧代码两种情况都只是 `break`，然后拿一个不完整的文件当成功返回。
        let mut read_failed = false;
        let mut write_failed = false;
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    total += chunk.len() as u64;
                    if total > MAX_UPLOAD {
                        too_large = true;
                        break;
                    }
                    if head.len() < 2048 {
                        let take = (2048 - head.len()).min(chunk.len());
                        head.extend_from_slice(&chunk[..take]);
                    }
                    if file.write_all(&chunk).await.is_err() {
                        write_failed = true;
                        break;
                    }
                }
                Ok(None) => break,
                Err(_) => {
                    read_failed = true;
                    break;
                }
            }
        }
        // 落盘失败就别再往下走：先 flush 再看错误，否则可能吞掉延迟写错误
        let flushed = file.flush().await.is_ok();
        drop(file);

        if too_large {
            return json_error(StatusCode::PAYLOAD_TOO_LARGE, "文件超过 512MB 上限");
        }
        if read_failed || write_failed || !flushed {
            return json_error(
                StatusCode::BAD_REQUEST,
                "上传中断，文件未保存，请重试",
            );
        }
        if total == 0 {
            continue;
        }

        // 按文件头判断真实类型，不信任客户端给的扩展名
        let Some((ext, mime)) = media::sniff(&head) else {
            return json_error(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "无法识别的文件类型，支持图片、视频、音频、PDF 与 zip",
            );
        };
        if !(mime.starts_with("image/")
            || mime.starts_with("video/")
            || mime.starts_with("audio/")
            || mime == "application/pdf"
            || mime == "application/zip")
        {
            return json_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "不支持的文件类型");
        }

        // ---- 图片压缩：PNG → 无损 WebP，JPEG 降采样后按质量 82 重编码 ----
        // 转码是锦上添花：任何一步失败都退回原图，上传不能因此失败。
        let mut out_ext: &'static str = ext;
        let mut out_mime = mime.to_string();
        let mut out_size = total;
        let mut out_bytes: Option<Vec<u8>> = None;
        let mut narrow: Option<media::Optimized> = None;
        let mut out_dims: Option<(u32, u32)> = None;

        if mime.starts_with("image/") && matches!(ext, "png" | "jpg") && total <= 64 * 1024 * 1024 {
            if let Ok(raw) = tokio::fs::read(&tmp).await {
                let src_ext = ext.to_string();
                let job = tokio::task::spawn_blocking(move || {
                    let (opt, img) = media::optimize(&raw, &src_ext)?;
                    let fmt = opt.ext;
                    let small = if img.width() >= media::SRCSET_MIN_WIDTH {
                        media::shrink(&img, fmt, media::SRCSET_WIDTH)
                    } else {
                        None
                    };
                    Some((opt, small))
                })
                .await;
                if let Ok(Some((opt, small))) = job {
                    out_ext = opt.ext;
                    out_mime = opt.mime.to_string();
                    out_size = opt.bytes.len() as u64;
                    out_dims = Some((opt.width, opt.height));
                    out_bytes = Some(opt.bytes);
                    narrow = small;
                }
            }
        }

        let stem = security::random_hex(8);
        let file_name = format!("{stem}.{out_ext}");
        let dest = dir.join(&file_name);
        let stored = match out_bytes {
            Some(bytes) => {
                let ok = tokio::fs::write(&dest, &bytes).await.is_ok();
                let _ = tokio::fs::remove_file(&tmp).await;
                ok
            }
            None => tokio::fs::rename(&tmp, &dest).await.is_ok(),
        };
        if !stored {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, "保存文件失败");
        }
        // 已经落成正式文件，守卫不要再删了（它盯的是 .part）
        guard.armed = false;

        let (width, height) = match out_dims {
            Some((w, h)) => (w, h),
            None if out_mime.starts_with("image/") => {
                // 只读文件头（512KB 足够覆盖 PNG/GIF/WebP 头与 JPEG 的 SOF 段）
                let probed = read_head(&dest, 512 * 1024)
                    .await
                    .as_deref()
                    .and_then(media::probe_image);
                match probed {
                    Some((w, h)) if (1..=20000).contains(&w) && (1..=20000).contains(&h) => (w, h),
                    Some(_) => {
                        let _ = tokio::fs::remove_file(&dest).await;
                        return json_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "图片尺寸异常，已拒绝");
                    }
                    // 这几种格式不做尺寸解析，交给浏览器
                    None if matches!(out_ext, "svg" | "avif" | "heic") => (0, 0),
                    None => {
                        let _ = tokio::fs::remove_file(&dest).await;
                        return json_error(StatusCode::UNSUPPORTED_MEDIA_TYPE, "图片文件损坏或不完整");
                    }
                }
            }
            None => (0, 0),
        };

        let rel = format!("{stamp}/{file_name}");
        let created = util::now_secs();
        st.media.insert(media::MediaMeta {
            path: rel.clone(),
            size: out_size,
            mime: out_mime.clone(),
            width,
            height,
            created,
        });
        // 窄图只为 srcset 存在：单独落一份并登记进索引，不改变返回给前端的 url
        if let Some(small) = narrow {
            if let Some(vrel) = media::variant_rel(&rel, media::SRCSET_WIDTH) {
                let vfull = st.cfg.data_dir.join("uploads").join(&vrel);
                if tokio::fs::write(&vfull, &small.bytes).await.is_ok() {
                    st.media.insert(media::MediaMeta {
                        path: vrel,
                        size: small.bytes.len() as u64,
                        mime: small.mime.to_string(),
                        width: small.width,
                        height: small.height,
                        created,
                    });
                }
            }
        }
        saved.push(serde_json::json!({
            "url": format!("/uploads/{rel}"),
            "width": width,
            "height": height,
            "mime": out_mime,
            "size": out_size,
        }));
    }

    if !verified {
        return json_error(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    if saved.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "没有收到文件");
    }
    let body = serde_json::json!({ "files": saved, "url": saved[0]["url"] });
    let mut res = Response::new(Body::from(body.to_string()));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res
}

/// 只读取文件前 limit 个字节，用于探测图片尺寸
async fn read_head(path: &std::path::Path, limit: usize) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let mut buf = vec![0u8; limit];
    let mut read = 0usize;
    while read < limit {
        match file.read(&mut buf[read..]).await {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => break,
        }
    }
    buf.truncate(read);
    Some(buf)
}

fn json_error(status: StatusCode, message: &str) -> Response {
    let body = serde_json::json!({ "error": message });
    let mut res = Response::new(Body::from(body.to_string()));
    *res.status_mut() = status;
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res
}

/* ------------------------------ 媒体库 ------------------------------ */

pub async fn media_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
) -> Response {
    let user = auth.username;
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    // srcset 窄图是上传时派生的，媒体库列表里不单列（删主图时一起删）
    let items: Vec<_> = st
        .media
        .list()
        .into_iter()
        .filter(|m| !media::is_variant(&m.path))
        .collect();
    let used: Vec<serde_json::Value> = items
        .iter()
        .map(|item| {
            let needle = format!("/uploads/{}", item.path);
            let refs = data
                .posts
                .iter()
                .chain(data.pages.iter())
                .chain(data.drafts.iter())
                .chain(data.scheduled.iter())
                .filter(|p| p.content.contains(&needle))
                .count();
            serde_json::json!({
                "path": item.path,
                "url": item.url(),
                "name": item.path.rsplit('/').next().unwrap_or(&item.path),
                "mime": item.mime,
                "size": util::human_size(item.size),
                "date": util::fmt_datetime(item.created),
                "width": item.width,
                "height": item.height,
                "kind": if item.is_video() { "video" } else if item.is_image() { "image" } else { "file" },
                "refs": refs,
            })
        })
        .collect();
    let (count, bytes, images, image_bytes) = st.media.stats();

    admin_page(
        &st,
        "admin/media.html",
        context! {
            site => &data.settings,
            user => user,
            csrf => csrf,
            active => "media",
            items => used,
            stats => context! {
                count => count,
                size => util::human_size(bytes),
                images => images,
                image_size => util::human_size(image_bytes),
            },
        },
    )
}

pub async fn media_delete(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<MediaDeleteForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let Some(rel) = media::safe_rel_path(&form.path) else {
        return render::error_page(StatusCode::BAD_REQUEST, "非法路径");
    };
    let full = st.cfg.data_dir.join("uploads").join(&rel);
    if let Err(err) = tokio::fs::remove_file(&full).await {
        tracing::warn!("删除文件失败 {rel}: {err}");
    }
    // srcset 窄图跟着主图一起删，避免留下永远没人引用的残片
    if let Some(vrel) = media::variant_rel(&rel, media::SRCSET_WIDTH) {
        let vfull = st.cfg.data_dir.join("uploads").join(&vrel);
        let _ = tokio::fs::remove_file(&vfull).await;
        st.media.remove(&vrel);
    }
    st.media.remove(&rel);
    redirect_with("/admin/media", "1")
}

/* ------------------------------ 智能导入 ------------------------------ */

pub async fn import_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Query(q): Query<ImportQuery>,
) -> Response {
    let data = st.data.load_full();
    let warn_list: Vec<String> = q
        .warn
        .as_deref()
        .map(|raw| {
            raw.split('\n')
                .filter(|s| !s.trim().is_empty())
                .take(10)
                .map(|s| s.trim().to_string())
                .collect()
        })
        .unwrap_or_default();
    admin_page(
        &st,
        "admin/import.html",
        context! {
            site => &data.settings,
            user => auth.username,
            csrf => csrf_from(&st, &headers),
            active => "import",
            ok => q.ok,
            error => q.error,
            detail => q.detail,
            result => context! {
                source => q.source.unwrap_or_default(),
                added => q.added.unwrap_or(0),
                updated => q.updated.unwrap_or(0),
                skipped => q.skipped.unwrap_or(0),
                media => q.media.unwrap_or(0),
            },
            warn_list => warn_list,
            preview => Option::<serde_json::Value>::None,
        },
    )
}

/// 智能粘贴：识别格式 → 整理 Markdown → 回填标题/摘要/标签 → 给出可编辑预览
pub async fn smart_preview(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Form(form): Form<SmartForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "智能导入 CSRF 校验失败");
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败，请刷新页面重试");
    }
    if form.text.trim().is_empty() {
        return render::error_page(StatusCode::BAD_REQUEST, "先粘贴一些内容再识别");
    }
    if form.text.len() > MAX_PASTE {
        return render::error_page(StatusCode::PAYLOAD_TOO_LARGE, "粘贴内容超过 4MB");
    }

    let Ok((analysis, warnings)) = run_smart(&st, &form.text) else {
        return render::error_page(
            StatusCode::BAD_REQUEST,
            "这段内容没能识别出来：格式过于异常，建议先在别处转成纯文本再粘贴",
        );
    };
    let (rendered, _toc) = markdown::render(&analysis.markdown);
    let rendered = media::enhance(&rendered, &st.media);
    let data = st.data.load_full();
    let preview = serde_json::json!({
        "format": analysis.format,
        "markdown": analysis.markdown,
        "html": rendered,
        "title": analysis.title,
        "excerpt": analysis.excerpt,
        "tags": analysis.tags.join(", "),
        "lead": analysis.lead,
        "chars": analysis.stats.chars,
        "paragraphs": analysis.stats.paragraphs,
        "headings": analysis.stats.headings,
        "images": analysis.stats.images,
        "lists": analysis.stats.lists,
        "warnings": warnings,
    });

    admin_page(
        &st,
        "admin/import.html",
        context! {
            site => &data.settings,
            user => auth.username,
            csrf => csrf_from(&st, &headers),
            active => "import",
            ok => Option::<String>::None,
            error => Option::<String>::None,
            detail => Option::<String>::None,
            result => context! { source => "", added => 0, updated => 0, skipped => 0, media => 0 },
            warn_list => Vec::<String>::new(),
            preview => preview,
        },
    )
}

/// 编辑器里的「智能整理」：同样的识别流程，返回 JSON 供前端就地替换
pub async fn smart_format(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<SmartForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return json_error(StatusCode::FORBIDDEN, "表单校验失败");
    }
    if form.text.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "正文是空的");
    }
    if form.text.len() > MAX_PASTE {
        return json_error(StatusCode::PAYLOAD_TOO_LARGE, "正文超过 4MB");
    }
    let Ok((analysis, warnings)) = run_smart(&st, &form.text) else {
        return json_error(StatusCode::BAD_REQUEST, "格式过于异常，先转成纯文本再试");
    };
    let body = serde_json::json!({
        "format": analysis.format,
        "markdown": analysis.markdown,
        "title": analysis.title,
        "excerpt": analysis.excerpt,
        "tags": analysis.tags.join(", "),
        "lead": analysis.lead,
        "chars": analysis.stats.chars,
        "images": analysis.stats.images,
        "warnings": warnings,
    });
    let mut res = Response::new(Body::from(body.to_string()));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("application/json; charset=utf-8"));
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// 智能粘贴的公共流程：抽内联图片 → 落盘 → 识别 → 返回分析结果
fn run_smart(st: &AppState, raw: &str) -> Result<(smart::Analysis, Vec<String>), ()> {
    crate::safe::guarded("智能识别", || run_smart_inner(st, raw)).ok_or(())
}

fn run_smart_inner(st: &AppState, raw: &str) -> (smart::Analysis, Vec<String>) {
    let (text, images, mut warnings) = smart::extract_inline_images(raw, 48 * 1024 * 1024);
    let mut text = text;
    if !images.is_empty() {
        let files: Vec<importer::MediaFile> = images
            .iter()
            .enumerate()
            .map(|(idx, img)| importer::MediaFile {
                key: format!("inline-{idx}.{}", img.ext),
                bytes: img.bytes.clone(),
                mime: img.mime.to_string(),
                ext: img.ext.to_string(),
            })
            .collect();
        let uploads = st.cfg.data_dir.join("uploads");
        let (map, more) = importer::persist_media(&files, &uploads, &st.media);
        warnings.extend(more);
        for (idx, img) in images.iter().enumerate() {
            let key = format!("inline-{idx}.{}", img.ext);
            let url = map.get(&key).cloned().unwrap_or_default();
            text = text.replace(&format!("__OP_IMG_{idx}__"), &url);
        }
    }
    text = text.replace("__OP_IMG_SKIPPED__", "");
    let analysis = smart::analyze(&text);
    warnings.extend(analysis.warnings.iter().cloned());
    (analysis, warnings)
}

/* ------------------------------ 备份 ------------------------------ */

pub async fn backup_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Query(q): Query<BackupQuery>,
) -> Response {
    let user = auth.username;
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    let (media_count, media_bytes, _, _) = st.media.stats();
    let snapshots: Vec<serde_json::Value> = backup::list_snapshots(&st.cfg.data_dir)
        .into_iter()
        .map(|(name, size, created)| {
            serde_json::json!({
                "name": name,
                "size": util::human_size(size),
                "date": util::fmt_datetime(created),
            })
        })
        .collect();
    admin_page(
        &st,
        "admin/backup.html",
        context! {
            site => &data.settings,
            user => user,
            csrf => csrf,
            active => "backup",
            ok => q.ok,
            error => q.error,
            detail => q.detail,
            snapshots => snapshots,
            stats => context! {
                posts => data.posts.len() + data.pages.len() + data.drafts.len() + data.scheduled.len(),
                media_count => media_count,
                media_size => util::human_size(media_bytes),
                db_size => util::human_size(st.store.db_size()),
            },
        },
    )
}

/// 立即生成一份本地快照
pub async fn backup_snapshot(State(st): State<AppState>, headers: HeaderMap, Form(form): Form<CsrfForm>) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let data = st.data.load_full();
    // 写全站 JSON + 落盘是纯阻塞活。这里以前直接在 async handler 里同步调用：
    // 默认 worker 数 = CPU 核数，2 核机器上一个手动快照就把两个 worker 全占住，
    // 期间整站请求排队。定时任务那条反而套了 spawn_blocking，手动这条漏了。
    let st2 = st.clone();
    let result = tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        let name = backup::write_snapshot(&st2.cfg.data_dir, &data, &st2.media.list())?;
        // 手动快照同样要限份数：用户连点几次就能把 /data 塞满，
        // 而 /data 常常挂在小容量云盘上。定时任务那边的 prune 管不到这里。
        backup::prune(&st2.cfg.data_dir, 7);
        Ok(name)
    })
    .await;
    match result {
        Ok(Ok(name)) => {
            Redirect::to(&format!(
                "/admin/backup?ok=1&detail={}",
                urlencode(&format!("已创建快照 {name}"))
            ))
            .into_response()
        }
        Ok(Err(err)) => {
            tracing::error!("创建快照失败: {err:#}");
            Redirect::to(&format!("/admin/backup?error={}", urlencode("创建快照失败，请查看日志"))).into_response()
        }
        Err(err) => {
            tracing::error!("创建快照任务异常: {err:#}");
            Redirect::to(&format!("/admin/backup?error={}", urlencode("创建快照失败，请查看日志"))).into_response()
        }
    }
}

pub async fn backup_download(State(st): State<AppState>, Path(name): Path<String>) -> Response {
    let Some(name) = backup::safe_snapshot_name(&name) else {
        return render::error_page(StatusCode::NOT_FOUND, "快照不存在");
    };
    let path = backup::snapshot_dir(&st.cfg.data_dir).join(&name);
    match tokio::fs::read(&path).await {
        Ok(bytes) => download(bytes, "application/json", &name),
        Err(_) => render::error_page(StatusCode::NOT_FOUND, "快照不存在"),
    }
}

pub async fn backup_json(State(st): State<AppState>) -> Response {
    let data = st.data.load_full();
    // 全站序列化到内存同样是阻塞活（几十 MB 正文），必须离开 worker 线程
    let st2 = st.clone();
    let result = tokio::task::spawn_blocking(move || backup::export_json(&data, &st2.media.list())).await;
    match result {
        Ok(Ok(bytes)) => download(bytes, "application/json", "onpaper-backup.json"),
        Ok(Err(err)) => {
            tracing::error!("导出 JSON 失败: {err:#}");
            render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "导出失败")
        }
        Err(err) => {
            tracing::error!("导出 JSON 任务异常: {err:#}");
            render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "导出失败")
        }
    }
}

pub async fn backup_zip(State(st): State<AppState>) -> Response {
    let data = st.data.load_full();
    // 最重的一条：读全部媒体文件 + 全站 deflate。同步跑在 handler 里，
    // 一个 100MB 媒体的站能把 2 核完全堵死几十秒。
    let st2 = st.clone();
    let result = tokio::task::spawn_blocking(move || backup::export_zip(&data, &st2.media.list())).await;
    match result {
        Ok(Ok(bytes)) => download(bytes, "application/zip", "onpaper-export.zip"),
        Ok(Err(err)) => {
            tracing::error!("导出 ZIP 失败: {err:#}");
            render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "导出失败")
        }
        Err(err) => {
            tracing::error!("导出 ZIP 任务异常: {err:#}");
            render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "导出失败")
        }
    }
}

fn download(bytes: Vec<u8>, mime: &'static str, filename: &str) -> Response {
    let mut res = Response::new(Body::from(bytes));
    res.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    res.headers_mut().insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
            .unwrap_or_else(|_| HeaderValue::from_static("attachment")),
    );
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

pub async fn backup_import(
    State(st): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Response {
    let mut file: Option<(String, Vec<u8>)> = None;
    let mut replace = false;
    let mut csrf = String::new();

    while let Ok(Some(mut field)) = multipart.next_field().await {
        match field.name().unwrap_or("") {
            "_csrf" => csrf = field.text().await.unwrap_or_default(),
            "mode" => {
                let value = field.text().await.unwrap_or_default();
                replace = value == "replace";
            }
            "file" => {
                let name = field.file_name().unwrap_or("backup").to_string();
                // 边读边卡上限：先 bytes() 读进内存再检查，等于把 512MB 直接塞进堆
                let mut buf: Vec<u8> = Vec::new();
                let mut overflow = false;
                loop {
                    match field.chunk().await {
                        Ok(Some(chunk)) => {
                            if buf.len() + chunk.len() > MAX_IMPORT {
                                overflow = true;
                                break;
                            }
                            buf.extend_from_slice(&chunk);
                        }
                        Ok(None) => break,
                        Err(_) => return render::error_page(StatusCode::BAD_REQUEST, "读取上传文件失败"),
                    }
                }
                if overflow {
                    return render::error_page(StatusCode::PAYLOAD_TOO_LARGE, "备份文件超过 90MB");
                }
                file = Some((name, buf));
            }
            _ => {}
        }
    }

    if !csrf_ok(&st, &headers, &csrf) {
        tracing::warn!(target: "security", "备份导入 CSRF 校验失败");
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let Some((name, bytes)) = file else {
        return render::error_page(StatusCode::BAD_REQUEST, "没有收到备份文件");
    };
    if bytes.len() > MAX_IMPORT {
        return render::error_page(StatusCode::PAYLOAD_TOO_LARGE, "备份文件超过 90MB");
    }
    // 极小的 ZIP 不可能是合法备份（EOCD 至少 22 字节，目录项还要更多）
    if bytes.starts_with(b"PK\x03\x04") && bytes.len() < 64 {
        return render::error_page(StatusCode::BAD_REQUEST, "压缩包结构异常");
    }

    // 解析 + 落库都是纯阻塞活（解压、逐篇解析 Markdown、写 redb 事务），
    // 直接在 async 上下文里跑会把 2 个 tokio worker 全占住几十秒，
    // 期间整站不响应。整体移交 blocking 线程池。
    let st2 = st.clone();
    let parsed = tokio::task::spawn_blocking(move || -> Result<_, (StatusCode, String)> {
        let mut bundle = match crate::safe::guarded("备份导入", || importer::import_bytes(&name, &bytes)) {
            Some(Ok(v)) => v,
            Some(Err(err)) => return Err((StatusCode::BAD_REQUEST, format!("{err}"))),
            None => {
                return Err((
                    StatusCode::BAD_REQUEST,
                    "备份包解析失败：结构与声明不符，请确认导出文件完整".to_string(),
                ))
            }
        };

        // 压缩包里的图片一起搬进来，并把正文里的相对路径改写掉
        let uploads = st2.cfg.data_dir.join("uploads");
        let (media_map, media_warnings) = importer::persist_media(&bundle.media, &uploads, &st2.media);
        let media_saved = {
            let mut seen: std::collections::HashSet<&String> = std::collections::HashSet::new();
            for url in media_map.values() {
                seen.insert(url);
            }
            seen.len()
        };
        importer::rewrite_media_links(&mut bundle.posts, &media_map);

        let mut warnings = bundle.warnings;
        warnings.extend(media_warnings);
        // 站点信息（Kite 的 kite.yaml 之类）只带标题 / 描述 / 语言，其余设置不动
        let meta = bundle.meta.take();
        if meta.is_some() {
            warnings.push("站点标题 / 描述 / 语言已按备份更新，可在设置里改回".to_string());
        }
        let source = bundle.source.clone();

        // 覆盖导入前先留一份快照，手滑了还能回去
        if replace {
            let snapshot_data = st2.data.load_full();
            if let Err(err) = backup::write_snapshot(&st2.cfg.data_dir, &snapshot_data, &st2.media.list()) {
                tracing::warn!("覆盖导入前的快照失败: {err:#}");
            }
        }

        let data = st2.data.load_full();
        let imported = backup::Imported {
            posts: bundle.posts,
            settings: bundle.settings,
        };
        let outcome = backup::apply(&st2.store, &data, imported, replace)
            .map_err(|err| (StatusCode::INTERNAL_SERVER_ERROR, format!("{err:#}")))?;

        if let Some(meta) = meta {
            let mut site = data.settings.clone();
            if let Some(value) = meta.title {
                site.title = value;
            }
            if let Some(value) = meta.description {
                site.description = value;
            }
            if let Some(value) = meta.language {
                site.language = value;
            }
            if let Err(err) = st2.store.save_settings(&site) {
                tracing::warn!("导入站点信息失败: {err:#}");
            }
        }
        Ok((outcome, warnings, source, media_saved))
    })
    .await;

    let (outcome, warnings, source, media_saved) = match parsed {
        Ok(Ok(v)) => v,
        Ok(Err((status, msg))) => {
            tracing::warn!("导入失败（{status}）: {msg}");
            if status == StatusCode::BAD_REQUEST {
                return Redirect::to(&format!("/admin/import?error={}", urlencode(&msg))).into_response();
            }
            return render::error_page(status, "导入失败，请查看服务端日志");
        }
        Err(err) => {
            tracing::error!("导入任务失败: {err}");
            return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "导入失败，请查看服务端日志");
        }
    };

    st.reload().await;
    let warning_count = warnings.len();
    let mode = if replace { "覆盖" } else { "合并" };
    // 同一份备份重复导入时 added=0、updated=N，以前只写「新增 0 篇」，
    // 用户以为没导进去。这里直接把实情说清楚。
    let counts = if outcome.added == 0 && outcome.updated > 0 {
        format!(
            "这些文章之前已导入，本次把 {} 篇更新到最新（没有新文章）",
            outcome.updated
        )
    } else {
        format!(
            "新增 {} 篇，更新 {} 篇，跳过 {} 篇，媒体 {} 个",
            outcome.added, outcome.updated, outcome.skipped, media_saved
        )
    };
    let detail = format!(
        "{source} · {mode}导入完成：{counts}{}",
        if warning_count > 0 { format!("，{warning_count} 条提示") } else { String::new() }
    );
    let warn_text = warnings
        .iter()
        .take(8)
        .map(|w| {
            let mut s: String = w.chars().take(140).collect();
            if w.chars().count() > 140 {
                s.push('…');
            }
            s
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut url = format!(
        "/admin/import?ok=1&detail={}&source={}&added={}&updated={}&skipped={}&media={}",
        urlencode(&detail),
        urlencode(&source),
        outcome.added,
        outcome.updated,
        outcome.skipped,
        media_saved
    );
    if !warn_text.is_empty() {
        url.push_str(&format!("&warn={}", urlencode(&warn_text)));
    }
    Redirect::to(&url).into_response()
}

fn urlencode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for byte in input.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/* ------------------------------ 评论审核 ------------------------------ */

pub async fn comments_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Query(q): Query<OkQuery>,
) -> Response {
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    let all = st.store.all_comments().unwrap_or_default();
    let mut pending = all.iter().filter(|c| c.is_pending()).collect::<Vec<_>>();
    let mut approved = all.iter().filter(|c| c.is_approved()).collect::<Vec<_>>();
    pending.sort_by_key(|c| std::cmp::Reverse(c.created_at));
    approved.sort_by_key(|c| std::cmp::Reverse(c.created_at));
    let titles: std::collections::HashMap<&str, &str> = data
        .posts
        .iter()
        .chain(data.pages.iter())
        .chain(data.drafts.iter())
        .chain(data.scheduled.iter())
        .map(|p| (p.id.as_str(), p.title.as_str()))
        .collect();
    let decorate = |list: Vec<&crate::model::Comment>| -> Vec<serde_json::Value> {
        list.into_iter()
            .take(200)
            .map(|c| {
                serde_json::json!({
                    "id": c.id,
                    "post_title": titles.get(c.post_id.as_str()).copied().unwrap_or("（文章已删除）"),
                    "post_id": c.post_id,
                    "author": c.author,
                    "website": c.website,
                    "content": c.content,
                    "date_text": util::fmt_date(c.created_at, crate::i18n::current().unwrap_or(crate::i18n::Lang::Zh)),
                    "ip_masked": c.ip_masked,
                })
            })
            .collect()
    };
    admin_page(
        &st,
        "admin/comments.html",
        context! {
            site => &data.settings,
            user => auth.username,
            csrf => csrf,
            active => "comments",
            ok => q.ok.is_some(),
            pending => decorate(pending),
            approved => decorate(approved),
            pending_count => all.iter().filter(|c| c.is_pending()).count(),
        },
    )
}

pub async fn comments_moderate(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<crate::comments::ModerateForm>,
) -> Response {
    match crate::comments::moderate(&st, &headers, &form) {
        Ok(()) => Redirect::to("/admin/comments?ok=1").into_response(),
        Err(StatusCode::FORBIDDEN) => render::error_page(StatusCode::FORBIDDEN, "表单校验失败"),
        Err(StatusCode::BAD_REQUEST) => render::error_page(StatusCode::BAD_REQUEST, "无效操作"),
        Err(_) => render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "操作失败"),
    }
}

/* ------------------------------ 友链管理 ------------------------------ */

#[derive(Debug, Deserialize)]
pub struct LinkForm {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub logo: String,
    #[serde(default)]
    pub sort: String,
    #[serde(default)]
    pub enabled: String,
    #[serde(default)]
    pub _csrf: String,
}

pub async fn links_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
    Query(q): Query<OkQuery>,
) -> Response {
    let csrf = csrf_from(&st, &headers);
    let data = st.data.load_full();
    let mut links = st.store.all_links().unwrap_or_default();
    links.sort_by(|a, b| a.sort.cmp(&b.sort).then(a.created_at.cmp(&b.created_at)));
    admin_page(
        &st,
        "admin/links.html",
        context! {
            site => &data.settings,
            user => auth.username,
            csrf => csrf,
            active => "links",
            ok => q.ok.is_some(),
            links => links,
        },
    )
}

pub async fn links_save(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LinkForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let name = limited(&form.name, 60);
    let url = crate::comments::clean_link_url(&form.url);
    if name.trim().is_empty() || url.is_empty() {
        return Redirect::to("/admin/links?error=1").into_response();
    }
    let id = if form.id.trim().is_empty() {
        store::new_id()
    } else {
        limited(&form.id, 64)
    };
    let link = Link {
        id,
        name,
        url,
        description: limited(&form.description, 200),
        logo: crate::comments::clean_link_url(&form.logo),
        sort: form.sort.trim().parse::<i64>().unwrap_or(0).clamp(-9999, 9999),
        enabled: form.enabled.trim() == "1",
        created_at: form_sort_created(&st, &form.id),
    };
    if let Err(err) = st.store.put_link(&link) {
        tracing::error!("保存友链失败: {err:#}");
        return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
    }
    // 友链页是缓存页：不换代际清缓存，前台会一直吐新增前的旧列表。
    st.reload().await;
    Redirect::to("/admin/links?ok=1").into_response()
}

/// 编辑时保留原创建时间，新建才用当前时间。
fn form_sort_created(st: &AppState, id: &str) -> i64 {
    if id.is_empty() {
        return util::now_secs();
    }
    st.store.get_link(id).ok().flatten().map(|l| l.created_at).unwrap_or_else(util::now_secs)
}

pub async fn links_delete(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<LinkForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let id = limited(&form.id, 64);
    if !id.is_empty() {
        let _ = st.store.delete_link(&id);
        // 与保存路径同理：删除后必须清缓存，否则前台还留着已删的卡片。
        st.reload().await;
    }
    Redirect::to("/admin/links?ok=1").into_response()
}

/* ------------------------------ 站点统计 ------------------------------ */

#[derive(Deserialize)]
pub struct TrackingForm {
    #[serde(default)]
    pub tracking_code: String,
    #[serde(default)]
    pub _csrf: String,
}

/// 只接受一条完整的 `<script ...></script>`，且 src 必须是 http(s)。
/// 站长是完全可信的，但限制形状能防止误粘贴整段 HTML 把页面结构弄坏；
/// 而能解析出源地址也意味着 CSP 一定放行得掉，不会出现「保存了却没效果」。
fn sanitize_tracking_code(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 2000 {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if !lower.starts_with("<script") || !lower.ends_with("</script>") {
        return None;
    }
    if lower.matches("<script").count() != 1 || lower.matches("</script>").count() != 1 {
        return None;
    }
    if !(lower.contains("src=\"") || lower.contains("src='")) {
        return None;
    }
    if render::tracking_origins(s).is_empty() {
        return None;
    }
    Some(s.to_string())
}

/// 统计页现在只负责第三方统计（Umami）的配置，不再在服务端存任何访客明细。
/// 访问数据由 Umami 自己收集，服务端热路径零额外开销。
pub async fn stats_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
) -> Response {
    let data = st.data.load_full();
    let tracking_code = data.settings.tracking_code.clone();
    let enabled = !tracking_code.is_empty();
    let dashboard_url = render::tracking_origins(&tracking_code)
        .into_iter()
        .next()
        .unwrap_or_default();
    admin_page(
        &st,
        "admin/stats.html",
        context! {
            site => &data.settings,
            user => auth.username,
            csrf => csrf_from(&st, &headers),
            active => "stats",
            tracking_code => tracking_code,
            enabled => enabled,
            dashboard_url => dashboard_url,
            pending_comments => st.store.all_comments().map(|c| c.iter().filter(|x| x.is_pending()).count()).unwrap_or(0),
        },
    )
}

/// 保存跟踪代码。保存后 reload 会换代际、清缓存、重建页面与 CSP，
/// 所以前台不需要刷新 CDN 之外的任何东西就能立刻生效。
pub async fn stats_tracking_save(
    State(st): State<AppState>,
    headers: HeaderMap,
    Form(form): Form<TrackingForm>,
) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        tracing::warn!(target: "security", "跟踪代码保存 CSRF 校验失败");
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    let code = if form.tracking_code.trim().is_empty() {
        String::new()
    } else {
        match sanitize_tracking_code(&form.tracking_code) {
            Some(c) => c,
            None => return render::error_page(StatusCode::BAD_REQUEST, "跟踪代码格式不正确：需要一段完整的 <script src=\"https://…\"></script>"),
        }
    };
    let mut settings = match st.store.settings() {
        Ok(Some(s)) => s,
        Ok(None) => Settings::default(),
        Err(err) => {
            tracing::error!("读取设置失败，已拒绝保存以免覆盖: {err:#}");
            return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "读取当前设置失败，请稍后重试");
        }
    };
    settings.tracking_code = code;
    settings.updated_at = util::now_secs();
    if let Err(err) = st.store.save_settings(&settings) {
        tracing::error!("保存跟踪代码失败: {err:#}");
        return render::error_page(StatusCode::INTERNAL_SERVER_ERROR, "保存失败");
    }
    st.reload().await;
    redirect_with("/admin/stats", "1")
}

/// 系统监控：纯读内存计数与进程状态，不碰任何热路径。
pub async fn system_page(
    State(st): State<AppState>,
    headers: HeaderMap,
    Extension(auth): Extension<AdminUser>,
) -> Response {
    let uptime = st.started.elapsed().as_secs();
    let (hits, misses, cached) = st.cache.stats();
    let db_bytes = st.store.db_size();
    let posts = st.data.load().posts.len();
    let views = st.views.total();
    let suspicious = st.shield.suspicious.load(Ordering::Relaxed);
    // Linux 上从 /proc 读 RSS；其它平台留空，不影响功能。
    let rss_kb = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmRSS:"))
            .and_then(|l| l.split_whitespace().nth(1)).map(|v| v.to_string()));
    let hit_rate = if hits + misses > 0 {
        format!("{:.1}%", hits as f64 * 100.0 / (hits + misses) as f64)
    } else {
        "—".to_string()
    };
    admin_page(
        &st,
        "admin/system.html",
        context! {
            site => &st.data.load_full().settings,
            user => auth.username,
            csrf => csrf_from(&st, &headers),
            active => "system",
            version => crate::updater::current_version(),
            uptime => format!("{}d {}h {}m", uptime / 86400, (uptime % 86400) / 3600, (uptime % 3600) / 60),
            rss => rss_kb.unwrap_or_else(|| "—".into()),
            db_mb => format!("{:.1}", db_bytes as f64 / 1024.0 / 1024.0),
            posts => posts,
            views => views,
            cache_hits => hits,
            cache_misses => misses,
            cache_pages => cached,
            hit_rate => hit_rate,
            suspicious => suspicious,
        },
    )
}

/* ------------------------------ 维护 ------------------------------ */

pub async fn cache_clear(State(st): State<AppState>, headers: HeaderMap, Form(form): Form<PostForm>) -> Response {
    if !csrf_ok(&st, &headers, &form._csrf) {
        return render::error_page(StatusCode::FORBIDDEN, "表单校验失败");
    }
    st.reload().await;
    Redirect::to("/admin?ok=1").into_response()
}

#[cfg(test)]
mod exposure_settings_tests {
    use super::sanitize_about_url;

    #[test]
    fn about_link_stays_internal() {
        assert_eq!(sanitize_about_url("/p/about"), "/p/about");
        assert_eq!(sanitize_about_url("  /p/hello  "), "/p/hello");
        assert_eq!(sanitize_about_url(""), "", "留空表示隐藏链接");
        for bad in ["https://evil.example.com", "//evil.example.com", "javascript:alert(1)", "/admin/settings"] {
            assert_eq!(sanitize_about_url(bad), "/p/about", "拒绝 {bad}");
        }
    }
}
