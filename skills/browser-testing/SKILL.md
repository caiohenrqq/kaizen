---
name: browser-testing
description: Use when verifying changes to a user interface, including changed interactions, responsive layouts, and regression fixes.
---

# Test in a browser

Written from zero. Use VERIFY-001 through VERIFY-003 for timing, data isolation, and delegated layout work.

1. Start the local build with disposable data and local service endpoints. Check the active endpoints before you run a flow that writes. For a delegated screen layout, include the approved reference.
2. Before committing, open the app in a real browser. Start each changed flow at the user's entry point. Use the actual controls and check the resulting UI and local data. Exercise the failure and recovery paths the change affects.
3. Set a mobile viewport and a laptop viewport. Record their widths. Use browser developer tools to compare the edges that should align. Measure bounding boxes, check line wrapping, and compare scroll width with client width where horizontal overflow is unexpected.
4. Record the flows, widths, and results. Fix regressions and repeat the affected steps before committing.
