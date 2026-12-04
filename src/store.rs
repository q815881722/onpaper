use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use redb::{Database, ReadableTable, TableDefinition};

use crate::model::*;

const POSTS: TableDefinition<&str, &[u8]> = TableDefinition::new("posts");
const SLUGS: TableDefinition<&str, &str> = TableDefinition::new("slugs");
const USERS: TableDefinition<&str, &[u8]> = TableDefinition::new("users");
const SESSIONS: TableDefinition<&str, &[u8]> = TableDefinition::new("sessions");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("meta");
/// 评论按 id 存，值里带 post_id；查询时扫表按 post_id 过滤。
/// 评论量级远小于文章，且只走前台异步接口与后台，不进命中路径。
const COMMENTS: TableDefinition<&str, &[u8]> = TableDefinition::new("comments");
/// 友链按 id 存。
const LINKS: TableDefinition<&str, &[u8]> = TableDefinition::new("links");
/// 每日浏览量快照：key 是 `YYYY-MM-DD`，value 是当天累计增量。
/// 由 `flush_views` 落盘时顺手写一条，后台统计面板读它画趋势。
const DAILY_VIEWS: TableDefinition<&str, &[u8]> = TableDefinition::new("daily_views");
/// 访客统计：key 形如 `2026-12-04|中国·福建省|1.2.3.4`，value 是次数。
const VISITS: TableDefinition<&str, u64> = TableDefinition::new("visits");

/// redb 封装：写入走这里，读取几乎全在内存索引里完成。
pub struct Store {
    db: Database,
    pub dir: PathBuf,
}

impl Store {
    pub fn open(dir: &PathBuf) -> Result<Arc<Self>> {
        std::fs::create_dir_all(dir).with_context(|| format!("创建数据目录失败: {}", dir.display()))?;
        let file = dir.join("onpaper.redb");
        let db = Database::create(&file).context("打开数据库失败")?;

        // 确保所有表都已创建
        let txn = db.begin_write()?;
        {
            txn.open_table(POSTS)?;
            txn.open_table(SLUGS)?;
            txn.open_table(USERS)?;
            txn.open_table(SESSIONS)?;
            txn.open_table(META)?;
            txn.open_table(COMMENTS)?;
            txn.open_table(LINKS)?;
            txn.open_table(DAILY_VIEWS)?;
            txn.open_table(VISITS)?;
        }
        txn.commit()?;

        Ok(Arc::new(Self { db, dir: dir.clone() }))
    }

