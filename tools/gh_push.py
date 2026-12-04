#!/usr/bin/env python3
"""通过 GitHub Git Data API 推送源码并打 tag。

github.com:443 的 git 协议在部分网络里会被重置，但 api.github.com 可达。
这里不依赖 git transport：直接把变更文件做成 blobs → tree → commit → PATCH ref。

用法：
  python tools/gh_push.py "提交说明" [--tag v0.4.0] [--release]

凭据从 `git credential fill` 读（Windows 凭据管理器 / macOS keychain 均可），
不在脚本里硬编码任何 token。
"""
import base64
import json
import os
import subprocess
import sys
import urllib.error
import urllib.request

OWNER = "q815881722"
REPO = "onpaper"
BRANCH = "main"
API = "https://api.github.com"


def token():
    """token 来源优先级：环境变量 → tools/.gh-token → git 凭据管理器。

    以前只读凭据管理器：Windows 上那份凭据会随时间失效，
    而脚本报的却是「Bad credentials」，看着像 token 本身坏了。
    本地还有一份 tools/.gh-token（已在 .gitignore 里），
    两个都试，任何一个能用就继续。
    """
    env = os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN")
    if env and env.strip():
        return env.strip()
    local = os.path.join(os.path.dirname(os.path.abspath(__file__)), ".gh-token")
    if os.path.exists(local):
        with open(local, "r", encoding="utf-8") as f:
            text = f.read().strip()
        if text:
            return text
    p = subprocess.run(
        ["git", "credential", "fill"],
        input="protocol=https\nhost=github.com\n\n",
        text=True, capture_output=True, check=True,
    )
    fields = dict(line.split("=", 1) for line in p.stdout.strip().splitlines() if "=" in line)
    if "password" not in fields:
        sys.exit("没有可用 token：请设置 GITHUB_TOKEN，或写入 tools/.gh-token")
    return fields["password"]


TOKEN = token()


def api(method, path, body=None):
    url = path if path.startswith("http") else API + path
    data = json.dumps(body).encode("utf-8") if body is not None else None
    headers = {
        "Authorization": "Bearer " + TOKEN,
        "Accept": "application/vnd.github+json",
        "X-GitHub-Api-Version": "2022-11-28",
        "User-Agent": "onpaper-push",
    }
    if data is not None:
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=90) as resp:
            raw = resp.read().decode("utf-8")
            return json.loads(raw) if raw.strip() else {}
    except urllib.error.HTTPError as e:
        sys.exit(f"API {method} {path} 失败: {e.code} {e.read().decode()[:400]}")


def git(*args, check=True):
    return subprocess.run(["git", *args], text=True, capture_output=True, check=check)


