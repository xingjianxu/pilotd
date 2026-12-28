use crate::{arch, aur, policy, Result};
use pilotd_packages::*;
use std::{
    collections::{HashSet, VecDeque},
    sync::{mpsc, Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
pub struct Jobs {
    active: Option<Job>,
    history: VecDeque<PackageTask>,
    pub matches: Arc<Mutex<HashSet<String>>>,
}
struct Job {
    owner: (String, String),
    work: Work,
    approve: mpsc::SyncSender<()>,
}
#[derive(Clone, Default)]
pub struct Work(Arc<Mutex<State>>);
#[derive(Default)]
struct State {
    view: PackageTask,
    cancel: bool,
    done: bool,
}
fn token() -> String {
    format!("{:032x}", rand::random::<u128>())
}

impl Work {
    pub fn check(&self) -> Result<()> {
        if self.0.lock().unwrap().cancel {
            return Err("已取消".into());
        }
        Ok(())
    }
    pub fn stage(&self, stage: &str, detail: &str, progress: u32) {
        let mut state = self.0.lock().unwrap();
        state.view.stage = stage.into();
        state.view.detail = detail.into();
        state.view.progress = progress.min(100);
    }
    pub fn changes(&self, changes: Vec<PackageChange>) -> Result<()> {
        if serde_json::to_vec(&changes)?.len() > LIMIT / 2 {
            return Err("变更清单超出上限，未执行".into());
        }
        self.0.lock().unwrap().view.changes = changes;
        Ok(())
    }
    fn confirm(&self, rx: &mpsc::Receiver<()>, files: Vec<PackageFile>) -> Result<()> {
        let review = !files.is_empty();
        if serde_json::to_vec(&files)?.len() > LIMIT / 2 {
            return Err("构建文件超出审阅上限".into());
        }
        {
            let mut state = self.0.lock().unwrap();
            if state.cancel {
                return Err("已取消".into());
            }
            let t = &mut state.view;
            t.stage = if review { "review" } else { "ready" }.into();
            t.files = files;
            t.detail = if review {
                "请审阅全部构建文件"
            } else {
                "请确认主机变更清单"
            }
            .into();
            t.ticket = token();
            t.progress = 0;
        }
        rx.recv_timeout(Duration::from_secs(900))
            .map_err(|_| "确认已过期")?;
        self.check()?;
        let p = policy().map_err(|_| "无法读取本机授权")?;
        if !p.allow_query || !p.allow_manage || (self.0.lock().unwrap().view.aur && !p.allow_aur) {
            return Err("本机已撤销授权".into());
        }
        Ok(())
    }
    fn finish(&self, result: Result<()>) {
        let mut state = self.0.lock().unwrap();
        let cancelled = state.cancel;
        let t = &mut state.view;
        t.ticket.clear();
        t.files.clear();
        t.cancellable = false;
        if cancelled {
            t.stage = "cancelled".into();
            t.detail = "已取消".into()
        } else if let Err(e) = result {
            t.stage = "failed".into();
            t.detail = e.to_string().chars().take(360).collect()
        } else {
            t.stage = "done".into();
            t.progress = 100;
        }
        eprintln!(
            "package task {} {} {} changes={}",
            t.id,
            t.title,
            t.stage,
            t.changes.len()
        );
        state.done = true;
    }
}

impl Job {
    fn snapshot(&self, owner: &(String, String)) -> PackageTask {
        let mut task = self.work.0.lock().unwrap().view.clone();
        if self.owner != *owner {
            task.ticket.clear();
            task.files.clear()
        }
        task
    }
    fn respond(
        &self,
        owner: &(String, String),
        id: &str,
        approval: Option<(&str, &str)>,
    ) -> Result<()> {
        let mut state = self.work.0.lock().unwrap();
        let t = &mut state.view;
        if t.id != id {
            return Err("not_found".into());
        }
        if let Some((stage, ticket)) = approval {
            if self.owner != *owner || t.ticket.is_empty() || ticket != t.ticket || stage != t.stage
            {
                return Err("stale".into());
            }
            t.ticket.clear();
            t.files.clear();
            t.cancellable = stage == "review";
            t.stage = if t.cancellable {
                "building"
            } else {
                "committing"
            }
            .into();
            t.detail.clear();
            self.approve.try_send(()).map_err(|_| "expired")?;
        } else {
            if !t.cancellable {
                return Err("committing".into());
            }
            t.ticket.clear();
            t.cancellable = false;
            state.cancel = true;
            let _ = self.approve.try_send(());
        }
        Ok(())
    }
}

impl Jobs {
    pub fn running(&mut self) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|j| j.work.0.lock().unwrap().done)
        {
            let job = self.active.take().unwrap();
            let mut view = job.snapshot(&job.owner);
            if view.title == "检查更新" || (view.stage == "done" && !view.changes.is_empty()) {
                self.history.retain(|t| t.title != "检查更新")
            }
            if view.title != "检查更新" {
                view.changes.clear()
            }
            self.history.push_front(view);
            self.history.truncate(16);
        }
        self.active.is_some()
    }
    pub fn apply(&mut self, env: Envelope, p: Policy) -> Result<PackageReply> {
        self.running();
        let owner = (env.actor, env.connection);
        let mut wanted = None;
        match env.request {
            req @ (Request::Prepare { .. } | Request::Updates) => {
                if self.active.is_some() {
                    return Err("busy".into());
                }
                let plan = if let Request::Prepare { plan } = req {
                    Some(plan)
                } else {
                    None
                };
                let title = match &plan {
                    Some(plan) => format!(
                        "{} {}",
                        match plan.action {
                            PackageAction::Install => "安装",
                            PackageAction::Remove => "卸载",
                            PackageAction::Upgrade => "全系统升级",
                        },
                        plan.name
                    ),
                    None => "检查更新".into(),
                };
                let view = PackageTask {
                    id: token(),
                    stage: "preparing".into(),
                    title,
                    aur: plan.as_ref().is_some_and(|p| p.source == "aur"),
                    started: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs_f64(),
                    cancellable: true,
                    ..Default::default()
                };
                let work = Work(Arc::new(Mutex::new(State {
                    view,
                    ..Default::default()
                })));
                let (approve, rx) = mpsc::sync_channel(1);
                let matches = self.matches.clone();
                let worker = work.clone();
                std::thread::Builder::new()
                    .name("packages".into())
                    .spawn(move || {
                        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            run(plan, p, &worker, rx, matches)
                        }));
                        worker.finish(
                            r.unwrap_or_else(|_| Err("任务异常退出，请核实主机状态".into())),
                        );
                    })?;
                self.active = Some(Job {
                    owner: owner.clone(),
                    work,
                    approve,
                });
            }
            Request::Tasks => {}
            Request::Task { id } => wanted = Some(id),
            req => {
                let job = self.active.as_ref().ok_or("expired")?;
                if job.work.0.lock().unwrap().view.aur && !p.allow_aur {
                    return Err("denied".into());
                }
                match req {
                    Request::Build { id, ticket } => {
                        job.respond(&owner, &id, Some(("review", &ticket)))?
                    }
                    Request::Commit { id, ticket } => {
                        job.respond(&owner, &id, Some(("ready", &ticket)))?
                    }
                    Request::Cancel { id } => job.respond(&owner, &id, None)?,
                    _ => return Err("invalid_request".into()),
                }
            }
        }
        let tasks: Vec<_> = self
            .active
            .iter()
            .map(|j| j.snapshot(&owner))
            .chain(self.history.iter().cloned())
            .filter(|t| wanted.as_ref().is_none_or(|id| id == &t.id))
            .map(|mut t| {
                if !p.allow_aur {
                    t.files.clear();
                    t.changes.retain(|c| c.source != "aur");
                    if t.aur {
                        t.ticket.clear()
                    }
                }
                t
            })
            .collect();
        if tasks.is_empty() && wanted.is_some() {
            return Err("not_found".into());
        }
        Ok(PackageReply {
            tasks,
            ..Default::default()
        })
    }
}

