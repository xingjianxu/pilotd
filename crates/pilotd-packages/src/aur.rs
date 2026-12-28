//! Resolve from passive metadata only. Never source a PKGBUILD on the host.
use crate::{arch::installed, jobs::Work, Result};
use alpm::{Alpm, Depend, Version};
use pilotd_packages::*;
use serde::Deserialize;
use srcinfo::Srcinfo;
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs,
    io::{Cursor, Read},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Component, Path},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Info {
    pub name: String,
    pub version: String,
    package_base: String,
    description: Option<String>,
    maintainer: Option<String>,
    num_votes: u32,
    popularity: f64,
    out_of_date: Option<u64>,
    #[serde(rename = "URL")]
    url: Option<String>,
    #[serde(default)]
    license: Vec<String>,
    #[serde(default)]
    depends: Vec<String>,
}
impl Info {
    pub fn row(self, db: &Alpm) -> PackageRow {
        PackageRow {
            installed: installed(db, &self.name),
            name: self.name,
            source: "aur".into(),
            version: self.version,
            description: self.description.unwrap_or_default(),
            url: self.url.unwrap_or_default(),
            licenses: self.license,
            depends: self.depends,
            maintainer: self.maintainer.unwrap_or_default(),
            votes: self.num_votes,
            popularity: self.popularity,
            outdated: self.out_of_date.is_some(),
            ..Default::default()
        }
    }
}

fn get(path: &str, limit: usize) -> Result<Vec<u8>> {
    let output = Command::new("/usr/bin/curl")
        .args([
            "-q",
            "-fsS",
            "--proto",
            "=https",
            "--max-time",
            "5",
            "--max-filesize",
            &limit.to_string(),
        ])
        .arg(format!("https://aur.archlinux.org/{path}"))
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() || output.stdout.len() > limit {
        return Err("aur_unavailable".into());
    }
    Ok(output.stdout)
}
fn rpc(path: &str) -> Result<Vec<Info>> {
    #[derive(Deserialize)]
    struct Response {
        results: Vec<Info>,
        error: Option<String>,
    }
    let response: Response =
        serde_json::from_slice(&get(path, 4 * 1024 * 1024)?).map_err(|_| "aur_unavailable")?;
    if response.error.is_some()
        || response.results.iter().any(|r| {
            !package_name(&r.name) || !package_name(&r.package_base) || r.version.contains('\0')
        })
    {
        return Err("aur_unavailable".into());
    }
    Ok(response.results)
}
fn escape(s: &str) -> String {
    s.bytes().map(|b| format!("%{b:02X}")).collect()
}
pub fn search(q: &str) -> Result<Vec<Info>> {
    rpc(&format!("rpc/v5/search/{}?by=name-desc", escape(q)))
}
pub fn info(names: &[String]) -> Result<Vec<Info>> {
    let query = names
        .iter()
        .map(|n| format!("arg[]={}", n.replace('+', "%2B")))
        .collect::<Vec<_>>()
        .join("&");
    let mut items = rpc(&format!("rpc/v5/info?{query}"))?;
    items.retain(|p| names.contains(&p.name));
    Ok(items)
}

