# Review bench corpus

The `review-bench` tool (`tools/review-bench`) replays every case of this corpus
through the review, matches the findings against the expected bugs and compares
the medians with `baseline.toml`. The `Review bench` workflow runs it on every
pull request that touches the review tool, the bench or the corpus.

## A case

```
cases/<case-id>/
  case.toml            origin, changed files, expected bugs
  patches/<path>.patch the file patch, hunks only, as the forge returns it
  head/<path>          the file content at the head of the change
```

- `origin = "real"`: a bug that shipped and was fixed later. The case replays the
  whole pull request that introduced it, with `pull_request` naming it and
  `fix_commit` the commit that fixed it. The head files are taken at the head
  commit of that pull request.
  A real case may pin several bugs fixed by different commits: `fix_commit`
  names the commit that fixed the first one, and the comment above each expected
  bug names its own fix.
- `origin = "injected"`: a bug written on purpose into public code of the
  organisation, at a fixed commit named in the manifest.

An expected bug is found when a finding names the same file, a line within
`lines` widened by the baseline `window`, and at least one of `keywords`
(case-insensitive). One finding validates at most one bug; a finding that
validates none is a false alert.

## Rules

- Cases come from the public repositories of the organisation only, and never
  name a private product.
- Line ranges are read from the head files, never copied from a report.
- `baseline.toml` only changes through a reviewed commit. The bench prints the
  block to paste when the score improves.
- A real bug the review missed outside the bench becomes a new case.

## Cost

The summary ends with the tokens billed per model. A call whose response
carried no usage block is counted apart and makes the totals a lower bound. A
request that timed out is not counted at all, although the API may have billed
it.