fn run(
    plan: Option<PackagePlan>,
    policy: Policy,
    w: &Work,
    rx: mpsc::Receiver<()>,
    matches: Arc<Mutex<HashSet<String>>>,
) -> Result<()> {
    let dir = tempfile::tempdir_in("/var/cache/pilotd-packages")?;
    let sync = plan
        .as_ref()
        .is_none_or(|p| p.action != PackageAction::Remove);
    w.stage("preparing", "读取软件包数据库", 0);
    let mut db = arch::open(sync.then_some(dir.path()), w)?;
    w.check()?;
    let Some(plan) = plan else {
        return arch::updates(&db, policy, w, matches);
    };
    let mut files = vec![];
    if plan.source == "aur" {
        let graph = aur::resolve(&db, &plan.name, w)?;
        w.confirm(&rx, graph.review())?;
        files = aur::build(&db, graph, dir.path(), w)?;
    }
    let changes = arch::transaction(&mut db, &plan, &files, None, w)?;
    drop(db);
    if changes.is_empty() {
        w.stage("resolving", "无需变更", 100);
        return Ok(());
    }
    w.changes(changes.clone())?;
    w.confirm(&rx, vec![])?;
    let mut live = arch::open(None, w)?;
    if sync {
        arch::refresh(&mut live, w)?;
    }
    arch::transaction(&mut live, &plan, &files, Some(&changes), w)?;
    matches.lock().unwrap().clear();
    w.stage("committing", "事务已完成", 100);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting() -> (Job, mpsc::Receiver<()>) {
        let (approve, rx) = mpsc::sync_channel(1);
        let work = Work::default();
        work.0.lock().unwrap().view = PackageTask {
            id: token(),
            ticket: token(),
            stage: "ready".into(),
            cancellable: true,
            ..Default::default()
        };
        (
            Job {
                owner: ("session".into(), "connection".into()),
                work,
                approve,
            },
            rx,
        )
    }

    #[test]
    fn approval_bound_to_caller_connection_stage_and_ticket() {
        let (job, rx) = waiting();
        let t = job.snapshot(&job.owner);
        let approve = Some(("ready", t.ticket.as_str()));
        for other in [
            ("other".into(), "connection".into()),
            ("session".into(), "new".into()),
        ] {
            assert!(job.snapshot(&other).ticket.is_empty());
            assert!(job.respond(&other, &t.id, approve).is_err());
        }
        assert!(job
            .respond(&job.owner, &t.id, Some(("review", &t.ticket)))
            .is_err());
        assert!(job
            .respond(&job.owner, &t.id, Some(("ready", "wrong")))
            .is_err());
        assert!(rx.try_recv().is_err());
        job.respond(&job.owner, &t.id, approve).unwrap();
        rx.try_recv().unwrap();
        assert!(job.respond(&job.owner, &t.id, approve).is_err());
        assert!(job.respond(&job.owner, &t.id, None).is_err());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn cancel_and_timeout_invalidate_approval() {
        let (job, rx) = waiting();
        let t = job.snapshot(&job.owner);
        job.respond(&job.owner, &t.id, None).unwrap();
        rx.try_recv().unwrap();
        assert!(job.work.check().is_err());
        assert!(job
            .respond(&job.owner, &t.id, Some(("ready", &t.ticket)))
            .is_err());

        let (job, rx) = waiting();
        let t = job.snapshot(&job.owner);
        drop(rx);
        assert_eq!(
            job.respond(&job.owner, &t.id, Some(("ready", &t.ticket)))
                .unwrap_err()
                .to_string(),
            "expired"
        );
    }
}
