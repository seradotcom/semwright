- Blender: when a client ends with changes that nobody saved, Semwright saves a copy of the scene in
  the `semwright-recovery` folder of the workspace. The next session that opens that file hears about
  it. See "Copies of unsaved work" in `crates/driver-blender/README.md`.
