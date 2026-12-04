//! 备份导出与导入。
//!
//! 两种导出格式：
//! - `onpaper-backup.json`：完整数据，含设置与全部字段，用于原样恢复
//! - `onpaper-export.zip`：每篇文章一个带 frontmatter 的 Markdown 文件，用于迁移到
//!   Halo / Hexo / Hugo，也方便直接进版本库
//!
//! 导入同时接受上面两种格式，以及任意「一堆 .md 文件」的 zip。

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

use crate::archive;
use crate::media::MediaMeta;
use crate::model::*;
use crate::store::Store;

pub const FORMAT: &str = "onpaper-backup";
pub const VERSION: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct Backup {
    pub format: String,
    pub version: u32,
    pub exported_at: i64,
    pub site: Settings,
    pub posts: Vec<Post>,
    #[serde(default)]
    pub media: Vec<MediaItem>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MediaItem {
    pub path: String,
    pub size: u64,
    pub mime: String,
}

#[derive(Debug, Default)]
pub struct Imported {
    pub posts: Vec<Post>,
    pub settings: Option<Settings>,
}

#[derive(Debug, Default, Serialize)]
pub struct Outcome {
    pub added: usize,
    pub updated: usize,
    pub skipped: usize,
    pub settings_applied: bool,
}

/* ----------------------------- 导出 ----------------------------- */

fn media_items(media: &[MediaMeta]) -> Vec<MediaItem> {
    media
        .iter()
        .map(|m| MediaItem { path: m.path.clone(), size: m.size, mime: m.mime.clone() })
        .collect()
}

pub fn export_json(data: &SiteData, media: &[MediaMeta]) -> Result<Vec<u8>> {
    let mut posts: Vec<Post> = data
        .posts
        .iter()
        .chain(data.pages.iter())
        .chain(data.drafts.iter())
                .chain(data.scheduled.iter())
        .cloned()
        .collect();
    posts.sort_by(|a, b| b.sort_ts().cmp(&a.sort_ts()));
    let backup = Backup {
        format: FORMAT.to_string(),
        version: VERSION,
        exported_at: crate::util::now_secs(),
        site: data.settings.clone(),
        posts,
        media: media_items(media),
    };
    Ok(serde_json::to_vec_pretty(&backup)?)
}

pub fn export_zip(data: &SiteData, media: &[MediaMeta]) -> Result<Vec<u8>> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut posts: Vec<Post> = data
        .posts
        .iter()
        .chain(data.pages.iter())
        .chain(data.drafts.iter())
                .chain(data.scheduled.iter())
        .cloned()
        .collect();
    posts.sort_by(|a, b| b.sort_ts().cmp(&a.sort_ts()));

    let mut manifest = String::from("# 纸上导出\n\n");
    manifest.push_str(&format!("站点：{}\n导出时间：{}\n文章数：{}\n\n", data.settings.title, crate::util::fmt_datetime(crate::util::now_secs()), posts.len()));

    for (idx, post) in posts.iter().enumerate() {
        manifest.push_str(&format!("- {}. {}\n", idx + 1, post.title));
        let name = if post.is_page() { "pages" } else if post.is_draft() { "drafts" } else { "posts" };
        files.push((
            format!("{name}/{}.md", safe_name(&post.slug)),
            to_markdown(post).into_bytes(),
        ));
    }
    files.push(("README.md".to_string(), manifest.into_bytes()));
    files.push((
        "site.json".to_string(),
        serde_json::to_vec_pretty(&data.settings)?,
    ));
    if !media.is_empty() {
        let list = media_items(media);
        files.push(("media.json".to_string(), serde_json::to_vec_pretty(&list)?));
    }
    archive::zip_write(&files)
}

fn safe_name(slug: &str) -> String {
    let cleaned: String = slug
        .chars()
        .map(|c| if c == '/' || c == '\\' || c == ':' { '-' } else { c })
        .collect();
    if cleaned.trim().is_empty() {
        "untitled".to_string()
    } else {
        cleaned
    }
}

