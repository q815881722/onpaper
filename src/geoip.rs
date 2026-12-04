//! 离线 GeoIP 查询。
//!
//! 数据表 `assets/geoip.bin` 由 ip2region 的 IPv4 源数据精简生成：只保留
//! 国家/省份（丢弃城市/ISP），合并相邻同地域段，共 ~38 万段 / 4.4MB。
//! 完全离线，不依赖任何外部 API，也不会把访客 IP 发给第三方。
//!
//! 文件格式（小端）：
//!   magic "OPG1" + u32 段数 + u32 地域数
//!   [u32 起, u32 止, u32 地域下标] × N   （按起点有序）
//!   [u16 长度 + UTF-8 字节] × M

use std::sync::OnceLock;

static DATA: OnceLock<GeoIp> = OnceLock::new();

struct GeoIp {
    /// 每隔 256 段记一个起点，先二分定位到块再线性扫，减少比较次数。
    index: Vec<u32>,
    /// 扁平段数组：每 3 个 u32 一组（start, end, region_id）。
    segs: Vec<u32>,
    regions: Vec<String>,
}

impl GeoIp {
    fn parse() -> Option<Self> {
        const BIN: &[u8] = include_bytes!("../assets/geoip.bin");
        if BIN.len() < 12 || &BIN[..4] != b"OPG1" {
            return None;
        }
        let n = u32::from_le_bytes(BIN[4..8].try_into().ok()?) as usize;
        let m = u32::from_le_bytes(BIN[8..12].try_into().ok()?) as usize;
        let seg_end = 12 + n * 12;
        if seg_end > BIN.len() {
            return None;
        }
        let mut segs = Vec::with_capacity(n * 3);
        for chunk in BIN[12..seg_end].chunks_exact(12) {
            segs.push(u32::from_le_bytes(chunk[0..4].try_into().ok()?));
            segs.push(u32::from_le_bytes(chunk[4..8].try_into().ok()?));
            segs.push(u32::from_le_bytes(chunk[8..12].try_into().ok()?));
        }
        let mut regions = Vec::with_capacity(m);
        let mut pos = seg_end;
        for _ in 0..m {
            if pos + 2 > BIN.len() {
                return None;
            }
            let len = u16::from_le_bytes(BIN[pos..pos + 2].try_into().ok()?) as usize;
            pos += 2;
            if pos + len > BIN.len() {
                return None;
            }
            regions.push(String::from_utf8_lossy(&BIN[pos..pos + len]).into_owned());
            pos += len;
        }
        let mut index = Vec::new();
        for i in (0..n).step_by(256) {
            index.push(segs[i * 3]);
        }
        Some(Self { index, segs, regions })
    }

    #[inline]
    fn lookup(&self, ip: std::net::IpAddr) -> Option<&str> {
        let v4 = match ip {
            std::net::IpAddr::V4(v) => u32::from(v),
            std::net::IpAddr::V6(v) => v.to_ipv4()?.into(),
        };
        // 先定位到 256 段一块，再块内线性扫描。
        let block = match self.index.binary_search(&v4) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let start = block * 256;
        let end = ((start + 256) * 3).min(self.segs.len());
        for i in start.. end / 3 {
            let base = i * 3;
            if v4 < self.segs[base] {
                break;
            }
            if v4 <= self.segs[base + 1] {
                let id = self.segs[base + 2] as usize;
                return self.regions.get(id).map(|s| s.as_str());
            }
        }
        None
    }
}

/// 查 IP 归属地。未知/私网返回 "本地/内网"，查不到返回 "未知"。
pub fn region(ip: std::net::IpAddr) -> &'static str {
    use std::net::IpAddr;
    let ip = match ip {
        IpAddr::V4(v) => {
            if v.is_private() || v.is_loopback() || v.is_link_local() || v.is_unspecified() {
                return "本地/内网";
            }
            IpAddr::V4(v)
        }
        IpAddr::V6(v) => {
            if v.is_loopback() || v.is_unspecified() {
                return "本地/内网";
            }
            IpAddr::V6(v)
        }
    };
    let db = DATA.get_or_init(|| GeoIp::parse().expect("内置 GeoIP 数据损坏"));
    db.lookup(ip).unwrap_or("未知")
}

#[cfg(test)]
mod tests {
    use super::region;
    use std::net::IpAddr;

    #[test]
    fn known_regions() {
        let cn: IpAddr = "1.0.1.0".parse().unwrap();
        assert_eq!(region(cn), "中国·福建省");
        let au: IpAddr = "1.0.0.1".parse().unwrap();
        assert_eq!(region(au), "Australia");
        let local: IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(region(local), "本地/内网");
    }
}
