---
name: diagnosing-bugs
description: Use when investigating a hard bug, intermittent failure, or performance regression that needs a repeatable reproduction.
---

# Diagnose bugs

Adapted from Matt Pocock's skill. See NOTICE. Apply PRIV-001 and PRIV-002 to captured evidence.

1. **Build a feedback loop.** Run one fast, repeatable command that fails on the reported symptom. Keep the command and a redacted result. Get that evidence before you form hypotheses. See [feedback loops](references/loop.md) for ways to reach the symptom.
2. **Reproduce and reduce.** Remove one input, caller, or setup step at a time. Keep the smallest case that still produces the same failure.
3. **Rank hypotheses.** State what you expect to observe if each cause is correct. Rank the causes before you probe them.
4. **Instrument.** Probe one prediction at a time. Use a distinct tag for temporary output.
5. **Fix.** Add a regression test at a boundary that reaches the bug. Observe the failure, make the fix, then run the test and the original command.
6. **Clean up.** Remove temporary probes. Record the confirmed cause and results.

Read [phase details](references/phases.md) when you select a probe, place a regression test, or verify cleanup.
