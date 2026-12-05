---
name: reviewing-code
description: Use when reviewing a diff, a branch, a pull request, or delegated work.
---

# Review code

1. Read the diff and its spec. Trace changed behavior through the relevant callers and tests.
2. Apply the [code review standard](references/standard.md) area by area. Confirm that each finding is introduced or worsened by the diff.
3. Report findings from critical to minor. Give each finding a file path and line, severity, confidence, concrete consequence, and specific fix. Follow the requested output format. If no findings qualify, report that result and note any verification gaps.

Use **critical** for severe consequences such as data loss or a broken core workflow, **important** for other functional regressions or material maintenance costs, and **minor** for localized issues with limited impact.

Use **high** confidence when the diff or a check proves the finding and **medium** when inspected code supports a concrete execution path or maintenance cost. Drop findings below medium confidence.
