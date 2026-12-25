use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use pilotd_proto::v1::CpuDetailSnapshot;
use tokio::sync::watch;
use tokio_stream::{wrappers::WatchStream, StreamExt};
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::collector::sys::CpuDetailCollector;
use crate::scheduler::CpuDetailLease;
use crate::source::FsProcSource;
use crate::transport::AgentGrpcClient;

pub(super) async fn run(
    mut client: AgentGrpcClient,
    conn_id: String,
    proc_root: PathBuf,
    mut leases: watch::Receiver<Option<CpuDetailLease>>,
    cancel: CancellationToken,
) {
    let source = FsProcSource::new(proc_root);
    loop {
        let target = leases.borrow_and_update().clone();
        let Some(lease) = target else {
            tokio::select! {
                _ = cancel.cancelled() => return,
                changed = leases.changed() => if changed.is_err() { return; },
            }
            continue;
        };

        let (latest, snapshots) = watch::channel(None);
        let mut retry = false;
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            changed = leases.changed() => if changed.is_err() { return; },
            result = client.send_cpu_detail_stream(
                &conn_id, WatchStream::new(snapshots).filter_map(|snapshot| snapshot),
            ) => {
                if let Err(err) = result {
                    debug!(error = %err, "CPU detail stream closed");
                    if err.code() == tonic::Code::Unimplemented {
                        return;
                    }
                }
                retry = true;
            }
            _ = collect(&source, lease, latest) => retry = true,
        }
        if retry {
            tokio::select! {
                _ = cancel.cancelled() => return,
                changed = leases.changed() => if changed.is_err() { return; },
                _ = tokio::time::sleep(Duration::from_secs(1)) => {},
            }
        }
    }
}

async fn collect(
    source: &FsProcSource,
    lease: CpuDetailLease,
    latest: watch::Sender<Option<CpuDetailSnapshot>>,
) {
    let mut collector = CpuDetailCollector::default();
    let mut ticks = tokio::time::interval(Duration::from_millis(lease.interval_ms.into()));
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        ticks.tick().await;
        let source = source.clone();
        let collected_at_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let result = tokio::task::spawn_blocking(move || {
            let samples = collector.collect(&source, Instant::now());
            (collector, samples)
        })
        .await;
        let Ok((next, cores)) = result else {
            return;
        };
        collector = next;
        match cores {
            Ok(cores) => {
                latest.send_replace(Some(CpuDetailSnapshot {
                    lease_id: lease.id.clone(),
                    collected_at_ms,
                    cores,
                }));
            }
            Err(err) => debug!(error = %err, "CPU detail read failed"),
        }
    }
}
