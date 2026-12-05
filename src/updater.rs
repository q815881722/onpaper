//! 后台「设置 → 程序更新」：上传官方更新包（zip）后自动校验、备份、替换。
//!
//! ## 安全边界（不要放宽）
//! - 包内只允许 `VERSION`、`CHANGELOG.md`、`onpaper[.exe]`、`templates/**`、`assets/**`。
//!   `data/**` 永远不许碰 —— 那是文章、数据库和会话，更新程序不能覆盖数据。
//! - **绝不编译、解释或执行包里的任何文件**。上传源码包让服务器 `cargo build`
//!   等于给后台管理员开了任意命令执行（build.rs 就能跑 shell），这不是更新，
//!   是后门。需要改源码请走 GitHub Release / 本地构建后打成更新包。
//! - 文件名逐段校验：`..`、绝对路径、反斜杠、NUL 全部拒绝，杜绝 zip slip。
//! - 包体积 128 MB，`archive::zip_read` 另有限制（单条目 64 MB / 总量 256 MB /
//!   4096 个条目），防解压炸弹。
//! - 安装前把当前二进制 + templates + assets 备份到 `data/.updates/backup`，
//!   可一键回滚。整个过程不写 `data` 里的业务数据。
//!
//! 冷路径模块：只在站长点「检查 / 上传 / 安装 / 回滚」时运行，
//! 命中路径（首页 / 文章 / 标签 / 搜索）不会碰到这里任何代码。

use anyhow::{anyhow, bail, Context, Result};
use std::path::Path;
use std::process::Command;

/// 更新工作目录（在 data_dir 下，跟着数据一起备份/迁移）
const UPDATE_DIR: &str = ".updates";
/// 上传包上限
const MAX_BUNDLE: usize = 128 * 1024 * 1024;
/// 自动检查更新的仓库，可用 ONPAPER_UPDATE_REPO 覆盖
const DEFAULT_REPO: &str = "q815881722/onpaper";

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    pub fn parse(raw: &str) -> Result<Self> {
        let s = raw.trim().trim_start_matches(['v', 'V']);
        let mut it = s.split('.');
        let major = it.next().and_then(|x| x.parse().ok())
            .ok_or_else(|| anyhow!("版本号格式不正确: {raw}"))?;
        let minor = it.next().and_then(|x| x.parse().ok())
            .ok_or_else(|| anyhow!("版本号格式不正确: {raw}"))?;
        let patch = it.next().and_then(|x| x.parse().ok())
            .ok_or_else(|| anyhow!("版本号格式不正确: {raw}"))?;
        if it.next().is_some() || s.is_empty() {
            bail!("版本号格式不正确: {raw}");
        }
        Ok(Self { major, minor, patch })
    }

    pub fn text(&self) -> String {
        format!("{}.{}.{}", self.major, self.minor, self.patch)
    }
}

pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 更新包内容摘要（给后台展示，不含文件内容）
#[derive(Debug, Clone)]
pub struct BundleInfo {
    pub version: Version,
    pub files: usize,
}

/// 当前状态：运行版本 / 暂存包 / 可回滚备份 / 是否需要重启
#[derive(Debug, Clone, serde::Serialize)]
pub struct Status {
    pub current: String,
    pub staged: Option<String>,
    pub backup: Option<String>,
    pub needs_restart: bool,
    pub repo: String,
}

pub fn status(data_dir: &Path) -> Status {
    let root = data_dir.join(UPDATE_DIR);
    let staged = read_version_file(&root.join("staging").join("VERSION"))
        .and_then(|s| Version::parse(&s).ok().map(|v| v.text()));
    let backup = read_version_file(&root.join("backup").join("VERSION"))
        .and_then(|s| Version::parse(&s).ok().map(|v| v.text()));
    Status {
        current: current_version().to_string(),
        staged,
        backup,
        needs_restart: root.join("needs-restart").exists() || cfg!(windows) && root.join("replace-on-start").exists(),
        repo: update_repo(),
    }
}

fn read_version_file(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn update_repo() -> String {
    std::env::var("ONPAPER_UPDATE_REPO")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_REPO.to_string())
}

