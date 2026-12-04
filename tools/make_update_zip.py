#!/usr/bin/env python3
"""把「编译好的程序 + 模板 + 静态资源」打成后台可安装的更新包。

用法：
  python tools/make_update_zip.py --binary ./target/release/onpaper
  python tools/make_update_zip.py --binary ./target/x86_64-unknown-linux-musl/release/onpaper \
      --out onpaper-update-0.4.5.zip

注意：
  - 这里打包的是**构建产物**，不是源码。服务端绝不编译上传的代码。
  - 跨系统安装要选对平台：Linux 服务器用 Linux 编译的二进制（包内条目名
    必须是 `onpaper`），Windows 用 `onpaper.exe`。
  - 包里不会包含 data/：文章、数据库和会话永远不会被更新覆盖。
"""
import argparse
import re
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def cargo_version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not match:
        sys.exit("无法从 Cargo.toml 读取版本号")
    return match.group(1)


def main() -> int:
    ap = argparse.ArgumentParser(description="生成 OnPaper 后台更新包")
    ap.add_argument("--binary", required=True, help="编译好的 onpaper / onpaper.exe 路径")
    ap.add_argument("--version", default=None, help="版本号，默认取 Cargo.toml")
    ap.add_argument("--out", default=None, help="输出 zip 路径")
    ap.add_argument("--name", choices=["onpaper", "onpaper.exe"], default=None,
                    help="包内二进制条目名，默认按 --binary 的文件名推断")
    args = ap.parse_args()

    binary = Path(args.binary)
    if not binary.is_file():
        sys.exit(f"找不到程序文件: {binary}")
    version = (args.version or cargo_version()).strip().lstrip("vV")
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"版本号格式不正确: {version}")
    entry = args.name or ("onpaper.exe" if binary.name.lower().endswith(".exe") else "onpaper")
    out = Path(args.out or f"onpaper-update-{version}.zip")
    out.parent.mkdir(parents=True, exist_ok=True)

    count = 0
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        zf.writestr("VERSION", version + "\n")
        # ZIP 条目不保留 Unix 权限位：zf.write 落进去默认是 0666。
        # 服务端 fs::write 落盘后也是 0644，rename 覆盖正在运行的二进制时
        # systemd 会报 203/EXEC 直接挂站。这里显式给二进制加 0755。
        info = zipfile.ZipInfo(entry)
        info.external_attr = (0o100755 << 16) | 0o777
        info.compress_type = zipfile.ZIP_DEFLATED
        with binary.open("rb") as src, zf.open(info, "w") as dst:
            import shutil
            shutil.copyfileobj(src, dst)
        count += 2
        for folder in ("templates", "assets"):
            for path in sorted((ROOT / folder).rglob("*")):
                rel = path.relative_to(ROOT).as_posix()
                if not path.is_file() or any(p.startswith(".") for p in rel.split("/")):
                    continue
                zf.write(path, rel)
                count += 1
        changelog = ROOT / "CHANGELOG.md"
        if changelog.is_file():
            zf.write(changelog, "CHANGELOG.md")
            count += 1

    size = out.stat().st_size
    print(f"已生成 {out}（{count} 个条目，{size / 1024 / 1024:.2f} MB）")
    print("在后台「设置 → 程序更新」上传即可；安装后请重启服务。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
