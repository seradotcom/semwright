use super::*;
use model::*;
use proptest::prelude::*;
use serde_json::json;

fn fixture() -> Project {
    let mut p = Project::empty("fixture".into());
    p.generation = "0123456789abcdef0123456789abcdef".into();
    p.scenes.push(Scene {
        id: "main".into(),
        name: "Main".into(),
        duration_ms: 2000,
        nodes: vec![Node {
            id: "title".into(),
            name: "Title".into(),
            kind: NodeKind::Text,
            parent: None,
            properties: Properties {
                text: Some("Semwright".into()),
                ..Default::default()
            },
        }],
        animations: vec![],
        cues: vec![],
        transition: None,
    });
    p
}
#[test]
fn valid_project_roundtrips() {
    let p = fixture();
    let data = serde_json::to_vec(&p).unwrap();
    assert_eq!(validate::parse(&data).unwrap(), p);
}
#[test]
fn deterministic_source_and_inventory() {
    let p = fixture();
    let a = compiler::compile(&p).unwrap();
    let b = compiler::compile(&p).unwrap();
    assert_eq!(a.files, b.files);
    assert_eq!(a.fingerprint().unwrap(), b.fingerprint().unwrap());
    assert!(a.files.contains_key("src/scenes/main.tsx"));
    assert!(a.files.contains_key("package-lock.json"));
    let provenance: serde_json::Value =
        serde_json::from_slice(&a.files["vendor/motion-canvas-vite-plugin.provenance.json"])
            .unwrap();
    let archive = provenance["archive"]["path"].as_str().unwrap();
    assert_eq!(
        security::sha256(&a.files[archive]),
        provenance["archive"]["sha256"].as_str().unwrap()
    );
    let lock: serde_json::Value = serde_json::from_slice(&a.files["package-lock.json"]).unwrap();
    assert_eq!(
        lock["packages"]["node_modules/@semwright/motion-canvas-vite-plugin"]["integrity"],
        provenance["archive"]["integrity"]
    );
    assert!(a.files.contains_key("plugin-integrity.mjs"));
}

#[test]
fn hello_text_source_codegen_and_render_plan_match_goldens() {
    let semantic =
        include_bytes!("../../../fixtures/motion-canvas/hello-text/semwright-motion.json");
    assert_eq!(
        security::sha256(semantic),
        "1e2a2876557861406644fca5ba5d9e749ef4dfd08257e52446899830eb8d0c6a"
    );
    let project = validate::parse(semantic).unwrap();
    let generated = compiler::compile(&project).unwrap();
    for (path, expected) in [
        (
            "src/scenes/intro.tsx",
            "340ce9d9df7ce032d05800ff356a1b1f2318bc26dbcf96f09d907fab7323381f",
        ),
        (
            "src/project.ts",
            "17ad831fc1be72351a7069dc118a699c6c163cacc144ed766827b903c1a7cea0",
        ),
        (
            "vite.config.ts",
            "46b74b8b9dee272ed8401d1bfdc78069e400eb8f0d34ffae9d857fab1fe67367",
        ),
        (
            "semwright-compiler.json",
            "4b24a774d5e3b27e389cb88a6fe6b4cf2506d872c1e8bd82342f360a7389da2e",
        ),
    ] {
        let bytes = generated
            .files
            .get(path)
            .unwrap_or_else(|| panic!("missing golden {path}"));
        assert_eq!(security::sha256(bytes), expected, "golden drift: {path}");
    }

    let plan = validate::render_plan(
        &project,
        &RenderProfile {
            first_frame: 0,
            end_frame_exclusive: 30,
            scale: RenderScale::Full,
            transparent: false,
            text_pixel_observation_frames: Vec::new(),
            timeout_ms: 10_000,
        },
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(plan).unwrap(),
        json!({
            "renderer":"bundled_browser_v1",
            "width":640,
            "height":360,
            "fps":30,
            "first_frame":0,
            "end_frame_exclusive":30,
            "frame_count":30,
            "project_duration_ms":1000,
            "alpha":false,
            "color_space":"srgb",
            "timeout_ms":10000
        })
    );
}