/// 规整后的相对路径。返回 None 表示不安全或不在白名单里。
fn safe_rel(name: &str) -> Option<String> {
    if name.is_empty() || name.starts_with('/') || name.contains('\\') || name.contains('\0') {
        return None;
    }
    let mut out: Vec<&str> = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => return None,
            ".." => return None,
            _ => out.push(part),
        }
    }
    let rel = out.join("/");
    if rel == "VERSION" || rel == "CHANGELOG.md" || rel == "onpaper" || rel == "onpaper.exe" {
        return Some(rel);
    }
    if rel.starts_with("templates/") || rel.starts_with("assets/") {
        // 二级目录也不能夹带 `..`（上面逐段查过了，这里再挡一下隐藏的后门路径）
        if rel.contains("//") || rel.split('/').any(|p| p.starts_with('.')) {
            return None;
        }
        return Some(rel);
    }
    None
}

fn native_binary() -> &'static str {
    if cfg!(windows) { "onpaper.exe" } else { "onpaper" }
}

/// zip 条目不带执行位，`fs::write` 落盘一律是 0644。曾在真实更新里踩到：
/// 新二进制 rename 上位后 systemd 报 203/EXEC，整站起不来。
/// 所以每次写入 / 替换 / 回滚二进制都必须显式补回执行位。
#[cfg(unix)]
fn ensure_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("设置可执行权限失败: {}", path.display()))
}

#[cfg(not(unix))]
fn ensure_executable(_path: &Path) -> Result<()> {
    Ok(())
}

fn valid_binary(name: &str, data: &[u8]) -> bool {
    if name != native_binary() {
        return false;
    }
    if cfg!(windows) {
        data.starts_with(b"MZ")
    } else {
        data.starts_with(b"\x7fELF")
    }
}

/// 校验并解包到 `data/.updates/staging`。
/// 校验全部通过后才动 staging：上传一个坏包不会毁掉之前暂存的好包。
pub fn stage(data_dir: &Path, bytes: &[u8]) -> Result<BundleInfo> {
    if bytes.len() > MAX_BUNDLE {
        bail!("更新包超过 128 MB");
    }
    let raw = crate::archive::zip_read(bytes).context("更新包不是有效的 zip")?;
    let mut files: Vec<(String, Vec<u8>)> = Vec::with_capacity(raw.len());
    for (name, data) in raw {
        if name.ends_with('/') {
            continue; // 目录条目，不需要落盘
        }
        let rel = safe_rel(&name)
            .ok_or_else(|| anyhow!("更新包含有不允许的文件: {name}"))?;
        files.push((rel, data));
    }
    let version_raw = files.iter()
        .find(|(n, _)| n == "VERSION")
        .map(|(_, d)| String::from_utf8_lossy(d).trim().to_string())
        .ok_or_else(|| anyhow!("更新包缺少 VERSION 文件"))?;
    let version = Version::parse(&version_raw)?;
    if !files.iter().any(|(n, d)| valid_binary(n, d)) {
        bail!(if cfg!(windows) {
            "更新包里没有有效的 onpaper.exe"
        } else {
            "更新包里没有有效的 onpaper 可执行文件"
        });
    }
    if !files.iter().any(|(n, _)| n.starts_with("templates/")) {
        bail!("更新包缺少 templates 目录");
    }
    if !files.iter().any(|(n, _)| n.starts_with("assets/")) {
        bail!("更新包缺少 assets 目录");
    }

    let staging = data_dir.join(UPDATE_DIR).join("staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).context("创建暂存目录失败")?;
    for (rel, data) in &files {
        let target = staging.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("创建目录失败: {rel}"))?;
        }
        std::fs::write(&target, data).with_context(|| format!("写入失败: {rel}"))?;
        if rel == native_binary() {
            ensure_executable(&target)?;
        }
    }
    // 标记里再存一份版本，便于后台直接读取，不必解压整个包
    std::fs::write(staging.join("STAGED_VERSION"), version.text())?;

    Ok(BundleInfo {
        version,
        files: files.len(),
    })
}

