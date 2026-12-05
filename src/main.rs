mod admin;
mod api;
mod archive;
mod backup;
mod comments;
mod guard;
mod i18n;
mod i18n_extra;
mod importer;
mod markdown;
mod media;
mod model;
mod render;
mod safe;
mod sanitize;
mod security;
mod seed;
mod smart;
mod store;
mod updater;
mod util;
mod views;
mod web;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwap;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{header, HeaderName, HeaderValue};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;

use model::SiteData;

pub struct Config {
    pub addr: SocketAddr,
    pub data_dir: PathBuf,
    pub base_url: String,
    pub admin_user: String,
    pub admin_pass: Option<String>,
    /// 只有显式开启时才信任 X-Forwarded-For，默认关闭以防限流被绕过
    pub trust_proxy: bool,
    /// 信任几层反代：XFF 自右向左数第 N 个才是客户端（默认 1）
    pub trusted_hops: usize,
    /// base_url 是 https 时给 Cookie 加 Secure、给响应加 HSTS
    pub secure: bool,
    /// 是否在响应头里带 Server-Timing（默认关闭，格式化浮点数在热路径上很贵）
    pub timing: bool,
}

/// 全局状态。外面只包一层 `Arc`：每个请求都要 clone 一次状态，
/// 12 个 `Arc` 字段逐个 clone/drop 就是 24 次原子操作，
/// 火焰图里这一项占了 10%——包成单层之后只剩 1 次。
#[derive(Clone)]
pub struct AppState(Arc<Inner>);

pub struct Inner {
    pub cfg: Arc<Config>,
    pub store: Arc<store::Store>,
    pub data: Arc<ArcSwap<SiteData>>,
    pub cache: Arc<render::PageCache>,
    /// 搜索页的有界 LRU：键是访客输入，不能进无界的 PageCache
    pub search: render::SearchCache,
    pub env: Arc<render::Envs>,
    pub assets: Arc<render::Assets>,
    pub media: Arc<media::MediaIndex>,
    pub sessions: Arc<security::SessionStore>,
    pub login: Arc<guard::LoginGuard>,
    pub shield: Arc<guard::Shield>,
    pub views: Arc<views::ViewCounter>,
    /// 公开 API 的单篇渲染缓存（只在 API 路径上读写，热路径不碰）。
    pub api_html: Arc<api::RenderedCache>,
    /// 浏览量落盘的串行闸门。
    /// 定时任务与退出路径都会「快照 → 写库 → 扣减」，两条路径若同时跑，
    /// 同一批增量会被写两遍（DB 多算），扣减也会互相踩。
    /// 只在这两条冷路径上取锁，命中路径完全不碰。
    pub views_flush: std::sync::Mutex<()>,
    /// `base_url()` 的缓存：稳态下只做一次原子装载（Arc 克隆），零分配。
    /// 只在启动与改稿后重算（`refresh_base_url`），不在请求路径上。
    /// 用 `String` 而不是 `str`：`ArcSwap` 的 `RefCnt` 要求 `Sized`。
    pub base_url_cell: Arc<ArcSwap<String>>,
    /// 后台装完更新后用它触发优雅退出；由 systemd / Docker 的重启策略拉起新版本。
    /// 只在更新这一条冷路径上 notify，命中路径零开销。
    pub shutdown: Arc<tokio::sync::Notify>,
    pub started: Instant,
}