    pub fn put_post(&self, post: &Post) -> Result<()> {
        let bytes = serde_json::to_vec(post)?;
        let txn = self.db.begin_write()?;
        {
            let mut posts = txn.open_table(POSTS)?;
            let mut slugs = txn.open_table(SLUGS)?;
            // 改 slug 之后必须把旧映射删掉，否则旧地址会一直指向这篇文章、
            // 而且新文章再想用这个 slug 会被判成「已占用」，永远拿不到。
            let previous: Option<String> = {
                let guard = posts.get(post.id.as_str())?;
                match guard {
                    Some(g) => serde_json::from_slice::<Post>(g.value()).ok().map(|p| p.slug),
                    None => None,
                }
            };
            if let Some(old) = previous {
                if old != post.slug {
                    let owner = {
                        let guard = slugs.get(old.as_str())?;
                        guard.map(|g| g.value().to_string())
                    };
                    if owner.as_deref() == Some(post.id.as_str()) {
                        slugs.remove(old.as_str())?;
                    }
                }
            }
            posts.insert(post.id.as_str(), bytes.as_slice())?;
            slugs.insert(post.slug.as_str(), post.id.as_str())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// 一次事务里落盘一整批导入结果。
    ///
    /// 旧实现是 `for post { ... store.put_post(&post)? }` —— N 篇文章就是
    /// N 个 redb 写事务，中途失败（磁盘满、进程被杀）会留下"半个库"：
    /// 前 30 篇进去了，后 70 篇没进，而且 `replace` 模式下旧数据已经删了。
    /// 现在把这些合并成一个事务，要么全成、要么全不成。
    ///
    /// `removals` 里的 id 会先被删掉（覆盖导入用），`slugs` 是
    /// 「旧 slug → 拥有者 id」，用于清掉被改名文章遗留的映射。
    pub fn apply_posts_batch(
        &self,
        removals: &[String],
        posts: &[Post],
        drop_slugs: &[(String, String)],
    ) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(POSTS)?;
            let mut slugs = txn.open_table(SLUGS)?;
            for id in removals {
                // 删文章必须同时删掉它的 slug 映射：否则替换导入之后，
                // 旧地址仍然指向一个已经不存在的 id，前台按 slug 查不到、
                // 后台再想用这个 slug 又会被判成「已占用」。
                let old_slug: Option<String> = match table.get(id.as_str())? {
                    Some(g) => serde_json::from_slice::<Post>(g.value()).ok().map(|p| p.slug),
                    None => None,
                };
                if let Some(slug) = old_slug {
                    let owner = {
                        let guard = slugs.get(slug.as_str())?;
                        guard.map(|x| x.value().to_string())
                    };
                    if owner.as_deref() == Some(id.as_str()) {
                        slugs.remove(slug.as_str())?;
                    }
                }
                table.remove(id.as_str())?;
            }
            for (slug, owner) in drop_slugs {
                let current = {
                    let guard = slugs.get(slug.as_str())?;
                    guard.map(|g| g.value().to_string())
                };
                if current.as_deref() == Some(owner.as_str()) {
                    slugs.remove(slug.as_str())?;
                }
            }
            for post in posts {
                let bytes = serde_json::to_vec(post)?;
                // 同一 id 改名：先按旧记录删映射
                if let Some(g) = table.get(post.id.as_str())? {
                    if let Ok(old) = serde_json::from_slice::<Post>(g.value()) {
                        drop(g);
                        if old.slug != post.slug {
                            let owner = {
                                let sg = slugs.get(old.slug.as_str())?;
                                sg.map(|x| x.value().to_string())
                            };
                            if owner.as_deref() == Some(post.id.as_str()) {
                                slugs.remove(old.slug.as_str())?;
                            }
                        }
                    }
                }
                table.insert(post.id.as_str(), bytes.as_slice())?;
                slugs.insert(post.slug.as_str(), post.id.as_str())?;
            }
        }
        txn.commit()?;
        Ok(())
    }

