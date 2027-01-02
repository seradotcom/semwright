# Command reference

Generated from `schemas/commands.json`; do not edit by hand.

189 built-in descriptors. A descriptor is not proof of live backend support.
Run `semwright doctor` and consult `compatibility.md` and `../VERIFY.md`.

Every command accepts only its documented properties. Use `commands describe NAME`
for the authoritative input/output schema. Return schemas are intentionally broad
for many backends at this stage; strengthening them is a release gate.

| Command | Required capability | Risk | Timeout | Candidate backends |
|---|---|---|---:|---|
| `doctor` | `desktop.observe` | read_only | 10000 ms | core |
| `capabilities.list` | `desktop.observe` | read_only | 10000 ms | core |
| `commands.search` | `desktop.observe` | read_only | 10000 ms | core |
| `commands.describe` | `desktop.observe` | read_only | 10000 ms | core |
| `audit.tail` | `desktop.observe` | read_only | 10000 ms | core |
| `plugin.list` | `desktop.observe` | read_only | 10000 ms | core |
| `plugin.describe` | `desktop.observe` | read_only | 10000 ms | core |
| `recipe.list` | `desktop.observe` | read_only | 10000 ms | core |
| `recipe.validate` | `desktop.observe` | read_only | 10000 ms | core |
| `recipe.run` | `desktop.observe` | mutating | 300000 ms | core |
| `governed.propose` | `governed` | mutating | 300000 ms | core |
| `governed.select` | `governed` | mutating | 300000 ms | core |
| `governed.apply` | `governed` | mutating | 300000 ms | core |
| `governed.adopt` | `governed` | destructive | 300000 ms | core |
| `governed.discard` | `governed` | mutating | 10000 ms | core |
| `app.list` | `app.observe` | read_only | 10000 ms | atspi, macos, windows |
| `app.launch` | `app.launch` | code_execution | 10000 ms | system |
| `app.close` | `app.close`, `window.manage` | destructive | 10000 ms | sway, hyprland, gnome, kwin, x11 |
| `window.list` | `window.observe` | read_only | 10000 ms | sway, hyprland, gnome, kwin, x11, macos, windows |
| `window.focus` | `window.manage` | mutating_reversible | 10000 ms | sway, hyprland, gnome, kwin, x11, macos, windows |
| `window.move` | `window.manage` | mutating_reversible | 10000 ms | sway, hyprland, gnome, kwin, x11, macos, windows |
| `window.resize` | `window.manage` | mutating_reversible | 10000 ms | sway, hyprland, gnome, kwin, x11, macos, windows |
| `window.close` | `window.manage` | destructive | 10000 ms | sway, hyprland, gnome, kwin, x11, macos, windows |
| `ui.snapshot` | `ui.observe` | read_only | 10000 ms | atspi, macos, windows |
| `ui.find` | `ui.observe` | read_only | 10000 ms | core |
| `ui.hit_test` | `ui.observe` | read_only | 3000 ms | atspi, macos, windows |
| `ui.inspect` | `ui.observe` | read_only | 5000 ms | atspi, macos, windows |
| `ui.invoke` | `ui.invoke` | mutating | 10000 ms | atspi, macos, windows |
| `ui.set_text` | `ui.invoke` | mutating | 10000 ms | atspi, macos, windows |
| `ui.read_text` | `ui.text.read` | secret_access | 10000 ms | atspi, macos, windows |
| `ui.set_value` | `ui.invoke` | mutating_reversible | 10000 ms | atspi, macos, windows |
| `ui.get_value` | `ui.observe` | read_only | 10000 ms | atspi, macos, windows |
| `ui.toggle` | `ui.invoke` | mutating | 10000 ms | atspi, macos, windows |
| `ui.select` | `ui.invoke` | mutating | 10000 ms | atspi, windows |
| `ui.expand` | `ui.invoke` | mutating | 10000 ms | atspi, macos, windows |
| `portal.start` | `input.keyboard`, `input.pointer` | privilege_sensitive | 120000 ms | portal |
| `portal.stop` | `desktop.observe` | mutating_reversible | 10000 ms | portal |
| `portal.status` | `desktop.observe` | read_only | 10000 ms | portal |
| `portal.restore.clear` | `desktop.observe` | mutating | 10000 ms | portal |
| `input.key` | `input.keyboard` | mutating | 10000 ms | portal, x11, macos, windows |
| `input.type` | `input.keyboard` | mutating | 10000 ms | portal, macos, windows |
| `pointer.move` | `input.pointer` | mutating | 10000 ms | portal, x11, macos, windows |
| `pointer.click` | `input.pointer` | mutating | 10000 ms | portal, x11, macos, windows |
| `pointer.click_at` | `input.pointer` | mutating | 10000 ms | windows |
| `pointer.drag` | `input.pointer` | mutating | 15000 ms | windows |
| `pointer.scroll` | `input.pointer` | mutating | 10000 ms | portal, macos, windows |
| `screen.capture` | `screen.capture` | secret_access | 120000 ms | portal, macos, windows |
| `screen.capture_window` | `screen.capture` | secret_access | 20000 ms | windows |
| `screen.read_elements` | `screen.capture` | secret_access | 120000 ms | portal, macos, windows |
| `screen.stream_info` | `desktop.observe` | read_only | 10000 ms | portal |
| `screen.stream.start` | `screen.capture` | secret_access | 120000 ms | portal |
| `screen.stream.capture` | `screen.capture` | secret_access | 45000 ms | portal |
| `screen.stream.stop` | `screen.capture` | mutating_reversible | 10000 ms | portal |
| `clipboard.read` | `clipboard.read` | secret_access | 10000 ms | clipboard, portal, macos, windows |
| `clipboard.write` | `clipboard.write` | mutating | 10000 ms | clipboard, portal, macos, windows |
| `process.list` | `process.observe` | read_only | 10000 ms | system |
| `process.signal` | `process.manage` | destructive | 10000 ms | system |
| `filesystem.read` | `filesystem.read` | read_only | 10000 ms | filesystem |
| `filesystem.write` | `filesystem.write` | mutating_reversible | 10000 ms | filesystem |
| `artifact.handoff` | `filesystem.read:source_root`, `filesystem.write:destination_root` | mutating | 30000 ms | artifacts |
| `notifications.send` | `notifications.send` | mutating | 10000 ms | system |
| `network.status` | `desktop.observe` | read_only | 10000 ms | system |
| `systemd.user.status` | `desktop.observe` | read_only | 10000 ms | system |
| `blender.status` | `blender.observe` | read_only | 30000 ms | blender |
| `blender.scene.inspect` | `blender.observe` | read_only | 30000 ms | blender |
| `blender.object.list` | `blender.observe` | read_only | 30000 ms | blender |
| `blender.object.get` | `blender.observe` | read_only | 30000 ms | blender |
| `blender.object.create` | `blender.modify` | mutating | 30000 ms | blender |
| `blender.object.delete` | `blender.modify` | destructive | 30000 ms | blender |
| `blender.object.transform` | `blender.modify` | mutating_reversible | 30000 ms | blender |
| `blender.collection.list` | `blender.observe` | read_only | 30000 ms | blender |
| `blender.collection.create` | `blender.modify` | mutating | 30000 ms | blender |
| `blender.collection.link` | `blender.modify` | mutating_reversible | 30000 ms | blender |
| `blender.material.list` | `blender.observe` | read_only | 30000 ms | blender |
| `blender.material.create` | `blender.modify` | mutating | 30000 ms | blender |
| `blender.material.assign` | `blender.modify` | mutating_reversible | 30000 ms | blender |
| `blender.render.settings` | `blender.modify` | mutating_reversible | 30000 ms | blender |
| `blender.render` | `blender.modify` | mutating | 300000 ms | blender |
| `blender.export.glb` | `blender.modify` | mutating | 120000 ms | blender |
| `blender.file.save` | `blender.modify` | destructive | 30000 ms | blender |
| `blender.file.open` | `blender.modify` | destructive | 30000 ms | blender |
| `blender.file.save_new` | `blender.modify` | mutating | 30000 ms | blender |
| `blender.file.save_current` | `blender.modify` | destructive | 30000 ms | blender |
| `blender.file.inspect` | `blender.observe` | read_only | 30000 ms | blender |
| `browser.status` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.launch` | `browser.modify` | code_execution | 60000 ms | chromium |
| `browser.tab.list` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.tab.open` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.tab.close` | `browser.modify` | destructive | 60000 ms | chromium |
| `browser.tab.focus` | `browser.modify` | mutating_reversible | 60000 ms | chromium |
| `browser.navigate` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.dom.snapshot` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.dom.query` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.dom.click` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.dom.fill` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.screenshot` | `screen.capture` | secret_access | 60000 ms | chromium |
| `browser.downloads.status` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.diagnostics` | `browser.observe` | read_only | 60000 ms | chromium |
| `plugin.install` | `plugin.manage` | code_execution | 30000 ms | core |
| `plugin.remove` | `plugin.manage` | destructive | 30000 ms | core |
| `plugin.doctor` | `desktop.observe` | read_only | 30000 ms | core |
| `capabilities.search` | `desktop.observe` | read_only | 10000 ms | core |
| `capabilities.describe` | `desktop.observe` | read_only | 10000 ms | core |
| `route.plan` | `desktop.observe` | read_only | 10000 ms | core |
| `permissions.check` | `desktop.observe` | read_only | 10000 ms | core |
| `permissions.explain` | `desktop.observe` | read_only | 10000 ms | core |
| `permissions.list` | `desktop.observe` | read_only | 10000 ms | core |
| `permissions.part.use` | `desktop.observe` | read_only | 10000 ms | core |
| `permissions.project.use` | `desktop.observe` | read_only | 330000 ms | core |
| `permissions.revoke` | `desktop.observe` | mutating | 10000 ms | core |
| `run.start` | `desktop.observe` | privilege_sensitive | 10000 ms | core |
| `run.status` | `desktop.observe` | read_only | 10000 ms | core |
| `run.report` | `desktop.observe` | read_only | 10000 ms | core |
| `run.stop` | `desktop.observe` | mutating_reversible | 10000 ms | core |
| `run.close` | `desktop.observe` | privilege_sensitive | 10000 ms | core |
| `jobs.start` | `desktop.observe` | read_only | 10000 ms | core |
| `jobs.list` | `desktop.observe` | read_only | 10000 ms | core |
| `jobs.get` | `desktop.observe` | read_only | 10000 ms | core |
| `jobs.cancel` | `desktop.observe` | read_only | 10000 ms | core |
| `workflow.candidate.delete` | `workflow.manage` | destructive | 10000 ms | core |
| `workflow.candidates.list` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.candidate.get` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.compile` | `workflow.record` | mutating_reversible | 30000 ms | core |
| `workflow.demote` | `workflow.manage` | mutating_reversible | 30000 ms | core |
| `workflow.promote` | `workflow.manage` | mutating_reversible | 30000 ms | core |
| `workflow.promotions.list` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.record.start` | `workflow.record` | mutating_reversible | 10000 ms | core |
| `workflow.record.stop` | `workflow.record` | mutating_reversible | 10000 ms | core |
| `workflow.replay` | `workflow.record` | mutating | 300000 ms | core |
| `workflow.trace.delete` | `workflow.manage` | destructive | 10000 ms | core |
| `workflow.trace.get` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.traces.list` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.verify` | `workflow.record` | mutating_reversible | 30000 ms | core |
| `workflow.patterns.list` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.pattern.get` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.suggestions.list` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.suggestion.get` | `workflow.record` | read_only | 10000 ms | core |
| `workflow.suggestion.dismiss` | `workflow.manage` | mutating_reversible | 10000 ms | core |
| `workflow.suggestion.restore` | `workflow.manage` | mutating_reversible | 10000 ms | core |
| `workflow.suggestion.compile` | `workflow.record` | mutating_reversible | 30000 ms | core |
| `workflow.proposal.accept` | `workflow.record` | mutating_reversible | 30000 ms | core |
| `workflow.proposal.dismiss` | `workflow.manage` | mutating_reversible | 30000 ms | core |
| `workflow.proposal.get` | `workflow.record` | read_only | 30000 ms | core |
| `workflow.proposal.plan` | `workflow.record` | read_only | 300000 ms | core |
| `workflow.proposals.list` | `workflow.record` | read_only | 30000 ms | core |
| `browser.page.reload` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.page.stop` | `browser.modify` | mutating_reversible | 60000 ms | chromium |
| `browser.page.back` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.page.forward` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.frame.list` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.semantic.snapshot` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.semantic.query` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.semantic.inspect` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.element.focus` | `browser.modify` | mutating_reversible | 60000 ms | chromium |
| `browser.element.scroll` | `browser.modify` | mutating_reversible | 60000 ms | chromium |
| `browser.element.click` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.element.fill` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.element.hover` | `browser.modify` | mutating_reversible | 60000 ms | chromium |
| `browser.element.press` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.element.check` | `browser.modify` | mutating_reversible | 60000 ms | chromium |
| `browser.element.select` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.semantic.wait` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.dialog.status` | `browser.observe` | read_only | 60000 ms | chromium |
| `browser.dialog.respond` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.element.drag_to` | `browser.modify` | mutating | 60000 ms | chromium |
| `browser.element.upload` | `browser.modify`, `filesystem.read:root` | secret_access | 60000 ms | chromium |
| `browser.page.scroll` | `browser.modify` | mutating_reversible | 60000 ms | chromium |
| `project.create` | `filesystem.read:root`, `project.manage` | mutating | 10000 ms | core |
| `project.asset.register` | `filesystem.read:root`, `project.manage` | mutating | 20000 ms | core |
| `project.asset.inspect` | `filesystem.read:root` | read_only | 10000 ms | core |
| `project.asset.rename` | `filesystem.read:root`, `project.manage` | mutating | 10000 ms | core |
| `project.asset.reconcile` | `filesystem.read:root`, `project.manage` | mutating | 20000 ms | core |
| `project.asset.native_origin` | `filesystem.read:root` | read_only | 45000 ms | core |
| `project.asset.reconcile_native` | `filesystem.read:root`, `project.manage` | mutating | 45000 ms | core |
| `project.asset.record_native_master` | `filesystem.read:root`, `project.manage` | mutating | 45000 ms | core |
| `project.asset.rebind` | `filesystem.read:root`, `project.manage` | mutating | 20000 ms | core |
| `project.asset.tombstone` | `filesystem.read:root`, `project.manage` | mutating | 10000 ms | core |
| `project.query` | `filesystem.read:root` | read_only | 10000 ms | core |
| `project.impact` | `filesystem.read:root` | read_only | 20000 ms | core |
| `project.revisions` | `filesystem.read:root` | read_only | 10000 ms | core |
| `project.edge.declare` | `filesystem.read:root`, `project.manage` | mutating | 10000 ms | core |
| `project.manifest.export` | `filesystem.read:root` | read_only | 10000 ms | core |
| `project.manifest.import` | `filesystem.read:root`, `project.manage` | mutating | 20000 ms | core |
| `project.asset.provenance` | `filesystem.read:root` | read_only | 10000 ms | core |
| `project.gc.preview` | `filesystem.read:root` | read_only | 10000 ms | core |
| `project.gc.collect` | `filesystem.read:root`, `project.manage` | mutating | 10000 ms | core |
| `providers.release_bound` | `providers.release_bound` | mutating | 15000 ms | core |
| `providers.mount.observe` | `filesystem.read` | read_only | 10000 ms | core |
| `providers.execute_bound` | `providers.execute_bound` | mutating | 300000 ms | core |