impl std::ops::Deref for AppState {
    type Target = Inner;
    #[inline]
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl AppState {
    /// 写操作之后重建内存索引并清空页面缓存
    /// 重建索引，并把公开页面重新预热。
    ///
    /// 读库 + 解析全部正文是纯阻塞活。以前它直接在 async 线程上跑：
    /// 站长点一次保存，所有正在读的请求就跟着排队等这一次全量重建。
    /// 现在丢给 blocking 线程池，await 回来后数据已经换好 ——
    /// 顺序没变（保存完立刻重定向能看到新内容），但 worker 不再被占住。
    pub async fn reload(&self) {
        let st = self.clone();
        if let Err(err) = tokio::task::spawn_blocking(move || st.reload_blocking()).await {
            tracing::error!("重建索引任务失败: {err}");
        }
    }

    fn reload_blocking(&self) {
        // 先换代际，再换索引：正在构建的旧页面会在 insert 时被丢掉，
        // 不会把「改稿前拿到的数据」持久写回缓存覆盖新内容。
        render::bump_generation();
        match store::load_site(&self.store) {
            Ok(data) => {
                // CSP 必须与即将重建的缓存页同代际：先更新，再清缓存预热。
                render::set_tracking_csp(&data.settings.tracking_code);
                self.data.store(Arc::new(data));
                self.refresh_base_url();
                self.cache.clear();
                // 搜索页是独立的有界 LRU，改稿后不清就会一直吐旧结果到重启。
                self.search.clear();
                // 预热本来就在 blocking 线程里，直接跑，不再多套一层
                web::prewarm(self);
            }
            Err(err) => tracing::error!("重建索引失败: {err:#}"),
        }
    }

    /// 对外的站点基地址。**绝不回落到监听地址**——监听地址常常是
    /// `127.0.0.1:8080` 或内网端口，写进 RSS / Sitemap 就等于把源站
    /// 的内网坐标公开（挂 CDN 之后更是直接被绕过）。
    ///
    /// 优先级：后台「站点地址」→ 环境变量 ONPAPER_BASE_URL → 空。
    /// 为空时 RSS / Sitemap 一律输出站内相对路径，宁可少一点绝对链接，
    /// 也不把服务器信息带出去。
    ///
    /// 返回 `Arc<String>`：克隆一次只是一条原子加，热路径零分配。
    /// 值在启动与每次改稿时算好放进 `base_url_cell`（见 `refresh_base_url`）。
    #[inline]
    pub fn base_url(&self) -> Arc<String> {
        self.base_url_cell.load_full()
    }

    /// 重算对外地址。只在启动和改稿后调用，不在请求路径上。
    fn refresh_base_url(&self) {
        let data = self.data.load();
        let configured = data.settings.base_url.trim();
        let raw = if !configured.is_empty() {
            configured
        } else {
            self.cfg.base_url.trim()
        };
        let origin = origin_of(raw);
        // 后台把地址改成 https 之后，缓存里的安全头要立刻带上 HSTS
        render::set_secure(self.cfg.secure || is_https(&origin));
        self.base_url_cell.store(Arc::new(origin));
    }

    /// 当前请求是否走 HTTPS。
    ///
    /// 以前只看启动时算出来的 `cfg.secure`：后台把「站点地址」改成
    /// `https://…` 之后，Cookie 的 `Secure` 和 HSTS 都要等重启才生效——
    /// 中间这段时间的会话 Cookie 会明文发出去。
    /// 现在按请求判断：环境变量开启 → 后台配了 https → 反代声明了
    /// `X-Forwarded-Proto: https`（仅在信任反代时）三者取或。
    #[inline]
    pub fn is_secure(&self, headers: &axum::http::HeaderMap) -> bool {
        if self.cfg.secure || render::secure_flag() {
            return true;
        }
        let base = self.base_url();
        if is_https(&base) {
            return true;
        }
        if self.cfg.trust_proxy {
            if let Some(proto) = headers.get("x-forwarded-proto").and_then(|v| v.to_str().ok()) {
                return proto.trim().eq_ignore_ascii_case("https");
            }
        }
        false
    }
}

/// 只保留 `scheme://host[:port]`。
///
/// 路由全部挂在根路径（`/post/{slug}`、`/sitemap.xml` …）。后台一旦填了
/// `https://example.com/blog`，旧代码会把 RSS 里写成
/// `https://example.com/blog/post/x`、robots 里写成
/// `Sitemap: https://example.com/blog/sitemap.xml` —— 这两条在根挂载下
/// 全是 404。这里统一剥掉路径，让绝对链接永远指向真实存在的路由。
fn origin_of(raw: &str) -> String {
    let t = raw.trim().trim_end_matches('/');
    if t.is_empty() {
        return String::new();
    }
    match t.find("://") {
        Some(idx) => {
            let after = &t[idx + 3..];
            match after.find('/') {
                Some(p) => {
                    tracing::warn!(
                        "站点地址带了路径 {t}：路由都挂在根路径，绝对链接已按 {} 生成",
                        &t[..idx + 3 + p]
                    );
                    t[..idx + 3 + p].to_string()
                }
                None => t.to_string(),
            }
        }
        // 没写协议：交给后台的 sanitize_base_url 补 https://
        None => t.to_string(),
    }
}

/// 判断一个 origin 是不是 https。
///
/// 不区分大小写：RFC 3986 规定 scheme 大小写不敏感，`HTTPS://` 完全合法。
/// 只比较小写字面量会让这种地址被判成 http —— Cookie 漏掉 `Secure`、
/// HSTS 也不发，等于悄悄降级。
fn is_https(origin: &str) -> bool {
    origin
        .get(..8)
        .map(|head| head.eq_ignore_ascii_case("https://"))
        .unwrap_or(false)
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

fn env_flag(key: &str) -> bool {
    matches!(
        env_or(key, "").trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on"
    )
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                // 以前这里还挂着 `tower_http=warn`，但项目并不依赖 tower-http，
                // 也从没接过 TraceLayer —— 纯死配置。异常响应现在由
                // `security_headers` 中间件自己记（见那里的注释）。
                .unwrap_or_else(|_| "onpaper=info".into()),
        )
        .with_target(false)
        .compact()
        .init();

    // panic 只影响当前请求：记录位置，别让 stderr 里只剩一段裸 panic 输出
    std::panic::set_hook(Box::new(|info| {
        let at = info.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "未知错误".to_string());
        tracing::error!(target: "onpaper::panic", "请求处理中断 @ {}：{}", at, msg);
    }));

