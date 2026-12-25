# pilotd.v1 Golden Binary Fixtures

Versioned protobuf wire fixtures decoded and validated by `crates/pilotd-proto/tests/contract_and_compat.rs`.

| File | Message | Key assertions |
| --- | --- | --- |
| `v1_hello_req.bin` | `pilotd.v1.HelloReq` | Protocol v1, 16-byte session ID, capabilities, window parameters |
| `v1_telemetry_batch.bin` | `pilotd.v1.TelemetryFrame` (`batch`) | UTC ms timestamp, real zero (`0.0`) vs `DATA_QUALITY_NO_DATA`, `temp_millicelsius`, `loss_ppm`, compact 4B/16B IP, 6B MAC, 32B WG pubkey |
| `v1_sequence_gap.bin` | `pilotd.v1.TelemetryFrame` (`gap`) | Closed interval `[101, 120]` |
| `v1_node_status.bin` | `pilotd.v1.NodeStatusReport` | Module state `PERMISSION_DENIED`, coverage `PARTIAL`, buffer stats |
| `v1_flow_snapshot.bin` | `pilotd.v1.FlowSnapshot` | NAT tuple, compact IPs, `display_truncated`, `acct_available=false`, `client_active_flows` |

Regenerate intentionally only on an approved schema update:
`PILOTD_WRITE_FIXTURES=1 cargo test -p pilotd-proto --test contract_and_compat`.
