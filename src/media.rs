//! 媒体文件：类型嗅探、图片尺寸探测、上传索引与 markdown 增强。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaMeta {
    /// 相对 uploads 的路径，例如 `20261201/ab12cd34.png`
    pub path: String,
    pub size: u64,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub created: i64,
}

impl MediaMeta {
    pub fn url(&self) -> String {
        format!("/uploads/{}", self.path)
    }

    pub fn is_image(&self) -> bool {
        self.mime.starts_with("image/")
    }

    pub fn is_video(&self) -> bool {
        self.mime.starts_with("video/")
    }
}

/// 上传索引：启动时扫描 uploads 目录，运行期随上传/删除增量更新
pub struct MediaIndex {
    dir: PathBuf,
    map: RwLock<HashMap<String, MediaMeta>>,
}

impl MediaIndex {
    pub fn load(data_dir: &Path) -> Self {
        let dir = data_dir.join("uploads");
        let mut map = HashMap::new();
        scan(&dir, &dir, &mut map);
        Self { dir, map: RwLock::new(map) }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn insert(&self, meta: MediaMeta) {
        if let Ok(mut map) = self.map.write() {
            map.insert(meta.path.clone(), meta);
        }
    }

    pub fn remove(&self, path: &str) -> bool {
        if let Ok(mut map) = self.map.write() {
            map.remove(path);
            true
        } else {
            false
        }
    }

    pub fn get(&self, path: &str) -> Option<MediaMeta> {
        self.map.read().ok()?.get(path).cloned()
    }

    pub fn list(&self) -> Vec<MediaMeta> {
        let map = match self.map.read() {
            Ok(m) => m,
            Err(p) => p.into_inner(),
        };
        let mut items: Vec<MediaMeta> = map.values().cloned().collect();
        items.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| b.path.cmp(&a.path)));
        items
    }

    pub fn stats(&self) -> (usize, u64, usize, u64) {
        let map = match self.map.read() {
            Ok(m) => m,
            Err(p) => p.into_inner(),
        };
        let total = map.len();
        let bytes: u64 = map.values().map(|m| m.size).sum();
        let images = map.values().filter(|m| m.is_image()).count();
        let image_bytes: u64 = map.values().filter(|m| m.is_image()).map(|m| m.size).sum();
        (total, bytes, images, image_bytes)
    }
}

fn scan(root: &Path, dir: &Path, out: &mut HashMap<String, MediaMeta>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            scan(root, &path, out);
            continue;
        }
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') {
            continue;
        }
        let rel = match path.strip_prefix(root) {
            Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
            Err(_) => continue,
        };
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let created = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let mime = mime_guess::from_path(&path).first_or_octet_stream().to_string();
        let (width, height) = if mime.starts_with("image/") {
            std::fs::read(&path)
                .ok()
                .and_then(|bytes| probe_image(&bytes))
                .unwrap_or((0, 0))
        } else {
            (0, 0)
        };
        out.insert(
            rel.clone(),
            MediaMeta { path: rel, size, mime, width, height, created },
        );
    }
}

/* --------------------------- 类型嗅探 --------------------------- */

/// 从文件头判断真实类型，忽略客户端给的扩展名
pub fn sniff(bytes: &[u8]) -> Option<(&'static str, &'static str)> {
    if bytes.len() < 4 {
        return None;
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(("jpg", "image/jpeg"));
    }
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return Some(("png", "image/png"));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(("gif", "image/gif"));
    }
    if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(("webp", "image/webp"));
    }
    if bytes.len() > 12 && &bytes[4..8] == b"ftyp" {
        let brand = &bytes[8..12];
        if brand == b"avif" || brand == b"avis" {
            return Some(("avif", "image/avif"));
        }
        if brand == b"heic" || brand == b"heix" || brand == b"mif1" {
            return Some(("heic", "image/heic"));
        }
        return Some(("mp4", "video/mp4"));
    }
    if bytes.starts_with(b"%PDF") {
        return Some(("pdf", "application/pdf"));
    }
    if bytes.starts_with(b"PK\x03\x04") {
        return Some(("zip", "application/zip"));
    }
    if bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        return Some(("webm", "video/webm"));
    }
    if bytes.starts_with(b"OggS") {
        return Some(("ogg", "audio/ogg"));
    }
    if bytes.starts_with(b"ID3") || bytes.starts_with(&[0xFF, 0xFB]) {
        return Some(("mp3", "audio/mpeg"));
    }
    // SVG：以文本形式出现，可能是 XML 声明
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(1024)]).to_lowercase();
    let trimmed = text.trim_start();
    if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && text.contains("<svg")) {
        return Some(("svg", "image/svg+xml"));
    }
    None
}

