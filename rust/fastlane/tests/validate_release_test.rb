#!/usr/bin/env ruby
# Fastfile 送審前檢查、商店文字長度防呆、build 綁定與 AFTER_APPROVAL 發布方式的離線回歸測試。
# 改寫自 PilotApp_Flutter_Standalone/ios/fastlane/tests/validate_release_test.rb。
#
# 執行（任何目錄皆可，不連線、不上傳）：
#   ruby rust/fastlane/tests/validate_release_test.rb

require "fileutils"
require "json"
require "tmpdir"

FASTFILE = File.expand_path("../Fastfile", __dir__)

$checks = 0
$failures = 0

def pass(name)
  $checks += 1
  puts "PASS  #{name}"
end

def fail(name, detail = nil)
  $checks += 1
  $failures += 1
  puts "FAIL  #{name}"
  Array(detail).each { |l| puts "      #{l}" }
end

class UserError < StandardError; end

module UI
  class << self
    def log = (@log ||= [])
    def reset! = (@log = [])
    def message(m) = log << [:message, m.to_s]
    def important(m) = log << [:important, m.to_s]
    def success(m) = log << [:success, m.to_s]
    def error(m) = log << [:error, m.to_s]
    def user_error!(m) = raise(UserError, m.to_s)
  end
end

LANES = {}
def default_platform(*); end
def desc(*); end
def lane(name, &blk) = (LANES[name] = blk)
def platform(_name, &blk) = blk.call
def sh(*); end
def app_store_connect_api_key(**); {}; end
def sleep(*); end

load FASTFILE

# --- T1-T4: verify_metadata_lengths! / verify_review_notes! ---
Dir.mktmpdir("meta-ok") do |dir|
  FileUtils.mkdir_p(File.join(dir, "zh-Hant"))
  FileUtils.mkdir_p(File.join(dir, "review_information"))
  File.write(File.join(dir, "zh-Hant", "name.txt"), "lailaisay")
  File.write(File.join(dir, "zh-Hant", "subtitle.txt"), "按住說話，語音變文字")
  File.write(File.join(dir, "zh-Hant", "keywords.txt"), "語音輸入,Whisper")
  File.write(File.join(dir, "zh-Hant", "release_notes.txt"), "1.3 更新")
  File.write(File.join(dir, "review_information", "notes.txt"), "ok")
  begin
    verify_metadata_lengths!(dir)
    pass("T1 合法商店文字與審核說明通過字數檢查")
  rescue UserError => e
    fail("T1 合法商店文字", [e.message])
  end
end

Dir.mktmpdir("meta-over-sub") do |dir|
  FileUtils.mkdir_p(File.join(dir, "zh-Hant"))
  File.write(File.join(dir, "zh-Hant", "subtitle.txt"), "一" * 31)
  begin
    verify_metadata_lengths!(dir)
    fail("T2 副標題超長未攔截")
  rescue UserError => e
    e.message.include?("subtitle.txt") ? pass("T2 副標題超過 30 字元時中止") : fail("T2 錯誤訊息", [e.message])
  end
end

Dir.mktmpdir("meta-over-notes") do |dir|
  FileUtils.mkdir_p(File.join(dir, "review_information"))
  File.write(File.join(dir, "review_information", "notes.txt"), "a" * 4001)
  begin
    verify_metadata_lengths!(dir)
    fail("T3 審核說明超長未攔截")
  rescue UserError => e
    e.message.include?("4000") ? pass("T3 審核說明超過 4000 字元時中止") : fail("T3 錯誤訊息", [e.message])
  end
end

# 驗證真實 repo metadata 全部符合上限
begin
  verify_metadata_lengths!
  pass("T4 真實 rust/fastlane/metadata 全部符合字數上限")
rescue UserError => e
  fail("T4 真實 metadata 超出上限", [e.message])
end

# --- T5-T8: assert_submission_ready! ---
$stub_report = nil
$stub_exists = nil
def asc_validate_report(_version) = $stub_report
def asc_version_exists?(_version) = $stub_exists

def report_of(blocking: 0, errors: 0, warnings: 0, checks: [], steps: [])
  {
    "summary" => { "blocking" => blocking, "errors" => errors, "warnings" => warnings, "infos" => 0 },
    "checks" => checks,
    "remediation" => { "steps" => steps }
  }
end

UI.reset!
$stub_report = report_of(blocking: 0, warnings: 1, checks: [
  { "id" => "metadata.required.subtitle", "severity" => "warning", "locale" => "en-US", "message" => "missing" }
])
begin
  assert_submission_ready!("1.3")
  hinted = UI.log.any? { |lvl, msg| lvl == :important && msg.include?("update_metadata") }
  hinted ? pass("T5 blocking=0 放行且對空白副標題給出提示") : fail("T5 缺少副標題提示", [UI.log.inspect])
rescue UserError => e
  fail("T5 blocking=0 不應中止", [e.message])
