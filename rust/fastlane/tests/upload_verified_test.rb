#!/usr/bin/env ruby
# Fastfile upload_verified 的回歸測試。
#
# 用途：上傳回報失敗時，upload_verified 應改查 ASC 上是否真的出現該 build 號，
# 而不是把 fastlane 的 altool 誤報當成失敗（成因見 Fastfile 內註解）。
#
# 執行（任何目錄皆可）：
#   ruby rust/fastlane/tests/upload_verified_test.rb
#
# 這個腳本完全不連線、不上傳：asc_build_present? 與 wait_for_asc_build 都被
# stub 掉，upload_to_app_store / upload_to_testflight 也被替換，所以不會誤觸
# 真實的 App Store 操作。唯一讀取的真實檔案是 macos/Info.plist（T7）。
require 'fileutils'

class UserError < StandardError; end

module UI
  def self.user_error!(msg) = raise(UserError, msg)
  def self.success(msg) = puts("[success] #{msg}")
  def self.important(msg) = puts("[important] #{msg}")
  def self.message(msg) = puts("[message] #{msg}")
end

# fastlane DSL stub：只提供 Fastfile 載入時會用到的部分
def default_platform(*); end
def app_store_connect_api_key(**); {}; end
def desc(*); end
def lane(*_a, &_b); end
def platform(*_a, &_b); end
def sh(*_a, **_k) = ''
def sleep(_n); end

FASTFILE = File.expand_path('../Fastfile', __dir__)
load FASTFILE

$checks = 0
$failures = 0
$skips = 0

def pass(name)
  $checks += 1
  puts "PASS  #{name}"
end