fn quote(value: &str) -> String {
    let needs = value.is_empty()
        || value.contains([':', '#', '"', '\'', '[', ']', '{', '}', ',', '&', '*', '!', '|', '>'])
        || value.starts_with(' ')
        || value.ends_with(' ');
    if needs {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        value.to_string()
    }
}

pub fn to_markdown(post: &Post) -> String {
    let mut out = String::with_capacity(post.content.len() + 256);
    out.push_str("---\n");
    out.push_str(&format!("title: {}\n", quote(&post.title)));
    out.push_str(&format!("slug: {}\n", quote(&post.slug)));
    out.push_str(&format!(
        "date: {}\n",
        crate::util::fmt_datetime(post.sort_ts()).replace(' ', " ")
    ));
    out.push_str(&format!("updated: {}\n", crate::util::fmt_datetime(post.updated_at)));
    if !post.tags.is_empty() {
        out.push_str(&format!("tags: [{}]\n", post.tags.iter().map(|t| quote(t)).collect::<Vec<_>>().join(", ")));
    }
    out.push_str(&format!("status: {}\n", if post.is_draft() { "draft" } else { "published" }));
    out.push_str(&format!("kind: {}\n", if post.is_page() { "page" } else { "post" }));
    if !post.excerpt.is_empty() {
        out.push_str(&format!("excerpt: {}\n", quote(&post.excerpt)));
    }
    if !post.lead.is_empty() {
        out.push_str(&format!("lead: {}\n", quote(&post.lead)));
    }
    out.push_str("---\n\n");
    out.push_str(&post.content);
    if !post.content.ends_with('\n') {
        out.push('\n');
    }
    out
}

/* ----------------------------- 导入解析 ----------------------------- */

/// 解析结果：frontmatter 键值对 + 正文
#[derive(Debug, Clone)]
pub struct Frontmatter {
    pub meta: Vec<(String, String)>,
    pub body: String,
}

impl Frontmatter {
    pub fn get(&self, keys: &[&str]) -> Option<&str> {
        for key in keys {
            if let Some((_, value)) = self.meta.iter().find(|(k, _)| k == key) {
                if !value.trim().is_empty() {
                    return Some(value);
                }
            }
        }
        None
    }
}

/// 识别并拆出 `---`(YAML) 或 `+++`(TOML) 头。没有头时返回 None。
pub fn split_frontmatter(text: &str) -> Option<Frontmatter> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).replace("\r\n", "\n");
    let first_end = text.find('\n')?;
    let first = text[..first_end].trim();
    let (delim, toml) = match first {
        "---" => ("---", false),
        "+++" => ("+++", true),
        _ => return None,
    };

    let mut meta: Vec<(String, String)> = Vec::new();
    let mut pos = first_end + 1;
    let mut closed = false;
    let mut last_key: Option<String> = None;
    let mut multiline = false;

    while pos < text.len() {
        let line_end = text[pos..].find('\n').map(|i| pos + i).unwrap_or(text.len());
        let line = &text[pos..line_end];
        pos = if line_end < text.len() { line_end + 1 } else { text.len() };

        let trimmed = line.trim();
        if trimmed == delim || (delim == "---" && trimmed == "...") {
            closed = true;
            break;
        }
        if trimmed.is_empty() {
            continue;
        }
        if multiline {
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some(key) = &last_key {
                    if let Some((_, value)) = meta.iter_mut().rev().find(|(k, _)| k == key) {
                        if !value.is_empty() {
                            value.push(' ');
                        }
                        value.push_str(trimmed.trim_end_matches('\\'));
                    }
                }
                continue;
            }
            multiline = false;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('-') && last_key.is_some() {
            let item = trimmed.trim_start_matches('-').trim();
            let key = last_key.clone().unwrap_or_default();
            if !item.is_empty() {
                if let Some((_, value)) = meta.iter_mut().rev().find(|(k, _)| k == &key) {
                    if !value.is_empty() {
                        value.push(',');
                    }
                    value.push_str(&unquote(item));
                }
            }
            continue;
        }

        let pair = if toml {
            trimmed.split_once('=').map(|(k, v)| (k, v))
        } else {
            // 只认第一个冒号，避免把时间里的冒号当分隔符
            trimmed.split_once(':').map(|(k, v)| (k, v))
        };
        let Some((raw_key, raw_value)) = pair else { continue };
        let key = raw_key.trim().trim_start_matches('-').trim().to_ascii_lowercase();
        if key.is_empty() || key.contains(' ') && key.split_whitespace().count() > 2 {
            continue;
        }
        let mut value = raw_value.trim().to_string();
        // 行内注释：TOML 的 ` #` 之后
        if toml {
            if let Some(comment) = find_inline_comment(&value) {
                value.truncate(comment);
                value = value.trim().to_string();
            }
        }
        if matches!(value.as_str(), "|" | "|-" | ">" | ">-" | "|+" | ">+") {
            multiline = true;
            last_key = Some(key.clone());
            meta.push((key, String::new()));
            continue;
        }
        let value = if value.starts_with('[') && value.ends_with(']') {
            value[1..value.len() - 1]
                .split(',')
                .map(|v| unquote(v.trim()))
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
                .join(",")
        } else {
            unquote(&value)
        };
        last_key = Some(key.clone());
        meta.push((key, value));
    }

    if !closed {
        return None;
    }

    Some(Frontmatter { meta, body: text[pos..].to_string() })
}

