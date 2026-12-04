#!/bin/bash
# 一次跑完「噪声对照 + 新旧 A/B」：新版 = 当前构建，旧版 = 指定基线二进制。
# 用法：bash tools/ab_run_all.sh <新版二进制> <旧版二进制> [轮数]
#   NEW_CWD / OLD_CWD 指定各自的工作目录（模板/静态资源所在），供基线使用。
set -u
NEW=${1:-/root/onpaper/target/release/onpaper}
OLD=${2:-/root/base415/target/release/onpaper}
N=${3:-3}
HERE=$(cd "$(dirname "$0")" && pwd)
SLUG=$(curl -s "http://127.0.0.1:18080/api/v1/posts?per_page=1" | grep -o '"slug":"[^"]*"' | head -1 | cut -d'"' -f4)

run() { # $1=标题 $2=路径
  echo ""
  echo "#### $1  ($2)"
  NEW_CWD="${NEW_CWD:-/root/onpaper}" OLD_CWD="${OLD_CWD:-/root/onpaper}" \
    bash "$HERE/ab_bench.sh" "$NEW" "$OLD" "$N" "$2"
}

echo "新版 $NEW  旧版 $OLD  轮数 $N  样本文章 ${SLUG:-<无>}"
echo "== 噪声对照：同一二进制自比，差异小于此值即视为持平 =="
NEW_CWD=/root/onpaper OLD_CWD=/root/onpaper bash "$HERE/ab_bench.sh" "$NEW" "$NEW" "$N" /

run "首页" "/"
[ -n "${SLUG:-}" ] && run "文章页" "/post/$SLUG"
run "搜索" "/search?q=linux"
run "API 列表" "/api/v1/posts?per_page=10"