def fail(name, why = nil)
  $checks += 1
  $failures += 1
  puts "FAIL  #{name}#{why ? " (#{why})" : ''}"
end

def expect_raise(name, fragment)
  yield
  fail(name, '沒有拋出錯誤')
rescue UserError => e
  e.message.include?(fragment) ? pass(name) : fail(name, "訊息不含 #{fragment.inspect}: #{e.message}")
end

# 測試替身
$calls = []
$present = false
$wait = false
$upload_error = nil

def asc_build_present?(_build_number)
  $calls << :present
  $present
end

def wait_for_asc_build(_build_number, **_kw)
  $calls << :wait
  $wait
end

def upload_to_testflight(**); end
def upload_to_app_store(**); end

def reset(present:, wait: false, error: 'Error uploading ipa/pkg file')
  $calls = []
  $present = present
  $wait = wait
  $upload_error = error
end

def do_upload
  upload_verified('7') do
    $calls << :upload
    raise $upload_error if $upload_error
  end
end

# T1：上傳回報失敗，但 ASC 有該 build -> 視為成功
reset(present: false, wait: true)
begin
  do_upload
  $calls == %i[present upload wait] ? pass('T1 ASC 有 build 時視為上傳成功') : fail('T1 呼叫順序異常', $calls.inspect)
rescue UserError => e
  fail('T1 ASC 有 build 時視為上傳成功', e.message)
end

# T2：上傳失敗且 ASC 一直沒有該 build -> 仍視為失敗
reset(present: false, wait: false)
expect_raise('T2 ASC 沒有 build 時仍視為失敗', 'check_version') { do_upload }

# T3：該 build 號上傳前就存在 -> 不能宣稱本次成功
reset(present: true, wait: true)
expect_raise('T3 上傳前已存在的 build 不得誤判', '在上傳前就存在') { do_upload }

# T4：上傳成功 -> 不需要再查 ASC
reset(present: false, wait: true, error: nil)
begin
  do_upload
  $calls == %i[present upload] ? pass('T4 上傳成功時不多查 ASC') : fail('T4 呼叫順序異常', $calls.inspect)
rescue UserError => e
  fail('T4 上傳成功時不多查 ASC', e.message)
end

# T5：查不到 ASC（回 nil）-> 不猜測，要求人工核對
reset(present: nil, wait: nil)
expect_raise('T5 無法查詢 ASC 時要求人工核對', '無法向 ASC 確認') { do_upload }

# T6：讀不出 build 號 -> 直接中止
reset(present: false, wait: true)
expect_raise('T6 讀不出 build 號時中止', '讀不出本機 build 號') do
  upload_verified('') { $calls << :upload; raise 'boom' }
end

# T7：local_build_number 能讀到真實的 Info.plist
real = local_build_number
if real =~ /\A\d+\z/
  pass("T7 local_build_number 讀到真實值 #{real}")
else
  fail('T7 local_build_number 異常', real.inspect)
end

# --- pkg 版本比對 -------------------------------------------------------
# 這幾項需要真的 pkg 才測得到展開邏輯；沒有 dist/lailaisay.pkg 時明確標示
# SKIP（不算通過），避免「看起來綠燈、其實沒驗到」。
pkg = PKG_PATH

if File.exist?(pkg)
  # T8：真實 pkg 與目前設定一致 -> 通過
  begin
    verify_pkg_version!(pkg)
    pass('T8 真實 pkg 版本與設定一致')
  rescue UserError => e
    fail('T8 真實 pkg 版本與設定一致', e.message)
  end

  # T9：設定改了但 pkg 沒重打包 -> 必須擋下
  original = local_build_number
  define_method(:local_build_number) { '999' }
  expect_raise('T9 pkg build 與設定不符時中止', 'pkg 版本與設定不一致') { verify_pkg_version!(pkg) }
  define_method(:local_build_number) { original }

  # T11：行銷版本不同（例如 Info.plist 已改成 1.3、pkg 還是 1.2）也要擋。
  # 少了這項，把比對條件改成只比 build 的突變不會被抓到。
  original_version = marketing_version
  define_method(:marketing_version) { '9.9' }
  expect_raise('T11 pkg 行銷版本與設定不符時中止', 'pkg 版本與設定不一致') { verify_pkg_version!(pkg) }
  define_method(:marketing_version) { original_version }
else
  puts "SKIP  T8/T9/T11 找不到 #{pkg}（先跑 ./scripts/package-macos-app.sh --app-store）"
  $skips += 3
end

# T10：不是 pkg 的檔案 -> 讀不出就中止，不可放行
require 'tempfile'
Tempfile.create(['notapkg', '.pkg']) do |f|
  f.write("not a pkg")
  f.flush
  expect_raise('T10 無法展開 pkg 時中止', '讀不出') { verify_pkg_version!(f.path) }
end

# P1-P3：pkg 的最低系統版本必須等於 Info.plist（通用版靠 13.0 部署目標；不符會讓使用者裝不起來）。
# 用替身 pkg_versions，不需要真的 pkg。
real_pkg_versions = method(:pkg_versions)
define_method(:pkg_versions) { |_p| { build: '12', version: '1.4.1', min_macos: $fake_min } }

$fake_min = local_min_macos
begin
  verify_pkg_min_macos!('x.pkg')
  pass('P1 pkg 最低系統版本與 Info.plist 一致時通過')
rescue UserError, NoMethodError, NameError => e
  fail('P1 pkg 最低系統版本與 Info.plist 一致時通過', e.message)
end

$fake_min = '27.2'
expect_raise('P2 pkg 最低系統版本不符時中止', '最低系統版本') { verify_pkg_min_macos!('x.pkg') }

$fake_min = ''
expect_raise('P3 讀不到最低系統版本時中止', '最低系統版本') { verify_pkg_min_macos!('x.pkg') }
define_method(:pkg_versions, real_pkg_versions)

# D1-D3：Frameworks 內任何 dylib 的 minos 高於 Info.plist 的最低系統版本都要被抓到。
# 用 clang 現場編兩個小 dylib（minos 13.0 與 14.0）；沒有 clang 時標示 SKIP。
require 'tmpdir'
if system('which clang >/dev/null 2>&1')
  Dir.mktmpdir('dylibs') do |d|
    File.write(File.join(d, 'a.c'), 'int f(void){return 1;}')
    system('clang', '-dynamiclib', '-mmacosx-version-min=13.0', File.join(d, 'a.c'), '-o', File.join(d, 'libok.dylib'))
    begin
      bad = dylib_minos_violations(d, '13.0')
      bad.empty? ? pass('D1 minos 等於 13.0 時沒有違規') : fail('D1 minos 等於 13.0 時沒有違規', bad.inspect)
    rescue NoMethodError, NameError => e
      fail('D1 minos 等於 13.0 時沒有違規', e.message)
    end
    system('clang', '-dynamiclib', '-mmacosx-version-min=14.0', File.join(d, 'a.c'), '-o', File.join(d, 'libhigh.dylib'))
    bad = (dylib_minos_violations(d, '13.0') rescue [])
    bad.any? { |l| l.include?('libhigh.dylib') && l.include?('14.0') } && bad.none? { |l| l.include?('libok.dylib') } ?
      pass('D2 minos 14.0 的 dylib 被列為違規') : fail('D2 minos 14.0 的 dylib 被列為違規', bad.inspect)
  end
else
  puts 'SKIP  D1/D2 沒有 clang'
  $skips += 2
end
expect_raise('D3 pkg 內 dylib minos 檢查：無法展開時中止', '讀不出') do
  Tempfile.create(['notapkg', '.pkg']) { |f| f.write('x'); f.flush; verify_pkg_dylib_minos!(f.path) }
end

puts "\n#{$checks - $failures}/#{$checks} passed#{$skips.zero? ? '' : " (#{$skips} skipped)"}"
exit($failures.zero? ? 0 : 1)