## `doctor`

Probe available backends, current policy, session and remediation instructions.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `capabilities.list`

Return capabilities granted to this session, not merely installed APIs.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `commands.search`

Search the shared typed command registry.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "query": {
      "type": "string",
      "maxLength": 256
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 100
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `commands.describe`

Describe input/output schemas, risk and backend candidates.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 128
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `audit.tail`

Return recent metadata-only audit records. With changes:true, only finished operations that may have changed something or that a person was asked about; other requests cannot push those out of view.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 500
    },
    "changes": {
      "type": "boolean"
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `plugin.list`

List configured, digest-pinned plugins and sandbox status.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `plugin.describe`

Describe a configured plugin manifest.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 80
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `recipe.list`

List example recipes available in the repository.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `recipe.validate`

Validate a versioned declarative recipe without executing it.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "recipe": {
      "type": "object",
      "maxProperties": 20
    }
  },
  "required": [
    "recipe"
  ],
  "additionalProperties": false
}
```

## `recipe.run`

Execute a validated recipe; each step re-enters the broker.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "recipe": {
      "type": "object",
      "maxProperties": 20
    },
    "inputs": {
      "type": "object",
      "maxProperties": 64
    }
  },
  "required": [
    "recipe"
  ],
  "additionalProperties": false
}
```

## `governed.propose`

Run a governed profile's MCP code tool on a shadow copy of a workspace document, then express its effect as typed changes plus declared opaque residue through the profile's effect adapter, or as one whole-document change when the profile has none. The real file is not modified. `consequences` names what the typed changes do to datablocks that none of them names.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "profile": {
      "type": "string",
      "minLength": 1,
      "maxLength": 64,
      "pattern": "^[A-Za-z0-9][A-Za-z0-9_-]*$"
    },
    "document": {
      "type": "string",
      "maxLength": 1024,
      "pattern": "^[A-Za-z0-9_][A-Za-z0-9_./ -]*$"
    },
    "code": {
      "type": "string",
      "minLength": 1,
      "maxLength": 262144
    }
  },
  "required": [
    "profile",
    "document",
    "code"
  ],
  "additionalProperties": false
}
```

## `governed.select`

Make a new plan with some of the typed changes of a proposed one, named by their position in `typed`. The adapter replays only those on the frozen copy, so the new plan has its own result and its own consequences. Opaque changes cannot be chosen. The first plan stays open and the real file is not modified.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "plan_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{32}$"
    },
    "plan_digest": {
      "type": "string",
      "pattern": "^[0-9a-f]{64}$"
    },
    "keep": {
      "type": "array",
      "minItems": 1,
      "maxItems": 1024,
      "uniqueItems": true,
      "items": {
        "type": "integer",
        "minimum": 0,
        "maximum": 1023
      }
    }
  },
  "required": [
    "plan_id",
    "plan_digest",
    "keep"
  ],
  "additionalProperties": false
}
```

## `governed.apply`

Replay a proposed plan's typed changes on the real document through the profile's effect adapter; saves only when the result matches the planned state. Opaque changes are applied only by adopt; typed_only drops them explicitly. A plan from governed.select applies just the changes chosen there.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "plan_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{32}$"
    },
    "plan_digest": {
      "type": "string",
      "pattern": "^[0-9a-f]{64}$"
    },
    "typed_only": {
      "type": "boolean",
      "default": false
    }
  },
  "required": [
    "plan_id",
    "plan_digest"
  ],
  "additionalProperties": false
}
```

## `governed.adopt`

Replace the real document with the frozen shadow result of a proposed plan, including opaque changes, after checking the real file is unchanged; reads the file back to verify.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "plan_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{32}$"
    },
    "plan_digest": {
      "type": "string",
      "pattern": "^[0-9a-f]{64}$"
    }
  },
  "required": [
    "plan_id",
    "plan_digest"
  ],
  "additionalProperties": false
}
```

## `governed.discard`

Forget a proposed plan so it can no longer be applied or adopted. Shadow files remain in the profile's shadow directory.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "plan_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{32}$"
    }
  },
  "required": [
    "plan_id"
  ],
  "additionalProperties": false
}
```

## `app.list`

Enumerate accessible applications; incomplete accessibility is reported.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `app.launch`

Launch only an administrator-configured, digest-pinned application key, never arbitrary argv. Available on Linux, macOS and Windows when the owner configures launch keys; an application entry can ask for Chromium/Electron accessibility so its web content is visible to ui.snapshot. Unconfigured hosts fail closed rather than interpreting the key as an ambient executable. On Windows the application starts behind the person's current window unless foreground is true; activation reports what was asked (macOS cannot ask, Linux omits it).

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "application": {
      "type": "string",
      "maxLength": 128
    },
    "foreground": {
      "type": "boolean"
    }
  },
  "required": [
    "application"
  ],
  "additionalProperties": false
}
```

## `app.close`

Close a referenced application window with external confirmation.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `window.list`

List compositor-native windows with opaque session references.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `window.focus`

Focus the exact referenced window.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `window.move`

Move a referenced window in logical compositor coordinates.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "x": {
      "type": "integer",
      "minimum": -32768,
      "maximum": 32767
    },
    "y": {
      "type": "integer",
      "minimum": -32768,
      "maximum": 32767
    }
  },
  "required": [
    "ref",
    "x",
    "y"
  ],
  "additionalProperties": false
}
```

## `window.resize`

Resize a referenced window in logical compositor coordinates.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "width": {
      "type": "integer",
      "minimum": 1,
      "maximum": 16384
    },
    "height": {
      "type": "integer",
      "minimum": 1,
      "maximum": 16384
    }
  },
  "required": [
    "ref",
    "width",
    "height"
  ],
  "additionalProperties": false
}
```

## `window.close`

Request application close; unsaved work may be lost.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `ui.snapshot`