struct Recipe {
    src: Srcinfo,
    files: BTreeMap<String, String>,
    targets: BTreeSet<String>,
}
fn recipe(base: &str) -> Result<Recipe> {
    let bytes = get(&format!("cgit/aur.git/snapshot/{base}.tar.gz"), LIMIT)?;
    let decoder = flate2::read::GzDecoder::new(Cursor::new(bytes));
    let mut archive = tar::Archive::new(decoder.take(4 * LIMIT as u64));
    let mut files = BTreeMap::new();
    let mut budget = LIMIT / 2;
    for file in archive.entries()? {
        let mut file = file?;
        if file.header().entry_type().is_pax_global_extensions() {
            continue;
        }
        let path = file.path()?;
        let rel = path.strip_prefix(base)?;
        if file.header().entry_type().is_dir() {
            continue;
        }
        if !file.header().entry_type().is_file()
            || !rel.components().all(|p| matches!(p, Component::Normal(_)))
            || files.len() >= 128
            || file.size() > budget as u64
        {
            return Err("无法安全审阅此 AUR 源码包".into());
        }
        let name = rel.to_str().ok_or("文件名无效")?.to_owned();
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|_| "含无法审阅的二进制文件")?;
        budget -= text.len();
        if name.is_empty()
            || name.chars().any(char::is_control)
            || text.contains('\0')
            || files.insert(name, text).is_some()
        {
            return Err("构建文件无效".into());
        }
    }
    let src: Srcinfo = files.get(".SRCINFO").ok_or("缺少 .SRCINFO")?.parse()?;
    if src.pkgbase() != base || !files.contains_key("PKGBUILD") || !src.pkgnames().all(package_name)
    {
        return Err("源码身份不匹配".into());
    }
    Ok(Recipe {
        src,
        files,
        targets: BTreeSet::new(),
    })
}

#[derive(Default)]
pub struct Graph {
    recipes: BTreeMap<String, Recipe>,
    order: Vec<String>,
    repo: BTreeSet<String>,
    runtime: HashSet<String>,
    edges: BTreeMap<String, Vec<String>>,
}
impl Graph {
    pub fn review(&self) -> Vec<PackageFile> {
        let mut files = vec![];
        for base in &self.order {
            for (path, text) in &self.recipes[base].files {
                files.push(PackageFile {
                    path: format!("{base}/{path}"),
                    text: text.clone(),
                });
            }
        }
        files
    }
    fn visit(
        &mut self,
        db: &Alpm,
        spec: &str,
        parents: &mut Vec<String>,
        w: &Work,
    ) -> Result<String> {
        w.check()?;
        let dep = Depend::new(spec);
        let name = dep.name().to_owned();
        if !package_name(&name) || parents.len() >= 24 || self.recipes.len() >= 48 {
            return Err("依赖无效或层级过深".into());
        }
        let item = info(std::slice::from_ref(&name))?
            .pop()
            .ok_or_else(|| format!("无法确定依赖 {name} 的提供者"))?;
        let base = item.package_base;
        if parents.contains(&base) && parents.last() != Some(&base) {
            return Err(format!("AUR 循环依赖 · {base}").into());
        }
        if !self.recipes.contains_key(&base) {
            w.stage("resolving", &format!("解析 AUR · {base}"), 0);
            self.recipes.insert(base.clone(), recipe(&base)?);
        }
        let r = self.recipes.get_mut(&base).unwrap();
        let arch = std::env::consts::ARCH;
        let pkg = r.src.pkg(&name).ok_or("拆分包身份不匹配")?;
        if !pkg.arch().iter().any(|a| a == "any" || a == arch)
            || r.src.version() != item.version
            || !alpm_utils::depends::satisfies_dep(dep.as_ref(), &name, Version::new(item.version))
        {
            return Err(format!("版本或架构不符合要求 · {name}").into());
        }
        if !r.targets.insert(name.clone()) {
            return Ok(name);
        }
        parents.push(base.clone());
        let deps: Vec<_> = r
            .src
            .makedepends()
            .arch(arch)
            .chain(r.src.checkdepends().arch(arch))
            .map(|s| (s.to_owned(), false))
            .chain(pkg.depends().arch(arch).map(|s| (s.to_owned(), true)))
            .collect();
        let mut required = vec![];
        for (spec, runtime) in deps {
            if let Some(p) = db.syncdbs().find_satisfier(spec.as_str()) {
                self.repo.insert(p.name().into());
            } else {
                let child = self.visit(db, &spec, parents, w)?;
                if runtime {
                    required.push(child)
                }
            }
        }
        self.edges.insert(name.clone(), required);
        parents.pop();
        if !parents.contains(&base) {
            self.order.retain(|b| b != &base);
            self.order.push(base);
        }
        Ok(name)
    }
    fn mark_runtime(&mut self, name: String) {
        if self.runtime.insert(name.clone()) {
            for child in self.edges.get(&name).cloned().unwrap_or_default() {
                self.mark_runtime(child)
            }
        }
    }
}
pub fn resolve(db: &Alpm, name: &str, w: &Work) -> Result<Graph> {
    let mut g = Graph::default();
    g.visit(db, name, &mut vec![], w)?;
    g.mark_runtime(name.into());
    Ok(g)
}

