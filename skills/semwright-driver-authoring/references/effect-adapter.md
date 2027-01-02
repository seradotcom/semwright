# Effect adapter

A driver for an application whose documents an agent changes with code can also back a governed profile. The owner then approves typed operations instead of a script or a whole changed file. The checked-in `docs/effect-adapters.md` is the full guide; this is the order of work.

1. Implement `EffectAdapter` from `semwright-effect-governance`: `schema`, `open_scratch`, `state`, `apply`, `adopt`, `save_and_reopen`, and optionally `summarize`. Use `reference.rs` in that crate as the worked example. Do not write a plan or replay algorithm of your own.
2. Classify every property. Mark one `managed` only when conformance proves it. `sensitive` covers paths, executable text, expressions and external libraries. Anything not reviewed stays `unclassified`. Leave out constructors that take paths or free text.
3. Make state digests independent of path and session, and mark an incomplete reading `complete: false` with a reason. `save_and_reopen` must read the document back from storage.
4. Keep the error meanings: `Unknown` when the outcome is uncertain, `Stale` when the operation no longer fits, any other error only when nothing changed.
5. Run `run_conformance` on a disposable document and commit the `api-coverage/v1` report as a golden file. Review every `surface_changes` entry, because wider typed surface is wider authority.
6. Expose `<namespace>.effect.plan` (`plan`, then `governed::plan_report`) and `<namespace>.effect.apply` (`governed::apply_typed`).
   - Plan is mutating and idempotent. Apply is destructive and not idempotent.
   - Path, digest and size inputs are bounded.
   - Tag both commands `effect:plan` and `effect:apply`.
   - List in `not_observed` everything the adapter never reads.
7. Test the end-to-end path the way `tests/governed.rs` in the crate does: plan, the JSON round trip, apply, a base that changed in the meantime, and a refused apply.

Installing a driver never grants its effect commands. The owner adds the profile and the policy grants.
