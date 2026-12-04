use serde::{Deserialize, Serialize};

pub const STATUS_PUBLISHED: &str = "published";
pub const STATUS_DRAFT: &str = "draft";
pub const KIND_POST: &str = "post";
pub const KIND_PAGE: &str = "page";

/// 一篇文章（或一个独立页面）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Post {
    pub id: String,
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub excerpt: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub published_at: i64,
    #[serde(default)]
    pub views: u64,
    /// 首屏大字引言，留空则用摘要
    #[serde(default)]
    pub lead: String,
}

impl Post {
    pub fn is_published(&self) -> bool {
        self.status == STATUS_PUBLISHED
    }

    pub fn is_page(&self) -> bool {
        self.kind == KIND_PAGE
    }

    pub fn is_draft(&self) -> bool {
        self.status == STATUS_DRAFT
    }

    /// 已发布文章的时间戳，未发布则回落到创建时间
    pub fn sort_ts(&self) -> i64 {
        if self.published_at > 0 {
            self.published_at
        } else {
            self.created_at
        }
    }
}

/// 站点设置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub title: String,
    pub tagline: String,
    pub description: String,
    pub author: String,
    pub footer: String,
    pub base_url: String,
    pub per_page: usize,
    pub hero_kicker: String,
    pub hero_title: String,
    /// 站点默认界面语言：zh-CN / en。旧数据没有这一项时按中文兜底。
    #[serde(default = "default_language")]
    pub language: String,

    // 以下都是后加的，旧库缺字段时必须走 default，不能让整份设置反序列化失败。
    /// 页脚「关于」链接；留空则不显示该链接。只接受站内路径。
    #[serde(default = "default_about_url")]
    pub footer_about_url: String,
    #[serde(default = "default_true")]
    pub footer_show_rss: bool,
    #[serde(default = "default_true")]
    pub footer_show_sitemap: bool,
    /// RSS 是否对外开放。关掉后 /feed.xml 返回 404。
    #[serde(default = "default_true")]
    pub feed_enabled: bool,
    /// RSS 输出篇数，0 表示一条不出。
    #[serde(default = "default_feed_limit")]
    pub feed_limit: usize,
    /// RSS 是否输出全文；关掉只给摘要，避免整站内容被订阅器抓走。
    #[serde(default = "default_true")]
    pub feed_full_text: bool,
    /// Sitemap 是否对外开放。关掉后 /sitemap.xml 返回 404。
    #[serde(default = "default_true")]
    pub sitemap_enabled: bool,
    /// Sitemap 是否列出全部文章与标签。关掉后只留首页 + 独立页面，避免整站被一次枚举。
    #[serde(default = "default_true")]
    pub sitemap_include_posts: bool,
    /// Sitemap 是否输出 <lastmod>（会暴露发布/更新时间线）。
    #[serde(default = "default_true")]
    pub sitemap_lastmod: bool,
    /// RSS 是否输出 <pubDate>（同样暴露发文节奏）。
    #[serde(default = "default_true")]
    pub feed_include_dates: bool,

    /// 是否开放访客评论。关掉后前台不显示评论、接口返回空。
    #[serde(default = "default_true")]
    pub comments_enabled: bool,
    /// 新评论是否需要站长审核后才公开。
    #[serde(default = "default_true")]
    pub comments_moderation: bool,
    /// 首页顶部公告，留空则不显示。纯文本，模板自动转义。
    #[serde(default)]
    pub announcement: String,
    /// 第三方统计跟踪代码（例如 Umami 的 `<script defer src="…" data-website-id="…"></script>`）。
    /// 留空表示不加载任何外部脚本，CSP 也保持只放行站内。
    #[serde(default)]
    pub tracking_code: String,

    pub updated_at: i64,
}

fn default_language() -> String {
    "zh-CN".into()
}

fn default_about_url() -> String {
    "/p/about".into()
}

fn default_true() -> bool {
    true
}

fn default_feed_limit() -> usize {
    20
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            title: "纸上".into(),
            tagline: "写代码，也写点别的".into(),
            description: "一个关于工程、写作与阅读的个人博客。".into(),
            author: "站长".into(),
            footer: "由 Rust 驱动 · 每一行都看得懂".into(),
            base_url: String::new(),
            per_page: 8,
            hero_kicker: "Engineer · Write · Read".into(),
            hero_title: "写代码，也写点别的。".into(),
            language: "zh-CN".into(),
            footer_about_url: "/p/about".into(),
            footer_show_rss: false,
            footer_show_sitemap: false,
            feed_enabled: true,
            feed_limit: 20,
            feed_full_text: true,
            sitemap_enabled: true,
            sitemap_include_posts: false,
            sitemap_lastmod: false,
            feed_include_dates: false,
            comments_enabled: true,
            comments_moderation: true,
            announcement: String::new(),
            tracking_code: String::new(),
            updated_at: 0,
        }
    }
}

/// 后台账号
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub username: String,
    pub password_hash: String,
    pub created_at: i64,
}