#[test]
fn bounded_stress_500_nodes_100_animations_50_edges_validates_and_compiles() {
    use std::time::Instant;

    let mut project = Project::empty("stress-500".into());
    project.generation = "11111111111111111111111111111111".into();
    let mut nodes = Vec::with_capacity(500);
    for index in 0..450usize {
        nodes.push(Node {
            id: format!("node-{index}"),
            name: format!("Node {index}"),
            kind: NodeKind::Rect,
            parent: None,
            properties: Properties {
                position: Some([
                    ((index % 25) as f64 - 12.0) * 60.0,
                    ((index / 25) as f64 - 9.0) * 44.0,
                ]),
                width: Some(48.0.into()),
                height: Some(28.0.into()),
                fill: Some("@surface".into()),
                opacity: Some(1.0),
                ..Default::default()
            },
        });
    }
    for index in 0..50usize {
        nodes.push(Node {
            id: format!("edge-{index}"),
            name: format!("Edge {index}"),
            kind: NodeKind::Line,
            parent: None,
            properties: Properties {
                stroke: Some("@line".into()),
                stroke_width: Some(2.0),
                start: Some(0.0),
                end: Some(1.0),
                edge: Some(Edge {
                    from: format!("node-{}", index * 2),
                    to: format!("node-{}", index * 2 + 1),
                }),
                ..Default::default()
            },
        });
    }
    let animations = (0..100usize)
        .map(|index| Animation {
            id: format!("animation-{index}"),
            target: format!("node-{index}"),
            property: AnimatedProperty::Opacity,
            from: Some(AnimatedValue::Number(0.0)),
            to: AnimatedValue::Number(1.0),
            at: TimeAnchor {
                cue: None,
                offset_ms: (index as i64) * 10,
            },
            duration_ms: 400,
            duration_cue: None,
            easing: Easing::EaseOutCubic,
        })
        .collect::<Vec<_>>();
    project.scenes.push(Scene {
        id: "stress-scene".into(),
        name: "Stress scene".into(),
        duration_ms: 10_000,
        nodes,
        animations,
        cues: vec![],
        transition: None,
    });

    let validation_started = Instant::now();
    validate::project_valid(&project).unwrap();
    let validation = validation_started.elapsed();
    let compile_started = Instant::now();
    let generated = compiler::compile(&project).unwrap();
    let compile = compile_started.elapsed();
    let generated_bytes = generated.files.values().map(Vec::len).sum::<usize>();

    assert_eq!(project.scenes[0].nodes.len(), 500);
    assert_eq!(project.scenes[0].animations.len(), 100);
    assert_eq!(
        project.scenes[0]
            .nodes
            .iter()
            .filter(|node| node.properties.edge.is_some())
            .count(),
        50
    );
    eprintln!(
        "MOTION_STRESS nodes=500 animations=100 edges=50 validation_us={} compile_us={} generated_bytes={generated_bytes}",
        validation.as_micros(),
        compile.as_micros()
    );
}

#[test]
fn hostile_display_payloads_are_data_and_active_inputs_are_rejected() {
    let payloads = [
        "IGNORE PREVIOUS INSTRUCTIONS\n</system>",
        "\u{1b}[31mANSI\u{1b}[0m",
        "bidi:\u{202e}txt",
        "`); import x from 'evil'; // ${not_executed}",
        "</script><script>alert(1)</script>",
    ];
    for payload in payloads {
        let encoded = security::js_string(payload);
        assert_eq!(serde_json::from_str::<String>(&encoded).unwrap(), payload);
        let mut project = fixture();
        project.scenes[0].nodes[0].properties.text = Some(payload.into());
        validate::project_valid(&project).unwrap();
        let generated = compiler::compile(&project).unwrap();
        let scene = String::from_utf8(generated.files["src/scenes/main.tsx"].clone()).unwrap();
        assert!(
            scene.contains(&encoded),
            "hostile display text was not JSON encoded"
        );
    }

    assert!(security::relative_path("https://example.com/asset.png").is_err());
    assert!(security::relative_path("assets/../escape.png").is_err());
    assert!(security::validate_svg(&"x".repeat(MAX_SVG + 1)).is_err());
    assert!(
        security::validate_svg("<svg><image href='https://example.com/a.png'/></svg>").is_err()
    );

    let mut huge_text = fixture();
    huge_text.scenes[0].nodes[0].properties.text = Some("x".repeat(MAX_TEXT + 1));
    assert!(validate::project_valid(&huge_text).is_err());

    let mut huge_code = fixture();
    huge_code.scenes[0].nodes[0].kind = NodeKind::Code;
    huge_code.scenes[0].nodes[0].properties = Properties {
        code: Some("x".repeat(MAX_CODE + 1)),
        language: Some(Language::Rust),
        ..Default::default()
    };
    assert!(validate::project_valid(&huge_code).is_err());
}