pub struct Artifact {
    pub name: String,
    pub version: String,
    pub path: String,
    pub digest: String,
}

fn run(cmd: &mut Command, w: &Work, what: &str) -> Result<()> {
    w.check()?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()?;
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(format!("{what}失败 · {status}").into());
            }
            return w.check();
        }
        if w.check().is_err() || started.elapsed() > Duration::from_secs(3600) {
            // SAFETY: this unreaped child leads a newly created process group.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGTERM);
            }
            for _ in 0..50 {
                if child.try_wait()?.is_some() {
                    return Err(format!("{what}已中止").into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            child.kill()?;
            child.wait()?;
            return Err(format!("{what}超时").into());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
fn container(root: &Path) -> Command {
    let mut cmd = Command::new("/usr/bin/systemd-nspawn");
    cmd.arg("-qD").arg(root).args([
        "--private-users=pick",
        "--private-users-ownership=map",
        "--settings=no",
        "--register=no",
        "--console=pipe",
        "--no-new-privileges=yes",
    ]);
    cmd
}

// A previous dependency ran in this container. Reject replaced inputs,
// additional files (including .git), special files and links before makepkg.
fn verify_inputs(work: &Path, files: &BTreeMap<String, String>) -> Result<()> {
    if fs::canonicalize(work)? != work {
        return Err("构建目录已变化".into());
    }
    let mut dirs = vec![work.to_path_buf()];
    let mut count = 0;
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path.strip_prefix(work)?.to_str().ok_or("文件名无效")?;
            if entry.file_type()?.is_dir() && files.keys().any(|f| Path::new(f).starts_with(rel)) {
                dirs.push(path);
                continue;
            }
            let text = files.get(rel).ok_or("存在未经审阅的构建文件")?;
            let meta = fs::symlink_metadata(&path)?;
            if !meta.is_file()
                || meta.nlink() != 1
                || meta.len() != text.len() as u64
                || fs::read(path)? != text.as_bytes()
            {
                return Err("构建文件已变化，请重新审阅".into());
            }
            count += 1;
        }
    }
    if count != files.len() {
        return Err("构建文件缺失".into());
    }
    Ok(())
}

pub fn build(db: &Alpm, graph: Graph, dir: &Path, w: &Work) -> Result<Vec<Artifact>> {
    // The temporary sync DB must be traversable by alpm. The build tree
    // contains uid 1000 files and must never be accessible to a host user.
    let private = dir.join("sandbox");
    fs::create_dir(&private)?;
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700))?;
    let root = private.join("root");
    fs::create_dir(&root)?;
    w.stage("building", "准备独立 Arch 构建环境", 0);
    run(
        Command::new("/usr/bin/pacstrap")
            .args(["-G", "-M", "-c"])
            .arg(&root)
            .args(["base-devel", "git"])
            .args(graph.repo),
        w,
        "初始化构建环境",
    )?;
    run(
        container(&root).args([
            "--private-network",
            "/usr/bin/useradd",
            "-m",
            "-u",
            "1000",
            "builder",
        ]),
        w,
        "创建构建用户",
    )?;
    // Materialize the exact in-memory files the operator reviewed. Do all
    // host writes to the new tree before any untrusted code can run there.
    for (i, base) in graph.order.iter().enumerate() {
        let work = root.join(format!("build{i}"));
        fs::create_dir(&work)?;
        for (path, text) in &graph.recipes[base].files {
            let dest = work.join(path);
            fs::create_dir_all(dest.parent().unwrap())?;
            fs::write(dest, text)?;
        }
        std::os::unix::fs::chown(&work, Some(1000), Some(1000))?;
    }
    let mut artifacts = vec![];
    for (i, base) in graph.order.iter().enumerate() {
        let name = format!("build{i}");
        let work = root.join(&name);
        let recipe = &graph.recipes[base];
        verify_inputs(&work, &recipe.files)?;
        w.stage(
            "building",
            &format!("编译 {base} · {}/{}", i + 1, graph.order.len()),
            (i * 100 / graph.order.len()) as u32,
        );
        run(
            container(&root).args([
                "--uid=builder",
                "--drop-capability=all",
                &format!("--chdir=/{name}"),
                "/usr/bin/makepkg",
                "--cleanbuild",
                "--noconfirm",
            ]),
            w,
            &format!("构建 {base}，请检查源码、签名和依赖"),
        )?;
        if fs::canonicalize(&work)? != work {
            return Err("产物目录已变化".into());
        }
        let mut paths = vec![];
        let mut pending = recipe.targets.clone();
        for item in fs::read_dir(&work)? {
            let item = item?;
            let file = item.file_name().into_string().map_err(|_| "文件名无效")?;
            if !file.ends_with(".pkg.tar.zst") || !item.file_type()?.is_file() {
                continue;
            }
            let from = item.path();
            if fs::symlink_metadata(&from)?.nlink() != 1 {
                return Err("不接受硬链接产物".into());
            }
            let pkg = db.pkg_load(
                from.to_str().ok_or("产物路径无效")?,
                true,
                db.local_file_siglevel(),
            )?;
            if !pending.remove(pkg.name()) {
                continue;
            }
            if pkg.version().as_str() != recipe.src.version()
                || !pkg
                    .arch()
                    .is_some_and(|a| a == "any" || a == std::env::consts::ARCH)
            {
                return Err("产物版本或架构已变化，请重新审阅".into());
            }
            if graph.runtime.contains(pkg.name()) {
                let path = private.join(format!("{}.pkg.tar.zst", artifacts.len()));
                fs::copy(&from, &path)?;
                let path = path.to_str().unwrap().to_owned();
                artifacts.push(Artifact {
                    name: pkg.name().into(),
                    version: pkg.version().to_string(),
                    digest: alpm::compute_sha256sum(path.as_str())?,
                    path,
                });
            }
            paths.push(format!("/{name}/{file}"));
        }
        if !pending.is_empty() {
            return Err(format!("缺少已审阅的构建产物 · {base}").into());
        }
        if i + 1 < graph.order.len() {
            run(
                container(&root)
                    .args([
                        "--private-network",
                        "/usr/bin/pacman",
                        "-U",
                        "--asdeps",
                        "--noconfirm",
                        "--noscriptlet",
                        "--",
                    ])
                    .args(paths),
                w,
                "安装隔离构建依赖",
            )?;
        }
    }
    Ok(artifacts)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_reviewed_regular_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("PKGBUILD");
        let files = BTreeMap::from([("PKGBUILD".into(), "reviewed".into())]);
        assert!(verify_inputs(dir.path(), &files).is_err());
        fs::write(&path, "reviewed").unwrap();
        verify_inputs(dir.path(), &files).unwrap();
        fs::write(&path, "modified").unwrap();
        assert!(verify_inputs(dir.path(), &files).is_err());
        fs::write(&path, "reviewed").unwrap();
        fs::write(dir.path().join(".install"), "hidden").unwrap();
        assert!(verify_inputs(dir.path(), &files).is_err());
        fs::remove_file(dir.path().join(".install")).unwrap();
        let other = tempfile::NamedTempFile::new().unwrap();
        fs::write(other.path(), "reviewed").unwrap();
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(other.path(), &path).unwrap();
        assert!(verify_inputs(dir.path(), &files).is_err());
    }
}