Bounded semantic accessibility snapshot with conservative revision deltas. No screenshot or OCR.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "app": {
      "type": "string",
      "maxLength": 255
    },
    "max_nodes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 2000
    },
    "max_depth": {
      "type": "integer",
      "minimum": 0,
      "maximum": 32
    },
    "actionable": {
      "type": "boolean"
    },
    "since_revision": {
      "type": "integer",
      "minimum": 0
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `ui.find`

Exact or ranked discovery. Ambiguous matches are returned, never auto-invoked.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "selector": {
      "type": "object",
      "properties": {
        "app": {
          "type": "string",
          "maxLength": 255
        },
        "role": {
          "type": "string",
          "maxLength": 80
        },
        "name": {
          "type": "object",
          "properties": {
            "op": {
              "type": "string",
              "enum": [
                "exact",
                "regex"
              ]
            },
            "value": {
              "type": "string",
              "maxLength": 512
            }
          },
          "required": [
            "op",
            "value"
          ],
          "additionalProperties": false
        },
        "states": {
          "type": "array",
          "items": {
            "type": "string",
            "maxLength": 80
          },
          "maxItems": 32
        },
        "action": {
          "type": "string",
          "maxLength": 80
        },
        "ancestor": {
          "type": "string",
          "maxLength": 80,
          "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
        },
        "nth": {
          "type": "integer",
          "minimum": 0,
          "maximum": 1999
        },
        "query": {
          "type": "string",
          "maxLength": 256
        },
        "help": {
          "type": "object",
          "properties": {
            "op": {
              "type": "string",
              "enum": [
                "exact",
                "regex"
              ]
            },
            "value": {
              "type": "string",
              "maxLength": 512
            }
          },
          "required": [
            "op",
            "value"
          ],
          "additionalProperties": false
        },
        "framework": {
          "type": "string",
          "maxLength": 128
        },
        "attributes": {
          "type": "object",
          "maxProperties": 32,
          "additionalProperties": {
            "type": "string",
            "maxLength": 1024
          }
        },
        "relation": {
          "type": "object",
          "properties": {
            "kind": {
              "type": "string",
              "maxLength": 128
            },
            "target": {
              "type": "string",
              "maxLength": 80,
              "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
            }
          },
          "required": [
            "kind"
          ],
          "additionalProperties": false
        },
        "facet": {
          "type": "string",
          "enum": [
            "text",
            "value",
            "selection",
            "table",
            "document",
            "image",
            "hypertext",
            "scroll",
            "window",
            "transform"
          ]
        },
        "text": {
          "type": "object",
          "properties": {
            "editable": {
              "type": "boolean"
            },
            "password": {
              "type": "boolean"
            },
            "has_selection": {
              "type": "boolean"
            }
          },
          "required": [],
          "additionalProperties": false
        },
        "value": {
          "type": "object",
          "properties": {
            "current_minimum": {
              "type": "number"
            },
            "current_maximum": {
              "type": "number"
            }
          },
          "required": [],
          "additionalProperties": false
        },
        "selection": {
          "type": "object",
          "properties": {
            "selected": {
              "type": "boolean"
            },
            "multi_select": {
              "type": "boolean"
            }
          },
          "required": [],
          "additionalProperties": false
        },
        "table": {
          "type": "object",
          "properties": {
            "row": {
              "type": "integer",
              "minimum": 0,
              "maximum": 1000000
            },
            "column": {
              "type": "integer",
              "minimum": 0,
              "maximum": 1000000
            },
            "min_rows": {
              "type": "integer",
              "minimum": 0,
              "maximum": 1000000
            },
            "min_columns": {
              "type": "integer",
              "minimum": 0,
              "maximum": 1000000
            }
          },
          "required": [],
          "additionalProperties": false
        }
      },
      "required": [],
      "additionalProperties": false
    },
    "max_nodes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 2000
    },
    "max_depth": {
      "type": "integer",
      "minimum": 0,
      "maximum": 32
    }
  },
  "required": [
    "selector"
  ],
  "additionalProperties": false
}
```

## `ui.hit_test`

Resolve a screen point through the native accessibility system into an exact semantic UI reference. Read-only; never clicks.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "x": {
      "type": "integer",
      "minimum": -1000000,
      "maximum": 1000000
    },
    "y": {
      "type": "integer",
      "minimum": -1000000,
      "maximum": 1000000
    }
  },
  "required": [
    "x",
    "y"
  ],
  "additionalProperties": false
}
```

## `ui.inspect`

Inspect one exact live semantic UI reference without traversing descendants.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `ui.invoke`

Invoke an advertised accessibility Action on an exact live reference.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "action": {
      "type": "string",
      "maxLength": 80
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `ui.set_text`

Set editable text through the platform semantic accessibility interface, not keyboard emulation.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "text": {
      "type": "string",
      "maxLength": 65536
    }
  },
  "required": [
    "ref",
    "text"
  ],
  "additionalProperties": false
}
```

## `ui.read_text`

Read non-password accessible text with explicit permission.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "max_chars": {
      "type": "integer",
      "minimum": 1,
      "maximum": 65536
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `ui.set_value`

Set an accessible numeric value within the host-reported range.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "value": {
      "type": "number",
      "minimum": -1000000000.0,
      "maximum": 1000000000.0
    }
  },
  "required": [
    "ref",
    "value"
  ],
  "additionalProperties": false
}
```

## `ui.get_value`

Read the accessible numeric value and range.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `ui.toggle`

Invoke an explicitly advertised toggle action.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `ui.select`

Select a child through the platform semantic selection interface.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "index": {
      "type": "integer",
      "minimum": 0,
      "maximum": 2000
    }
  },
  "required": [
    "ref",
    "index"
  ],
  "additionalProperties": false
}
```

## `ui.expand`

Invoke an explicitly advertised expand action.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `portal.start`

Request a RemoteDesktop session with native consent; persistence and portal clipboard access are explicit opt-ins.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "keyboard": {
      "type": "boolean"
    },
    "pointer": {
      "type": "boolean"
    },
    "persist_mode": {
      "type": "integer",
      "minimum": 0,
      "maximum": 2,
      "description": "0 ephemeral, 1 process lifetime, 2 persist until desktop permission is revoked"
    },
    "clipboard": {
      "type": "boolean",
      "description": "Request Clipboard portal integration for this RemoteDesktop session"
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `portal.stop`

Revoke and close this broker RemoteDesktop session.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `portal.status`

Inspect portal consent/session state, interface versions and restore-token availability without exposing token material.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `portal.restore.clear`

Forget process-local and durable RemoteDesktop restore tokens without claiming to revoke the desktop portal permission itself.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `input.key`

Send one key, optionally with held modifiers (a shortcut such as Ctrl+S), through an explicitly enabled input backend with a focus precondition. Keys are X11 keysyms. Modifiers are supported on Windows; other backends refuse them rather than drop them. Shortcuts that act on the desktop shell instead of the focused window (Alt+Tab, Alt+F4, Ctrl+Esc, Windows-key chords) are refused.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "keysym": {
      "type": "integer",
      "minimum": 0,
      "maximum": 4294967295
    },
    "modifiers": {
      "type": "array",
      "maxItems": 4,
      "uniqueItems": true,
      "items": {
        "type": "string",
        "enum": [
          "ctrl",
          "shift",
          "alt",
          "meta"
        ]
      }
    },
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "keysym",
    "ref"
  ],
  "additionalProperties": false
}
```

## `input.type`

Type Unicode through an explicitly enabled focused input backend; semantic set_text is preferred.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "text": {
      "type": "string",
      "maxLength": 4096
    },
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "text",
    "ref"
  ],
  "additionalProperties": false
}
```

## `pointer.move`

Move pointer relative to its current location (logical delta), guarded by expected focus.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "dx": {
      "type": "number",
      "minimum": -10000,
      "maximum": 10000
    },
    "dy": {
      "type": "number",
      "minimum": -10000,
      "maximum": 10000
    },
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "dx",
    "dy",
    "ref"
  ],
  "additionalProperties": false
}
```

## `pointer.click`

Click the current pointer position; requires an explicit live window reference. On Windows the pointer must still be where an earlier pointer.move, pointer.click_at or pointer.drag of the same session left it.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "button": {
      "type": "string",
      "enum": [
        "left",
        "middle",
        "right"
      ]
    },
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "button",
    "ref"
  ],
  "additionalProperties": false
}
```

## `pointer.click_at`

Last-resort pixel route: click or double-click at a point inside a referenced window. Prefer ui.* or driver commands. With capture, x and y are pixels of that screen.capture_window image; without it, whole window frame pixels. Refuses points outside the window, off screen or covered by another window. With restore_cursor the person's cursor goes back where it was afterwards, unless they moved it meanwhile; cursor_restored says whether it did.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^win:[0-9a-f]{32}$"
    },
    "x": {
      "type": "number",
      "minimum": 0,
      "maximum": 16384
    },
    "y": {
      "type": "number",
      "minimum": 0,
      "maximum": 16384
    },
    "button": {
      "type": "string",
      "enum": [
        "left",
        "middle",
        "right"
      ]
    },
    "count": {
      "type": "integer",
      "minimum": 1,
      "maximum": 2
    },
    "capture": {
      "type": "string",
      "maxLength": 40,
      "pattern": "^cap:[0-9a-f]{32}$"
    },
    "restore_cursor": {
      "type": "boolean"
    }
  },
  "required": [
    "ref",
    "x",
    "y"
  ],
  "additionalProperties": false
}
```

## `pointer.drag`

Last-resort pixel route: press at one point inside a referenced window, move to another point inside the same window and release. Points follow pointer.click_at rules.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^win:[0-9a-f]{32}$"
    },
    "from": {
      "type": "object",
      "properties": {
        "x": {
          "type": "number",
          "minimum": 0,
          "maximum": 16384
        },
        "y": {
          "type": "number",
          "minimum": 0,
          "maximum": 16384
        }
      },
      "required": [
        "x",
        "y"
      ],
      "additionalProperties": false
    },
    "to": {
      "type": "object",
      "properties": {
        "x": {
          "type": "number",
          "minimum": 0,
          "maximum": 16384
        },
        "y": {
          "type": "number",
          "minimum": 0,
          "maximum": 16384
        }
      },
      "required": [
        "x",
        "y"
      ],
      "additionalProperties": false
    },
    "button": {
      "type": "string",
      "enum": [
        "left",
        "middle",
        "right"
      ]
    },
    "steps": {
      "type": "integer",
      "minimum": 1,
      "maximum": 120
    },
    "capture": {
      "type": "string",
      "maxLength": 40,
      "pattern": "^cap:[0-9a-f]{32}$"
    },
    "restore_cursor": {
      "type": "boolean"
    }
  },
  "required": [
    "ref",
    "from",
    "to"
  ],
  "additionalProperties": false
}
```

## `pointer.scroll`

Scroll through the approved pointer backend; no raw coordinate fallback.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "dx": {
      "type": "number",
      "minimum": -1000,
      "maximum": 1000
    },
    "dy": {
      "type": "number",
      "minimum": -1000,
      "maximum": 1000
    },
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "dx",
    "dy",
    "ref"
  ],
  "additionalProperties": false
}
```

## `screen.capture`

Request an interactive screenshot and copy it to a private expiring artifact.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `screen.capture_window`

