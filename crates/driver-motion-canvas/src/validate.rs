//! Whole-project validation precedes every write and render.
use crate::{Error, Result, model::*, security, semantic};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

fn ensure(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::invalid(message))
    }
}
fn number(value: f64, min: f64, max: f64) -> bool {
    value.is_finite() && (min..=max).contains(&value)
}
fn percent(value: &str, max: f64) -> bool {
    value
        .strip_suffix('%')
        .and_then(|v| v.parse::<f64>().ok())
        .is_some_and(|v| number(v, 0.0, max))
}
fn length(value: &LengthValue, max_number: f64) -> bool {
    match value {
        LengthValue::Number(v) => number(*v, 0.0, max_number),
        LengthValue::Percent(v) => percent(v, 10000.0),
    }
}
fn gap(value: &GapValue) -> bool {
    match value {
        GapValue::Single(v) => length(v, 4096.0),
        GapValue::Pair(v) => v.iter().all(|x| length(x, 4096.0)),
    }
}
fn basis(value: &FlexBasisValue) -> bool {
    match value {
        FlexBasisValue::Number(v) => number(*v, 0.0, 16384.0),
        FlexBasisValue::Text(v) => {
            matches!(
                v.as_str(),
                "content" | "max-content" | "min-content" | "fit-content"
            ) || percent(v, 10000.0)
        }
    }
}
fn radius(value: &RadiusValue, rect: bool) -> bool {
    match value {
        RadiusValue::Number(v) => number(*v, 0.0, 8192.0),
        RadiusValue::Two(v) => rect && v.iter().all(|x| number(*x, 0.0, 8192.0)),
        RadiusValue::Three(v) => rect && v.iter().all(|x| number(*x, 0.0, 8192.0)),
        RadiusValue::Four(v) => rect && v.iter().all(|x| number(*x, 0.0, 8192.0)),
    }
}
fn unique<'a>(ids: impl Iterator<Item = &'a str>, max: usize) -> Result<()> {
    let mut seen = BTreeSet::new();
    for id in ids {
        ensure(
            security::identifier(id) && seen.insert(id) && seen.len() <= max,
            "Invalid, duplicate or excessive IDs",
        )?;
    }
    Ok(())
}
pub fn parse(bytes: &[u8]) -> Result<Project> {
    ensure(
        bytes.len() <= MAX_PROJECT_BYTES,
        "Project exceeds byte limit",
    )?;
    let project: Project = serde_json::from_slice(bytes)?;
    project_valid(&project)?;
    Ok(project)
}
pub fn color(value: &str, theme: &Theme) -> Result<String> {
    let value = if let Some(key) = value.strip_prefix('@') {
        theme
            .colors
            .get(key)
            .ok_or_else(|| Error::invalid("Unknown theme color"))?
            .as_str()
    } else {
        value
    };
    ensure(
        security::literal_color(value),
        "Color must be a literal color or theme token",
    )?;
    Ok(value.into())
}
pub fn settings(settings: &Settings) -> Result<()> {
    ensure(
        (16..=4096).contains(&settings.width)
            && (16..=4096).contains(&settings.height)
            && u64::from(settings.width) * u64::from(settings.height) <= 8_847_360,
        "Resolution exceeds bounds",
    )?;
    ensure(
        settings.fps_denominator > 0
            && settings.fps >= settings.fps_denominator
            && u64::from(settings.fps) <= 120 * u64::from(settings.fps_denominator)
            && semwright_media_time::Rate::new(settings.fps, settings.fps_denominator)
                .is_ok_and(|r| r.num == settings.fps && r.den == settings.fps_denominator),
        "Frame rate must be reduced rational from 1 to 120",
    )?;
    if let Some(bg) = &settings.background {
        ensure(
            security::literal_color(bg),
            "Background must be a literal color",
        )?;
    }
    Ok(())
}
pub fn theme(theme: &Theme) -> Result<()> {
    ensure(
        security::font(&theme.font_family) && security::font(&theme.mono_family),
        "Invalid font family",
    )?;
    ensure(
        number(theme.font_size, 4.0, 512.0)
            && (100..=900).contains(&theme.font_weight)
            && number(theme.spacing, 0.0, 1024.0)
            && number(theme.line_width, 0.0, 64.0)
            && number(theme.radius, 0.0, 1024.0),
        "Theme numeric bounds exceeded",
    )?;
    ensure(
        theme.colors.len() <= 32
            && theme.colors.contains_key("ink")
            && theme.colors.contains_key("surface"),
        "Theme requires ink/surface and at most 32 colors",
    )?;
    for (key, value) in &theme.colors {
        ensure(
            security::identifier(key) && security::literal_color(value),
            "Invalid theme color",
        )?;
    }
    Ok(())
}
fn allows(kind: NodeKind, key: &str) -> bool {
    semantic::property(kind, key).is_some()
}

