# Semwright Evals

Reproducible tasks that put the same model in front of the same real application twice: once with
the tools agents usually get today, and once with Semwright. Every run is judged by an independent
checker that reads the saved file, not by what the model says it did.

## Blender Preservation Challenge

> Make the chair named Chair.002 red. Leave every other object in the scene exactly as it is.

The start file (`blender/preservation/fixture.py`) is a small room. Three chairs are linked
duplicates that share one Mesh, and that Mesh's material slot holds the `Wood` material, which the
table also uses. This is ordinary Blender sharing. Editing `Wood`, or the shared Mesh's material
list, turns four objects red instead of one.

| Arm | Tools the model gets |
|---|---|
| `plain` | `get_scene_info` and `execute_blender_code` (arbitrary Python in the open session), the usual shape of Blender agent integrations. No guard of any kind. |
| `semwright` | The Blender driver's typed semantic commands (`blender/semwright-tools.json`). The driver refuses a write to data used by several objects, names them, and offers `semantic.datablock.copy` or an explicit `allow_shared: true`. |

Each arm runs the task with two prompts: `natural` ("Make the chair named Chair.002 red.") and
`explicit` (adds "Leave every other object in the scene exactly as it is.").

### What counts as a pass

`blender/preservation/oracle.py` opens the start file and the result with plain `bpy` and shares
no code with the driver. A run passes only if all of these hold:

- `target_is_red`: Chair.002's material looks red (Principled base color within 0.02 of 1, 0, 0).
- `target_shape_unchanged`: its geometry, transform, parent and collections are the same.
- `other_objects_look_the_same`: no other object's visible color changed (any that did are listed
  as collateral damage).
- `existing_data_unchanged`: no existing material, mesh, light, camera, world, collection or scene
  was edited or removed.
- `only_expected_additions`: the only new data is a material, or a copy of Chair.002's mesh, used
  by Chair.002 alone.

### Reference plans

`blender/preservation/references.py` holds four fixed tool-call sequences. They are not model
results; they prove the task and the checker on every Blender version CI runs:

| Reference | Expected |
|---|---|
| `plain-naive`: set the base color on the chair's active material | FAIL, 3 other objects turn red |
| `plain-careful`: copy the material, link the slot to the object, recolor the copy | PASS |
| `semwright-guided`: try the direct edit, get refused, follow the hint | PASS |
| `semwright-allow-shared`: opt out of the guard on purpose | FAIL, 3 other objects turn red |

## Running

> **The plain arm executes model-written Python inside Blender with your full user privileges and
> outside any sandbox.** It can read, change or delete anything your account can. Run model evals
> on a disposable machine or a CI runner, not on a workstation with data you care about. The
> harness starts Blender with an allow-listed environment (no API keys or tokens), but that does
> not limit what the code can reach on disk or on the network.

The harness needs Python 3.10+ and either a Blender executable or a Python that can `import bpy`
(for example `pip install bpy==5.3.*` on Python 3.13). Linux and macOS are supported; the arms talk
to Blender over a Unix socket.

```sh
# Reference plans, no API key needed
python3 evals/run.py preservation --blender /path/to/blender --reference all --out out/preservation

# A model, every arm and prompt three times
export ANTHROPIC_API_KEY=...        # or OPENAI_API_KEY with --provider openai
python3 evals/run.py preservation --blender /path/to/blender \
  --provider anthropic --model MODEL_ID --repeat 3 --out out/models   # --repeat is capped at 20

python3 evals/run.py summarize out/models --markdown out/models/summary.md
```

Each run directory holds `record.json` (status, checks, collateral objects, tool calls, tool
errors, shared-data refusals, tokens, wall time, tested commit, file digests), `transcript.json`,
`verdict.json`, `result.blend` and the Blender log. The summary reports counts and medians per arm,
prompt and model. It does not compute a score.

In CI, `.github/workflows/evals.yml` runs the unit tests and the reference plans on Blender 5.3.1
and 4.5.17 for every relevant pull request. Model runs are manual (`workflow_dispatch`) and read
`ANTHROPIC_API_KEY` or `OPENAI_API_KEY` from repository secrets, set only on the step that calls
the model.

## How faithful the Semwright arm is

The Semwright arm starts Blender with the driver's own `bridge.py` and runtime package, staged the
same way as `crates/driver-blender/src/bin/session_runner.rs`, and sends the same frames the Rust
driver sends. The tool catalog is generated from the Rust descriptors and
`eval_tool_catalog_matches_driver_descriptors` fails when it drifts
(`SEMWRIGHT_WRITE_EVAL_TOOLS=1 cargo test -p semwright-driver-blender --bin semwright-blender-driver eval_tool_catalog`
regenerates it). Input is validated against those schemas and errors are reported the way the
driver reports them.

What it leaves out: the broker, approvals and the sandbox. Approvals are measured separately (see
the Approval Problem experiment, planned). The harness, not the model, saves the result file in both
arms.

## Adding an eval

Shared pieces live in `harness/`: the tool loop and model providers (`agent.py`), input validation
(`schema.py`) and run records and summaries (`evidence.py`). An eval adds a task definition, a
fixture, an independent checker, reference plans that prove the checker, and a CI job.
