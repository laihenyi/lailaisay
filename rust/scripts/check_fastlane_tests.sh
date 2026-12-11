#!/bin/sh
# 一次跑齊 lailaisay 發版流程的離線 Ruby 回歸測試（不連線、不上傳）。
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
ruby "$ROOT/fastlane/tests/upload_verified_test.rb"
ruby "$ROOT/fastlane/tests/wait_for_asc_build_test.rb"
ruby "$ROOT/fastlane/tests/validate_release_test.rb"
ruby "$ROOT/fastlane/tests/fastfile_drift_test.rb"
ruby "$ROOT/scripts/tests/release_status_test.rb"
