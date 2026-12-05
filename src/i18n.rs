//! 界面文案的双语字典。
//!
//! 站点内容本身不翻译，只翻译「框架文字」：导航、按钮、提示、空状态。
//! 默认跟随站点设置里的语言（默认中文），读者可以用顶部的小按钮切换，
//! 选择写进 Cookie，下一次访问还是这门语言。

use axum::http::HeaderMap;
use std::collections::HashMap;
use std::sync::OnceLock;

/// 界面语言。
///
/// 中文与英文的词条在 `TABLE` 里成对维护（后台也在其中）；
/// 其余六种只覆盖访客看得到的部分，放在 `i18n_extra.rs`，缺词回落英文。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Lang {
    Zh,
    En,
    Ja,
    Ko,
    Es,
    Fr,
    De,
    Ru,
}

impl Lang {
    /// 顺序即语言菜单里的顺序：中文在最前，因为站点默认中文。
    pub const ALL: [Lang; 8] = [
        Lang::Zh,
        Lang::En,
        Lang::Ja,
        Lang::Ko,
        Lang::Es,
        Lang::Fr,
        Lang::De,
        Lang::Ru,
    ];

    pub fn index(self) -> usize {
        match self {
            Lang::Zh => 0,
            Lang::En => 1,
            Lang::Ja => 2,
            Lang::Ko => 3,
            Lang::Es => 4,
            Lang::Fr => 5,
            Lang::De => 6,
            Lang::Ru => 7,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh-CN",
            Lang::En => "en",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::Es => "es",
            Lang::Fr => "fr",
            Lang::De => "de",
            Lang::Ru => "ru",
        }
    }

    /// 按钮上那个很短的记号
    pub fn short(self) -> &'static str {
        match self {
            Lang::Zh => "中",
            Lang::En => "EN",
            Lang::Ja => "日",
            Lang::Ko => "한",
            Lang::Es => "ES",
            Lang::Fr => "FR",
            Lang::De => "DE",
            Lang::Ru => "RU",
        }
    }

    /// 语言自己的名字，永远用这门语言写（不跟随界面语言翻译）
    pub fn label(self) -> &'static str {
        match self {
            Lang::Zh => "中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::Es => "Español",
            Lang::Fr => "Français",
            Lang::De => "Deutsch",
            Lang::Ru => "Русский",
        }
    }

    pub fn from_code(raw: &str) -> Option<Self> {
        let value = raw.trim().to_ascii_lowercase();
        match value.as_str() {
            "zh" | "zh-cn" | "zh-hans" | "zh-hant" | "cn" | "chinese" => Some(Lang::Zh),
            "en" | "en-us" | "en-gb" | "english" => Some(Lang::En),
            "ja" | "ja-jp" | "jp" | "japanese" => Some(Lang::Ja),
            "ko" | "ko-kr" | "kr" | "korean" => Some(Lang::Ko),
            "es" | "es-es" | "es-419" | "spanish" => Some(Lang::Es),
            "fr" | "fr-fr" | "french" => Some(Lang::Fr),
            "de" | "de-de" | "german" => Some(Lang::De),
            "ru" | "ru-ru" | "russian" => Some(Lang::Ru),
            _ => None,
        }
    }
}

/// 语言选择的 Cookie 名
pub const COOKIE: &str = "op_lang";

/// 语言 Cookie 的 `Set-Cookie` 值。
///
/// 只记 **1 年**而不是十年：语言偏好是「这一阵子想用哪种语言」，
/// 不是账号属性；写死了之后用户换了设备/口味还得手动清 Cookie。
/// 一年足够长，也不会让偏好永久粘住。
pub fn lang_cookie(code: &str, secure: bool) -> String {
    if secure {
        format!("{COOKIE}={code}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly; Secure")
    } else {
        format!("{COOKIE}={code}; Path=/; Max-Age=31536000; SameSite=Lax; HttpOnly")
    }
}

tokio::task_local! {
    /// 当前请求的界面语言。中间件进来时设一次，渲染时直接读，
    /// 不必让每个 handler 都把语言一路传下去。
    pub static LANG: Lang;
}

/// 当前任务里已经解析好的语言，没有就用中文。
pub fn current() -> Option<Lang> {
    LANG.try_with(|lang| *lang).ok()
}

impl Lang {
    /// 从 Accept-Language 里挑一门支持的语言：按 q 值排序后取第一个认识的。
    ///
    /// 当前**没有**接进默认判定：产品要求「默认中文、访客手动切换」，
    /// 按浏览器语言自动切会让站长的选择失效（英文系统的中文访客会看到英文）。
    /// 保留这个实现，是为了将来做「自动识别」开关时不必重写解析。
    #[allow(dead_code)]
    pub fn from_accept(raw: &str) -> Option<Self> {
        let mut items: Vec<(f32, Self)> = Vec::new();
        for part in raw.split(',') {
            let mut pieces = part.trim().split(';');
            let tag = pieces.next().unwrap_or("").trim();
            let mut q = 1.0f32;
            for attr in pieces {
                if let Some(v) = attr.trim().strip_prefix("q=") {
                    q = v.parse().unwrap_or(1.0);
                }
            }
            if let Some(lang) = Self::from_code(tag) {
                items.push((q, lang));
            }
        }
        items.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        items.first().map(|(_, lang)| *lang)
    }
}

/// Cookie 优先，其次是站点默认语言，最后中文。
pub fn from_headers(headers: &HeaderMap, site_default: &str) -> Lang {
    // 借用而非分配：这是每个请求都要走一次的路径
    if let Some(raw) = crate::security::cookie_str(headers, COOKIE) {
        if let Some(lang) = Lang::from_code(raw) {
            return lang;
        }
    }
    Lang::from_code(site_default).unwrap_or(Lang::Zh)
}

/// 主页语言（用于 `<html lang>`、RSS 的 language 字段）
pub fn site_default(raw: &str) -> Lang {
    Lang::from_code(raw).unwrap_or(Lang::Zh)
}

type Entry = (&'static str, &'static str);