fn find_inline_comment(value: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    let bytes = value.as_bytes();
    for (idx, b) in bytes.iter().enumerate() {
        match quote {
            Some(q) => {
                if *b as char == q {
                    quote = None;
                }
            }
            None => {
                if *b == b'"' || *b == b'\'' {
                    quote = Some(*b as char);
                } else if *b == b'#' && idx > 0 && bytes[idx - 1].is_ascii_whitespace() {
                    return Some(idx);
                }
            }
        }
    }
    None
}

pub fn unquote(value: &str) -> String {
    let v = value.trim();
    if v.len() >= 2 {
        let bytes = v.as_bytes();
        if (bytes[0] == b'"' && bytes[v.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[v.len() - 1] == b'\'')
        {
            let inner = &v[1..v.len() - 1];
            return inner
                .replace("\\\"", "\"")
                .replace("\\n", "\n")
                .replace("\\t", "\t")
                .replace("\\\\", "\\");
        }
    }
    v.to_string()
}

pub fn parse_date(raw: &str) -> Option<i64> {
    use chrono::{FixedOffset, NaiveDate, NaiveDateTime};
    let text = raw.trim().trim_matches('"').trim_matches('\'').trim();
    if text.is_empty() {
        return None;
    }
    // Unix 时间戳（秒或毫秒）
    if text.chars().all(|c| c.is_ascii_digit()) && text.len() >= 10 {
        if let Ok(n) = text.parse::<i64>() {
            return Some(if text.len() >= 13 { n / 1000 } else { n });
        }
    }
    let offset = FixedOffset::east_opt(8 * 3600)?;
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(text) {
        return Some(dt.timestamp());
    }
    // RSS 的 `Wed, 02 Oct 2002 13:00:00 GMT`
    if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(text) {
        return Some(dt.timestamp());
    }
    for fmt in ["%Y-%m-%d %H:%M:%S %z", "%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%d %H:%M:%S%.f %z"] {
        if let Ok(dt) = chrono::DateTime::parse_from_str(text, fmt) {
            return Some(dt.timestamp());
        }
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
        "%Y/%m/%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S%.f",
    ] {
        if let Ok(ndt) = NaiveDateTime::parse_from_str(text, fmt) {
            return ndt.and_local_timezone(offset).single().map(|d| d.timestamp());
        }
    }
    for fmt in ["%Y-%m-%d", "%Y/%m/%d", "%Y%m%d", "%Y.%m.%d"] {
        if let Ok(nd) = NaiveDate::parse_from_str(text, fmt) {
            return nd
                .and_hms_opt(9, 0, 0)
                .and_then(|dt| dt.and_local_timezone(offset).single())
                .map(|d| d.timestamp());
        }
    }
    None
}

/// 解析带 frontmatter 的 Markdown。`filename` 只在缺少标题时兜底。
pub fn from_markdown(text: &str, filename: &str) -> Result<Post> {
    from_markdown_opts(text, filename, true)
}

pub fn from_markdown_opts(text: &str, filename: &str, filename_title: bool) -> Result<Post> {
    let normalized = text.replace("\r\n", "\n");
    let front = split_frontmatter(&normalized);
    let first_line = normalized.lines().next().unwrap_or("").trim();
    let looks_fronted = first_line == "---" || first_line == "+++";
    if looks_fronted && front.is_none() {
        return Err(anyhow!("frontmatter 没有结束标记"));
    }
    let (meta, body) = match front {
        Some(f) => {
            let body = f.body.clone();
            (f, body)
        }
        None => (
            Frontmatter { meta: vec![], body: normalized.clone() },
            normalized.clone(),
        ),
    };
    let get = |keys: &[&str]| meta.get(keys);

    let title = get(&["title", "name"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if !filename_title {
                return None;
            }
            let stem = filename
                .rsplit('/')
                .next()
                .unwrap_or(filename)
                .trim_end_matches(".md")
                .trim_end_matches(".markdown")
                .trim_end_matches(".html")
                .trim_end_matches(".htm")
                .trim_end_matches(".txt");
            if stem.is_empty() { None } else { Some(stem.to_string()) }
        })
        .unwrap_or_else(|| "未命名".to_string());

    let slug_raw = get(&["slug", "url", "permalink", "uri"]).unwrap_or("");
    let slug = slug_from(slug_raw);
    let date = get(&["date", "published", "publishdate", "pubdate", "created", "created_at", "create_time", "published_at"])
        .and_then(parse_date)
        .unwrap_or_else(crate::util::now_secs);
    let updated = get(&["updated", "lastmod", "modified", "updated_at", "update_time"])
        .and_then(parse_date)
        .unwrap_or(date);

    // 标签与分类合并：Kite、Hugo 都把两者分开写，这边只有一个「标签」维度，
    // 只取第一个字段等于丢一半信息
    let tags_raw = ["tags", "categories", "category", "keywords"]
        .iter()
        .filter_map(|key| meta.get(&[*key]))
        .collect::<Vec<_>>()
        .join(", ")
        .replace(['[', ']', '"'], "");
    let tags = crate::store::parse_tags(&tags_raw);

    let status_raw = get(&["status", "draft", "published"]).unwrap_or("");
    let status = match status_raw.trim().to_ascii_lowercase().as_str() {
        // scheduled 是「到点自动发」，搬过来时没有调度器，落成草稿最稳妥：
        // 直接当已发布会让未来时间的文章立刻出现在首页
        "draft" | "true" | "hidden" | "private" | "unpublished" | "scheduled" | "0" => STATUS_DRAFT,
        _ => STATUS_PUBLISHED,
    };
    let kind = match get(&["kind", "layout", "type"]).unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "page" | "pages" | "single" => KIND_PAGE,
        _ => KIND_POST,
    };

    let content = body.trim_start_matches('\n');
    let (content, more_excerpt) = split_more_marker(content);
    let plain = crate::markdown::plain_text(&content);
    let excerpt = get(&["excerpt", "description", "summary", "seo_description", "meta_description"])
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(more_excerpt)
        .unwrap_or_else(|| crate::markdown::excerpt_from(&plain, 90));

    Ok(Post {
        id: crate::store::new_id(),
        slug: slug.trim().to_string(),
        title: title.trim().to_string(),
        excerpt,
        content,
        tags,
        status: status.to_string(),
        kind: kind.to_string(),
        created_at: date,
        updated_at: updated,
        published_at: if status == STATUS_PUBLISHED { date } else { 0 },
        views: 0,
        lead: get(&["lead", "subtitle"]).unwrap_or("").to_string(),
    })
}