def main():
    if len(sys.argv) < 2:
        sys.exit("用法: python tools/gh_push.py '提交说明' [--tag v0.4.0] [--release]")
    message = sys.argv[1]
    tag = None
    want_release = False
    args = sys.argv[2:]
    for i, a in enumerate(args):
        if a == "--tag" and i + 1 < len(args):
            tag = args[i + 1]
        if a == "--release":
            want_release = True

    # 1. 本地先落一个提交，顺便得到干净的变更清单
    git("add", "-A")
    status = git("status", "--porcelain").stdout.strip()
    if status:
        git("commit", "-m", message)
    else:
        print("工作区无改动，仍按远端 parent 创建一个空提交的 tree（仅打 tag 时用）")

    # 2. 远端状态 + 远端完整文件表
    parent = api("GET", f"/repos/{OWNER}/{REPO}/git/ref/heads/{BRANCH}")["object"]["sha"]
    parent_info = api("GET", f"/repos/{OWNER}/{REPO}/git/commits/{parent}")
    parent_tree = parent_info["tree"]["sha"]
    remote_tree = api("GET", f"/repos/{OWNER}/{REPO}/git/trees/{parent_tree}?recursive=1")
    remote_files = {x["path"]: (x["mode"], x["sha"])
                    for x in remote_tree["tree"] if x["type"] == "blob"}
    print(f"parent      = {parent}")
    print(f"parent tree = {parent_tree}")

    # 3. 本地索引（git 对象库里的规范化内容）与远端逐文件比对。
    #    关键：不要读工作区文件——Windows 上 core.autocrlf 会让它们带 CRLF，
    #    原样上传后 Linux 上的 .sh 会报 $'\r'。索引里的 blob 才是 LF 正规内容。
    local_files = {}
    for line in git("ls-files", "-s").stdout.strip().splitlines():
        meta, path = line.split("\t", 1)
        mode, sha, _ = meta.split()
        local_files[path] = (mode, sha)

    to_upload = {p: v for p, v in local_files.items() if remote_files.get(p) != v}
    to_delete = [p for p in remote_files if p not in local_files]
    print(f"local={len(local_files)} remote={len(remote_files)} "
          f"上传={len(to_upload)} 删除={len(to_delete)}")

    # 删除条目也必须带 mode/type，否则 GitHub 返回 422 "Must supply a valid tree.mode"。
    entries = [{"path": p, "mode": remote_files[p][0], "type": "blob", "sha": None}
               for p in to_delete]
    for path, (mode, sha) in to_upload.items():
        raw = subprocess.run(["git", "cat-file", "blob", sha],
                             capture_output=True, check=True).stdout
        blob = api("POST", f"/repos/{OWNER}/{REPO}/git/blobs",
                   {"content": base64.b64encode(raw).decode("ascii"), "encoding": "base64"})
        if blob["sha"] != sha:
            sys.exit(f"内容校验失败: {path} 上传后 sha 与本地索引不一致")
        entries.append({"path": path, "mode": mode, "type": "blob", "sha": sha})
        print(f"  {mode} {path}")

    # 4. tree → commit → ref
    tree = api("POST", f"/repos/{OWNER}/{REPO}/git/trees",
               {"base_tree": parent_tree, "tree": entries})["sha"]
    commit = api("POST", f"/repos/{OWNER}/{REPO}/git/commits",
                 {"message": message, "tree": tree, "parents": [parent]})["sha"]
    api("PATCH", f"/repos/{OWNER}/{REPO}/git/refs/heads/{BRANCH}", {"sha": commit})
    print(f"new commit  = {commit}")
    print(f"files       = {len(entries)}")

    # 5. tag + release：GitHub 会为每个 tag 自动生成 Source code (zip / tar.gz)
    if tag:
        ref_path = f"/repos/{OWNER}/{REPO}/git/refs/tags/{tag}"
        try:
            api("GET", ref_path)
            api("PATCH", ref_path, {"sha": commit, "force": True})
            print(f"tag updated = {tag}")
        except SystemExit:
            api("POST", f"/repos/{OWNER}/{REPO}/git/refs",
                {"ref": f"refs/tags/{tag}", "sha": commit})
            print(f"tag created = {tag}")
        if want_release:
            rel = api("POST", f"/repos/{OWNER}/{REPO}/releases", {
                "tag_name": tag,
                "name": f"OnPaper {tag}",
                "body": "完整源码见本页自动生成的 Source code (zip / tar.gz)。\n\n"
                        "本轮：八种语言、缓存分片与 singleflight、解析层 CPU DoS 修复、"
                        "PDF/CSRF/XFF 安全加固，性能与内存对比见 README。",
                "draft": False,
                "prerelease": False,
            })
            print(f"release     = {rel.get('html_url')}")
            print(f"tar.gz      = {rel.get('tarball_url')}")
            print(f"zip         = {rel.get('zipball_url')}")

    # 6. 核对远端树与本地树
    remote = api("GET", f"/repos/{OWNER}/{REPO}/git/trees/{commit}?recursive=1")
    remote_files = {x["path"]: (x["mode"], x["sha"])
                    for x in remote["tree"] if x["type"] == "blob"}
    local_files = {}
    out = git("ls-files", "-s").stdout.strip().splitlines()
    for line in out:
        meta, path = line.split("\t", 1)
        mode, sha, _ = meta.split()
        local_files[path] = (mode, sha)
    diff_files = [p for p in set(remote_files) | set(local_files)
                  if remote_files.get(p) != local_files.get(p)]
    print(f"remote blobs= {len(remote_files)}  local blobs= {len(local_files)}  diff= {len(diff_files)}")
    for p in sorted(diff_files)[:10]:
        print("  ", p, remote_files.get(p), local_files.get(p))


if __name__ == "__main__":
    main()