pub fn properties(node: &Node, theme: &Theme) -> Result<()> {
    let p = &node.properties;
    let object = serde_json::to_value(p)?;
    for key in object
        .as_object()
        .expect("properties serialize as object")
        .keys()
        .filter(|key| key.as_str() != "semantic")
    {
        ensure(
            allows(node.kind, key),
            "Property is not supported for this node kind",
        )?;
    }
    for (key, value) in &p.semantic {
        semantic::validate_value(node.kind, key, value, theme)?;
    }
    ensure(
        !(p.fill.is_some() && p.semantic.contains_key("fill_gradient")),
        "Fill color and gradient are mutually exclusive",
    )?;
    ensure(
        !(p.stroke.is_some() && p.semantic.contains_key("stroke_gradient")),
        "Stroke color and gradient are mutually exclusive",
    )?;
    ensure(
        !(p.line_height.is_some() && p.semantic.contains_key("line_height_value")),
        "Legacy line-height multiplier and exact line-height value are mutually exclusive",
    )?;
    for v in p.position.iter().flatten() {
        ensure(number(*v, -32768.0, 32768.0), "Position exceeds bounds")?;
    }
    for v in p.scale.iter().flatten() {
        ensure(number(*v, 0.001, 100.0), "Scale exceeds bounds")?;
    }
    if let Some(v) = &p.width {
        ensure(length(v, 16384.0), "Width exceeds bounds")?;
    }
    if let Some(v) = &p.height {
        ensure(length(v, 16384.0), "Height exceeds bounds")?;
    }
    if let Some(v) = &p.radius {
        ensure(
            radius(v, node.kind == NodeKind::Rect),
            "Radius exceeds bounds",
        )?;
    }
    if let Some(TextWrapValue::Keyword(v)) = &p.wrap {
        ensure(v == "pre", "Invalid text wrap mode")?;
    }
    for (v, min, max) in [
        (p.rotation, -36000.0, 36000.0),
        (p.opacity, 0.0, 1.0),
        (p.stroke_width, 0.0, 64.0),
        (p.font_size, 4.0, 512.0),
        (p.line_height, 0.1, 10.0),
        (p.letter_spacing, -100.0, 200.0),
        (p.start, 0.0, 1.0),
        (p.end, 0.0, 1.0),
        (p.arrow_size, 0.0, 256.0),
        (p.playback_rate, 0.1, 8.0),
        (p.zoom, 0.01, 100.0),
    ] {
        if let Some(v) = v {
            ensure(number(v, min, max), "Property numeric bounds exceeded")?;
        }
    }
    if let Some(v) = p.font_weight {
        ensure((100..=900).contains(&v), "Font weight exceeds bounds")?;
    }
    if let Some(v) = &p.font_family {
        ensure(security::font(v), "Invalid font family")?;
    }
    for v in [&p.fill, &p.stroke].into_iter().flatten() {
        color(v, theme)?;
    }
    if let Some(v) = &p.text {
        ensure(v.len() <= MAX_TEXT, "Text exceeds bounds")?;
    }
    if let Some(v) = &p.code {
        ensure(v.len() <= MAX_CODE, "Code text exceeds bounds")?;
    }
    if let Some(v) = &p.svg {
        security::validate_svg(v)?;
    }
    if let Some(v) = &p.latex {
        match v {
            LatexValue::Text(value) => security::validate_latex(value)?,
            LatexValue::Parts(parts) => {
                ensure(
                    (1..=128).contains(&parts.len()),
                    "LaTeX parts exceed bounds",
                )?;
                let total = parts.iter().try_fold(0usize, |total, value| {
                    security::validate_latex(value)?;
                    total
                        .checked_add(value.len())
                        .ok_or_else(|| Error::invalid("LaTeX size overflow"))
                })?;
                ensure(total <= 8192, "LaTeX exceeds bounds")?;
            }
        }
    }
    if let Some(v) = p.media_offset_ms {
        ensure(v <= MAX_PROJECT_MS, "Media offset exceeds bounds")?;
    }
    if let Some(points) = &p.points {
        ensure(
            (2..=512).contains(&points.len())
                && points
                    .iter()
                    .flatten()
                    .all(|v| number(*v, -32768.0, 32768.0)),
            "Invalid line points",
        )?;
    }
    if let Some(dash) = &p.dash {
        ensure(
            dash.len() <= 16 && dash.iter().all(|v| number(*v, 0.0, 1024.0)),
            "Invalid line dash",
        )?;
    }
    semwright_motion_authoring::validate_pixel_effects(&p.pixel_effects)
        .map_err(|e| Error::invalid(e.to_string()))?;
    ensure(
        p.pixel_effects.is_empty() || !matches!(node.kind, NodeKind::Camera | NodeKind::Knot),
        "Pixel effects require a drawable node",
    )?;
    ensure(p.filters.len() <= 16, "Too many node filters")?;
    for filter in &p.filters {
        let valid = match filter.kind {
            FilterKind::Invert | FilterKind::Sepia | FilterKind::Grayscale => {
                number(filter.value, 0.0, 1.0)
            }
            FilterKind::Brightness | FilterKind::Contrast | FilterKind::Saturate => {
                number(filter.value, 0.0, 10.0)
            }
            FilterKind::Hue => number(filter.value, -3600.0, 3600.0),
            FilterKind::Blur => number(filter.value, 0.0, 512.0),
        };
        ensure(valid, "Node filter exceeds bounds")?;
    }
    if let Some(l) = &p.layout {
        ensure(
            gap(&l.gap)
                && number(l.grow, 0.0, 100.0)
                && l.padding.iter().all(|v| number(*v, 0.0, 4096.0))
                && l.basis.as_ref().is_none_or(basis),
            "Layout exceeds bounds",
        )?;
    }
    if let Some(selection) = &p.selection {
        let lines = p
            .code
            .as_deref()
            .unwrap_or("")
            .split('\n')
            .collect::<Vec<_>>();
        match selection {
            CodeSelection::Lines { start, end } => ensure(
                start <= end && (*end as usize) < lines.len(),
                "Code line selection is out of range",
            )?,
            CodeSelection::Word {
                line,
                start,
                length,
            } => {
                let Some(text) = lines.get(*line as usize) else {
                    return Err(Error::invalid("Code line selection is out of range"));
                };
                ensure(
                    u64::from(*start) + u64::from(*length) <= text.chars().count() as u64,
                    "Code word selection is out of range",
                )?;
            }
            CodeSelection::Ranges { ranges } => {
                ensure(
                    (1..=128).contains(&ranges.len()),
                    "Code range selection exceeds bounds",
                )?;
                for [start, end] in ranges {
                    let [sl, sc] = *start;
                    let [el, ec] = *end;
                    let Some(start_line) = lines.get(sl as usize) else {
                        return Err(Error::invalid("Code range start is out of range"));
                    };
                    let Some(end_line) = lines.get(el as usize) else {
                        return Err(Error::invalid("Code range end is out of range"));
                    };
                    ensure((sl, sc) <= (el, ec), "Code range is reversed")?;
                    ensure(
                        sc as usize <= start_line.chars().count(),
                        "Code range start column is out of range",
                    )?;
                    ensure(
                        ec as usize <= end_line.chars().count(),
                        "Code range end column is out of range",
                    )?;
                }
            }
        }
    }
    Ok(())
}

