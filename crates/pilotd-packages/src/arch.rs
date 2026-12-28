//! ALPM is also the version comparator, dependency solver and transaction lock.
//! Never hold the real database lock while waiting for a browser confirmation.
use crate::{
    aur,
    jobs::{Jobs, Work},
    Result,
};
use alpm::{Alpm, Package, PackageReason, TransFlag, Usage};
use alpm_utils::config::Config;
use pilotd_packages::*;
use std::{
    collections::HashSet,
    ffi::CString,
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
    sync::{Arc, Mutex},
};

fn configured(c: &Config) -> Result<Alpm> {
    let mut db = alpm_utils::alpm_with_conf(c)?;
    db.set_ignoregroups(c.ignore_group.iter())?;
    Ok(db)
}

pub fn open(staging: Option<&Path>, w: &Work) -> Result<Alpm> {
    let mut c = Config::new()?;
    if Path::new(&c.db_path).join("db.lck").exists() {
        return Err("pacman 数据库已锁定，请等待其他事务结束".into());
    }
    if let Some(root) = staging {
        // The alpm download user must be able to traverse to sync/download-*.
        fs::set_permissions(root, fs::Permissions::from_mode(0o711))?;
        let tmp = root.join("db");
        fs::create_dir(&tmp)?;
        symlink(Path::new(&c.db_path).join("local"), tmp.join("local"))?;
        c.db_path = tmp.to_string_lossy().into_owned();
        c.log_file = "/dev/null".into();
    }
    let mut db = configured(&c)?;
    if staging.is_some() {
        refresh(&mut db, w)?;
    }
    Ok(db)
}

pub fn refresh(db: &mut Alpm, w: &Work) -> Result<()> {
    w.stage("syncing", "同步仓库数据库", 0);
    db.syncdbs_mut()
        .update(false)
        .map_err(|e| format!("仓库同步失败 · {e}"))?;
    w.check()
}

fn origin<'a>(db: &'a Alpm, name: &str) -> &'a str {
    db.syncdbs()
        .into_iter()
        .find(|repo| repo.pkg(name).is_ok())
        .map_or("foreign", |r| r.name())
}
pub fn installed(db: &Alpm, name: &str) -> String {
    db.localdb()
        .pkg(name)
        .ok()
        .map(|p| p.version().to_string())
        .unwrap_or_default()
}
fn row(db: &Alpm, p: &Package, source: &str, detail: bool) -> PackageRow {
    let local = db.localdb().pkg(p.name()).ok();
    let mut r = PackageRow {
        name: p.name().into(),
        source: source.into(),
        version: p.version().to_string(),
        installed: installed(db, p.name()),
        description: p.desc().unwrap_or_default().into(),
        size: p.isize() as f64,
        download: p.size() as f64,
        date: local.and_then(|p| p.install_date()).unwrap_or_default() as f64,
        dependency: local.is_some_and(|p| p.reason() == PackageReason::Depend),
        ..Default::default()
    };
    if detail {
        r.url = p.url().unwrap_or_default().into();
        r.licenses = p.licenses().into_iter().map(String::from).collect();
        r.depends = p.depends().into_iter().map(|d| d.to_string()).collect();
        if let Some(l) = local {
            r.required_by = l.required_by().into_iter().collect();
        }
    }
    r
}