    pub fn delete_post(&self, post: &Post) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut posts = txn.open_table(POSTS)?;
            posts.remove(post.id.as_str())?;
            let mut slugs = txn.open_table(SLUGS)?;
            let owner = {
                let guard = slugs.get(post.slug.as_str())?;
                guard.map(|g| g.value().to_string())
            };
            if owner.as_deref() == Some(post.id.as_str()) {
                slugs.remove(post.slug.as_str())?;
            }
        }
        txn.commit()?;
        Ok(())
    }

    pub fn slug_owner(&self, slug: &str) -> Result<Option<String>> {
        let txn = self.db.begin_read()?;
        let slugs = txn.open_table(SLUGS)?;
        Ok(slugs.get(slug)?.map(|g| g.value().to_string()))
    }

    pub fn all_posts(&self) -> Result<Vec<Post>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(POSTS)?;
        let mut out = Vec::new();
        for item in table.iter()? {
            let (_, value) = item?;
            match serde_json::from_slice::<Post>(value.value()) {
                Ok(post) => out.push(post),
                Err(err) => tracing::warn!("跳过损坏的文章记录: {err}"),
            }
        }
        Ok(out)
    }

    pub fn get_post(&self, id: &str) -> Result<Option<Post>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(POSTS)?;
        Ok(match table.get(id)? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn settings(&self) -> Result<Option<Settings>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(META)?;
        Ok(match table.get("settings")? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let bytes = serde_json::to_vec(settings)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(META)?;
            table.insert("settings", bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn meta_get(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(META)?;
        Ok(table.get(key)?.map(|v| v.value().to_vec()))
    }

    pub fn meta_set(&self, key: &str, value: &[u8]) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(META)?;
            table.insert(key, value)?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn user(&self, username: &str) -> Result<Option<User>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(USERS)?;
        Ok(match table.get(username)? {
            Some(v) => Some(serde_json::from_slice(v.value())?),
            None => None,
        })
    }

    pub fn save_user(&self, user: &User) -> Result<()> {
        let bytes = serde_json::to_vec(user)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(USERS)?;
            table.insert(user.username.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn user_count(&self) -> Result<usize> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(USERS)?;
        let mut n = 0;
        for item in table.iter()? {
            item?;
            n += 1;
        }
        Ok(n)
    }

    pub fn session_put(&self, token: &str, value: &str) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(SESSIONS)?;
            table.insert(token, value.as_bytes())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn session_get(&self, token: &str) -> Result<Option<String>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(SESSIONS)?;
        Ok(match table.get(token)? {
            Some(v) => Some(String::from_utf8_lossy(v.value()).to_string()),
            None => None,
        })
    }

    pub fn session_del(&self, token: &str) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(SESSIONS)?;
            table.remove(token)?;
        }
        txn.commit()?;
        Ok(())
    }

    /// 删除某个账号的会话（改密后踢掉其它设备）
    pub fn session_delete_user(&self, user: &str, except: Option<&str>) -> Result<usize> {
        let txn = self.db.begin_write()?;
        let mut removed = 0;
        {
            let mut table = txn.open_table(SESSIONS)?;
            let mut stale: Vec<String> = Vec::new();
            for item in table.iter()? {
                let (k, v) = item?;
                let text = std::str::from_utf8(v.value()).unwrap_or("");
                let owner = text.split('|').next().unwrap_or("");
                if owner == user && Some(k.value()) != except {
                    stale.push(k.value().to_string());
                }
            }
            for token in stale {
                table.remove(token.as_str())?;
                removed += 1;
            }
        }
        txn.commit()?;
        Ok(removed)
    }

    /// 清理过期会话。
    ///
    /// 会话格式是 `user|exp|csrf`（见 `Session::encode`）。旧实现用
    /// `split('|').next_back()` 取"最后一段"当 exp —— 最后一段是 csrf
    /// 十六进制串，`parse::<i64>()` 必然失败，`unwrap_or(0)` 于是让
    /// `exp < now` 永远成立：每小时把**全部**会话删光，进程内存里还留着
    /// 的那份掩盖了这个问题，一重启所有人都掉线。
    /// 这里改成按位置取第二段，并用 `Session::decode` 做同源解析。
    pub fn session_gc(&self, now: i64) -> Result<usize> {
        let txn = self.db.begin_write()?;
        let mut removed = 0;
        {
            let mut table = txn.open_table(SESSIONS)?;
            let mut stale = Vec::new();
            for item in table.iter()? {
                let (k, v) = item?;
                let text = std::str::from_utf8(v.value()).unwrap_or("");
                // 解析不出来的一律当过期：宁可让人重登，也不留一条永不失效的会话
                let alive = crate::security::Session::decode(text)
                    .map(|s| s.exp > now)
                    .unwrap_or(false);
                if !alive {
                    stale.push(k.value().to_string());
                }
            }
            for token in stale {
                table.remove(token.as_str())?;
                removed += 1;
            }
        }
        txn.commit()?;
        Ok(removed)
    }

    /// 把一批浏览量增量累加进文章记录。一个事务、一次遍历，
    /// 只改 `views` 字段，不碰正文。
    pub fn add_views(&self, deltas: &[(String, u64)]) -> Result<usize> {
        if deltas.is_empty() {
            return Ok(0);
        }
        let txn = self.db.begin_write()?;
        let mut updated = 0;
        {
            let mut table = txn.open_table(POSTS)?;
            for (id, add) in deltas {
                let mut post = match table.get(id.as_str())? {
                    Some(g) => match serde_json::from_slice::<Post>(g.value()) {
                        Ok(p) => p,
                        Err(_) => continue,
                    },
                    None => continue,
                };
                post.views = post.views.saturating_add(*add);
                let bytes = serde_json::to_vec(&post)?;
                table.insert(id.as_str(), bytes.as_slice())?;
                updated += 1;
            }
        }
        txn.commit()?;
        Ok(updated)
    }

    pub fn db_size(&self) -> u64 {
        std::fs::metadata(self.dir.join("onpaper.redb")).map(|m| m.len()).unwrap_or(0)
    }

    /* ------------------------------ 评论 ------------------------------ */

    pub fn put_comment(&self, comment: &Comment) -> Result<()> {
        let bytes = serde_json::to_vec(comment)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(COMMENTS)?;
            table.insert(comment.id.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_comment(&self, id: &str) -> Result<Option<Comment>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(COMMENTS)?;
        Ok(table.get(id)?.map(|g| serde_json::from_slice(g.value())).transpose()?)
    }

    /// 全量评论。后台按时间倒序展示；前台只取已发布的，过滤在调用方做。
    pub fn all_comments(&self) -> Result<Vec<Comment>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(COMMENTS)?;
        let mut out = Vec::new();
        for item in table.iter()? {
            let (_, value) = item?;
            if let Ok(c) = serde_json::from_slice::<Comment>(value.value()) {
                out.push(c);
            }
        }
        Ok(out)
    }

    pub fn delete_comment(&self, id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let removed = {
            let mut table = txn.open_table(COMMENTS)?;
            let existed = table.remove(id)?.is_some();
            existed
        };
        txn.commit()?;
        Ok(removed)
    }

    /// 一次事务里批量设置状态（审核通过 / 标记垃圾），避免逐条写。
    pub fn set_comment_status(&self, ids: &[String], status: &str) -> Result<usize> {
        let txn = self.db.begin_write()?;
        let mut updated = 0;
        {
            let mut table = txn.open_table(COMMENTS)?;
            for id in ids {
                let existing = table.get(id.as_str())?.map(|g| serde_json::from_slice::<Comment>(g.value()).ok());
                if let Some(Some(mut c)) = existing {
                    c.status = status.to_string();
                    let bytes = serde_json::to_vec(&c)?;
                    table.insert(id.as_str(), bytes.as_slice())?;
                    updated += 1;
                }
            }
        }
        txn.commit()?;
        Ok(updated)
    }

    /* ------------------------------ 友链 ------------------------------ */

    pub fn put_link(&self, link: &Link) -> Result<()> {
        let bytes = serde_json::to_vec(link)?;
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(LINKS)?;
            table.insert(link.id.as_str(), bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    pub fn get_link(&self, id: &str) -> Result<Option<Link>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(LINKS)?;
        Ok(table.get(id)?.map(|g| serde_json::from_slice(g.value())).transpose()?)
    }

    pub fn all_links(&self) -> Result<Vec<Link>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(LINKS)?;
        let mut out = Vec::new();
        for item in table.iter()? {
            let (_, value) = item?;
            if let Ok(link) = serde_json::from_slice::<Link>(value.value()) {
                out.push(link);
            }
        }
        Ok(out)
    }

    pub fn delete_link(&self, id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let removed = {
            let mut table = txn.open_table(LINKS)?;
            let existed = table.remove(id)?.is_some();
            existed
        };
        txn.commit()?;
        Ok(removed)
    }

    /* --------------------------- 浏览量趋势 --------------------------- */

    /// 累加某一天的浏览量快照。同一天已有的值相加。
    pub fn add_daily_views(&self, day: &str, delta: u64) -> Result<()> {
        if delta == 0 {
            return Ok(());
        }
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(DAILY_VIEWS)?;
            let prev = table
                .get(day)?
                .and_then(|g| serde_json::from_slice::<u64>(g.value()).ok())
                .unwrap_or(0);
            let bytes = serde_json::to_vec(&prev.saturating_add(delta))?;
            table.insert(day, bytes.as_slice())?;
        }
        txn.commit()?;
        Ok(())
    }

    /// 批量累加访客计数。key = `日期|地域|IP`，一次事务写完。
    pub fn add_visits(&self, day: &str, rows: &[(String, String, u64)]) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(VISITS)?;
            for (region, ip, n) in rows {
                let key = format!("{day}|{region}|{ip}");
                let prev = table.get(key.as_str())?.map(|g| g.value()).unwrap_or(0);
                table.insert(key.as_str(), prev.saturating_add(*n))?;
            }
        }
        txn.commit()?;
        Ok(())
    }

    /// 读取最近 n 天的访客明细。返回 (日期, 地域, IP, 次数)。
    pub fn visits(&self, days: usize) -> Result<Vec<(String, String, String, u64)>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(VISITS)?;
        let cutoff = (chrono::Utc::now().date_naive() - chrono::Duration::days(days as i64 - 1))
            .format("%Y-%m-%d").to_string();
        let mut out = Vec::new();
        for item in table.iter()? {
            let (key, value) = item?;
            let key = key.value();
            let mut parts = key.splitn(3, '|');
            let day = parts.next().unwrap_or("");
            if day < cutoff.as_str() {
                continue;
            }
            let region = parts.next().unwrap_or("未知");
            let ip = parts.next().unwrap_or("");
            out.push((day.to_string(), region.to_string(), ip.to_string(), value.value()));
        }
        Ok(out)
    }

    /// 清理超过 keep_days 天的访客明细，避免库无限增长。
    pub fn prune_visits(&self, keep_days: usize) -> Result<usize> {
        let cutoff = (chrono::Utc::now().date_naive() - chrono::Duration::days(keep_days as i64))
            .format("%Y-%m-%d").to_string();
        let txn = self.db.begin_write()?;
        let mut removed = 0;
        {
            let mut table = txn.open_table(VISITS)?;
            let keys: Vec<String> = table.iter()?
                .filter_map(|item| item.ok())
                .filter(|(k, _)| k.value().split('|').next().unwrap_or("") < cutoff.as_str())
                .map(|(k, _)| k.value().to_string())
                .collect();
            for key in keys {
                table.remove(key.as_str())?;
                removed += 1;
            }
        }
        txn.commit()?;
        Ok(removed)
    }

    /// 最近 n 天的浏览量（含没有数据的日子，值为 0）。
    pub fn daily_views(&self, days: usize) -> Result<Vec<(String, u64)>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(DAILY_VIEWS)?;
        let mut map = std::collections::HashMap::new();
        for item in table.iter()? {
            let (key, value) = item?;
            if let Ok(v) = serde_json::from_slice::<u64>(value.value()) {
                map.insert(key.value().to_string(), v);
            }
        }
        let mut out = Vec::with_capacity(days);
        let today = chrono::Utc::now().date_naive();
        for i in (0..days).rev() {
            let day = today - chrono::Duration::days(i as i64);
            let key = day.format("%Y-%m-%d").to_string();
            out.push((key.clone(), map.get(&key).copied().unwrap_or(0)));
        }
        Ok(out)
    }
}

