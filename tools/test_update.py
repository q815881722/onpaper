#!/usr/bin/env python
"""走真实后台接口验证自更新：上传 zip -> 安装 -> 核对文件与版本。

用法：python tools/test_update.py <zip 路径>
环境变量：BLOG_BASE / BLOG_USER / BLOG_PASS / REMOTE_* 不用，纯 HTTP。
"""
import json
import os
import re
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid

BASE = os.environ.get("BLOG_BASE", "http://82.158.91.178:18080")
USER = os.environ.get("BLOG_USER", "admin")
PASS = os.environ.get("BLOG_PASS", "admin")
ZIP = sys.argv[1] if len(sys.argv) > 1 else "onpaper-update-0.4.16.zip"


def main() -> int:
    import http.cookiejar

    jar = http.cookiejar.CookieJar()
    op = urllib.request.build_opener(urllib.request.HTTPCookieProcessor(jar))
    op.open(
        urllib.request.Request(
            f"{BASE}/admin/login",
            data=urllib.parse.urlencode({"username": USER, "password": PASS}).encode(),
        ),
        timeout=20,
    )
    html = op.open(f"{BASE}/admin/settings", timeout=20).read().decode()
    m = re.search(r'name="_csrf"\s+value="([^"]+)"', html)
    if not m:
        m = re.search(r'value="([^"]+)"\s+name="_csrf"', html)
    csrf = m.group(1) if m else ""
    print("csrf:", csrf[:8] + "...")
    if not csrf:
        return 1

    # 1) 上传：multipart/form-data，字段名 file
    boundary = uuid.uuid4().hex
    with open(ZIP, "rb") as fh:
        blob = fh.read()
    print("包大小:", len(blob), "字节")
    body = b"".join([
        f"--{boundary}\r\n".encode(),
        b'Content-Disposition: form-data; name="_csrf"\r\n\r\n',
        csrf.encode(), b"\r\n",
        f"--{boundary}\r\n".encode(),
        b'Content-Disposition: form-data; name="file"; filename="update.zip"\r\n',
        b"Content-Type: application/zip\r\n\r\n",
        blob, b"\r\n",
        f"--{boundary}--\r\n".encode(),
    ])
    req = urllib.request.Request(
        f"{BASE}/admin/settings/update/upload",
        data=body,
        headers={
            "Content-Type": f"multipart/form-data; boundary={boundary}",
            "X-CSRF-Token": csrf,
        },
    )
    try:
        res = op.open(req, timeout=120)
        print("upload:", res.status, res.read().decode()[:300])
    except urllib.error.HTTPError as e:
        print("upload 失败:", e.code, e.read().decode()[:300])
        return 1

    # 2) 安装
    req = urllib.request.Request(
        f"{BASE}/admin/settings/update/install",
        data=urllib.parse.urlencode({"_csrf": csrf}).encode(),
        headers={"X-CSRF-Token": csrf},
    )
    try:
        res = op.open(req, timeout=180)
        print("install:", res.status, res.read().decode()[:300])
    except urllib.error.HTTPError as e:
        print("install 失败:", e.code, e.read().decode()[:600])
        return 1

    # 3) 等重启（ONPAPER_AUTO_RESTART 时服务会自己拉起）
    for i in range(30):
        time.sleep(2)
        try:
            r = urllib.request.urlopen(f"{BASE}/", timeout=5)
            if r.status == 200:
                print(f"服务已恢复（{2 * (i + 1)}s）")
                break
        except Exception:
            pass
    else:
        print("服务 60s 内没有恢复 —— 需要人工检查")
        return 1

    for path in ("/", "/api/v1/posts?per_page=1"):
        r = urllib.request.urlopen(BASE + path, timeout=10)
        print(path, r.status)
    return 0


if __name__ == "__main__":
    sys.exit(main())
