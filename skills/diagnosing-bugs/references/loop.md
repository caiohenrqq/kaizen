# Build a feedback loop

Start with the cheapest boundary that reaches the exact symptom. Try a failing test, a CLI fixture, or a request to a local service. For a UI bug, use a browser script that checks the user's observable failure. For a bug that depends on input order, replay a redacted trace or use a small harness.

Increase repeatability by pinning the clock, seeding random inputs, and isolating mutable state. For a flaky issue, record the failure rate and use enough trials to tell a fix from chance.

If the bug began between two known versions, make the reproduction return a pass or fail so you can use it with `git bisect run`. For a slowdown, compare both versions on the same input and record the baseline before changing code.

If only a person can perform the steps, copy and adapt the [guided reproduction script](hitl-loop.template.sh). If no run reproduces the failure, ask for a redacted trace, timestamps, or observations from the affected environment. Report where reproduction stopped.