pub fn query(req: &Request, policy: Policy, jobs: &Jobs) -> Result<PackageReply> {
    let db = configured(&Config::new()?)?;
    let mut reply = PackageReply {
        repos: db.syncdbs().into_iter().map(|r| r.name().into()).collect(),
        ..Default::default()
    };
    let matches = if policy.allow_aur {
        jobs.matches.lock().unwrap().clone()
    } else {
        HashSet::new()
    };
    let f = match req {
        Request::List { filter } | Request::Search { filter } => filter,
        Request::Detail { name, source } => {
            let mut item = match source.as_str() {
                "aur" => aur::info(std::slice::from_ref(name))?
                    .pop()
                    .ok_or("not_found")?
                    .row(&db),
                "local" => row(
                    &db,
                    db.localdb().pkg(name.as_str()).map_err(|_| "not_found")?,
                    origin(&db, name),
                    true,
                ),
                _ => row(
                    &db,
                    db.syncdbs()
                        .into_iter()
                        .find(|r| r.name() == source)
                        .and_then(|r| r.pkg(name.as_str()).ok())
                        .ok_or("not_found")?,
                    source,
                    true,
                ),
            };
            item.aur_match = matches.contains(name);
            reply.rows.push(item);
            return Ok(reply);
        }
        _ => return Err("invalid_request".into()),
    };
    let q = f.q.trim().to_lowercase();
    let contains = |p: &Package| {
        q.is_empty()
            || p.name().to_lowercase().contains(&q)
            || p.desc().unwrap_or_default().to_lowercase().contains(&q)
    };
    let rows = &mut reply.rows;
    if matches!(req, Request::List { .. }) {
        for p in db.localdb().pkgs() {
            reply.installed += 1;
            reply.size += p.isize() as f64;
            let source = origin(&db, p.name());
            if source == "foreign" {
                reply.foreign += 1
            }
            let aur_match = source == "foreign" && matches.contains(p.name());
            if !contains(p)
                || !(f.source.is_empty() || f.source == source || f.source == "aur" && aur_match)
            {
                continue;
            }
            let mut r = row(&db, p, source, false);
            r.aur_match = aur_match;
            if f.reason == "orphan" {
                r.orphan =
                    r.dependency && p.required_by().is_empty() && p.optional_for().is_empty();
                if !r.orphan {
                    continue;
                }
            }
            if f.reason == "explicit" && r.dependency || f.reason == "dependency" && !r.dependency {
                continue;
            }
            rows.push(r);
        }
    } else {
        for repo in db.syncdbs() {
            if (!f.source.is_empty() && f.source != repo.name())
                || !repo.usage()?.contains(Usage::SEARCH)
            {
                continue;
            }
            for p in repo.pkgs().into_iter().filter(|p| contains(p)) {
                rows.push(row(&db, p, repo.name(), false))
            }
        }
        if policy.allow_aur && (f.source.is_empty() || f.source == "aur") {
            match aur::search(&q) {
                Ok(pkgs) => rows.extend(pkgs.into_iter().map(|pkg| pkg.row(&db))),
                Err(_) => reply.warning = "AUR 查询失败或结果过多，请缩小范围后重试".into(),
            }
        }
    }
    rows.sort_by(|a, b| {
        match f.sort.as_str() {
            "size" => b.size.total_cmp(&a.size),
            "date" => b.date.total_cmp(&a.date),
            _ => (a.name != q).cmp(&(b.name != q)),
        }
        .then(a.name.cmp(&b.name))
    });
    reply.total = rows.len() as u32;
    reply.rows = std::mem::take(rows)
        .into_iter()
        .skip(f.page as usize * 50)
        .take(50)
        .collect();
    Ok(reply)
}

pub fn updates(db: &Alpm, p: Policy, w: &Work, matches: Arc<Mutex<HashSet<String>>>) -> Result<()> {
    let mut names = vec![];
    let mut changes = vec![];
    for local in db.localdb().pkgs() {
        if local.should_ignore() {
            continue;
        }
        if let Some(new) = local.sync_new_version(db.syncdbs()) {
            changes.push(PackageChange {
                name: new.name().into(),
                source: new.db().unwrap().name().into(),
                before: local.version().to_string(),
                after: new.version().to_string(),
                download: new.size() as f64,
                ..Default::default()
            });
        } else if p.allow_aur && origin(db, local.name()) == "foreign" && package_name(local.name())
        {
            names.push(local.name().to_owned());
        }
    }
    let mut candidates = HashSet::new();
    let mut note = "检查已完成";
    for chunk in names.chunks(20) {
        w.check()?;
        w.stage("checking", "比对 AUR 包版本", 0);
        let Ok(result) = aur::info(chunk) else {
            note = "仓库检查已完成，AUR 查询不完整";
            break;
        };
        for pkg in result {
            let before = installed(db, &pkg.name);
            if alpm::vercmp(&*pkg.version, &*before).is_gt() {
                changes.push(PackageChange {
                    name: pkg.name.clone(),
                    source: "aur".into(),
                    before,
                    after: pkg.version,
                    ..Default::default()
                })
            }
            candidates.insert(pkg.name);
        }
    }
    *matches.lock().unwrap() = candidates;
    w.changes(changes)?;
    w.stage("checking", note, 100);
    Ok(())
}

fn held(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|pat| {
        let (Ok(pattern), Ok(name)) = (CString::new(pat.as_str()), CString::new(name)) else {
            return true;
        };
        // SAFETY: both strings are live, NUL-terminated C strings.
        unsafe { libc::fnmatch(pattern.as_ptr(), name.as_ptr(), 0) == 0 }
    })
}

