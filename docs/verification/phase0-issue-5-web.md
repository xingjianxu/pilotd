# 阶段 0 验证报告：Issue #5 — `@bixlab/mtone` 高频表格与 `uPlot` 实时图表性能

- 关联 Issue：#5
- 依据：`docs/ARCHITECTURE.md` v0.4 第 1、4.2、8.1–8.4、10–12 节
- 原始数据：[phase0-issue-5-results.json](data/phase0-issue-5-results.json)
- 原型代码：`prototypes/phase0-web/`
- 复现脚本：`scripts/phase0/run-issue-5.mjs`

## 1. 测试环境与工具链

| 项目 | 实测值 |
| --- | --- |
| 主机与内核 | `wks-lab` / Linux `7.3.0` x86_64（128 逻辑核，503 GiB RAM） |
| 浏览器 | NixOS 原生 `Chromium 158.0.8127.107`（headless，CDP，`--enable-precise-memory-info`，`1440×900`） |
| 前端栈 | React `19.3.1` + TypeScript `5.9.3` + Vite `6.4.6` + `pnpm 12.9.0` + `@bixlab/mtone 6.0.2`（含 `@rc-component/table 1.12.1`）+ `uplot 1.6.32` |
| 基线提交 | `68ed81eb34d673df2eabffc3f044fb58dcf6720f` |
| 构建命令 | `TMPDIR=/data/pilotd/dev/tmp/5 BUILD_OUT_DIR=/data/pilotd/dev/tmp/5/build/web pnpm typecheck && pnpm build`（构建耗时 **4.23 s**） |

> 注：Playwright 缓存目录中的预下载 Chromium 因 NixOS 动态链接库缺失（`libglib-2.0.so.0`）无法直接启动，本次切换使用 NixOS 原生 `nix-shell -p chromium` 运行。

## 2. 验收场景与实测结果

### 2.1 `@bixlab/mtone` 表格虚拟滚动支持核实与 2,000 条快照替换对比

核实 `@bixlab/mtone 6.0.2` 类型定义与实现：`DataTable` 已原生透传 `@rc-component/table` 的 **`virtual?: boolean`** 与 **`virtualItemHeight?: number`**（默认 38 px，原型设为 32 px）。

连续执行 **15 次** 2,000 条连接快照整表替换，测量每次替换至双 `rAF` 绘制完成的耗时、筛选交互耗时、DOM 节点数与 JS 堆内存：

| 模式 | 帧耗时 p50 / p95 / max | 筛选交互耗时 | DOM 节点数 | JS Heap |
| --- | ---: | ---: | ---: | ---: |
| **`virtual`（2,000 行，`DataTable virtual`）** | **33.3 / 33.4 / 33.4 ms** | **33.3 ms** | **298** | **23.13 MiB** |
| `paged-500`（单页限流 500 行，无虚拟滚动） | 198.7 / 227.0 / 234.8 ms | 156.8 ms | 7,636 | 71.61 MiB |
| `full-2000`（全量 2,000 行，无虚拟滚动） | 744.2 / 840.4 / 841.0 ms | 238.1 ms | 30,136 | 456.83 MiB |

> 注：33.3 ms 为 60 Hz 下双 `rAF` 等待的理论下界，表明 `virtual` 模式下单次整表替换本身远低于 16.7 ms 帧预算。

**选型结论**：实时连接明细表**直接选用 `@bixlab/mtone` 原生 `DataTable virtual`**（无需额外引入 `@tanstack/react-table` 或手写虚拟列表）：相比未虚拟化 2,000 行，帧耗时降低 **22.3×**、DOM 节点减少 **101×**、JS 堆降低 **19.8×**；即便相比 Top 500 未虚拟化渲染，仍快 **6.0×**、内存低 **3.1×**。

### 2.2 暂停冻结、筛选、图表持续更新与恢复（无排队堆积）

