# Default review rules

Used when the repository of a pull request has no rules file of its own. A repository's own rules
(for example `AGENTS.md`) replace this file; they are read at the base branch of the pull request,
so a pull request cannot relax the rules it is reviewed by.

## What to check

1. **It does what it says.** Read the description, then the diff. Every claim in the description
   is backed by code in the diff or by evidence (a test, a measurement, a log). A claim with no
   evidence is a finding.
2. **Correctness.** Follow the changed code with concrete inputs, including empty, zero, missing
   and very large ones. Look for errors that are swallowed, defaults that hide a missing value, and
   state shared between threads or processes.
3. **Callers and callees.** Every call site of a changed function still passes what it expects.
   Every changed data format has all its readers and writers changed.
4. **Tests.** New behaviour has a test that fails without the change. A test that only repeats the
   implementation is not a test.
5. **Reuse.** The change uses what the repository already has instead of a second copy.
6. **Scope.** The diff holds what the description says and nothing else: no unrelated rewrites,
   no debugging leftovers, no secrets, no generated files that do not belong.
7. **Speed and cost.** Work inside loops over many items is justified; nothing is computed twice
   that could be computed once.
8. **Words.** Names, comments and documentation describe the code as it is now.

## How to report

- One finding per point, with the file and line, the input or state that shows the problem, and
  what happens. Rank them: wrong results or data loss first, style last.
- When something is unclear, ask the author before calling it a finding.
- Say what was checked and found correct, so the next reviewer does not repeat it.
- A finding that was fixed is checked again on the new commits before it is closed.
