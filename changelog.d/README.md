# Changelog entries

Every pull request with a user-visible change adds one file here, named after its branch or
topic (for example `windows-lock-screen.md`), with the text as it should appear in
`CHANGELOG.md`:

```md
- Windows: the lock screen is reported as a locked desktop.
```

Separate files do not conflict, so a merge does not force other pull requests to update their
branch and run every check again. At release time, move the entries into the `Unreleased`
section and delete the files with:

```sh
python3 scripts/dev/collect-changelog.py
```