/* ------------------------- 模板视图对象 ------------------------- */

#[derive(Debug, Clone, Serialize)]
pub struct TagRef {
    pub name: String,
    pub slug: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostCard {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub excerpt: String,
    pub date_text: String,
    pub date_iso: String,
    pub date_short: String,
    pub minutes: u32,
    pub tags: Vec<TagRef>,
    pub views: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct TocItem {
    pub id: String,
    pub text: String,
    pub level: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct PostPage {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub html: String,
    pub toc: Vec<TocItem>,
    pub date_text: String,
    pub date_iso: String,
    pub minutes: u32,
    pub characters: u32,
    pub views: u64,
    pub tags: Vec<TagRef>,
    pub prev: Option<NavLink>,
    pub next: Option<NavLink>,
}

#[derive(Debug, Clone, Serialize)]
pub struct NavLink {
    pub slug: String,
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Pager {
    pub page: usize,
    pub total_pages: usize,
    pub total: usize,
    pub has_prev: bool,
    pub has_next: bool,
    pub prev_url: String,
    pub next_url: String,
    pub numbers: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArchiveYear {
    pub year: i32,
    pub count: usize,
    pub posts: Vec<PostCard>,
}

/// 搜索结果条目
#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub slug: String,
    /// 直达路径。独立页面挂在 `/p/{slug}`，文章挂在 `/post/{slug}`——
    /// 以前一律拼 `/post/`，搜到「关于」这类页面点进去就是 404。
    pub path: String,
    pub title: String,
    pub excerpt: String,
    pub date_text: String,
    pub snippet: String,
}

/// 预计算的检索文档：正文纯文本与折叠后的小写串只算一次，
/// 搜索请求不再重复遍历 Markdown。
#[derive(Debug, Clone)]
pub struct SearchDoc {
    pub slug: String,
    pub path: String,
    pub title: String,
    pub title_lower: String,
    pub excerpt: String,
    /// 只留时间戳。日期文案随语言变化（8 门语言各一套格式），
    /// 建索引时算一份固定中文纯属白做——每次改稿 reload 都要为 N 篇
    /// 各做一次时区换算 + `format!`，而搜索时反正要按当前语言重算。
    pub ts: i64,
    pub plain: String,
    pub haystack: String,
    /// `haystack` 里正文小写副本的起始字节下标。
    /// 摘要窗口直接从这里往后找，不必每次命中再 `to_lowercase()` 一遍全文。
    pub body_offset: usize,
}

impl SearchDoc {
    pub fn new(post: &Post) -> Self {
        let plain = crate::markdown::plain_text(&post.content);
        let title_lower = post.title.to_lowercase();
        let tags_lower = post.tags.join(" ").to_lowercase();
        let body_lower = plain.to_lowercase();
        let mut haystack = String::with_capacity(title_lower.len() + tags_lower.len() + body_lower.len() + 2);
        haystack.push_str(&title_lower);
        haystack.push(' ');
        haystack.push_str(&tags_lower);
        haystack.push(' ');
        let body_offset = haystack.len();
        haystack.push_str(&body_lower);
        Self {
            slug: post.slug.clone(),
            path: if post.is_page() {
                format!("/p/{}", post.slug)
            } else {
                format!("/post/{}", post.slug)
            },
            title: post.title.clone(),
            title_lower,
            excerpt: post.excerpt.clone(),
            ts: post.sort_ts(),
            plain,
            haystack,
            body_offset,
        }
    }
}

/// 访客评论。
///
/// 内容按**纯文本**存储与展示：服务端不渲染 HTML、不信任任何标记，
/// 前端用 `textContent` 写入 DOM。这样 CSP 只需维持现状，
/// 评论功能不会给 XSS 开任何新口子。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Comment {
    pub id: String,
    pub post_id: String,
    pub author: String,
    /// 可选的联系地址/网站；只用于展示，渲染时强制 nofollow noopener
    #[serde(default)]
    pub website: String,
    pub content: String,
    pub created_at: i64,
    /// pending = 待审核，approved = 已公开，spam = 已屏蔽
    pub status: String,
    /// 脱敏后的来源 IP，仅后台可见，用于识别刷评论
    #[serde(default)]
    pub ip_masked: String,
}

impl Comment {
    pub fn is_approved(&self) -> bool {
        self.status == "approved"
    }
    pub fn is_pending(&self) -> bool {
        self.status == "pending"
    }
}

/// 友链。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Link {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub logo: String,
    pub sort: i64,
    pub enabled: bool,
    pub created_at: i64,
}

/// 内存索引：所有读请求都只走这里，不碰磁盘
pub struct SiteData {
    pub settings: Settings,
    pub posts: Vec<Post>,
    pub pages: Vec<Post>,
    pub drafts: Vec<Post>,
    pub by_slug: std::collections::HashMap<String, Post>,
    pub by_id: std::collections::HashMap<String, Post>,
    pub tags: Vec<TagRef>,
    pub search: Vec<SearchDoc>,
    pub versions: u64,
}