/// key → (中文, English)
///
/// 缺词时直接把 key 显示出来，方便发现漏翻，而不是悄悄退回中文。
const TABLE: &[(&'static str, Entry)] = &[
    // 通用
    ("skip.content", ("跳到正文", "Skip to content")),
    ("lang.switch", ("切换语言", "Switch language")),
    ("lang.zh", ("中文", "中文")),
    ("lang.en", ("English", "English")),
    // 前台导航与页脚
    ("nav.posts", ("文章", "Posts")),
    ("nav.archive", ("归档", "Archive")),
    ("nav.tags", ("标签", "Tags")),
    ("nav.search", ("搜索", "Search")),
    ("nav.theme", ("切换深色模式", "Toggle dark mode")),
    ("nav.main", ("主导航", "Main navigation")),
    ("nav.site", ("站点", "Site")),
    ("footer.about", ("关于", "About")),
    // 首页
    ("home.latest", ("最新", "Latest")),
    ("home.all", ("全部文章", "All posts")),
    ("home.empty", ("还没有文章", "No posts yet")),
    ("home.updated", ("更新于", "Updated")),
    ("home.hero_kicker", ("工程 · 写作 · 阅读", "Engineer · Write · Read")),
    // 分页
    ("pager.prev", ("上一页", "Newer")),
    ("pager.next", ("下一页", "Older")),
    ("pager.page", ("第", "Page")),
    ("pager.of", ("/", "of")),
    ("pager.total", ("页", "pages")),
    ("pager.aria", ("分页导航", "Pagination")),
    // 文章页
    ("post.toc", ("本文目录", "Contents")),
    ("post.toc_mobile", ("本文目录", "Contents")),
    ("post.sections", ("节", "sections")),
    ("post.prev", ("上一篇", "Previous")),
    ("post.next", ("下一篇", "Next")),
    ("post.updated", ("更新于", "Updated")),
    ("post.minutes", ("分钟读完", "min read")),
    ("post.views", (" 次阅读", " views")),
    ("post.characters", (" 字", " chars")),
    ("post.back", ("← 全部文章", "← All posts")),
    ("post.nav_label", ("上下篇", "Previous and next")),
    ("post.toc_aria", ("文章目录", "Table of contents")),
    ("post.tags", ("标签", "Tags")),
    ("post.share", ("分享", "Share")),
    // 归档
    ("archive.title", ("归档", "Archive")),
    ("archive.desc", ("按时间倒序浏览全部文章", "Every post, newest first")),
    ("archive.count_line", ("按时间倒序，共", "Newest first, "),),
    ("archive.count_tail", (" 篇。", " posts."),),
    ("archive.before", ("共 ", "Total ")),
    ("archive.after", (" 篇", " posts")),
    ("archive.empty", ("还没有文章", "Nothing archived yet")),
    // 标签
    ("tags.title", ("标签", "Tags")),
    ("tags.desc", ("按标签浏览全部文章", "Browse every post by tag")),
    ("tags.hint", ("字号越大，这个主题下的文章越多。", "The bigger the word, the more posts under it.")),
    ("tags.before", ("共 ", "Total ")),
    ("tags.after", (" 个标签", " tags")),
    ("tags.empty", ("还没有标签", "No tags yet")),
    ("tag.title", ("标签", "Tag")),
    ("tag.kicker", ("标签", "Tag")),
    ("tag.view_all", ("查看全部标签", "All tags")),
    ("tag.before", ("共 ", "Total ")),
    ("tag.after", (" 篇", " posts")),
    ("tag.empty", ("这个标签下还没有文章", "Nothing under this tag yet")),
    // 搜索
    ("search.title", ("搜索", "Search")),
    ("search.placeholder", ("搜索标题与正文…", "Search titles and text…")),
    ("search.button", ("搜索", "Search")),
    ("search.empty", ("输入关键词开始搜索", "Type a keyword to start")),
    ("search.none", ("没有找到相关内容", "Nothing matched")),
    ("search.before", ("找到 ", "Found ")),
    ("search.meta", ("站内搜索", "Search this site")),
    ("search.after", (" 个结果", " results for")),
    ("search.placeholder_wide", ("输入关键词，回车搜索", "Type a keyword and press Enter")),
    ("search.found_zh", ("找到", "results for")),
    ("search.tip", ("输入关键词开始搜索，支持标题、标签与正文。", "Type a keyword to search titles, tags and body text.")),
    ("search.retry", ("没有找到相关内容，换个关键词试试。", "Nothing matched. Try another keyword.")),
    ("search.hint", ("按标题、摘要与正文匹配，不区分大小写", "Matches titles, excerpts and body text, case-insensitive")),
    // 列表与单位
    ("search.aria", ("搜索文章", "Search posts")),
    ("unit.posts", (" 篇", " posts")),
    ("unit.tags", (" 个标签", " tags")),
    ("unit.years", (" 年", " years")),
    ("list.about", ("约 ", "about ")),
    ("list.minutes", (" 分钟", " min read")),
    // 404
    ("notfound.title", ("页面不存在", "Page not found")),
    ("notfound.heading", ("这一页不在纸上", "This page is not on paper")),
    ("notfound.lead", ("你要找的内容可能被移动、删除，或者从未存在过。", "What you are looking for may have moved, been deleted, or never existed.")),
    ("notfound.archive", ("翻翻归档", "Browse the archive")),
    ("notfound.desc", ("这个地址没有内容，可能是链接写错了，或者文章已经搬走。", "Nothing lives at this address. The link may be wrong, or the post has moved.")),
    ("notfound.home", ("返回首页", "Back to home")),
    // 独立页面
    ("page.about", ("关于", "About")),
    ("page.updated", ("更新于", "Updated")),
    ("page.toc", ("本页目录", "On this page")),
    ("page.toc_aria", ("页面目录", "Page contents")),
    ("page.sections", ("节", "sections")),
    // 后台：导航
    ("admin.backend", ("后台", "Admin")),
    ("admin.nav.dashboard", ("概览", "Overview")),
    ("admin.nav.posts", ("文章", "Posts")),
    ("admin.nav.import", ("导入", "Import")),
    ("admin.nav.media", ("媒体", "Media")),
    ("admin.nav.backup", ("备份", "Backup")),
    ("admin.nav.settings", ("设置", "Settings")),
    ("admin.nav.about", ("关于页", "About page")),
    ("admin.nav.site", ("站点", "Site")),
    ("admin.logout", ("退出", "Sign out")),
    ("admin.nav_label", ("后台导航", "Admin navigation")),
    // 后台：登录
    ("login.title", ("登录", "Sign in")),
    ("login.subtitle", ("后台管理", "Admin")),
    ("login.user", ("用户名", "Username")),
    ("login.pass", ("密码", "Password")),
    ("login.submit", ("登录", "Sign in")),
    ("login.foot", ("Rust 驱动 · OnPaper", "Powered by Rust · OnPaper")),
    ("login.error", ("用户名或密码不正确", "Wrong username or password")),
    // 后台：概览
    ("admin.overview", ("概览", "Overview")),
    ("admin.new_post", ("写新文章", "New post")),
    ("admin.stat.published", ("已发布", "Published")),
    ("admin.stat.drafts", ("草稿", "Drafts")),
    ("admin.stat.pages", ("独立页面", "Pages")),
    ("admin.stat.tags", ("标签", "Tags")),
    ("admin.stat.media", ("媒体文件", "Media files")),
    ("admin.recent", ("最近文章", "Recent posts")),
    ("admin.empty_posts", ("还没有文章", "No posts yet")),
    ("admin.hot", ("本次运行热门", "Most read this run")),
    ("admin.views_unit", (" 次", " views")),
    ("admin.no_views", ("暂无访问记录", "No views yet")),
    ("admin.cache_runtime", ("缓存与运行", "Cache and runtime")),
    ("admin.cache_entries", ("页面缓存", "Cached pages")),
    ("admin.entries_unit", (" 条", " entries")),
    ("admin.hit_miss", ("命中 / 未命中", "Hits / misses")),
    ("admin.hit_rate", ("命中率", "Hit rate")),
    ("admin.uptime", ("运行时长", "Uptime")),
    ("admin.views_run", ("本次浏览", "Views this run")),
    ("admin.db", ("数据库", "Database")),
    ("admin.media_size", ("媒体占用", "Media size")),
    ("admin.clear_cache", ("清空页面缓存", "Clear page cache")),
    // 后台：文章列表
    ("admin.posts.title", ("文章", "Posts")),
    ("admin.filter.published", ("已发布", "Published")),
    ("admin.filter.drafts", ("草稿", "Drafts")),
    ("admin.filter.pages", ("页面", "Pages")),
    ("admin.col.title", ("标题", "Title")),
    ("admin.col.status", ("状态", "Status")),
    ("admin.col.time", ("时间", "Date")),
    ("admin.col.tags", ("标签", "Tags")),
    ("admin.col.actions", ("操作", "Actions")),
    ("admin.status.published", ("已发布", "Published")),
    ("admin.status.draft", ("草稿", "Draft")),
    ("admin.edit", ("编辑", "Edit")),
    ("admin.delete", ("删除", "Delete")),
    ("admin.pin", ("置顶", "Pin")),
    ("admin.unpin", ("取消置顶", "Unpin")),
    ("admin.confirm_delete_pre", ("确定删除《", "Delete “")),
    ("admin.confirm_delete_post", ("》？此操作不可恢复。", "”? This cannot be undone.")),
    ("admin.empty_content", ("这里还没有内容。", "Nothing here yet.")),
    // 后台：编辑器
    ("admin.edit_new", ("写新文章", "New post")),
    ("admin.edit_edit", ("编辑文章", "Edit post")),
    ("admin.preview", ("预览 ↗", "Preview ↗")),
    ("admin.save", ("保存", "Save")),
    ("admin.saved", ("已保存", "Saved")),
    ("admin.title_ph", ("文章标题", "Post title")),
    ("admin.slug_ph", ("slug（留空则按标题自动生成）", "slug (blank = from title)")),
    ("admin.md.link", ("链接", "Link")),
    ("admin.md.quote", ("引用", "Quote")),
    ("admin.md.code", ("代码", "Code")),
    ("admin.md.list", ("列表", "List")),
    ("admin.md.hr", ("分割线", "Divider")),
    ("admin.md.preview", ("预览", "Preview")),
    ("admin.md.smart", ("智能整理", "Smart format")),
    ("admin.md.smart_title", ("把粘贴进来的富文本整理成干净的 Markdown", "Turn pasted rich text into clean Markdown")),
    ("admin.md.upload", ("图片 / 视频", "Image / video")),
    ("admin.field.status", ("状态", "Status")),
    ("admin.field.kind", ("类型", "Type")),
    ("admin.field.published_at", ("发布时间（留空为立即发布）", "Publish time (blank = now)")),
    ("admin.kind.post", ("文章", "Post")),
    ("admin.kind.page", ("独立页面", "Page")),
    ("admin.field.tags", ("标签（逗号分隔）", "Tags (comma separated)")),
    ("admin.field.tags_ph", ("工程, 随笔", "engineering, notes")),
    ("admin.field.excerpt", ("摘要", "Excerpt")),
    ("admin.field.excerpt_ph", ("留空则自动从正文截取", "Blank = taken from the body")),
    ("admin.field.lead", ("首屏引言", "Lead")),
    ("admin.field.lead_ph", ("可选，一句点题的话", "Optional one-liner")),
    ("admin.content_ph", ("用 Markdown 写正文…", "Write in Markdown…")),
    ("admin.content_ph2", ("图片和视频可以直接拖进来。", "Images and videos can be dragged in.")),
    ("admin.delete_this_post", ("删除这篇文章", "Delete this post")),
    ("admin.delete_post_pre", ("确定删除这篇文章？", "Delete this post?")),
    ("admin.delete_post_post", ("此操作不可恢复。", " This cannot be undone.")),
    // 后台：导入
    ("admin.import.title", ("智能导入", "Smart import")),
    ("admin.import.done", ("导入完成", "Import complete")),
    ("admin.import.from", ("已从 ", "Imported from ")),
    ("admin.import.added", (" 新增", " added")),
    ("admin.import.updated", (" 更新", " updated")),
    ("admin.import.up_to_date", ("已是最新", "Already up to date")),
    ("admin.import.skipped", (" 跳过", " skipped")),
    ("admin.import.media_chip", (" 媒体", " media")),
    ("admin.import.warn_count", (" 条提示（不阻断导入）", " notices (import continues)")),
    ("admin.import.written", ("文章已写入，图片地址已重写。可以去 <a href=\"/admin/posts\">文章列表</a> 检查，或继续导入。", "Posts are saved and image links rewritten. Check the <a href=\"/admin/posts\">post list</a>, or keep importing.")),
    ("admin.import.preview", ("识别结果", "Detected")),
    ("admin.import.chars", (" 字", " characters")),
    ("admin.import.paragraphs", (" 段", " paragraphs")),
    ("admin.import.headings", (" 标题", " headings")),
    ("admin.import.images", (" 图", " images")),
    ("admin.import.warn_tidy", (" 条整理提示", " formatting notices")),
    ("admin.field.title", ("标题", "Title")),
    ("admin.field.tags_auto_ph", ("自动识别，可修改", "Detected, editable")),
    ("admin.field.lead_ph2", ("可留空", "Optional")),
    ("admin.import.md_editable", ("Markdown（可继续修改）", "Markdown (editable)")),
    ("admin.import.preview_pane", ("排版预览", "Preview")),
    ("admin.import.publish", ("发布", "Publish")),
    ("admin.import.save_draft", ("存为草稿", "Save as draft")),
    ("admin.import.repaste", ("重新粘贴", "Paste again")),
    ("admin.import.media_note", ("图片已存入媒体库；正文会经过同一套 HTML 过滤。", "Images went to the media library; the body passes the same HTML filter.")),
    ("admin.import.paste_title", ("智能粘贴", "Smart paste")),
    ("admin.import.paste_lead", ("公众号文章、Word 文档、网页正文、Notion、Markdown、纯文本——直接粘进来。会自动识别标题、摘要、标签，清理排版垃圾，图片（含内联 base64）一起入库。", "WeChat articles, Word documents, web pages, Notion, Markdown, plain text — paste it in. Titles, excerpts and tags are detected, layout junk is cleaned, and images (inline base64 included) are stored.")),
    ("admin.import.placeholder", ("在这里 Ctrl+V 粘贴整篇文章…", "Paste a whole article here with Ctrl+V…")),
    ("admin.import.placeholder2", ("支持带格式的富文本，也支持 Markdown 和没有格式的纯文本。", "Rich text, Markdown and plain text all work.")),
    ("admin.import.recognize", ("识别并整理", "Detect and tidy")),
    ("admin.import.shortcut", ("快速识别", "to detect")),
    ("admin.import.migrate", ("一键迁移", "One-click migration")),
    ("admin.import.migrate_lead", ("上传其他博客的备份包，自动识别平台、解析 frontmatter、搬迁图片并重写链接。", "Upload another blog's backup: the platform is detected, front matter parsed, images moved and links rewritten.")),
    ("admin.import.formats", ("ZIP / JSON / XML / Markdown / HTML / TXT，最大 90MB", "ZIP / JSON / XML / Markdown / HTML / TXT, up to 90 MB")),
    ("admin.import.start_migrate", ("开始迁移", "Start migration")),
    ("admin.import.no_secrets", (
        "只搬内容。备份包里的账号、口令摘要、私钥、CI token 一律跳过，不会写进新站 —— 账号请在新站单独设置。",
        "Content only. Account names, password hashes, private keys and CI tokens in the archive are skipped and never written to this site — set up your account here separately.",
    )),
    ("admin.import.how", ("它是怎么识别的", "How it recognises")),
    ("admin.import.how.rt", ("富文本 / 公众号", "Rich text / WeChat")),
    ("admin.import.how.rt_desc", ("剥离 <code>section</code> 样式汤、<code>mso-</code> 属性与脚本，按语义转成标题、段落、引用、列表、表格和代码块。", "Strips <code>section</code> style soup, <code>mso-</code> attributes and scripts, then maps to headings, paragraphs, quotes, lists, tables and code blocks.")),
    ("admin.import.how.hugo", ("Kite / Hugo / Hexo / Jekyll", "Kite / Hugo / Hexo / Jekyll")),
    ("admin.import.how.hugo_desc", ("同时支持 <code>---</code> YAML 与 <code>+++</code> TOML frontmatter，识别 <code>draft</code>、日期、分类、<code>&lt;!-- more --&gt;</code>；Kite 的同目录图片与 <code>kite.yaml</code> 站点信息一并接手。", "Reads both <code>---</code> YAML and <code>+++</code> TOML front matter, including <code>draft</code>, dates, categories and <code>&lt;!-- more --&gt;</code>; for Kite it also takes same-folder images and the site details in <code>kite.yaml</code>.")),
    ("admin.import.how.halo", ("Halo / Ghost / WordPress", "Halo / Ghost / WordPress")),
    ("admin.import.how.halo_desc", ("JSON 与 WXR 都会解析出标题、正文、标签、状态与时间；附件类记录自动跳过。", "JSON and WXR both yield title, body, tags, status and time; attachment records are skipped.")),
    ("admin.import.how.media", ("图片与链接", "Images and links")),
    ("admin.import.how.media_desc", ("压缩包里的图片按真实类型校验后写入 <code>uploads</code>，正文中的相对路径、<code>static/</code> 前缀会改写为新地址。", "Images in the archive are sniffed and written to <code>uploads</code>; relative paths and <code>static/</code> prefixes are rewritten.")),
    // 后台：设置
    ("admin.settings.title", ("设置", "Settings")),
    ("admin.settings.site", ("站点信息", "Site")),
    ("admin.field.site_title", ("站点标题", "Site title")),
    ("admin.field.tagline", ("副标题", "Tagline")),
    ("admin.field.description", ("站点描述", "Description")),
    ("admin.field.author", ("作者", "Author")),
    ("admin.field.footer", ("页脚文字", "Footer text")),
    ("admin.field.footer_hint", ("只写后半句；「© 作者 ·」由模板自动加在开头。", "Write only the second half; the template prepends \"© author ·\".")),
    ("err.rate_title", ("慢一点", "Slow down")),
    ("err.rate_body", ("请求过于频繁，请在 {n} 秒后重试。", "Too many requests. Try again in {n} seconds.")),
    ("err.file_missing", ("文件不存在", "File not found")),
    ("err.read_failed", ("读取文件失败，请稍后再试", "Could not read the file. Please try again.")),
    ("err.search_down", ("搜索暂时不可用", "Search is temporarily unavailable")),
    ("admin.login.err.bad", ("用户名或密码不正确", "Incorrect username or password")),
    ("admin.login.err.locked", ("尝试次数过多，请稍后再试", "Too many attempts. Try again later.")),
    ("admin.login.err.busy", ("登录请求过于密集，请稍后再试", "Too many login requests at once. Try again in a moment.")),
    ("admin.field.base_url", ("站点地址", "Site URL")),
    ("admin.field.base_url_hint", ("填 https://你的域名。RSS、Sitemap、robots.txt 里的绝对链接都按它生成；留空则只用站内相对路径。", "Use https://your-domain.com. Absolute links in RSS, sitemap and robots.txt are built from it; leave empty to emit root-relative links only.")),
    ("admin.warn.base_url_ip", ("填的是裸 IP：RSS、Sitemap、robots.txt 会把服务器地址原样写出去，挂上 CDN 后还能被直接绕过。建议改成域名。", "This is a bare IP: RSS, sitemap and robots.txt will publish your server address, and a CDN in front can be bypassed. Use a domain name instead.")),
    ("admin.warn.base_url_missing", ("未填写站点地址：RSS 与 Sitemap 目前输出相对链接，搜索引擎收录会打折。", "No site URL set: RSS and sitemap currently emit relative links, which weakens search-engine indexing.")),
    ("admin.field.per_page", ("每页文章数", "Posts per page")),
    ("admin.field.hero_kicker", ("首页眉标", "Hero kicker")),
    ("admin.field.hero_title", ("首页大标题", "Hero title")),
    ("admin.field.announcement", ("首页公告", "Homepage announcement")),
    ("admin.field.announcement_ph", ("例如：本站已迁移到新域名", "e.g. This site has moved to a new domain")),
    ("admin.field.announcement_hint", ("留空则不显示；内容为纯文本。", "Leave empty to hide. Plain text only.")),
    ("admin.field.language", ("默认界面语言", "Default interface language")),
    ("admin.language.zh", ("中文（简体）", "Chinese (Simplified)")),
    ("admin.language.en", ("English", "English")),
    ("admin.field.language_hint", ("这是访客第一次访问时看到的语言。手动切换过的访客会保留自己的选择（存在浏览器 Cookie 里），不受这里影响。", "This is what a first-time visitor sees. Visitors who switched manually keep their own choice in a browser cookie, which takes precedence.")),
    ("admin.field.exposure_title", ("页脚与订阅输出", "Footer & syndication")),
    ("admin.field.footer_about_url", ("页脚「关于」链接", "Footer About link")),
    ("admin.field.footer_about_url_hint", ("只接受站内路径，留空则不显示该链接。", "Internal paths only. Leave empty to hide the link.")),
    ("admin.field.footer_show_rss", ("页脚显示 RSS 链接", "Show RSS link in footer")),
    ("admin.field.footer_show_sitemap", ("页脚显示 Sitemap 链接", "Show Sitemap link in footer")),
    ("admin.field.feed_limit", ("RSS 输出篇数（0-50）", "RSS item count (0-50)")),
    ("admin.field.feed_limit_hint", ("设为 0 则 RSS 里一篇文章都不输出。", "Set to 0 to publish no articles in RSS.")),
    ("admin.field.feed_full_text", ("RSS 输出全文（关掉只给摘要）", "Publish full text in RSS (off = excerpts only)")),
    ("admin.field.feed_enabled", ("开放 /feed.xml", "Enable /feed.xml")),
    ("admin.field.sitemap_enabled", ("开放 /sitemap.xml", "Enable /sitemap.xml")),
    ("admin.field.sitemap_include_posts", ("Sitemap 列出全部文章与标签（关掉只留首页与独立页面）", "List all posts and tags in sitemap (off = home + pages only)")),
    ("admin.field.sitemap_lastmod", ("Sitemap 输出更新时间（关掉不暴露发布节奏）", "Include lastmod in sitemap (off = no publish timeline)")),
    ("admin.field.feed_include_dates", ("RSS 输出发布时间", "Include pubDate in RSS")),
    ("admin.about.title", ("关于页", "About page")),
    ("admin.about.page", ("页面内容", "Page content")),
    ("admin.about.body", ("正文（Markdown）", "Body (Markdown)")),
    ("admin.about.body_hint", ("这段内容会渲染在 /p/about，页脚「关于」链接指向它。留空会得到一个空白页。", "Rendered at /p/about, linked from the footer. Leaving it empty gives a blank page.")),
    ("admin.about.placeholder", ("写点关于你自己和这个站点的事…", "Write a little about yourself and this site…")),
    ("admin.about.missing", ("这个页面当前不存在（可能是导入时被清掉了），保存一次就会重新创建。", "This page does not exist right now (it may have been cleared by an import). Saving will recreate it.")),
    ("admin.about.hint_title", ("说明", "Notes")),
    ("admin.about.hint", ("文章导入只会替换文章，不会动这个页面。想调整页脚入口，去「设置 → 页脚与订阅输出」。", "Article imports only replace posts, never this page. To change the footer entry, see Settings → Footer & syndication.")),
    ("admin.about.path", ("访问路径", "Path")),
    ("admin.about.footer_link", ("页脚链接", "Footer link")),
    ("admin.about.hidden", ("已隐藏", "hidden")),
    ("admin.save_settings", ("保存设置", "Save settings")),
    ("admin.settings.account", ("账号安全", "Account security")),
    ("admin.field.current_pass", ("当前密码", "Current password")),
    ("admin.field.new_pass", ("新密码（至少 8 位）", "New password (at least 8 characters)")),
    ("admin.field.confirm_pass", ("确认新密码", "Confirm new password")),
    ("admin.change_pass", ("修改密码", "Change password")),
    ("admin.runtime", ("运行信息", "Runtime")),
    ("admin.current_user", ("当前账号", "Signed in as")),
    ("admin.engine", ("引擎", "Engine")),
    ("admin.cache_policy", ("缓存策略", "Cache policy")),
    ("admin.cache_policy_value", ("渲染结果 + brotli/gzip 预压缩，ETag 协商", "Rendered bytes with brotli/gzip precompressed, ETag negotiation")),
    // 后台：程序更新
    ("admin.update.title", ("程序更新", "Program update")),
    ("admin.update.current", ("当前版本", "Current version")),
    ("admin.update.staged", ("已暂存更新", "Staged update")),
    ("admin.update.backup", ("可回滚版本", "Rollback point")),
    ("admin.update.needs_restart", ("更新已安装，请重启服务或容器后生效。", "Update installed - restart the service or container to apply it.")),
    ("admin.update.hint", ("只接受官方构建的 onpaper-update-*.zip（内含程序、模板与静态资源）。不会执行包内代码，也不会覆盖 data 目录里的文章和数据库。", "Only official onpaper-update-*.zip bundles are accepted (binary, templates and assets). Nothing inside is executed, and data/ is never overwritten.")),
    ("admin.update.package", ("更新包（zip）", "Update package (zip)")),
    ("admin.update.upload", ("上传并校验", "Upload & verify")),
    ("admin.update.check", ("检查新版本", "Check for updates")),
    ("admin.update.checking", ("检查中…", "Checking…")),
    ("admin.update.download", ("下载官方更新包", "Download official package")),
    ("admin.update.downloading", ("下载中…", "Downloading…")),
    ("admin.update.install", ("安装更新", "Install update")),
    ("admin.update.installing", ("安装中…", "Installing…")),
    ("admin.update.rollback", ("回滚到上一版", "Roll back")),
    ("admin.update.rolling_back", ("回滚中…", "Rolling back…")),
    ("admin.update.discard", ("放弃暂存", "Discard staged")),
    ("admin.update.ok", ("操作成功", "Done")),
    ("admin.update.fail", ("操作失败", "Failed")),
    ("admin.update.latest", ("已经是最新版本", "Already up to date")),
    ("admin.update.newer", ("发现新版本", "New version available")),
    ("admin.update.confirm_install", ("安装后需要重启才能生效，确定继续？", "A restart is needed after installing. Continue?")),
    ("admin.update.confirm_rollback", ("确定回滚到安装前的版本？", "Roll back to the version before the last update?")),
    ("admin.update.saved", ("更新包已暂存，点「安装更新」继续。", "Update staged. Click \"Install update\" to continue.")),
    // 后台：备份
    ("admin.backup.title", ("备份", "Backup")),
    ("admin.backup.heading", ("备份与迁移", "Backup and migration")),
    ("admin.done", ("操作已完成", "Done")),
    ("admin.export", ("导出", "Export")),
    ("admin.backup.counts", ("文章 / 页面 / 草稿", "Posts / pages / drafts")),
    ("admin.backup.media_files", ("媒体文件", "Media files")),
    ("admin.backup.db_size", ("数据库体积", "Database size")),
    ("admin.backup.download_json", ("下载完整备份（JSON）", "Download full backup (JSON)")),
    ("admin.backup.download_zip", ("导出 Markdown 压缩包（ZIP）", "Export Markdown archive (ZIP)")),
    ("admin.backup.json_note", ("<strong>JSON</strong>：含全部字段与站点设置，用于原样恢复或迁移到另一台机器。", "<strong>JSON</strong>: every field and site setting, for restoring as-is or moving to another machine.")),
    ("admin.backup.zip_note", ("<strong>ZIP</strong>：每篇文章一个带 frontmatter 的 <code>.md</code>，可直接放进 Halo / Hexo / Hugo。", "<strong>ZIP</strong>: one <code>.md</code> with front matter per post, ready for Halo / Hexo / Hugo.")),
    ("admin.backup.media_note", ("媒体文件不包含在导出里，请另行备份 <code>data/uploads</code> 目录。", "Media files are not included; back up <code>data/uploads</code> separately.")),
    ("admin.backup.import", ("导入", "Import")),
    ("admin.backup.import_hint", ("要迁移 Hugo / Halo / Hexo / Ghost / WordPress，建议用 <a href=\"/admin/import\">智能导入</a>：会一起搬迁图片并重写链接。", "Migrating from Hugo / Halo / Hexo / Ghost / WordPress? Use <a href=\"/admin/import\">smart import</a> — it moves images and rewrites links too.")),
    ("admin.backup.import_confirm", ("导入会写入数据库，确定继续？", "Importing writes to the database. Continue?")),
    ("admin.backup.choose_file", ("选择备份文件", "Choose a backup file")),
    ("admin.backup.formats", ("支持 JSON / ZIP / XML / Markdown / HTML，最大 90MB", "JSON / ZIP / XML / Markdown / HTML, up to 90 MB")),
    ("admin.backup.merge", ("合并（同 slug 覆盖，其余保留）", "Merge (same slug overwritten, the rest kept)")),
    ("admin.backup.replace", ("覆盖（先自动快照，再清空）", "Replace (snapshot first, then wipe)")),
    ("admin.backup.formats_note", ("除纸上备份外，也认 Hugo（YAML / TOML frontmatter）、Halo JSON、Hexo、Jekyll、Ghost、WordPress WXR 与 RSS/Atom。文章正文会经过同一套 HTML 过滤。", "Besides OnPaper backups, it reads Hugo (YAML / TOML front matter), Halo JSON, Hexo, Jekyll, Ghost, WordPress WXR and RSS/Atom. Every body goes through the same HTML filter.")),
    ("admin.backup.start", ("开始导入", "Start import")),
    ("admin.backup.advice", ("长期备份建议", "Long-term backup advice")),
    ("admin.backup.advice1", ("数据库是单文件 <code>data/onpaper.redb</code>，停机后直接复制即可，但运行中复制可能不一致。", "The database is a single file, <code>data/onpaper.redb</code>. Copy it while stopped — a copy taken while running may be inconsistent.")),
    ("admin.backup.advice2", ("更稳的做法是用上面的 JSON 导出，配合 <code>rsync -a data/uploads/</code> 一起同步到别处。", "Safer: export JSON above and sync <code>data/uploads/</code> with <code>rsync -a</code>.")),
    ("admin.backup.advice3", ("想定时备份就写个 cron：先 <code>curl</code> 拉上面的 JSON，再 <code>rsync</code> 同步 <code>data/uploads</code>，两份一起进对象存储或另一台机器。", "For scheduled backups, a cron job that <code>curl</code>s the JSON and <code>rsync</code>s <code>data/uploads</code> gets both into object storage or another machine.")),
    // 后台：媒体
    ("admin.media.title", ("媒体", "Media")),
    ("admin.upload", ("上传文件", "Upload")),
    ("admin.write_post", ("写文章", "Write")),
    ("admin.unit.files", (" 个文件", " files")),
    ("admin.unit.images", (" 张", " images")),
    ("admin.unit.refs", (" 处引用", " references")),
    ("admin.media.usage", ("占用", "Used")),
    ("admin.media.image", ("图片", "Images")),
    ("admin.media.video", ("视频", "Video")),
    ("admin.media.unused", ("未使用", "Unused")),
    ("admin.copy_link", ("复制链接", "Copy link")),
    ("admin.open", ("打开", "Open")),
    ("admin.media.delete_pre", ("删除后引用它的文章会显示裂图，确定删除 ", "Posts using it will show a broken image. Delete ")),
    ("admin.media.delete_post", ("？", "?")),
    ("admin.media.empty", ("还没有上传过文件。写文章时把图片或视频拖进正文即可。", "No files yet. Drag images or videos into a post to upload them.")),
    ("admin.tagline", ("页面渲染一次，命中即出字节", "Rendered once, served from bytes")),

    // 前台：评论（8 门语言都要在 i18n_extra 中补齐）
    ("comments.title", ("评论", "Comments")),
    ("comments.empty", ("还没有评论，来写下第一条吧。", "No comments yet. Be the first to write one.")),
    ("comments.name", ("称呼", "Name")),
    ("comments.website", ("网站（选填）", "Website (optional)")),
    ("comments.content", ("内容", "Comment")),
    ("comments.submit", ("发表评论", "Post comment")),
    ("comments.pending", ("评论已提交，审核通过后显示。", "Your comment is awaiting moderation.")),
    ("comments.success", ("评论已发表。", "Comment posted.")),
    ("comments.error", ("提交失败，请稍后再试。", "Submission failed. Please try again.")),
    ("comments.rate", ("评论太频繁，请稍后再试。", "Too many comments. Please try again later.")),
    ("comments.required", ("请填写称呼和内容。", "Please fill in your name and comment.")),
    ("comments.hint", ("评论以纯文本显示，需要经过审核。", "Comments are plain text and moderated.")),
    ("comments.hp", ("请勿填写此字段", "Leave this field empty")),
    ("comments.more", ("加载更早的评论", "Load earlier comments")),
    ("nav.links", ("友链", "Links")),
    ("links.title", ("友情链接", "Links")),
    ("links.desc", ("一些值得常去的地方。", "A few places worth visiting.")),
    ("links.empty", ("还没有友链。", "No links yet.")),

    // 后台：评论 / 友链 / 统计
    ("admin.nav.comments", ("评论", "Comments")),
    ("admin.nav.links", ("友链", "Links")),
    ("admin.nav.stats", ("统计", "Stats")),
    ("admin.nav.system", ("系统", "System")),
    ("admin.system.title", ("系统监控", "System Monitor")),
    ("admin.system.version", ("当前版本", "Version")),
    ("admin.system.uptime", ("运行时长", "Uptime")),
    ("admin.system.rss", ("内存占用 (KB)", "Memory (KB)")),
    ("admin.system.db", ("数据库大小", "Database size")),
    ("admin.system.content", ("内容概况", "Content")),
    ("admin.system.posts", ("已发布文章", "Published posts")),
    ("admin.system.views", ("累计浏览量", "Total views")),
    ("admin.system.visitors", ("累计访客记录", "Visitor records")),
    ("admin.system.cache", ("页面缓存", "Page cache")),
    ("admin.system.hit_rate", ("命中率", "Hit rate")),
    ("admin.system.hits", ("命中次数", "Hits")),
    ("admin.system.misses", ("未命中次数", "Misses")),
    ("admin.system.pages", ("缓存页数", "Cached pages")),
    ("admin.system.security", ("运行状态", "Runtime status")),
    ("admin.system.suspicious", ("可疑请求计数", "Suspicious requests")),
    ("admin.system.hint", ("以上数据从进程内存与本机系统读取，不对外暴露。", "All data is read from local process memory and never exposed publicly.")),
    ("admin.comments.title", ("评论管理", "Comments")),
    ("admin.comments.pending", ("待审核", "Pending")),
    ("admin.comments.approved", ("已公开", "Approved")),
    ("admin.comments.none", ("没有评论。", "No comments yet.")),
    ("admin.comments.approve", ("通过", "Approve")),
    ("admin.comments.spam", ("屏蔽", "Spam")),
    ("admin.comments.delete", ("删除", "Delete")),
    ("admin.comments.apply", ("执行", "Apply")),
    ("admin.comments.notice", ("新评论默认待审核；可批量通过、屏蔽或删除。", "New comments wait for moderation. Approve, spam or delete in bulk.")),
    ("admin.links.title", ("友链管理", "Links")),
    ("admin.links.new", ("新增友链", "New link")),
    ("admin.links.name", ("名称", "Name")),
    ("admin.links.url", ("网址", "URL")),
    ("admin.links.logo", ("头像（选填）", "Logo (optional)")),
    ("admin.links.desc", ("描述", "Description")),
    ("admin.links.sort", ("排序", "Order")),
    ("admin.links.enabled", ("启用", "Enabled")),
    ("admin.links.save", ("保存", "Save")),
    ("admin.links.empty", ("还没有友链，先在下面添加一条。", "No links yet. Add one below.")),
    ("admin.links.delete", ("删除", "Delete")),
    ("admin.stats.title", ("站点统计", "Statistics")),
    ("admin.stats.status", ("统计状态", "Analytics status")),
    ("admin.stats.status_on", ("已启用", "Enabled")),
    ("admin.stats.status_off", ("未启用", "Disabled")),
    ("admin.stats.umami_title", ("Umami 网站统计", "Umami analytics")),
    ("admin.stats.umami_desc", ("统计交给 Umami：博客不再记录访客 IP 与地域，服务端热路径零额外开销。粘贴跟踪代码后前台立即生效。", "Analytics is handled by Umami: the blog no longer stores visitor IPs or regions, so the hot path stays untouched. Paste a tracking snippet and it takes effect immediately.")),
    ("admin.stats.tracking_code", ("跟踪代码", "Tracking code")),
    ("admin.stats.hint", ("支持任意完整的 <script> 片段（Umami、Plausible 等）。脚本域名会自动加入 CSP 白名单；留空并保存即可关闭统计。", "Any complete <script> snippet works (Umami, Plausible, etc.). Its domain is added to the CSP allowlist automatically. Save it empty to disable analytics.")),
    ("admin.stats.example", ("填入 Umami 示例", "Fill Umami example")),
    ("admin.stats.apply", ("保存并立即生效", "Save & apply now")),
    ("admin.stats.disable", ("关闭统计", "Disable analytics")),
    ("admin.stats.dashboard", ("打开统计看板", "Open dashboard")),
    ("admin.field.comments_enabled", ("开放访客评论", "Allow visitor comments")),
    ("admin.field.comments_moderation", ("评论需要审核", "Moderate new comments")),
];

fn map() -> &'static HashMap<&'static str, Entry> {
    static MAP: OnceLock<HashMap<&'static str, Entry>> = OnceLock::new();
    MAP.get_or_init(|| TABLE.iter().map(|(key, entry)| (*key, *entry)).collect())
}

/// 六种补充语言：语言 → (key → 文案)，第一次用到时建表。
fn extra(lang: Lang) -> Option<&'static HashMap<&'static str, &'static str>> {
    static MAP: OnceLock<HashMap<Lang, HashMap<&'static str, &'static str>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let tables: [(Lang, &'static [crate::i18n_extra::Row]); 6] = [
            (Lang::Ja, crate::i18n_extra::JA),
            (Lang::Ko, crate::i18n_extra::KO),
            (Lang::Es, crate::i18n_extra::ES),
            (Lang::Fr, crate::i18n_extra::FR),
            (Lang::De, crate::i18n_extra::DE),
            (Lang::Ru, crate::i18n_extra::RU),
        ];
        let mut out = HashMap::with_capacity(8);
        for (lang, rows) in tables {
            let mut one = HashMap::with_capacity(rows.len());
            for (key, value) in rows {
                one.insert(*key, *value);
            }
            out.insert(lang, one);
        }
        out
    })
    .get(&lang)
}

