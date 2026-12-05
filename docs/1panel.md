# 在 1Panel 里部署 OnPaper

两条路，**推荐第一条**（不用管 GHCR 私有可见性，也不用在 1Panel 里配密码）。

---

## 方式一：导入镜像包（最简单，零配置）

适合：不想折腾 GitHub 账号、不想让 1Panel 存 token。

### 1. 在能上网的机器上下载镜像包

```bash
# 地址是固定的，永远指向 main 最新构建，不用跟版本号改
curl -LO https://github.com/q815881722/onpaper/releases/download/latest/onpaper-image-latest.tar.gz
```

文件约 7.4 MB（压缩后）。想固定版本就换成：

```
https://github.com/q815881722/onpaper/releases/download/v0.4.3/onpaper-image-v0.4.3.tar.gz
```

### 2. 传到服务器

1Panel 面板 → **文件** → 进入 `/opt/onpaper`（没有就新建）→ **上传** 那个 `.tar.gz`。

或者用命令行：

```bash
scp onpaper-image-latest.tar.gz root@你的服务器:/opt/onpaper/
```

### 3. 导入镜像

1Panel 面板 → **容器** → **镜像** → 右上角 **导入镜像** → 选刚上传的文件。

或者命令行（在文件所在目录执行）：

```bash
docker load -i onpaper-image-latest.tar.gz
docker images | grep onpaper
# 应该看到 ghcr.io/q815881722/onpaper   latest   xxxxx   7.2MB
```

### 4. 创建容器

1Panel → **容器** → **创建容器** → **命令行创建**（把下面整段粘进去）：

```bash
docker run -d \
  --name onpaper \
  --restart unless-stopped \
  -p 8080:8080 \
  -v /opt/onpaper/data:/data \
  -e ONPAPER_BASE_URL=https://你的域名.com \
  -e ONPAPER_WORKERS=2 \
  -e TZ=Asia/Shanghai \
  ghcr.io/q815881722/onpaper:latest
```

或者用 **容器编排**（Compose），把 `docker-compose.ghcr.yml` 的内容粘进去，
但把 `image:` 保留为 `ghcr.io/q815881722/onpaper:latest`（镜像已经在本地了，
compose 不会再联网拉）。

### 5. 拿管理员密码

```bash
docker exec onpaper cat /data/initial-admin.txt
```

文件是**两行纯文本**，第一行用户名、第二行密码：

```
admin
admin
```

用这个账号登录 `http://你的IP:8080/admin`，**第一件事去「设置 → 修改密码」改掉**。

---

## 方式二：从 GHCR 直接拉（需要给 1Panel 配一个 token）

适合：想跟着 `latest` 自动更新、不想每次手动传包。

前提：GHCR 的包默认私有，拉取要认证。**可见性不用改**，配个 token 就行。

### 1. 生成一个有 `read:packages` 权限的 token

1. 打开 https://github.com/settings/tokens → **Generate new token (classic)**
2. Note 填 `1panel-pull`
3. Expiration 选 **No expiration**（或者 90 天，到期再换）
4. 勾选权限，**只勾这两个**：
   - ✅ `read:packages`
   - （如果 1Panel 同时要读私有仓库源码，再勾 `repo`；只拉镜像不需要）
5. 拉到底点 **Generate token**，复制那串 `ghp_xxxxx`

> 这串 token 只读镜像，泄露了也只能拉你的镜像，不能改代码。但仍然别提交到 Git。

### 2. 在 1Panel 里加仓库

1Panel → **容器** → **镜像仓库** → **添加仓库**

| 字段 | 填什么 |
|---|---|
| 仓库名称 | `github` |
| 仓库地址 | `ghcr.io` |
| 用户名 | `q815881722` |
| 密码 | 刚才复制的 `ghp_xxxxx` |

保存后 1Panel 会自动登录。

### 3. 拉取

1Panel → **容器** → **镜像** → **拉取镜像**：

```
ghcr.io/q815881722/onpaper:latest
```

拉下来之后按「方式一」第 4 步创建容器即可。

### 4. 命令行等价操作

```bash
echo "你的token" | docker login ghcr.io -u q815881722 --password-stdin
docker pull ghcr.io/q815881722/onpaper:latest
```

---

## 反代 / 域名 / HTTPS

1Panel → **网站** → **创建网站** → 选 **反向代理**：

| 字段 | 填什么 |
|---|---|
| 域名 | `blog.你的域名.com` |
| 代理地址 | `http://127.0.0.1:8080` |

然后：

1. **申请证书**：网站 → HTTPS → 申请 Let's Encrypt
2. **开 HTTPS** 并勾选「强制 HTTPS」
3. **回到容器**，把环境变量改对（这一步最容易漏）：