    let workers = std::env::var("ONPAPER_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or_else(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4));

    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .thread_name("onpaper-worker")
        .enable_all()
        .build()?;

    tracing::info!("运行时启动：{workers} 个工作线程");
    runtime.block_on(run())
}

async fn run() -> anyhow::Result<()> {
    let data_dir = PathBuf::from(env_or("ONPAPER_DATA", "./data"));
    std::fs::create_dir_all(&data_dir)?;
    // Windows 上正在运行的 exe 不能覆盖：上次更新只能留下替换标记，
    // 必须赶在监听端口之前补齐，否则新版本要等到再重启一次才生效。
    updater::apply_pending_on_start(&data_dir);

    let addr: SocketAddr = env_or("ONPAPER_ADDR", "0.0.0.0:8080").parse()?;
    // 默认留空：监听地址不等于对外地址，拿它拼绝对链接会把源站坐标写进 RSS
    let base_url = env_or("ONPAPER_BASE_URL", "");
    let admin_user = env_or("ONPAPER_ADMIN_USER", "admin");
    // 空字符串按「没设」处理：docker compose 里 `${ONPAPER_ADMIN_PASS:-}`
    // 在未配置时就会传进来一个空串，若当成真实密码，管理员密码就是空的。
    //
    // **默认口令固定为 `admin`**（用户明确要求：自己装机、内网、1Panel 里
    // 图省事，不愿每次去翻 initial-admin.txt）。这确实不安全 —— 公网部署
    // 请务必用 ONPAPER_ADMIN_PASS 覆盖，或首登后立刻在后台改密码。
    // 首次启动时日志会打一条醒目警告提醒这件事。
    let default_pass = "admin";
    let admin_pass = std::env::var("ONPAPER_ADMIN_PASS")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| default_pass.to_string());

    let store = store::Store::open(&data_dir)?;
    let settings = store::ensure_settings(&store)?;
    // 外部统计脚本的域名要先于首次预warm 放行，否则首页缓存会把拦截版 CSP 烘死。
    render::set_tracking_csp(&settings.tracking_code);

    let seeded = store::seed_if_empty(&store)?;
    if seeded {
        tracing::info!("首次启动，已写入演示内容");
    }

