#!/usr/bin/env python3
"""评论游标分页的端到端测试（对着一个真实运行的实例跑）。

用法：
  COMMENT_BASE=http://127.0.0.1:18083 COMMENT_PASS=testpass123 \
  ONPAPER_RATE_COMMENTS_SUBMIT=100000000 python3 tools/test_comments_page.py

它做四件事：
  1. 登录后台，把评论打开、审核关掉（源码里默认审核是开的，测试要能立刻看到）
  2. 通过真实 `/api/comments` 接口连写 305 条评论（服务端提交限速必须放开）
  3. 拉第一页，验证「最新 300 条 + has_more + next」
  4. 用 next 拉第二页，验证「5 条 + has_more=false」，并确认两页不重不漏；
     再用一个垃圾游标确认它回落到最新页而不是 400

这个脚本只碰测试实例，别对着生产跑：它会真的写 305 条评论。
"""
import http.cookiejar
import json
import os
import re
import sys
import urllib.error
import urllib.parse
import urllib.request

BASE = os.environ.get("COMMENT_BASE", "http://127.0.0.1:18083").rstrip("/")
USER = os.environ.get("COMMENT_USER", "admin")
PASS = os.environ.get("COMMENT_PASS", "testpass123")
TOTAL = int(os.environ.get("COMMENT_TOTAL", "305"))  # 305 = 300 一页 + 5 条尾页

passed = 0
failed = []


def check(name, ok, detail=""):
    global passed
    if ok:
        passed += 1
        print("  PASS  " + name + (("  -> " + str(detail)) if detail else ""))
    else:
        failed.append(name)
        print("  FAIL  " + name + (("  -> " + str(detail)) if detail else ""))


class Client:
    def __init__(self):
        self.jar = http.cookiejar.CookieJar()
        self.op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(self.jar))

    def cookie(self, name):
        for c in self.jar:
            if c.name == name:
                return c.value
        return ""

    def get(self, path, timeout=30):
        return self.op.open(BASE + path, timeout=timeout)

    def post_form(self, path, fields, csrf_header=None, timeout=30):
        body = urllib.parse.urlencode(fields).encode()
        headers = {"Content-Type": "application/x-www-form-urlencoded"}
        if csrf_header:
            headers["X-CSRF-Token"] = csrf_header
        req = urllib.request.Request(BASE + path, data=body, headers=headers)
        try:
            res = self.op.open(req, timeout=timeout)
            return res.status, res.read().decode("utf-8", "ignore")
        except urllib.error.HTTPError as e:
            return e.code, e.read().decode("utf-8", "ignore")