Capture one frame of a window already resolved by window.list, without a picker, as a private expiring PNG that MCP clients also receive as an image. Use for verification and evidence, or as a last resort when no semantic route exists. Returns a capture id that pointer.click_at and pointer.drag accept.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^win:[0-9a-f]{32}$"
    },
    "max_edge": {
      "type": "integer",
      "minimum": 256,
      "maximum": 4096
    },
    "include_image": {
      "type": "boolean"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `screen.read_elements`

Recognize text in a screen capture with the operating system's OCR (Tesseract pinned by the owner on Linux) and return it as named elements with boxes, centers and confidence. On Windows a window ref is captured without the picker, with the same approval as screen.capture_window; otherwise the user selects the capture. Inferred from pixels: prefer ui.* elements when they exist.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$",
      "description": "Window to capture without the system picker, where the backend supports it"
    },
    "capture": {
      "type": "string",
      "maxLength": 4096,
      "description": "A capture id or artifact path returned earlier by this backend's screen capture"
    },
    "query": {
      "type": "string",
      "maxLength": 256,
      "description": "Return only elements whose text matches"
    },
    "match": {
      "type": "string",
      "enum": [
        "contains",
        "exact"
      ]
    },
    "min_confidence": {
      "type": "number",
      "minimum": 0,
      "maximum": 1
    },
    "max_elements": {
      "type": "integer",
      "minimum": 1,
      "maximum": 1000
    },
    "include_words": {
      "type": "boolean"
    },
    "detect_boxes": {
      "type": "boolean"
    },
    "languages": {
      "type": "array",
      "items": {
        "type": "string",
        "maxLength": 35,
        "pattern": "^[A-Za-z0-9]{1,8}(-[A-Za-z0-9]{1,8})*$"
      },
      "maxItems": 4
    },
    "keep_image": {
      "type": "boolean"
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `screen.stream_info`

Describe ScreenCast support and the owner session's active PipeWire streams.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `screen.stream.start`

Request a user-consented ScreenCast session for bounded PipeWire frame capture.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "source": {
      "type": "string",
      "enum": [
        "any",
        "monitor",
        "window"
      ]
    },
    "multiple": {
      "type": "boolean"
    },
    "cursor": {
      "type": "string",
      "enum": [
        "hidden",
        "embedded"
      ]
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `screen.stream.capture`

Capture one bounded frame from an active owner ScreenCast stream into a private PNG artifact.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "stream": {
      "type": "integer",
      "minimum": 0,
      "maximum": 15
    },
    "timeout_ms": {
      "type": "integer",
      "minimum": 100,
      "maximum": 30000
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `screen.stream.stop`

Revoke and close this broker session's active ScreenCast grant.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `clipboard.read`

Read clipboard text only when explicitly granted; never audit its contents.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "max_bytes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 1048576
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `clipboard.write`

Set clipboard text using an explicit backend, without shell interpolation.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "text": {
      "type": "string",
      "maxLength": 65536
    }
  },
  "required": [
    "text"
  ],
  "additionalProperties": false
}
```

## `process.list`

List current-user process metadata without command lines or environment variables.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `process.signal`

Signal only a process launched and retained by this broker.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "signal": {
      "type": "string",
      "enum": [
        "term",
        "int"
      ]
    }
  },
  "required": [
    "ref",
    "signal"
  ],
  "additionalProperties": false
}
```

## `filesystem.read`

Descriptor-relative, no-symlink read under an explicitly configured root.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "path": {
      "type": "string",
      "maxLength": 4096
    },
    "max_bytes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 1048576
    }
  },
  "required": [
    "root",
    "path"
  ],
  "additionalProperties": false
}
```

## `filesystem.write`

Descriptor-relative, no-symlink write under an explicitly configured root. Replacing a file this session did not write asks the owner.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "path": {
      "type": "string",
      "maxLength": 4096
    },
    "text": {
      "type": "string",
      "maxLength": 1048576
    }
  },
  "required": [
    "root",
    "path",
    "text"
  ],
  "additionalProperties": false
}
```

## `artifact.handoff`

Copy a bounded binary artifact between explicitly granted roots. Explicit overwrite:false requires atomic no-replace support; otherwise replacing a file this session did not write asks the owner.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "source_root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "source_path": {
      "type": "string",
      "maxLength": 4096
    },
    "destination_root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "destination_path": {
      "type": "string",
      "maxLength": 4096
    },
    "max_bytes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 67108864
    },
    "expected_sha256": {
      "type": "string",
      "pattern": "^[0-9a-fA-F]{64}$"
    },
    "semantic_type": {
      "type": "string",
      "maxLength": 96,
      "pattern": "^[a-z0-9][a-z0-9.+-]*/[a-z0-9][a-z0-9.+-]*$"
    },
    "media_type": {
      "type": "string",
      "maxLength": 128,
      "pattern": "^[A-Za-z0-9][A-Za-z0-9.+-]*/[A-Za-z0-9][A-Za-z0-9.+-]*$"
    },
    "overwrite": {
      "type": "boolean",
      "default": true,
      "description": "False requires atomic no-replace publication. Unsupported backends refuse without fallback."
    }
  },
  "required": [
    "source_root",
    "source_path",
    "destination_root",
    "destination_path"
  ],
  "additionalProperties": false
}
```

## `notifications.send`

Send a desktop notification through the Notifications D-Bus interface.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "summary": {
      "type": "string",
      "maxLength": 256
    },
    "body": {
      "type": "string",
      "maxLength": 4096
    }
  },
  "required": [
    "summary"
  ],
  "additionalProperties": false
}
```

## `network.status`

Read NetworkManager connectivity and state; no privileged reconfiguration.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `systemd.user.status`

Inspect a named user service through systemd D-Bus.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "unit": {
      "type": "string",
      "maxLength": 255,
      "pattern": "^[a-zA-Z0-9_.@:-]+\\.service$"
    }
  },
  "required": [
    "unit"
  ],
  "additionalProperties": false
}
```

## `blender.status`

Connection and host version.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `blender.scene.inspect`

Inspect scene objects, collections, materials and render settings.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `blender.object.list`

List native objects without scraping the GUI.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `blender.object.get`

Read one object by exact name.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 128
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `blender.object.create`

Create an allowlisted primitive.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 128
    },
    "primitive": {
      "type": "string",
      "enum": [
        "cube",
        "uv_sphere",
        "cylinder",
        "plane",
        "empty"
      ]
    },
    "location": {
      "type": "array",
      "items": {
        "type": "number",
        "minimum": -1000000.0,
        "maximum": 1000000.0
      },
      "maxItems": 3,
      "minItems": 3
    }
  },
  "required": [
    "name",
    "primitive"
  ],
  "additionalProperties": false
}
```

## `blender.object.delete`

Delete an exact named object.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 128
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `blender.object.transform`

Set absolute object transforms.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 128
    },
    "location": {
      "type": "array",
      "items": {
        "type": "number",
        "minimum": -1000000.0,
        "maximum": 1000000.0
      },
      "maxItems": 3,
      "minItems": 3
    },
    "rotation": {
      "type": "array",
      "items": {
        "type": "number",
        "minimum": -1000000.0,
        "maximum": 1000000.0
      },
      "maxItems": 3,
      "minItems": 3
    },
    "scale": {
      "type": "array",
      "items": {
        "type": "number",
        "minimum": -1000000.0,
        "maximum": 1000000.0
      },
      "maxItems": 3,
      "minItems": 3
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `blender.collection.list`

List collections.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `blender.collection.create`

Create a collection; conflicting names fail.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 128
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `blender.collection.link`

Link an object into an existing collection.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "object": {
      "type": "string",
      "maxLength": 128
    },
    "collection": {
      "type": "string",
      "maxLength": 128
    }
  },
  "required": [
    "object",
    "collection"
  ],
  "additionalProperties": false
}
```

## `blender.material.list`

List materials.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `blender.material.create`

Create a Principled material with typed color/roughness.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 128
    },
    "color": {
      "type": "array",
      "items": {
        "type": "number",
        "minimum": 0,
        "maximum": 1
      },
      "maxItems": 4,
      "minItems": 4
    },
    "roughness": {
      "type": "number",
      "minimum": 0,
      "maximum": 1
    },
    "metallic": {
      "type": "number",
      "minimum": 0,
      "maximum": 1
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `blender.material.assign`

Assign one existing material to an exact object.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "object": {
      "type": "string",
      "maxLength": 128
    },
    "material": {
      "type": "string",
      "maxLength": 128
    }
  },
  "required": [
    "object",
    "material"
  ],
  "additionalProperties": false
}
```

## `blender.render.settings`

Set bounded resolution, samples and finite process-local Cycles compute devices.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "width": {
      "type": "integer",
      "minimum": 16,
      "maximum": 8192
    },
    "height": {
      "type": "integer",
      "minimum": 16,
      "maximum": 8192
    },
    "samples": {
      "type": "integer",
      "minimum": 1,
      "maximum": 4096
    },
    "engine": {
      "type": "string",
      "enum": [
        "CYCLES",
        "BLENDER_EEVEE",
        "BLENDER_EEVEE_NEXT"
      ]
    },
    "device": {
      "type": "string",
      "enum": [
        "CPU",
        "GPU",
        "BOTH",
        "AUTO"
      ]
    },
    "backend": {
      "type": "string",
      "enum": [
        "AUTO",
        "CUDA",
        "OPTIX"
      ]
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `blender.render`

Render to a path below the owner-configured Blender workspace.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "path": {
      "type": "string",
      "maxLength": 4096
    }
  },
  "required": [
    "path"
  ],
  "additionalProperties": false
}
```

## `blender.export.glb`

Export a named collection as a new self-contained GLB in the configured workspace; never overwrite an existing file.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "collection": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "path": {
      "type": "string",
      "minLength": 5,
      "maxLength": 4096
    },
    "animations": {
      "type": "boolean"
    }
  },
  "required": [
    "collection",
    "path"
  ],
  "additionalProperties": false
}
```

## `blender.file.save`

Save the current scene under the owner-configured workspace. Refuses with Conflict, writing nothing, when the file on disk is not the one this session last opened or saved. To update the file the scene came from, use file.save_current instead: it cannot replace anyone else's work, and in the driver's own Blender a permission for the task covers it.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "path": {
      "type": "string",
      "maxLength": 4096
    },
    "replace": {
      "type": "boolean",
      "default": false,
      "description": "Replace the file even if it changed on disk or is not the one open in this session. Work saved there by someone else is lost."
    }
  },
  "required": [
    "path"
  ],
  "additionalProperties": false
}
```

## `blender.file.open`

Open an existing .blend with automatic Python execution disabled.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "path": {
      "type": "string",
      "maxLength": 4096
    }
  },
  "required": [
    "path"
  ],
  "additionalProperties": false
}
```

## `blender.file.save_new`