| 验证步骤 | 实测结果 |
| --- | --- |
| 暂停于快照 `#100` 后连续推入 `#101..#115`（15 帧） | 表格仍冻结于 `rendered_seq = 100`；最新到达 `#115` |
| 冻结期间丢弃过期帧 | **`dropped_stale_count = 14`**（仅保留最新 `#115` 槽位，零累积排队） |
| 冻结期间筛选 `"UDP"` | 正常过滤为 `500` 行，不影响图表更新 |
| 冻结期间 1 Hz 图表更新（`uPlot.setData`） | 正常执行（`chart_tick_ms_while_paused < 0.1 ms`） |
| 恢复实时 | 立即切换至 `rendered_seq = 115`（`2,000` 行） |

### 2.3 `uPlot` 1 Hz 多曲线、主题切换、容器缩放与 1 年历史视图

| 场景 | 实测结果 | 观察与结论 |
| --- | --- | --- |
| 双图 `uPlot.setData`（300 点/图，10 次） | p50 / max **< 0.1 ms**（Chrome 精度下为 `0`） | 完全绕过 React 重渲染，开销可忽略 |
| 1 年历史视图（8,760 点 × 2 图，双 `rAF`） | **66.9 ms** | 切换与首帧渲染流畅，联动游标正常 |
| 深浅色主题切换（`MtoneProvider theme`） | **34.6 ms** | 卡片、按钮、表格与 `uPlot` 坐标轴/网格/曲线色同步切换 |
| 容器缩放（`1440px → 760px`） | **30.3 ms**，`canvas.width = 680 px` | `ResizeObserver` 驱动 `uPlot.setSize` 正常生效；恢复宽度时双 `rAF` 尚早于下次 `ResizeObserver` 回调（见第 3 节） |

**视觉与令牌检查发现（阶段 1 避坑项）**：
1. **`MtoneProvider` 作用域**：`MtoneProvider` 将 `--mt-bg` / `--mt-fg-text` / `--mt-border` 注入自身包裹元素而非 `document.body`（故脚本读取 `body` 时这三项为空字符串，深色截图外层留有白边）。阶段 1 须将全屏 `min-height: 100vh` 布局背景放在 `MtoneProvider` 内部或同步根元素主题属性。
2. **X 轴时间标签间距**：1 Hz 窗口下 `12/25/26 11:46am` 与 `11:47am` 在 680 px 宽图上略微紧贴，阶段 1 应配置更克制的 `uPlot` X 轴刻度格式（仅显示 `HH:MM:SS`）。

### 2.4 构建产物体积与 `rust-embed` 内嵌提醒

| 产物 | 文件数 | 原始体积 |
| --- | ---: | ---: |
| `index-*.js` | 1 | 922,987 B（303.3 KiB gzip） |
| `index-*.css` | 1 | 301,933 B（294.9 KiB） |
| `uplot-*.js`（独立 chunk） | 1 | **52,341 B（23.13 KiB gzip）** |
| 其他懒加载 chunk（主要是 `@shikijs/langs`） | 263 | **8,207,117 B（7.83 MiB）**（`assets/` 合计 **9,484,378 B / 9.05 MiB**） |

**关键提醒**：`@bixlab/mtone 6.0.2` 间接引入 `@shikijs/langs` 导致 Vite 输出 **263 个额外懒加载 chunk（7.83 MiB）**。阶段 1 启用 `rust-embed` 内嵌单二进制前，应在构建脚本或组件库侧剥离未使用的 Shiki 语言包，避免 `pilotd-hub` 无意义膨胀。

## 3. 未覆盖项与后续验证

1. 弱性能浏览器设备 / CPU 4× 节流下的长时间（30 分钟）1 Hz 内存泄漏与 GC 抖动观测（本次在主机 Chromium 158 执行）。
2. `ResizeObserver` 缩回宽屏（`760px → 1440px`）后的最终 `canvas.width` 断言（本次双 `rAF` 采集早于异步回调）。
3. 超过 8,760 点（如 100k 点）原始区间缩放及与真实 Hub WebSocket 慢客户端断流的端到端联动（阶段 2/3 验证）。
4. Brotli / Gzip 预压缩与 `rust-embed` 剥离 Shiki 后的最终嵌入体积验证（阶段 1 验证）。
