# Sourced by process.sh while the ordinary process list is disabled.
wait_for_process_request '{"scope":"agent"}' --slurpfile fixture "$root/fixture.json" '
  ($fixture[0]) as $p |
  .pid == $p.agent and .start_ticks == $p.agent_start and
  .sampled_at_ms > 0 and .list_scan == null and .resource.rss_bytes > 0 and
  .resource.threads > 0 and
  (.resource.cpu_pct | type == "number" and . >= 0) and
  .transport.connected == true and .transport.buffered_bytes >= 0 and
  (.transport.acked_seq | tonumber) > 0 and
  any(.modules[]?; .module_id == "sys" and (.timing.latest_ms | type == "number"))
'
wait_for_process_request '{"scope":"agent","threads":true}' --slurpfile fixture "$root/fixture.json" '
  ($fixture[0].agent) as $pid |
  .pid == $pid and (.threads.rows | type == "array" and length > 0) and
  any(.threads.rows[]; .tid == $pid)
'
snapshot | jq -e '.error == "denied" and (has("rows") | not)' >/dev/null
if [[ -n "${PILOTD_PLAYWRIGHT_CORE:-}" ]]; then
  node tests/e2e/process/diagnostics-browser.cjs "$origin"
fi
echo "Agent diagnostics with process list disabled E2E PASS"