Save a copy of the current scene as a new .blend in the workspace; never replaces an existing file.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "path": {
      "type": "string",
      "maxLength": 4096
    }
  },
  "required": [
    "path"
  ],
  "additionalProperties": false
}
```

## `blender.file.save_current`

Save the scene to the file it was opened from or last saved to. Refused when somebody else changed that file since, or when the scene did not come from it; never replaces their work. The version from before this session's saves stays in .blend1.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "path": {
      "type": "string",
      "maxLength": 4096
    }
  },
  "required": [
    "path"
  ],
  "additionalProperties": false
}
```

## `blender.file.inspect`

List the objects and materials stored in a workspace .blend without opening it.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "path": {
      "type": "string",
      "maxLength": 4096
    }
  },
  "required": [
    "path"
  ],
  "additionalProperties": false
}
```

## `browser.status`

Inspect the project-owned Chromium instance.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `browser.launch`

Launch an isolated Chromium profile; no attachment to normal profiles.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "headless": {
      "type": "boolean"
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `browser.tab.list`

List targets in the isolated browser.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `browser.tab.open`

Create an isolated browser tab.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "url": {
      "type": "string",
      "maxLength": 8192
    }
  },
  "required": [
    "url"
  ],
  "additionalProperties": false
}
```

## `browser.tab.close`

Close one exact browser tab.

Idempotency: `destructive`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.tab.focus`

Activate a browser tab.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.navigate`

Navigate a tab to an http(s) URL; file URLs are denied.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "url": {
      "type": "string",
      "maxLength": 8192
    }
  },
  "required": [
    "ref",
    "url"
  ],
  "additionalProperties": false
}
```

## `browser.dom.snapshot`

Get a bounded DOM tree without evaluating arbitrary JavaScript.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "depth": {
      "type": "integer",
      "minimum": 0,
      "maximum": 8
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.dom.query`

Query DOM nodes using a CSS selector; return candidates, not an implicit click.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "selector": {
      "type": "string",
      "maxLength": 1024
    }
  },
  "required": [
    "ref",
    "selector"
  ],
  "additionalProperties": false
}
```

## `browser.dom.click`

Click one exact DOM reference after document-generation validation.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.dom.fill`

Replace a text field using DOM focus and typed CDP input.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    },
    "text": {
      "type": "string",
      "maxLength": 65536
    }
  },
  "required": [
    "ref",
    "text"
  ],
  "additionalProperties": false
}
```

## `browser.screenshot`

Capture an isolated tab into a private artifact.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.downloads.status`

Inspect tracked download events for the isolated browser.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `browser.diagnostics`

Return bounded event counts, not network headers or console payloads.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `plugin.install`

Install a digest-pinned manifest into this broker session after external approval

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "manifest": {
      "type": "object",
      "maxProperties": 20
    }
  },
  "required": [
    "manifest"
  ],
  "additionalProperties": false
}
```

## `plugin.remove`

Remove a plugin and its registered commands from this broker

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 40
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `plugin.doctor`

Validate a plugin manifest, digest and sandbox prerequisites

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "maxLength": 40
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `capabilities.search`

Search the bounded capability catalog by exact ID, words, quoted phrases, provider, app, risk, category, tags, object types and current operation availability. Results include provenance, not blanket permission.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "query": {
      "type": "string",
      "maxLength": 256
    },
    "provider": {
      "type": [
        "string",
        "null"
      ],
      "maxLength": 256
    },
    "app": {
      "type": [
        "string",
        "null"
      ],
      "maxLength": 256
    },
    "category": {
      "type": [
        "string",
        "null"
      ],
      "maxLength": 256
    },
    "risk": {
      "enum": [
        "code_execution",
        "destructive",
        "mutating",
        "mutating_reversible",
        "privilege_sensitive",
        "read_only",
        "secret_access",
        null
      ]
    },
    "available": {
      "type": [
        "boolean",
        "null"
      ]
    },
    "tags": {
      "type": "array",
      "maxItems": 16,
      "items": {
        "type": "string",
        "maxLength": 128
      }
    },
    "object_types": {
      "type": "array",
      "maxItems": 16,
      "items": {
        "type": "string",
        "maxLength": 128
      }
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 100
    },
    "offset": {
      "type": "integer",
      "minimum": 0,
      "maximum": 8192
    },
    "revision": {
      "type": [
        "integer",
        "null"
      ],
      "minimum": 0
    },
    "source": {
      "enum": [
        "builtin",
        "plugin",
        "driver",
        "external_mcp",
        "recipe",
        null
      ]
    }
  }
}
```

## `capabilities.describe`

Describe one capability with full input/output schema, source digest, provenance and operation-specific routes. Availability never grants authorization.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "required": [
    "name"
  ],
  "properties": {
    "name": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    }
  }
}
```

## `route.plan`

Plan, without executing, which route an action would take: native operation (1), application API or MCP (2), accessibility element (3) or pixel input (4). Name an intent and Semwright proposes the equivalent routes it knows at every level, or pass candidate commands whose equivalence the caller asserts, or both. Selects the lowest available, non-denied level, explains every rejection and says what an unplannable route still needs. Never falls back automatically; execution re-checks policy.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "anyOf": [
    {
      "required": [
        "candidates"
      ]
    },
    {
      "required": [
        "intent"
      ]
    }
  ],
  "properties": {
    "intent": {
      "enum": [
        "text.set",
        "text.read",
        "element.activate",
        "value.set",
        "toggle.set",
        "option.select",
        "object.transform",
        "app.open"
      ]
    },
    "target": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "app": {
          "type": "string",
          "minLength": 1,
          "maxLength": 128
        },
        "ref": {
          "type": "string",
          "maxLength": 80,
          "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
        },
        "tab": {
          "type": "string",
          "maxLength": 80,
          "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
        },
        "node_id": {
          "type": "string",
          "minLength": 1,
          "maxLength": 256
        },
        "object": {
          "type": "string",
          "minLength": 1,
          "maxLength": 128
        },
        "role": {
          "type": "string",
          "minLength": 1,
          "maxLength": 80
        },
        "name": {
          "type": "string",
          "minLength": 1,
          "maxLength": 512
        }
      }
    },
    "value": {},
    "candidates": {
      "type": "array",
      "minItems": 1,
      "maxItems": 8,
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": [
          "command"
        ],
        "properties": {
          "command": {
            "type": "string",
            "minLength": 1,
            "maxLength": 128
          },
          "args": {
            "type": "object"
          }
        }
      }
    }
  }
}
```

## `permissions.check`

Check, without executing or approving anything, what a task would need under the global and project permission policies. Sorts its steps into needed (required and would ask), optional (an alternative that would ask), forbidden (refused; no approval lets it through), unknown (only decidable when it runs) and allowed, says which steps need a real unlocked desktop, and shows the exact rule the owner could remember for each step that asks. Pass the task's steps, or route.plan arguments. Never widens a policy; execution re-checks.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "anyOf": [
    {
      "required": [
        "steps"
      ]
    },
    {
      "required": [
        "plan"
      ]
    }
  ],
  "properties": {
    "steps": {
      "type": "array",
      "minItems": 1,
      "maxItems": 64,
      "items": {
        "type": "object",
        "additionalProperties": false,
        "required": [
          "command"
        ],
        "properties": {
          "command": {
            "type": "string",
            "minLength": 1,
            "maxLength": 128
          },
          "args": {
            "type": "object"
          },
          "optional": {
            "type": "boolean"
          }
        }
      }
    },
    "plan": {
      "type": "object",
      "description": "Arguments of route.plan. The selected route is required; every other plannable candidate is an optional alternative."
    }
  }
}
```

## `permissions.explain`

Explain, without executing it, why one command with these arguments would be allowed, asked about or refused: the global decision, the project policy row, rule, task limit or 'never' that decided, the smallest owner change that would resolve it, and whether it needs a real unlocked desktop. Only the owner can apply that change, in a Semwright window.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "required": [
    "command"
  ],
  "properties": {
    "command": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    },
    "args": {
      "type": "object"
    }
  }
}
```

## `permissions.list`

List the permission policy of the current project: application and effect rows, 'never' rules, and every remembered rule with its exact scope, state, last use, number of uses and whether it has gone unused long enough to review.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `permissions.part.use`

Keep this session to its part of an application's document for the rest of the session. A part is one or more places: collections of the open Blender file (Attic), cells of a spreadsheet (budget.ods#A1:B8) or a node of a Godot scene with everything below it (res://main.tscn#Shelf). A change that stays inside them runs as before; a change that reaches anything else asks the owner first, whatever the policy or an earlier permission would allow. In Blender, what this session made itself counts as inside. It never allows anything, and calling it again can only drop places.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "required": [
    "app",
    "inside"
  ],
  "properties": {
    "app": {
      "type": "string",
      "enum": [
        "blender",
        "godot",
        "libreoffice"
      ]
    },
    "inside": {
      "type": "array",
      "minItems": 1,
      "maxItems": 64,
      "uniqueItems": true,
      "items": {
        "type": "string",
        "minLength": 1,
        "maxLength": 512
      }
    }
  }
}
```

## `permissions.project.use`

Work in a project under its owner-confirmed permission policy for the rest of this session. Binding only relaxes operations the broker itself places inside the project; a task limit can only narrow, and binding again cannot widen it. When the project has no policy yet and root is given, Semwright asks the owner the first-run question in its own window; otherwise it says the project needs setup by the owner.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "required": [
    "project"
  ],
  "properties": {
    "project": {
      "type": "string",
      "minLength": 1,
      "maxLength": 64,
      "pattern": "^[A-Za-z0-9_-]+$"
    },
    "name": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "root": {
      "type": "string",
      "minLength": 1,
      "maxLength": 4096
    },
    "task_limit": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "apps": {
          "type": "array",
          "maxItems": 256,
          "items": {
            "type": "string",
            "minLength": 1,
            "maxLength": 256
          }
        },
        "folders": {
          "type": "array",
          "maxItems": 256,
          "items": {
            "type": "string",
            "minLength": 1,
            "maxLength": 4096
          }
        },
        "read_only": {
          "type": "boolean"
        }
      }
    }
  }
}
```

## `permissions.revoke`

Remove (revoke) or stop (suspend) remembered rules of the current project, and end every session permission issued under them. Only ever narrows: nothing here can add, resume or widen a rule; that is the owner's decision in a Semwright window.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "required": [
    "rules"
  ],
  "properties": {
    "rules": {
      "type": "array",
      "minItems": 1,
      "maxItems": 64,
      "items": {
        "type": "string",
        "minLength": 1,
        "maxLength": 64,
        "pattern": "^[A-Za-z0-9_-]+$"
      }
    },
    "action": {
      "enum": [
        "revoke",
        "suspend"
      ]
    }
  }
}
```

## `run.start`

Ask the owner to start an unattended run: for up to max_minutes (at most 12 hours), operations that would ask a person are set aside as pending instead of waiting, and every change counts against max_operations and max_consecutive_failures. A run never adds authority: what needed approval still does not run until the owner approves it in Semwright. Only the owner can start a run, in Semwright's own approval surface; a client can only decline. All limits are required.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "max_minutes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 720
    },
    "max_operations": {
      "type": "integer",
      "minimum": 1,
      "maximum": 100000
    },
    "max_consecutive_failures": {
      "type": "integer",
      "minimum": 1,
      "maximum": 100
    }
  },
  "required": [
    "max_minutes",
    "max_operations",
    "max_consecutive_failures"
  ],
  "additionalProperties": false
}
```

