//! Library of custom timing curves and pixel effects.
//!
//! Every value is bounded data. Effects name first-party kernels that ship with the
//! compiler; this contract carries no source code. It is built to grow: a new effect is a
//! new [`PixelEffectKind`] with its parameter table and a kernel in the native runtime, and
//! existing documents, validation, animation and code generation stay as they are.
use schemars::JsonSchema;
use semwright_semantic_composition::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Speed curve with CSS `cubic-bezier` semantics. `x` is progress through the authored
/// interval (0 to 1); `y` is progress of the value (-2 to 3) and may overshoot.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CubicBezier {
    pub x1: f64,
    pub y1: f64,
    pub x2: f64,
    pub y2: f64,
}
impl CubicBezier {
    pub fn validate(&self) -> Result<()> {
        ensure(
            [self.x1, self.x2].iter().all(|v| (0.0..=1.0).contains(v))
                && [self.y1, self.y2].iter().all(|v| (-2.0..=3.0).contains(v)),
            "cubic bezier requires x within 0..=1 and y within -2..=3",
        )
    }
}

/// Damped spring released from rest. The authored duration is its settling time, so the
/// spring never changes the frame count. `bounce` is 0 (no overshoot) to 0.9 (very loose)
/// and equals one minus the damping ratio.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Spring {
    pub bounce: f64,
}
impl Spring {
    pub fn validate(&self) -> Result<()> {
        ensure(
            (0.0..=0.9).contains(&self.bounce),
            "spring bounce must be within 0..=0.9",
        )
    }
}

pub const MAX_PIXEL_EFFECTS: usize = 4;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PixelEffectKind {
    /// Bends what is painted behind the subject, using the subject's silhouette as a lens.
    LiquidGlass,
    /// Separates the red and blue channels in opposite directions.
    RgbSplit,
    /// Averages the subject into square cells.
    Pixelate,
    /// Displaces the subject along a travelling sine wave.
    Wave,
    /// Removes the subject block by block in a repeatable random order.
    BlockDissolve,
}
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PixelParameter {
    Refraction,
    Bezel,
    Dispersion,
    Frost,
    Tint,
    Highlight,
    Offset,
    Angle,
    Cell,
    Amplitude,
    Wavelength,
    Phase,
    Progress,
    Seed,
}
impl PixelParameter {
    pub fn name(self) -> &'static str {
        match self {
            Self::Refraction => "refraction",
            Self::Bezel => "bezel",
            Self::Dispersion => "dispersion",
            Self::Frost => "frost",
            Self::Tint => "tint",
            Self::Highlight => "highlight",
            Self::Offset => "offset",
            Self::Angle => "angle",
            Self::Cell => "cell",
            Self::Amplitude => "amplitude",
            Self::Wavelength => "wavelength",
            Self::Phase => "phase",
            Self::Progress => "progress",
            Self::Seed => "seed",
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct PixelParameterSpec {
    pub parameter: PixelParameter,
    pub min: f64,
    pub max: f64,
    pub default: f64,
}
const fn p(parameter: PixelParameter, min: f64, max: f64, default: f64) -> PixelParameterSpec {
    PixelParameterSpec {
        parameter,
        min,
        max,
        default,
    }
}
impl PixelEffectKind {
    pub const ALL: &'static [Self] = &[
        Self::LiquidGlass,
        Self::RgbSplit,
        Self::Pixelate,
        Self::Wave,
        Self::BlockDissolve,
    ];
    /// The only parameters this effect accepts. Lengths are authored pixels, angles are
    /// degrees and the wave phase is in turns.
    pub fn parameters(self) -> &'static [PixelParameterSpec] {
        use PixelParameter::*;
        const LIQUID_GLASS: &[PixelParameterSpec] = &[
            p(Refraction, 0.0, 256.0, 32.0),
            p(Bezel, 1.0, 512.0, 40.0),
            p(Dispersion, 0.0, 1.0, 0.15),
            p(Frost, 0.0, 64.0, 4.0),
            p(Tint, 0.0, 1.0, 0.12),
            p(Highlight, 0.0, 1.0, 0.35),
        ];
        const RGB_SPLIT: &[PixelParameterSpec] =
            &[p(Offset, 0.0, 256.0, 12.0), p(Angle, -3600.0, 3600.0, 0.0)];
        const PIXELATE: &[PixelParameterSpec] = &[p(Cell, 1.0, 512.0, 16.0)];
        const WAVE: &[PixelParameterSpec] = &[
            p(Amplitude, 0.0, 256.0, 12.0),
            p(Wavelength, 4.0, 8192.0, 160.0),
            p(Phase, -1000.0, 1000.0, 0.0),
            p(Angle, -3600.0, 3600.0, 0.0),
        ];
        const BLOCK_DISSOLVE: &[PixelParameterSpec] = &[
            p(Cell, 1.0, 512.0, 24.0),
            p(Progress, 0.0, 1.0, 0.0),
            p(Seed, 0.0, 65535.0, 1.0),
        ];
        match self {
            Self::LiquidGlass => LIQUID_GLASS,
            Self::RgbSplit => RGB_SPLIT,
            Self::Pixelate => PIXELATE,
            Self::Wave => WAVE,
            Self::BlockDissolve => BLOCK_DISSOLVE,
        }
    }
    fn check(self, parameter: PixelParameter, value: f64) -> Result<()> {
        let accepted = self.parameters().iter().any(|spec| {
            spec.parameter == parameter
                && (spec.min..=spec.max).contains(&value)
                && (parameter != PixelParameter::Seed || value.fract() == 0.0)
        });
        ensure(
            accepted,
            &format!(
                "pixel effect parameter unsupported or out of bounds; this effect accepts {}",
                self.parameters()
                    .iter()
                    .map(|s| format!("{} {}..={}", s.parameter.name(), s.min, s.max))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
    }
}

/// One entry of an ordered effect stack. Omitted parameters use the documented defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PixelEffect {
    /// Unique within the stack; animations address the effect by this id.
    pub id: String,
    pub kind: PixelEffectKind,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<PixelParameter, f64>,
}

pub fn validate_pixel_effects(effects: &[PixelEffect]) -> Result<()> {
    ensure(
        effects.len() <= MAX_PIXEL_EFFECTS,
        "a pixel effect stack holds at most four effects",
    )?;
    let mut ids = BTreeSet::new();
    for effect in effects {
        crate::validate::id(&effect.id)?;
        ensure(ids.insert(&effect.id), "duplicate pixel effect id")?;
        for (parameter, value) in &effect.parameters {
            effect.kind.check(*parameter, *value)?;
        }
    }
    Ok(())
}
/// Check one animated endpoint against the effect it addresses.
pub fn validate_pixel_effect_animation(
    effects: &[PixelEffect],
    id: &str,
    parameter: PixelParameter,
    value: f64,
) -> Result<()> {
    let effect = effects.iter().find(|effect| effect.id == id);
    ensure(
        effect.is_some(),
        "animated pixel effect is not declared on the target",
    )?;
    ensure(
        parameter != PixelParameter::Seed,
        "a pixel effect seed cannot be animated",
    )?;
    effect.map_or(Ok(()), |effect| effect.kind.check(parameter, value))
}
