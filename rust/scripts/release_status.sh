#!/bin/sh
# 查詢 lailaisay Mac App Store 正式版上架狀態（已上架 exit 0；未上架 exit 2）。
# 等上架可用：until rust/scripts/release_status.sh; do sleep 300; done
dir=$(cd "$(dirname "$0")" && pwd)
exec ruby "$dir/release_status.rb" "$@"