## `run.status`

Return the unattended run's state, limits, counters and remaining time, without its pending items.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `run.report`

Return the unattended run's full report: what was done, what is pending for the owner and why, what failed, and what stays outside Semwright. Also refreshes the report files in the broker's state directory. Never an approval.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `run.stop`

End the active unattended run. Needs no approval because it only removes what the run allowed; changes are then refused until the owner closes the run.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `run.close`

Ask the owner to close an unattended run after reviewing its report. Afterwards operations ask a person again as usual. The report stays on disk.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `jobs.start`

Start a bounded session-scoped job; the nested command is independently authorized and audited.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "required": [
    "request"
  ],
  "properties": {
    "request": {
      "type": "object",
      "required": [
        "command"
      ],
      "properties": {
        "command": {
          "type": "string",
          "minLength": 1,
          "maxLength": 128
        },
        "args": {
          "type": "object",
          "maxProperties": 128
        },
        "dry_run": {
          "type": "boolean"
        },
        "backend": {
          "type": [
            "string",
            "null"
          ],
          "maxLength": 128
        }
      },
      "additionalProperties": false
    }
  },
  "additionalProperties": false
}
```

## `jobs.list`

List retained jobs owned by this broker session, newest first, including bounded progress and artifact metadata.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {},
  "additionalProperties": false
}
```

## `jobs.get`

Read one job owned by this broker session without exposing jobs from other sessions.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "required": [
    "job_id"
  ],
  "properties": {
    "job_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{32}$"
    }
  },
  "additionalProperties": false
}
```

## `jobs.cancel`

Request cancellation of one job owned by this broker session; repeated cancellation is idempotent.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "required": [
    "job_id"
  ],
  "properties": {
    "job_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{32}$"
    }
  },
  "additionalProperties": false
}
```

## `workflow.candidate.delete`

Delete one compiled workflow candidate after any promotion is demoted.

Idempotency: `destructive`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "candidate_id": {
      "type": "string",
      "minLength": 7,
      "maxLength": 96
    }
  },
  "required": [
    "candidate_id"
  ],
  "additionalProperties": false
}
```

## `workflow.candidates.list`

List compiled workflow candidates and their verification, replay and drift status.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `workflow.candidate.get`

Inspect a compiled workflow candidate.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "candidate_id": {
      "type": "string",
      "minLength": 10,
      "maxLength": 96
    }
  },
  "required": [
    "candidate_id"
  ],
  "additionalProperties": false
}
```

## `workflow.compile`

Compile 1..8 explicit compatible traces into a deterministic Recipe v1 candidate.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "trace_ids": {
      "type": "array",
      "items": {
        "type": "string",
        "minLength": 7,
        "maxLength": 80
      },
      "minItems": 1,
      "maxItems": 8,
      "uniqueItems": true
    },
    "name": {
      "type": "string",
      "minLength": 1,
      "maxLength": 80
    },
    "description": {
      "type": "string",
      "maxLength": 4096
    },
    "parameters": {
      "type": "array",
      "maxItems": 64,
      "items": {
        "type": "object",
        "properties": {
          "name": {
            "type": "string",
            "minLength": 1,
            "maxLength": 80
          },
          "step": {
            "type": "integer",
            "minimum": 0,
            "maximum": 63
          },
          "pointer": {
            "type": "string",
            "maxLength": 512
          },
          "secret": {
            "type": "boolean"
          }
        },
        "required": [
          "name",
          "step",
          "pointer"
        ],
        "additionalProperties": false
      }
    }
  },
  "required": [
    "trace_ids",
    "name"
  ],
  "additionalProperties": false
}
```

## `workflow.demote`

Remove a promoted learned workflow from the live capability catalog.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "slug": {
      "type": "string",
      "pattern": "^[a-z][a-z0-9-]{0,38}[a-z0-9]$",
      "maxLength": 40
    }
  },
  "required": [
    "slug"
  ],
  "additionalProperties": false
}
```

## `workflow.promote`

Promote a statically verified and successfully replayed candidate into a searchable recipe capability.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "candidate_id": {
      "type": "string",
      "minLength": 10,
      "maxLength": 96
    },
    "slug": {
      "type": "string",
      "pattern": "^[a-z][a-z0-9-]{0,38}[a-z0-9]$",
      "maxLength": 40
    }
  },
  "required": [
    "candidate_id",
    "slug"
  ],
  "additionalProperties": false
}
```

## `workflow.promotions.list`

List promoted learned workflow capabilities and drift status.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `workflow.record.start`

Start explicit local workflow recording for this session; value capture is opt-in.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": "string",
      "minLength": 1,
      "maxLength": 80
    },
    "intent": {
      "type": "string",
      "maxLength": 4096
    },
    "capture_values": {
      "type": "boolean",
      "default": false
    }
  },
  "required": [
    "name"
  ],
  "additionalProperties": false
}
```

## `workflow.record.stop`

Stop explicit workflow recording and persist the bounded trace.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "successful": {
      "type": "boolean",
      "default": true
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `workflow.replay`

Replay a verified workflow candidate through the broker; every step is re-authorized.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "candidate_id": {
      "type": "string",
      "minLength": 10,
      "maxLength": 96
    },
    "inputs": {
      "type": "object",
      "maxProperties": 64,
      "additionalProperties": true
    }
  },
  "required": [
    "candidate_id"
  ],
  "additionalProperties": false
}
```

## `workflow.trace.delete`

Delete one local recorded workflow trace when no candidate references it.

Idempotency: `destructive`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "trace_id": {
      "type": "string",
      "minLength": 7,
      "maxLength": 96
    }
  },
  "required": [
    "trace_id"
  ],
  "additionalProperties": false
}
```

## `workflow.trace.get`

Inspect one recorded workflow trace.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "trace_id": {
      "type": "string",
      "minLength": 7,
      "maxLength": 80
    }
  },
  "required": [
    "trace_id"
  ],
  "additionalProperties": false
}
```

## `workflow.traces.list`

List locally recorded workflow traces without replaying them.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {},
  "required": [],
  "additionalProperties": false
}
```

## `workflow.verify`

Statically verify a workflow candidate against current capability schemas and descriptor digests.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "candidate_id": {
      "type": "string",
      "minLength": 10,
      "maxLength": 96
    }
  },
  "required": [
    "candidate_id"
  ],
  "additionalProperties": false
}
```

## `workflow.patterns.list`

List repeated workflow patterns derived deterministically from explicit recorded traces.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "min_occurrences": {
      "type": "integer",
      "minimum": 2,
      "maximum": 32
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `workflow.pattern.get`

Inspect one repeated workflow pattern without exposing recorded values.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "pattern_id": {
      "type": "string",
      "pattern": "^pattern-[0-9a-f]{24}$",
      "maxLength": 40
    }
  },
  "required": [
    "pattern_id"
  ],
  "additionalProperties": false
}
```

## `workflow.suggestions.list`

List repeated workflow suggestions; dismissed suggestions stay hidden unless requested.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "min_occurrences": {
      "type": "integer",
      "minimum": 3,
      "maximum": 32
    },
    "include_dismissed": {
      "type": "boolean"
    }
  },
  "required": [],
  "additionalProperties": false
}
```

## `workflow.suggestion.get`

Inspect one workflow suggestion and its bounded structural evidence.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "suggestion_id": {
      "type": "string",
      "pattern": "^suggestion-[0-9a-f]{24}$",
      "maxLength": 40
    }
  },
  "required": [
    "suggestion_id"
  ],
  "additionalProperties": false
}
```

## `workflow.suggestion.dismiss`

Dismiss a workflow suggestion; temporary dismissals resurface after new matching evidence.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "suggestion_id": {
      "type": "string",
      "pattern": "^suggestion-[0-9a-f]{24}$",
      "maxLength": 40
    },
    "permanent": {
      "type": "boolean"
    }
  },
  "required": [
    "suggestion_id"
  ],
  "additionalProperties": false
}
```

## `workflow.suggestion.restore`

Restore a previously dismissed workflow suggestion.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "suggestion_id": {
      "type": "string",
      "pattern": "^suggestion-[0-9a-f]{24}$",
      "maxLength": 40
    }
  },
  "required": [
    "suggestion_id"
  ],
  "additionalProperties": false
}
```

## `workflow.suggestion.compile`

Compile a repeated workflow suggestion using the existing Recipe v1 compiler.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "name": {
      "type": [
        "string",
        "null"
      ],
      "minLength": 1,
      "maxLength": 80
    },
    "description": {
      "type": "string",
      "maxLength": 4096
    },
    "parameters": {
      "type": "array",
      "maxItems": 64,
      "items": {
        "type": "object",
        "properties": {
          "name": {
            "type": "string",
            "minLength": 1,
            "maxLength": 80
          },
          "step": {
            "type": "integer",
            "minimum": 0,
            "maximum": 63
          },
          "pointer": {
            "type": "string",
            "maxLength": 512
          },
          "secret": {
            "type": "boolean"
          }
        },
        "required": [
          "name",
          "step",
          "pointer"
        ],
        "additionalProperties": false
      }
    },
    "suggestion_id": {
      "type": "string",
      "pattern": "^suggestion-[0-9a-f]{24}$",
      "maxLength": 40
    }
  },
  "required": [
    "suggestion_id"
  ],
  "additionalProperties": false
}
```

## `workflow.proposal.accept`

Explicitly accept the exact current proposal and persist its already statically verified Recipe v1 candidate; live replay is still required before promotion.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "proposal_id": {
      "type": "string",
      "pattern": "^proposal-[0-9a-f]{24}$",
      "maxLength": 40
    }
  },
  "required": [
    "proposal_id"
  ],
  "additionalProperties": false
}
```

## `workflow.proposal.dismiss`

Dismiss an automatically compiled proposal by reusing the underlying suggestion dismissal lifecycle.

Idempotency: `idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "proposal_id": {
      "type": "string",
      "pattern": "^proposal-[0-9a-f]{24}$",
      "maxLength": 40
    },
    "permanent": {
      "type": "boolean"
    }
  },
  "required": [
    "proposal_id"
  ],
  "additionalProperties": false
}
```

## `workflow.proposal.get`

