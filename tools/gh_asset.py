#!/usr/bin/env python
"""把安装包作为附件上传到已存在的 GitHub Release。

用法：
  python tools/gh_asset.py --tag v0.4.16 onpaper-update-0.4.16.zip
  python tools/gh_asset.py --tag v0.4.16 --name onpaper-update-0.4.16.zip some.zip

token 只从 tools/.gh-token 读取（不回显、不写进任何项目文件）。
"""
import argparse
import json
import sys
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TOKEN = ROOT / "tools" / ".gh-token"
OWNER = "q815881722"
REPO = "onpaper"
API = "https://api.github.com"


def token() -> str:
    if not TOKEN.exists():
        sys.exit("缺少 tools/.gh-token")
    return TOKEN.read_text(encoding="utf-8").strip()


def api(method: str, path: str, body=None, raw: bytes | None = None, ctype: str = "application/json"):
    data = raw if raw is not None else (json.dumps(body).encode() if body is not None else None)
    req = urllib.request.Request(
        API + path if path.startswith("/repos") else path,
        data=data,
        method=method,
        headers={
            "Authorization": f"Bearer {token()}",
            "Accept": "application/vnd.github+json",
            "Content-Type": ctype,
        },
    )
    try:
        with urllib.request.urlopen(req, timeout=300) as res:
            return json.loads(res.read().decode() or "{}")
    except urllib.error.HTTPError as e:
        body_text = e.read().decode(errors="replace")
        sys.exit(f"{method} {path} 失败: {e.code} {body_text[:400]}")


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--tag", required=True)
    ap.add_argument("--name", default=None, help="附件名，默认用文件名")
    ap.add_argument("files", nargs="+")
    args = ap.parse_args()

    rel = api("GET", f"/repos/{OWNER}/{REPO}/releases/tags/{args.tag}")
    rid = rel["id"]
    existing = {a["name"]: a["id"] for a in rel.get("assets", [])}
    print(f"release {args.tag} id={rid} 现有附件 {list(existing)}")

    for path in args.files:
        p = Path(path)
        name = args.name or p.name
        if name in existing:
            api("DELETE", f"https://api.github.com/repos/{OWNER}/{REPO}/releases/assets/{existing[name]}")
            print("删除同名旧附件", name)
        blob = p.read_bytes()
        out = api(
            "POST",
            f"https://uploads.github.com/repos/{OWNER}/{REPO}/releases/{rid}/assets?name={urllib.parse.quote(name)}",
            raw=blob,
            ctype="application/zip",
        )
        print(f"已上传 {name}  {out.get('size')} 字节  {out.get('browser_download_url')}")
    return 0


if __name__ == "__main__":
    import urllib.parse

    sys.exit(main())