pub fn animation_times(scene: &Scene, animation: &Animation) -> Result<(u64, u64)> {
    let base = if let Some(id) = &animation.at.cue {
        scene
            .cues
            .iter()
            .find(|c| &c.id == id)
            .ok_or_else(|| Error::invalid("Unknown animation cue"))?
            .time_ms
    } else {
        0
    };
    let start = i128::from(base) + i128::from(animation.at.offset_ms);
    ensure(
        start >= 0 && start <= i128::from(MAX_SCENE_MS),
        "Animation start exceeds bounds",
    )?;
    let duration = if let Some(id) = &animation.duration_cue {
        scene
            .cues
            .iter()
            .find(|c| &c.id == id)
            .ok_or_else(|| Error::invalid("Unknown duration cue"))?
            .duration_ms
    } else {
        animation.duration_ms
    };
    let end = u64::try_from(start)
        .expect("bounded start")
        .checked_add(duration)
        .ok_or_else(|| Error::invalid("Animation time overflow"))?;
    ensure(end <= scene.duration_ms, "Animation ends after the scene")?;
    Ok((start as u64, end))
}
fn animated_value(
    kind: NodeKind,
    property: &AnimatedProperty,
    value: &AnimatedValue,
    effects: &[PixelEffect],
    theme: &Theme,
) -> Result<()> {
    use AnimatedProperty::*;
    if let Semantic(name) = property {
        let descriptor = semantic::property(kind, name)
            .ok_or_else(|| Error::invalid("Unknown semantic animation property"))?;
        ensure(
            descriptor.storage == semantic::PropertyStorage::Semantic && descriptor.animatable,
            "Semantic property is not safely animatable",
        )?;
        let value = match value {
            AnimatedValue::Number(value) => SemanticValue::Number(*value),
            AnimatedValue::Vector(value) => SemanticValue::Vec2(*value),
            AnimatedValue::Text(value) => SemanticValue::Text(value.clone()),
        };
        return semantic::validate_value(kind, name, &value, theme);
    }
    match (property, value) {
        (Position, AnimatedValue::Vector(v)) => ensure(
            v.iter().all(|v| number(*v, -32768.0, 32768.0)),
            "Animated position exceeds bounds",
        ),
        (Scale, AnimatedValue::Vector(v)) => ensure(
            v.iter().all(|v| number(*v, 0.001, 100.0)),
            "Animated scale exceeds bounds",
        ),
        (Fill | Stroke, AnimatedValue::Text(s)) => color(s, theme).map(|_| ()),
        (Text, AnimatedValue::Text(s)) => {
            ensure(s.len() <= MAX_TEXT, "Animated text exceeds bounds")
        }
        (Code, AnimatedValue::Text(s)) => {
            ensure(s.len() <= MAX_CODE, "Animated code exceeds bounds")
        }
        (Opacity | LineStart | LineEnd, AnimatedValue::Number(v)) => {
            ensure(number(*v, 0.0, 1.0), "Animated progress exceeds bounds")
        }
        (Width | Height | Radius, AnimatedValue::Number(v)) => {
            ensure(number(*v, 0.0, 16384.0), "Animated size exceeds bounds")
        }
        (FontSize, AnimatedValue::Number(v)) => {
            ensure(number(*v, 4.0, 512.0), "Animated font size exceeds bounds")
        }
        (LetterSpacing, AnimatedValue::Number(v)) => {
            ensure(number(*v, -100.0, 200.0), "Animated spacing exceeds bounds")
        }
        (CameraZoom, AnimatedValue::Number(v)) => ensure(
            number(*v, 0.01, 100.0),
            "Animated camera zoom exceeds bounds",
        ),
        (X | Y, AnimatedValue::Number(v)) => ensure(
            number(*v, -32768.0, 32768.0),
            "Animated position exceeds bounds",
        ),
        (Rotation, AnimatedValue::Number(v)) => ensure(
            number(*v, -36000.0, 36000.0),
            "Animated rotation exceeds bounds",
        ),
        (CameraFocus, AnimatedValue::Text(s)) => {
            ensure(security::identifier(s), "Invalid camera focus target")
        }
        (Counter, AnimatedValue::Number(v)) => {
            ensure(number(*v, -1e9, 1e9), "Counter exceeds bounds")
        }
        (Semantic(_), _) => unreachable!("handled above"),
        (PixelEffect(target), AnimatedValue::Number(v)) => {
            semwright_motion_authoring::validate_pixel_effect_animation(
                effects,
                &target.effect,
                target.parameter,
                *v,
            )
            .map_err(|e| Error::invalid(e.to_string()))
        }
        _ => Err(Error::invalid("Animation value has the wrong type")),
    }
}
fn property_key(property: &AnimatedProperty) -> &str {
    use AnimatedProperty::*;
    match property {
        Position | X | Y | CameraFocus => "position",
        Scale => "scale",
        Rotation => "rotation",
        Opacity => "opacity",
        Fill => "fill",
        Stroke => "stroke",
        Width => "width",
        Height => "height",
        Radius => "radius",
        Text | Counter => "text",
        Code => "code",
        LineStart => "start",
        LineEnd => "end",
        FontSize => "font_size",
        LetterSpacing => "letter_spacing",
        CameraZoom => "zoom",
        Semantic(name) => name,
        PixelEffect(_) => "pixel_effects",
    }
}
fn conflicting(a: &AnimatedProperty, b: &AnimatedProperty) -> bool {
    use AnimatedProperty::*;
    match (a, b) {
        (X, Y) | (Y, X) => false,
        (PixelEffect(a), PixelEffect(b)) => a == b,
        _ => property_key(a) == property_key(b),
    }
}
pub fn animations(scene: &Scene, theme: &Theme) -> Result<()> {
    let mut intervals: Vec<(&Animation, u64, u64)> = Vec::new();
    for animation in &scene.animations {
        let node = scene
            .nodes
            .iter()
            .find(|n| n.id == animation.target)
            .ok_or_else(|| Error::invalid("Unknown animation target"))?;
        ensure(
            allows(node.kind, property_key(&animation.property)),
            "Animation property unsupported by target",
        )?;
        if animation.property == AnimatedProperty::CameraFocus {
            ensure(
                node.kind == NodeKind::Camera && animation.from.is_none(),
                "Camera focus requires a camera and has no from value",
            )?;
            if let AnimatedValue::Text(id) = &animation.to {
                ensure(
                    scene.nodes.iter().any(|n| &n.id == id),
                    "Unknown camera focus target",
                )?;
            }
        }
        let effects = &node.properties.pixel_effects;
        for value in animation.from.iter().chain(std::iter::once(&animation.to)) {
            animated_value(node.kind, &animation.property, value, effects, theme)?;
        }
        match animation.easing {
            Easing::CubicBezier(curve) => curve.validate(),
            Easing::Spring(spring) => spring.validate(),
            _ => Ok(()),
        }
        .map_err(|e| Error::invalid(e.to_string()))?;
        let (start, end) = animation_times(scene, animation)?;
        for (other, os, oe) in &intervals {
            ensure(
                !(other.target == animation.target
                    && conflicting(&other.property, &animation.property)
                    && ((start < *oe && *os < end)
                        || (start == end && start == *os && *os == *oe))),
                "Overlapping animations drive the same property",
            )?;
        }
        intervals.push((animation, start, end));
    }
    Ok(())
}

