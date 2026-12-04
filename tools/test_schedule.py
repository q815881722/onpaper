#!/usr/bin/env python
"""定时发布端到端验证：登录 -> 读表单 -> 存未来时间 -> 回读 -> 前台可见性。

用法：python tools/test_schedule.py [slug]
环境变量：BLOG_BASE / BLOG_USER / BLOG_PASS
"""
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

BASE = os.environ.get("BLOG_BASE", "http://82.158.91.178:18080")
USER = os.environ.get("BLOG_USER", "admin")
PASS = os.environ.get("BLOG_PASS", "admin")
SLUG = sys.argv[1] if len(sys.argv) > 1 else "schedule-test"


def open_req(req, jar):
    return urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar)).open(req, timeout=20)


def main() -> int:
    import http.cookiejar

    jar = http.cookiejar.CookieJar()
    op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))

    body = urllib.parse.urlencode({"username": USER, "password": PASS}).encode()
    r = op.open(urllib.request.Request(f"{BASE}/admin/login", data=body), timeout=20)
    print("login:", r.status, r.url)
    if "/admin/login" in r.url:
        print("登录失败")
        return 1

    # 找到文章
    page = op.open(f"{BASE}/admin/posts", timeout=20).read().decode()
    m = re.search(r"/admin/posts/([a-z0-9]+)/edit", page)
    if not m:
        print("后台列表里找不到可编辑文章")
        return 1
    post_id = m.group(1)
    edit_url = f"{BASE}/admin/posts/{post_id}/edit"
    html = op.open(edit_url, timeout=20).read().decode()
    print("edit:", edit_url, "len", len(html))

    def field(name):
        m = re.search(rf'name="{name}"[^>]*value="([^"]*)"', html)
        if m is None:
            m = re.search(rf'value="([^"]*)"[^>]*name="{name}"', html)
        return m.group(1) if m else None

    for f in ("title", "slug", "status", "kind", "published_at"):
        print("   表单 %-13s = %r" % (f, field(f)))

    csrf = field("_csrf") or ""
    if not csrf:
        m = re.search(r'name="_csrf"\s+value="([^"]+)"', html)
        csrf = m.group(1) if m else ""
    if not csrf:
        print("!! 表单里没有 _csrf")
        return 1

    # 只在目标 slug 上动手，避免误改别的文章
    cur_slug = field("slug") or ""
    if cur_slug != SLUG:
        print(f"!! 首篇文章 slug 是 {cur_slug}，不是 {SLUG}；为避免误改，退出")
        return 2

    # 未来时间：服务器当前 UTC + 10h，按 +8 解析 => 本地时间 +2h
    naive = time.strftime("%Y-%m-%dT%H:%M", time.gmtime(time.time() + 10 * 3600))
    print("目标 published_at(naive, +8 语义) =", naive)

    body = urllib.parse.urlencode(
        {
            "_csrf": csrf,
            "id": post_id,
            "title": field("title") or "",
            "slug": cur_slug,
            "kind": field("kind") or "post",
            "status": "published",
            "tags": field("tags") or "",
            "lead": field("lead") or "",
            "excerpt": field("excerpt") or "",
            "published_at": naive,
            "content": urllib.parse.unquote(re.search(r'name="content"[^>]*>([\s\S]*?)</textarea>', html).group(1)) if re.search(r'name="content"[^>]*>([\s\S]*?)</textarea>', html) else "定时测试",
        }
    ).encode()
    r = op.open(urllib.request.Request(f"{BASE}/admin/posts/save", data=body), timeout=20)
    print("save:", r.status, r.url)

    # 回读表单
    html2 = op.open(edit_url, timeout=20).read().decode()
    m = re.search(r'name="published_at"[^>]*value="([^"]*)"', html2)
    stored = m.group(1) if m else None
    print("回读 published_at =", repr(stored), "一致" if stored == naive else "!! 不一致")

    # 前台 / API 可见性
    for path in (f"/post/{SLUG}", f"/api/v1/posts/{SLUG}", "/api/v1/posts?per_page=50"):
        try:
            rr = urllib.request.urlopen(BASE + path, timeout=20)
            txt = rr.read().decode(errors="replace")
            listed = ("schedule-test" in txt) if path.startswith("/api/v1/posts?") else None
            print(f"{path}: {rr.status}" + (f" 含 schedule-test={listed}" if listed is not None else ""))
        except urllib.error.HTTPError as e:
            print(f"{path}: {e.code}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
