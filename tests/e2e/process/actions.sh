# Sourced by process.sh with disposable, same-UID targets.
worker_target="$(fixture_target worker)"
permissions="$(target_scope "$worker_target" permissions)"
process_request "$permissions" | jq -e '(.signals | sort) == ["KILL","STOP","TERM"]' >/dev/null

agent_target="$(fixture_target agent)"
process_request "$(target_scope "$agent_target" permissions)" |
  jq -e '.signals == [] or .error == "protected"' >/dev/null

prepare() {
  local target="$1" signal="$2"
  process_request "$(jq -c --arg signal "$signal" '. + {scope:"prepare",signal:$signal}' <<<"$target")"
}
ticket_request() {
  local target="$1" scope="$2" ticket="$3" signal="$4"
  jq -c --arg scope "$scope" --arg ticket "$ticket" --arg signal "$signal" \
    '. + {scope:$scope,ticket:$ticket,signal:$signal}' <<<"$target"
}
assert_ticket_error() {
  process_request "$1" | jq -e '.error == "ticket_expired"' >/dev/null
}
send_signal() {
  local target="$1" signal="$2" expected="$3" ticket body
  ticket="$(prepare "$target" "$signal" | jq -er '.ticket | select(length > 0)')"
  body="$(ticket_request "$target" commit "$ticket" "$signal")"
  process_request "$body" | jq -e '.status == "sent"' >/dev/null
  assert_ticket_error "$body"
  wait_for_process_request "$(ticket_request "$target" observe "$ticket" "$signal")" --arg result "$expected" '
    .status == $result
  '
}

stale="$(jq -c '.start_ticks |= (tonumber + 1 | tostring)' <<<"$worker_target")"
prepare "$stale" TERM | jq -e '.error == "target_changed" and (has("ticket") | not)' >/dev/null

prepared="$(prepare "$worker_target" TERM)"
jq -e --argjson target "$worker_target" --arg name "$worker_name" '
  .pid == $target.pid and .start_ticks == $target.start_ticks and .name == $name and .signal == "TERM" and
  .expires_in_ms > 0 and (.ticket | length) > 0
' <<<"$prepared" >/dev/null
ticket="$(jq -er .ticket <<<"$prepared")"
commit="$(ticket_request "$worker_target" commit "$ticket" TERM)"
other_csrf="$(http --fail -c "$root/other-cookies" -d '{"password":"1"}' "$url/auth/login" | jq -er .csrf_token)"
http -b "$root/other-cookies" -H "X-CSRF-Token: $other_csrf" -d "$commit" "$endpoint" |
  jq -e '.error == "ticket_expired" or .error == "denied"' >/dev/null
sleep "$(jq -r '.expires_in_ms / 1000 + 0.2' <<<"$prepared")"
assert_ticket_error "$commit"

send_signal "$worker_target" STOP stopped
send_signal "$worker_target" CONT continued
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/process/actions-browser.cjs "$origin" "$spare_name" "$(jq -r .spare "$root/fixture.json")"
else
  send_signal "$(fixture_target spare)" KILL exited
fi
send_signal "$worker_target" TERM exited
wait_for --arg worker "$worker_name" --arg spare "$spare_name" '
  .sampled_at_ms > 0 and all(.rows[]; .name != $worker and .name != $spare)
'
echo "Authorized process operations E2E PASS"