Inspect one current automatically compiled workflow proposal; raw captured values and recipe constants are not exposed.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "proposal_id": {
      "type": "string",
      "pattern": "^proposal-[0-9a-f]{24}$",
      "maxLength": 40
    }
  },
  "required": [
    "proposal_id"
  ],
  "additionalProperties": false
}
```

## `workflow.proposal.plan`

Run a proposal through Recipe v1 dry-run planning without persisting or executing the candidate.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "proposal_id": {
      "type": "string",
      "pattern": "^proposal-[0-9a-f]{24}$",
      "maxLength": 40
    },
    "inputs": {
      "type": "object",
      "maxProperties": 64,
      "additionalProperties": true
    }
  },
  "required": [
    "proposal_id"
  ],
  "additionalProperties": false
}
```

## `workflow.proposals.list`

Derive sanitized, automatically compiled workflow proposals from strong repeated evidence without persisting candidate recipes.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "min_occurrences": {
      "type": "integer",
      "minimum": 3,
      "maximum": 32
    },
    "include_dismissed": {
      "type": "boolean"
    }
  },
  "additionalProperties": false
}
```

## `browser.page.reload`

Reload a tab through the owned Page domain and retire stale semantic refs.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "ignore_cache": {
      "type": "boolean"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.page.stop`

Stop the current page load without evaluating page JavaScript.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.page.back`

Navigate one entry backward in the owned tab history when available.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.page.forward`

Navigate one entry forward in the owned tab history when available.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.frame.list`

List bounded frame semantics with generation-bound frame refs.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.semantic.snapshot`

Read a bounded accessibility-semantic tree for a tab or frame without JavaScript evaluation.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "depth": {
      "type": "integer",
      "minimum": 0,
      "maximum": 32
    },
    "max_nodes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 1000
    },
    "include_ignored": {
      "type": "boolean"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.semantic.query`

Find semantic elements by accessibility role/name/action and return exact DOM refs when backed by DOM.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "role": {
      "type": "string",
      "maxLength": 128
    },
    "name": {
      "type": "string",
      "maxLength": 512
    },
    "exact_name": {
      "type": "boolean"
    },
    "action": {
      "enum": [
        "focus",
        "scroll",
        "hover",
        "click",
        "press",
        "fill",
        "select",
        "check"
      ]
    },
    "depth": {
      "type": "integer",
      "minimum": 0,
      "maximum": 32
    },
    "max_results": {
      "type": "integer",
      "minimum": 1,
      "maximum": 200
    },
    "include_ignored": {
      "type": "boolean"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.semantic.inspect`

Inspect one exact DOM ref through both accessibility semantics and bounded DOM metadata.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.element.focus`

Focus one exact DOM-backed semantic element and verify focus ownership.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.element.scroll`

Scroll one exact DOM-backed semantic element into view.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.element.click`

Click one exact semantic DOM ref after generation validation and hit-testing.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.element.fill`

Replace text in a text-like or contenteditable semantic element using DOM focus and CDP input.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "text": {
      "type": "string",
      "maxLength": 65536
    }
  },
  "required": [
    "ref",
    "text"
  ],
  "additionalProperties": false
}
```

## `browser.element.hover`

Hover one exact semantic element after DOM generation validation and hit-testing.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.element.press`

Press one allowlisted semantic key on an exact focused element; arbitrary key sequences are not accepted.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "key": {
      "enum": [
        "Enter",
        "Tab",
        "Escape",
        "Space",
        "ArrowUp",
        "ArrowDown",
        "ArrowLeft",
        "ArrowRight",
        "Home",
        "End",
        "PageUp",
        "PageDown"
      ]
    },
    "modifiers": {
      "type": "array",
      "maxItems": 4,
      "uniqueItems": true,
      "items": {
        "enum": [
          "Alt",
          "Control",
          "Meta",
          "Shift"
        ]
      }
    }
  },
  "required": [
    "ref",
    "key"
  ],
  "additionalProperties": false
}
```

## `browser.element.check`

Set an exact checkbox/switch/radio semantic target to the requested checked state and verify it through AX.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "checked": {
      "type": "boolean"
    }
  },
  "required": [
    "ref",
    "checked"
  ],
  "additionalProperties": false
}
```

## `browser.element.select`

Select one enabled option by exact visible label in a native single-select HTML SELECT and verify the AX value.

Idempotency: `idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "label": {
      "type": "string",
      "minLength": 1,
      "maxLength": 512
    }
  },
  "required": [
    "ref",
    "label"
  ],
  "additionalProperties": false
}
```

## `browser.semantic.wait`

Wait for a bounded accessibility-semantic condition without screenshots, polling or JavaScript supplied by the agent.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "role": {
      "type": "string",
      "maxLength": 128
    },
    "name": {
      "type": "string",
      "maxLength": 512
    },
    "exact_name": {
      "type": "boolean"
    },
    "action": {
      "enum": [
        "focus",
        "scroll",
        "hover",
        "click",
        "press",
        "fill",
        "select",
        "check"
      ]
    },
    "depth": {
      "type": "integer",
      "minimum": 0,
      "maximum": 32
    },
    "present": {
      "type": "boolean"
    },
    "timeout_ms": {
      "type": "integer",
      "minimum": 1,
      "maximum": 30000
    },
    "poll_ms": {
      "type": "integer",
      "minimum": 50,
      "maximum": 1000
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false,
  "anyOf": [
    {
      "required": [
        "role"
      ]
    },
    {
      "required": [
        "name"
      ]
    },
    {
      "required": [
        "action"
      ]
    }
  ]
}
```

## `browser.dialog.status`

Inspect the latest bounded JavaScript-dialog state for one owned tab without exposing prompt input.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref"
  ],
  "additionalProperties": false
}
```

## `browser.dialog.respond`

Accept or dismiss the currently open JavaScript dialog for one owned tab using the Page domain.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "accept": {
      "type": "boolean"
    },
    "prompt_text": {
      "type": "string",
      "maxLength": 4096
    }
  },
  "required": [
    "ref",
    "accept"
  ],
  "additionalProperties": false
}
```

## `browser.element.drag_to`

Drag from one exact DOM-backed semantic ref to another in the same tab/frame after validating both refs and hit points.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "target_ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    }
  },
  "required": [
    "ref",
    "target_ref"
  ],
  "additionalProperties": false
}
```

## `browser.element.upload`

Select owner-granted local files in one exact INPUT type=file without exposing original host paths to Chromium.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "paths": {
      "type": "array",
      "minItems": 1,
      "maxItems": 8,
      "items": {
        "type": "string",
        "minLength": 1,
        "maxLength": 4096
      }
    }
  },
  "required": [
    "ref",
    "root",
    "paths"
  ],
  "additionalProperties": false
}
```

## `browser.page.scroll`

Scroll the owned page viewport by a semantic direction and bounded viewport-relative amount without agent-provided coordinates.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "ref": {
      "type": "string",
      "maxLength": 80,
      "pattern": "^(ui|win|app|dom|tab|frame|screen|process):[0-9a-f]{32}$"
    },
    "direction": {
      "enum": [
        "up",
        "down",
        "left",
        "right"
      ]
    },
    "amount": {
      "enum": [
        "small",
        "half_page",
        "page"
      ]
    }
  },
  "required": [
    "ref",
    "direction"
  ],
  "additionalProperties": false
}
```

## `project.create`

Create private persistent Project Graph state bound to an explicitly granted source root.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    }
  },
  "required": [
    "root"
  ]
}
```

## `project.asset.register`

Register one logical file asset and immediately reconcile its bounded current observation. A path that already has a live identity is rejected with Conflict instead of creating a duplicate.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "label": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "resource_type": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "path": {
      "type": "string",
      "minLength": 1,
      "maxLength": 4096
    },
    "max_bytes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 4194304,
      "description": "Inclusive observation ceiling in bytes; defaults to and may not exceed 4194304 (4 MiB). A larger file fails with ResourceExhausted and nothing is recorded."
    }
  },
  "required": [
    "root",
    "project",
    "label",
    "resource_type",
    "path"
  ]
}
```

## `project.asset.inspect`

Inspect one visible logical asset with independent existence, freshness, divergence and evidence coverage.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    }
  },
  "required": [
    "root",
    "project",
    "asset"
  ]
}
```

## `project.asset.rename`

Rename graph metadata for one logical asset without renaming or rewriting the native resource.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "label": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "expected_revision": {
      "type": [
        "string",
        "null"
      ],
      "pattern": "^rev_[0-9a-f]{32}$",
      "description": "If-Match precondition: the asset's current latest revision, or null when none has been observed. A mismatch fails with Conflict and changes nothing."
    }
  },
  "required": [
    "root",
    "project",
    "asset",
    "label"
  ]
}
```

## `project.asset.reconcile`

Re-observe one scoped file asset under its current binding without treating denial/offline as absence.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "max_bytes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 4194304,
      "description": "Inclusive observation ceiling in bytes; defaults to and may not exceed 4194304 (4 MiB). A larger file fails with ResourceExhausted and nothing is recorded."
    },
    "expected_revision": {
      "type": [
        "string",
        "null"
      ],
      "pattern": "^rev_[0-9a-f]{32}$",
      "description": "If-Match precondition: the asset's current latest revision, or null when none has been observed. A mismatch fails with Conflict and changes nothing."
    }
  },
  "required": [
    "root",
    "project",
    "asset"
  ]
}
```

## `project.asset.native_origin`

Corroborate the selected saved Motionwright master against its original Broker mux in the same authenticated session. Returns unknown when the bounded audit lacks proof.

Idempotency: `read_only`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "binding_ref": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "resource": {
      "type": "string",
      "pattern": "^project:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    },
    "generation": {
      "type": "string",
      "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    },
    "revision": {
      "type": "integer",
      "minimum": 0,
      "maximum": 9007199254740991
    },
    "receipt_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    }
  },
  "required": [
    "root",
    "binding_ref",
    "resource",
    "generation",
    "revision",
    "receipt_id"
  ]
}
```

## `project.asset.reconcile_native`

Observe and retain the selected saved Motionwright revision under an owner-authorized provider binding.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "binding_ref": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "resource": {
      "type": "string",
      "pattern": "^project:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    },
    "generation": {
      "type": "string",
      "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    },
    "revision": {
      "type": "integer",
      "minimum": 0,
      "maximum": 9007199254740991
    }
  },
  "required": [
    "root",
    "binding_ref",
    "resource",
    "generation",
    "revision"
  ]
}
```

## `project.asset.record_native_master`

Record the saved master and its two input revisions from an already verified owner mux in one Project Graph transaction.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "binding_ref": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "resource": {
      "type": "string",
      "pattern": "^project:[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    },
    "generation": {
      "type": "string",
      "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    },
    "revision": {
      "type": "integer",
      "minimum": 0,
      "maximum": 9007199254740991
    },
    "receipt_id": {
      "type": "string",
      "pattern": "^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"
    }
  },
  "required": [
    "root",
    "binding_ref",
    "resource",
    "generation",
    "revision",
    "receipt_id"
  ]
}
```

## `project.asset.rebind`

