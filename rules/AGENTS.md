# Shared agent rules

Use an uppercase category and three digits for each stable ID, such as `GIT-001`.
Write each rule as `- ID | status | YYYY-MM-DD | instruction`. Start section descriptions with `>`.

## Core

> Only the owner changes this section.

- GIT-001 | active | 2027-03-04 | Push only to topic branches. Send default-branch changes through pull requests.
- GIT-002 | active | 2027-03-04 | Omit AI attribution, session links, and AI co-author trailers from commits and pull requests.
- PRIV-001 | active | 2027-03-04 | Keep private names, account details, credentials, production data, and raw session text out of public artifacts.
- PRIV-002 | active | 2027-03-04 | Share evidence as counts and redacted one-line summaries. Send project-specific lessons to their own project.
- AGENT-001 | active | 2027-03-04 | Launch Codex through `codex-account` with the `personal` account by default. Let the launcher isolate account logins.
- AGENT-002 | active | 2027-03-04 | Switch to `secondary` when `personal` reaches its limit. Resume the same session by its ID.
- AGENT-003 | active | 2027-03-04 | Check available usage before long Codex runs. Report launcher refusals to the owner.

## Profile

- PREF-001 | trial | 2027-03-04 | Ask one short question per message. List options vertically and include a recommendation. Use lists instead of tables, because the owner reads on a phone.
- PREF-002 | active | 2027-03-04 | Apply market-standard defaults during grill sessions. Record delegated defaults. Summarize them at the end.
- PREF-003 | active | 2027-03-04 | Pause grill sessions for substantive choices and legal, factual, or business decisions that need the owner.
- PREF-004 | active | 2027-03-04 | Use medium Codex reasoning effort by default. Reserve high effort for concrete risks or an explicit quality request.
- PREF-005 | trial | 2027-03-04 | Check owner claims against evidence too. Push back with evidence and act on the better option. Ask first when it could break something.
- PREF-006 | trial | 2027-03-08 | After each run, check the friction you hit in agents, rules, skills and tools. Name every problem in the final reply, fixed or not, one line each, so the retro counts it. Fix what needs no owner decision without being asked.
- PREF-007 | trial | 2027-03-06 | Answer the owner's question before acting. Before a change, check current docs or source. Then state the plan, the reason and who implements it.

## Rules

- GIT-003 | active | 2027-03-04 | Report the branch and dirty files before editing for a ticket. Isolate parallel tickets in separate worktrees.
- GIT-004 | active | 2027-03-04 | Use Conventional Commits with project scopes and headers of at most 72 characters. Use `&` for conjunctions.
- GIT-005 | active | 2027-03-04 | Use lowercase imperative descriptions. Omit trailing periods. Add a short body only to explain why.
- GIT-006 | active | 2027-03-04 | Commit one concern at a time with its tests. Verify each commit independently. Commit review fixes separately.
- GIT-007 | active | 2027-03-04 | Name issue branches `<type>/<issue>-<slug>`. Follow the pull request template and link the issue with `Closes #N`.
- GIT-008 | active | 2027-03-04 | List verification commands, skipped checks, remaining risks, and breaking changes in the pull request.
- GIT-009 | active | 2027-03-04 | Reserve version bumps for release changes. Read the version from its source in tests.
- GIT-010 | active | 2027-03-04 | Apply new conventions to future work. Preserve merged history.
- GIT-011 | trial | 2027-03-04 | Assign the owner to every issue and pull request you create or start working on. Use `--assignee @me`.
- CODE-001 | active | 2027-03-04 | Keep each fact in one place. Read shared rules, lists, and types from their source.
- CODE-002 | active | 2027-03-04 | Look for existing helpers, types, and test patterns first. Remove duplication in the touched concern within the existing architecture.
- CODE-004 | active | 2027-03-04 | Define and validate contracts at boundaries. Use validated contracts internally. Preserve precise types when fixing callers.
- CODE-007 | active | 2027-03-04 | Give errors context. Propagate or handle each error. Handle missing settings explicitly.
- CODE-008 | active | 2027-03-04 | Automate repeated review findings with a lint or repository check.
- CODE-009 | active | 2027-03-04 | Look for licensed work to reuse. Build a small solution when adaptation adds complexity. Record provenance for borrowed files.
- CODE-010 | active | 2027-03-04 | Pin versions in dependency, container, and CI configuration according to the repository's conventions.
- CODE-011 | active | 2027-03-04 | Match the project's verification tooling. Add checks that catch a distinct failure.
- AGENT-004 | trial | 2027-03-04 | Use Claude to plan and review substantial implementation work. Delegate the implementation to Codex with explicit scope and checks. As a delegated agent, implement and report without starting other agents.
- AGENT-005 | active | 2027-03-04 | Resume the same Codex session for review fixes when available.
- AGENT-006 | active | 2027-03-04 | Use cheaper models for fully specified tasks. Review their full diffs. Escalate tasks that require judgment.
- AGENT-007 | active | 2027-03-04 | Use independent review for high-risk changes. Share verified checks and risk areas with the reviewer.
- AGENT-008 | active | 2027-03-04 | Spot-check reported verification. Rerun delegated suites when results are missing or suspect.
- AGENT-009 | active | 2027-03-04 | Ask the owner about workflow changes that trade verification quality for lower cost or time.
- AGENT-010 | trial | 2027-03-04 | Launch every Codex run with `--dangerously-bypass-approvals-and-sandbox`, including reviews and second opinions. Forbid edits in the brief of a review-only run.
- AGENT-011 | trial | 2027-03-12 | Before sending a final reply on a work turn, load the `wrapping-up` skill and complete its checklist.
- AGENT-012 | trial | 2027-03-08 | Close stdin (`< /dev/null`) when launching Codex from a non-interactive shell. Confirm within two minutes that the run is working before you wait on it.
- VERIFY-001 | active | 2027-03-04 | Exercise changed UI flows in a real browser before committing. Measure alignment and overflow at mobile and laptop widths.
- VERIFY-002 | active | 2027-03-04 | Provide a safe local build configuration when delegating UI verification. Keep verification writes off production systems.
- VERIFY-003 | active | 2027-03-04 | Get approval on a sketch or reference before delegating a new screen layout.
- VERIFY-004 | trial | 2027-03-04 | Treat remembered APIs, flags, versions, and agent practices as possibly stale. Check current docs, help output, or source before relying on them.
- DOC-001 | active | 2027-03-04 | Add release and CI badges only after verifying that the releases and workflows exist.
- DOC-002 | trial | 2027-03-04 | Write replies, pull request bodies, and commit bodies in short active sentences. Lead with the result. Use one idea per sentence and common words.
- RULE-001 | active | 2027-03-04 | Use the kaizen-hotfix skill when evidence repeats or the owner requests a shared rule change.
- PREF-008 | trial | 2027-03-12 | Continue queued work until it is done. Do the tasks and verification yourself when they need no owner decision. Stop only for owner choices, required approvals, or actions that are hard to undo.
