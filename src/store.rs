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
/// 评论按 id 存，值里带 post_id。
const COMMENTS: TableDefinition<&str, &[u8]> = TableDefinition::new("comments");
/// 评论的 post_id 二级索引：key = `{post_id}\u{1f}{created_at:020}\u{1f}{id}`，值 = created_at。
///
/// 没有它的时候，前台 `/api/comments/{post_id}` 每次请求都要把整张评论表
/// 反序列化一遍再按 post_id 过滤：评论攒到几千条，一个合法 post_id 反复刷
/// 就能把 2 核机器打死（P1 读放大）。有了前缀索引，读一篇文章的评论只碰
/// 这篇文章的那几行，且天然按时间升序。
const COMMENT_INDEX: TableDefinition<&str, u64> = TableDefinition::new("comment_index");
/// 索引回填标记：老库只有 COMMENTS 主表。
const META_COMMENT_INDEX: &str = "comment_index_v1";
/// 友链按 id 存。
const LINKS: TableDefinition<&str, &[u8]> = TableDefinition::new("links");
/// 文章置顶标记：与 Post 分开存，老备份/导入包不会因缺字段而解析失败。
const PINNED: TableDefinition<&str, u64> = TableDefinition::new("pinned");

/// redb 封装：写入走这里，读取几乎全在内存索引里完成。
/// 评论索引键。分隔符用 0x1f（不可能出现在 UUID 里），时间戳补零到 20 位，
/// 这样字符串序就是时间序，前缀范围扫描出来天然按时间升序。
fn comment_index_key(post_id: &str, created_at: i64, id: &str) -> String {
    format!("{post_id}\u{1f}{:020}\u{1f}{id}", created_at.max(0))
}

/// 前缀范围的起点。上界不靠猜字符（0x1f 比数字还小，`p1` 的区间会把
/// `p10` 也框进来），改成扫到前缀不匹配就停。
fn comment_index_prefix(post_id: &str) -> String {
    format!("{post_id}\u{1f}")
}