/// 从磁盘重建内存索引
pub fn load_site(store: &Store) -> Result<SiteData> {
    let settings = store.settings()?.unwrap_or_default();
    let mut all = store.all_posts()?;

    all.sort_by(|a, b| b.sort_ts().cmp(&a.sort_ts()).then_with(|| b.created_at.cmp(&a.created_at)));

    let mut posts = Vec::new();
    let mut pages = Vec::new();
    let mut drafts = Vec::new();
    let mut by_slug = HashMap::new();
    let mut by_id = HashMap::new();

    for post in all {
        by_slug.insert(post.slug.clone(), post.clone());
        by_id.insert(post.id.clone(), post.clone());
        if !post.is_published() {
            drafts.push(post);
        } else if post.is_page() {
            pages.push(post);
        } else {
            posts.push(post);
        }
    }

    let mut counts: HashMap<String, u64> = HashMap::new();
    for post in &posts {
        for tag in &post.tags {
            *counts.entry(tag.clone()).or_insert(0) += 1;
        }
    }
    let mut tags: Vec<TagRef> = counts
        .into_iter()
        .map(|(name, count)| TagRef { slug: crate::markdown::slugify(&name), name, count })
        .collect();
    tags.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

    // 检索索引在这里一次算好，搜索请求不再重复解析 Markdown
    let search = posts.iter().chain(pages.iter()).map(SearchDoc::new).collect();

    Ok(SiteData {
        settings,
        posts,
        pages,
        drafts,
        by_slug,
        by_id,
        tags,
        search,
        versions: crate::util::now_secs() as u64,
    })
}

