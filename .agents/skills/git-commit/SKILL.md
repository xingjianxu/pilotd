---
name: git-commit
description: Use when drafting or reviewing a Git commit message. 适用于编写或检查 Git 提交消息。
---

# 编写 Git 提交消息

遵循目标仓库明确规定的提交消息格式。没有专门约定时，按以下规则起草或检查消息。

标题用 `<type>(<scope>): <中文摘要>`。选与改动相符的类型，如 `feat`、`fix`、`docs` 或 `test`，用受影响的模块作 scope，用中文写清本次改动。需要解释动机时另写正文。标题、可选正文和可选尾注块之间各空一行。

在消息末尾按下列顺序填写适用的尾注，行间不留空行。

1. **Refs**　有关联的 GitHub Issue 时写 `Refs: #<真实编号>`，无关联 Issue 时省略。
2. **Co-authored-by**　有 Agent 参与本次改动时，填写其实际名称和邮箱，格式见下例。
3. **Model**　有 Agent 参与时，填写本次执行会话的实际模型名。纯人工改动省略两行 Agent 尾注。

如果提交钩子也会添加尾注，核对最终消息，确保每条只出现一次。

下面是 Codex 参与 Issue #156 时的示例。使用时将模型占位符换成本次会话的实际值。

```text
fix(people): 学生名册导师筛选仅显示姓名

Refs: #156
Co-authored-by: Codex <codex@openai.com>
Model: <实际模型名>
```
