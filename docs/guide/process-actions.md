# 进程操作

在节点详情的「进程」页选择实时列表中的进程。详情会根据 Agent 本机策略、当前实例和 Linux 权限提供可用操作。受 systemd 管理的进程应在「系统服务」页操作。

| 动作 | 含义 |
| --- | --- |
| 终止 | 发送 `SIGTERM`，进程有机会清理资源后退出 |
| 强制终止 | 发送 `SIGKILL`，确认时须输入目标 PID |
| 挂起 | 向运行中的进程发送 `SIGSTOP`，进程仍持有原来的锁和资源 |
| 恢复运行 | 向已挂起的进程发送 `SIGCONT` |

确认前核对节点、进程名、UID、PID 和启动标识。确认有效期为 10 秒。切换目标或暂停页面会撤销浏览器当前确认。已挂起的进程在页面关闭后保持挂起，恢复运行需要重新操作。界面分别显示信号已发送、观察到状态变化或结果未知。断线或超时后先刷新进程列表并核对状态。

## 在节点上启用

进程操作默认关闭。启用时，在 Agent 本机配置中为专用的非 root 账户填写实际数字 UID，并按需选择信号。例如账户 UID 为 1001 且只需要正常终止时，可以配置如下。

```toml
[process]
allow_list = true
allow_actions = true
allowed_target_uids = [1001]
allowed_signals = ["TERM"]
```

目标的实际、有效、保存和文件系统 UID 都应与 Agent 的非 root UID 相同。Agent 会检查内核权限与 `pidfd` 支持，并拒绝使用 `CAP_KILL` 跨越普通权限检查。默认安装的服务账号通常无权操作以业务账号运行的进程。PID 1、Agent、Hub、内核线程、僵尸、受本机服务排除规则限制的进程和关键管理进程受保护。保持控制台仅对可信管理网络可达，相关信号不要授予承载共享工作的账户。

Agent 将确认与节点连接、Web 会话、信号和已打开的进程实例绑定。提交时复核 UID、可执行文件与 cgroup 等信息，并通过同一 pidfd 发送信号。较旧的内核可以继续使用只读功能。相关机制见 [pidfd_open(2)](https://man7.org/linux/man-pages/man2/pidfd_open.2.html) 和 [pidfd_send_signal(2)](https://man7.org/linux/man-pages/man2/pidfd_send_signal.2.html)。