pub fn new_id() -> String {
    use rand::RngCore;
    let mut buf = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut buf);
    let tail: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}{}", crate::util::now_secs(), tail)
}

/// 首次启动时写入演示内容，避免面对一个空白站点
pub fn seed_if_empty(store: &Store) -> Result<bool> {
    let existing = store.all_posts()?;
    if !existing.is_empty() {
        return Ok(false);
    }
    let now = crate::util::now_secs();
    let samples = crate::seed::samples(now);
    for post in samples {
        store.put_post(&post)?;
    }
    Ok(true)
}

pub fn ensure_admin(store: &Store, username: &str, password: &str) -> Result<bool> {
    if store.user(username)?.is_some() {
        return Ok(false);
    }
    let hash = crate::security::hash_password(password)?;
    store.save_user(&User {
        username: username.to_string(),
        password_hash: hash,
        created_at: crate::util::now_secs(),
    })?;
    Ok(true)
}

/// 一次性迁移用：把已有管理员的密码重置为当前默认口令。
/// 只在显式设置 ONPAPER_RESET_ADMIN_PASS 时调用，绝不在正常启动时碰用户的密码。
pub fn reset_admin_password(store: &Store, username: &str, password: &str) -> Result<()> {
    let user = store.user(username)?
        .ok_or_else(|| anyhow::anyhow!("管理员账号不存在: {username}"))?;
    let hash = crate::security::hash_password(password)?;
    store.save_user(&User { password_hash: hash, ..user })
}

