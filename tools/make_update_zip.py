#!/usr/bin/env python3
"""把「编译好的程序 + 模板 + 静态资源」打成后台可安装的更新包（带 Ed25519 签名）。

用法：
  python tools/make_update_zip.py --binary ./target/release/onpaper
  python tools/make_update_zip.py --binary ./target/x86_64-unknown-linux-musl/release/onpaper \
      --out onpaper-update-0.4.22.zip

签名：
  - 私钥默认读 `~/.onpaper/update.key`（PKCS8 PEM），可用 `--key` 或
    环境变量 `ONPAPER_UPDATE_KEY` 指定。**私钥永远不进仓库、不同步服务器。**
  - 公钥编译在 `src/updater.rs` 的 `UPDATE_PUBKEY_HEX` 里；两者必须配对，
    脚本会打印公钥指纹，打包时顺手核对一次。
  - `--unsigned` 只用于本地测试（装的时候要 ONPAPER_UPDATE_ALLOW_UNSIGNED=1）。

注意：
  - 这里打包的是**构建产物**，不是源码。服务端绝不编译上传的代码。
  - 跨系统安装要选对平台：Linux 服务器用 Linux 编译的二进制（包内条目名
    必须是 `onpaper`），Windows 用 `onpaper.exe`。
  - 包里不会包含 data/：文章、数据库和会话永远不会被更新覆盖。
  - 包内 `MANIFEST` 逐文件列 sha256，`MANIFEST.sig` 是对 MANIFEST 原始字节
    的 Ed25519 签名。服务端先验签、再逐文件比对哈希，然后才谈解包。
"""
import argparse
import hashlib
import os
import re
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MANIFEST_HEADER = b"onpaper-manifest-v1"


def cargo_version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    match = re.search(r'^version\s*=\s*"([^"]+)"', text, re.MULTILINE)
    if not match:
        sys.exit("无法从 Cargo.toml 读取版本号")
    return match.group(1)


def embedded_pubkey() -> str:
    text = (ROOT / "src/updater.rs").read_text(encoding="utf-8")
    match = re.search(r'UPDATE_PUBKEY_HEX: &str = "([0-9a-fA-F]+)"', text)
    if not match:
        sys.exit("无法从 src/updater.rs 读取内置公钥")
    return match.group(1).lower()


def load_key(path: Path):
    try:
        from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
        from cryptography.hazmat.primitives import serialization
    except ImportError:
        sys.exit("缺少 cryptography：pip install cryptography")
    raw = path.read_bytes()
    key = serialization.load_pem_private_key(raw, password=None)
    if not isinstance(key, Ed25519PrivateKey):
        sys.exit(f"{path} 不是 Ed25519 私钥")
    return key


def public_hex(key) -> str:
    from cryptography.hazmat.primitives import serialization
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    ).hex()


def collect(binary: Path, entry: str, version: str) -> list[tuple[str, bytes]]:
    """按路径排序收集条目；二进制显式 0755（否则 systemd 203/EXEC）。"""
    files: list[tuple[str, bytes]] = [
        ("VERSION", (version + "\n").encode()),
        (entry, binary.read_bytes()),
    ]
    for folder in ("templates", "assets"):
        for path in sorted((ROOT / folder).rglob("*")):
            rel = path.relative_to(ROOT).as_posix()
            if not path.is_file() or any(p.startswith(".") for p in rel.split("/")):
                continue
            files.append((rel, path.read_bytes()))
    changelog = ROOT / "CHANGELOG.md"
    if changelog.is_file():
        files.append(("CHANGELOG.md", changelog.read_bytes()))
    files.sort(key=lambda item: item[0])
    return files


def main() -> int:
    ap = argparse.ArgumentParser(description="生成 OnPaper 后台更新包")
    ap.add_argument("--binary", required=True, help="编译好的 onpaper / onpaper.exe 路径")
    ap.add_argument("--version", default=None, help="版本号，默认取 Cargo.toml")
    ap.add_argument("--out", default=None, help="输出 zip 路径")
    ap.add_argument("--name", choices=["onpaper", "onpaper.exe"], default=None,
                    help="包内二进制条目名，默认按 --binary 的文件名推断")
    ap.add_argument("--key", default=None, help="Ed25519 私钥（PKCS8 PEM），默认 ~/.onpaper/update.key")
    ap.add_argument("--unsigned", action="store_true", help="不签名（仅本地测试）")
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

    files = collect(binary, entry, version)

    manifest = MANIFEST_HEADER + b"\n"
    for name, data in files:
        manifest += f"{hashlib.sha256(data).hexdigest()}  {name}\n".encode()

    signature = None
    if not args.unsigned:
        key_path = Path(
            args.key
            or os.environ.get("ONPAPER_UPDATE_KEY")
            or Path.home() / ".onpaper" / "update.key"
        ).expanduser()
        if not key_path.is_file():
            sys.exit(
                f"找不到签名私钥: {key_path}\n"
                "  官方发布必须签名。自建构建可以加 --unsigned，"
                "并在安装时设 ONPAPER_UPDATE_ALLOW_UNSIGNED=1。"
            )
        key = load_key(key_path)
        pub = public_hex(key)
        if pub != embedded_pubkey():
            sys.exit(
                f"私钥与程序内置公钥不匹配\n  私钥公钥: {pub}\n  内置公钥: {embedded_pubkey()}"
            )
        signature = key.sign(manifest).hex()
        print(f"签名公钥 {pub[:16]}…（与 src/updater.rs 内置公钥一致）")

    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for name, data in files:
            # ZIP 条目不保留 Unix 权限位：默认落进去是 0666 → 服务端 0644 →
            # rename 覆盖正在运行的二进制时 systemd 报 203/EXEC 直接挂站。
            if name == entry:
                info = zipfile.ZipInfo(name)
                info.external_attr = (0o100755 << 16) | 0o777
                info.compress_type = zipfile.ZIP_DEFLATED
                zf.writestr(info, data)
            else:
                zf.writestr(name, data)
        zf.writestr("MANIFEST", manifest)
        if signature is not None:
            zf.writestr("MANIFEST.sig", signature)

    size = out.stat().st_size
    mode = "已签名" if signature else "未签名（仅测试用）"
    print(f"已生成 {out}（{len(files)} 个文件 + 清单，{size / 1024 / 1024:.2f} MB，{mode}）")
    print("在后台「设置 → 程序更新」上传即可；安装后请重启服务。")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