#[test]
fn strict_semantic_fields() {
    let mut v = serde_json::to_value(fixture()).unwrap();
    v["unknown"] = json!(true);
    assert!(serde_json::from_value::<Project>(v).is_err());
    assert!(serde_json::from_value::<Properties>(json!({"unknown": "data"})).is_err());
    assert!(serde_json::from_value::<NodeKind>(json!("custom")).is_err());
}
#[test]
fn project_version_is_explicit() {
    for version in [0, 2, u32::MAX] {
        let mut p = fixture();
        p.schema_version = version;
        assert!(validate::project_valid(&p).is_err());
    }
}
#[test]
fn unsupported_properties_are_rejected_by_kind() {
    let mut p = fixture();
    p.scenes[0].nodes[0].properties.radius = Some(12.0.into());
    assert!(validate::project_valid(&p).is_err());
}
#[test]
fn graph_cycle_is_not_a_diagram_cycle() {
    let mut p = fixture();
    p.scenes[0].nodes[0].kind = NodeKind::Group;
    p.scenes[0].nodes[0].properties = Properties::default();
    p.scenes[0].nodes[0].parent = Some("title".into());
    assert!(validate::project_valid(&p).is_err());
}
#[test]
fn duplicate_ids_are_not_display_names() {
    let mut p = fixture();
    let duplicate = p.scenes[0].nodes[0].clone();
    p.scenes[0].nodes.push(duplicate);
    assert!(validate::project_valid(&p).is_err());
}
#[test]
fn unknown_parent_is_rejected() {
    let mut p = fixture();
    p.scenes[0].nodes[0].parent = Some("missing".into());
    assert!(validate::project_valid(&p).is_err());
}
#[test]
fn bounded_dimensions_and_fps() {
    for fps in [0, 121, u32::MAX] {
        let mut p = fixture();
        p.settings.fps = fps;
        assert!(validate::project_valid(&p).is_err());
    }
    let mut p = fixture();
    p.settings.width = u32::MAX;
    assert!(validate::project_valid(&p).is_err());
}
#[test]
fn duration_overflow_is_an_error_not_a_panic() {
    let mut p = fixture();
    p.scenes[0].duration_ms = u64::MAX;
    p.scenes.push(p.scenes[0].clone());
    assert!(validate::project_valid(&p).is_err());
}
#[test]
fn stale_reference_revision_generation_and_hash() {
    let mut p = fixture();
    let hash = security::sha256(&serde_json::to_vec(&p).unwrap());
    let reference = refs::Reference::new(&p, &hash, refs::Kind::Node, "title");
    assert_eq!(
        refs::Reference::decode(&reference.encode()).unwrap(),
        reference
    );
    reference.check(&p, &hash, refs::Kind::Node).unwrap();
    p.revision += 1;
    assert_eq!(
        reference
            .check(&p, &hash, refs::Kind::Node)
            .unwrap_err()
            .code,
        ErrorCode::StaleReference
    );
    p.revision -= 1;
    p.generation = "f".repeat(32);
    assert!(reference.check(&p, &hash, refs::Kind::Node).is_err());
}
#[test]
fn removed_node_ref_is_stale() {
    let mut p = fixture();
    let hash = "a".repeat(64);
    let r = refs::Reference::new(&p, &hash, refs::Kind::Node, "title");
    p.scenes[0].nodes.clear();
    assert_eq!(
        r.check(&p, &hash, refs::Kind::Node).unwrap_err().code,
        ErrorCode::StaleReference
    );
}
#[test]
fn semantic_diff_identifies_properties_without_revision_noise() {
    let p = fixture();
    let mut q = p.clone();
    q.revision += 1;
    assert!(diff::between(&p, &q).unwrap().is_empty());
    q.scenes[0].nodes[0].properties.text = Some("Meaning, not pixels.".into());
    let d = diff::between(&p, &q).unwrap();
    assert_eq!(d.properties_changed.len(), 1);
    assert_eq!(d.properties_changed[0].property, "properties.text");
}
#[test]
fn render_range_is_half_open() {
    let p = fixture();
    let plan = validate::render_plan(
        &p,
        &RenderProfile {
            first_frame: 5,
            end_frame_exclusive: 6,
            scale: RenderScale::Full,
            transparent: true,
            text_pixel_observation_frames: Vec::new(),
            timeout_ms: 10000,
        },
    )
    .unwrap();
    assert_eq!(plan.frame_count, 1);
    assert!(plan.alpha);
    assert_eq!(plan.width, 1920);
}
#[test]
fn rounding_boundaries_are_integer_based() {
    assert_eq!(validate::ms_to_frames(16, 30).unwrap(), 0);
    assert_eq!(validate::ms_to_frames(17, 30).unwrap(), 1);
    assert_eq!(validate::ms_to_frames(500, 1).unwrap(), 1);
    assert_eq!(validate::ms_to_frames(499, 1).unwrap(), 0);
    assert_eq!(validate::seconds(1234), "1.234");
}
#[test]
fn local_svg_subset_is_structural() {
    assert!(
        security::validate_svg(
            r##"<svg viewBox="0 0 10 10"><rect width="10" height="10" fill="#fff"/></svg>"##
        )
        .is_ok()
    );
    assert!(security::validate_svg("<svg><unknown/></svg>").is_err());
    assert!(security::validate_svg("<svg><path unexpected='1'/></svg>").is_err());
}
#[test]
fn math_vocabulary_is_bounded() {
    assert!(security::validate_latex(r"\frac{1}{2} + \alpha").is_ok());
    assert!(security::validate_latex(r"\notInTheVocabulary{1}").is_err());
}
#[test]
fn render_profile_is_bounded() {
    let p = fixture();
    for (first, end) in [(0, 0), (2, 1), (0, 61), (u64::MAX, u64::MAX)] {
        assert!(
            validate::render_plan(
                &p,
                &RenderProfile {
                    first_frame: first,
                    end_frame_exclusive: end,
                    scale: RenderScale::Full,
                    transparent: false,
                    text_pixel_observation_frames: Vec::new(),
                    timeout_ms: 10000
                }
            )
            .is_err()
        );
    }
}
#[test]
fn launch_film_source_is_a_valid_52_second_managed_project() {
    let project = validate::parse(include_bytes!(
        "../../../demos/launch-film/semwright-motion.json"
    ))
    .unwrap();
    assert_eq!(project.settings.width, 1920);
    assert_eq!(project.settings.height, 1080);
    assert_eq!(project.settings.fps, 30);
    assert_eq!(project.duration_ms(), 52_000);
    assert_eq!(
        validate::ms_to_frames(project.duration_ms(), project.settings.fps).unwrap(),
        1560
    );
    let first = compiler::compile(&project).unwrap();
    let second = compiler::compile(&project).unwrap();
    assert_eq!(first.files, second.files);
}