    // 创建管理员账号。密码默认就是 `admin`（见上面 default_pass 的说明），
    // 不再随机生成 —— 用户明确要求默认口令可预期。
    let created = store::ensure_admin(&store, &admin_user, &admin_pass)?;
    // 一次性迁移开关：老数据库里已经有 admin 账号，光改代码里的默认值
    // 不会生效（ensure_admin 只在账号不存在时创建）。设置这个变量启动一次，
    // 把已有账号的密码重置成 ONPAPER_ADMIN_PASS / 默认 admin，之后务必移除。
    if env_flag("ONPAPER_RESET_ADMIN_PASS") {
        store::reset_admin_password(&store, &admin_user, &admin_pass)?;
        tracing::warn!("已重置管理员密码；请立刻移除 ONPAPER_RESET_ADMIN_PASS 并重启");
    }
    if created {
        std::fs::write(
            data_dir.join("initial-admin.txt"),
            format!("{admin_user}\n{admin_pass}\n"),
        )?;
        if admin_pass == default_pass {
            tracing::warn!(
                "  管理员密码是默认的 admin —— 公网部署请立刻在后台「设置 → 修改密码」改掉"
            );
        }
    }

    let site = store::load_site(&store)?;
    let templates_dir = std::env::current_dir()?.join("templates");
    let assets_dir = std::env::current_dir()?.join("assets");
    if !templates_dir.exists() {
        tracing::error!("找不到模板目录: {}", templates_dir.display());
    }
    // 资源必须**先**加载：模板环境一构建就把 `asset_ver` 烘进全局变量，
    // 而预热会在启动时立刻构建默认语言那套环境。顺序反了的话，
    // 最常用的那门语言的 `?v=` 永远是回落值 `1`，改完 CSS 也就永远不会失效。
    let assets = render::Assets::load(&assets_dir)?;
    let env_handle = render::templates(&templates_dir)?;
    // 预热一次，尽早暴露模板语法错误
    let _ = env_handle
        .of(i18n::Lang::Zh)
        .get_template("index.html")
        .map(|t| t.source().len());
    let media_index = Arc::new(media::MediaIndex::load(&data_dir));
    // HTTPS 也可能由反向代理终止，此时 base_url 为空也要能给 Cookie 加 Secure
    let secure = env_flag("ONPAPER_SECURE") || is_https(&base_url);
    // 缓存页的响应头在构造时就要知道要不要加 HSTS，这里先定下来
    render::set_secure(secure);

    let state = AppState(Arc::new(Inner {
        cfg: Arc::new(Config {
            addr,
            data_dir: data_dir.clone(),
            base_url: base_url.clone(),
            admin_user: admin_user.clone(),
            admin_pass: Some(admin_pass.clone()),
            trust_proxy: env_flag("ONPAPER_TRUST_PROXY"),
            trusted_hops: env_or("ONPAPER_TRUSTED_HOPS", "1").trim().parse().unwrap_or(1),
            secure,
            timing: env_flag("ONPAPER_TIMING"),
        }),
        store: store.clone(),
        data: Arc::new(ArcSwap::from_pointee(site)),
        cache: render::PageCache::new(),
        search: render::SearchCache::new(256),
        env: Arc::new(env_handle),
        assets: Arc::new(assets),
        media: media_index,
        sessions: security::SessionStore::new(store.clone(), secure),
        login: guard::LoginGuard::new(),
        shield: guard::Shield::new(
            env_or("ONPAPER_RATE_DYNAMIC", "600").parse().unwrap_or(600),
            env_or("ONPAPER_RATE_ASSETS", "2400").parse().unwrap_or(2400),
        ),
        views: Arc::new(views::ViewCounter::new()),
        api_html: Arc::new(api::RenderedCache::new()),
        views_flush: std::sync::Mutex::new(()),
        base_url_cell: Arc::new(ArcSwap::from_pointee(String::new())),
        shutdown: Arc::new(tokio::sync::Notify::new()),
        started: Instant::now(),
    }));
    // 首次算对外地址；之后每次改稿在 reload_blocking 里重算
    state.refresh_base_url();

