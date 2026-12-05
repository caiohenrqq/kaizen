# Test a cause and verify the fix

Rank causes before testing so the first plausible explanation gets the same scrutiny as the others. For each cause, name the change and predict the result. Use a breakpoint or a log at the boundary where the predictions differ. Change one variable per run.

Select a regression test that exercises the behaviour in a way the user reaches it. If several calls must interact to trigger the bug, keep that interaction in the test. If no existing test boundary reaches it, record the gap and verify with the reproduction command.

Run the regression test against the old behaviour and then the fix. Repeat the original, unreduced reproduction. For timing issues, compare measurements collected under the same conditions. Search the diff for your debug tags and account for every temporary file before reporting the cause.