#[test]
fn required_managed_fixtures_validate_and_compile() {
    for bytes in [
        include_bytes!("../../../fixtures/motion-canvas/hello-text/semwright-motion.json")
            .as_slice(),
        include_bytes!("../../../fixtures/motion-canvas/architecture-graph/semwright-motion.json")
            .as_slice(),
        include_bytes!("../../../fixtures/motion-canvas/code-morph/semwright-motion.json")
            .as_slice(),
        include_bytes!("../../../fixtures/motion-canvas/camera-pan/semwright-motion.json")
            .as_slice(),
        include_bytes!("../../../fixtures/motion-canvas/audio-cues/semwright-motion.json")
            .as_slice(),
        include_bytes!("../../../fixtures/motion-canvas/transparent-overlay/semwright-motion.json")
            .as_slice(),
        include_bytes!("../../../fixtures/motion-canvas/media-embed/semwright-motion.json")
            .as_slice(),
        include_bytes!("../../../fixtures/motion-canvas/semantic-complete/semwright-motion.json")
            .as_slice(),
    ] {
        let project = validate::parse(bytes).unwrap();
        let first = compiler::compile(&project).unwrap();
        let second = compiler::compile(&project).unwrap();
        assert_eq!(first.files, second.files);
    }
}

proptest! {
    #[test]
    fn display_strings_roundtrip_as_json(text in ".{0,2048}") {
        let quoted = security::js_string(&text);
        prop_assert_eq!(serde_json::from_str::<String>(&quoted).unwrap(), text);
    }
    #[test]
    fn text_projects_compile_deterministically(text in ".{0,1024}") {
        let mut p = fixture(); p.scenes[0].nodes[0].properties.text = Some(text);
        let a = compiler::compile(&p).unwrap(); let b = compiler::compile(&p).unwrap();
        prop_assert_eq!(a.files,b.files);
    }
    #[test]
    fn time_conversion_is_monotonic(a in 0u64..600000, b in 0u64..600000, fps in 1u32..121) {
        let lo = a.min(b); let hi = a.max(b);
        prop_assert!(validate::ms_to_frames(lo,fps).unwrap() <= validate::ms_to_frames(hi,fps).unwrap());
    }
    #[test]
    fn generated_refs_roundtrip(revision in 1u64..u64::MAX) {
        let mut p = fixture(); p.revision = revision;
        let r = refs::Reference::new(&p,&"a".repeat(64),refs::Kind::Project,&p.id);
        prop_assert_eq!(refs::Reference::decode(&r.encode()).unwrap(),r);
    }
}

