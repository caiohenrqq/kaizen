# Code review standard

## Correctness

- Trace changed bounds with concrete inputs such as empty input, the last element, and an exact page multiple. Correct comparisons or offsets that skip or repeat work.
- Trace writes through success, early returns, and failure. Make related updates atomic or undo partial changes on failure. Release any claim or resource every exit path leaves behind.
- Find every writer of changed lifecycle state, including jobs and database triggers. Compare what each writer reads with what its update checks. When a retry, stale writer, or concurrent update can produce an invalid state, enforce the full precondition at the write or serialize the writers.
- Check whether remaining callers reach deleted files through imports, string paths, routes, or registration side effects. Update those callers or keep the files they still need.
- Trace changed setup and automation through the actual working directory, inputs, quoting, and environment inherited by child processes. Align checks and fallbacks with the command they stand in for when those details change its behavior.

## Contracts and errors

- Follow changed optional values, sentinels, and defaults through callers and user-visible results. Give distinct outcomes distinct representations when callers need to tell them apart.
- Look for casts, broad types, or raw values that bypass a real invariant. Validate at the boundary and pass the validated type or shape to callers.
- Follow errors to the caller that acts on them. Propagate or handle failures explicitly and preserve the cause and operation context. Keep an empty result distinguishable from a failed operation.

## Simplicity

- **CODE-003.** Look for nested branches that only guard whether work can proceed. Return early when that keeps the main path clear and preserves effects and cleanup.
- **CODE-003.** Look for functions that mix distinct steps or refactors that add pass-through layers. Keep functions focused and use the shortest implementation that stays clear. Extract a named step when it hides a coherent detail and inline wrappers that only forward arguments.
- **CODE-005.** Look for new branches or public options without a current use, extension points with no consumers, and legacy paths no supported input reaches. Remove them after checking current callers and data.
- Look for feature policy added to a shared helper or logic that depends on another module's internals. Move it to the module that owns the policy or data, or pass in the computed value.

## Duplication

- Look for helpers or dependencies that repeat an existing repository, platform, or standard-library operation. Use the existing implementation and name it in the fix.
- Look for a new copy of a mapping or a set of values repeatedly passed together. Give the mapping one owner or define a shared type when callers use the same contract.

## Comments

- **CODE-006.** Look for commented-out code and comments that restate names or adjacent statements. Delete them. When a comment explains intent that the diff changes, update the rationale where it applies.
- **CODE-006.** Look for caller obligations or guarantees that a signature leaves unclear. Document the contract where callers encounter it.

## Tests

- Compare changed behavior with the cases the tests exercise. Add a case that fails for the missed boundary, error path, or regression and passes when the behavior is fixed.
- Check whether deleted or weakened tests covered behavior that still ships. Restore the lost assertion or put equivalent coverage at the entry point that owns the behavior.