end

UI.reset!
$stub_report = report_of(blocking: 1, errors: 1, steps: [
  { "blocking" => true, "checkId" => "build.required", "message" => "no build", "remediation" => "attach build" }
])
begin
  assert_submission_ready!("1.3")
  fail("T6 blocking>0 未中止")
rescue UserError => e
  e.message.include?("build.required") ? pass("T6 blocking>0 中止並印出修正步驟") : fail("T6 訊息不符", [e.message])
end

UI.reset!
$stub_report = nil
$stub_exists = false
begin
  assert_submission_ready!("1.3")
  fail("T7 ASC 無此版本未提示建立")
rescue UserError => e
  e.message.include?("asc versions create") ? pass("T7 ASC 沒有版本時提示建立 MAC_OS 版本") : fail("T7 訊息不符", [e.message])
end

# --- T8-T10: ensure_release_type! ---
FakeVersion = Struct.new(:release_type, :updated_type) do
  def update(attributes:)
    FakeVersion.new(updated_type || attributes[:release_type], nil)
  end
end

UI.reset!
v_manual = FakeVersion.new("MANUAL", "AFTER_APPROVAL")
begin
  ensure_release_type!(v_manual, "AFTER_APPROVAL")
  pass("T8 MANUAL 成功更新為 AFTER_APPROVAL")
rescue UserError => e
  fail("T8 AFTER_APPROVAL 更新失敗", [e.message])
end

v_stuck = FakeVersion.new("MANUAL", "MANUAL")
begin
  ensure_release_type!(v_stuck, "AFTER_APPROVAL")
  fail("T9 設定沒生效卻沒中止")
rescue UserError => e
  e.message.include?("發布方式設定沒生效") ? pass("T9 發布方式未生效時中止送審") : fail("T9 錯誤訊息", [e.message])
end

# --- T10: release 與 submit_review 都不應再寫死 automatic_release: false ---
src = File.read(FASTFILE)
if src.include?("automatic_release: false")
  fail("T10 Fastfile 不應殘留 automatic_release: false（會蓋成手動發布）")
else
  pass("T10 Fastfile 已改為自動發布（無 automatic_release: false）")
end

# --- T11-T13: assert_no_other_version_in_review! ---
# deliver 的 app_version 會把「可編輯版本」直接改名；審核中的 1.4 因此曾被改成 1.4.1。
module Spaceship; module ConnectAPI; module Platform; MAC_OS = "MAC_OS"; end; end; end unless defined?(Spaceship)
FakeEdit = Struct.new(:version_string, :app_store_state)
FakeApp = Struct.new(:edit) do
  def get_edit_app_store_version(**) = edit
end

begin
  assert_no_other_version_in_review!("1.4.1", FakeApp.new(FakeEdit.new("1.4", "WAITING_FOR_REVIEW")))
  fail("T11 審核中的其他版本未攔截")
rescue UserError => e
  e.message.include?("1.4") && e.message.include?("審核") ? pass("T11 另一個版本在審核中時中止（避免被改名）") : fail("T11 錯誤訊息", [e.message])
end

begin
  assert_no_other_version_in_review!("1.4", FakeApp.new(FakeEdit.new("1.4", "WAITING_FOR_REVIEW")))
  pass("T12 同一版本在審核中時放行（重傳同版 metadata）")
rescue UserError => e
  fail("T12 同版本被誤擋", [e.message])
end

begin
  assert_no_other_version_in_review!("1.4.1", FakeApp.new(FakeEdit.new("1.4", "PREPARE_FOR_SUBMISSION")))
  assert_no_other_version_in_review!("1.4.1", FakeApp.new(nil))
  pass("T13 未送審的草稿版本或沒有可編輯版本時放行")
rescue UserError => e
  fail("T13 草稿版本被誤擋", [e.message])
end

# Exercise the actual lane with the first network operation stubbed out.
def assert_no_other_version_in_review!(*) = raise("Unexpected ASC call")
def system(*args)
  raise "Unexpected command" unless args == ["python3", "-B", File.expand_path("../../scripts/prepare_release.py", __dir__), "verify"]

  $verified_candidate
end

Object.send(:remove_const, :PKG_PATH)
PKG_PATH = File.join(STORE_DIR, "lailaisay.pkg")
$verified_candidate = false
begin
  LANES.fetch(:release).call
  fail("T14 缺少三版檔案時未中止")
rescue UserError => e
  e.message.include?("三版") ? pass("T14 三版驗證失敗，連線到商店前即中止") : fail("T14 錯誤訊息", [e.message])
end
$verified_candidate = true
begin
  verify_three_channels!
  pass("T15 三版檔案通過驗證")
rescue UserError => e
  fail("T15 誤擋已驗證的三版檔案", [e.message])
end

puts "\n#{$checks - $failures}/#{$checks} passed"
exit($failures.zero? ? 0 : 1)