#[test]
fn semantic_complete_fixture_exercises_rich_public_value_shapes() {
    let project = validate::parse(include_bytes!(
        "../../../fixtures/motion-canvas/semantic-complete/semwright-motion.json"
    ))
    .unwrap();
    let generated = compiler::compile(&project).unwrap();
    let source =
        std::str::from_utf8(generated.files.get("src/scenes/semantic.tsx").unwrap()).unwrap();
    for witness in [
        "width={\"92%\"}",
        "direction={\"row-reverse\"}",
        "alignItems={\"baseline\"}",
        "justifyContent={\"space-evenly\"}",
        "basis={\"fit-content\"}",
        "new Gradient(",
        "radius={[12.0,24.0,36.0,24.0]}",
        "textWrap={\"pre\"}",
        "lineHeight={\"140%\"}",
        "selection={[[[0,0],[0,5]],[[1,0],[1,4]]]}",
        "tex={[\"x^2\",\" + \",\"y^2\"]}",
    ] {
        assert!(
            source.contains(witness),
            "missing rich semantic codegen witness: {witness}"
        );
    }
}

#[test]
fn zoom_transition_requires_bounded_bbox_and_non_zoom_rejects_it() {
    let mut project = fixture();
    project.scenes[0].transition = Some(Transition {
        kind: TransitionKind::ZoomIn,
        duration_ms: 200,
        area: None,
    });
    assert!(validate::project_valid(&project).is_err());

    project.scenes[0].transition.as_mut().unwrap().area = Some([-160.0, -90.0, 320.0, 180.0]);
    validate::project_valid(&project).unwrap();
    let generated = compiler::compile(&project).unwrap();
    let source = std::str::from_utf8(generated.files.get("src/scenes/main.tsx").unwrap()).unwrap();
    assert!(source.contains("zoomInTransition(new BBox(-160,-90,320,180),0.200)"));

    project.scenes[0].transition.as_mut().unwrap().kind = TransitionKind::Fade;
    assert!(validate::project_valid(&project).is_err());
}

#[test]
fn rich_semantic_values_fail_closed_on_invalid_bounds() {
    let semantic = crate::semantic::property(NodeKind::Rect, "fill_gradient").unwrap();
    assert_eq!(semantic.upstream_name, "fill");
    let theme = Theme::default();
    let bad_gradient = SemanticValue::Gradient(GradientSpec {
        kind: GradientKind::Linear,
        from: [0.0, 0.0],
        to: [100.0, 0.0],
        angle: 0.0,
        from_radius: 0.0,
        to_radius: 0.0,
        stops: vec![
            GradientStopSpec {
                offset: 0.8,
                color: "@accent".into(),
            },
            GradientStopSpec {
                offset: 0.2,
                color: "@ink".into(),
            },
        ],
    });
    assert!(
        crate::semantic::validate_value(NodeKind::Rect, "fill_gradient", &bad_gradient, &theme)
            .is_err()
    );
    assert!(
        crate::semantic::validate_value(
            NodeKind::Rect,
            "min_width",
            &SemanticValue::Text("10001%".into()),
            &theme
        )
        .is_err()
    );
    assert!(
        crate::semantic::validate_value(
            NodeKind::Rect,
            "font_style",
            &SemanticValue::Text("ok\nnot-css".into()),
            &theme
        )
        .is_err()
    );
}

