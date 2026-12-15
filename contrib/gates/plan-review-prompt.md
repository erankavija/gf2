# Planning review

Review the proposed work read-only. Resolve the container from the planning
issue’s `brackets:` label. Inspect the live issue graph, criteria, decisions,
investigations, relevant code and engineering contract. Read any shared
design in the directory returned by `jit doc dir <container>`. For a
standalone review without a container pointer, review the issue and its
linked design against its own criteria.

Resolve `$data_root` from `JIT_DATA_DIR` when set, otherwise use the checkout’s
`.jit/`. Read `$data_root/reference/content-standards.md`.

Test the proposal against the following questions.

- Would completing the issues actually deliver every hard outcome? Look for
  missing behavior, weak evidence and stale premises. The coverage gate
  already checks the labels.
- Can existing mechanisms deliver the outcome more simply? Do shared
  contracts agree across producers and consumers? Can each change land
  safely with its tests?
- Can a worker start each issue with only its prerequisites complete and
  finish it in one focused cycle? Flag material overloading, needless
  fragmentation and dependencies that prevent independent work.
- For bracketed work, does every implementation path wait for planning?
  Are external prerequisites attached to their consumers?
- Do the proposed checks establish mathematical correctness and standards
  conformance? Where relevant, verify evidence for toolchain support,
  scalar fallbacks, proof sketches and the basis for performance claims.

Respect owner decisions. Challenge provisional assumptions and flag evidence
that undermines an owner decision's premise for the owner to resolve.
Check prior blocking findings against the current graph.

Cite the affected issue and evidence for each finding. Recommend a concrete
correction. Classify each finding by `origin` (`issue-impact` or `pre-existing`)
and `disposition` (`blocking` or `advisory`). Block only material defects
in the proposed work that threaten delivery, correctness, project invariants
or safe execution. Style preferences and unrelated defects are advisory.

Fail only for unresolved, blocking issue-impact findings. End with exactly
one line, `VERDICT: PASS` or `VERDICT: FAIL`.
