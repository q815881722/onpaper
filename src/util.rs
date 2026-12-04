use chrono::{DateTime, FixedOffset, TimeZone, Utc};

pub fn now_secs() -> i64 {
    Utc::now().timestamp()
}

/// 只给测试用的临时目录名提供唯一后缀
#[cfg(test)]
pub fn now_millis() -> i64 {
    Utc::now().timestamp_millis()
}

/// 站点时区偏移（秒）。默认 +8（中文站点），其余语言按各自
/// 最常用的时区取一个固定偏移。
///
/// 以前**所有**语言都硬编码 `+8`：日语站的「1 月 1 日 00:30」会被
/// 显示成 12 月 31 日，俄语站更是差 11 小时，跨年那几天整年的归档
/// 都会错位。完整 tzdata 太重，这里按语言给一组常见偏移就够——
/// 博客日期只精确到天，半小时级误差无感。
fn offset_secs(lang: crate::i18n::Lang) -> i32 {
    use crate::i18n::Lang;
    match lang {
        Lang::Zh => 8 * 3600,
        Lang::Ja => 9 * 3600,
        Lang::Ko => 9 * 3600,
        Lang::En => 0,          // UTC，英文站读者遍布全球，取中性值
        Lang::Es => 1 * 3600,   // 马德里
        Lang::Fr => 1 * 3600,   // 巴黎
        Lang::De => 1 * 3600,   // 柏林
        Lang::Ru => 3 * 3600,   // 莫斯科
    }
}

fn offset(lang: crate::i18n::Lang) -> FixedOffset {
    FixedOffset::east_opt(offset_secs(lang)).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap())
}

fn local(ts: i64, lang: crate::i18n::Lang) -> DateTime<FixedOffset> {
    let dt = Utc.timestamp_opt(ts, 0).single().unwrap_or_else(|| Utc.timestamp_opt(0, 0).unwrap());
    dt.with_timezone(&offset(lang))
}

/// 2026 年 11 月 28 日
pub fn fmt_date_zh(ts: i64) -> String {
    let d = local(ts, crate::i18n::Lang::Zh);
    format!("{} 年 {} 月 {} 日", d.format("%Y"), d.format("%-m"), d.format("%-d"))
}

/// 各语言的月份名。chrono 不带 locale 表（开了 unstable-locales 才能本地化），
/// 十二个词而已，自己列出来比多背一个 feature 稳。
fn month_name(lang: crate::i18n::Lang, m0: u32) -> &'static str {
    const ES: [&str; 12] = [
        "enero", "febrero", "marzo", "abril", "mayo", "junio",
        "julio", "agosto", "septiembre", "octubre", "noviembre", "diciembre",
    ];
    const FR: [&str; 12] = [
        "janvier", "février", "mars", "avril", "mai", "juin",
        "juillet", "août", "septembre", "octobre", "novembre", "décembre",
    ];
    const DE: [&str; 12] = [
        "Januar", "Februar", "März", "April", "Mai", "Juni",
        "Juli", "August", "September", "Oktober", "November", "Dezember",
    ];
    const RU: [&str; 12] = [
        "января", "февраля", "марта", "апреля", "мая", "июня",
        "июля", "августа", "сентября", "октября", "ноября", "декабря",
    ];
    let table: &[&str; 12] = match lang {
        crate::i18n::Lang::Es => &ES,
        crate::i18n::Lang::Fr => &FR,
        crate::i18n::Lang::De => &DE,
        crate::i18n::Lang::Ru => &RU,
        _ => return "",
    };
    table[(m0 as usize).min(11)]
}

/// 按界面语言格式化日期。
///
/// 中文「2026 年 12 月 1 日」、英文「Dec 1, 2026」、日文「2026年12月1日」、
/// 韩文「2026년 12월 1일」、西语「1 de diciembre de 2026」、
/// 法语「1 décembre 2026」、德语「1. Dezember 2026」、俄语「1 декабря 2026」。
pub fn fmt_date(ts: i64, lang: crate::i18n::Lang) -> String {
    use chrono::Datelike;
    let d = local(ts, lang);
    let (y, m, day) = (d.year(), d.month(), d.day());
    match lang {
        crate::i18n::Lang::Zh => fmt_date_zh(ts),
        // 英文走 chrono 自带的月份缩写表
        crate::i18n::Lang::En => d.format("%b %-d, %Y").to_string(),
        crate::i18n::Lang::Ja => format!("{y}年{m}月{day}日"),
        crate::i18n::Lang::Ko => format!("{y}년 {m}월 {day}일"),
        crate::i18n::Lang::Es => format!("{day} de {} de {y}", month_name(lang, m - 1)),
        crate::i18n::Lang::Fr => format!("{day} {} {y}", month_name(lang, m - 1)),
        crate::i18n::Lang::De => format!("{day}. {} {y}", month_name(lang, m - 1)),
        crate::i18n::Lang::Ru => format!("{day} {} {y}", month_name(lang, m - 1)),
    }
}

/// 2026-11-28
pub fn fmt_iso(ts: i64) -> String {
    local(ts, crate::i18n::Lang::Zh).format("%Y-%m-%d").to_string()
}

/// 11/28
pub fn fmt_short(ts: i64) -> String {
    local(ts, crate::i18n::Lang::Zh).format("%m/%d").to_string()
}

/// 2026-11-28 14:03
pub fn fmt_datetime(ts: i64) -> String {
    local(ts, crate::i18n::Lang::Zh).format("%Y-%m-%d %H:%M").to_string()
}

/// 2026-11-28T14:03:05+08:00
pub fn fmt_rfc3339(ts: i64) -> String {
    local(ts, crate::i18n::Lang::Zh).to_rfc3339()
}

#[allow(dead_code)]
pub fn year_of(ts: i64) -> i32 {
    use chrono::Datelike;
    local(ts, crate::i18n::Lang::Zh).year()
}

/// 按界面语言取年份：归档分组必须用访客看到的时区，
/// 否则跨年那几天「2026 年」下面会出现 12 月 31 日的文章。
pub fn year_of_lang(ts: i64, lang: crate::i18n::Lang) -> i32 {
    use chrono::Datelike;
    local(ts, lang).year()
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes as f64;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{size:.1} {}", UNITS[unit])
    }
}

/// 把秒数写成「3 天 2 小时」这种人类可读形式
pub fn human_uptime(secs: u64) -> String {
    let days = secs / 86400;
    let hours = (secs % 86400) / 3600;
    let minutes = (secs % 3600) / 60;
    if days > 0 {
        format!("{days} 天 {hours} 小时")
    } else if hours > 0 {
        format!("{hours} 小时 {minutes} 分")
    } else if minutes > 0 {
        format!("{minutes} 分 {} 秒", secs % 60)
    } else {
        format!("{secs} 秒")
    }
}

/// 后台「发布时间」输入框用的 `YYYY-MM-DDTHH:MM`（按站点默认时区，+8）。
pub fn fmt_local_input(ts: i64) -> String {
    if ts <= 0 {
        return String::new();
    }
    local(ts, crate::i18n::Lang::Zh).format("%Y-%m-%dT%H:%M").to_string()
}

/// 解析后台提交的 `YYYY-MM-DDTHH:MM`，按 +8 时区换算成时间戳。
/// 也接受浏览器秒级选择时给的 `YYYY-MM-DDTHH:MM:SS` 与纯日期。
pub fn parse_local_input(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
        .ok()
        .or_else(|| {
            chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
        })?;
    offset(crate::i18n::Lang::Zh)
        .from_local_datetime(&naive)
        .single()
        .map(|dt| dt.timestamp())
}
