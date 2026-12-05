# Skill mechanics

Use the description to tell the agent when to load the skill. Give one trigger per distinct use case. Keep the title and description consistent with the words people use to ask for the task.

If a skill only runs when a person names it, check whether the client supports explicit invocation. Claude Code accepts `disable-model-invocation: true` for this. Check the client's current help before adding client-specific metadata to a portable skill.

A router tells the agent which skill to load for each case. Keep selection in the router and put the steps in the selected skill. A skill that another skill must load needs to support agent invocation.