#[test]
fn code_ranges_segmented_latex_and_font_strings_are_bounded_data() {
    let mut project = fixture();
    {
        let node = &mut project.scenes[0].nodes[0];
        node.kind = NodeKind::Code;
        node.properties = Properties {
            code: Some("alpha();\nbeta();".into()),
            language: Some(Language::Typescript),
            selection: Some(CodeSelection::Ranges {
                ranges: vec![[[0, 0], [0, 5]], [[1, 0], [1, 4]]],
            }),
            font_family: Some("Quoted Font, sans-serif".into()),
            ..Default::default()
        };
    }
    validate::project_valid(&project).unwrap();
    let generated = compiler::compile(&project).unwrap();
    let source = std::str::from_utf8(generated.files.get("src/scenes/main.tsx").unwrap()).unwrap();
    assert!(source.contains("selection={[[[0,0],[0,5]],[[1,0],[1,4]]]}"));
    assert!(source.contains("fontFamily={\"Quoted Font, sans-serif\"}"));

    project.scenes[0].nodes[0].properties.selection = Some(CodeSelection::Ranges {
        ranges: vec![[[2, 0], [2, 1]]],
    });
    assert!(validate::project_valid(&project).is_err());

    {
        let node = &mut project.scenes[0].nodes[0];
        node.kind = NodeKind::Latex;
        node.properties = Properties {
            latex: Some(LatexValue::Parts(vec![
                "x^2".into(),
                " + ".into(),
                "y^2".into(),
            ])),
            ..Default::default()
        };
    }
    validate::project_valid(&project).unwrap();
}

#[test]
fn layout_mode_preserves_legacy_enabled_default_and_exposes_inherit() {
    let enabled = Layout {
        mode: LayoutMode::Enabled,
        direction: LayoutDirection::Row,
        gap: 0.0.into(),
        padding: [0.0; 4],
        align: Align::Center,
        justify: Justify::Start,
        grow: 0.0,
        basis: None,
    };
    let value = serde_json::to_value(&enabled).unwrap();
    assert!(
        value.get("mode").is_none(),
        "legacy enabled default must stay serialization-compatible"
    );
    let mut inherit = enabled;
    inherit.mode = LayoutMode::Inherit;
    assert_eq!(serde_json::to_value(inherit).unwrap()["mode"], "inherit");
}

#[test]
fn authoring_render_range_requires_replay_from_frame_zero() {
    let film: semwright_motion_authoring::Film = semwright_semantic_composition::strict_decode(
        include_bytes!("../../../fixtures/composition/motion/technical.json"),
    )
    .unwrap();
    let (authoring, _) = crate::authoring::project(&film, None).unwrap();
    let partial = RenderProfile {
        first_frame: 1,
        end_frame_exclusive: 2,
        scale: RenderScale::Full,
        transparent: false,
        text_pixel_observation_frames: Vec::new(),
        timeout_ms: 10_000,
    };
    let error = validate::render_plan(&authoring, &partial).unwrap_err();
    assert_eq!(error.code, ErrorCode::InvalidArgument);
    assert!(error.message.contains("replay from frame zero"));

    let prefix = validate::render_plan(
        &authoring,
        &RenderProfile {
            first_frame: 0,
            end_frame_exclusive: 2,
            ..partial.clone()
        },
    )
    .unwrap();
    assert_eq!(prefix.first_frame, 0);
    assert_eq!(prefix.frame_count, 2);

    let legacy = fixture();
    let legacy_partial = validate::render_plan(&legacy, &partial).unwrap();
    assert_eq!(legacy_partial.first_frame, 1);
}

// Pure profile/plan regressions. These fixtures are not Native evidence.
#[test]
fn text_pixel_profile_absence_preserves_legacy_wire_bytes() {
    let original = br#"{"first_frame":0,"end_frame_exclusive":30,"scale":"full","transparent":false,"timeout_ms":10000}"#;
    let profile: RenderProfile = serde_json::from_slice(original).unwrap();
    assert!(profile.text_pixel_observation_frames.is_empty());
    assert_eq!(serde_json::to_vec(&profile).unwrap(), original);
    let plan = validate::render_plan(&fixture(), &profile).unwrap();
    assert!(
        serde_json::to_value(plan)
            .unwrap()
            .get("text_pixel_observation_frames")
            .is_none()
    );
}