/* ------------------------- 图片尺寸探测 ------------------------- */

/// 读取常见图片格式的宽高，避免页面加载时布局抖动
pub fn probe_image(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 {
        return None;
    }
    // PNG
    if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Some((w, h));
    }
    // GIF
    if bytes.starts_with(b"GIF8") {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return Some((w, h));
    }
    // JPEG：扫描 SOFn 段
    if bytes.starts_with(&[0xFF, 0xD8]) {
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = bytes[i + 1];
            if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) {
                i += 2;
                continue;
            }
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if len < 2 {
                return None;
            }
            let is_sof = (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC;
            if is_sof {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
                return Some((w, h));
            }
            i += 2 + len;
        }
        return None;
    }
    // WebP
    if bytes.len() > 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let kind = &bytes[12..16];
        if kind == b"VP8X" {
            let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
            let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
            return Some((w, h));
        }
        if kind == b"VP8 " {
            let w = u16::from_le_bytes([bytes[26], bytes[27]]) as u32 & 0x3FFF;
            let h = u16::from_le_bytes([bytes[28], bytes[29]]) as u32 & 0x3FFF;
            return Some((w, h));
        }
        if kind == b"VP8L" {
            let b = &bytes[21..25];
            let bits = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            return Some((w, h));
        }
    }
    None
}

/* ------------------------ markdown 增强 ------------------------ */

/// 给正文里的图片补上尺寸、懒加载；把指向视频的图片语法换成播放器
/// 取正文里第一张图的 src，用来生成 og:image / 结构化数据。
/// 没有图就返回 None，分享卡片退化成纯文字卡片。
pub fn first_image(html: &str) -> Option<String> {
    let pos = html.find("<img")?;
    let tag = &html[pos..];
    let end = tag.find('>')?;
    let src = attr_value(&tag[..end], "src")?;
    if src.trim().is_empty() {
        None
    } else {
        Some(src)
    }
}

pub fn enhance(html: &str, index: &MediaIndex) -> String {
    if !html.contains("<img") {
        return html.to_string();
    }
    let mut out = String::with_capacity(html.len() + 256);
    let mut rest = html;
    let mut first_image = true;

    while let Some(pos) = rest.find("<img") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        let end = match after.find('>') {
            Some(e) => e + 1,
            None => {
                out.push_str(after);
                return out;
            }
        };
        let tag = &after[..end];
        let src = attr_value(tag, "src").unwrap_or_default();
        let alt = attr_value(tag, "alt").unwrap_or_default();

        if is_video_src(&src) {
            let mut video = String::from("<video class=\"md-video\" controls preload=\"metadata\" playsinline");
            video.push_str(&format!(" src=\"{}\"", escape(&src)));
            if !alt.is_empty() {
                video.push_str(&format!(" aria-label=\"{}\"", escape(&alt)));
            }
            video.push_str("></video>");
            out.push_str(&video);
            rest = &after[end..];
            continue;
        }

        let rel = src.trim_start_matches("/uploads/");
        let meta = index.get(rel);

        let mut rebuilt = String::with_capacity(tag.len() + 128);
        rebuilt.push_str("<img");
        if !src.is_empty() {
            rebuilt.push_str(&format!(" src=\"{}\"", escape(&src)));
            // 外链图床普遍开了防盗链：带 Referer 就 403（实测 r2.lovelyy.eu.org
            // 带任意 Referer 都返回 403，不带才 200）。对方站点靠 no-referrer 绕过，
            // 我们这里也在渲染层补上，否则导入的文章全是裂图。
            if src.starts_with("http://") || src.starts_with("https://") {
                rebuilt.push_str(" referrerpolicy=\"no-referrer\"");
            }
        }
        if !alt.is_empty() && !tag.contains(" alt=") {
            rebuilt.push_str(&format!(" alt=\"{}\"", escape(&alt)));
        }
        if let Some(meta) = &meta {
            if meta.width > 0 && meta.height > 0 && !tag.contains(" width=") {
                rebuilt.push_str(&format!(" width=\"{}\" height=\"{}\"", meta.width, meta.height));
            }
            // srcset：上传时顺手生成了一张 960px 窄图，小屏不用下整张大图。
            // 手机端图片体积是首屏最大的开销，比任何后端优化都值。
            if meta.width >= SRCSET_MIN_WIDTH && !tag.contains(" srcset=") {
                if let Some(v) = variant_rel(rel, SRCSET_WIDTH).and_then(|key| index.get(&key)) {
                    rebuilt.push_str(&format!(
                        " srcset=\"/uploads/{} {}w, {} {}w\" sizes=\"(max-width: 820px) 100vw, 760px\"",
                        escape(&v.path),
                        SRCSET_WIDTH,
                        escape(&src),
                        meta.width
                    ));
                }
            }
        }
        let lazy = !first_image;
        if lazy {
            rebuilt.push_str(" loading=\"lazy\"");
        } else {
            rebuilt.push_str(" loading=\"eager\" fetchpriority=\"high\"");
        }
        if !tag.contains(" decoding=") {
            rebuilt.push_str(" decoding=\"async\"");
        }
        rebuilt.push_str(" class=\"md-img\" />");
        out.push_str(&rebuilt);
        first_image = false;
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn is_video_src(src: &str) -> bool {
    let lower = src.to_ascii_lowercase();
    [".mp4", ".webm", ".mov", ".m4v", ".ogv"]
        .iter()
        .any(|ext| lower.contains(ext))
}

fn attr_value(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=");
    let pos = tag.find(&needle)?;
    let after = &tag[pos + needle.len()..];
    let quote = after.chars().next()?;
    if quote == '"' || quote == '\'' {
        let body = &after[1..];
        let end = body.find(quote)?;
        Some(body[..end].to_string())
    } else {
        let end = after.find(|c: char| c.is_whitespace() || c == '>').unwrap_or(after.len());
        Some(after[..end].to_string())
    }
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// 只保留安全的相对路径片段，杜绝目录穿越与绝对路径
pub fn safe_rel_path(path: &str) -> Option<String> {
    if path.is_empty() || path.len() > 512 {
        return None;
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return None;
        }
        if part.starts_with('.') {
            return None;
        }
        if !part
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return None;
        }
        parts.push(part);
    }
    Some(parts.join("/"))
}

