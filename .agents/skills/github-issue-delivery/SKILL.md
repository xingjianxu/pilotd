---
name: github-issue-delivery
description: Use when adopting an issue-driven development workflow for a GitHub project, or when an agent must claim, resume, hand off, verify, or deliver a development task tracked by a GitHub Issue. 适用于按任务卡领卡、接续已有 PR 和跨会话交付。
---

# 从 GitHub Issue 领取和交付开发任务

先读目标仓库的 Agent 指南，找到业务规则、架构约定和验证入口。**开发任务默认在审查和检查通过后自动合并 PR，验证合并后的交付结果，通过后关闭原 Issue。** 有现成授权时直接推进，无需逐次确认。遵守仓库保护规则、项目的部署与验收要求，以及用户明确指定的停止点。例如，用户要求先看 PR，本次就交付 PR，Issue 继续记录余项。纯咨询或规划只交付所请求的分析或计划。操作权限来自目标项目与当前委托。

**GitHub Issue 正文是唯一的任务卡。** 在正文维护任务范围、规则依据、直接前置、验收场景和结项条件。领取、进度、交接和交付结果写在原 Issue 的评论里，PR 记录本次变更和审查证据。

**任务编号只使用 GitHub 实际分配的 Issue 编号。** 禁止自编内部 Issue 号、任务号或临时编号。建单前用任务名称区分任务。引用已核实的 Issue 时，同仓库用 `#123`，跨仓库用 `owner/repo#123` 或完整 Issue 链接。

**每个任务 Issue 都必须设置与任务性质相符的 GitHub 原生 Issue Type。** 建单、复用、领取和接手时按[Type 核对规程](references/claim-and-resume.md#核对-issue-type)设置并核验。

首次引入此流程时，按[项目接入模板](assets/project.md)引用已有入口。接入与日常实施都可以直接使用下列步骤。

1. **定义任务并关联 Issue。** 跨模块目标用[计划与索引模板](assets/plan.md)按用户可观察的结果拆分 Issue。按[建单、关联与接续规程](references/claim-and-resume.md)查重，复用原 Issue 或按授权建单，用[Issue 正文模板](assets/task-card.md)填写任务规格。核对真实编号和链接，有计划索引时回填。业务口径改变时，更新相应权威规则、Issue 正文和受影响的验证场景，在原 Issue 评论说明影响。
2. **核对后领取或接手。** 从 Issue 正文找到规格，核对远程仓库、默认分支、直接前置的实际验收、领取会话、已有 PR 和 Worktree。每项任务使用独立的实施 Worktree，已有领取时先交接。用[领取与交接模板](assets/handoff.md)在原 Issue 留评论。
3. **按卡实现并验证。** 先写明操作主体、入口、预期结果，以及与改动有关的拒绝或失败场景。有跨端契约时先对齐接口及错误语义，再从实际入口验证。运行项目已有检查；会写数据的测试、并发、故障注入和恢复演练使用隔离资源。共享环境只读核验。记录实测版本、命令、结果、未覆盖项。
4. **提交审查并合并。** 使用 [git-commit](../git-commit/SKILL.md) 编写提交消息，引用当前 Issue 的真实编号，按项目的署名与分支规则提交本卡改动。用[PR 记录模板](assets/pull-request.md)关联原 Issue，列明实测 head、base、证据及独立审查意见。head 改变或 base 前进后，检查差异并重跑受影响的检查，让审查者核对最终改动。确认远程当前 head 与实测 head 一致，且审查和必需检查通过后，按[交付与恢复规程](references/delivery.md)自动合并。
5. **验证合并结果并关单。** 在实际合并后的版本上验证任务卡的验收场景。项目要求部署时，在目标环境确认运行版本并完成验收。整卡验证通过后，在原 Issue 回写[结项记录](assets/closeout.md)，关闭 Issue 并核对状态，再清理本任务资源。验证失败时保留开放的 Issue，记录阻塞并继续恢复。达到明确的停止点或整卡仍有后续阶段时，记录剩余工作、接续条件和下一步。

跨模块验收、并行部署、数据迁移及上游组件依赖按需查[专项场景](references/special-cases.md)。[LabTrack 实例](references/example.md)展示领取评论、PR 和部署验收记录。