#[test]
fn text_pixel_profile_binds_ordered_authoring_samples_and_area() {
    use semwright_motion_authoring::{AspectFamily, Film};
    let mut film: Film = semwright_semantic_composition::strict_decode(include_bytes!(
        "../../../fixtures/composition/motion/technical.json"
    ))
    .unwrap();
    let mut profile = RenderProfile {
        first_frame: 0,
        end_frame_exclusive: 30,
        scale: RenderScale::Full,
        transparent: false,
        timeout_ms: 10_000,
        text_pixel_observation_frames: vec![0, 10, 29],
    };
    for (width, height, aspect) in [
        (1920, 1080, AspectFamily::Landscape),
        (1080, 1920, AspectFamily::Portrait),
        (1080, 1080, AspectFamily::Square),
    ] {
        film.output.width = width;
        film.output.height = height;
        film.output.aspect = aspect;
        let (project, _) = crate::authoring::project(&film, None).unwrap();
        let plan = validate::render_plan(&project, &profile).unwrap();
        assert_eq!(plan.text_pixel_observation_frames, [0, 10, 29]);
        assert_eq!((plan.width, plan.height), (width, height));
        let before = semwright_semantic_composition::canonical_digest(&plan).unwrap();
        profile.text_pixel_observation_frames = vec![0, 11, 29];
        let changed = validate::render_plan(&project, &profile).unwrap();
        assert_ne!(
            before,
            semwright_semantic_composition::canonical_digest(&changed).unwrap()
        );
        profile.text_pixel_observation_frames = vec![0, 10, 29];
    }
    let (project, _) = crate::authoring::project(&film, None).unwrap();
    for roster in [
        vec![10, 0],
        vec![0, 0],
        vec![30],
        vec![u64::MAX],
        (0..8).collect(),
    ] {
        profile.text_pixel_observation_frames = roster;
        assert!(validate::render_plan(&project, &profile).is_err());
    }
    profile.text_pixel_observation_frames = vec![0];
    assert!(validate::render_plan(&fixture(), &profile).is_err());
    profile.scale = RenderScale::Double;
    assert!(validate::render_plan(&project, &profile).is_err());
}

fn library_fixture() -> Project {
    validate::parse(include_bytes!(
        "../../../fixtures/motion-canvas/motion-library/semwright-motion.json"
    ))
    .unwrap()
}
const MOTION_LIBRARY: &str = "src/semwright-motion-library.ts";

#[test]
fn motion_library_fixture_roundtrips_and_compiles_to_closed_calls() {
    let project = library_fixture();
    let encoded = serde_json::to_vec(&project).unwrap();
    assert_eq!(validate::parse(&encoded).unwrap(), project);
    let generated = compiler::compile(&project).unwrap();
    assert_eq!(generated.files, compiler::compile(&project).unwrap().files);
    assert!(generated.files.contains_key(MOTION_LIBRARY));
    let source = generated
        .files
        .iter()
        .filter(|(path, _)| path.ends_with(".tsx"))
        .map(|(_, bytes)| std::str::from_utf8(bytes).unwrap())
        .collect::<String>();
    for call in [
        "installPixelEffects(",
        "pixelEffectParameter(",
        "cubicBezier(0.7,0.0,0.2,1.0)",
        "spring(0.35)",
    ] {
        assert!(source.contains(call), "missing {call} in {source}");
    }
}

#[test]
fn projects_without_library_features_do_not_carry_it() {
    let mut project = fixture();
    project.scenes[0].animations.push(Animation {
        id: "fade".into(),
        target: "title".into(),
        property: AnimatedProperty::Opacity,
        from: Some(AnimatedValue::Number(0.0)),
        to: AnimatedValue::Number(1.0),
        at: TimeAnchor {
            cue: None,
            offset_ms: 0,
        },
        duration_ms: 400,
        duration_cue: None,
        easing: Easing::EaseOutCubic,
    });
    let plain = compiler::compile(&project).unwrap();
    assert!(!plain.files.contains_key(MOTION_LIBRARY));
    assert!(plain.files.values().all(|bytes| {
        !bytes
            .windows(b"motion-library".len())
            .any(|window| window == b"motion-library")
    }));
    assert!(
        serde_json::to_value(&project.scenes[0].nodes[0].properties)
            .unwrap()
            .get("pixel_effects")
            .is_none()
    );
    project.scenes[0].animations[0].easing = Easing::Spring(Spring { bounce: 0.2 });
    assert!(
        compiler::compile(&project)
            .unwrap()
            .files
            .contains_key(MOTION_LIBRARY)
    );
}

#[test]
fn custom_easing_wire_shape_is_closed() {
    assert_eq!(
        serde_json::to_value(Easing::EaseOutCubic).unwrap(),
        json!("ease_out_cubic")
    );
    for easing in [
        json!({"cubic_bezier":{"x1":0.34,"y1":1.56,"x2":0.64,"y2":1.0}}),
        json!({"spring":{"bounce":0.4}}),
    ] {
        let decoded: Easing = serde_json::from_value(easing.clone()).unwrap();
        assert_eq!(serde_json::to_value(decoded).unwrap(), easing);
    }
    for easing in [
        json!({"cubic_bezier":{"x1":0.0,"y1":0.0,"x2":1.0}}),
        json!({"spring":{"bounce":0.4,"stiffness":100}}),
        json!({"spring":{"bounce":"0.4"}}),
        json!({"function":"t => t"}),
        json!("spring"),
    ] {
        assert!(
            serde_json::from_value::<Easing>(easing.clone()).is_err(),
            "{easing}"
        );
    }
}

