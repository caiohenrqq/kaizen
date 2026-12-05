# Hierarchy, steps and splitting

Put ordered steps first. Keep definitions and constraints next to the step or concept that uses them. Give a branch its own reference file when the other branches can complete without that information.

Make completion observable. For a migration, ask the agent to account for every changed caller and run the same check each caller relies on. A request to produce a list is complete even when that list misses callers.

If agents rush an early phase to reach a later one, first strengthen the completion condition. Split the sequence across a handoff only when the early phase needs its own output and the stricter condition has failed in practice.
