use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;

use crate::render::FastHash;

type Counts = HashMap<Box<str>, Arc<AtomicU64>, FastHash>;

/// 分片数。文章页每次命中都要 `bump` 一次，全局单个原子会让所有核
/// 抢同一条缓存行 —— `PageCache::hits` 已经因为同样的原因分过片了，
/// 这里漏了一处。分片后不同文章的计数落在不同缓存行，互不干扰。
const VIEW_SHARDS: usize = 16;

/// 浏览量去重：同一访客对同一篇文章，两小时内只记一次。
///
/// 以前每次请求都 `bump`，刷新一次涨一次，作者自己也分不清真实阅读量。
/// 去重放在一个定长槽表里（不是 HashMap）：热路径只有一次原子 `swap`，
/// 没有锁、没有分配、没有全局单调写 —— 这三样都是以前踩过的坑。
///
/// 槽位按 key 散列定位到组，组内两格。两格都被同奇偶的第三个键占掉时
/// 会「多记一次」而不是少记 —— 16384 槽下概率极低，但方向要写对，
/// 免得后面调参数的人按少的假设去放宽。
/// 键里带上时间窗编号，窗口一翻所有旧键自动失效，不需要清理线程。
const DEDUP_WINDOW_SECS: u64 = 2 * 3600;
const DEDUP_SLOTS: usize = 1 << 14;

struct ViewShard {
    counts: ArcSwap<Counts>,
    write: Mutex<()>,
    total: AtomicU64,
}

/// 进程内浏览量统计。
/// 热路径只有「一次原子装载 + 一次分片原子自增」，没有互斥量，
/// 也没有字符串分配；只有某篇文章第一次被访问时才走写路径。
pub struct ViewCounter {
    shards: Box<[ViewShard]>,
    /// 去重槽：16384 × 8B ≈ 128KB，固定占用，不随文章数增长
    dedup: Box<[AtomicU64]>,
}

impl ViewCounter {
    pub fn new() -> Self {
        let shards: Vec<ViewShard> = (0..VIEW_SHARDS)
            .map(|_| ViewShard {
                counts: ArcSwap::from_pointee(Counts::default()),
                write: Mutex::new(()),
                total: AtomicU64::new(0),
            })
            .collect();
        let dedup: Vec<AtomicU64> = (0..DEDUP_SLOTS).map(|_| AtomicU64::new(0)).collect();
        Self { shards: shards.into_boxed_slice(), dedup: dedup.into_boxed_slice() }
    }

    #[inline]
    fn shard_of(&self, id: &str) -> &ViewShard {
        // 与缓存层同一套廉价散列：id 是 20 来字节的十六进制串，只需「够散」
        let b = id.as_bytes();
        let mut x = b.len();
        if let Some(&first) = b.first() {
            x = x.wrapping_mul(31).wrapping_add(first as usize);
        }
        if let Some(&last) = b.last() {
            x = x.wrapping_mul(31).wrapping_add(last as usize);
        }
        &self.shards[x & (VIEW_SHARDS - 1)]
    }

