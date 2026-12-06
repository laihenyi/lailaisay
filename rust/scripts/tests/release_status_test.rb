#!/usr/bin/env ruby
# rust/scripts/release_status.rb 離線單元測試（不連線）。
require_relative "../release_status"

$checks = 0
$failures = 0

def assert_eq(name, actual, expected)
  $checks += 1
  if actual == expected
    puts "PASS  #{name}"
  else
    $failures += 1
    puts "FAIL  #{name} (expected=#{expected.inspect}, actual=#{actual.inspect})"
  end
end

def assert_includes(name, text, needle)
  $checks += 1
  if text.to_s.include?(needle)
    puts "PASS  #{name}"
  else
    $failures += 1
    puts "FAIL  #{name} (#{text.inspect} does not include #{needle.inspect})"
  end
end

raw_asc = JSON.generate({
  "data" => [
    { "id" => "v12", "attributes" => { "versionString" => "1.2", "appVersionState" => "READY_FOR_DISTRIBUTION", "releaseType" => "MANUAL" } },
    { "id" => "v13", "attributes" => { "versionString" => "1.3", "appVersionState" => "WAITING_FOR_REVIEW", "releaseType" => "AFTER_APPROVAL" } }
  ]
})
parsed = ReleaseStatus.latest_asc_version(raw_asc)
assert_eq("picks highest versionString 1.3", parsed[:version], "1.3")
assert_eq("reads state", parsed[:state], "WAITING_FOR_REVIEW")

r_review = ReleaseStatus.mac_report(parsed, "1.2")
assert_eq("waiting review is not live", r_review[:live], false)
assert_eq("waiting review exit code 2", ReleaseStatus.exit_code(r_review), 2)
assert_includes("waiting review hint", r_review[:hint], "審核中")

r_proc = ReleaseStatus.mac_report({ version: "1.3", state: "PROCESSING_FOR_DISTRIBUTION", release_type: "AFTER_APPROVAL", id: "v13" }, "1.2")
assert_includes("processing hint", r_proc[:hint], "自動上架")

r_manual_pend = ReleaseStatus.mac_report({ version: "1.3", state: "PENDING_DEVELOPER_RELEASE", release_type: "MANUAL", id: "v13" }, "1.2")
assert_includes("pending developer release command", r_manual_pend[:hint], "asc versions release --version-id v13")

r_live = ReleaseStatus.mac_report({ version: "1.3", state: "READY_FOR_DISTRIBUTION", release_type: "AFTER_APPROVAL", id: "v13" }, "1.3")
assert_eq("matching public version is live", r_live[:live], true)
assert_eq("live exit code 0", ReleaseStatus.exit_code(r_live), 0)

puts "\n#{$checks - $failures}/#{$checks} passed"
exit($failures.zero? ? 0 : 1)