/// 一页评论（正序）。`has_more` 表示还有更早的，可以继续翻。
pub struct CommentPage {
    pub comments: Vec<Comment>,
    pub has_more: bool,
}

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
            txn.open_table(COMMENT_INDEX)?;
            txn.open_table(LINKS)?;
            txn.open_table(PINNED)?;
        }
        txn.commit()?;

        // 一次性回填评论二级索引。老库只有主表，升级后第一次启动补一遍；
        // 之后靠 META 标记跳过，不会每次都扫。
        let txn = db.begin_write()?;
        let backfilled = {
            let mut meta = txn.open_table(META)?;
            let need = meta.get(META_COMMENT_INDEX)?.is_none();
            let mut n = 0usize;
            if need {
                let mut index = txn.open_table(COMMENT_INDEX)?;
                let comments = txn.open_table(COMMENTS)?;
                for item in comments.iter()? {
                    let (_, value) = item?;
                    if let Ok(c) = serde_json::from_slice::<Comment>(value.value()) {
                        let key = comment_index_key(&c.post_id, c.created_at, &c.id);
                        index.insert(key.as_str(), c.created_at.max(0) as u64)?;
                        n += 1;
                    }
                }
                meta.insert(META_COMMENT_INDEX, b"1".as_slice())?;
            }
            n
        };
        txn.commit()?;
        if backfilled > 0 {
            tracing::info!("评论索引已回填 {backfilled} 条");
        }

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

    /// 当前置顶的文章 id。
    pub fn pinned_ids(&self) -> Result<std::collections::HashSet<String>> {
        let txn = self.db.begin_read()?;
        let table = txn.open_table(PINNED)?;
        let mut out = std::collections::HashSet::new();
        for item in table.iter()? {
            let (key, value) = item?;
            if value.value() != 0 {
                out.insert(key.value().to_string());
            }
        }
        Ok(out)
    }

    /// 设置或取消置顶。取消时直接删键，避免表里堆一堆 0。
    pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<()> {
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(PINNED)?;
            if pinned {
                table.insert(id, 1)?;
            } else {
                table.remove(id)?;
            }
        }
        txn.commit()?;
        Ok(())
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
        let key = comment_index_key(&comment.post_id, comment.created_at, &comment.id);
        let txn = self.db.begin_write()?;
        {
            let mut table = txn.open_table(COMMENTS)?;
            table.insert(comment.id.as_str(), bytes.as_slice())?;
            let mut index = txn.open_table(COMMENT_INDEX)?;
            index.insert(key.as_str(), comment.created_at.max(0) as u64)?;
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

    /// 一篇文章的评论，按时间升序。走 post_id 前缀索引，只反序列化这篇文章的几行；
    /// 命中路径（每篇文章页都会拉一次）不再是「全表扫 + 全量反序列化」。
    /// 读一篇文章的一页评论，返回 **正序**（旧 → 新），供前台直接渲染。
    ///
    /// - `before = None`：最新的一页；
    /// - `before = Some((id, ts))`：严格早于这条评论的一页（游标分页）。
    /// - `approved_only`：只算已审核；分页时按「已审核的条数」计，不能先取
    ///   300 条再过滤，否则待审核的会占掉名额、页面莫名其妙变短。
    ///
    /// 键是 `{post_id}\x1f{ts:020}\x1f{id}`，天然按时间排好，所以直接从
    /// 高位倒着取 `limit` 条就够了 —— 以前是把这篇的**全部**评论都反序列化
    /// 出来再 `skip(len-300)`，单篇攒到几千条时每个请求都在做几千次 JSON 解析。
    pub fn comments_page(
        &self,
        post_id: &str,
        before: Option<(&str, i64)>,
        limit: usize,
        approved_only: bool,
    ) -> Result<CommentPage> {
        let start = comment_index_prefix(post_id);
        // 上界：`\u{7f}` 比任何数字都大，又不会跨到下一篇（分隔符 0x1f 在后面）。
        let end = match before {
            Some((id, ts)) => comment_index_key(post_id, ts, id), // 区间是左闭右开
            None => format!("{start}\u{7f}"),
        };
        let txn = self.db.begin_read()?;
        let index = txn.open_table(COMMENT_INDEX)?;
        let comments = txn.open_table(COMMENTS)?;
        let mut out: Vec<Comment> = Vec::with_capacity(limit.min(64));
        let mut has_more = false;
        for item in index.range(start.as_str()..end.as_str())?.rev() {
            let (key, _) = item?;
            let full = key.value();
            if !full.starts_with(start.as_str()) {
                break;
            }
            let id = match full.rsplit('\u{1f}').next() {
                Some(id) if !id.is_empty() => id,
                _ => continue,
            };
            if let Some(raw) = comments.get(id)? {
                if let Ok(c) = serde_json::from_slice::<Comment>(raw.value()) {
                    if approved_only && !c.is_approved() {
                        continue;
                    }
                    if out.len() == limit {
                        has_more = true;
                        break;
                    }
                    out.push(c);
                }
            }
        }
        out.reverse();
        Ok(CommentPage { comments: out, has_more })
    }

    pub fn delete_comment(&self, id: &str) -> Result<bool> {
        let txn = self.db.begin_write()?;
        let removed = {
            let mut table = txn.open_table(COMMENTS)?;
            // 先读出来拿到 post_id/created_at，才能把索引里的那一行也删掉，
            // 否则索引会一直指着一个不存在的评论。
            let existing = table.get(id)?.map(|g| serde_json::from_slice::<Comment>(g.value()).ok());
            let existed = table.remove(id)?.is_some();
            if let Some(Some(c)) = existing {
                let mut index = txn.open_table(COMMENT_INDEX)?;
                index.remove(comment_index_key(&c.post_id, c.created_at, &c.id).as_str())?;
            }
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


}

/// 从磁盘重建内存索引
pub fn load_site(store: &Store) -> Result<SiteData> {
    let settings = store.settings()?.unwrap_or_default();
    let mut all = store.all_posts()?;

    // 置顶优先，组内仍按发布时间倒序。置顶标记单独存表，不影响备份格式。
    let pinned = store.pinned_ids()?;
    all.sort_by(|a, b| {
        pinned.contains(&b.id).cmp(&pinned.contains(&a.id))
            .then_with(|| b.sort_ts().cmp(&a.sort_ts()))
            .then_with(|| b.created_at.cmp(&a.created_at))
    });

    let now = crate::util::now_secs();
    let mut posts = Vec::new();
    let mut pages = Vec::new();
    let mut drafts = Vec::new();
    let mut scheduled = Vec::new();
    let mut by_slug = HashMap::with_capacity(all.len());
    let mut by_id = HashMap::with_capacity(all.len());

    // 正文只留一份：索引里只记「在哪个 Vec 的第几个」。
    for post in all {
        let slug = post.slug.clone();
        let id = post.id.clone();
        let (area, index) = if !post.is_published() {
            let i = drafts.len() as u32;
            drafts.push(post);
            (crate::model::AREA_DRAFT, i)
        } else if !post.is_live(now) {
            // 已发布但发布时间还没到：先放待发区，到点由后台任务重建索引
            let i = scheduled.len() as u32;
            scheduled.push(post);
            (crate::model::AREA_SCHEDULED, i)
        } else if post.is_page() {
            let i = pages.len() as u32;
            pages.push(post);
            (crate::model::AREA_PAGE, i)
        } else {
            let i = posts.len() as u32;
            posts.push(post);
            (crate::model::AREA_POST, i)
        };
        by_slug.insert(slug, crate::model::Slot { area, index });
        by_id.insert(id, crate::model::Slot { area, index });
    }

    let mut counts: HashMap<String, u64> = HashMap::new();
    // 标签 → posts 里的下标（升序，与 `posts` 的展示顺序一致）。
    //
    // `/api/v1/posts?tag=` 以前每请求对每篇文章的每个标签现场 `to_lowercase()`
    // 分配一个 String，500 篇 × 3 个标签就是每请求 1500 次分配；紧接着还要
    // `filtered.clone().count()` 把全表再扫一遍算 total。改成建索引时算好，
    // 过滤变成一次哈希查表，total 直接是列表长度，翻页只碰那一页。
    let mut tag_index: HashMap<String, Vec<u32>> = HashMap::new();
    for (i, post) in posts.iter().enumerate() {
        for tag in &post.tags {
            let key = tag.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            *counts.entry(tag.clone()).or_insert(0) += 1;
            let list = tag_index.entry(key).or_default();
            // 同一篇里重复写同一个标签时不要放进两个下标
            if list.last() != Some(&(i as u32)) {
                list.push(i as u32);
            }
        }
    }
    let mut tags: Vec<TagRef> = counts
        .into_iter()
        .map(|(name, count)| TagRef { slug: crate::markdown::slugify(&name), name, count })
        .collect();
    tags.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

    // 检索索引与正文统计都在这里一次算好：
    // 搜索不再重复解析 Markdown，卡片渲染也不必每张重剥纯文本。
    let mut search = Vec::with_capacity(posts.len() + pages.len());
    let mut metrics = HashMap::with_capacity(posts.len() + pages.len());
    for post in posts.iter().chain(pages.iter()) {
        let doc = SearchDoc::new(post);
        metrics.insert(
            post.id.clone(),
            crate::model::Metrics {
                minutes: crate::markdown::reading_minutes(&doc.plain),
                chars: crate::markdown::char_count(&doc.plain),
            },
        );
        search.push(doc);
    }

    // 最近一篇定时文章的到期时间：后台任务靠它决定何时重建索引。
    let next_due = scheduled.iter().map(|p| p.published_at).min().unwrap_or(0);

    Ok(SiteData {
        settings,
        posts,
        pages,
        drafts,
        scheduled,
        by_slug,
        by_id,
        metrics,
        tags,
        tag_index,
        search,
        versions: now as u64,
        next_due,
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
    #[test]
    fn future_dated_posts_stay_out_of_the_live_index() {
        let (store, dir) = temp_store("schedule");

        let now = crate::util::now_secs();
        let mut live = sample("live");
        live.published_at = now - 10;
        store.put_post(&live).unwrap();

        let mut later = sample("later");
        later.published_at = now + 3600;
        store.put_post(&later).unwrap();

        let data = load_site(&store).unwrap();
        assert_eq!(data.posts.len(), 1, "定时文章还不能出现在前台列表");
        assert_eq!(data.posts[0].slug, "live");
        assert_eq!(data.scheduled.len(), 1);
        assert_eq!(data.next_due, now + 3600);
        assert!(!data.due(now));
        assert!(data.due(now + 3600));
        // 索引里查得到（作者还要能编辑），但前台的两个 live_* 访问器都不认它
        assert!(data.post_by_slug("later").is_some());
        assert!(data.live_post_by_slug("later").is_none());
        assert!(data.live_post_by_slug("live").is_some());

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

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

    /// 评论按 post_id 建了二级索引：读一篇文章的评论只能碰这篇文章的行，
    /// 且顺序天然按时间升序；删除要同时清索引，前缀不能串到 p10 去。
    #[test]
    fn comments_are_indexed_per_post() {
        let (store, dir) = temp_store("comments-index");
        let mk = |id: &str, post: &str, ts: i64| crate::model::Comment {
            id: id.to_string(),
            post_id: post.to_string(),
            author: "游客".to_string(),
            website: String::new(),
            content: format!("{id} 的评论"),
            created_at: ts,
            status: "approved".to_string(),
            ip_masked: String::new(),
        };
        store.put_comment(&mk("c1", "p1", 300)).unwrap();
        store.put_comment(&mk("c2", "p1", 100)).unwrap();
        store.put_comment(&mk("c3", "p2", 200)).unwrap();
        // p1 是 p10 的字符串前缀，靠 0x1f 分隔符区分，不能串台
        store.put_comment(&mk("c4", "p10", 400)).unwrap();

        let p1: Vec<String> = store
            .comments_page("p1", None, usize::MAX, false)
            .unwrap()
            .comments
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(p1, vec!["c2".to_string(), "c1".to_string()], "应按时间升序且只含本篇");
        assert_eq!(store.comments_page("p10", None, usize::MAX, false).unwrap().comments.len(), 1);
        assert_eq!(store.comments_page("p2", None, usize::MAX, false).unwrap().comments.len(), 1);

        assert!(store.delete_comment("c1").unwrap());
        assert_eq!(store.comments_page("p1", None, usize::MAX, false).unwrap().comments.len(), 1);
        // 主表和索引都不能残留
        assert!(store.get_comment("c1").unwrap().is_none());
        assert!(store.all_comments().unwrap().len() == 3);

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 分页：第一页是**最新**的 N 条且正序，游标从本页最早那条继续往前翻，
    /// 待审核的不占名额，最后一页 `has_more = false`。
    #[test]
    fn comments_page_returns_the_newest_slice_and_pages_backwards() {
        let (store, dir) = temp_store("comments-page");
        let mk = |id: &str, ts: i64, status: &str| crate::model::Comment {
            id: id.to_string(),
            post_id: "p1".to_string(),
            author: "游客".to_string(),
            website: String::new(),
            content: format!("评论 {id}"),
            created_at: ts,
            status: status.to_string(),
            ip_masked: String::new(),
        };
        for i in 0..305i64 {
            store.put_comment(&mk(&format!("c{i}"), i, "approved")).unwrap();
        }
        // 待审核的一条夹在最新处：名单里不该出现，也不能占掉 300 的名额
        store.put_comment(&mk("pend", 999, "pending")).unwrap();

        let first = store.comments_page("p1", None, 300, true).unwrap();
        assert_eq!(first.comments.len(), 300, "热门文章要给最新的 300 条");
        assert!(first.has_more, "还有 5 条更早的，要能继续翻");
        assert_eq!(first.comments.first().map(|c| c.created_at), Some(5));
        assert_eq!(first.comments.last().map(|c| c.created_at), Some(304));
        assert!(
            first.comments.windows(2).all(|w| w[0].created_at <= w[1].created_at),
            "必须保持正序，前端依赖这个顺序追加 DOM"
        );
        assert!(!first.comments.iter().any(|c| c.id == "pend"));

        let oldest = first.comments.first().unwrap();
        let second = store
            .comments_page("p1", Some((&oldest.id, oldest.created_at)), 300, true)
            .unwrap();
        assert_eq!(second.comments.len(), 5);
        assert!(!second.has_more);
        assert_eq!(second.comments.first().map(|c| c.created_at), Some(0));
        assert_eq!(second.comments.last().map(|c| c.created_at), Some(4));

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// 升级路径：老库只有 COMMENTS 主表，第一次用新版本启动要自动回填索引，
    /// 否则站上已经存在的评论会凭空消失（列表读不到）。
    #[test]
    fn comment_index_backfills_an_old_database() {
        let dir = std::env::temp_dir().join(format!(
            "onpaper-test-comments-backfill-{}-{}",
            std::process::id(),
            crate::util::now_millis()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let comment = crate::model::Comment {
            id: "c1".to_string(),
            post_id: "p1".to_string(),
            author: "游客".to_string(),
            website: String::new(),
            content: "老库里的评论".to_string(),
            created_at: 100,
            status: "approved".to_string(),
            ip_masked: String::new(),
        };
        {
            let store = Store::open(&dir).expect("打开临时数据库失败");
            // 手工退回「老格式」：主表有数据、索引为空、没有回填标记
            let bytes = serde_json::to_vec(&comment).unwrap();
            let txn = store.db.begin_write().unwrap();
            {
                let mut comments = txn.open_table(COMMENTS).unwrap();
                comments.insert("c1", bytes.as_slice()).unwrap();
                let mut index = txn.open_table(COMMENT_INDEX).unwrap();
                index.remove(comment_index_key("p1", 100, "c1").as_str()).unwrap();
                let mut meta = txn.open_table(META).unwrap();
                meta.remove(META_COMMENT_INDEX).unwrap();
            }
            txn.commit().unwrap();
            assert!(store.comments_page("p1", None, usize::MAX, false).unwrap().comments.is_empty(), "还没回填不该查到");
            drop(store);
        }
        // 再次打开：Store::open 应该把索引补齐
        let store = Store::open(&dir).expect("重新打开数据库失败");
        let got = store.comments_page("p1", None, usize::MAX, false).unwrap().comments;
        assert_eq!(got.len(), 1, "老评论没有回填进索引");
        assert_eq!(got[0].id, "c1");

        drop(store);
        let _ = std::fs::remove_dir_all(dir);
    }
}