    #[inline]
    pub fn bump(&self, id: &str) {
        let shard = self.shard_of(id);
        shard.total.fetch_add(1, Ordering::Relaxed);
        {
            let map = shard.counts.load();
            if let Some(counter) = map.get(id) {
                counter.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        // 首次访问：写路径串行化，避免并发写丢计数
        let _guard = shard.write.lock();
        {
            let map = shard.counts.load();
            if let Some(counter) = map.get(id) {
                counter.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        // 只复制本分片（1/16），首访不再 O(N) 全表克隆
        let mut next = (**shard.counts.load()).clone();
        next.insert(id.into(), Arc::new(AtomicU64::new(1)));
        shard.counts.store(Arc::new(next));
    }

    /// 记录一次浏览，但同一访客在 `DEDUP_WINDOW_SECS` 内对同一篇只记一次。
    ///
    /// 返回是否真的记账，方便测试与观测。`visitor` 是调用方算好的
    /// 64 位访客标识（IP + UA 的散列，不落盘）。
    pub fn bump_visitor(&self, id: &str, visitor: u64, now: i64) -> bool {
        let window = (now.max(0) as u64) / DEDUP_WINDOW_SECS;
        // 窗口参与散列：窗口一翻，同一访客的键就变了，旧槽位自动作废，
        // 不需要任何清理逻辑。
        let mut tag = visitor ^ window.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for b in id.as_bytes() {
            tag ^= *b as u64;
            tag = tag.wrapping_mul(0x100_0000_01b3);
        }
        tag ^= tag >> 31;
        if tag == 0 {
            // 0 是「空槽」标记，不能让真实键落到 0
            tag = 1;
        }
        let idx = (tag.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40) as usize & (DEDUP_SLOTS - 1);
        // 两路组相联：每个组两个槽，A、B 撞到同一组时各占一个，A 再回来
        // 仍能命中。只用一个槽的话，A 被 B 挤掉后再来会被**多记一次**
        // （swap 只留一个 tag，认不出「刚才那个是我」）。
        let base = idx & !1;
        let a = &self.dedup[base];
        let b = &self.dedup[base | 1];
        if a.load(Ordering::Relaxed) == tag || b.load(Ordering::Relaxed) == tag {
            return false;
        }
        // 写入自己那一格：一次 swap 同时完成「读旧值 + 写新值」，
        // 并发同键请求里只有一个拿到不同的旧值，其余都命中重复。
        let slot = if tag & 1 == 0 { a } else { b };
        if slot.swap(tag, Ordering::Relaxed) == tag {
            return false;
        }
        self.bump(id);
        true
    }

    pub fn total(&self) -> u64 {
        self.shards
            .iter()
            .map(|s| s.total.load(Ordering::Relaxed))
            .sum()
    }

    pub fn of(&self, id: &str) -> u64 {
        self.shard_of(id)
            .counts
            .load()
            .get(id)
            .map(|c| c.load(Ordering::Relaxed))
            .unwrap_or(0)
    }

    pub fn top(&self, limit: usize) -> Vec<(String, u64)> {
        let mut items: Vec<(String, u64)> = Vec::with_capacity(64);
        for shard in self.shards.iter() {
            let map = shard.counts.load();
            items.extend(
                map.iter()
                    .map(|(k, v)| (k.to_string(), v.load(Ordering::Relaxed)))
                    .filter(|(_, count)| *count > 0),
            );
        }
        items.sort_by(|a, b| b.1.cmp(&a.1));
        items.truncate(limit);
        items
    }

    /// 拍一份「id → 累计增量」的快照，供持久化用。
    pub fn snapshot(&self) -> Vec<(String, u64)> {
        let mut out = Vec::with_capacity(64);
        for shard in self.shards.iter() {
            let map = shard.counts.load();
            out.extend(
                map.iter()
                    .map(|(k, v)| (k.to_string(), v.load(Ordering::Relaxed)))
                    .filter(|(_, count)| *count > 0),
            );
        }
        out
    }

    /// 持久化成功后，把已经落盘的增量减掉。
    ///
    /// **必须用饱和减法**：计数是 `u64`，`fetch_sub` 越界不是变成 0，
    /// 而是回绕成 `u64::MAX - n`（一个 20 位数字）。页面模板只在 `== 0`
    /// 时隐藏，`top()` 的 `> 0` 过滤也拦不住 —— 回绕值是正数，
    /// 于是必然把一个天文数字显示出来。
    ///
    /// 「落盘值一定 >= 当前计数」这个前提并不成立：落盘慢于一轮 tick、
    /// 或退出路径与定时任务各扣一次，都会越界。所以这里不赌前提。
    /// CAS 只在落盘路径（5 分钟一次）跑，命中路径仍然是一次纯自增。
    pub fn settle(&self, snapshot: &[(String, u64)]) {
        for (id, n) in snapshot {
            if *n == 0 {
                continue;
            }
            let shard = self.shard_of(id);
            let map = shard.counts.load();
            if let Some(counter) = map.get(id.as_str()) {
                let _ = counter.try_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(*n))
                });
            }
        }
    }
}

impl Default for ViewCounter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::ViewCounter;

    /// 落盘扣减必须饱和。
    ///
    /// 这是上一轮引入的真 bug：`fetch_sub` 在 `u64` 上越界不会停在 0，
    /// 而是回绕成 `u64::MAX - n`。模板只在 `== 0` 时隐藏浏览量，
    /// `top()` 的 `> 0` 过滤也拦不住（回绕值是正数），
    /// 于是页面上会显示一个 20 位数字。
    #[test]
    fn settle_never_wraps_below_zero() {
        let c = ViewCounter::new();
        c.bump("a");
        c.bump("a");
        assert_eq!(c.of("a"), 2);

        // 快照比当前计数大：模拟「两轮各扣一次」或落盘慢于一轮 tick
        c.settle(&[("a".to_string(), 100)]);
        assert_eq!(c.of("a"), 0);

        // 再扣一次也不会回绕
        c.settle(&[("a".to_string(), 1)]);
        assert_eq!(c.of("a"), 0);
        assert!(c.of("a") < 1000, "回绕会把这里变成 1.8e19");
    }

    /// 正常路径：只扣掉已落盘的部分，落盘之后新增的浏览要留着。
    #[test]
    fn settle_keeps_new_bumps() {
        let c = ViewCounter::new();
        for _ in 0..3 {
            c.bump("b");
        }
        c.settle(&[("b".to_string(), 2)]);
        assert_eq!(c.of("b"), 1);
    }

    /// 同一访客两小时内重复打开只记一次；换人、换文章、换时间窗都要算。
    #[test]
    fn visitor_dedup_counts_once_per_window() {
        let c = ViewCounter::new();
        let t = 1_700_000_000i64;
        assert!(c.bump_visitor("p1", 42, t));
        assert!(!c.bump_visitor("p1", 42, t + 10));
        assert_eq!(c.of("p1"), 1);
        // 另一个访客
        assert!(c.bump_visitor("p1", 43, t + 20));
        assert_eq!(c.of("p1"), 2);
        // 同一访客看另一篇文章
        assert!(c.bump_visitor("p2", 42, t + 30));
        assert_eq!(c.of("p2"), 1);
        // 跨出两小时窗口，再算一次
        assert!(c.bump_visitor("p1", 42, t + 7200));
        assert_eq!(c.of("p1"), 3);
        // 总量与分篇之和一致：去重只影响增量，不影响已有计数
        assert_eq!(c.total(), 4);
    }

    /// 快照里出现 0 不该影响任何东西（空增量不该进 CAS）。
    #[test]
    fn settle_ignores_zero_and_unknown_ids() {
        let c = ViewCounter::new();
        c.bump("c");
        c.settle(&[("c".to_string(), 0), ("missing".to_string(), 5)]);
        assert_eq!(c.of("c"), 1);
        assert_eq!(c.of("missing"), 0);
    }
}