/// `url: /posts/hello/` → `hello`；普通 slug 原样返回
fn slug_from(raw: &str) -> String {
    let raw = raw.trim().trim_matches('/');
    if raw.is_empty() {
        return String::new();
    }
    if raw.contains('/') {
        raw.rsplit('/').next().unwrap_or(raw).to_string()
    } else {
        raw.to_string()
    }
}

/// Hexo 的 `<!-- more -->`：之前的内容当摘要
fn split_more_marker(content: &str) -> (String, Option<String>) {
    for marker in ["<!-- more -->", "<!--more-->", "<!-- 更多 -->"] {
        if let Some(pos) = content.find(marker) {
            let excerpt = crate::markdown::plain_text(&content[..pos]);
            let excerpt = crate::markdown::excerpt_from(&excerpt, 120);
            let kept = format!("{}{}", &content[..pos], &content[pos + marker.len()..]);
            return (kept, Some(excerpt));
        }
    }
    (content.to_string(), None)
}

/* ----------------------------- 落库 ----------------------------- */

/// 把导入结果写进数据库。`replace` 为真时先清空全部内容。
///
/// **整个写入在一个 redb 事务里完成**（`Store::apply_posts_batch`）。
/// 旧实现逐篇 `put_post`：N 篇就是 N 个写事务，中途失败会留下
/// "半个库"——前半进去了、后半没进，而 `replace` 模式下旧数据已经删了。
/// 现在要么全成，要么一条都没动。
pub fn apply(store: &Store, data: &SiteData, imported: Imported, replace: bool) -> Result<Outcome> {
    let mut outcome = Outcome::default();

    // 预先算好「要删谁」「要写什么」「哪些旧 slug 映射要清」，
    // 计算阶段只读不写，失败也不会留下中间状态。
    // 「覆盖导入」只替换**已发布文章**。独立页面（关于页等）和草稿共用 POSTS
    // 表，但它们是站长自己写的内容，不属于对方备份里的文章列表 —— 全删会让
    // 导入之后页脚「关于」直接 404。早期这里直接 all_posts()，实测导入后关于页消失。
    let removals: Vec<String> = if replace {
        store.all_posts()?
            .into_iter()
            .filter(|p| p.is_published() && !p.is_page())
            .map(|p| p.id)
            .collect()
    } else {
        Vec::new()
    };

    let mut posts: Vec<Post> = Vec::with_capacity(imported.posts.len());
    let mut dropped: Vec<(String, String)> = Vec::new();
    // 事务内还没有写入的 slug 也需要判重（同一批里两篇同名）
    let mut reserved: std::collections::HashSet<String> = std::collections::HashSet::new();

    for post in imported.posts {
        if post.title.trim().is_empty() {
            outcome.skipped += 1;
            continue;
        }
        let desired = if post.slug.trim().is_empty() { &post.title } else { &post.slug };
        let base = crate::markdown::slugify(desired);
        let existing = data.post_by_slug(&post.slug).cloned();
        let mut record = post;
        match existing {
            Some(old) if !replace => {
                record.id = old.id.clone();
                record.created_at = if old.created_at > 0 { old.created_at } else { record.created_at };
                record.views = old.views;
                record.slug = unique_within(store, &base, Some(old.id.as_str()), &reserved)?;
                if record.slug != old.slug {
                    dropped.push((old.slug.clone(), old.id.clone()));
                }
                outcome.updated += 1;
            }
            _ => {
                record.slug = unique_within(store, &base, None, &reserved)?;
                outcome.added += 1;
            }
        }
        reserved.insert(record.slug.clone());
        posts.push(record);
    }

    if !posts.is_empty() || !removals.is_empty() {
        store.apply_posts_batch(&removals, &posts, &dropped)?;
    }

    if let Some(settings) = imported.settings {
        store.save_settings(&settings)?;
        outcome.settings_applied = true;
    }
    Ok(outcome)
}

