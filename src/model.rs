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

    /// 定时发布：状态是已发布，但发布时间还在未来。
    /// `published_at == 0` 的老数据回落到创建时间，不算定时。
    pub fn is_scheduled_at(&self, now: i64) -> bool {
        self.is_published() && self.published_at > 0 && self.published_at > now
    }

    /// 对外可见 = 已发布且定时时间已到。前台所有入口都该用它，
    /// 不能再只看 `is_published()`，否则把发布时间填到明天的稿子会立刻上线。
    pub fn is_live(&self, now: i64) -> bool {
        self.is_published() && !self.is_scheduled_at(now)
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

/// 索引里的定位：`area` 指明正文落在哪个 Vec，`index` 是那里的下标。
///
/// 旧结构把 `Post` 直接塞进 `by_slug` 和 `by_id` 两张表，等于每篇正文
/// 在内存里存了 5 份（本体 + 两个索引 + 全文纯文本 + 小写检索引文）。
/// 500 篇 30KB 的文章常驻 70~80MB，2GB 机器上纯属浪费。
/// 现在索引只存 (区域, 下标)，正文只有一份。
#[derive(Clone, Copy, Debug)]
pub struct Slot {
    pub area: u8,
    pub index: u32,
}

pub const AREA_POST: u8 = 0;
pub const AREA_PAGE: u8 = 1;
pub const AREA_DRAFT: u8 = 2;
/// 定时待发：已发布但时间还没到，对外不可见。
pub const AREA_SCHEDULED: u8 = 3;

/// 卡片/详情页要用的正文统计。建索引时顺手算一次，
/// 渲染每张卡片都重新剥一遍 Markdown 纯文本是白烧 CPU。
#[derive(Clone, Copy, Debug, Default)]
pub struct Metrics {
    pub minutes: u32,
    pub chars: u32,
}

/// 内存索引：所有读请求都只走这里，不碰磁盘
pub struct SiteData {
    pub settings: Settings,
    /// 已发布且时间已到的文章，按「置顶优先 + 时间倒序」排好
    pub posts: Vec<Post>,
    pub pages: Vec<Post>,
    pub drafts: Vec<Post>,
    /// 定时待发：到点后由后台任务重建索引，自动进入 `posts`
    pub scheduled: Vec<Post>,
    pub by_slug: std::collections::HashMap<String, Slot>,
    pub by_id: std::collections::HashMap<String, Slot>,
    /// 正文统计（字数/阅读分钟），与 `by_id` 同键
    pub metrics: std::collections::HashMap<String, Metrics>,
    pub tags: Vec<TagRef>,
    /// 小写标签 → `posts` 下标（升序）。公开 API 的标签过滤直接查这张表，
    /// 不必每请求给每篇文章的每个标签做一次 `to_lowercase()` 分配。
    pub tag_index: std::collections::HashMap<String, Vec<u32>>,
    pub search: Vec<SearchDoc>,
    pub versions: u64,
    /// 最近一篇定时文章的到期时间（0 = 没有待发的）
    pub next_due: i64,
}

impl SiteData {
    /// 按 slug 取一篇（含草稿/页面/定时），只借不复制。
    #[inline]
    pub fn post_by_slug(&self, slug: &str) -> Option<&Post> {
        self.by_slug.get(slug).and_then(|s| self.at(*s))
    }

    #[inline]
    pub fn post_by_id(&self, id: &str) -> Option<&Post> {
        self.by_id.get(id).and_then(|s| self.at(*s))
    }

    #[inline]
    fn at(&self, slot: Slot) -> Option<&Post> {
        match slot.area {
            AREA_POST => self.posts.get(slot.index as usize),
            AREA_PAGE => self.pages.get(slot.index as usize),
            AREA_DRAFT => self.drafts.get(slot.index as usize),
            AREA_SCHEDULED => self.scheduled.get(slot.index as usize),
            _ => None,
        }
    }

    /// 按 slug 取一篇**对外可见**的文章：只认 `posts` 区。
    ///
    /// 索引是按「当前时间」重建的，`posts` 里必然全是已发布且定时已到的文章，
    /// 草稿与待发稿分别住在 `drafts`/`scheduled`。所以热路径不必再取一次
    /// `now_secs()` 去比 `published_at`，一个 u8 判断就够——比 v0.4.15 里
    /// 的 `is_published() && !is_page()` 还少一次字符串比较。
    #[inline]
    pub fn live_post_by_slug(&self, slug: &str) -> Option<&Post> {
        let slot = *self.by_slug.get(slug)?;
        if slot.area != AREA_POST {
            return None;
        }
        self.posts.get(slot.index as usize)
    }

    #[inline]
    pub fn live_post_by_id(&self, id: &str) -> Option<&Post> {
        let slot = *self.by_id.get(id)?;
        if slot.area != AREA_POST {
            return None;
        }
        self.posts.get(slot.index as usize)
    }

    /// 独立页面版本：只认 `pages` 区。
    #[inline]
    pub fn live_page_by_slug(&self, slug: &str) -> Option<&Post> {
        let slot = *self.by_slug.get(slug)?;
        if slot.area != AREA_PAGE {
            return None;
        }
        self.pages.get(slot.index as usize)
    }

    /// 预计算的正文统计；查不到时回退到 0（调用方可自行兜底）。
    #[inline]
    pub fn metrics_of(&self, id: &str) -> Metrics {
        self.metrics.get(id).copied().unwrap_or_default()
    }

    /// 定时文章到点了吗？后台每 30 秒问一次，到了就重建索引。
    #[inline]
    pub fn due(&self, now: i64) -> bool {
        self.next_due > 0 && now >= self.next_due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn post(status: &str, published_at: i64) -> Post {
        Post {
            id: "1".into(),
            slug: "s".into(),
            title: "t".into(),
            excerpt: String::new(),
            content: String::new(),
            tags: Vec::new(),
            status: status.into(),
            kind: KIND_POST.into(),
            created_at: 100,
            updated_at: 100,
            published_at,
            views: 0,
            lead: String::new(),
        }
    }

    #[test]
    fn scheduled_posts_wait_for_their_time() {
        let p = post(STATUS_PUBLISHED, 1_000);
        assert!(p.is_scheduled_at(999));
        assert!(!p.is_live(999));
        // 到点之后立刻可见
        assert!(!p.is_scheduled_at(1_000));
        assert!(p.is_live(1_000));
    }

    #[test]
    fn draft_and_legacy_posts_keep_old_behaviour() {
        assert!(!post(STATUS_DRAFT, 0).is_live(10));
        // 老数据没有 published_at，回落到创建时间，不能因为新逻辑变成「定时」
        let old = post(STATUS_PUBLISHED, 0);
        assert!(!old.is_scheduled_at(10));
        assert!(old.is_live(10));
    }

    #[test]
    fn live_accessors_only_see_the_published_area() {
        let mut live = post(STATUS_PUBLISHED, 1);
        live.slug = "live".into();
        live.id = "1".into();
        let mut later = post(STATUS_PUBLISHED, 9_999);
        later.slug = "later".into();
        later.id = "2".into();
        let mut page = post(STATUS_PUBLISHED, 1);
        page.slug = "about".into();
        page.id = "3".into();
        page.kind = KIND_PAGE.into();

        let mut data = SiteData {
            settings: Settings::default(),
            posts: vec![live],
            pages: vec![page],
            drafts: Vec::new(),
            scheduled: vec![later],
            by_slug: Default::default(),
            by_id: Default::default(),
            metrics: Default::default(),
            tags: Vec::new(),
            tag_index: Default::default(),
            search: Vec::new(),
            versions: 0,
            next_due: 0,
        };
        data.by_slug.insert("live".into(), Slot { area: AREA_POST, index: 0 });
        data.by_slug.insert("later".into(), Slot { area: AREA_SCHEDULED, index: 0 });
        data.by_slug.insert("about".into(), Slot { area: AREA_PAGE, index: 0 });
        data.by_id.insert("1".into(), Slot { area: AREA_POST, index: 0 });
        data.by_id.insert("2".into(), Slot { area: AREA_SCHEDULED, index: 0 });

        assert_eq!(data.live_post_by_slug("live").map(|p| p.id.as_str()), Some("1"));
        assert_eq!(data.live_post_by_id("1").map(|p| p.slug.as_str()), Some("live"));
        // 待发稿与页面都不该被当成文章
        assert!(data.live_post_by_slug("later").is_none());
        assert!(data.live_post_by_slug("about").is_none());
        assert!(data.live_post_by_id("2").is_none());
        // 页面访问器只认页面区
        assert_eq!(data.live_page_by_slug("about").map(|p| p.id.as_str()), Some("3"));
        assert!(data.live_page_by_slug("live").is_none());
        // 作者编辑用的宽松访问器仍然拿得到待发稿
        assert!(data.post_by_slug("later").is_some());
    }
}
