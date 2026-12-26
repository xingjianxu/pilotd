# Sourced by process.sh in a new connection with detail permissions enabled.
worker_target="$(fixture_target worker)"
detail_request="$(target_scope "$worker_target" detail)"
threads_request="$(target_scope "$worker_target" threads)"
memory_request="$(target_scope "$worker_target" memory)"
fds_request="$(target_scope "$worker_target" fds)"

wait_for_process_request '{"scope":"list","io":true}' --arg name "$worker_name" '
  .io_available == true and any(.rows[]?; .name == $name and (.write_bps | type == "number"))
'
wait_for_process_request "$detail_request" --argjson target "$worker_target" '
  .pid == $target.pid and .session == $target.session and .start_ticks == $target.start_ticks and
  .sampled_at_ms > 0 and .data.rss_bytes > 0 and (.data.minor_faults | tonumber) > 0 and
  (.data.write_bytes | tonumber) > 0
'
wait_for_process_request "$threads_request" --argjson target "$worker_target" '
  .pid == $target.pid and .start_ticks == $target.start_ticks and
  (.data.threads | length) >= 2 and any(.data.threads[]; .tid == $target.pid)
'
stale="$(jq -c '.start_ticks |= (tonumber + 1 | tostring)' <<<"$detail_request")"
process_request "$stale" | jq -e '.error == "stale_target" and (has("data") | not)' >/dev/null
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/process/details-browser.cjs "$origin" "$worker_name" "$parent_name"
else
  process_request "$memory_request" | jq -e '
    .data.pss_bytes > 0 and .data.rss_bytes >= .data.pss_bytes
  ' >/dev/null
  process_request "$fds_request" | jq -e '
    .data.count >= 8 and .data.sockets >= 2 and .data.pipes >= 2 and .data.files_or_devices >= 1
  ' >/dev/null
fi
process_request "$memory_request" | jq -e '.error == "cooldown"' >/dev/null
process_request "$fds_request" | jq -e '.error == "cooldown"' >/dev/null
echo "Process details E2E PASS"
