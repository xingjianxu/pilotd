# 开发、构建与测试指南

## 开发目录隔离约定

所有本地构建缓存、临时测试实例、运行环境与安装包统一置于 `/data/pilotd/dev/` 下，避免污染仓库工作树、系统 `/tmp` 或用户主目录（详见仓库根目录 [AGENTS.md](../../AGENTS.md#开发目录)）：

| 路径（相对于 `/data/pilotd/dev/`） | 用途 |
| :--- | :--- |
| `worktrees/<任务>/` | 任务分支的独立 Git Worktree |
| `cache/` | Cargo、rustup、pnpm、pacman 共享缓存 |
| `tmp/<任务>/` | 隔离临时目录（`build/target`、`build/web`、`build/docs`、测试 DB 与日志） |
| `runtime/` | 共享开发环境（按 `bin/`、`etc/`、`data/`、`run/`、`logs/` 分目录） |
| `packages/archlinux/` | 最新 Arch Linux `pacman` 安装包、`SHA256SUMS` 与 `manifest.json` |

构建、测试与开发部署脚本通过 `scripts/lib/env.sh` 设置 `CARGO_HOME`、`CARGO_TARGET_DIR`、`TMPDIR`、`PILOTD_BUILD_DIR` 并自动探测 `PROTOC`。安装脚本和包版本比较脚本可独立运行。

## 从源码启动开发环境 {#dev-start}

使用 Arch 安装包时，请改看[首次配置与启动](./quick-start.md)。以下命令在仓库根目录执行，会更新共享开发环境。新建环境默认入口为 `http://127.0.0.1:18080`，已有环境以 `runtime/etc/hub.toml` 为准，使用固定密码 `1`。

```bash
./scripts/deploy-dev.sh
./scripts/dev-ctl.sh status
./scripts/dev-ctl.sh version
./scripts/dev-ctl.sh health
```

脚本串行执行构建、版本和配置检查、替换与失败回滚。日志位于 `/data/pilotd/dev/runtime/logs/`。配置了 Agent 来宾的环境由宿主机运行 Hub，Agent 在来宾中运行。

## 脚本入口速查

| 脚本 | 作用 |
| :--- | :--- |
| `./scripts/build.sh --release` | 构建默认成员 `pilotd-proto`、`pilotd-agent`、`pilotd-hub`、`pilotd-packages` 共享库及内嵌前端（可选 `--debug`、`--skip-web`、`--out-bin-dir <dir>`） |
| `./scripts/build-web.sh` | 在 `web/` 执行类型检查与 Vite 构建，输出至 `$PILOTD_BUILD_DIR/web`。第三方库分块缓存，节点详情和远程终端按需加载，静态资源提供 `.br` 和 `.gz` 预压缩版本 |
| `./scripts/build-docs.sh` | 在 `docs/` 构建 VitePress 文档站并校验死链，输出至 `$PILOTD_BUILD_DIR/docs`（支持 `--out-dir <dir>`） |
| `./scripts/build-ebpf.sh` | 独立构建可选 CO-RE eBPF 字节码（需 `nightly`、`rust-src` 与 `bpf-linker`） |
| `./scripts/check-web-types.sh` | 校验 `ts-rs` 生成的 `web/src/generated/` 与 Hub `api/` DTO 是否一致 |
| `./scripts/check.sh` | 标准全仓检查：元数据锁、`rustfmt`、`clippy -D warnings`、`ts-rs`、Web/Docs 构建、单测、部署与 `PKGBUILD` 校验、工作树卫生检查 |
| `./scripts/test-e2e.sh` | 运行 `tests/e2e/` 下的跨组件端到端测试。构建调试版本并安装 Caddy、Python 3、curl 后可设 `PILOTD_TEST_PROXY=1` 测试 HTTPS、WSS 和 gRPC 代理 |
| `./scripts/build-pacman.sh` | 本地或容器化构建 Arch Linux `pacman` 拆分包至 `/data/pilotd/dev/packages/archlinux/` |
| `./scripts/deploy-dev.sh` | 串行部署至 `/data/pilotd/dev/runtime/`（含互斥锁、防回退、原子替换与失败回滚） |
| `./scripts/dev-ctl.sh` | 独立管理开发实例：`{start|stop|restart} [hub|agent|all]`、`status`、`version`、`health` |

## 监控与打包回归测试

`./scripts/test-e2e.sh` 会列出跳过的场景。调试构建后运行 `PILOTD_TEST_MONITORS=1 ./scripts/test-e2e.sh`，在临时目录启动 Hub 和 Agent。将 `PILOTD_PLAYWRIGHT_CORE` 指向已安装的 `playwright-core` 模块目录、`PILOTD_CHROMIUM` 指向浏览器可执行文件，可同时验证网卡切换、历史曲线、连接明细暂停和重连。

具备 eBPF 工具链时运行 `PILOTD_TEST_PACMAN_STAGE=1 ./scripts/test-e2e.sh`，并发生成两份打包源文件，核对内容一致且复用目录中的无关文件仍保留。此场景不更新共享安装包或来宾。

## 防火墙回归测试

调试构建后，在允许创建用户、挂载、PID 和网络命名空间的 Linux 上运行 `PILOTD_TEST_FIREWALL=1 bash tests/e2e/firewall.sh`。需要 nftables、iproute2、util-linux、Python 3 和双栈网络支持。脚本在私有网络测试规则计数、转发、授权、冲突、恢复及 Hub 停止期间的超时回滚。将 `PILOTD_TEST_PRE_FIREWALL_AGENT` 指向旧版 Agent 可验证兼容性。用 `PILOTD_TEST_JOURNAL_REMOTE` 指定 `systemd-journal-remote` 来导入隔离的内核日志样本。设置 `PILOTD_PLAYWRIGHT_CORE` 与 `PILOTD_CHROMIUM` 可联测浏览器操作。

## 监听端口回归测试

调试构建后，在允许创建用户、PID 和网络命名空间的 Linux 上运行 `PILOTD_TEST_PORTS=1 ./scripts/test-e2e.sh`。需要 iproute2、util-linux、Python 3、curl 和 jq。将 `PILOTD_TEST_PRE_PORTS_AGENT` 指向不支持端口查询的旧版 Agent 可检查兼容性。配置 `PILOTD_PLAYWRIGHT_CORE` 和 `PILOTD_CHROMIUM` 后同时核验桌面和移动页面、实时变化与管理跳转。

## 内网设备与 PPPoE 回归测试

在具备免交互 sudo、iproute2、nftables、Python 3、内核 BTF 和 eBPF 工具链的 Linux 主机运行 `PILOTD_TEST_LAN_PEERS=1 bash tests/e2e/lan-peers.sh`，验证手动配置的双出口。另设 `PILOTD_TEST_PPPOE=1` 在隔离网络中建立 Linux PPPoE 会话，验证自动选择 LAN、IPv4 NAT 和 IPv6 转发。设为 `ambiguous` 验证多个 LAN 候选时停止自动挂载。后两项还需 x86_64、`/dev/ppp`、PPPoE 和 Netkit 支持。设置 `PILOTD_PLAYWRIGHT_CORE` 与 `PILOTD_CHROMIUM` 可同时验证网页。

## 前后端 DTO 类型同步（`ts-rs`）

Hub 在 `crates/pilotd-hub/src/api/dto.rs` 中定义 Web REST 与 WebSocket DTO，并通过 `ts-rs` 导出到纳入 Git 管理的 `web/src/generated/` 目录。修改接口字段后：

1. 运行 `cargo run --locked -p pilotd-hub --example export_ts -- web/src/generated` 重新生成类型文件。
2. 运行 `./scripts/check-web-types.sh` 校验 `web/src/generated/` 与 Rust DTO 零漂移，并运行 `./scripts/build-web.sh` 确保 TypeScript 类型检查与构建通过。
3. 切勿手工编辑 `web/src/generated/` 中的生成文件。

## 本地调试 VitePress 文档站

文档站工程位于 `docs/`，使用 `pnpm` 管理独立依赖：

```bash
# 首次安装（复用项目共享 pnpm store）
pnpm --dir docs install --frozen-lockfile --store-dir /data/pilotd/dev/cache/pnpm

# 启动热更新预览，缓存留在工作树外
PILOTD_DOCS_CACHE=/data/pilotd/dev/tmp/docs-preview/cache pnpm --dir docs run dev

# 执行隔离生产构建与死链检查
./scripts/build-docs.sh
```

`docs/.vitepress/config.ts` 中注册了链接重写插件：
- 越出 `docs/` 的仓库相对路径（例如 `../AGENTS.md#开发目录`）自动重写为 GitHub `blob/master/` 链接。
- 所有站内 Markdown 互链保持 `ignoreDeadLinks: false` 严格校验。