pub fn transaction(
    db: &mut Alpm,
    plan: &PackagePlan,
    files: &[aur::Artifact],
    expected: Option<&[PackageChange]>,
    w: &Work,
) -> Result<Vec<PackageChange>> {
    let conf = Config::new()?;
    w.stage("resolving", "解析依赖与冲突", 0);
    db.set_question_cb((), |question, _| {
        // Removed packages must appear in the reviewed trans_remove list.
        if let alpm::Question::Replace(q) = question.question() {
            q.set_replace(true);
        }
    });
    let remove = plan.action == PackageAction::Remove;
    let mut flags = if remove {
        TransFlag::NONE
    } else {
        TransFlag::NEEDED
    };
    if plan.recursive {
        flags |= TransFlag::RECURSE
    }
    if remove && expected.is_none() {
        flags |= TransFlag::NO_LOCK
    }
    db.trans_init(flags)?;
    if remove {
        db.trans_remove_pkg(
            db.localdb()
                .pkg(plan.name.as_str())
                .map_err(|_| "未安装此包")?,
        )?;
    } else {
        if plan.source == "aur" {
            if !files.iter().any(|f| f.name == plan.name) {
                return Err("缺少目标产物".into());
            }
            for file in files {
                if alpm::compute_sha256sum(file.path.as_str())? != file.digest {
                    return Err("构建产物已变化".into());
                }
                let pkg = db.pkg_load(file.path.as_str(), true, db.local_file_siglevel())?;
                if pkg.name() != file.name || pkg.version().as_str() != file.version {
                    return Err("构建产物身份不匹配".into());
                }
                if pkg.should_ignore() {
                    return Err(format!("本机已忽略包 · {}", file.name).into());
                }
                db.trans_add_pkg(pkg).map_err(|e| e.error)?;
            }
        } else if plan.action == PackageAction::Install {
            let repo = db
                .syncdbs()
                .into_iter()
                .find(|d| d.name() == plan.source)
                .ok_or("未找到仓库")?;
            if !repo.usage()?.contains(Usage::INSTALL) {
                return Err("仓库未允许安装".into());
            }
            let pkg = repo
                .pkg(plan.name.as_str())
                .map_err(|_| "仓库中未找到该包")?;
            if pkg.should_ignore() {
                return Err("本机已忽略此包".into());
            }
            db.trans_add_pkg(pkg).map_err(|e| e.error)?;
        }
        db.sync_sysupgrade(false)?;
    }
    db.trans_prepare()
        .map_err(|e| format!("依赖或冲突检查失败 · {e}"))?;
    let mut changes = vec![];
    for p in db.trans_remove() {
        changes.push(PackageChange {
            name: p.name().into(),
            source: "local".into(),
            before: p.version().to_string(),
            held: held(&conf.hold_pkg, p.name()),
            ..Default::default()
        });
    }
    for p in db.trans_add() {
        let file = files.iter().find(|f| f.name == p.name());
        changes.push(PackageChange {
            name: p.name().into(),
            source: p.db().map_or("aur", |d| d.name()).into(),
            before: installed(db, p.name()),
            after: p.version().to_string(),
            download: if file.is_some() { 0. } else { p.size() as f64 },
            digest: file
                .map(|f| f.digest.clone())
                .unwrap_or_else(|| p.sha256sum().unwrap_or_default().into()),
            ..Default::default()
        });
    }
    changes.sort_by(|a, b| a.name.cmp(&b.name));
    if let Some(expected) = expected {
        if expected != changes {
            return Err("软件包或依赖已变化，已停止提交。请重新预览并完成全系统升级".into());
        }
        db.set_dl_cb(w.clone(), |name, event, w| {
            if let alpm::DownloadEvent::Progress(data) = event.event() {
                let pc = data.downloaded.saturating_mul(100) / data.total.max(1);
                w.stage("downloading", name, pc.clamp(0, 100) as u32);
            }
        });
        db.set_progress_cb(w.clone(), |_, name, percent, total, pos, w| {
            let pc =
                ((pos.saturating_sub(1) * 100 + percent.max(0) as usize) / total.max(1)) as u32;
            w.stage("committing", name, pc);
        });
        for c in &changes {
            eprintln!("package {} {} -> {}", c.name, c.before, c.after)
        }
        db.trans_commit()
            .map_err(|e| format!("事务失败 · {e}。请核对系统状态并完成升级"))?;
        db.trans_release()?;
        for file in files.iter().filter(|f| f.name != plan.name) {
            if changes
                .iter()
                .any(|c| c.name == file.name && c.before.is_empty())
            {
                db.localdb()
                    .pkg(file.name.as_str())?
                    .set_reason(PackageReason::Depend)?;
            }
        }
    }
    Ok(changes)
}