```bash
-e ONPAPER_BASE_URL=https://blog.你的域名.com   # 必须带 https，影响 RSS/sitemap 里的绝对链接
-e ONPAPER_TRUST_PROXY=1                        # 反代后面必须开，否则所有人都被当成 127.0.0.1
```

改完重启容器：

```bash
docker restart onpaper
```

> 如果前面还套了 Cloudflare 之类的 CDN，再加 `-e ONPAPER_TRUSTED_HOPS=2`。
> 设错会把 CDN 节点当成同一个用户，导致限速误伤。

---

## 数据备份

数据库和上传文件都在容器的 `/data` 里，映射到了宿主机 `/opt/onpaper/data`：

```bash
# 备份（停容器再拷，保证 redb 一致）
docker stop onpaper
tar -czf onpaper-backup-$(date +%F).tar.gz -C /opt/onpaper data
docker start onpaper

# 恢复
docker stop onpaper
rm -rf /opt/onpaper/data && tar -xzf onpaper-backup-2026-12-03.tar.gz -C /opt/onpaper
docker start onpaper
```

程序自己也会每天存一份快照到 `/data/backups/`（`backup-*.json`，保留最近 7 份）。

---

## 更新

**方式一**（导入包）：重新下载 → 上传 → `docker load` → 重建容器，数据卷不动。

**方式二**（GHCR）：1Panel 里删掉旧容器（**别删数据卷**）→ 拉新镜像 → 重新创建。

命令行版：

```bash
docker pull ghcr.io/q815881722/onpaper:latest
docker stop onpaper && docker rm onpaper
docker run -d --name onpaper ...   # 参数同上，数据卷 /opt/onpaper/data 会保留
```

**方式三**（后台自更新，v0.4.5 起）：后台「设置 → 程序更新」。

- **检查新版本**：从 GitHub Release 读最新版本号；有新版本时点「下载官方更新包」。
- **上传并校验**：也可自己构建后打成 zip 上传。包里只允许
  `VERSION` / `onpaper[.exe]` / `templates/**` / `assets/**`，绝不执行包内代码，
  也不会覆盖 `data/` 里的文章、数据库和会话。
- **安装更新**：自动备份当前版本到 `data/.updates/backup/`，原子替换模板与资源，
  然后优雅退出，由 `restart: unless-stopped` 拉起新版本（compose 已配好
  `ONPAPER_AUTO_RESTART=1`）。
- **回滚**：装错版本时一键恢复备份。

生成更新包：

```bash
cargo build --release
python3 tools/make_update_zip.py --binary ./target/release/onpaper
```

打包的是**编译产物**而不是源码 —— 服务端不编译上传的代码（那等于给后台开
任意命令执行）。跨系统安装要选对平台的二进制：Linux 服务器用 Linux 编译的
`onpaper`，Windows 用 `onpaper.exe`。

**包必须签名。** 后台自更新是唯一「不碰服务器也能拿到 root」的入口，所以
`make_update_zip.py` 会用 `~/.onpaper/update.key` 给包内 `MANIFEST`（逐文件
sha256）签 Ed25519 签名，服务端用编译进二进制的公钥验签、再逐文件比对哈希，
不符直接拒绝（连解包都不做）。自建构建没有这把私钥时加 `--unsigned`，并在
启动环境里设 `ONPAPER_UPDATE_ALLOW_UNSIGNED=1` 显式放行。

> 容器自更新替换的是当前容器内的文件；如果之后**重建容器 / 换镜像**，
> 会被镜像里的版本覆盖，那时请走方式一或方式二。

---

## 排错

| 现象 | 原因 | 解决 |
|---|---|---|
| 容器状态 `unhealthy` | 旧版 compose 的 healthcheck 用了 curl，但 Alpine 镜像里没有 curl | 用本仓库最新的 compose（已改用 busybox `wget`） |
| `docker pull` 报 `denied` / `manifest unknown` | 包是私有的，且没登录 | 走方式一，或按方式二配 token |
| 打开页面全是英文 | 语言 Cookie 或站点默认语言设错 | 后台「设置 → 站点语言」选中文；或点页面右上角语言菜单 |
| RSS / sitemap 里的链接是 `http://localhost` | `ONPAPER_BASE_URL` 没设或设错 | 改成真实域名，**带 https** |
| 所有人都显示同一个 IP、限速误伤 | 反代后面没开 `ONPAPER_TRUST_PROXY` | 加 `-e ONPAPER_TRUST_PROXY=1`，有 CDN 再加 `ONPAPER_TRUSTED_HOPS=2` |
| 后台登录 403 | CSRF 令牌过期（换了浏览器/清过 Cookie） | 刷新登录页重新提交 |