    // 后台任务：每小时清理过期会话 + 登录失败计数
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                ticker.tick().await;
                let removed = state.sessions.gc();
                state.login.gc();
                if removed > 0 {
                    tracing::info!("清理过期会话 {removed} 条");
                }
            }
        });
    }

    // 后台任务：每 5 分钟把内存里的浏览量增量写回数据库。
    // 以前浏览量只活在进程内存里，重启就归零、卡片恒显 0；
    // 现在定期落盘，写回后再把已落盘的增量从内存扣掉（见 ViewCounter::settle）。
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(300));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let st = state.clone();
                // 整个「快照 → 写库 → 扣减」在 blocking 线程里一次做完，
                // 并且和退出路径共用同一把闸门：两条路径同时跑会把同一批
                // 增量写两遍（DB 多算），扣减也会互相踩。
                let _ = tokio::task::spawn_blocking(move || {
                    let n = flush_views(&st);
                    if n > 0 {
                        tracing::debug!("浏览量已落盘 {n} 篇");
                    }
                })
                .await;
            }
        });
    }

    // 后台任务：每日本地快照，保留最近 7 份
    {
        let state = state.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
            loop {
                let data = state.data.load_full();
                // 每日快照也要离开 worker 线程：整站 JSON 序列化 + 落盘
                // 在 2 核机器上能把整站堵住几秒。这条以前是「看似无害的
                // 定时任务」里唯一还留在 async 上下文中的阻塞调用。
                let st2 = state.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    match backup::write_snapshot(&st2.cfg.data_dir, &data, &st2.media.list()) {
                        Ok(name) => {
                            tracing::info!("已生成每日快照 {name}");
                            // 注释一直写着「保留最近 7 份」，但从来没真的清过 ——
                            // 一年下来 365 个 JSON，小博客也能堆到几十 MB，
                            // 而 /data 常常挂在小容量云盘上。prune 只删自己写的
                            // backup-*.json，不会碰别的文件。
                            backup::prune(&st2.cfg.data_dir, 7);
                        }
                        Err(err) => tracing::warn!("生成快照失败: {err:#}"),
                    }
                })
                .await;
                tokio::time::sleep(std::time::Duration::from_secs(24 * 3600)).await;
            }
        });
    }

    // 后台任务：每 30 秒看一眼定时文章有没有到点。
    // 索引是按「当前时间」建的，如果不重建，把发布时间填到明天的那篇
    // 明天也不会自动上线。只读一个 i64 比较，没到点什么都不做。
    {
        let state = state.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let due = {
                    let data = state.data.load();
                    data.due(crate::util::now_secs())
                };
                if due {
                    tracing::info!("定时文章到点，重建索引");
                    state.reload().await;
                }
            }
        });
    }

    // 启动即预热：所有公开页面提前渲染 + 预压缩，首位访客也是缓存命中
    {
        let state = state.clone();
        tokio::task::spawn_blocking(move || web::prewarm(&state));
    }

    // 后台默认只允许 8MB 表单；上传与导入各自放宽，避免一个全局 600MB 的口子
    let protected = Router::new()
        .route("/admin", get(admin::dashboard))
        .route("/admin/comments", get(admin::comments_page))
        .route("/admin/comments/moderate", post(admin::comments_moderate))
        .route("/admin/links", get(admin::links_page))
        .route("/admin/links/save", post(admin::links_save))
        .route("/admin/links/delete", post(admin::links_delete))
        .route("/admin/stats", get(admin::stats_page))
        .route("/admin/stats/tracking", post(admin::stats_tracking_save))
        .route("/admin/system", get(admin::system_page))
        .route("/admin/posts", get(admin::posts_list))
        .route("/admin/posts/new", get(admin::post_new))
        .route("/admin/posts/{id}/edit", get(admin::post_edit))
        .route("/admin/posts/save", post(admin::post_save))
        .route("/admin/posts/{id}/delete", post(admin::post_delete))
        .route("/admin/posts/{id}/pin", post(admin::post_pin))
        .route("/admin/preview", post(admin::preview))
        .route("/admin/media", get(admin::media_page))
        .route("/admin/media/delete", post(admin::media_delete))
        .route("/admin/import", get(admin::import_page))
        .route(
            "/admin/import/smart",
            post(admin::smart_preview).layer(DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route(
            "/admin/import/format",
            post(admin::smart_format).layer(DefaultBodyLimit::max(10 * 1024 * 1024)),
        )
        .route("/admin/backup", get(admin::backup_page))
        .route("/admin/backup/snapshot", post(admin::backup_snapshot))
        .route("/admin/backup/file/{name}", get(admin::backup_download))
        .route("/admin/backup/export.json", get(admin::backup_json))
        .route("/admin/backup/export.zip", get(admin::backup_zip))
        .route(
            "/admin/backup/import",
            post(admin::backup_import).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route("/admin/settings", get(admin::settings_page))
        .route("/admin/settings/save", post(admin::settings_save))
        .route("/admin/about", get(admin::about_page))
        .route("/admin/about/save", post(admin::about_save))
        .route("/admin/settings/update/check", post(admin::update_check))
        .route("/admin/settings/update/download", post(admin::update_download))
        .route(
            "/admin/settings/update/upload",
            post(admin::update_upload).layer(DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route("/admin/settings/update/install", post(admin::update_install))
        .route("/admin/settings/update/rollback", post(admin::update_rollback))
        .route("/admin/settings/update/discard", post(admin::update_discard))
        .route("/admin/password", post(admin::password_save))
        .route(
            "/admin/upload",
            post(admin::upload).layer(DefaultBodyLimit::max(600 * 1024 * 1024)),
        )
        .route("/admin/cache/clear", post(admin::cache_clear))
        .route("/admin/logout", post(admin::logout))
        .layer(DefaultBodyLimit::max(8 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), admin::require_admin));

    let app = Router::new()
        .route("/", get(web::index))
        .route("/page/{page}", get(web::index))
        .route("/post/{slug}", get(web::post_detail))
        .route("/p/{slug}", get(web::page_detail))
        .route("/tag/{slug}", get(web::tag_detail))
        .route("/tags", get(web::tags_index))
        .route("/archive", get(web::archive))
        .route("/search", get(web::search))
        // 页面是缓存直出的，浏览量必须单独取一次，否则永远是渲染那一刻的数字
        .route("/views/{id}", get(web::views_json))
        // 评论由文章页下方的脚本异步加载，不进整页缓存
        .route("/api/comments/{post_id}", get(comments::list))
        .route("/api/comments", post(comments::submit))
        // 开放只读 API（Halo 对标）：单独命名空间，限流独立
        .route("/api/v1/posts", get(api::posts))
        .route("/api/v1/posts/{slug}", get(api::post_detail))
        .route("/api/v1/tags", get(api::tags))
        .route("/api/v1/search", get(api::search))
        .route("/api/v1/links", get(api::links))
        .route("/links", get(web::links_page))
        .route("/feed.xml", get(web::feed))
        // 老读者的订阅地址五花八门，别名一律指向同一个 feed，
        // 从 WordPress / Hexo 迁过来的订阅不会断
        .route("/rss.xml", get(web::feed))
        .route("/atom.xml", get(web::feed))
        .route("/feed", get(web::feed))
        .route("/rss", get(web::feed))
        .route("/sitemap.xml", get(web::sitemap))
        .route("/robots.txt", get(web::robots))
        .route("/manifest.webmanifest", get(web::manifest))
        .route("/favicon.svg", get(web::favicon))
        .route("/favicon.ico", get(web::favicon))
        .route("/healthz", get(web::health))
        .route("/lang/{code}", get(web::set_lang))
        .route("/assets/{*path}", get(web::asset))
        .route("/uploads/{*path}", get(web::upload_file))
        .route("/admin/login", get(admin::login_page).post(admin::login_submit))
        .merge(protected)
        .fallback(web::fallback)
        .layer(DefaultBodyLimit::max(4 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(state.clone(), security_headers))
        // 最外层：被限速拦下的请求连模板渲染、安全头拼装的成本都不用付
        .layer(middleware::from_fn_with_state(state.clone(), guard::shield_middleware))
        .with_state(state.clone());

    // 监听套接字上设 TCP_NODELAY，accept 出来的每条连接都会继承。
    // 一个页面要发十几个小响应，开着 Nagle 每个都得等对端 ACK 才发下一段——
    // 回环上感觉不到，真实网络 RTT 30ms 时首屏会平白多等好几十毫秒。
    // Go 的 net/http 默认就开，这里补上。
    let sock = if addr.is_ipv4() {
        tokio::net::TcpSocket::new_v4()?
    } else {
        tokio::net::TcpSocket::new_v6()?
    };
    sock.set_reuseaddr(true)?;
    sock.set_nodelay(true)?;
    sock.bind(addr)?;
    let listener = sock.listen(1024)?;

    tracing::info!("──────────────────────────────────────────");
    tracing::info!("  纸上 · OnPaper 已启动");
    tracing::info!("  版本      v{}", env!("CARGO_PKG_VERSION"));
    tracing::info!("  监听      http://{addr}");
    tracing::info!("  数据目录  {}", data_dir.display());
    tracing::info!("  站点标题  {}", settings.title);
    tracing::info!("  管理员    {admin_user}");
    if created {
        tracing::warn!("  初始密码  {admin_pass}   （已写入 data/initial-admin.txt，请尽快修改）");
    }
    tracing::info!("  演示数据  {}", if seeded { "已写入" } else { "已存在，跳过" });
    tracing::info!(
        "  反向代理  {}",
        if env_flag("ONPAPER_TRUST_PROXY") { "信任 X-Forwarded-For" } else { "不信任转发头（直连部署）" }
    );
    tracing::info!("──────────────────────────────────────────");

    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal(state.shutdown.clone()))
    .await?;

    tracing::info!("服务已优雅退出");
    // 退出前把剩在内存里的浏览量落盘，避免最后几分钟的计数白丢。
    // 走同一个 flush_views：定时任务可能正卡在写库上，这里会等它做完再快照，
    // 不会把同一批增量写两遍。
    let flushed = flush_views(&state);
    if flushed > 0 {
        tracing::info!("退出前落盘浏览量 {flushed} 篇");
    }
    Ok(())
}

/// 把内存里的浏览量增量落盘，成功后扣减已落盘部分。
///
/// 定时任务（每 5 分钟）与退出路径共用这一个入口，靠 `views_flush`
/// 串行化 —— 否则两轮快照各扣一次，`settle` 就会越界（见那里的注释）。
/// 只在这两条冷路径上取锁，命中路径完全不碰。
fn flush_views(state: &AppState) -> usize {
    let _guard = match state.views_flush.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    let snapshot = state.views.snapshot();
    if snapshot.is_empty() {
        return 0;
    }
    match state.store.add_views(&snapshot) {
        Ok(n) => {
            state.views.settle(&snapshot);
            n
        }
        Err(err) => {
            tracing::warn!("浏览量落盘失败: {err:#}");
            0
        }
    }
}

async fn shutdown_signal(restart: Arc<tokio::sync::Notify>) {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    // SIGTERM 只有 Unix 有（systemctl stop / docker stop 发的都是它）。
    // `tokio::signal::unix` 整个模块在 Windows 目标下不存在，不包 cfg 就是
    // `could not find unix in signal` —— CI 只跑 ubuntu-latest，正好把这个问题盖住，
    // 但本地 Windows 连 `cargo check` 都过不去。
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut sig) => {
                sig.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    // Windows 没有等价物：ctrl_c 已经覆盖 Ctrl+C / 关闭控制台窗口
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
        _ = restart.notified() => tracing::info!("更新已安装，正在优雅退出以加载新版本"),
    }
    tracing::info!("收到退出信号，正在停止接收新请求");
}

/// 统一安全响应头 + 服务端耗时。
///
/// **稳态命中路径上这里几乎不做事**：缓存页在构造时已经把整套安全头
/// 烘进了响应头模板（见 `render::bake_security_headers`），中间件只做
/// 一次 `contains_key` 就放行。以前是每个请求 10 次 `insert`
/// （名字哈希 + 值校验），45k req/s 下纯属白烧。
/// 只有未缓存的响应（404、/views/{id}、/healthz、后台、上传文件、
/// 静态资源）才走下面那段补全逻辑。
async fn security_headers(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let started = if state.cfg.timing { Some(Instant::now()) } else { None };
    // 静态资源不需要文档级安全头，少写 5 个头就少 5 次哈希插入
    let lean = req.uri().path().starts_with("/assets/");
    let mut res = next.run(req).await;

    let headers = res.headers_mut();
    let baked = headers.contains_key(header::X_CONTENT_TYPE_OPTIONS);
    if !baked {
        headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
        if !lean {
            if headers
                .get(header::CONTENT_TYPE)
                .map(|ct| ct.as_bytes().starts_with(b"text/html"))
                .unwrap_or(false)
            {
                headers.insert(
                    header::VARY,
                    HeaderValue::from_static("Accept-Encoding, Cookie"),
                );
                headers.insert(
                    HeaderName::from_static("cross-origin-resource-policy"),
                    HeaderValue::from_static("same-origin"),
                );
            }
            headers.insert(
                HeaderName::from_static("x-permitted-cross-domain-policies"),
                HeaderValue::from_static("none"),
            );
            headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("SAMEORIGIN"));
            headers.insert(
                header::REFERRER_POLICY,
                HeaderValue::from_static("strict-origin-when-cross-origin"),
            );
            headers.insert(
                HeaderName::from_static("permissions-policy"),
                HeaderValue::from_static("geolocation=(), microphone=(), camera=(), payment=()"),
            );
            headers.insert(
                HeaderName::from_static("cross-origin-opener-policy"),
                HeaderValue::from_static("same-origin"),
            );
            headers.insert(
                HeaderName::from_static("x-dns-prefetch-control"),
                HeaderValue::from_static("off"),
            );
            // 上传文件的 SVG 自己带一份更严的 CSP，别覆盖掉
            if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
                headers.insert(
                    header::CONTENT_SECURITY_POLICY,
                    HeaderValue::from_static(render::CSP),
                );
            }
        }
    }
    // 缓存页自己带了 HSTS；未缓存的响应在这里补。
    // 用 render::secure_flag() 而不是 cfg.secure：后台改成 https 后立刻生效。
    if render::secure_flag() && !headers.contains_key(header::STRICT_TRANSPORT_SECURITY) {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    if let Some(started) = started {
        if let Ok(value) = HeaderValue::from_str(&format!("total;dur={:.1}", started.elapsed().as_secs_f64() * 1000.0)) {
            headers.insert(HeaderName::from_static("server-timing"), value);
        }
    }
    // 这里**不做**异常响应日志：`next.run(req)` 已经把请求移走，要记路径
    // 就得每请求 clone 一次 `Uri`（一次引用计数自增），而 200 命中路径
    // 占了 99.9% 的流量。429 由 `guard` 自己记（它本来就有 ip/path），
    // 5xx 由 `render::error_page_lang` 记（那里有真实原因），都是冷路径。
    res
}

#[cfg(test)]
mod tests {
    use super::is_https;

    /// scheme 大小写不敏感（RFC 3986）。只比小写字面量会让 `HTTPS://…`
    /// 被判成 http —— Cookie 漏掉 Secure、HSTS 也不发，等于悄悄降级。
    #[test]
    fn https_scheme_is_case_insensitive() {
        assert!(is_https("https://example.com"));
        assert!(is_https("HTTPS://example.com"));
        assert!(is_https("HtTpS://example.com:8443"));
        assert!(!is_https("http://example.com"));
        assert!(!is_https("//example.com"));
        assert!(!is_https(""));
        assert!(!is_https("https:/"));
    }
}