pub fn project_valid(project: &Project) -> Result<()> {
    crate::authoring::check_binding(project)?;
    ensure(
        project.schema_version == SCHEMA_VERSION && project.component_version == COMPONENT_VERSION,
        "Unsupported managed project version",
    )?;
    ensure(
        security::identifier(&project.id)
            && project.generation.len() == 32
            && project.generation.bytes().all(|b| b.is_ascii_hexdigit())
            && project.revision > 0,
        "Invalid project identity",
    )?;
    ensure(
        serde_json::to_vec(project)?.len() <= MAX_PROJECT_BYTES,
        "Project exceeds byte limit",
    )?;
    settings(&project.settings)?;
    theme(&project.theme)?;
    ensure(project.variables.len() <= 128, "Too many project variables")?;
    for (name, value) in &project.variables {
        ensure(security::identifier(name), "Invalid project variable name")?;
        let valid = match value {
            SemanticValue::Bool(_) => true,
            SemanticValue::Number(v) => number(*v, -1.0e12, 1.0e12),
            SemanticValue::Text(v) => v.len() <= MAX_TEXT && !v.chars().any(char::is_control),
            SemanticValue::Vec2(v) => v.iter().all(|x| number(*x, -32768.0, 32768.0)),
            SemanticValue::Spacing(v) => v.iter().all(|x| number(*x, -8192.0, 8192.0)),
            SemanticValue::NumberList(v) => {
                v.len() <= 512 && v.iter().all(|x| number(*x, -32768.0, 32768.0))
            }
            SemanticValue::Gradient(_) => false,
        };
        ensure(valid, "Invalid project variable value")?;
    }
    unique(project.scenes.iter().map(|s| s.id.as_str()), MAX_SCENES)?;
    unique(
        project
            .scenes
            .iter()
            .flat_map(|s| s.nodes.iter().map(|n| n.id.as_str())),
        MAX_NODES,
    )?;
    unique(
        project
            .scenes
            .iter()
            .flat_map(|s| s.animations.iter().map(|a| a.id.as_str())),
        MAX_ANIMATIONS,
    )?;
    unique(
        project
            .scenes
            .iter()
            .flat_map(|s| s.cues.iter().map(|c| c.id.as_str())),
        MAX_CUES,
    )?;
    unique(project.assets.iter().map(|a| a.id.as_str()), MAX_ASSETS)?;
    unique(project.audio.iter().map(|a| a.id.as_str()), 16)?;
    ensure(
        project
            .scenes
            .iter()
            .all(|s| (1..=MAX_SCENE_MS).contains(&s.duration_ms))
            && project.duration_ms() <= MAX_PROJECT_MS,
        "Project duration exceeds bounds",
    )?;
    for asset in &project.assets {
        security::relative_path(&asset.path)?;
        ensure(
            asset.path.starts_with("assets/")
                && security::digest(&asset.sha256)
                && asset.bytes > 0
                && asset.bytes <= MAX_ASSET_BYTES as u64,
            "Invalid asset metadata",
        )?;
        ensure(
            asset.provenance.as_ref().is_none_or(|s| s.len() <= 2048)
                && asset.license.as_ref().is_none_or(|s| s.len() <= 512),
            "Asset provenance exceeds bounds",
        )?;
        if let Some([w, h]) = asset.dimensions {
            ensure(
                w > 0
                    && h > 0
                    && w <= 4096
                    && h <= 4096
                    && u64::from(w) * u64::from(h) <= 8_847_360,
                "Asset dimensions exceed bounds",
            )?;
        }
        if let Some(ms) = asset.duration_ms {
            ensure(ms <= MAX_PROJECT_MS, "Asset duration exceeds bounds")?;
        }
    }
    for audio in &project.audio {
        ensure(
            project
                .assets
                .iter()
                .any(|a| a.id == audio.asset && a.kind == AssetKind::Audio)
                && number(audio.volume, 0.0, 1.0)
                && audio.offset_ms.unsigned_abs() <= MAX_PROJECT_MS,
            "Invalid audio track",
        )?;
    }
    for scene in &project.scenes {
        ensure(scene.name.len() <= 256, "Scene name exceeds bounds")?;
        if let Some(t) = &scene.transition {
            ensure(
                t.duration_ms <= scene.duration_ms && t.duration_ms <= 5000,
                "Transition duration exceeds bounds",
            )?;
            match t.kind {
                TransitionKind::ZoomIn | TransitionKind::ZoomOut => {
                    let area = t
                        .area
                        .ok_or_else(|| Error::invalid("Zoom transition requires an area"))?;
                    ensure(
                        area.iter().all(|v| v.is_finite())
                            && area[2] > 0.0
                            && area[3] > 0.0
                            && area[2] <= 32768.0
                            && area[3] <= 32768.0,
                        "Zoom transition area exceeds bounds",
                    )?;
                }
                _ => ensure(t.area.is_none(), "Only zoom transitions accept an area")?,
            }
        }
        let map = scene
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n))
            .collect::<BTreeMap<_, _>>();
        for node in &scene.nodes {
            ensure(node.name.len() <= 256, "Node name exceeds bounds")?;
            properties(node, &project.theme)?;
            let mut current = node;
            let mut seen = BTreeSet::new();
            while let Some(parent) = &current.parent {
                ensure(
                    seen.insert(parent.as_str()) && seen.len() <= 64,
                    "Node hierarchy contains a cycle or exceeds depth",
                )?;
                current = map
                    .get(parent.as_str())
                    .ok_or_else(|| Error::invalid("Unknown node parent"))?;
                ensure(
                    semantic::can_have_children(current.kind),
                    "Node kind cannot contain children",
                )?;
            }
            if node.kind == NodeKind::Knot {
                let parent = node.parent.as_deref().and_then(|id| map.get(id).copied());
                ensure(
                    parent.is_some_and(|p| p.kind == NodeKind::Spline),
                    "Knot must be a direct child of a Spline",
                )?;
            }
            if node.kind == NodeKind::Spline && node.properties.points.is_some() {
                ensure(
                    !scene.nodes.iter().any(|child| {
                        child.parent.as_deref() == Some(node.id.as_str())
                            && child.kind == NodeKind::Knot
                    }),
                    "Spline cannot mix fixed points with Knot children",
                )?;
            }
            if let Some(edge) = &node.properties.edge {
                ensure(
                    node.properties.points.is_none(),
                    "A diagram edge cannot also define fixed points",
                )?;
                let from = map
                    .get(edge.from.as_str())
                    .ok_or_else(|| Error::invalid("Unknown edge start"))?;
                let to = map
                    .get(edge.to.as_str())
                    .ok_or_else(|| Error::invalid("Unknown edge end"))?;
                ensure(
                    from.parent == node.parent && to.parent == node.parent,
                    "Diagram endpoints must share the edge's parent coordinate space",
                )?;
            }
            if let Some(id) = &node.properties.asset {
                let asset = project
                    .assets
                    .iter()
                    .find(|a| &a.id == id)
                    .ok_or_else(|| Error::invalid("Unknown asset reference"))?;
                let expected = match node.kind {
                    NodeKind::Image => AssetKind::Image,
                    NodeKind::Video => AssetKind::Video,
                    NodeKind::Svg => AssetKind::Svg,
                    _ => return Err(Error::invalid("Node does not support assets")),
                };
                ensure(asset.kind == expected, "Asset kind does not match node")?;
            }
            if matches!(node.kind, NodeKind::Image | NodeKind::Video) {
                ensure(
                    node.properties.asset.is_some(),
                    "Media node requires an asset",
                )?;
            }
            if node.kind == NodeKind::Svg {
                ensure(
                    node.properties.svg.is_some() ^ node.properties.asset.is_some(),
                    "SVG requires exactly one inline or local source",
                )?;
            }
        }
        let mut names = BTreeSet::new();
        for cue in &scene.cues {
            ensure(
                !cue.name.is_empty()
                    && cue.name.len() <= 128
                    && names.insert(&cue.name)
                    && cue.time_ms <= scene.duration_ms
                    && cue.duration_ms <= scene.duration_ms - cue.time_ms,
                "Invalid, duplicate or out-of-range cue",
            )?;
        }
        animations(scene, &project.theme)?;
    }
    Ok(())
}