/// `store::unique_slug` 的批内版本：除了查库，还要避开本批已经占用的 slug。
fn unique_within(
    store: &Store,
    base: &str,
    except_id: Option<&str>,
    reserved: &std::collections::HashSet<String>,
) -> Result<String> {
    let mut candidate = base.to_string();
    let mut n = 1;
    loop {
        if !reserved.contains(&candidate) {
            match store.slug_owner(&candidate)? {
                None => return Ok(candidate),
                Some(owner) if Some(owner.as_str()) == except_id => return Ok(candidate),
                Some(_) => {}
            }
        }
        n += 1;
        candidate = format!("{base}-{n}");
    }
}

/* --------------------------- 自动快照 --------------------------- */

pub fn snapshot_dir(data_dir: &std::path::Path) -> std::path::PathBuf {
    data_dir.join("backups")
}

/// 写一份本地快照，返回文件名
pub fn write_snapshot(
    data_dir: &std::path::Path,
    data: &SiteData,
    media: &[MediaMeta],
) -> Result<String> {
    let dir = snapshot_dir(data_dir);
    std::fs::create_dir_all(&dir)?;
    let stamp: String = crate::util::fmt_datetime(crate::util::now_secs())
        .chars()
        .filter(|c| c.is_ascii_digit())
        .take(12)
        .collect();
    let name = format!("backup-{stamp}.json");
    let bytes = export_json(data, media)?;
    let tmp = dir.join(format!(".{name}.tmp"));
    std::fs::write(&tmp, &bytes)?;
    std::fs::rename(&tmp, dir.join(&name))?;
    prune(data_dir, 7);
    Ok(name)
}