/// 取一条文案。
///
/// 中文/英文走主表；其余语言先查自己的表，缺词回落英文（后台文案就是这样），
/// 再缺才回落中文。真的一条都没有时返回一个显眼的占位，方便发现漏翻。
pub fn t(lang: Lang, key: &str) -> &'static str {
    match lang {
        Lang::Zh | Lang::En => match map().get(key) {
            Some((zh, en)) => {
                if lang == Lang::Zh {
                    zh
                } else {
                    en
                }
            }
            None => "⋯",
        },
        _ => {
            if let Some(hit) = extra(lang).and_then(|m| m.get(key)) {
                return hit;
            }
            match map().get(key) {
                Some((_, en)) => en,
                None => "⋯",
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_languages_cover_every_key() {
        for (key, (zh, en)) in TABLE {
            assert!(!zh.trim().is_empty(), "中文缺失: {key}");
            assert!(!en.trim().is_empty(), "英文缺失: {key}");
        }
    }

    #[test]
    fn unknown_key_falls_back_to_a_placeholder() {
        assert_eq!(t(Lang::Zh, "no.such.key"), "⋯");
        assert_eq!(t(Lang::Ja, "no.such.key"), "⋯");
    }

    /// 收集 `dir` 下所有模板文件（`.html`）。
    fn templates(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                templates(&path, out);
            } else if path.extension().is_some_and(|e| e == "html") {
                out.push(path);
            }
        }
    }

    /// 从模板源码里抠出所有 `t('xxx')` / `t("xxx")` 的键。
    fn template_keys(text: &str) -> Vec<String> {
        let mut keys = Vec::new();
        for marker in ["t('", "t(\""] {
            let quote = marker.as_bytes()[2] as char;
            let mut from = 0;
            while let Some(pos) = text[from..].find(marker) {
                let start = from + pos + marker.len();
                let Some(len) = text[start..].find(quote) else { break };
                let key = &text[start..start + len];
                if !key.is_empty() {
                    keys.push(key.to_string());
                }
                from = start + len;
            }
        }
        keys
    }

    /// 模板用到的每一个键都必须真的在文案表里。
    ///
    /// `t()` 找不到键时会安静地回落到 `⋯`，于是页面上一排「⋯」而 CI 全绿：
    /// 这类漏词只能靠这条测试守住（曾经就漏过 `comments.more`，
    /// 八个语言的按钮全成了省略号）。
    #[test]
    fn every_key_used_by_templates_exists() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let mut files = Vec::new();
        templates(&root, &mut files);
        assert!(!files.is_empty(), "没找到任何模板：{}", root.display());

        let mut missing = Vec::new();
        let mut seen = 0usize;
        for path in &files {
            let Ok(text) = std::fs::read_to_string(path) else { continue };
            for key in template_keys(&text) {
                seen += 1;
                if !map().contains_key(key.as_str()) {
                    let name = path.strip_prefix(&root).unwrap_or(path).display().to_string();
                    missing.push(format!("{name}: {key}"));
                }
            }
        }
        assert!(seen > 0, "模板里一个 t(...) 都没有？解析逻辑可能坏了");
        assert!(missing.is_empty(), "模板用了文案表里没有的键：{missing:?}");
    }

    /// 补充语言的表必须覆盖模板用到的全部**前台**键——否则那六门语言的按钮又会变「⋯」。
    /// 后台（admin.*）不要求：那是站长自己看的，缺词回落英文。
    #[test]
    fn every_language_covers_every_template_key() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let mut files = Vec::new();
        templates(&root, &mut files);
        let mut keys = Vec::new();
        for path in &files {
            if let Ok(text) = std::fs::read_to_string(path) {
                keys.extend(template_keys(&text));
            }
        }
        keys.sort();
        keys.dedup();
        keys.retain(|k| !k.starts_with("admin."));
        let mut missing = Vec::new();
        for lang in [Lang::Ja, Lang::Ko, Lang::Es, Lang::Fr, Lang::De, Lang::Ru] {
            let table = extra(lang).expect("补充语言表缺失");
            for key in &keys {
                if !table.contains_key(key.as_str()) {
                    missing.push(format!("{:?}: {key}", lang));
                }
            }
        }
        assert!(missing.is_empty(), "补充语言缺词：{missing:?}");
    }

    #[test]
    fn language_tags_are_recognised() {
        assert_eq!(Lang::from_code("zh-CN"), Some(Lang::Zh));
        assert_eq!(Lang::from_code("en-US"), Some(Lang::En));
        assert_eq!(Lang::from_code("ja"), Some(Lang::Ja));
        assert_eq!(Lang::from_code("de-DE"), Some(Lang::De));
        assert_eq!(Lang::from_code("ru"), Some(Lang::Ru));
        assert_eq!(Lang::from_code("tlh"), None);
        for lang in Lang::ALL {
            assert_eq!(Lang::from_code(lang.code()), Some(lang), "{:?}", lang.code());
        }
    }

    /// 六种补充语言必须覆盖**全部前台词条**，一条不落。
    /// 后台（admin.*）不要求：那是站长自己看的，缺词回落英文。
    #[test]
    fn every_language_covers_frontend() {
        let front: Vec<&str> = TABLE
            .iter()
            .map(|(k, _)| *k)
            .filter(|k| !k.starts_with("admin."))
            .collect();
        for lang in [Lang::Ja, Lang::Ko, Lang::Es, Lang::Fr, Lang::De, Lang::Ru] {
            let table = extra(lang).expect("补充语言表缺失");
            for key in &front {
                assert!(table.contains_key(key), "{:?} 缺少词条 {key}", lang);
            }
            assert_eq!(table.len(), front.len(), "{:?} 有多余词条", lang);
        }
    }

    /// 补充表里不能出现主表没有的键：那说明键名写错了，永远不会被查到。
    #[test]
    fn extra_tables_use_known_keys() {
        for lang in [Lang::Ja, Lang::Ko, Lang::Es, Lang::Fr, Lang::De, Lang::Ru] {
            for (key, value) in extra(lang).expect("补充语言表缺失") {
                assert!(map().contains_key(key), "{:?} 出现未知键 {key}", lang);
                assert!(!value.trim().is_empty(), "{:?} 的 {key} 是空串", lang);
            }
        }
    }

    /// 没有译文的词条应当安静地回落到英文，而不是抛错或显示占位符。
    #[test]
    fn missing_admin_string_falls_back_to_english() {
        let key = "admin.tagline";
        assert_eq!(t(Lang::Ja, key), t(Lang::En, key));
    }
}
