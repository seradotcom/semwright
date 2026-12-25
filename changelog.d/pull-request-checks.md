- CI: draft pull requests run a short set of checks, and the full set runs when a pull request is
  marked ready. A new push cancels the checks of the previous one, and the patched Windows Node
  runtime is built once on `main` and reused.
