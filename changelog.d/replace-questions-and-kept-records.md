- `filesystem.write` and `artifact.handoff` ask before replacing a file that already exists, also
  when `confirm_mutations=false`. The question says that the current contents will be lost.
  Creating a file and rewriting one the same session wrote stay as they were. An approval covers
  only the contents that were there when it was asked: a file saved in the meantime is kept, and
  one too large to compare (64 MiB) is not replaced. See "Replacing a file that already exists" in
  `docs/permissions.md`.
  Automation that overwrites files made elsewhere now needs an answer, or a new file name.
- The audit no longer forgets a change because many other requests came after it. Records of
  operations that may have changed something, or that a person was asked about, are kept for at
  least 30 days in `kept-*.jsonl`, apart from the journal that rotates by size.
  `semwright audit tail --changes` shows only those. If they ever fill 1 GiB, Semwright refuses
  further changes until the owner moves them away; reading, stopping and giving up a permission
  go on. Records now name the risk class of the operation.
- Approval questions name the Blender object, material or light that a command changes. Before, a
  command that works by reference showed only the encoded reference, so nobody could tell what it
  was about to change.