/// 把当前程序（二进制 + 模板 + 静态资源）备份到 `data/.updates/backup`。
fn make_backup(data_dir: &Path) -> Result<()> {
    let root = data_dir.join(UPDATE_DIR);
    let backup = root.join("backup");
    let _ = std::fs::remove_dir_all(&backup);
    std::fs::create_dir_all(&backup)?;

    let exe = std::env::current_exe().context("无法取得当前程序路径")?;
    if let Some(name) = exe.file_name() {
        let saved = backup.join(name);
        std::fs::copy(&exe, &saved).context("备份当前程序失败")?;
        ensure_executable(&saved)?;
    }
    for dir in ["templates", "assets"] {
        let src = std::env::current_dir()?.join(dir);
        if src.is_dir() {
            copy_dir(&src, &backup.join(dir))
                .with_context(|| format!("备份 {dir} 失败"))?;
        }
    }
    std::fs::write(backup.join("VERSION"), current_version())?;
    Ok(())
}

fn copy_dir(src: &Path, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let from = entry.path();
        let to = dst.join(&name);
        if from.is_dir() {
            copy_dir(&from, &to)?;
        } else {
            std::fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// 移动目录：优先 `rename`，失败时退化成「复制 + 删除」。
///
/// `rename` 只在**同一文件系统内**成立，否则内核直接返回 `EXDEV`（errno 18）。
/// 这个站点自己踩过两种场景：
/// ① `/data` 单独挂盘，旧目录挪进 data 时 EXDEV；
/// ② Docker 部署（`/app/templates` 在镜像下层 + overlayfs），
///    连 `templates` → `.templates.old` 这种同目录改名都会 EXDEV ——
///    用户点「安装更新」后只会看到「替换 templates 失败」，什么都装不上。
/// 所以这里不能再把 rename 当唯一路径：失败就复制一份过去，再删原目录。
fn move_dir(from: &Path, to: &Path) -> Result<()> {
    if let Err(rename_err) = std::fs::rename(from, to) {
        copy_dir(from, to).with_context(|| {
            format!(
                "复制目录 {} → {} 失败（rename 也失败：{rename_err}）",
                from.display(),
                to.display()
            )
        })?;
        std::fs::remove_dir_all(from)
            .with_context(|| format!("删除旧目录 {} 失败", from.display()))?;
        tracing::warn!("目录 rename 失败（{rename_err}），已改用复制方式移动");
    }
    Ok(())
}

/// 替换目录：新的 `staged` 上位到 `live`，旧的 `live` 归档进 `saved`。
///
/// 以前旧目录先被 rename 到 `data/.updates/backup/templates-swap`，
/// 再让 staged 上位。这条链有两个隐患，真实环境里踩到过「替换 templates 失败」：
/// ① 旧目录挪进 data 目录，data 单独挂盘时 rename 直接 EXDEV；
/// ② 最后一步「归档」失败会让整体报错，可其实新目录已经装好了。
/// 现在旧目录只在 live 旁边改名，归档失败只记日志；
/// 所有移动都走 `move_dir`，跨设备 / overlayfs 下自动退回复制。
fn swap_dir(staged: &Path, live: &Path, saved: &Path) -> Result<()> {
    let name = live
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "dir".to_string());
    let tmp = live.with_file_name(format!(".{name}.old"));
    let _ = std::fs::remove_dir_all(&tmp);

    if live.exists() {
        move_dir(live, &tmp)
            .with_context(|| format!("无法移开旧 {name} 目录（被占用或权限不足）"))?;
    }

    if let Err(err) = move_dir(staged, live) {
        // 不能把站点停在「没有 templates」的状态：先清半成品再还原旧目录
        let _ = std::fs::remove_dir_all(live);
        if tmp.exists() {
            let _ = move_dir(&tmp, live);
        }
        return Err(err).with_context(|| format!("替换 {name} 失败"));
    }

    // 归档旧目录只影响回滚，不该让安装失败。
    let _ = std::fs::remove_dir_all(saved);
    if tmp.exists() {
        if let Err(err) = move_dir(&tmp, saved) {
            tracing::warn!("归档旧 {name} 目录失败，回滚副本可能不完整: {err:#}");
        }
    }
    Ok(())
}

/// 把更新包里的程序文件装到 `exe` 的位置。
///
/// 直接 `rename` 只在同一文件系统内成立。Docker 部署（`/app/onpaper` 在镜像层、
/// 更新包解在 data 卷）会拿到 EXDEV，原先的退路是直接 `copy` 到目标 —— 可目标
/// 正在被这个进程执行，Linux 对运行中的可执行文件 `open(O_WRONLY)` 一律
/// `ETXTBSY`，于是「模板换好了、程序没换成」，重启后还是旧版本。
///
/// 正确顺序：先复制到**目标同目录**的临时文件（同文件系统 → rename 必然成立），
/// 再 rename 覆盖。Linux 上覆盖运行中的可执行文件是原子的，旧 inode 继续服务。
fn install_binary(new_exe: &Path, exe: &Path) -> Result<()> {
    if std::fs::rename(new_exe, exe).is_ok() {
        return Ok(());
    }
    let dir = exe.parent().context("程序路径没有父目录")?;
    let tmp = dir.join(format!(".onpaper.new-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(new_exe, &tmp)
        .with_context(|| format!("复制新程序到 {} 失败", tmp.display()))?;
    ensure_executable(&tmp)?;
    if let Err(err) = std::fs::rename(&tmp, exe) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("把新程序改名到 {} 失败", exe.display()));
    }
    let _ = std::fs::remove_file(new_exe);
    Ok(())
}

/// 安装暂存包。成功后写 `needs-restart` 标记。
pub fn install(data_dir: &Path) -> Result<BundleInfo> {
    let root = data_dir.join(UPDATE_DIR);
    let staging = root.join("staging");
    if !staging.is_dir() {
        bail!("没有待安装的更新包");
    }
    let raw_version = read_version_file(&staging.join("STAGED_VERSION"))
        .ok_or_else(|| anyhow!("暂存包已损坏，请重新上传"))?;
    let version = Version::parse(&raw_version)?;

    make_backup(data_dir)?;

    let cwd = std::env::current_dir().context("无法取得工作目录")?;
    for dir in ["templates", "assets"] {
        let staged = staging.join(dir);
        if staged.is_dir() {
            swap_dir(&staged, &cwd.join(dir), &root.join("backup").join(dir))
                .with_context(|| format!("替换 {dir} 失败"))?;
        }
    }

    let exe = std::env::current_exe().context("无法取得当前程序路径")?;
    let new_exe = staging.join(native_binary());
    if !new_exe.is_file() {
        bail!("更新包里的程序文件不见了");
    }
    if cfg!(windows) {
        // Windows 锁住正在运行的 exe，rename 会被拒绝：留标记给下次启动替换。
        std::fs::rename(&new_exe, staging.join("replace-me.exe"))?;
        std::fs::write(root.join("replace-on-start"), native_binary())?;
    } else {
        install_binary(&new_exe, &exe).context("替换程序文件失败")?;
        ensure_executable(&exe)?;
    }

    std::fs::write(root.join("needs-restart"), version.text())?;
    // 装完立刻清掉「待安装」标记。以前 staging/ 里的 VERSION 会一直留着，
    // 后台状态就一直显示「已暂存 X.X.X，等待安装」——用户以为没装成功，
    // 反复点「安装更新」，每点一次就把模板再翻一遍、备份再写一份。
    // Windows 上的 replace-me.exe 要留到下次启动才替换，所以那里只删版本标记。
    if cfg!(windows) {
        for name in ["VERSION", "STAGED_VERSION"] {
            let _ = std::fs::remove_file(staging.join(name));
        }
    } else if let Err(err) = std::fs::remove_dir_all(&staging) {
        tracing::warn!("清理暂存目录失败: {err:#}");
    }
    Ok(BundleInfo { version, files: 0 })
}

/// 启动时补齐 Windows 上推迟的 exe 替换。必须在任何请求进来之前调用。
pub fn apply_pending_on_start(data_dir: &Path) {
    let root = data_dir.join(UPDATE_DIR);
    // 能跑到启动这一步就说明「装完待重启」已经完成，标记不能留着误导后台。
    let _ = std::fs::remove_file(root.join("needs-restart"));
    if !cfg!(windows) || !root.join("replace-on-start").exists() {
        return;
    }
    let exe = match std::env::current_exe() {
        Ok(p) => p,
        Err(_) => return,
    };
    let pending = root.join("staging").join("replace-me.exe");
    if pending.is_file() && std::fs::rename(&pending, &exe).is_ok() {
        let _ = ensure_executable(&exe);
        let _ = std::fs::remove_file(root.join("replace-on-start"));
        tracing::info!("已应用上次更新留下的程序替换");
    }
}

/// 回滚到安装前的版本。
pub fn rollback(data_dir: &Path) -> Result<String> {
    let root = data_dir.join(UPDATE_DIR);
    let backup = root.join("backup");
    let version = read_version_file(&backup.join("VERSION"))
        .ok_or_else(|| anyhow!("没有可回滚的备份"))?;

    let cwd = std::env::current_dir().context("无法取得工作目录")?;
    for dir in ["templates", "assets"] {
        let from = backup.join(dir);
        if from.is_dir() {
            let live = cwd.join(dir);
            let tmp = root.join("staging").join(format!("{dir}-rollback"));
            let _ = std::fs::remove_dir_all(&tmp);
            if live.exists() {
                std::fs::rename(&live, &tmp)?;
            }
            if let Err(err) = std::fs::rename(&from, &live) {
                if tmp.exists() {
                    let _ = std::fs::rename(&tmp, &live);
                }
                return Err(err.into());
            }
            let _ = std::fs::remove_dir_all(&tmp);
        }
    }

    if let Some(name) = backup.join(native_binary()).file_name() {
        let saved = backup.join(name);
        if saved.is_file() {
            if cfg!(windows) {
                std::fs::rename(&saved, root.join("staging").join("replace-me.exe"))?;
                std::fs::write(root.join("replace-on-start"), name.to_string_lossy().as_bytes())?;
            } else {
                let exe = std::env::current_exe()?;
                std::fs::copy(&saved, &exe).context("恢复程序文件失败")?;
                ensure_executable(&exe)?;
            }
        }
    }
    let _ = std::fs::remove_file(root.join("needs-restart"));
    let _ = std::fs::remove_dir_all(root.join("staging"));
    Ok(version)
}

/// 丢弃暂存包，不影响当前运行的版本。
pub fn discard(data_dir: &Path) {
    let root = data_dir.join(UPDATE_DIR);
    let _ = std::fs::remove_dir_all(root.join("staging"));
    let _ = std::fs::remove_file(root.join("needs-restart"));
    let _ = std::fs::remove_file(root.join("replace-on-start"));
}

/* ------------------------- GitHub Release 检查 ------------------------- */

#[derive(Debug, Clone)]
pub struct Release {
    pub version: Version,
    pub asset: String,
    pub url: String,
}

fn http_get(url: &str) -> Result<Vec<u8>> {
    // curl 优先（服务器标配），没有就用 busybox / GNU wget（alpine 运行时有）
    let curl = Command::new("curl")
        .args(["-fsSL", "--max-time", "20", url])
        .output();
    if let Ok(out) = curl {
        if out.status.success() && out.stdout.len() <= MAX_BUNDLE {
            return Ok(out.stdout);
        }
    }
    let wget = Command::new("wget")
        .args(["-q", "-T", "20", "-O", "-", url])
        .output()
        .context("找不到 curl / wget，无法自动检查更新")?;
    if !wget.status.success() {
        bail!("下载失败（HTTP 错误或网络不可达）");
    }
    if wget.stdout.len() > MAX_BUNDLE {
        bail!("下载内容超过 128 MB");
    }
    Ok(wget.stdout)
}

/// 查 GitHub 最新 Release，找名字含 `onpaper-update-` 的 zip 附件。
/// 用阻塞命令，调用方必须放在 spawn_blocking 里。
pub fn check_release() -> Result<Release> {
    let repo = update_repo();
    if !repo.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '-' | '_' | '.')) {
        bail!("ONPAPER_UPDATE_REPO 格式不正确");
    }
    let api = format!("https://api.github.com/repos/{repo}/releases/latest");
    let body = http_get(&api).context("查询 GitHub Release 失败")?;
    let json: serde_json::Value = serde_json::from_slice(&body).context("解析 Release 数据失败")?;
    let tag = json.get("tag_name").and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("Release 没有版本号"))?;
    let version = Version::parse(tag)?;
    let asset = json.get("assets")
        .and_then(|v| v.as_array())
        .and_then(|list| list.iter().find_map(|a| {
            let name = a.get("name")?.as_str()?;
            if name.starts_with("onpaper-update-") && name.ends_with(".zip") {
                Some(name.to_string())
            } else {
                None
            }
        }))
        .ok_or_else(|| anyhow!("这个 Release 没有可安装的更新包附件"))?;
    let url = format!("https://github.com/{repo}/releases/latest/download/{asset}");
    Ok(Release { version, asset, url })
}

