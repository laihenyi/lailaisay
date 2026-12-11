#!/usr/bin/env ruby
# wait_for_asc_build 的回歸測試：build 尚未出現（false）時必須重試，不可第一次就放棄。
# 成因：altool 上傳成功後，ASC 約 1 分鐘才列出 build；舊版把 false 當成最終答案，
# 導致上傳成功卻被報成失敗。不連線、不上傳。
class UserError < StandardError; end
module UI
  def self.user_error!(m) = raise(UserError, m)
  def self.success(m) = nil
  def self.important(m) = nil
  def self.message(m) = nil
end
def default_platform(*); end
def app_store_connect_api_key(**); {}; end
def desc(*); end
def lane(*_a, &_b); end
def platform(*_a, &_b); end
def sh(*_a, **_k) = ''
$slept = 0
def sleep(n); $slept += n; end
load File.expand_path('../Fastfile', __dir__)

$answers = []
$queries = 0
def asc_build_present?(_n)
  $queries += 1
  $answers.shift
end

$failures = 0
def check(name, cond, why = nil)
  puts "#{cond ? 'PASS' : 'FAIL'}  #{name}#{cond ? '' : " (#{why})"}"
  $failures += 1 unless cond
end

def run(answers, **kw)
  $answers = answers.dup; $queries = 0; $slept = 0
  [wait_for_asc_build('12', **kw), $queries]
end

r, q = run([false, false, true], attempts: 6, interval: 20)
check('W1 先 false 後 true -> 重試並回 true', r == true && q == 3, "r=#{r.inspect} q=#{q}")

r, q = run([false] * 6, attempts: 6, interval: 20)
check('W2 一直 false -> 查滿次數後回 false', r == false && q == 6, "r=#{r.inspect} q=#{q}")

r, q = run([nil], attempts: 6, interval: 20)
check('W3 查詢失敗 nil -> 回 nil 不猜測', r.nil? && q >= 1, "r=#{r.inspect} q=#{q}")

r, q = run([false, nil, nil, nil, nil, nil], attempts: 6, interval: 20)
check('W6 曾查到不存在、之後查詢失敗 -> 回 false 而非 nil', r == false && q == 6, "r=#{r.inspect} q=#{q}")

r, _ = run([true])
check('W4 第一次就有 -> true 且不等待', r == true && $slept == 0, "r=#{r.inspect} slept=#{$slept}")

r, q = run([false] * 40)
check('W5 預設等待時間至少 9 分鐘', $slept >= 540, "slept=#{$slept}")

puts "#{$failures.zero? ? 'ALL PASS' : "#{$failures} FAILED"}"
exit($failures.zero? ? 0 : 1)
