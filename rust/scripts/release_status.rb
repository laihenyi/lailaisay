#!/usr/bin/env ruby
# 查詢 lailaisay Mac App Store 正式版上架狀態（App Store Connect + 公開 Mac App Store 頁）。
# 移植自 PilotApp_Flutter_Standalone/scripts/release_status.rb。
#
# 結束碼：公開商店已是最新版 → 0；尚未上架或讀不到 → 2。
# 測試：ruby rust/scripts/tests/release_status_test.rb

require "json"

module ReleaseStatus
  ASC_APP_ID = "6814312066"
  STOREFRONT = "tw"
  VERSION_RE = /\d+\.\d+(?:\.\d+)?/

  REVIEW_STATES = %w[WAITING_FOR_REVIEW IN_REVIEW READY_FOR_REVIEW WAITING_FOR_EXPORT_COMPLIANCE].freeze
  REJECT_STATES = %w[REJECTED METADATA_REJECTED INVALID_BINARY DEVELOPER_REJECTED].freeze
  LIVE_STATES = %w[READY_FOR_DISTRIBUTION READY_FOR_SALE].freeze
  PROCESSING_STATES = %w[ACCEPTED PROCESSING_FOR_DISTRIBUTION PROCESSING_FOR_APP_STORE].freeze

  module_function

  def latest_asc_version(raw)
    data = JSON.parse(raw)["data"]
    return nil unless data.is_a?(Array) && !data.empty?

    v = data.max_by { |d| Gem::Version.new(d.dig("attributes", "versionString").to_s[VERSION_RE] || "0") }
    a = v["attributes"]
    {
      version: a["versionString"],
      state: a["appVersionState"] || a["appStoreState"],
      release_type: a["releaseType"],
      id: v["id"]
    }
  rescue JSON::ParserError, TypeError
    nil
  end

  def itunes_version(raw)
    d = JSON.parse(raw)
    d["resultCount"].to_i.positive? ? d["results"][0]["version"] : nil
  rescue JSON::ParserError, TypeError, NoMethodError
    nil
  end

  def mac_report(asc, public_version)
    return { live: false, line: "macOS：讀不到 App Store Connect 版本（asc 未登入或連線失敗）", hint: nil } unless asc

    v = asc[:version]
    state = asc[:state]
    line = "macOS #{v}：#{state}（發布方式 #{asc[:release_type]}），公開商店 #{public_version || '讀不到'}"
    if LIVE_STATES.include?(state)
      return { live: true, line: line, hint: nil } if public_version == v

      { live: false, line: line, hint: "後台已上架，公開頁仍是舊版：Apple 快取，通常數小時內更新，稍後再查。" }
    elsif PROCESSING_STATES.include?(state)
      { live: false, line: line, hint: "已核准，Apple 處理發布中，處理完自動上架；不需操作，稍後再查。" }
    elsif state == "PENDING_APPLE_RELEASE"
      { live: false, line: line, hint: "已核准，Apple 暫緩發布，到時自動上架；不需操作。" }
    elsif state == "PENDING_DEVELOPER_RELEASE"
      { live: false, line: line,
        hint: "已核准，等你發布：asc versions release --version-id #{asc[:id]} --confirm（或到 App Store Connect 按發布）" }
    elsif REVIEW_STATES.include?(state)
      manual = asc[:release_type] == "MANUAL" ? "此版為手動發布，過審後要按發布才會上架。" : ""
      { live: false, line: line, hint: "審核中。#{manual}".strip }
    elsif REJECT_STATES.include?(state)
      { live: false, line: line, hint: "被拒或已撤回：到 App Store Connect 查看原因。" }
    elsif state == "PREPARE_FOR_SUBMISSION"
      { live: false, line: line, hint: "尚未送審：到 rust/ 執行 fastlane mac submit_review。" }
    else
      { live: false, line: line, hint: "狀態 #{state}：到 App Store Connect 查看。" }
    end
  end

  def exit_code(report) = report[:live] ? 0 : 2

  def http_get(url)
    require "open-uri"
    URI.parse(url).open("User-Agent" => "Mozilla/5.0 (Macintosh)", read_timeout: 30, &:read)
  rescue StandardError
    nil
  end

  def fetch_asc
    latest_asc_version(`asc versions list --app #{ASC_APP_ID} --platform MAC_OS --limit 5 --output json 2>/dev/null`)
  end

  def fetch_itunes
    itunes_version(http_get("https://itunes.apple.com/lookup?id=#{ASC_APP_ID}&country=#{STOREFRONT}&nc=#{rand(1 << 30)}"))
  end

  def main
    r = mac_report(fetch_asc, fetch_itunes)
    puts "#{r[:live] ? '✓' : '…'} #{r[:line]}"
    puts "  → #{r[:hint]}" if r[:hint]
    exit_code(r)
  end
end

exit(ReleaseStatus.main) if $PROGRAM_NAME == __FILE__