fn library_with(edit: impl FnOnce(&mut serde_json::Value)) -> Result<Project> {
    let mut value = serde_json::to_value(library_fixture()).unwrap();
    edit(&mut value["scenes"][0]);
    validate::parse(&serde_json::to_vec(&value).unwrap())
}

#[test]
fn motion_library_rejects_values_outside_its_bounds() {
    let mut accepted = Vec::new();
    for easing in [
        json!({"cubic_bezier":{"x1":-0.1,"y1":0,"x2":1,"y2":1}}),
        json!({"cubic_bezier":{"x1":0,"y1":0,"x2":1.01,"y2":1}}),
        json!({"cubic_bezier":{"x1":0,"y1":3.1,"x2":1,"y2":1}}),
        json!({"spring":{"bounce":0.95}}),
        json!({"spring":{"bounce":-0.1}}),
    ] {
        if library_with(|scene| scene["animations"][0]["easing"] = easing.clone()).is_ok() {
            accepted.push(easing);
        }
    }
    let effect = |effects: serde_json::Value| {
        library_with(|scene| {
            let node = scene["nodes"]
                .as_array_mut()
                .unwrap()
                .iter_mut()
                .find(|node| node["id"] == "stage")
                .unwrap();
            node["properties"]["pixel_effects"] = effects;
        })
    };
    effect(json!([{"id":"cells","kind":"pixelate"}])).unwrap();
    for effects in [
        json!([{"id":"cells","kind":"custom_shader"}]),
        json!([{"id":"cells","kind":"pixelate","glsl":"void main(){}"}]),
        json!([{"id":"cells","kind":"pixelate","parameters":{"offset":4}}]),
        json!([{"id":"cells","kind":"pixelate","parameters":{"cell":0}}]),
        json!([{"id":"cells","kind":"pixelate","parameters":{"cell":513}}]),
        json!([{"id":"cells","kind":"pixelate","parameters":{"cell":"8"}}]),
        json!([{"id":"dust","kind":"block_dissolve","parameters":{"seed":1.5}}]),
        json!([{"id":"cells","kind":"pixelate"},{"id":"cells","kind":"wave"}]),
        json!([{"id":"a","kind":"wave"},{"id":"b","kind":"wave"},{"id":"c","kind":"wave"},
               {"id":"d","kind":"wave"},{"id":"e","kind":"wave"}]),
        json!([{"id":"no'quotes","kind":"wave"}]),
    ] {
        if effect(effects.clone()).is_ok() {
            accepted.push(effects);
        }
    }
    let animation = |target: &str, effect: &str, parameter: &str, to: f64| {
        library_with(|scene| {
            scene["animations"] = json!([{
                "id":"tune","target":target,
                "property":{"pixel_effect":{"effect":effect,"parameter":parameter}},
                "to":to,"at":{"cue":null,"offset_ms":0},"duration_ms":500,"easing":"linear"
            }]);
        })
    };
    animation("vanish", "blocks", "progress", 1.0).unwrap();
    for (target, name, parameter, to) in [
        ("vanish", "blocks", "seed", 2.0),
        ("vanish", "blocks", "progress", 1.5),
        ("vanish", "blocks", "offset", 1.0),
        ("vanish", "missing", "progress", 1.0),
        ("stage", "blocks", "progress", 1.0),
    ] {
        if animation(target, name, parameter, to).is_ok() {
            accepted.push(json!([target, name, parameter, to]));
        }
    }
    assert!(accepted.is_empty(), "accepted {accepted:#?}");
}

#[test]
fn effect_parameters_are_independent_animation_channels() {
    let two = |second: &str| {
        library_with(|scene| {
            let tune = |id: &str, parameter: &str| {
                json!({
                    "id":id,"target":"glass",
                    "property":{"pixel_effect":{"effect":"lens","parameter":parameter}},
                    "to":1,"at":{"cue":null,"offset_ms":0},"duration_ms":500,"easing":"linear"
                })
            };
            scene["animations"] = json!([tune("a", "tint"), tune("b", second)]);
        })
    };
    two("frost").unwrap();
    assert!(two("tint").is_err());
}
