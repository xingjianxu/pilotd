# 系统资源压力 PSI

在节点详情打开「资源压力 PSI」，选择 CPU、内存或 I/O，查看最近读数和实时或历史趋势。压力表示任务因资源竞争而停顿的时间百分比。CPU 压力可以帮助判断可运行的任务有多少时间在等待 CPU，内存和 I/O 压力则反映相应资源争用引起的停顿。

| 行 | 含义 |
| --- | --- |
| some | 至少一个任务因该资源而停顿 |
| full | 所有非空闲任务同时因该资源而停顿 |

内核分别按 10、60 和 300 秒窗口提供压力均值。短窗口对近期变化更敏感，长窗口反映持续趋势。系统级 CPU 只显示 some。新版内核的系统级 CPU full 行是保留的兼容字段。历史图表按有效时长加权汇总采到的窗口读数。[Linux 内核 PSI 文档](https://docs.kernel.org/accounting/psi.html)

PSI 随 `sys` 的周期采集，使用节点的本地和 Hub 生效采集配置。Agent 直接读取 `/proc/pressure/cpu`、`/proc/pressure/memory` 和 `/proc/pressure/io`。任一资源缺失或不可读时，其他资源继续上报。页面将缺失或过期字段留空，内核有效读数为零时显示 `0.00%`。如果页面持续无数据，可检查节点是否启用了 `sys`，以及内核是否提供上述文件。

指标 ID 为 `sys.psi.avg10_pct`、`sys.psi.avg60_pct` 和 `sys.psi.avg300_pct`。各序列由 `resource`（`cpu`、`memory` 或 `io`）和 `stall`（`some` 或 `full`）标识。
