---
name: authoring-prompts
description: "Writing or revising agent-facing guidance, repository rules, or skill briefs. Load before editing AGENTS.md or .agents/skills/."
---

# Write agent-facing guidance

Keep always-on instructions short: they are loaded for every task. Put task-specific checks in a narrowly triggered skill, and facts about current behavior in linked documentation. Before adding a rule, remove or merge superseded rules. Prefer a code invariant or tool-enforced check over prose when the failure class recurs. Describe interfaces and observable completion, not speculation. Sweep sibling guidance for contradictory instructions after any migration; verify referenced paths and commands against the current tree.