/* --------------------------- 上传时压缩 --------------------------- */

/// 上传后重新编码的结果。
pub struct Optimized {
    pub bytes: Vec<u8>,
    pub ext: &'static str,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// 大图上限：超过这个边长就降采样。手机直出 4000px 以上的图放在正文里
/// 除了拖慢首屏没有任何意义；2560 已经足够 2x 屏全宽显示。
pub const MAX_SIDE: u32 = 2560;
/// 只有主图够宽才生成 srcset 小图，免得为了 800px 的图多存一份。
pub const SRCSET_MIN_WIDTH: u32 = 1280;
pub const SRCSET_WIDTH: u32 = 960;

fn encode_webp(img: &image::DynamicImage) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut buf)
        .encode(img.as_bytes(), img.width(), img.height(), img.color().into())
        .ok()?;
    Some(buf)
}

fn encode_jpeg(img: &image::DynamicImage, quality: u8) -> Option<Vec<u8>> {
    let rgb = img.to_rgb8();
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality)
        .encode_image(&rgb)
        .ok()?;
    Some(buf)
}

/// 压缩原图：PNG 走无损 WebP（截图类通常能小 40~70%），
/// JPEG 降采样后按质量 82 重新编码。只有真的省下 5% 以上才替换，
/// 否则保留原文件——转码应该是优化，不能变成「越压越大」。
/// 解码失败返回 None，上传照原样成功。
pub fn optimize(bytes: &[u8], ext: &str) -> Option<(Optimized, image::DynamicImage)> {
    use image::GenericImageView;
    if bytes.len() < 60 * 1024 {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let img = if w.max(h) > MAX_SIDE {
        let scale = MAX_SIDE as f32 / w.max(h) as f32;
        img.resize(
            ((w as f32 * scale) as u32).max(1),
            ((h as f32 * scale) as u32).max(1),
            image::imageops::FilterType::Lanczos3,
        )
    } else {
        img
    };
    let (nw, nh) = img.dimensions();
    let (data, new_ext, mime) = match ext {
        "png" => (encode_webp(&img)?, "webp", "image/webp"),
        "jpg" | "jpeg" => (encode_jpeg(&img, 82)?, "jpg", "image/jpeg"),
        _ => return None,
    };
    // 没有省下 5% 就当没发生
    if data.len() + data.len() / 20 >= bytes.len() {
        return None;
    }
    Some((
        Optimized { bytes: data, ext: new_ext, mime, width: nw, height: nh },
        img,
    ))
}

/// 为 srcset 生成一张窄图（默认 960px 宽），格式与主图保持一致。
pub fn shrink(img: &image::DynamicImage, ext: &'static str, width: u32) -> Option<Optimized> {
    use image::GenericImageView;
    let (w, h) = img.dimensions();
    if w <= width + 160 {
        return None;
    }
    let nh = ((h as u64 * width as u64 / w as u64) as u32).max(1);
    let small = img.resize_exact(width, nh, image::imageops::FilterType::Lanczos3);
    let (bytes, mime) = match ext {
        "webp" => (encode_webp(&small)?, "image/webp"),
        _ => (encode_jpeg(&small, 80)?, "image/jpeg"),
    };
    Some(Optimized { bytes, ext, mime, width, height: nh })
}

/// 变体命名约定：`20261205/ab12.jpg` → `20261205/ab12-w960.jpg`。
/// 渲染层只靠这个约定查索引，不需要额外存一份关联表。
pub fn variant_rel(rel: &str, width: u32) -> Option<String> {
    let (stem, ext) = rel.rsplit_once('.')?;
    if stem.is_empty() || ext.is_empty() {
        return None;
    }
    Some(format!("{stem}-w{width}.{ext}"))
}

/// 这个路径是不是派生出来的 srcset 窄图（`xxx-w960.jpg`）。
/// 媒体库里不该把它当成用户上传的独立文件展示。
/// 带 `w` 前缀是刻意的：只靠「末尾是数字」会误伤 `holiday-2026.jpg` 这种真实文件名。
pub fn is_variant(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    let Some((stem, _ext)) = name.rsplit_once('.') else { return false };
    let Some((_, tail)) = stem.rsplit_once('-') else { return false };
    match tail.strip_prefix('w') {
        Some(n) => !n.is_empty() && n.len() <= 4 && n.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn external_images_get_no_referrer() {
        let idx = MediaIndex::load(std::path::Path::new("/op-no-such-dir-media"));
        let html = r#"<p><img src="https://r2.example.com/a.png" alt="外部"></p><img src="/uploads/local.png" alt="本地">"#;
        let out = enhance(html, &idx);
        assert_eq!(out.matches("referrerpolicy=\"no-referrer\"").count(), 1,
            "只有外链图需要 no-referrer：{out}");
        assert!(out.contains("src=\"https://r2.example.com/a.png\""));
        assert!(out.contains("src=\"/uploads/local.png\""));
        assert_eq!(out.matches("class=\"md-img\"").count(), 2);
    }

    /// 造一个只有 PNG 头的假文件：probe_image 只读 IHDR 里的宽高。
    fn fake_png(path: &std::path::Path, w: u32, h: u32) {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&[0, 0, 0, 13]);
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&w.to_be_bytes());
        bytes.extend_from_slice(&h.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn wide_images_get_a_srcset_pointing_at_the_narrow_variant() {
        let dir = std::env::temp_dir().join(format!("onpaper-media-srcset-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let up = dir.join("uploads");
        std::fs::create_dir_all(&up).unwrap();
        fake_png(&up.join("big.png"), 1600, 900);
        fake_png(&up.join("big-w960.png"), 960, 540);

        let idx = MediaIndex::load(&dir);
        let out = enhance(r#"<p><img src="/uploads/big.png" alt="图"></p>"#, &idx);
        assert!(out.contains("srcset=\"/uploads/big-w960.png 960w, /uploads/big.png 1600w\""), "{out}");
        assert!(out.contains("width=\"1600\" height=\"900\""), "{out}");

        // 变体不存在时只输出单图，不能生成指向 404 的 srcset
        let lone = enhance(r#"<p><img src="/uploads/big-w960.png" alt="图"></p>"#, &idx);
        assert!(!lone.contains("srcset="), "{lone}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn variant_names_follow_the_naming_rule() {
        assert_eq!(variant_rel("20261205/ab12.png", 960).unwrap(), "20261205/ab12-w960.png");
        assert_eq!(variant_rel("ab12.jpg", 960).unwrap(), "ab12-w960.jpg");
        assert!(is_variant("20261205/ab12-w960.png"));
        assert!(is_variant("ab12-w960.jpg"));
        // 用户自己上传的、名字里带数字的不算派生图
        assert!(!is_variant("20261205/ab12.png"));
        assert!(!is_variant("holiday-2026.jpg"));
    }
}
