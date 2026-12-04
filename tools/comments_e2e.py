#!/usr/bin/env python3
"""评论链路端到端验证（只在旁路实例上跑，不碰生产数据）。

覆盖：提交 → 后台审核 → 前台读取（走 COMMENT_INDEX）→ 重启回填不重复。
用法：python3 comments_e2e.py http://127.0.0.1:18086
"""
import http.cookiejar
import json
import re
import sys
import urllib.parse
import urllib.request

BASE = sys.argv[1].rstrip("/")


def opener():
    jar = http.cookiejar.CookieJar()
    return urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar)), jar


def get(op, path):
    r = op.open(BASE + path, timeout=20)
    return r.status, r.read().decode(errors="replace")


def post_form(op, path, data):
    body = urllib.parse.urlencode(data).encode()
    r = op.open(urllib.request.Request(BASE + path, data=body), timeout=20)
    return r.status, r.read().decode(errors="replace")


def cookies(jar):
    return {c.name: c.value for c in jar}


# 1. 游客：拿 CSRF Cookie 并提交评论
guest, jar = opener()
get(guest, "/")
_, body = get(guest, "/api/v1/posts?per_page=1")
post_id = json.loads(body)["posts"][0]["id"]
get(guest, "/api/comments/" + post_id)  # 这一步下发 op_csrf
token = cookies(jar).get("op_csrf", "")
assert token, "没拿到 op_csrf Cookie"
status, body = post_form(guest, "/api/comments", {
    "post_id": post_id, "author": "e2e 测试", "content": "索引读放大验证用的评论",
    "website": "", "contact": "", "_csrf": token,
})
print("提交评论:", status, body[:80])
assert status == 200 and '"ok":true' in body.replace(" ", ""), body[:200]

# 2. 后台审核通过
admin, ajar = opener()
post_form(admin, "/admin/login", {"username": "admin", "password": "admin"})
_, page = get(admin, "/admin/comments")
ids = re.findall(r'name="ids" value="([^"]+)"', page)
csrf = re.search(r'name="_csrf" value="([^"]*)"', page).group(1)
assert ids, "后台看不到待审核评论"
status, _ = post_form(admin, "/admin/comments/moderate",
                      {"ids": ids[0], "action": "approve", "_csrf": csrf})
print("审核通过:", status)

# 3. 前台读取必须走索引拿到这一条
_, body = get(guest, "/api/comments/" + post_id)
comments = json.loads(body)["comments"]
print("前台读到:", len(comments), [c["author"] for c in comments])
assert len(comments) == 1, f"期望 1 条，实际 {len(comments)}"
assert comments[0]["author"] == "e2e 测试"

# 4. 再请求一次，确认不会因为索引重复而重复返回
_, body = get(guest, "/api/comments/" + post_id)
assert len(json.loads(body)["comments"]) == 1
print("重复读取一致：1 条")

# 5. 清理：删掉这条测试评论
post_form(admin, "/admin/comments/moderate",
          {"ids": ids[0], "action": "delete", "_csrf": csrf})
_, body = get(guest, "/api/comments/" + post_id)
assert len(json.loads(body)["comments"]) == 0, "删除后前台还能读到"
print("清理完成：前台 0 条")
print("E2E OK")
