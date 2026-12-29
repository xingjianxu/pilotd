# pilotd 开发指南

仓库为 [xingjianxu/pilotd](https://github.com/xingjianxu/pilotd)。开发前阅读 [架构设计](docs/ARCHITECTURE.md)，按第 1 节核对设计约束，按第 12 节选取与任务相关的验收场景。默认分支以 GitHub 实际配置为准。

## 必用技能与授权

每项开发任务必须使用以下两个仓库内的技能，按各自的规程和模板执行。

- [github-issue-delivery](.agents/skills/github-issue-delivery/SKILL.md) 贯穿建单、领取、实施、交接、合并、验收和关单。
- [git-commit](.agents/skills/git-commit/SKILL.md) 用于编写和核对每次提交消息。使用中文摘要，引用真实 Issue 编号，按实际参与情况填写署名和模型，检查最终提交消息中的尾注。

用户明确委托开发任务后，即授权在本仓库执行下述流程，包括自动合并 PR、部署开发环境、发布 GitHub Release、关闭 Issue 和删除本任务的远程及本地分支。遵守分支保护规则和用户当次指定的范围及停止点。除非到达指定停止点或遇到实际阻塞，必须自动推进至最终核验，无需逐步确认，不得在提交、创建 PR 或合并后提前结束。纯咨询、规划或审查只交付所请求的结果。

## 从领取到验收

任务状态和跨会话交接以 GitHub Issue 为准，关联 PR 记录代码变更和验证结果。本地不另建任务卡、任务索引、进度或交接文档。

1. **建单与领取。** 查重后复用原 Issue 或创建新 Issue，设置并核对 GitHub 原生 Issue Type。以 Issue 正文为唯一任务卡，写清范围、依据、直接前置、验收场景和结项条件。核实前置验收结果、已有领取、PR 和 Worktree，在原 Issue 评论登记领取、进度与交接。
2. **准备工作区。** 从已核实的远端基线创建独立任务分支和 Worktree，在原 Issue 评论记录基线提交、分支和路径。接手时先核对交接评论和本地现场，沿用已交接的分支及 Worktree。交接时注明未提交或未推送的改动、仍在运行的测试及接续方式。并行写入使用独立 Worktree，明确文件和接口的负责人。
3. **开发与测试。** 每个任务（含纯文档）都要递增 `packaging/archlinux/PKGBUILD` 的 `pkgrel`，升级 `pkgver` 时可重置为 1。用 `./scripts/check-package-version.sh --base <目标分支基线 SHA>` 和 PR 的 Arch package version 检查确认版本递增。基线变化后重新核对。先明确操作主体、实际入口、预期结果及相关失败场景。按任务卡实施，运行仓库已有的构建和检查，从实际入口验证。写数据、并发、故障注入和恢复测试使用独立资源，共享开发环境只做只读核验。记录实测版本、命令、结果和未覆盖项。
4. **提交、推送与创建 PR。** 按 `git-commit` 仅提交本任务改动，推送任务分支，向核实过的目标分支创建 PR 或更新已有 PR。PR 正文用普通编号关联原 Issue，写明改动、实测 head、base 和验证证据。禁止用 `Closes`、`Fixes` 等关键字提前关单。
5. **自动合并 PR。** 处理失败的检查，提交并推送修复。head 或 base 变化后，复核差异并重跑受影响的检查。确认远端 head 和目标分支基线与实测版本一致，必需检查通过后，必须按仓库允许的方式自动合并。需要合并队列时入队并等待实际合并。回读 PR，确认状态为 `MERGED` 并记录目标分支上的实际合并提交。
6. **部署、打包、发布与验收。** 在实际合并版本上重新验证任务卡。影响运行行为的改动必须自动部署到开发环境并验收。纯文档等不影响运行行为的改动跳过部署，仍须核对合并结果。**每次完成任务后，都必须在已合并的默认分支最新提交上运行 `./scripts/build-pacman.sh --publish` 本地编译打包 Arch Linux 安装包，产物输出至 `/data/pilotd/dev/packages/archlinux/`，并核对 `SHA256SUMS` 与 `manifest.json` 中的 `git_sha`。共享开发环境的标准打包会自动更新软路由与 LAN 两台 Arch Linux VM 的 Agent。两台来宾连接并上报该提交后，脚本自动发布同一组文件到 GitHub Release。必须确认 Latest 标签指向该提交，且从安装入口回读的两个包、SHA256SUMS 和 manifest.json 均与本地一致，才能结项。**
7. **发布恢复。** 串行执行合并到发布的流程。如默认分支已前进，先核实新提交包含本任务，按最新版本重新验收，禁止回退。失败时保持 Issue 开放，记录阻塞，保留本地产物。来宾验收通过后可用 `./scripts/release-pacman.sh --latest` 重试发布或复验同一版本。不得覆盖标签或用自定义标签绕过版本检查。

## 任务完成与强制清理

整卡验收通过后，必须按以下顺序完成关单和清理。

1. **回写并关闭 Issue。** 将需保留的验收证据脱敏后上传至原 Issue 或关联 PR。在原 Issue 评论中列出 PR 链接、实际合并及运行版本（如适用）、Arch 安装包版本与 `manifest.json` 路径/校验信息、GitHub Release 链接与 Latest 下载核验结果、验收结果、证据和未覆盖项。关闭原 Issue，回读确认评论已发布且状态为 `CLOSED`。
2. **核实清理范围。** 确认测试已结束，对照已合并 PR 的最终 head、合并方式和剩余差异，核实本地及远程分支均无未交付改动。检查 Worktree 中未提交、未跟踪和忽略的文件。保留归属不明或仍需交接的资源，禁止删除默认分支、受保护分支或其他任务的资源。
3. **删除远程任务分支。** 核对远端仓库、分支名及最新提交后删除本任务的远程分支。若 GitHub 已自动删除，核实远端分支已不存在即可。
4. **清理本地资源。** 先移除本任务的 Worktree，再删除本地任务分支，最后清理本任务的临时数据。不得清空共享缓存或开发环境。
5. **最终核验。** 回读 GitHub 状态，确认 PR 已合并、Issue 已关闭。查询远端分支、本地分支和 Worktree 列表，确认任务分支、工作区及临时数据均已移除。向用户报告 Issue、PR、Release 和结项评论链接、验收结果及清理结果。

验收未通过或整卡仍有后续工作时，保持原 Issue 开放，若被提前关闭则重开，保留接续所需的分支、Worktree 和数据。遇到阻塞时，在原 Issue 记录失败步骤、影响、剩余工作和恢复条件，继续处理可推进的事项。清理受阻时保留相关资源并报告未完成项，最终核验通过前不得宣称任务全部完成。

## 开发目录

本地开发过程数据、临时文件和开发环境统一放在 `/data/pilotd/dev/` 下。下表路径均相对于该目录，`<任务>` 使用 Issue 编号，并按需附加并行工作标识。

| 路径 | 用途 |
| --- | --- |
| `worktrees/<任务>/` | 任务分支的独立检出 |
| `cache/` | 按工具分开的项目依赖和构建缓存 |
| `tmp/` | 按需创建隔离的临时子目录，存放构建产物、测试实例及数据、工具中间文件、日志和临时报告 |
| `runtime/` | 共享开发环境，按 `bin/`、`etc/`、`data/`、`run/`、`logs/` 分开存放程序、配置、持久数据、运行文件和日志 |
| `packages/archlinux/` | 本地构建产出的最新 Arch Linux `pacman` 安装包（`pilotd-hub`、`pilotd-agent`、`SHA256SUMS`、`manifest.json`），仅保留当前版本 |

运行工具前设置 `TMPDIR`、`CARGO_TARGET_DIR` 和相应的缓存、输出路径，确保过程文件不散落到主检出、系统临时目录或用户主目录。可在隔离临时子目录内使用 `build/` 存放构建产物，其中 `build/web/` 供 Hub 构建内嵌前端资源。测试实例和临时报告可分别放在该隔离目录的 `test/` 和 `reports/` 下。凭据由环境注入或从受限文件读取，不写入仓库、日志、Issue 或 PR。

## 部署与版本保留

- 开发环境部署到 `/data/pilotd/dev/runtime/`。架构设计第 9 节和 `deploy/` 模板中的系统路径用于 Linux 系统部署。开发部署根据上述运行目录配置路径，Hub 和 Agent 的状态及访问权限保持隔离。
- 共享开发环境在 `runtime/etc/agent-vms.ssh-config` 配置两台 Agent 来宾。Hub 由宿主机运行，Agent 通过标准 Arch 打包更新。打包完成但 VM 更新失败时，修复连接或服务后执行 `./scripts/deploy-dev-agents.sh` 重试已发布的包。
- 串行更新共享开发环境。部署前核实目标包含本次合并，部署后核对实际运行版本、服务健康和任务相关的只读结果。若已运行包含本次改动的更新版本，直接验证该版本，避免回退。
- **暂不部署生产环境。** 开发和生产环境均只保留当前部署版本，更新成功后清理被替换的程序和部署包，不维护历史发布目录。此规则不涉及 Git 历史、配置、凭据、数据库或监控历史数据。
- 当前已提供的构建、检查、测试与开发部署入口如下（均自动把 `CARGO_HOME`、`CARGO_TARGET_DIR`、`TMPDIR` 指向 `/data/pilotd/dev/`，并自动探测 `PROTOC`）：
  - 常规构建（默认成员 `pilotd-proto`、`pilotd-agent`、`pilotd-hub` 和 `pilotd-packages` 共享库，无需 eBPF 工具链或 libalpm）：`./scripts/build.sh --release`（调试构建加 `--debug`，拷贝二进制加 `--out-bin-dir <dir>`）。
  - 文档站构建（VitePress，产物默认输出至 `/data/pilotd/dev/tmp/<task>/build/docs/`，支持 `--out-dir <dir>`）：`./scripts/build-docs.sh`。
  - 可选 eBPF 独立构建（需 nightly、`rust-src` 与 `bpf-linker`）：`./scripts/build-ebpf.sh`。
  - 标准检查（元数据锁校验、`rustfmt`、`clippy -D warnings`、单元/集成测试、`deploy/` 模板与配置校验、工作树卫生检查）：`./scripts/check.sh`。
  - 跨组件端到端测试：`./scripts/test-e2e.sh`。
  - Arch Linux 安装包构建（宿主机无 `makepkg` 时自动回退 `podman`/`docker` 容器构建，默认输出至 `/data/pilotd/dev/packages/archlinux/` 并仅保留当前版本）：`./scripts/build-pacman.sh`（任务交付加 `--publish`，普通构建不上传。可选 `--out-dir <dir>`、`--ref <git-ref>`、`--source-only`、`--container`、`--keep-old`）。
  - 开发环境串行部署（含 `deploy.lock` 互斥、防回退检查、预检、原子替换、失败自动回滚及清理旧二进制）：`./scripts/deploy-dev.sh`（隔离测试可加 `--runtime-dir <dir>`，确需覆盖非后代提交加 `--allow-replace`）。
  - 独立启停、运行版本与健康查询：`./scripts/dev-ctl.sh {start|stop|restart} [hub|agent|all]`、`./scripts/dev-ctl.sh status`、`./scripts/dev-ctl.sh version`、`./scripts/dev-ctl.sh health`。
  - 部署失败恢复：脚本自动回滚并保留 `etc/`、`data/`、证书与 Token；若进程异常退出，可检查 `/data/pilotd/dev/runtime/logs/{hub,agent}.log`，确认问题后重新执行 `./scripts/dev-ctl.sh restart all` 或重新运行 `./scripts/deploy-dev.sh`。