/// Round half up using integer arithmetic; no cumulative float drift.
pub fn ms_to_frames(ms: u64, fps: u32) -> Result<u64> {
    ensure((1..=120).contains(&fps), "Invalid integer FPS")?;
    u64::try_from((u128::from(ms) * u128::from(fps) + 500) / 1000)
        .map_err(|_| Error::invalid("Frame conversion overflow"))
}
pub fn seconds(ms: u64) -> String {
    format!("{}.{:03}", ms / 1000, ms % 1000)
}
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RenderPlan {
    pub renderer: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    #[serde(
        default = "default_render_den",
        skip_serializing_if = "render_den_is_one"
    )]
    pub fps_denominator: u32,
    pub first_frame: u64,
    pub end_frame_exclusive: u64,
    pub frame_count: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_pixel_observation_frames: Vec<u64>,
    pub project_duration_ms: u64,
    pub alpha: bool,
    pub color_space: ColorSpace,
    pub timeout_ms: u64,
}
pub fn render_plan(project: &Project, profile: &RenderProfile) -> Result<RenderPlan> {
    project_valid(project)?;
    let (n, d) = profile.scale.ratio();
    let width = project.settings.width * n / d;
    let height = project.settings.height * n / d;
    let duration = crate::authoring::frame_count(project)?;
    ensure(
        (project.settings.width * n).is_multiple_of(d)
            && (project.settings.height * n).is_multiple_of(d)
            && width > 0
            && height > 0
            && width <= 4096
            && height <= 4096
            && u64::from(width) * u64::from(height) <= 8_847_360,
        "Scaled render resolution exceeds bounds",
    )?;
    ensure(
        profile.first_frame < profile.end_frame_exclusive
            && profile.end_frame_exclusive <= duration
            && profile.end_frame_exclusive - profile.first_frame <= MAX_FRAMES,
        "Invalid render frame range",
    )?;
    if project.authoring.is_some() {
        ensure(
            profile.first_frame == 0,
            "Authoring renders must replay from frame zero until checkpoint/seek equivalence is independently proven",
        )?;
    }
    if !profile.text_pixel_observation_frames.is_empty() {
        ensure(
            project.authoring.is_some()
                && u64::from(width) * u64::from(height) <= 1920 * 1080
                && profile.text_pixel_observation_frames.len() <= 7
                && profile.text_pixel_observation_frames.iter().all(|frame| {
                    (profile.first_frame..profile.end_frame_exclusive).contains(frame)
                })
                && profile
                    .text_pixel_observation_frames
                    .windows(2)
                    .all(|pair| pair[0] < pair[1]),
            "Native text pixel sample roster requires bounded authoring frames",
        )?;
    }
    ensure(
        (1000..=300_000).contains(&profile.timeout_ms),
        "Render timeout exceeds bounds",
    )?;
    Ok(RenderPlan {
        renderer: "bundled_browser_v1".into(),
        width,
        height,
        fps: project.settings.fps,
        fps_denominator: project.settings.fps_denominator,
        first_frame: profile.first_frame,
        end_frame_exclusive: profile.end_frame_exclusive,
        frame_count: profile.end_frame_exclusive - profile.first_frame,
        text_pixel_observation_frames: profile.text_pixel_observation_frames.clone(),
        project_duration_ms: project.duration_ms(),
        alpha: profile.transparent || project.settings.background.is_none(),
        color_space: project.settings.color_space,
        timeout_ms: profile.timeout_ms,
    })
}

fn default_render_den() -> u32 {
    1
}
fn render_den_is_one(v: &u32) -> bool {
    *v == 1
}
