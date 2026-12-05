#!/bin/bash
# 新旧二进制交替压测：同一端口、各自的数据副本，避免互相抢 CPU 也避免 redb 锁冲突。
# 用法：bash ab_bench.sh <新二进制> <旧二进制> <轮数> [路径]
set -u
NEW=${1:-/root/onpaper/target/release/onpaper}
OLD=${2:-/root/onpaper-old}
N=${3:-5}
PATH_URL=${4:-/}
PORT=18080
B="http://127.0.0.1:$PORT"

mkdir -p /root/ab-new /root/ab-old
[ -f /root/ab-new/.seeded ] || { cp -a /root/onpaper/data/. /root/ab-new/ && touch /root/ab-new/.seeded; }
[ -f /root/ab-old/.seeded ] || { cp -a /root/onpaper/data/. /root/ab-old/ && touch /root/ab-old/.seeded; }

start() { # $1=binary $2=data $3=unit [$4=cwd]
  local cwd=${4:-/root/onpaper}
  # 端口/单元可能还留在上一轮的退出过程里：重试几次，别把失败当成 0 req/s
  for attempt in 1 2 3 4 5; do
    systemctl reset-failed "$3" 2>/dev/null
    if systemd-run --unit="$3" --working-directory="$cwd" \
      --setenv=ONPAPER_ADDR=0.0.0.0:$PORT --setenv=ONPAPER_DATA="$2" \
      --setenv=ONPAPER_RATE_DYNAMIC=100000000 --setenv=ONPAPER_RATE_ASSETS=100000000 \
      --setenv=ONPAPER_RATE_SEARCH=100000000 --setenv=ONPAPER_RATE_COMMENTS=100000000 \
      --setenv=RUST_LOG=onpaper=warn "$1" >/dev/null 2>&1; then
      for _ in $(seq 1 60); do curl -sf -o /dev/null "$B/" && return 0; sleep 0.2; done
    fi
    stop "$3"
    sleep 1
  done
  echo "启动失败: $3" >&2; return 1
}

# 停服务不算「stop 命令返回」就完事：优雅退出要等连接排空，
# 端口没真的释放时下一轮 systemd-run 会因为 bind 失败直接挂掉（旧版被记成 0）。
stop() {
  systemctl stop "$1" 2>/dev/null
  for _ in $(seq 1 60); do
    systemctl is-active --quiet "$1" || break
    sleep 0.2
  done
  systemctl reset-failed "$1" 2>/dev/null
  for _ in $(seq 1 60); do
    ss -ltn 2>/dev/null | grep -q ":$PORT " || break
    sleep 0.2
  done
}

bench() {
  local best=0 lat=""
  for _ in 1 2 3; do
    out=$(wrk -t2 -c200 -d8s --latency "$B$PATH_URL" 2>&1)
    q=$(echo "$out" | awk '/Requests\/sec:/{print $2}')
    p=$(echo "$out" | awk '/^ +99%/{print $2}')
    if awk -v q="$q" -v b="$best" 'BEGIN{exit !(q>b)}'; then best=$q; lat=$p; fi
  done
  printf '%s %s' "$best" "$lat"
}

# 跑一个二进制，输出 "req/s p99"
run_one() { # $1=binary $2=data $3=cwd
  start "$1" "$2" onpaper-abn "$3" >/dev/null || { echo "0 0"; return 1; }
  local r
  r=$(bench)
  stop onpaper-abn
  printf '%s' "$r"
}

echo "路径 $PATH_URL · 每轮 3 次 8s 取最好成绩 · 奇偶轮互换先后以抵消机器状态漂移"
printf '%-6s %12s %10s\n' 轮次 新版req/s 旧版req/s
for i in $(seq 1 "$N"); do
  stop onpaper
  if [ $((i % 2)) -eq 1 ]; then
    read -r nq np <<<"$(run_one "$NEW" /root/ab-new "${NEW_CWD:-/root/onpaper}")"
    stop onpaper
    read -r oq op <<<"$(run_one "$OLD" /root/ab-old "${OLD_CWD:-/root/onpaper}")"
  else
    read -r oq op <<<"$(run_one "$OLD" /root/ab-old "${OLD_CWD:-/root/onpaper}")"
    stop onpaper
    read -r nq np <<<"$(run_one "$NEW" /root/ab-new "${NEW_CWD:-/root/onpaper}")"
  fi
  printf '%-6s %12s %10s   (p99 新 %s / 旧 %s)\n' "$i" "$nq" "$oq" "$np" "$op"
done

stop onpaper-abn
systemctl start onpaper