/// 下载 Release 附件并暂存；调用方必须放在 spawn_blocking 里。
pub fn stage_release(release: &Release, data_dir: &Path) -> Result<BundleInfo> {
    let bytes = http_get(&release.url).context("下载更新包失败")?;
    stage(data_dir, &bytes)
}

/// 更新完成后延时触发重启。两种模式：
/// - `ONPAPER_AUTO_RESTART=1`（推荐）：优雅退出，交给 systemd `Restart=always`
///   或 Docker `--restart unless-stopped` 拉起新版本。服务内部调 systemctl
///   重启自己通常会被 polkit 拒绝，不要走那条路。
/// - `ONPAPER_RESTART_CMD=<shell 命令>`：兜底，执行自定义命令。
/// 两者都不配就只写 `needs-restart` 标记，由站长手动重启。
pub fn spawn_restart(shutdown: std::sync::Arc<tokio::sync::Notify>) {
    let auto = std::env::var("ONPAPER_AUTO_RESTART")
        .ok()
        .map(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false);
    let cmd = std::env::var("ONPAPER_RESTART_CMD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if !auto && cmd.is_none() {
        return;
    }
    tokio::spawn(async move {
        // 让 HTTP 响应先回到浏览器，再重启自己
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        if auto {
            shutdown.notify_waiters();
            return;
        }
        let Some(cmd) = cmd else { return };
        match tokio::task::spawn_blocking(move || {
            Command::new("sh").arg("-c").arg(&cmd).output()
        }).await {
            Ok(Ok(out)) if out.status.success() => tracing::info!("更新重启命令已执行"),
            Ok(Ok(out)) => tracing::error!("更新重启命令失败: {}", String::from_utf8_lossy(&out.stderr).trim()),
            Ok(Err(err)) => tracing::error!("更新重启命令执行失败: {err}"),
            Err(err) => tracing::error!("更新重启任务失败: {err}"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::zip_write;

    fn bundle(version: &str, extra: Vec<(String, Vec<u8>)>) -> Vec<u8> {
        let mut files = vec![
            ("VERSION".to_string(), version.as_bytes().to_vec()),
            ("templates/index.html".to_string(), b"hi".to_vec()),
            ("assets/style.css".to_string(), b"body{}".to_vec()),
        ];
        // 测试在 Windows 与 Linux 上都能跑：带两个平台的魔数，stage 会挑当前平台的那个。
        files.push(("onpaper".to_string(), b"\x7fELF TEST".to_vec()));
        files.push(("onpaper.exe".to_string(), b"MZ TEST".to_vec()));
        files.extend(extra);
        zip_write(&files).unwrap()
    }

    #[test]
    fn version_parse_and_compare() {
        let a = Version::parse("v0.4.4").unwrap();
        let b = Version::parse("0.4.10").unwrap();
        assert!(b > a);
        assert_eq!(b.text(), "0.4.10");
        assert!(Version::parse("abc").is_err());
        assert!(Version::parse("1.2").is_err());
    }

    #[test]
    fn safe_rel_rejects_traversal_and_data() {
        for bad in ["../data/db", "/etc/passwd", "data/posts/a.md", "assets/../secret", "a\\b", "assets/.hidden/x"] {
            assert!(safe_rel(bad).is_none(), "{bad} 应该被拒绝");
        }
        assert_eq!(safe_rel("templates/a/b.html").as_deref(), Some("templates/a/b.html"));
        assert_eq!(safe_rel("VERSION").as_deref(), Some("VERSION"));
    }

    #[cfg(unix)]
    #[test]
    fn staged_binary_keeps_its_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("onpaper-exec-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        stage(&root, &bundle("0.4.5", vec![])).unwrap();
        let staged = root.join(".updates").join("staging").join(native_binary());
        let mode = std::fs::metadata(staged).unwrap().permissions().mode();
        assert_ne!(mode & 0o111, 0, "更新包里的程序必须带执行位");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stage_validates_bundle() {
        let root = std::env::temp_dir().join(format!("onpaper-updater-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let good = bundle("0.4.5", vec![]);
        let info = stage(&root, &good).unwrap();
        assert_eq!(info.version.text(), "0.4.5");
        assert!(root.join(".updates/staging/templates/index.html").is_file());

        let bad = bundle("0.4.6", vec![("data/secret.txt".to_string(), b"x".to_vec())]);
        assert!(stage(&root, &bad).is_err());
        // 坏包必须在解包之前被拦下，已暂存的好包保持原样
        assert_eq!(
            std::fs::read_to_string(root.join(".updates/staging/STAGED_VERSION")).unwrap(),
            "0.4.5"
        );

        let no_version = zip_write(&[("templates/index.html".to_string(), b"x".to_vec())]).unwrap();
        assert!(stage(&root, &no_version).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 同一文件系统里直接 rename 就够；临时文件不能留在程序目录。
    #[test]
    fn install_binary_replaces_the_program_file() {
        let root = std::env::temp_dir().join(format!("onpaper-install-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let exe = root.join("onpaper");
        let staged = root.join("staging/onpaper");
        std::fs::create_dir_all(staged.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"old").unwrap();
        std::fs::write(&staged, b"new").unwrap();

        install_binary(&staged, &exe).unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"new");
        assert!(!staged.exists());
        // 不留 .onpaper.new-* 残骸
        let leftovers: Vec<String> = std::fs::read_dir(&root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.starts_with(".onpaper.new-"))
            .collect();
        assert!(leftovers.is_empty(), "残留临时文件: {leftovers:?}");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn move_dir_falls_back_to_copy_when_rename_fails() {
        let root = std::env::temp_dir().join(format!("onpaper-move-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let from = root.join("from");
        let to = root.join("to");
        std::fs::create_dir_all(from.join("sub")).unwrap();
        std::fs::write(from.join("a.txt"), "new").unwrap();
        std::fs::write(from.join("sub/b.txt"), "deep").unwrap();
        // 目标是个非空目录 → rename 必然失败，正好走「复制 + 删除」分支
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("keep.txt"), "old").unwrap();

        move_dir(&from, &to).unwrap();
        assert!(!from.exists(), "源目录必须被删掉，否则 .templates.old 会一直留在站点根");
        assert_eq!(std::fs::read_to_string(to.join("a.txt")).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(to.join("sub/b.txt")).unwrap(), "deep");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_dir_replaces_templates_and_archives_the_old_copy() {
        let root = std::env::temp_dir().join(format!("onpaper-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let live = root.join("templates");
        let staged = root.join("data/.updates/staging/templates");
        let saved = root.join("data/.updates/backup/templates");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("a.html"), "old").unwrap();
        std::fs::create_dir_all(staged.join("sub")).unwrap();
        std::fs::write(staged.join("a.html"), "new").unwrap();
        std::fs::create_dir_all(saved.parent().unwrap()).unwrap();

        swap_dir(&staged, &live, &saved).unwrap();
        assert_eq!(std::fs::read_to_string(live.join("a.html")).unwrap(), "new");
        assert!(live.join("sub").is_dir(), "新目录要整棵上位");
        assert_eq!(std::fs::read_to_string(saved.join("a.html")).unwrap(), "old");
        assert!(!staged.exists());
        // 临时名必须清理干净，别在站点根目录留下 .templates.old
        assert!(!root.join(".templates.old").exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn swap_dir_restores_the_site_when_staged_is_missing() {
        let root = std::env::temp_dir().join(format!("onpaper-swap-bad-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let live = root.join("templates");
        let staged = root.join("data/.updates/staging/templates");
        let saved = root.join("data/.updates/backup/templates");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::write(live.join("a.html"), "old").unwrap();
        std::fs::create_dir_all(saved.parent().unwrap()).unwrap();

        // 暂存目录不存在时替换一定失败，但绝不能把站点的模板弄丢
        assert!(swap_dir(&staged, &live, &saved).is_err());
        assert_eq!(std::fs::read_to_string(live.join("a.html")).unwrap(), "old");
        assert!(!root.join(".templates.old").exists());

        let _ = std::fs::remove_dir_all(&root);
    }
}