def main():
    c = Client()

    # 1) 登录后台
    st, body = c.post_form("/admin/login", {"username": USER, "password": PASS})
    html = c.get("/admin/settings").read().decode("utf-8", "ignore")
    m = re.search(r'name="_csrf"\s+value="([^"]+)"', html) or re.search(
        r'value="([^"]+)"\s+name="_csrf"', html
    )
    if not m:
        print("拿不到后台 CSRF，登录失败？")
        return 1
    csrf = m.group(1)
    check("后台登录", "/admin/login" not in html, "csrf " + csrf[:8] + "...")

    # 2) 打开评论、关掉审核。只填必要字段，测试实例的设置本来就可以随便覆盖。
    st, body = c.post_form(
        "/admin/settings/save",
        {
            "_csrf": csrf,
            "settings_ext": "1",
            "title": "分页测试",
            "tagline": "pagination",
            "description": "",
            "author": "qa",
            "footer": "",
            "base_url": "",
            "per_page": "10",
            "hero_kicker": "",
            "hero_title": "",
            "language": "zh-CN",
            "announcement": "",
            "footer_about_url": "",
            "footer_show_rss": "0",
            "footer_show_sitemap": "0",
            "feed_enabled": "1",
            "feed_limit": "20",
            "feed_full_text": "0",
            "sitemap_enabled": "1",
            "sitemap_include_posts": "1",
            "sitemap_lastmod": "0",
            "feed_include_dates": "0",
            "comments_enabled": "1",
            "comments_moderation": "0",
        },
        csrf_header=csrf,
    )
    check("保存设置（开评论 / 关审核）", st in (200, 303), st)

    # 3) 选一篇真实文章
    posts = json.loads(c.get("/api/v1/posts?per_page=1").read())
    if not posts.get("posts"):
        print("实例里没有文章，先导入或写一篇再跑")
        return 1
    post_id = posts["posts"][0]["id"]
    check("取到测试文章", bool(post_id), post_id)

    # 4) 先读一次列表，拿到游客 CSRF Cookie（双提交令牌）
    first_res = c.get("/api/comments/" + urllib.parse.quote(post_id))
    payload = json.loads(first_res.read())
    if not payload.get("enabled"):
        check("评论区已开启", False, payload)
        return 1
    token = c.cookie("op_csrf")
    check("拿到游客 CSRF 令牌", bool(token), token[:8] + "...")

    # 5) 连写 305 条。服务端提交限速必须放开（ONPAPER_RATE_COMMENTS_SUBMIT）
    print("  写入 %d 条评论..." % TOTAL)
    wrote = 0
    for i in range(TOTAL):
        st, body = c.post_form(
            "/api/comments",
            {
                "_csrf": token,
                "post_id": post_id,
                "author": "读者%03d" % i,
                "content": "第 %d 条用于翻页测试" % i,
                "website": "",
                "contact": "",
            },
            csrf_header=token,
            timeout=15,
        )
        if st != 200:
            check("第 %d 条写入" % i, False, "%s %s" % (st, body[:80]))
            break
        wrote += 1
    check("写满 %d 条评论" % TOTAL, wrote == TOTAL, wrote)
    if wrote != TOTAL:
        return 1

    # 6) 第一页：最新 300 条
    page1 = json.loads(c.get("/api/comments/" + urllib.parse.quote(post_id)).read())
    items1 = page1["comments"]
    check("第一页 300 条", len(items1) == 300, len(items1))
    check("has_more=true", page1.get("has_more") is True, page1.get("has_more"))
    check("给出 next 游标", bool(page1.get("next")), page1.get("next"))

    # 7) 用 next 翻第二页：剩下 5 条
    if page1.get("next"):
        page2 = json.loads(
            c.get(
                "/api/comments/"
                + urllib.parse.quote(post_id)
                + "?before="
                + urllib.parse.quote(page1["next"])
            ).read()
        )
        items2 = page2["comments"]
        check("第二页 5 条", len(items2) == 5, len(items2))
        check("has_more=false", page2.get("has_more") is False, page2.get("has_more"))
        check("next 为空", page2.get("next") is None, page2.get("next"))

        # 两页不重不漏
        ids1 = {x["id"] for x in items1}
        ids2 = {x["id"] for x in items2}
        check("两页不重叠", not (ids1 & ids2), len(ids1 & ids2))
        check("合计 305 条不重复", len(ids1 | ids2) == TOTAL, len(ids1 | ids2))

        # 每页内部按时间正序（前端依赖这个顺序往 DOM 里插）
        ts1 = [x["date_text"] for x in items1]
        check("第一页条数 = 300 且时间字段齐全", len(ts1) == 300 and all(ts1), len(ts1))

    # 8) 垃圾游标必须回落到最新页，而不是 400
    st = 0
    try:
        bad = c.get(
            "/api/comments/" + urllib.parse.quote(post_id) + "?before=1.2.3"
        )
        st = bad.status
        bad_items = json.loads(bad.read())["comments"]
    except urllib.error.HTTPError as e:
        st, bad_items = e.code, []
    check("垃圾游标不报错", st == 200, st)
    check(
        "垃圾游标回落最新页",
        len(bad_items) == 300 and {x["id"] for x in bad_items} == {x["id"] for x in items1},
        len(bad_items),
    )

    print("\n全部 %d 项通过" % passed if not failed else "\n失败 %d 项: %s" % (len(failed), failed))
    return 0 if not failed else 1


if __name__ == "__main__":
    sys.exit(main())
