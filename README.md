# OnPaper · 纸上

[![CI](https://github.com/q815881722/onpaper/actions/workflows/ci.yml/badge.svg)](https://github.com/q815881722/onpaper/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

一个用纯 Rust 写的自托管博客引擎。目标不是功能最多，而是**在极小体积内做到极低延迟与高并发**。

```
Rust 1.100 · axum 0.8 · tokio · redb · minijinja · pulldown-cmark
零 C 依赖 · 单二进制 · 内存索引 · 预压缩页面缓存
```

![首页](docs/home.jpg)

<details>
<summary>更多截图（深色模式 / 文章页 / 后台导入 / 手机）</summary>

![深色模式](docs/dark.jpg)
![文章页](docs/post.jpg)
![智能导入](docs/admin-import.jpg)
![识别预览](docs/smart-preview.jpg)
<img src="docs/mobile.jpg" width="320" alt="手机端">

</details>

---

## 一、它是什么

类似 Halo 的自托管博客：前台展示 + 后台写作，但不带插件市场、不带主题系统、不带工作流引擎。

**前台**：首页分页、文章页（目录/上下篇/阅读进度/点赞式浏览量）、标签页、归档、搜索、独立页面、**评论（纯文本 + 审核）**、RSS、Sitemap、robots.txt、404、八种语言切换
**SEO**：每篇输出 canonical / Open Graph / Twitter Card / **Schema.org JSON-LD**（BlogPosting + 绝对地址 + publisher.logo），RSS 与 Sitemap 的开关、条数、是否含全文都在后台控制
**后台**：登录（argon2id + 会话 Cookie）、仪表盘、文章增删改（含**定时发布**）、草稿、独立页面、标签、评论审核、图片上传（自动 WebP / 窄图 srcset）、站点设置、本地快照与 JSON/ZIP 备份导出、程序自更新、改密码、**粘贴即排版**、**旧站一键迁移**（Kite / Hugo / Halo / Hexo / Jekyll / Ghost / WordPress / RSS，只搬内容不搬凭据）、八门语言切换菜单（界面文案中英完整，其余六门回落英文）

## 二、性能是怎么做到的

这不是一句「用了 Rust 所以快」，而是八个具体决定：

| 决定 | 效果 |
| --- | --- |
| **全量内存索引**：启动时把文章读进 `ArcSwap<SiteData>`，请求路径零数据库访问 | 读请求不再触碰磁盘与锁竞争 |
| **无锁页面缓存**：缓存表本身也是 `ArcSwap<HashMap>`，读路径只做一次原子装载 + 一次 FxHash 查找 | 400 并发下没有读写锁争用，无锁自旋 |
| **启动预热**：进程起来后立刻把首页、全部文章页、独立页面渲染并预压缩好 | 第一位访客也是缓存命中，冷启动首字节 0.5 ms |
| **改稿即预热**：写操作重建索引后异步预热，不阻塞保存请求 | 发布瞬间的流量洪峰也不会打穿缓存 |
| **预压缩双份字节**：缓存时就压好 brotli 与 gzip，按 `Accept-Encoding` 直接取 | 省掉每请求的压缩 CPU，命中时几乎是 memcpy |
| **304 协商**：`If-None-Match` 命中直接返回空体 | 回访用户带宽接近 0 |
| **纯 Rust 存储 redb**：MVCC 单文件，无 C 依赖、无连接池 | 写入不阻塞读，二进制可静态分发 |
| **读路径零分配**：首页第一页用 `&'static str` 当缓存键，浏览量用原子计数器而非互斥表 | 每请求少一次堆分配、少一次加锁 |

外加：`lto=fat` + `codegen-units=1` + `panic=unwind`，多线程 tokio 运行时按 CPU 核心数启动，静态资源启动时载入内存并预压缩。响应头里也不再做 `Server-Timing` 的浮点格式化（需要时用 `ONPAPER_TIMING=1` 打开），静态资源只回必要的头。

> `panic` 用 `unwind` 而不是 `abort`：一次请求里的意外只该结束那条连接，而不是让整个进程被信号杀掉、靠 systemd 重启。这条不是理论洁癖——曾经有个摘要截断把中文标点切成半个字符，一次后台粘贴就让整站重启了一轮，`NRestarts` 计数器涨到 14。

### 实测（v0.4.18 · 2 核 Xeon 8269CY / 2GB 内存 / Loopback · 2026-12-05）

固定口径：wrk 只用 1 个线程（避免压测机自己抢满两个核），并发 100，每条路径连跑 3 次 10 秒取中位数。数据是线上库的副本，独立实例、独立端口，压测期间不碰生产。

> 压测时必须把分片限速调到不生效：单 IP 打 50 万次请求，600 次/分钟的全站额度从第 601 次起就全是 429，量到的是「拒绝路径」的速度（那个数字会好看得离谱）。其余配置与线上一致。

| 场景 | 并发 | 吞吐 | p50 | p99 |
| --- | --- | --- | --- | --- |
| 首页（缓存命中 + brotli） | 100 | **52,404 req/s** | 1.53 ms | 5.62 ms |
| 文章页（缓存命中 + brotli） | 100 | **48,447 req/s** | 1.76 ms | 6.07 ms |
| 归档页（缓存命中 + brotli） | 100 | **50,280 req/s** | 1.59 ms | 6.05 ms |
| 搜索页（缓存命中 + brotli） | 100 | **45,993 req/s** | 1.82 ms | 6.32 ms |

体积（同一份数据、单篇约 1.1 万字符）：首页 10.1 KB → brotli 3.1 KB；文章页 10.8 KB → 3.6 KB；归档 9.5 KB → 2.6 KB；搜索结果页 13.3 KB → 4.3 KB。回访走 304，响应体 0 字节。

内存：预热完成后 RSS **28.7 MB**，峰值 31.4 MB；二进制 9.1 MB（`strip = true`）。

> 这台机器是共享 2 vCPU，邻居一忙数字会掉 30% 以上，所以看趋势比看绝对值更靠谱。同口径下 `/healthz`（16 字节 JSON、豁免限速）是 68,924 req/s、p50 1.22 ms —— 与首页的差距主要来自响应体大小（10 KB vs 16 B）和编码协商，不是渲染；命中路径已经没有可省的活了。

限速层是每请求一次分片原子计数 + 线程本地缓存，命中路径上没有锁，上面这组数字已经包含它。

### 历史记录：双语 + 安全头之后的 A/B（v0.2 时期）

上一版之后又做了三件事：限速热路径去掉每请求的全局锁、响应头改成启动时预构建的 `HeaderValue`、页面上多了双语和安全头。为了不拿「感觉更快了」糊弄自己，把改动前的提交单独编译了一份，两个二进制在同一台机器、同一份数据上交替压测：

| 场景 | 改动前 | 改动后 | 结论 |
| --- | --- | --- | --- |
| 首页（identity，c=200） | 49,867 req/s，23.1 µs/req | 50,174 req/s，25.5 µs/req | 吞吐 +0.6%，落在噪声内 |
| 文章页（identity，c=200） | 47,533 req/s，25.9 µs/req | 56,858 req/s，21.4 µs/req | 最好的一轮 +19.6%，重复测只有 +7～10% |
| 首页（gzip） | 44,903 req/s，27.0 µs/req | 58,425 req/s，20.4 µs/req | 最好的一轮 +30%，重复测 +4～8% |
| 素材 CSS | 52,124 req/s，23.5 µs/req | 53,379 req/s，22.7 µs/req | 持平 |

**同一份二进制连测两轮，每请求 CPU 就从 24.9 µs 跳到 28.0 µs**——这台 2 vCPU 是共享的，邻居一忙整体±15%。所以诚实的结论是：**页路径的吞吐提升在 5–10% 量级，但被噪声盖住，不能宣称「快了一倍」**；真正确定的是限速路径不再有每请求的锁（旧实现所有请求抢同一个分片 `Mutex`，新实现是原子计数 + 线程本地 8 项缓存，同一 IP 的第二次请求起完全不进临界区），这在多 IP 高并发下才有体现，单机回环压测看不到。

前端指标（4× CPU + 1.6 Mbps 节流，v0.4.18 实测）：**CLS 0**、LCP 1.76 s（即 FCP，无阻塞渲染资源）、最长任务 61 ms、交互延迟最大 40 ms、DOM 节点 161、首屏传输 3.9 KB（brotli）。语言按钮只占一行、不参与重排，所以没有带来任何布局位移。

### 火焰图：钱花在哪儿

不靠猜。单独编一份带 DWARF 与帧指针的二进制（`CARGO_PROFILE_RELEASE_DEBUG=1 RUSTFLAGS='-C force-frame-pointers=yes'`，注意 `strip` 要关掉，否则 `perf` 连符号都找不到），`perf record -F 199 -g --call-graph dwarf` 采 30 秒，`stackcollapse-perf.pl` + `rustfilt` 还原成可读栈，最后画图：

- 优化前：[docs/perf/flame-before.svg](docs/perf/flame-before.svg)
- 优化后：[docs/perf/flame-after.svg](docs/perf/flame-after.svg)

首页在 200 并发下的自身耗时分布（占全部采样）：

| 位置 | 优化前 | 优化后 | 说明 |
| --- | --- | --- | --- |
| `AppState::clone` | 5.0% | 1.1% | 每个请求 clone 一次状态，原来是 12 个 `Arc` 字段逐个克隆 |
| `drop_glue::<AppState>` | 5.3% | 0.5% | 请求结束时同样 12 次原子减 |
| `malloc` + `cfree` + `realloc` | 5.4% | 5.2% | 主要来自 hyper 的读写缓冲 |
| `clear_page_erms`（内核清零页） | 6.4% | 6.3% | 全在 `write` 系统调用里，是发送缓冲的页分配，不是堆 |
| `shield_middleware`（限速） | 25.4% | 21.5% | 含下游整条链路，自身只有原子计数与线程本地查表 |
| `security_headers` | 19.6% | 18.3% | 12 个静态头逐个插入，名字都是常量 |

**最值得改的一处很反直觉**：不是业务代码，是状态的克隆。12 个字段各自 `Arc::clone` 再各自 drop，一个请求就是 24 次原子操作。把 `AppState` 改成 `AppState(Arc<Inner>)`，克隆变成 1 次原子加，火焰图里那 10.3% 直接掉到 1.6%。

另一处不体现在火焰图、但真实网络里很要命的是 **TCP_NODELAY**：hyper 默认不碰这个选项，一个页面要发十几个小响应，开着 Nagle 每个响应都得等对端 ACK 才发下一段，RTT 30 ms 时首屏就平白多等几十毫秒。改成在监听套接字上 `set_nodelay(true)`（accept 出来的连接会继承），回环压测看不出来，真机才有差别。Go 的 `net/http` 默认就开着，不补上就是白送。

改完用同一份数据、同一端口、新旧二进制交替跑 5 轮（每轮 3 次 8 秒取最好）：

| 轮次 | 新版 req/s | 旧版 req/s | 差值 |
| --- | --- | --- | --- |
| 1 | 43,422 | 39,041 | +11.2% |
| 2 | 42,063 | 37,888 | +11.0% |
| 3 | 40,744 | 38,421 | +6.0% |
| 4 | 43,374 | 36,630 | +18.4% |
| 5 | 39,154 | 37,460 | +4.5% |
| 中位 | **41,752** | **37,888** | **+10.2%** |

p99 同时从 11.3 ms 降到 10.6 ms。这次和上一轮不同：上一轮的改动被机器噪声盖住了，这一轮 5 轮里 4 轮都赢，且赢的幅度和火焰图上少掉的 8.7 个百分点对得上。

### 历史记录：heaptrack 内存剖析（v0.3 时期）

`heaptrack` 挂在同一路负载下（`wrk -t1 -c4 -d12s`，heaptrack 本身会把程序拖慢十倍，所以并发降下来）：

| 指标 | 数值 |
| --- | --- |
| 采样时长 | 58.7 s |
| 分配次数 | 6,472,149 次（110,274 次/秒） |
| 临时分配 | 857,845 次 |
| 峰值堆占用 | 20.80 MB |
| 峰值 RSS（含 heaptrack 开销） | 31.90 MB |
| 全程未释放 | 100.58 KB |

两个结论：

1. **峰值堆的 96% 是一次性的**：`argon2` 计算口令哈希时按参数申请 19.92 MB，只发生 141 次（登录/建号），和请求量无关。也就是说 2 GB 的机器上，这个博客当时的常驻内存只有 16 MB 上下，剩下的都是内核页缓存。（v0.4.18 预热完成后是 28.7 MB：多出来的是页面缓存与静态资源的三份编码副本，随页面数增长，与并发无关。）
2. **没有泄漏**：跑了 6.47M 次分配之后只留下 100 KB，是进程生命周期内的一次性结构。分配次数看着多，但除以请求数约 60～70 次/请求，属于 hyper + axum 的正常水平。

### 历史记录：缓存分片 / singleflight / 八语言的 A/B（v0.4.0 时期）

把改动前的提交单独导出编译（`git archive HEAD` → `/root/before`），两个二进制在同一台机器、同一份数据副本、同一端口**交替**跑；每轮 3 次 8 秒取最好，奇偶轮互换先后顺序抵消机器状态漂移。脚本：`tools/ab_bench.sh`（c200）、`tools/c1_bench.sh`（c1）、`tools/microbench.rs`（热路径微基准）、`tools/mem_bench.sh`（RSS）。

| 场景 | 改动前 | 改动后 | 变化 |
| --- | --- | --- | --- |
| 标签页 `/tag/nodejs` (c=200) | 20,011 req/s · p99 19.80 ms | **48,468 req/s** · p99 9.47 ms | **+142%** |
| 搜索页 `/search?q=rust` (c=200) | 15,496 req/s · p99 25.07 ms | **46,165 req/s** · p99 9.53 ms | **+198%** |
| 首页 `/` (c=200，缓存命中) | 47,035 req/s | 47,258 req/s | +0.5%（噪声内持平） |
| 文章页 (c=200，缓存命中) | 44,923 req/s · p99 9.96 ms | 45,162 req/s · p99 9.75 ms | +0.5%，p99 −2.1% |
| 首页单连接 (c=1) | 24,040 req/s | 23,972 req/s | 持平 |

**为什么前两行能翻倍、后三行不能**：标签页原来在缓存命中之前就遍历全库、为每篇文章构造 `PostCard`（含 `plain_text`），命中也白做一遍；搜索页原来每次请求都全量扫描 + 生成片段。把卡片构造移进 `render::cached` 的闭包、给搜索加有界 LRU 之后，这两条路径从「每请求全量渲染」变成「一次渲染 + 之后纯字节直出」。而首页/文章页本来就是纯缓存命中，本轮没动它的算法，只做了等价改写，所以持平是预期结果，不该报成提升。

热路径微基准（同进程跑改动前后两份实现，2 核服务器上 `rustc -O` 编译）：

| 热路径 | 改动前 | 改动后 | 倍数 |
| --- | --- | --- | --- |
| `plain_text` 折叠链接，2 万个 `[` | 145.6 ms（O(N²)） | 0.115 ms（O(N)） | **1260×** |
| `strip_block` 剥离 1200 个 script 块（3.6 MB） | 217 ms + **2080 MB** 临时分配 | 8.8 ms + 0 | **24.8×** |
| `PageCache::insert` 连续 2000 次写入（512 页缓存） | 199 ms · 复制 302 万条 | 18 ms · 复制 27 万条 | **11.1×** |

前两行同时是安全修复：管理员粘贴一段全是 `[` 的正文、或导入一个含这种正文的 ZIP，旧实现能把 tokio worker 占死；10 MB 的粘贴内容会在循环里产生数十 GB 临时分配。第三行来自 `PageCache` 改 16 分片——原来每次 insert 都 clone 整张表并抢一把全局锁。

另外几处不体现在 QPS 表里、但同样重要：

- **per-key singleflight**：`render::cached` 未命中时先按 key 拿构建锁再双检缓存，改稿/清缓存后涌进来的 N 个请求只有一个真正渲染 + 压缩。单元测试用 32 个线程同时撞一个空缓存，断言 `build` 只被调用 1 次。
- **`AppState::reload()` 整个搬进 `spawn_blocking`**：原来在 async 线程里同步做全量索引重建，写操作期间会拖住读请求。
- **响应头预构建 + `Arc` 借用**：命中时不再做 4 次 `HeaderMap::insert`（改成一次 `HeaderMap::clone` 模板），`data.load_full()` 改成 `load()` 借用，分片索引用首/尾字节 + 长度代替一整轮 FxHash。
- **模板环境按需构建**：八门语言一次性全编译会常驻八份模板 AST，改成 `OnceLock`，预热只建「站点默认 + 英文」两门。
- **Accept-Encoding 的 q 值**：旧写法只要出现过 `br` 就选 br，`gzip;q=1.0, br;q=0.1` 的偏好被无视；现在按 q 取最高，打平才选 br。

内存（20s 首页 + 10s 文章页，c=100，读 `/proc/<pid>/status` 的 `VmHWM`）：

| 指标 | 改动前 | 改动后 |
| --- | --- | --- |
| 启动后 RSS | 14.73 MB | **14.03 MB（−4.8%）** |
| 压测后 RSS | 18.44 MB | **18.04 MB（−2.1%）** |
| 峰值 RSS | 30.36 MB | 30.36 MB（持平） |

文章页不再 `p.clone()` 整篇 `Post`（改借用），索引统一 `Arc<Post>`，收益主要体现在缓存重建期的临时分配；常驻内存的下降主要来自模板环境按需构建。峰值持平，因为 argon2 登录时的 19.92 MB 一次性申请才是峰值来源。

### 历史记录：修掉遗留问题，且吞吐不回退（v0.4.1 时期）

外部复查指出上一版引入 / 遗留了 5 个问题，全部修掉：

| 问题 | 修法 |
| --- | --- |
| 后台语言按钮还在用已删除的 `lang_next`，Lenient 渲染成 `/lang/` → 点击 404 | 前后台统一用 `langs` 数组做八项下拉；后台词条中英完整、其余六门回落英文（README 表述同步精确化，消除「后台八语言」误读） |
| `SearchCache` 没有 `clear()`，改稿后搜索结果一直是旧的直到重启 | 加 `clear()`，`reload_blocking()` 里与 `PageCache` 一起清。端到端验证：缓存 0 结果 → 后台改稿 → 再次搜索立即命中 1 |
| `/views/{id}` 被算进全站限速，浏览器看一篇文章变成 2 个动态请求（600/min 只能看 300 篇） | `rate_exempt()` 豁免这个幂等只读端点。5 次/分钟的实例上连打 20 次全 200，首页第 5 次起才 429 |
| `SearchCache::get()` 每次命中拿全局 `Mutex` 并在 256 个词里线性扫 | 改 16 分片 + `arc_swap` 无锁读 + 片内近似 FIFO 淘汰，读路径 O(1)、零锁、零原子写 |
| singleflight 用 `std::sync::Mutex` 在 async 路径阻塞等待，慢构建会卡住 worker | `render::cached` 保持**同步**（命中路径零 future 开销），只有 miss 时用 `block_in_place` 把「等锁 + 渲染 + 压缩」整体移交 blocking 线程；预热走独立同步入口 `cache_sync` |

**测量噪声基线**：拿**完全相同的二进制**当新旧两边跑，这台 2 vCPU 机器的偏差是 c=1 ±3.4%、c=200 ±4.2%。下面所有差异都落在这个范围里，不构成回退。

| 场景（c=200，多轮均值） | v0.4.0 | 本轮 | 变化 |
| --- | --- | --- | --- |
| 首页 | 44,958 req/s | 44,934 req/s | −0.05%（持平） |
| 文章页 | 43,052 req/s | 43,632 req/s | **+1.3%** |
| 标签页 | 48,982 req/s | 48,436 req/s | −1.1%（持平） |
| 搜索页 | 46,309 req/s | 46,737 req/s | **+0.9%** |

命中路径本来就是纯字节直出，本轮只改了 miss 路径与缓存结构，持平是预期结果；**真正的收益不在 QPS 表里**：

- **搜索缓存读 4.7×**：32 线程 × 2 万次并发读，旧实现 0.197 s、新实现 0.042 s。跑 `cargo test --release search_cache_read_scales -- --nocapture` 可复现，不受机器负载影响。
- **真实浏览器可浏览篇数翻倍**：`/views/{id}` 不再占动态额度，600 次/分钟从「300 篇」回到「600 篇」。wrk 不执行 JS，文章页 QPS 数字原本就不等价于浏览器流量。
- **命中计数去全局争用**：`PageCache` 的 hits 从单个 `AtomicU64` 改成 16 分片，200 并发下不再跨核抢同一条缓存行。
- **miss 不再卡 worker**：`block_in_place` + 同步 `cached`，handler 的 future 状态机保持最小，2 worker 部署下慢构建不会吃掉半个调度器。

内存（同样 20s 首页 + 10s 文章页，c=100）：启动后 RSS 13.92 → **14.05 MB**、压测后 17.36 → **17.49 MB**、峰值 30.41 → 31.39 MB。16 个分片各有自己的 `ArcSwap` 与互斥量，多出约 0.13 MB 固定结构；相对上一轮（14.03 MB）基本持平，没有回退到「八套模板环境全量常驻」。

> 以上几节是当时的对照记录，数字对应各自的版本，不要和最新那组混着看。

> **「数字变小」不是性能下降**：RSS 是**内存占用**，越低越好。上一轮 14.73 → 14.03 MB 是把八套 `minijinja::Environment` 改成 `OnceLock` 按需构建的结果 —— 少常驻了六份模板 AST，同样的内存能多扛并发，这是纯优化。峰值由 argon2 登录时一次性的 19.92 MB 决定，跟缓存结构无关。吞吐看的是 req/s，本轮四条路径均值全部持平或微升。

## 三、目录结构

```
src/
  main.rs       启动、路由表、安全响应头、优雅退出
  model.rs      Post / Settings / User / 模板视图对象
  store.rs      redb 封装、内存索引构建、种子数据
  render.rs     模板环境、页面缓存、压缩、静态资源
  web.rs        前台路由
  admin.rs      后台路由与鉴权
  security.rs   密码哈希、会话、CSRF 双重提交
  guard.rs      全站限速、登录防爆破、Argon2 并发闸门、安全日志
  i18n.rs       八语言词条表、语言判定、后台任务的语言上下文
  i18n_extra.rs 日/韩/西/法/德/俄 六门语言的前台词条（缺词回落英文）
  sanitize.rs   HTML 白名单过滤（含实体解码，防协议绕过）
  archive.rs    自写 ZIP 读写（单条目/总量/条目数三重上限）
  backup.rs     JSON 全量备份与 Markdown ZIP 导入导出
  media.rs      文件头嗅探、图片尺寸探测、懒加载增强
  markdown.rs   Markdown 渲染 + 目录 + 摘要 + 阅读时长
  smart.rs      智能识别：富文本/纯文本 → Markdown，标题摘要标签推断，内联图抽取
  importer.rs   Kite / Hugo / Halo / Hexo / Jekyll / Ghost / WordPress / RSS 一键迁移
  safe.rs       不可信输入的兜底边界（解析 panic 收敛成一次失败）
  seed.rs       首次启动的演示文章
  util.rs       时间与体积格式化
  views.rs      进程内浏览量统计
templates/      minijinja 模板（自动转义）
assets/         CSS / JS（启动时载入内存）
Dockerfile      多阶段构建
docker-compose.yml
deploy/         systemd unit 与一键安装脚本
tools/          压测、渗透、导入测试、性能与截图脚本
.github/        CI：单元测试 + 构建 + 容器冒烟
```

## 四、跑起来

最快的方式是 Docker，一条命令起来：

```bash
git clone https://github.com/q815881722/onpaper.git
cd onpaper
docker compose up -d --build
```

也可以直接拉 CI 构建好的镜像（GitHub Packages，不需要 Docker Hub 账号）：

```bash
docker pull ghcr.io/q815881722/onpaper:latest
docker run -d --name onpaper -p 8080:8080 -v onpaper-data:/data \
  ghcr.io/q815881722/onpaper:latest
```

镜像基于 **Alpine + musl 静态链接**（约 20MB，二进制自包含，不依赖目标机的 loader），
每次 `main` 推送和 `v*` 标签都会自动构建并推送到 `ghcr.io`。

#### 拉不到镜像怎么办

GHCR 的包**默认是私有的**，而「改成公开」这个开关只有包的主人在网页上点得动 ——
GitHub 不允许任何 token 改用户账号下包的可见性（`PATCH /user/packages/...` 一律 404）。
所以有两种用法：

**A. 完全不用管可见性（推荐）**：直接从 Release 下载镜像包，`docker load` 进来。
公开仓库的 Release 附件任何人（含未登录）都能下，且不会过期：

```bash
# 始终指向 main 的最新构建，地址固定，不用跟着版本号改
curl -LO https://github.com/q815881722/onpaper/releases/download/latest/onpaper-image-latest.tar.gz
docker load -i onpaper-image-latest.tar.gz
# load 完镜像名就是 ghcr.io/q815881722/onpaper:latest，不需要 retag
docker run -d --name onpaper -p 8080:8080 -v onpaper-data:/data \
  ghcr.io/q815881722/onpaper:latest
```

想固定某个版本，把文件名换成 `onpaper-image-v0.4.3.tar.gz`、路径里的 `latest`
换成 `v0.4.3` 即可（每个 `v*` 标签的 Release 都会自动附一份，包里同时带
`:v0.4.3` 和 `:latest` 两个 tag）。

**B. 让 `docker pull` 直接可用**：去
`https://github.com/users/<用户名>/packages/container/onpaper/settings`
把 **Visibility** 改成 **Public**（改一次，之后所有推送沿用）。

> 只想自己用、不想公开也完全可以：`docker login ghcr.io -u <用户名>`（用带
> `read:packages` 的 PAT）之后就能拉私有包。

打开 `http://localhost:8080`，后台在 `/admin`。

### 4.1 在 1Panel / 群晖 / Portainer 里部署

完整步骤见 **[docs/1panel.md](docs/1panel.md)**，这里只给结论：

| 方式 | 需要什么 | 适合 |
| --- | --- | --- |
| **导入镜像包** | 浏览器能打开 GitHub Releases | 最省事，零配置 |
| **从 GHCR 拉** | 一个带 `read:packages` 的 PAT，填进 1Panel 的镜像仓库 | 想跟着 `latest` 自动更新 |

两条路都能用，GHCR 的包**不需要改成公开**——私有包配个只读 token 就能拉。

> **管理员账号默认是 `admin` / `admin`**（按可预期默认值的要求），首次启动会
> 把账号与密码写进 `/data/initial-admin.txt`，同时打印在日志里。
> **公网部署请务必在 `.env` 里设置 `ONPAPER_ADMIN_PASS` 成强密码**——
> `admin/admin` 是扫描器第一批尝试的凭据，几分钟内就会被撞到。
> 该变量只在数据库还没有管理员时生效；已有库想一次性切回默认口令，
> 临时设 `ONPAPER_RESET_ADMIN_PASS=1` 启动一次，之后立刻改回 `0`。

不用 Docker 就直接编译：

```bash
cargo build --release
./target/release/onpaper
```

默认监听 `0.0.0.0:8080`，数据写入 `./data`。

首次启动会：
1. 建库并写入几篇演示文章
2. 创建管理员账号 `admin`
3. 密码取 `ONPAPER_ADMIN_PASS`；没设就是 `admin`，写入 `data/initial-admin.txt` 并在日志里警告

后台地址：`http://<host>:8080/admin`

## 五、环境变量

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `ONPAPER_ADDR` | `0.0.0.0:8080` | 监听地址 |
| `ONPAPER_DATA` | `./data` | 数据与上传目录 |
| `ONPAPER_BASE_URL` | 空 | 对外站点地址（RSS/Sitemap 的绝对链接），后台「站点地址」优先。**留空则输出相对路径**——默认值绝不取监听地址，否则等于把源站坐标写进订阅文件 |
| `ONPAPER_ADMIN_USER` | `admin` | 首次启动创建的管理员用户名 |
| `ONPAPER_ADMIN_PASS` | `admin` | 首次启动创建的管理员密码；公网务必覆盖 |
| `ONPAPER_RESET_ADMIN_PASS` | 关闭 | 一次性：把已有管理员密码重置成上面这个口令。启动一次后立刻关掉 |
| `ONPAPER_AUTO_RESTART` | 关闭 | 后台安装更新后优雅退出，交给 systemd / Docker 的重启策略拉起新版本 |
| `ONPAPER_RESTART_CMD` | 空 | 兜底的自定义重启 shell 命令，与 AUTO_RESTART 二选一 |
| `ONPAPER_UPDATE_REPO` | `q815881722/onpaper` | 后台「检查新版本」读取的 GitHub 仓库 |
| `ONPAPER_UPDATE_ALLOW_UNSIGNED` | 关闭 | 允许安装未签名更新包。只给自建构建用；公网部署不要开 |
| `ONPAPER_WORKERS` | CPU 核心数 | tokio 工作线程数 |
| `ONPAPER_TIMING` | 关闭 | 设为 1 时在响应头返回 `Server-Timing`（默认关闭，省掉每请求的浮点格式化） |
| `ONPAPER_TRUST_PROXY` | 关闭 | 信任 `X-Forwarded-For`，仅在反向代理后面才开 |
| `ONPAPER_TRUSTED_HOPS` | `1` | 前面有几层反代。XFF 自右向左数第 N 个才是真实客户端；CDN + Nginx 这种两层就设 `2` |
| `ONPAPER_SECURE` | 自动 | 设为 1 时给 Cookie 加 `Secure`、响应加 HSTS。HTTPS 在反向代理上终止、`ONPAPER_BASE_URL` 又是空的时候需要显式打开 |
| `ONPAPER_RATE_DYNAMIC` | `600` | 每 IP 每分钟动态请求上限（本机压测时可临时调高） |
| `ONPAPER_RATE_ASSETS` | `2400` | 每 IP 每分钟静态/媒体请求上限（视频拖动会连发 Range） |
| `ONPAPER_RATE_SEARCH` | `30` | 每 IP 每分钟搜索上限，网页 `/search` 与 `/api/v1/search` 共用同一份计数（只在缓存未命中时计） |
| `ONPAPER_RATE_COMMENTS` | `120` | 每 (IP, 文章) 每分钟评论列表上限 |
| `ONPAPER_RATE_COMMENTS_SUBMIT` | `5` | 每 IP 每 10 分钟评论提交上限；跑端到端翻页测试时才需要调大 |
| `RUST_LOG` | `onpaper=info` | 日志级别；安全事件用 `target: "security"`，可单独过滤 |

### 后台程序更新（设置 → 程序更新）

点「检查新版本」会从 GitHub Release 找最新包，一键下载安装；也可以本地打包后上传：

```bash
cargo build --release
python3 tools/make_update_zip.py --binary ./target/release/onpaper
```

**更新包必须带签名。** 后台自更新是这个程序里唯一「不碰服务器也能拿到 root」
的入口——只要有人能把 Release 附件换成自己的二进制，一次自动更新就是远程命令执行。
所以包里带 `MANIFEST`（逐文件 sha256）与 `MANIFEST.sig`（对清单的 Ed25519 签名），
公钥编译在二进制里（`src/updater.rs` 的 `UPDATE_PUBKEY_HEX`），私钥只在发布者机器上
（`~/.onpaper/update.key`）。服务端先验签、再逐文件比对哈希，任何一项不符直接拒绝，
连解包都不会发生。

自建构建没有官方私钥时，打包加 `--unsigned`，并在启动环境里设
`ONPAPER_UPDATE_ALLOW_UNSIGNED=1` 显式放行（默认关）。

只接受 `VERSION` / 二进制 / `templates/**` / `assets/**` 的 zip：不执行包内代码、
不覆盖 `data/`（文章、数据库、会话）。安装前自动备份，可一键回滚；装完优雅退出，
由 `ONPAPER_AUTO_RESTART=1` 配合 systemd `Restart=always` 或 Docker
`restart: unless-stopped` 自动拉起。完整步骤见 [docs/1panel.md](docs/1panel.md#更新)。

## 六、部署

### 6.1 Docker（推荐）

多阶段构建：`rust:1.100-slim-bookworm` **交叉编译到 `x86_64-unknown-linux-musl`**，
`alpine:3.21` 运行。产物是真正自包含的静态二进制（`file` 报 `statically linked`，
构建期有断言把关），镜像约 20MB（原来基于 debian-slim 是 80MB 起）。
容器以 UID `10001` 非 root 运行，带 `HEALTHCHECK`（用 busybox 的 `wget`，不装 curl）。

> 为什么不在 `rust:alpine` 里直接编：proc-macro 必须是 dylib，而 musl target
> 不支持 dylib crate type，会报 `cannot produce proc-macro ... does not support
> these crate types`。交叉编译时 proc-macro 按宿主 gnu 构建，只有最终产物落到
> musl，两个目标都不将就。另外 `+crt-static` 要配 `relocation-model=static`
> 才生效，否则 PIE 仍会写进 interpreter。

```bash
docker compose up -d --build     # 首次启动
docker compose logs -f           # 看日志
docker compose ps                # 看健康状态（healthy 才算起来）
docker compose down              # 停止，数据仍在卷里
```

| 项目 | 值 |
| --- | --- |
| 管理员 | `admin` / `admin`（默认值，公网务必改）；账号与密码写在 `/data/initial-admin.txt` |
| 端口 | 宿主机 `8080` → 容器 `8080`，改 `.env` 里的 `ONPAPER_PORT` |
| 数据卷 | 命名卷 `onpaper-data` → 容器 `/data`（redb 数据库 + `uploads/`） |
| 配置 | 复制 `.env.example` 为 `.env`，改端口/密码/站点地址 |
| 镜像来源 | `ghcr.io/q815881722/onpaper`（GitHub Packages，不用 Docker Hub） |

不用 compose 也可以直接跑：

```bash
docker run -d --name onpaper --restart unless-stopped \
  -p 8080:8080 \
  -v onpaper-data:/data \
  -e ONPAPER_BASE_URL=http://localhost:8080 \
  ghcr.io/q815881722/onpaper:latest
# 密码看这里：
docker logs onpaper | grep 初始密码
```

**备份**只需要备份卷（或卷里的 `/data`）：

```bash
docker run --rm -v onpaper-data:/data -v "$PWD":/backup alpine \
  tar czf /backup/onpaper-$(date +%F).tar.gz -C /data .
```

**升级**：`git pull && docker compose up -d --build`，数据目录不受影响。

> 放在 Nginx / Caddy 后面时，把 `.env` 里的 `ONPAPER_TRUST_PROXY` 设为 `1`，否则限速看到的是反代 IP，会把所有访客算成同一个人。
> 用 HTTPS 时把 `ONPAPER_BASE_URL` 设为 `https://你的域名`，会话 Cookie 会自动加 `Secure`。

### 6.2 直接部署（systemd）

```bash
git clone https://github.com/q815881722/onpaper.git /opt/onpaper && cd /opt/onpaper
cargo build --release
install -m755 target/release/onpaper /usr/local/bin/onpaper
mkdir -p /var/lib/onpaper
cp deploy/onpaper.service /etc/systemd/system/
systemctl daemon-reload && systemctl enable --now onpaper
```

也可以直接跑 `sudo ./deploy/install.sh https://你的域名` 一步装好（会建独立用户、写 unit、启动服务）。

Nginx 反代示例：

```nginx
location / {
    proxy_pass http://127.0.0.1:8080;
    proxy_http_version 1.1;
    proxy_set_header Host $host;
    # 用 $remote_addr，不要用 $proxy_add_x_forwarded_for。
    # 后者是「追加」：访客自己发的 X-Forwarded-For 会被原样带上，
    # 他随手写一个假地址就能让限速和登录封禁全部失效。
    proxy_set_header X-Forwarded-For $remote_addr;
    proxy_set_header X-Forwarded-Proto $scheme;
}
```

> 带 `X-Forwarded-For` 时，OnPaper 取的是**自右向左第一个**地址（也就是直连你的
> 那一跳写进去的真实地址），不是最左边那条。如果前面有两层反代（例如 CDN + Nginx），
> 把 `ONPAPER_TRUSTED_HOPS` 设成 `2`；再多就依次加一。

> 站点用 HTTPS 时把 `ONPAPER_BASE_URL` 设为 `https://你的域名`，会话 Cookie 会自动加上 `Secure`。

## 七、八种语言（默认中文，可自己选）

前台支持 **中文（默认）、English、日本語、한국어、Español、Français、Deutsch、Русский** 八种，导航右上角的下拉菜单任选，选择写进 Cookie 记一年。后台 `/admin/settings` 可以把站点默认语言设成其中任意一种。

**默认中文**：没有 Cookie 的新访客一律先看到中文；站长的设置只对「第一次来、还没手动选过」的人生效。

**判定顺序**：`op_lang` Cookie → 站点默认语言，**不读 `Accept-Language`**。刻意如此：按浏览器语言自动切会让站长的选择失效（英文系统的中文访客会看到英文）。

**优先级与保存**：访客的 Cookie 高于站点默认；站长改默认语言时，保存响应会顺手把自己的 Cookie 同步成新值，避免「改完自己看不到变化」。

**前台与后台的覆盖范围要说清楚**：访客看得到的页面（导航、首页、文章、归档、标签、搜索、404、限速页、登录失败提示、日期）八门语言**全部译完**；后台管理界面的 `admin.*` 词条只有中文与英文两套，其余六门缺词自动回落英文，不会出现占位符。这是刻意取舍：后台只有站长自己看，197 条表单/提示全译六遍的维护成本远高于收益。但**切换菜单在前后台都是完整的八门**，站长在后台点选任意一门后，Cookie 立即生效、前台马上跟着变。

实现上的几个决定：

| 决定 | 原因 |
| --- | --- |
| 中英词条成对维护在 `i18n.rs`，其余六门前台词条在 `i18n_extra.rs` | 只给访客看得到的部分做全译；后台缺词回落英文，测试会断言前台词条八门一一对应 |
| 每门语言一套 `minijinja::Environment`，模板里只写 `t('nav.posts')` | 语言在编译模板时绑定，渲染时零查表；八套环境用 `OnceLock` 按需构建，不常驻八份 AST |
| 缓存键带语言后缀（`index:1:ja`） | 每门语言各存一份预压缩字节，切换语言仍是缓存命中；高频键用 `Cow` 省掉堆分配 |
| 后台用 `tokio::task_local!` 传语言 | 十几个 handler 不用各自加参数，登录页这种未鉴权页面也能正确显示 |
| 日期按语言格式化（`fmt_date(ts, lang)`） | 中文「2026 年 12 月 2 日」、英文 `Dec 2, 2026`、日文 `2026年12月2日`、韩文 `2026년 12월 2일`…… 登录失败、429、静态 404 也全部走词表 |

`cargo test` 会断言中英文词条成对非空、前台词条八门覆盖完整，并覆盖 q 值协商、CSRF 会话绑定、XFF 可信跳数等回归。

本轮补掉的翻译漏洞：英文界面日期仍输出中文、登录失败/限速页/静态 404 写死中文、改默认语言后站长自己看不到变化、站点地址/页脚/语言三处缺说明。



## 八、智能识别与一键迁移

后台 `/admin/import` 有两个入口，都走同一套识别引擎（`smart.rs`）：

**智能粘贴**：把公众号文章、Word 文档、网页正文整段 Ctrl+V 进来，直接出成稿。
**一键迁移**：拖入旧站导出的 ZIP / JSON / XML，自动认平台、批量入库。

### 粘贴时它做对了什么

| 输入 | 处理 |
| --- | --- |
| 带格式的富文本（公众号 / Word / 网页） | 自写标签状态机转 Markdown：标题、段落、加粗斜体删除线、链接、引用、有序无序列表、表格、代码块、图片 |
| Markdown | 识别后归一化：补齐空行、折叠中文之间的多余空格、把重复的一级标题降级 |
| 无格式纯文本 | 首行短且无标点 → 当标题；其余按空行切段，列表符号保留 |
| `data:` 内联图片 | 抽出来验真实类型 → 落盘改名 → 换成站内链接，占位符不残留 |

自动推断标题（frontmatter > `<title>` > 首个 H1 > 首个短行）、摘要（`meta description` > 正文首 90 字）、标签（frontmatter / `meta keywords` / 文末「标签：」）。`<script>` `<style>` `<iframe>` `<svg>` `<object>` 与所有 `on*` 事件属性在转换阶段就被剥掉，正文再走一遍 `markdown::render` + `sanitize` 做双保险；文末「点个在看」「长按识别二维码」这类公众号模板尾巴会被识别并删除。

编辑器里也有：工具栏「智能整理」一键重排当前正文，粘贴富文本时前端只拦 `text/html`（纯文本走原生粘贴，零延迟），失败自动回退。

### 认得出的平台

| 平台 | 判定依据 | 备注 |
| --- | --- | --- |
| Kite | ZIP 内有 `kite.yaml` / `kite.yml` | 读 `content/**/*.md` 的 YAML frontmatter；`content/pages/` 进独立页面；`status: scheduled` 落成草稿；同目录图片（page bundle）自动展开引用；`kite.yaml` 的 `site.title` / `description` / `language` 一并带过来 |
| Hugo | ZIP 内有 `config.toml` / `hugo.toml` / `content/` | TOML frontmatter（`+++`），短代码剥离 |
| Halo | `site.json` 或 `posts/` 目录；JSON 备份的 `posts` 数组 | 兼容 `originalContent` 与草稿状态 |
| Hexo | `source/_posts/` | YAML frontmatter，`<!-- more -->` 之前作摘要 |
| Jekyll | `_posts/` | 文件名 `2024-05-06-slug.md` 拆日期与 slug |
| Ghost | JSON 里递归找 `posts` 数组（`db` 字段） | 秒/毫秒时间戳都能认 |
| WordPress | WXR 的 `wp:post_type` | 跳过 `attachment` / `nav_menu_item` / `revision`，CDATA 正文转 Markdown |
| RSS / Atom | `<item>` / `<entry>` | `link href` 与 `<category>` 都读 |
| 本机 | `backup.rs` 导出的全量 JSON | 原样往返 |

`tags` 与 `categories` 会合并进标签（Kite、Hugo 都分两个字段写，只取其一等于丢一半信息）。

### 只搬内容，不搬凭据

备份包里跟内容无关的东西一律不读：Kite 的 `.kite/secrets/account.json`（用户名 + 口令摘要）、`.git/config` 里带 token 的远程地址、`id_rsa` / `*.pem` / `*.key` 私钥、`wp-config.php` 里的数据库口令、`.env` 系列。导入完成后会在提示里写「已跳过 N 个凭据 / 私钥文件」，新站的账号仍然要在新站单独设置。

过滤在 `importer::is_secret_path`，对所有格式生效（不只 Kite）：`/.git/`、`/.kite/secrets/`、`/.ssh/`、`/.gnupg/`、`/.aws/`、`/.kube/`、`/.docker/`、`/secrets/` 这些目录，`.env*`、`id_*`、`credentials*`、`wp-config.php`、`*.pem`、`*.key`、`*.p12`、`*.pfx`、`*.kdbx` 这些文件名，命中即跳过，连内存都不进。

frontmatter 解析是共享底座（`backup::split_frontmatter`）：YAML 的 `|` `>` 多行、`- ` 列表、TOML 的 `=` 与行内 `#` 注释、`publishDate` / `lastmod` / `permalink` / `uri` 这些别名字段都照顾到了。

### 媒体文件怎么搬

ZIP 里的图片按真实文件头校验类型（不信扩展名），写入 `uploads/import-YYYYMMDD/<名字>-<hash>.<ext>`，同名不同内容靠 hash 区分、同内容不重复落盘。链接重写覆盖 Markdown 的 `](...)` 和 HTML 的 `<img src="...">`，映射表同时登记「ZIP 内完整路径」「去掉 `static/` `content/` 等前缀的路径」「唯一的 basename」「逐层剥 `../` 后的路径」四种形态，所以 `../../images/a.png`、`/uploads/a.png`、`a.png` 都能对上。

上传路径一律由 `ascii_stem` + hash 重命名，`../../evil.png` 里的目录段在写盘前就被丢掉——测试里专门验证了站点根目录不会出现这个文件。

### 布局稳定与交互响应

| 指标 | 首页 | 归档 | 文章页 | 移动端 + 4× CPU + 1.6 Mbps |
| --- | --- | --- | --- | --- |
| CLS | **0** | **0** | **0** | **0** |
| LCP | 1.34 s | 1.09 s | 1.21 s | 1.54 s |
| 长任务 | 0 | 0 | 0 | 1 个 / 57 ms |
| 交互（点击到下一帧绘制） | 66 ms | 65 ms | 66 ms | 69 ms |

手段都不玄：`scrollbar-gutter: stable` 让滚动条出现时不再挤动版心；首屏以下的卡片用 `content-visibility: auto` + `contain-intrinsic-size` 预留准确高度；标题 `text-wrap: balance`、正文 `text-wrap: pretty`；图片容器先给底色，避免解码后闪一下;悬停预取用 70 ms 防抖 + `rel=prefetch`，`saveData` 或 2G 网络下自动关闭;预览请求带 `AbortController`，旧请求返回也不会覆盖新内容;灯箱改成事件委托，不再给每张图绑监听。按钮的悬停增亮从 `filter: brightness()` 换成一层 `opacity` 叠层——前者每次悬停都要重新栅格化。

## 九、安全加固

| 攻击面 | 防御 |
| --- | --- |
| 口令爆破 | IP / 账号 / 全局三维度失败计数，超限封禁 15 分钟并回 `Retry-After`；用户名不存在也跑一次等价 Argon2，消除账号枚举的时序差 |
| 内存放大 | Argon2 校验并发闸门（最多 2 个，约 38MB 峰值）；上传 512MB、导入 64MB、正文 4MB、搜索词 64 字，全部在流式读取时卡上限 |
| 解压炸弹 | ZIP 单条目 64MB、整包 256MB、最多 4096 个条目；deflate 用 `take()` 限流，不信任目录里声明的长度 |
| XSS | 自写 HTML 白名单，先还原 HTML 实体再判协议，拒绝 `javascript:` / `data:text/html` / `data:image/svg+xml`；SVG 上传后强制附件下载并加 `sandbox` CSP |
| 反向标签劫持 | `target="_blank"` 时由服务端重写 `rel`：用户自己写的 `rel="opener"` 会被剔掉，`noopener noreferrer` 只出现一次（重复 `rel` 浏览器只认第一个，等于把防护顶掉）；`_BLANK` 这种大小写变体同样识别 |
| URL 走私 | `srcset` 按候逐个校验协议（整串只看开头会被第二个候选绕过）；`formaction` / `srcdoc` / `dynsrc` / `lowsrc` / `ping` 这类「换个标签就变成脚本或外链」的属性统一进黑名单 |
| 开放重定向 | 语言切换只接受站内路径，`//host`、`/\host`、`\host`、带 CR/LF 的 Referer 全部回首页 |
| 响应头 | CSP 不含 `unsafe-inline`（内联样式已全部换成 class，错误页也改成外置 `error.css`）；`frame-src 'none'`、`base-uri 'none'`、`object-src 'none'`；文档加 `Cross-Origin-Resource-Policy: same-origin`，媒体文件不加（否则 RSS 阅读器与外站引用会挂） |
| 缓存投毒 | 页面按语言分区，HTML 响应带 `Vary: Accept-Encoding, Cookie`，共享缓存不会把中文页喂给英文用户 |
| CSRF | 所有写操作校验令牌，且令牌**绑定会话**（`op_session` 里的 `csrf` 字段）：能往父域投毒 `op_csrf` 的子域也拿不到 HttpOnly 会话，双提交不再成立。登录响应下发的就是会话里那一个值；上传额外接受 `X-CSRF-Token` |
| CC / 扫目录 | 分片计数全站限速，IPv6 按 /64 聚合；静态资源单独一档，被拦请求在最外层直接返回，不进渲染逻辑 |
| 读放大 | 全站限速之外再给三条独立额度：评论列表按 **(IP, 文章)** 分桶（而不是纯 IP，避免校园网 / CGNAT 后面几十个读者互相挤掉额度）、评论提交 10 分钟 5 条、搜索 30 次/分钟（搜索是唯一会让缓存 miss 的全库扫描）。评论读取走 `(post_id, created_at)` 前缀索引并**倒序只取这一页**：单篇攒到几千条也只读 300 行，页面底部（列表顶上）带「加载更早的评论」游标翻页 |
| 会话 | 令牌固定 64 位十六进制，格式非法直接拒；`HttpOnly` 会话 Cookie，改密码后踢掉该账号其它会话 |
| 目录穿越 | 上传、媒体删除、快照下载统一走 `safe_rel_path` / `safe_snapshot_name`；上传文件名由服务端随机生成 |
| 信息泄露 | 公开 `/healthz` 只回 `{"status":"ok"}`（不再带运行时长）；后台页面 `noindex`；错误页转义动态文案、不引内联样式；默认不发 `Server-Timing`；响应里没有 `Server` / `X-Powered-By` |
| 源站地址泄露 | RSS、Sitemap、robots.txt 里的绝对链接只认后台配置的「站点地址」或 `ONPAPER_BASE_URL`，**绝不回落到监听地址**；两者都没配时输出站内相对路径，宁可不合规也不把内网坐标写出去。后台填成裸 IP 会当场告警 |
| 转发头伪造 | `ONPAPER_TRUST_PROXY` 默认关闭；开启后按 `ONPAPER_TRUSTED_HOPS` **自右向左**数第 N 跳取真实 IP（Nginx 的 `$proxy_add_x_forwarded_for` 是追加，取最左等于把限速开关交给对手）。IPv4-mapped IPv6 归一后再计数 |
| PDF / SVG 内联 | `Content-Disposition` 只允许写一次：PDF 与 SVG 强制 `attachment`，SVG 另加 `sandbox` CSP。早先后写的 `inline` 把前面的 `attachment; filename=...` 覆盖了，PDF 一直内联打开 |
| 解析层 CPU DoS | `plain_text` 的链接折叠改一趟线性扫描（大量 `[` 从 O(N²) 降 O(N)）；`strip_block` 不再在循环里对剩余全文反复 `to_ascii_lowercase()`，10MB 粘贴不再产生数十 GB 临时分配 |
| 导入字符边界 | 日期前缀先按 ASCII 字节判断再切片，非 UTF-8 边界不会让整批导入 panic |
| 全局登录闸门 | 只有「某个 IP 恰好耗尽自己的配额」才给全局计数加一；80 个**不同来源**各自耗尽配额才触发 60 秒冷却。旧写法每次失败都加一，对手用 80 次随机失败就能把全站登录锁死 |
| 浏览量端点被误限速 | `/views/{id}` 是文章页附带的第二个只读请求，豁免全站限速（规则抽成 `rate_exempt()` 并单测）。否则默认额度下每篇文章要花两次动态请求，可浏览篇数直接砍半 |
| 搜索缓存改稿后不刷新 | `reload_blocking()` 同时清 `PageCache` 与 `SearchCache`，`/admin/cache/clear` 走同一条路径；`cargo test` 断言 `clear()` 清空所有分片、且 1000 个随机词刷不穿容量上限 |
| 后台语言入口 | 前后台共用 `langs` 数组渲染八项下拉，`href` 永远带完整语言码；Lenient 模式下不再出现 `/lang/` 这种点进去必然 404 的空链接 |
| 恶意导入包 | 识别失败的包只回一句「结构异常」；ZIP 条目数/总量/单文件三重上限；解压时 `take()` 限流，不信目录声明长度 |
| 解析层崩溃 | 富文本、备份包、智能识别的纯同步解析全部跑在 `safe::guarded` 里，`panic` 被收敛成一次普通失败（400 + 提示），不会掐断连接、更不会带走进程 |

回归测试：

```bash
# 63 项：篡改会话 / CSRF / XSS / SSTI / 注入 / 头注入 / 请求走私 / 上传多态 / 目录穿越 / 爆破 / 限速 / 信息泄露
# 2026-12-05 对 v0.4.18 线上实例复测：63/63 通过
PENTEST_HOST=你的域名 python tools/pentest.py
# 线上复测可跳过会消耗额度的爆破与限速段
PENTEST_HOST=你的域名 PENTEST_SKIP=J,K python tools/pentest.py

# 48 项：Kite / Hugo / Halo / Hexo / Ghost / WordPress / RSS 导入 + ZIP 穿越 + 智能粘贴
# 2026-12-05 对 v0.4.18 独立实例复测：48/48 通过
IMPORT_HOST=你的域名 IMPORT_PASS=后台密码 python tools/test_import.py

# 前端指标：CLS / LCP / 长任务 / 交互延迟（--mobile --throttle 走 4× CPU + 1.6 Mbps）
python tools/perf.py --path=/ --mobile --throttle

cargo test --release                            # 130 个单元测试（XSS / 跳转 / ZIP / 备份 / 识别 / 压缩协商 / 词表与模板用词 / singleflight / XFF / 会话编解码 / 搜索缓存 / 限速与分桶 / 评论索引与分页 / 目录与程序替换 / 更新包验签 / 浏览量去重 / 结构化数据）
```

> 爆破与限速测试会消耗来源 IP 的计数额度，跑完重启一次服务即可清空内存中的计数。

## 十、几个设计取舍

- **不用 SQLite**：目标机可能没有 C 编译器；redb 纯 Rust，`cargo build` 无需任何系统依赖。代价是没有 SQL，查询逻辑写在 Rust 里（对博客足够）。
- **不用 ORM/连接池**：读全在内存，写只有后台操作，连接池是多余的一层。
- **不用前端框架**：全站两个 JS 文件，共约 200 行，无构建步骤。
- **页面缓存用全量清空**：文章数在千级时清空成本可忽略，换来绝对的一致性。
- **评论是纯文本 + 默认审核**：不渲染 HTML、不支持 Markdown 嵌套、不做头像与楼层，正文按纯文本存与显示（前端用 `textContent` 写入）。换来的是评论功能不给 XSS 和 CSP 开任何新口子，写入量也只有提交那一下。列表按 `(文章, 时间, id)` 前缀索引倒序取页，一页 300 条，更早的靠游标继续加载 —— 既不扫描全表，也不会让新评论被老评论挤掉。

## 十一、已知限制

- 单机单进程（没有多副本同步），适合个人博客与中小团队站点
- Markdown 不支持数学公式与嵌套列表（pulldown-cmark 的常见子集）
- 图片上传会做格式与体积校验，≥60KB 时自动转 WebP（JPEG 走 q82，PNG 只在不掉画质的前提下替换），并额外生成 `-w960` 窄图供 `srcset`；不做裁剪、滤镜与水印
- 没有全文倒排索引，搜索是内存线性扫描（万级文章仍是毫秒级）
- 迁移只搬正文、标签、时间、状态与图片；主题模板、菜单、评论、插件配置不迁移（各家格式差异太大，强行映射反而失真）
- 智能识别面向「正文」，粘整页 HTML 时导航栏、侧边栏、页脚可能被一并带进来，需要在预览里手动删两段