pub fn ensure_settings(store: &Store) -> Result<Settings> {
    if let Some(mut s) = store.settings()? {
        // 一次性隐私收敛（v0.4.13）：老库里这三项默认是开的，会把整站
        // 文章 slug（UUIDv7 内含时间戳）和 lastmod 时间线一次暴露出去。
        // 只迁移一次，之后站长可在后台按自己的 SEO 需求改回。
        const MIGRATED: &str = "privacy_defaults_v2";
        if store.meta_get(MIGRATED)?.is_none() {
            s.footer_show_rss = false;
            s.footer_show_sitemap = false;
            s.sitemap_lastmod = false;
            s.sitemap_include_posts = false;
            s.feed_include_dates = false;
            store.save_settings(&s)?;
            store.meta_set(MIGRATED, b"1")?;
        }
        return Ok(s);
    }
    let s = Settings::default();
    store.save_settings(&s)?;
    let _ = store.meta_set("privacy_defaults_v2", b"1");
    Ok(s)
}

/// 生成唯一 slug（重名时追加 -2、-3）
pub fn unique_slug(store: &Store, desired: &str, except_id: Option<&str>) -> Result<String> {
    let base = crate::markdown::slugify(desired);
    let mut candidate = base.clone();
    let mut n = 1;
    loop {
        match store.slug_owner(&candidate)? {
            None => return Ok(candidate),
            Some(owner) if Some(owner.as_str()) == except_id => return Ok(candidate),
            Some(_) => {
                n += 1;
                candidate = format!("{base}-{n}");
            }
        }
    }
}

pub fn kind_or_default(kind: &str) -> &str {
    if kind == KIND_PAGE {
        KIND_PAGE
    } else {
        KIND_POST
    }
}

pub fn status_or_default(status: &str) -> &str {
    if status == STATUS_DRAFT {
        STATUS_DRAFT
    } else {
        STATUS_PUBLISHED
    }
}

