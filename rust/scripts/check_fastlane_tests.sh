#!/bin/sh
# 一次跑齊 lailaisay 發版流程的離線 Ruby 回歸測試（不連線、不上傳）。
# 每支都跑完才彙整結果，不會在第一支失敗時略過其餘測試。
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
failed=""
for t in fastlane/tests/upload_verified_test.rb fastlane/tests/wait_for_asc_build_test.rb \
         fastlane/tests/validate_release_test.rb fastlane/tests/fastfile_drift_test.rb \
         scripts/tests/release_status_test.rb; do
  ruby "$ROOT/$t" || failed="$failed $t"
done
if [ -n "$failed" ]; then
  echo "失敗的測試檔:$failed" >&2
  exit 1
fi