/// 列出本地快照，新的在前
pub fn list_snapshots(data_dir: &std::path::Path) -> Vec<(String, u64, i64)> {
    let dir = snapshot_dir(data_dir);
    let mut items = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("backup-") || !name.ends_with(".json") {
                continue;
            }
            let meta = match entry.metadata() {
                Ok(m) => m,
                Err(_) => continue,
            };
            let created = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            items.push((name, meta.len(), created));
        }
    }
    items.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| b.0.cmp(&a.0)));
    items
}

/// 只保留最近 keep 份
///
/// 按**修改时间**降序保留，与文件名里的时间戳无关 —— 文件名可能被用户
/// 手工改过，mtime 才是「实际写盘时间」。`keep` 至少为 1，传 0 会被
/// 抬到 1：否则一次误传就把所有快照删光，而这是唯一的本地回滚手段。
pub fn prune(data_dir: &std::path::Path, keep: usize) {
    let keep = keep.max(1);
    let items = list_snapshots(data_dir);
    if items.len() <= keep {
        return;
    }
    let dir = snapshot_dir(data_dir);
    for (name, _, _) in items.into_iter().skip(keep) {
        let _ = std::fs::remove_file(dir.join(name));
    }
}

/// 校验快照文件名，拒绝任何路径成分
pub fn safe_snapshot_name(name: &str) -> Option<String> {
    if name.starts_with("backup-")
        && name.ends_with(".json")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        Some(name.to_string())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 快照只留最近 N 份。以前注释写着「保留最近 7 份」，但从来没调用过
    /// prune —— 一年下来 365 个 JSON，而 /data 常常挂在小容量云盘上。
    /// 这里锁住两个行为：数量上限、以及保留的是**最新**的那些。
    #[test]
    fn prune_keeps_newest_and_never_wipes_everything() {
        let dir = std::env::temp_dir().join(format!("onpaper-prune-{}", crate::security::random_hex(6)));
        let snaps = snapshot_dir(&dir);
        std::fs::create_dir_all(&snaps).unwrap();

        // 造 10 份，文件名时间戳递增，同时把 mtime 也设成递增
        for i in 0..10 {
            let name = format!("backup-202612{:02}1200.json", i + 1);
            let path = snaps.join(&name);
            std::fs::write(&path, b"{}").unwrap();
            // 每份间隔一天，保证 mtime 严格递增（list_snapshots 按 mtime 排序）
            let secs = 1_800_000_000u64 + (i as u64) * 86400;
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            let ft = filetime_from(t);
            set_mtime(&path, ft);
        }

        prune(&dir, 7);
        let left = list_snapshots(&dir);
        assert_eq!(left.len(), 7, "必须只留 7 份");
        // 最新的那一份一定还在
        assert!(
            left.iter().any(|(n, _, _)| n == "backup-202612101200.json"),
            "最新的一份不能被删"
        );
        // 最旧的三份必须没了
        for i in 1..=3 {
            let gone = format!("backup-202612{:02}1200.json", i);
            assert!(!left.iter().any(|(n, _, _)| *n == gone), "{gone} 应已删除");
        }

        // keep=0 会被抬到 1：这是唯一的本地回滚手段，不能一次误传就清空
        prune(&dir, 0);
        assert_eq!(list_snapshots(&dir).len(), 1, "keep=0 也必须留 1 份");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 跨平台设置 mtime：std 没有稳定 API，只能借 filetime 或外部命令。
    /// 这里退而求其次 —— 用 `File::set_times`（1.75+ 稳定）。
    fn filetime_from(t: std::time::SystemTime) -> std::fs::FileTimes {
        std::fs::FileTimes::new().set_modified(t)
    }

    fn set_mtime(path: &std::path::Path, t: std::fs::FileTimes) {
        if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
            let _ = f.set_times(t);
        }
    }

    #[test]
    fn frontmatter_roundtrip() {
        let md = "---\ntitle: \"测试：文章\"\nslug: test-post\n\
                  date: 2026-11-12 10:30:00\ntags: [设计, 排版]\nstatus: published\nkind: post\n---\n\n正文内容。\n";
        let post = from_markdown(md, "test.md").unwrap();
        assert_eq!(post.title, "测试：文章");
        assert_eq!(post.slug, "test-post");
        assert_eq!(post.tags, vec!["设计", "排版"]);
        assert_eq!(post.updated_at, post.published_at);
        assert!(post.content.starts_with("正文内容"));
    }

    #[test]
    fn parses_dash_list_tags() {
        let md = "---\ntitle: A\ntags:\n  - 一\n  - 二\n---\n正文";
        let post = from_markdown(md, "a.md").unwrap();
        assert_eq!(post.tags, vec!["一", "二"]);
    }

    #[test]
    fn falls_back_to_filename() {
        let post = from_markdown("没有 frontmatter 的内容", "我的文章.md").unwrap();
        assert_eq!(post.title, "我的文章");
        assert_eq!(post.slug, "");
    }

    /// 覆盖导入只能替换「已发布文章」。独立页面（关于页）与草稿共用 POSTS 表，
    /// 早期 all_posts() 把它们一起删掉，导致导入之后页脚「关于」404。
    #[test]
    fn replace_import_keeps_pages_and_drafts() {
        let post = |id: &str, slug: &str, kind: &str, status: &str| crate::model::Post {
            id: id.into(),
            slug: slug.into(),
            title: slug.into(),
            excerpt: String::new(),
            content: "正文".into(),
            tags: vec![],
            status: status.into(),
            kind: kind.into(),
            created_at: 1,
            updated_at: 1,
            published_at: 1,
            views: 0,
            lead: String::new(),
        };
        let all = vec![
            post("p1", "post-1", crate::model::KIND_POST, crate::model::STATUS_PUBLISHED),
            post("pg", "about", crate::model::KIND_PAGE, crate::model::STATUS_PUBLISHED),
            post("d1", "draft-1", crate::model::KIND_POST, crate::model::STATUS_DRAFT),
        ];
        // 复刻 apply() 里的 removals 筛选逻辑
        let removals: Vec<String> = all
            .into_iter()
            .filter(|p| p.is_published() && !p.is_page())
            .map(|p| p.id)
            .collect();
        assert_eq!(removals, vec!["p1".to_string()], "只删已发布文章，保留页面与草稿");
    }
}