Explicitly bind an existing logical asset to a replacement scoped file generation and reconcile it.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "path": {
      "type": "string",
      "minLength": 1,
      "maxLength": 4096
    },
    "expected_generation": {
      "type": "integer",
      "minimum": 1
    },
    "reason": {
      "type": "string",
      "minLength": 1,
      "maxLength": 256
    },
    "max_bytes": {
      "type": "integer",
      "minimum": 1,
      "maximum": 4194304,
      "description": "Inclusive observation ceiling in bytes; defaults to and may not exceed 4194304 (4 MiB). A larger file fails with ResourceExhausted and nothing is recorded."
    },
    "expected_revision": {
      "type": [
        "string",
        "null"
      ],
      "pattern": "^rev_[0-9a-f]{32}$",
      "description": "If-Match precondition: the asset's current latest revision, or null when none has been observed. A mismatch fails with Conflict and changes nothing."
    }
  },
  "required": [
    "root",
    "project",
    "asset",
    "path",
    "expected_generation",
    "reason"
  ]
}
```

## `project.asset.tombstone`

Tombstone graph state for one logical asset without deleting the user file.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "expected_revision": {
      "type": [
        "string",
        "null"
      ],
      "pattern": "^rev_[0-9a-f]{32}$",
      "description": "If-Match precondition: the asset's current latest revision, or null when none has been observed. A mismatch fails with Conflict and changes nothing."
    }
  },
  "required": [
    "root",
    "project",
    "asset"
  ]
}
```

## `project.query`

Page visible project assets against an immutable graph snapshot and grant-bound cursor.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "query": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "resource_type": {
          "type": "string",
          "minLength": 1,
          "maxLength": 256
        },
        "status": {
          "enum": [
            "CURRENT",
            "STALE",
            "UNKNOWN",
            "MISSING",
            "DIVERGED"
          ]
        },
        "include_tombstones": {
          "type": "boolean"
        }
      }
    },
    "cursor": {
      "type": "string",
      "maxLength": 64
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 256
    }
  },
  "required": [
    "root",
    "project"
  ]
}
```

## `project.impact`

Explain known and possible downstream impact with explicit traversal budgets and unknown frontier.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "budget": {
      "type": "object",
      "additionalProperties": false,
      "required": [
        "nodes",
        "edges",
        "depth",
        "results"
      ],
      "properties": {
        "nodes": {
          "type": "integer",
          "minimum": 1,
          "maximum": 20000
        },
        "edges": {
          "type": "integer",
          "minimum": 1,
          "maximum": 100000
        },
        "depth": {
          "type": "integer",
          "minimum": 1,
          "maximum": 256
        },
        "results": {
          "type": "integer",
          "minimum": 1,
          "maximum": 10000
        }
      }
    }
  },
  "required": [
    "root",
    "project",
    "asset"
  ]
}
```

## `project.revisions`

Read bounded immutable revision summaries for one visible logical asset.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "after": {
      "type": "string",
      "pattern": "^rev_[0-9a-f]{32}$"
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 256
    }
  },
  "required": [
    "root",
    "project",
    "asset"
  ]
}
```

## `project.edge.declare`

Record a bounded declarative asset relation without certifying execution or verification.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "from": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "to": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "relation": {
      "enum": [
        "contains",
        "references",
        "derived_from",
        "realizes",
        "published_as"
      ]
    }
  },
  "required": [
    "root",
    "project",
    "from",
    "to",
    "relation"
  ]
}
```

## `project.manifest.export`

Export a portable declaration-only manifest for explicitly visible assets.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "assets": {
      "type": "array",
      "minItems": 1,
      "maxItems": 256,
      "items": {
        "type": "string",
        "pattern": "^asset_[0-9a-f]{32}$"
      }
    }
  },
  "required": [
    "root",
    "project"
  ]
}
```

## `project.manifest.import`

Import a bounded declaration-only manifest using fresh local logical identities.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "manifest": {
      "type": "object",
      "additionalProperties": false,
      "required": [
        "version",
        "source_project",
        "source_snapshot",
        "assets",
        "declarations",
        "coverage_complete"
      ],
      "properties": {
        "version": {
          "const": 1
        },
        "source_project": {
          "type": "string",
          "pattern": "^prj_[0-9a-f]{32}$"
        },
        "source_snapshot": {
          "type": "integer",
          "minimum": 0
        },
        "assets": {
          "type": "array",
          "maxItems": 256,
          "items": {
            "type": "object",
            "additionalProperties": false,
            "required": [
              "source_id",
              "label",
              "resource_type"
            ],
            "properties": {
              "source_id": {
                "type": "string",
                "pattern": "^asset_[0-9a-f]{32}$"
              },
              "label": {
                "type": "string",
                "minLength": 1,
                "maxLength": 256
              },
              "resource_type": {
                "type": "string",
                "minLength": 1,
                "maxLength": 256
              }
            }
          }
        },
        "declarations": {
          "type": "array",
          "maxItems": 1024,
          "items": {
            "type": "object",
            "additionalProperties": false,
            "required": [
              "from",
              "to",
              "relation"
            ],
            "properties": {
              "from": {
                "type": "string",
                "pattern": "^asset_[0-9a-f]{32}$"
              },
              "to": {
                "type": "string",
                "pattern": "^asset_[0-9a-f]{32}$"
              },
              "relation": {
                "enum": [
                  "contains",
                  "references",
                  "derived_from",
                  "realizes",
                  "published_as"
                ]
              }
            }
          }
        },
        "coverage_complete": {
          "type": "boolean"
        }
      }
    }
  },
  "required": [
    "root",
    "project",
    "manifest"
  ]
}
```

## `project.asset.provenance`

Explain the active producer, visible dependencies, bounded known/possible direct derivatives and typed stale/unknown reasons without leaking hidden receipt membership.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "asset": {
      "type": "string",
      "pattern": "^asset_[0-9a-f]{32}$"
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 256
    },
    "native": {
      "type": "object",
      "additionalProperties": false,
      "properties": {
        "provider": {
          "type": "string",
          "minLength": 1,
          "maxLength": 256
        },
        "resource": {
          "type": "string",
          "minLength": 1,
          "maxLength": 256
        },
        "stable_id": {
          "type": "string",
          "minLength": 1,
          "maxLength": 256
        },
        "dependency_causes": {
          "type": "boolean"
        }
      },
      "required": [
        "provider",
        "resource",
        "stable_id"
      ]
    }
  },
  "required": [
    "root"
  ],
  "oneOf": [
    {
      "required": [
        "project",
        "asset"
      ],
      "properties": {
        "native": false
      }
    },
    {
      "required": [
        "native"
      ],
      "properties": {
        "project": false,
        "asset": false
      }
    }
  ]
}
```

## `project.gc.preview`

Preview bounded Project Graph-private garbage candidates. Only tombstoned assets with no revisions, receipts, edges or external intents are eligible; user files are never candidates.

Idempotency: `read_only`. Dry run: `true`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "limit": {
      "type": "integer",
      "minimum": 1,
      "maximum": 256
    }
  },
  "required": [
    "root",
    "project"
  ]
}
```

## `project.gc.collect`

Collect explicitly selected history-free tombstoned records from Project Graph materialized state while preserving the canonical journal and all user files.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "root": {
      "type": "string",
      "maxLength": 64,
      "pattern": "^[a-zA-Z0-9_-]+$"
    },
    "project": {
      "type": "string",
      "pattern": "^prj_[0-9a-f]{32}$"
    },
    "assets": {
      "type": "array",
      "minItems": 1,
      "maxItems": 256,
      "uniqueItems": true,
      "items": {
        "type": "string",
        "pattern": "^asset_[0-9a-f]{32}$"
      }
    }
  },
  "required": [
    "root",
    "project",
    "assets"
  ]
}
```

## `providers.release_bound`

Release an exact active provider generation bound by the same authenticated session mount. Reject a missing, expired, foreign or changed binding. Drain admitted operations and await actual ProviderLease shutdown; never infer child process closure or media success from this receipt.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "provider": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    },
    "root": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    },
    "binding_ref": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    }
  },
  "required": [
    "provider",
    "root",
    "binding_ref"
  ],
  "additionalProperties": false
}
```

## `providers.mount.observe`

Observe the actual DriverHost workspace instance and issue a short-lived session binding. Optional media-ro-output-rw pairs bind both native directory instances on the same live provider lease. Supplying binding_ref instead revalidates that exact original admission without renewing its TTL; provider/root must match and new pair/profile selectors are forbidden. Paths, flags and identities are facts, not local filesystem capabilities or project ACLs.

Idempotency: `non_idempotent`. Dry run: `false`.

```json
{
  "type": "object",
  "properties": {
    "provider": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    },
    "root": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    },
    "profile": {
      "type": "object",
      "properties": {
        "version": {
          "const": 1
        },
        "name": {
          "const": "voice-alignment"
        },
        "require_execution": {
          "type": "boolean",
          "description": "Require the original Host to admit execution before returning an analysis-input reference."
        }
      },
      "required": [
        "version",
        "name"
      ],
      "additionalProperties": false
    },
    "pair": {
      "type": "object",
      "properties": {
        "version": {
          "const": 1
        },
        "name": {
          "const": "media-ro-output-rw"
        }
      },
      "required": [
        "version",
        "name"
      ],
      "additionalProperties": false
    },
    "binding_ref": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    }
  },
  "required": [
    "provider",
    "root"
  ],
  "additionalProperties": false,
  "allOf": [
    {
      "not": {
        "required": [
          "binding_ref",
          "profile"
        ]
      }
    },
    {
      "not": {
        "required": [
          "binding_ref",
          "pair"
        ]
      }
    },
    {
      "if": {
        "required": [
          "pair"
        ]
      },
      "then": {
        "properties": {
          "root": {
            "const": "media"
          }
        }
      }
    }
  ]
}
```

## `providers.execute_bound`

Execute one original direct DriverHost command against an opaque live mount binding. Original policy, confirmation, audit, uncertainty and non-retry semantics remain authoritative. Paired admissions revalidate both original roots and return their completion evidence. A known completed result may have expired or closing admission; that evidence grants no later local capture or adoption authority and is not an uninterrupted reservation.

Idempotency: `non_idempotent`. Dry run: `true`.

```json
{
  "type": "object",
  "properties": {
    "binding_ref": {
      "type": "string",
      "minLength": 1,
      "maxLength": 128
    },
    "request": {
      "type": "object",
      "required": [
        "command"
      ],
      "properties": {
        "command": {
          "type": "string",
          "minLength": 1,
          "maxLength": 128
        },
        "args": {
          "type": "object",
          "maxProperties": 128
        },
        "dry_run": {
          "type": "boolean"
        },
        "backend": {
          "type": [
            "string",
            "null"
          ],
          "maxLength": 128
        }
      },
      "additionalProperties": false
    }
  },
  "required": [
    "binding_ref",
    "request"
  ],
  "additionalProperties": false
}
```
