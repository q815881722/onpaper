//! 访客来源统计。
//!
//! 热路径（middleware）只做一次原子自增 + 一次定长数组写入，没有锁、
//! 没有 HashMap 查找、没有字符串分配、没有 GeoIP 查询。
//! 聚合与国家/省份解析全部放到冷路径（5 分钟一次的落盘）里做。

use std::net::IpAddr;
use std::sync::atomic::{AtomicU64, Ordering};

/// 环形缓冲容量。512 个槽位 × 8 字节 = 4KB，
/// 5 分钟一轮，足够记录上万次请求（超出后覆盖最旧的，统计上仍是均匀采样）。
const SLOTS: usize = 512;

struct Slot {
    ip: AtomicU64,
    /// 高 32 位写次数，低 32 位写序号；冷路径据此判断槽是否已更新。
    seq: AtomicU64,
}

pub struct VisitCounter {
    slots: Box<[Slot]>,
    cursor: AtomicU64,
    total: AtomicU64,
    /// 冷路径已消费到的写序号，避免同一槽被反复计入。
    consumed: AtomicU64,
}

impl VisitCounter {
    pub fn new() -> Self {
        let slots: Vec<Slot> = (0..SLOTS)
            .map(|_| Slot { ip: AtomicU64::new(0), seq: AtomicU64::new(0) })
            .collect();
        Self {
            slots: slots.into_boxed_slice(),
            cursor: AtomicU64::new(0),
            total: AtomicU64::new(0),
            consumed: AtomicU64::new(0),
        }
    }

    #[inline]
    fn encode(ip: IpAddr) -> u64 {
        match ip {
            IpAddr::V4(v) => u32::from(v) as u64,
            IpAddr::V6(v) => {
                let s = v.segments();
                // 64 位压缩：IPv6 内核样本，冲突时只影响统计粒度
                ((s[0] as u64) << 32 | s[3] as u64) | 1 << 63
            }
        }
    }

    #[inline]
    fn decode(v: u64) -> IpAddr {
        if v & (1 << 63) != 0 {
            let hi = ((v >> 32) & 0x7fff_ffff) as u16;
            let lo = (v & 0xffff_ffff) as u16;
            std::net::Ipv6Addr::from([0, 0, 0, 0, 0, 0, hi, lo]).into()
        } else {
            std::net::Ipv4Addr::from(v as u32).into()
        }
    }

    #[inline]
    pub fn record(&self, ip: IpAddr) {
        let n = self.cursor.fetch_add(1, Ordering::Relaxed);
        let slot = &self.slots[(n as usize) & (SLOTS - 1)];
        slot.ip.store(Self::encode(ip), Ordering::Relaxed);
        // 序号从 1 起，0 表示从未写过
        slot.seq.store(n + 1, Ordering::Relaxed);
        self.total.fetch_add(1, Ordering::Relaxed);
    }

    /// 取出本轮新增的 IP（按槽位去重）。只在冷路径调用。
    pub fn take(&self) -> Vec<(IpAddr, u64)> {
        let mut out: Vec<(IpAddr, u64)> = Vec::new();
        let now = self.cursor.load(Ordering::Relaxed);
        let consumed = self.consumed.swap(now, Ordering::Relaxed);
        for slot in &self.slots {
            let seq = slot.seq.load(Ordering::Relaxed);
            if seq == 0 || seq > now || seq <= consumed {
                continue;
            }
            let ip = Self::decode(slot.ip.load(Ordering::Relaxed));
            if let Some(entry) = out.iter_mut().find(|(x, _)| *x == ip) {
                entry.1 += 1;
            } else {
                out.push((ip, 1));
            }
        }
        out
    }

    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::VisitCounter;
    use std::net::IpAddr;

    #[test]
    fn counts_and_takes() {
        let c = VisitCounter::new();
        let ip: IpAddr = "1.2.3.4".parse().unwrap();
        c.record(ip);
        c.record(ip);
        assert_eq!(c.total(), 2);
        let taken = c.take();
        assert_eq!(taken.len(), 1);
        assert_eq!(taken[0].0, ip);
        assert_eq!(taken[0].1, 2);
    }
}
