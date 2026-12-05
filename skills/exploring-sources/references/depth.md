# Depth checks

## Choose what to read first

- Start where the behavior is decided: the main skill or module bodies, then the references they load, then the scripts they run.
- Use the source's own design records, such as ADRs, solution notes, or coding standards. They state why the design holds, which the code alone does not show.
- Read a test to learn which behavior the authors protect.
- Skip generated files, lockfiles, vendored code, assets, and copies of one file for other platforms.

## A large source

- Rank directories by size, then read the core of the three to five areas closest to our question.
- State which areas you skipped and why. A report that names its coverage is more useful than one that implies full coverage.
- Search the whole tree for a term before you claim the source lacks something.

## Signs of a shallow report

- A claim cites a README, a guide page, or a search result instead of the file that implements it.
- A strength has no matching weakness, cost, or limit.
- A recommendation does not say which of our files would change.
- The comparison names their features but not our matching mechanism.

When you see one of these signs, return to step 4 for that area.
