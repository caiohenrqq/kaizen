---
name: writing-for-agents
description: Use when writing or editing an agent skill, repository instructions, or a reference file that agents read on demand.
---

# Write for agents

Adapted from Matt Pocock's skill. See NOTICE.

1. Put the actions in the order the agent must do them. Give each step a completion condition that an agent can verify.
2. Keep information that every run needs in the body. Link to a reference at the step that needs it. Name the trigger in the link text.
3. Write the action to take. Use a familiar term where it gives the same instruction. Link to the current source for facts that tools or files can supply.
4. Read the result as an agent would. For each line, identify the action it changes. Remove duplicate instructions and lines that change no action.

- Read [pointers and loads](references/pointers-and-loads.md) when you write an invocation trigger or link to material.
- Read [hierarchy](references/hierarchy.md) when you order steps, define completion, or split a document.
- Read [leading words and pruning](references/leading-words-and-pruning.md) when you shorten an existing document.
- Read [skill mechanics](references/skill-mechanics.md) when you choose how a skill is invoked or routed.

For a Kaizen skill, run `kaizen check --skills` before you finish.