pub fn parse_tags(input: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in input.split([',', '，', ';', '；', ' ', '#']) {
        let tag = raw.trim();
        if tag.is_empty() || tag.len() > 24 {
            continue;
        }
        if !out.iter().any(|t| t == tag) {
            out.push(tag.to_string());
        }
    }
    out.truncate(12);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Post, STATUS_PUBLISHED};

    /// 每个测试用一个独立的临时目录，跑完删掉（redb 会持有文件锁）。
    fn temp_store(tag: &str) -> (Arc<Store>, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "onpaper-test-{tag}-{}-{}",
            std::process::id(),
            crate::util::now_millis()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::open(&dir).expect("打开临时数据库失败");
        (store, dir)
    }

    fn sample(slug: &str) -> Post {
        Post {
            id: format!("id-{slug}"),
            slug: slug.to_string(),
            title: slug.to_string(),
            excerpt: String::new(),
            content: "正文".to_string(),
            tags: vec![],
            status: STATUS_PUBLISHED.to_string(),
            kind: crate::model::KIND_POST.to_string(),
            created_at: 1,
            updated_at: 1,
            published_at: 1,
            views: 0,
            lead: String::new(),
        }
    }

    /// 这是本轮最严重的一条：`session_gc` 曾用 `next_back()` 取最后一段当 exp，
    /// 取到的是 csrf（十六进制），`parse::<i64>()` 必失败 → exp=0 →
    /// 每小时把**全部**会话删光，7 天 TTL 形同虚设。
    /// 这里锁住「没过期的不该被删」，任何解析错位都会立刻红。
    #[test]
    fn session_gc_keeps_unexpired_sessions() {
        let (store, dir) = temp_store("gc");
        let now = crate::util::now_secs();

        store.session_put("alive", &format!("admin|{}|deadbeef", now + 3600)).unwrap();
        store.session_put("legacy", &format!("admin|{}", now + 3600)).unwrap();
        store.session_put("expired", &format!("admin|{}|cafe", now - 10)).unwrap();
        store.session_put("garbage", "not-a-session").unwrap();

        let removed = store.session_gc(now).unwrap();
        assert_eq!(removed, 2, "只该删掉 expired 和 garbage");

        assert!(store.session_get("alive").unwrap().is_some(), "未过期会话被误删了");
        assert!(store.session_get("legacy").unwrap().is_some(), "老式两段会话被误删了");
        assert!(store.session_get("expired").unwrap().is_none());
        assert!(store.session_get("garbage").unwrap().is_none());

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 改 slug 之后旧映射必须消失，否则旧地址永久 301 到这篇文章，
    /// 而且新文章想用这个 slug 会被判成「已占用」，永远拿不到。
    #[test]
    fn changing_slug_releases_the_old_one() {
        let (store, dir) = temp_store("slug");

        let mut post = sample("old-name");
        store.put_post(&post).unwrap();
        assert_eq!(store.slug_owner("old-name").unwrap().as_deref(), Some("id-old-name"));

        post.slug = "new-name".to_string();
        store.put_post(&post).unwrap();
        assert_eq!(store.slug_owner("new-name").unwrap().as_deref(), Some("id-old-name"));
        assert!(store.slug_owner("old-name").unwrap().is_none(), "旧 slug 映射没被清掉");

        // 释放出来的 slug 应该能被新文章重新占用
        let mut other = sample("old-name");
        other.id = "id-other".to_string();
        store.put_post(&other).unwrap();
        assert_eq!(store.slug_owner("old-name").unwrap().as_deref(), Some("id-other"));

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 批量导入必须是一个事务，并且同一批里不要互相覆盖：
    /// 这里验证「批量写入按顺序生效、removals 全部删干净」。
    /// slug 唯一化在 `backup::unique_within`（它才需要查库判重），
    /// 本函数只负责原子落库。
    #[test]
    fn batch_apply_is_atomic() {
        let (store, dir) = temp_store("batch");

        let mut a = sample("a");
        let mut b = sample("b");
        store.put_post(&a).unwrap();
        store.put_post(&b).unwrap();

        a.slug = "shared".to_string();
        b.slug = "shared-2".to_string();
        store.apply_posts_batch(&[], &[a.clone(), b.clone()], &[]).unwrap();

        assert_eq!(store.slug_owner("shared").unwrap().as_deref(), Some("id-a"));
        assert_eq!(store.slug_owner("shared-2").unwrap().as_deref(), Some("id-b"));
        assert_eq!(store.all_posts().unwrap().len(), 2);

        // replace 模式：removals 里有 id 的都要消失
        store
            .apply_posts_batch(&[a.id.clone(), b.id.clone()], &[], &[])
            .unwrap();
        assert!(store.all_posts().unwrap().is_empty());
        assert!(store.slug_owner("shared").unwrap().is_none());
        assert!(store.slug_owner("shared-2").unwrap().is_none());

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 浏览量落盘：累加到 `views` 字段，不碰其它字段。
    /// 以前浏览量只活在进程内存里，重启就归零、卡片恒显 0。
    #[test]
    fn add_views_accumulates_without_touching_other_fields() {
        let (store, dir) = temp_store("views");
        let mut post = sample("viewed");
        post.views = 10;
        post.content = "原始正文".to_string();
        store.put_post(&post).unwrap();

        let n = store
            .add_views(&[(post.id.clone(), 7), ("missing-id".to_string(), 3)])
            .unwrap();
        assert_eq!(n, 1, "只有真实存在的记录才计数");

        let back = store.get_post(&post.id).unwrap().unwrap();
        assert_eq!(back.views, 17);
        assert_eq!(back.content, "原始正文", "落盘浏览量不该动正文");
        assert_eq!(back.title, post.title);

        // 空批次不该开事务
        assert_eq!(store.add_views(&[]).unwrap(), 0);

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 同一批次里改名：旧 slug 映射必须被清掉，不能留下两个地址指向同一篇。
    #[test]
    fn batch_apply_drops_stale_slug_when_renaming() {
        let (store, dir) = temp_store("batch-rename");

        let mut a = sample("before");
        store.put_post(&a).unwrap();

        a.slug = "after".to_string();
        store
            .apply_posts_batch(&[], &[a.clone()], &[("before".to_string(), a.id.clone())])
            .unwrap();

        assert_eq!(store.slug_owner("after").unwrap().as_deref(), Some("id-before"));
        assert!(store.slug_owner("before").unwrap().is_none(), "旧映射没清掉");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}

