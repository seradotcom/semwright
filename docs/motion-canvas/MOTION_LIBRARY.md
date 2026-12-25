# Motion library

Custom speed curves, springs and pixel effects for the managed Motion Canvas format and
for Film documents. Both compilers use the same first-party runtime,
`integrations/composition/motion/semwright-motion-library.ts`; the contract and its bounds
live in `crates/motion-authoring/src/library.rs`.

A document carries names and bounded numbers. It does not carry source code through this
interface: the arithmetic behind each name ships with the compiler.

## Speed curves and springs

`easing` accepts, besides the named curves, one of two objects:

```json
{"cubic_bezier": {"x1": 0.34, "y1": 1.56, "x2": 0.64, "y2": 1.0}}
{"spring": {"bounce": 0.35}}
```

| Curve | Field | Range | Meaning |
|---|---|---|---|
| `cubic_bezier` | `x1`, `x2` | 0 to 1 | time, as in CSS `cubic-bezier()` |
| `cubic_bezier` | `y1`, `y2` | -2 to 3 | value; outside 0 to 1 it overshoots |
| `spring` | `bounce` | 0 to 0.9 | 0 never overshoots; 0.9 is very loose |

The animation's own duration is the spring's settling time, so a spring never changes the
number of frames, and every curve lands exactly on the authored final value. To convert a
spring given as stiffness `k`, damping `c` and mass `m`:

```text
bounce   = 1 - c / (2 * sqrt(k * m))
duration = 18.47 * m / c   (seconds, to within 0.1% of rest)
```

An overshooting curve can leave the valid range of the property that it drives. Effect
parameters clamp to their range; other properties behave as Motion Canvas does natively.

## Pixel effects

`pixel_effects` is an ordered list of up to four effects on a node (managed format) or a
subject (Film). The first entry runs first. Cameras and spline knots cannot have effects.

```json
"pixel_effects": [{"id": "lens", "kind": "liquid_glass", "parameters": {"refraction": 60}}]
```

| Effect | What it does | Parameters: range (default) |
|---|---|---|
| `liquid_glass` | bends what is behind the node, using its silhouette as a lens | `refraction` 0-256 (32), `bezel` 1-512 (40), `dispersion` 0-1 (0.15), `frost` 0-64 (4), `tint` 0-1 (0.12), `highlight` 0-1 (0.35) |
| `rgb_split` | separates red and blue in opposite directions | `offset` 0-256 (12), `angle` ±3600 (0) |
| `pixelate` | averages the node into square cells | `cell` 1-512 (16) |
| `wave` | displaces the node along a travelling sine wave | `amplitude` 0-256 (12), `wavelength` 4-8192 (160), `phase` ±1000 (0), `angle` ±3600 (0) |
| `block_dissolve` | removes the node block by block in a repeatable random order | `cell` 1-512 (24), `progress` 0-1 (0), `seed` 0-65535 (1) |

Lengths are authored pixels, angles are degrees and `phase` is in turns. Every parameter
except `seed` can be animated, each on its own channel:

- managed format: `"property": {"pixel_effect": {"effect": "lens", "parameter": "refraction"}}`
- Film: the `pixel_effect_tween` primitive with `target`, `effect`, `parameter`, optional
  `from` and `to`

Film clients can detect support through the `film-motion-library-v1` tag of
`composition.plan`.

### How effects run

Effects are arithmetic on 2D canvas pixels, not WebGL. They need no GPU, so they run in the
same sandbox as every other render and repeated renders give the same frames. The cost is CPU
time that grows with the node's area and the number of effects.

Extra time per frame for one effect that covers a full 1920x1080 frame, with default
parameters. Measured in Chromium on a 4-core Linux machine, 10 frames each; use it to choose
`timeout_ms`, not as a guarantee:

| Effect | Seconds per frame |
|---|---|
| `liquid_glass` with `frost` 8 | 1.6 |
| `rgb_split`, `wave` | 0.3 |
| `pixelate` | 0.1 |
| `block_dissolve` (`progress` 0.5) | under 0.1 |

CI renders the effects in the Linux sandbox (Firefox) and in the Windows sandbox (Chromium).

### Limits

- Glass sees what was already painted in the same render target. Place it after its
  background. A parent that Motion Canvas caches (opacity below 1, filters, shadows, blending, effects)
  has its own target, so glass inside it only sees its siblings.
- Over a transparent area, glass shows only its tint and highlight.
- `rgb_split`, `pixelate` and `wave` paint outside the node, which enlarges its observed
  drawing bounds.
- A node that extends past the frame is drawn with extra room, so effects stay correct at the
  frame edge. The extra room is at most 1024 canvas pixels per side, and children that Motion
  Canvas caches themselves are still cut at the frame.
- An effect draws its node and children together. Native text and coordinate observations of
  those children are therefore reported as `UNKNOWN`, never guessed.

## Adding an effect

The library is meant to grow, and a new effect does not change existing documents:

1. Add the kind and its parameter table to `library.rs`.
2. Add the same row to the runtime's effect table and write the kernel, a function from
   pixels and values to pixels. A kernel can also read the backdrop.
3. Extend `spill` if it paints outside the node, and add a kernel test in
   `runtime/tests/motion-library.test.mjs`.

Validation, serialization, animation, conflict detection and code generation pick it up from
the table. A test fails if the Rust and runtime tables differ.
