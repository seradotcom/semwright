//! Curated capability dispatch. Caller arguments never supply an executable, shell, environment or XML mutation.
use crate::{
    Error, Result, adapters,
    catalog::{self, Capability},
    edit::{self, Edit},
    fs::{PrivateDir, Root},
    hash::{Sha256, random_id, reader_hash, sha256, valid_digest},
    jobs::{self, Jobs},
    json::{Value, array, display, obj},
    model::*,
    refs::RefStore,
    runtime::{RenderProfile, Runtime, ServiceCatalog},
    time::{FrameRange, FrameRate},
};
use semwright_video_domain::support::VideoOperation;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    sync::{Arc, atomic::AtomicBool},
};
pub const VERSION: &str = "0.1.0";
#[derive(Clone)]
struct SourcePin {
    root: String,
    path: String,
    sha256: String,
    device: u64,
    inode: u64,
}
#[derive(Clone)]
struct Loaded {
    project: Project,
    revision: String,
    source: Option<SourcePin>,
}
#[derive(Clone)]
pub struct RenderRequest {
    pub project: Project,
    pub sequence: String,
    pub revision: String,
    pub profile: RenderProfile,
    pub output: String,
}
pub struct App {
    pub capabilities: Vec<Capability>,
    projects: BTreeMap<String, Loaded>,
    refs: RefStore,
    pub roots: Arc<BTreeMap<String, Arc<Root>>>,
    pub runtime: Option<Arc<Runtime>>,
    pub catalog: Option<ServiceCatalog>,
    pub jobs: Jobs,
    pub runtime_reason: String,
}
impl App {
    pub fn new(roots: BTreeMap<String, Arc<Root>>, runtime: Option<Arc<Runtime>>) -> Result<Self> {
        Ok(Self {
            capabilities: catalog::capabilities()?,
            projects: BTreeMap::new(),
            refs: RefStore::default(),
            roots: Arc::new(roots),
            catalog: runtime.as_ref().map(|runtime| runtime.catalog.clone()),
            runtime,
            jobs: Jobs::new(),
            runtime_reason:
                "Runtime is not configured or could not pass pinned-tool confinement probes".into(),
        })
    }
    pub fn production() -> Result<Self> {
        let mut roots = BTreeMap::new();
        for (name, writable) in [("project", false), ("media", false), ("output", true)] {
            if let Ok(path) = semwright_driver_sdk::workspace_mount(name)
                && path.is_dir()
            {
                roots.insert(name.into(), Arc::new(Root::open(&path, true, writable)?));
            }
        }
        let mut app = Self::new(roots, None)?;
        app.runtime_reason = if std::env::var_os("SEMWRIGHT_DRIVER_HOST_TOOLS").is_some() {
            "Awaiting Host-mediated MLT catalog verification".into()
        } else {
            "Production MLT execution requires Driver Host runtime-tool authority".into()
        };
        Ok(app)
    }
    pub fn doctor(&self) -> Value {
        obj([
            ("driver_version", VERSION.into()),
            ("driver_protocol", 7u64.into()),
            (
                "adapters",
                array([
                    "generic-mlt/1".into(),
                    "kdenlive-generation5-inspection/1".into(),
                    "shotcut-annotations-inspection/1".into(),
                ]),
            ),
            ("render_available", self.catalog.is_some().into()),
            (
                "mlt_version",
                self.catalog
                    .as_ref()
                    .map_or(Value::Null, |catalog| catalog.version.clone().into()),
            ),
            ("capabilities", self.capabilities.len().into()),
            (
                "filesystem_mounts",
                array(self.roots.keys().cloned().map(Into::into)),
            ),
            ("reason", self.runtime_reason.clone().into()),
            ("network", false.into()),
            ("native_gui_verified", false.into()),
        ])
    }
    pub fn validate_call(&self, command: &str, digest: &str, args: &Value) -> Result<()> {
        let capability = self
            .capabilities
            .iter()
            .find(|c| c.name == command)
            .ok_or_else(|| Error::new("NotFound", "Capability not registered"))?;
        if capability.digest != digest {
            return Err(Error::new("Conflict", "Pinned descriptor digest mismatch"));
        }
        capability.input(args)
    }

    pub fn prepare_render_request(&mut self, args: &Value) -> Result<RenderRequest> {
        let pid = self.identify(args.str("project")?)?;
        let loaded = self.projects.get(&pid).cloned().ok_or_else(Error::stale)?;
        if let Some(expected) = args.opt("expected_revision")
            && expected.string()? != loaded.revision
        {
            return Err(Error::stale());
        }
        let sequence = self.resolve(args, "sequence", &pid, &loaded.revision, "sequence")?;
        let profile = RenderProfile::get(args.str("profile")?)?;
        let output = args.str("output")?.to_owned();
        let plan = jobs::render_plan(
            &loaded.project,
            &sequence,
            &loaded.revision,
            &profile,
            &output,
            self.catalog.as_ref(),
            &self.roots,
        )?;
        if !plan.get("runnable")?.boolean()? {
            return Err(Error::new(
                "Unavailable",
                "Render preflight lacks runtime services",
            ));
        }
        Ok(RenderRequest {
            project: loaded.project,
            sequence,
            revision: loaded.revision,
            profile,
            output,
        })
    }

    pub fn validate_output(&self, command: &str, value: &Value) -> Result<()> {
        let capability = self
            .capabilities
            .iter()
            .find(|capability| capability.name == command)
            .ok_or_else(|| Error::new("NotFound", "Capability not registered"))?;
        if let Err(mut error) = capability.output(value) {
            if capability.mutates() {
                error.outcome_known = false;
            }
            return Err(error);
        }
        if command == crate::runtime::AUDIO_DERIVATIVE_COMMAND
            && let Err(mut error) = crate::runtime::validate_audio_derivative_result(value)
        {
            error.outcome_known = false;
            return Err(error);
        }
        if value.encode().len() > 900_000 {
            let mut error = Error::limit("Result exceeds response frame budget");
            error.outcome_known = !capability.mutates();
            return Err(error);
        }
        Ok(())
    }

    pub fn execute(&mut self, command: &str, digest: &str, args: Value) -> Result<Value> {
        self.execute_with_probe(command, digest, args, None)
    }

    pub fn execute_with_probe(
        &mut self,
        command: &str,
        digest: &str,
        args: Value,
        probe: Option<crate::runtime::MediaInfo>,
    ) -> Result<Value> {
        self.validate_call(command, digest, &args)?;
        let operation = command
            .strip_prefix(catalog::PREFIX)
            .ok_or_else(|| Error::invalid("Driver namespace mismatch"))?;
        if probe.is_some() && !matches!(operation, "asset.import" | "asset.relink") {
            return Err(Error::new(
                "Internal",
                "Host media probe was supplied to a non-media operation",
            ));
        }
        let value = self.dispatch(operation, &args, probe.as_ref())?;
        self.validate_output(command, &value)?;
        Ok(value)
    }
    fn identify(&mut self, token: &str) -> Result<String> {
        let target = self.refs.get(token, "project")?;
        let loaded = self
            .projects
            .get(&target.project)
            .ok_or_else(Error::stale)?;
        if target.revision != loaded.revision {
            return Err(Error::stale());
        }
        let valid = if let Some(pin) = &loaded.source {
            let attempt = (|| -> Result<bool> {
                let root = self.roots.get(&pin.root).ok_or_else(Error::stale)?;
                let file = root.read_file(&pin.path, crate::xml::MAX_XML as u64)?;
                if crate::fs::identity(&file)? != (pin.device, pin.inode) {
                    return Ok(false);
                }
                let (hash, _) = reader_hash(file, crate::xml::MAX_XML as u64)?;
                Ok(hash == pin.sha256)
            })();
            attempt.unwrap_or(false)
        } else {
            true
        };
        if !valid {
            self.refs.invalidate(&target.project);
            self.projects.remove(&target.project);
            return Err(Error::stale());
        }
        Ok(target.project)
    }
    fn resolve(
        &self,
        args: &Value,
        key: &str,
        project: &str,
        revision: &str,
        kind: &str,
    ) -> Result<String> {
        Ok(self.refs.resolve(args.str(key)?, project, revision, kind)?)
    }
    fn project_handle(&mut self, id: &str) -> Result<Value> {
        let loaded = self.projects.get(id).ok_or_else(Error::stale)?;
        let r = self
            .refs
            .issue(id, &loaded.revision, "project", "project")?;
        Ok(obj([
            ("project", r.into()),
            ("revision", loaded.revision.clone().into()),
            ("format", loaded.project.format.name().into()),
            ("warnings", warnings(&loaded.project.warnings)),
        ]))
    }
    fn add_project(&mut self, project: Project, source: Option<SourcePin>) -> Result<Value> {
        if self.projects.len() >= 4 {
            return Err(Error::limit(
                "At most four loaded projects; close an unused project first",
            ));
        }
        let id = random_id()?;
        let revision = edit::revision(&project)?;
        self.projects.insert(
            id.clone(),
            Loaded {
                project,
                revision,
                source,
            },
        );
        self.project_handle(&id)
    }
    fn dispatch(
        &mut self,
        op: &str,
        a: &Value,
        probe: Option<&crate::runtime::MediaInfo>,
    ) -> Result<Value> {
        match op {
            "doctor" => return Ok(self.doctor()),
            "project.create" => {
                let profile = a
                    .opt("profile")
                    .map(parse_profile)
                    .transpose()?
                    .unwrap_or_default();
                return self.add_project(Project::new(profile)?, None);
            }
            "project.open" => {
                let root_name = a.str("root")?;
                let path = a.str("path")?;
                let root = self
                    .roots
                    .get(root_name)
                    .ok_or_else(|| Error::new("Unavailable", "Project mount is absent"))?;
                let mut file = root.read_file(path, crate::xml::MAX_XML as u64)?;
                let (device, inode) = crate::fs::identity(&file)?;
                let mut bytes = vec![];
                (&mut file)
                    .take(crate::xml::MAX_XML as u64 + 1)
                    .read_to_end(&mut bytes)?;
                let mut p = adapters::load(&bytes)?;
                p.source_root = Some(root_name.into());
                p.source_dir = path
                    .rsplit_once('/')
                    .map_or(String::new(), |(d, _)| d.into());
                return self.add_project(
                    p,
                    Some(SourcePin {
                        root: root_name.into(),
                        path: path.into(),
                        sha256: sha256(&bytes),
                        device,
                        inode,
                    }),
                );
            }
            "frames.encode" => return self.frames_encode(a),
            "av.mux" => return self.av_mux(a),
            "audio.derive" => return self.audio_derive(a),
            "av.join.start" => return self.av_join(a),
            "av.join.status" | "av.join.cancel" => {
                return Err(Error::new(
                    "StaleReference",
                    "Join job belongs to another driver lifetime or was evicted",
                ));
            }
            "av.caption_pixels.verify" => return self.av_caption_pixels_verify(a),
            "sync.probe" => return self.sync_probe(a),
            "render.profiles" => {
                return Ok(obj([
                    (
                        "profiles",
                        array(
                            RenderProfile::all()
                                .iter()
                                .map(|p| p.json(self.catalog.as_ref())),
                        ),
                    ),
                    (
                        "mlt_version",
                        self.catalog
                            .as_ref()
                            .map_or(Value::Null, |catalog| catalog.version.clone().into()),
                    ),
                ]));
            }
            "render.status" | "render.result" => {
                let s = self.jobs.get(a.str("job")?)?;
                if op == "render.result" && s.state != jobs::State::Succeeded {
                    return Err(Error::new(
                        "Unavailable",
                        "No validated successful artifact is available",
                    ));
                }
                return Ok(s.json());
            }
            "render.cancel" => return self.jobs.cancel(a.str("job")?).map(|s| s.json()),
            "effect.search" => {
                let query = a
                    .opt("query")
                    .map(Value::string)
                    .transpose()?
                    .unwrap_or("")
                    .to_lowercase();
                return Ok(obj([
                    (
                        "items",
                        array(
                            ["volume", "brightness"]
                                .into_iter()
                                .filter(|s| s.contains(&query))
                                .map(|s| self.effect_info(s)),
                        ),
                    ),
                    (
                        "mlt_version",
                        self.catalog
                            .as_ref()
                            .map_or(Value::Null, |catalog| catalog.version.clone().into()),
                    ),
                ]));
            }
            "effect.describe" => return Ok(self.effect_info(a.str("service")?)),
            _ => {}
        }
        let pid = self.identify(a.str("project")?)?;
        let loaded = self.projects.get(&pid).cloned().ok_or_else(Error::stale)?;
        let p = &loaded.project;
        let revision = &loaded.revision;
        if let Some(expected) = a.opt("expected_revision") {
            if expected.string()? != revision {
                return Err(Error::stale());
            }
        }
        let sequence = if a.opt("sequence").is_some() {
            Some(self.resolve(a, "sequence", &pid, revision, "sequence")?)
        } else {
            None
        };
        match op {
            "project.inspect" => {
                let mut sequences = vec![];
                for s in &p.sequences {
                    sequences.push(self.sequence_dto(&pid, revision, s)?);
                }
                Ok(obj([
                    (
                        "project",
                        self.refs
                            .issue(&pid, revision, "project", "project")?
                            .into(),
                    ),
                    ("revision", revision.clone().into()),
                    ("format", p.format.name().into()),
                    ("profile", p.profile.json()),
                    ("sequences", array(sequences)),
                    ("asset_count", p.assets.len().into()),
                    (
                        "track_count",
                        p.sequences
                            .iter()
                            .map(|s| s.tracks.len())
                            .sum::<usize>()
                            .into(),
                    ),
                    (
                        "clip_count",
                        p.sequences
                            .iter()
                            .flat_map(|s| &s.tracks)
                            .flat_map(|t| &t.lanes)
                            .map(|l| l.clips.len())
                            .sum::<usize>()
                            .into(),
                    ),
                    ("deep_editable", p.generated.into()),
                    ("warnings", warnings(&p.warnings)),
                ]))
            }
            "project.validate" => {
                p.validate()?;
                Ok(obj([
                    ("valid", true.into()),
                    ("revision", revision.clone().into()),
                    ("warnings", warnings(&p.warnings)),
                ]))
            }
            "project.format" => {
                let contract = crate::domain::contract(p)?;
                Ok(obj([
                    ("format", p.format.name().into()),
                    (
                        "version",
                        p.format_version.clone().map_or(Value::Null, Into::into),
                    ),
                    (
                        "mutations",
                        array(
                            self.capabilities
                                .iter()
                                .filter(|c| c.mutates())
                                .filter_map(|c| c.name.strip_prefix(catalog::PREFIX))
                                .filter(|op| {
                                    !matches!(
                                        *op,
                                        "project.create"
                                            | "project.open"
                                            | "project.save_as"
                                            | "project.close"
                                            | "render.start"
                                            | "render.cancel"
                                    )
                                })
                                .map(|operation| {
                                    let support = operation
                                        .parse::<VideoOperation>()
                                        .map_or(adapters::Support::Unsupported, |operation| {
                                            contract.support(operation)
                                        });
                                    obj([
                                        ("operation", operation.into()),
                                        ("support", adapters::support_name(support).into()),
                                    ])
                                }),
                        ),
                    ),
                    ("warnings", warnings(&p.warnings)),
                ]))
            }
            "project.profile.get" => Ok(p.profile.json()),
            "project.close" => {
                self.refs.invalidate(&pid);
                self.projects.remove(&pid);
                Ok(obj([("closed", true.into())]))
            }
            "project.diff" => {
                let other = self.identify(a.str("other")?)?;
                let other = self.projects.get(&other).ok_or_else(Error::stale)?;
                Ok(edit::diff(p, &other.project))
            }
            "project.save_as" => {
                let path = a.str("path")?;
                let root = self
                    .roots
                    .get("output")
                    .ok_or_else(|| Error::new("Unavailable", "Output mount absent"))?;
                crate::fs::validate_relative(path)?;
                if root.exists(path)? {
                    return Err(Error::new(
                        "Conflict",
                        "Save-as target exists; no overwrite capability",
                    ));
                }
                let xml = adapters::save(p)?;
                let reopened = adapters::load(xml.as_bytes())?;
                if reopened.semantic_json() != p.semantic_json() {
                    return Err(Error::new(
                        "BackendFailed",
                        "Save validation changed semantics",
                    ));
                }
                let preview = a.flag("preview", false)?;
                let artifact = if preview {
                    Value::Null
                } else {
                    let artifact = root.write_new("output", path, xml.as_bytes())?;
                    let checked = (|| -> Result<bool> {
                        let stored = root.read(path, crate::xml::MAX_XML)?;
                        Ok(sha256(&stored) == artifact.sha256
                            && adapters::load(&stored)?.semantic_json() == p.semantic_json())
                    })();
                    if !matches!(checked, Ok(true)) {
                        let mut e = Error::new(
                            "BackendFailed",
                            "Published file failed read-back validation",
                        );
                        e.outcome_known = false;
                        return Err(e);
                    }
                    artifact.json()
                };
                Ok(obj([("written",(!preview).into()),("artifact",artifact),("project_revision",revision.clone().into()),("warnings",array(["Save-as preserves resource spelling, not media placement; maintain the referenced directory layout".into(),"The original file is never overwritten and live GUI coordination is not provided".into()]))]))
            }
            "sequence.duration" => {
                let s = p.sequence(
                    sequence
                        .as_deref()
                        .ok_or_else(|| Error::invalid("Explicit sequence required"))?,
                )?;
                Ok(obj([
                    ("frames", s.duration().into()),
                    ("fps_num", u64::from(p.profile.fps.num).into()),
                    ("fps_den", u64::from(p.profile.fps.den).into()),
                ]))
            }
            "render.plan" => {
                let profile = RenderProfile::get(a.str("profile")?)?;
                jobs::render_plan(
                    p,
                    sequence
                        .as_deref()
                        .ok_or_else(|| Error::invalid("Sequence required"))?,
                    revision,
                    &profile,
                    a.str("output")?,
                    self.catalog.as_ref(),
                    &self.roots,
                )
            }
            "render.start" => {
                let runtime = self.runtime.clone().ok_or_else(|| {
                    Error::new("Unavailable", "Constrained MLT runtime is not available")
                })?;
                let profile = RenderProfile::get(a.str("profile")?)?;
                self.jobs
                    .start(
                        runtime,
                        p.clone(),
                        sequence.ok_or_else(|| Error::invalid("Sequence required"))?,
                        revision.clone(),
                        profile,
                        a.str("output")?.into(),
                        self.roots.clone(),
                    )
                    .map(|s| s.json())
            }
            "audio.volume.get" => {
                let seq = sequence
                    .as_deref()
                    .ok_or_else(|| Error::invalid("Sequence required"))?;
                let clip = self.resolve(a, "clip", &pid, revision, "clip")?;
                let c = p.clip(seq, &clip)?;
                let es: Vec<_> = c.effects.iter().filter(|e| e.service == "volume").collect();
                if es.len() > 1 {
                    return Err(Error::new(
                        "AmbiguousTarget",
                        "Multiple volume filters; inspect explicit effects",
                    ));
                }
                if let Some(e) = es.first() {
                    Ok(obj([
                        (
                            "value_milli",
                            if e.opaque.is_some() || !e.keyframes.is_empty() {
                                Value::Null
                            } else {
                                e.value.into()
                            },
                        ),
                        ("animated", (!e.keyframes.is_empty()).into()),
                        (
                            "effect",
                            self.refs.issue(&pid, revision, "effect", &e.id)?.into(),
                        ),
                    ]))
                } else {
                    Ok(obj([
                        ("value_milli", 0i64.into()),
                        ("animated", false.into()),
                        ("effect", Value::Null),
                    ]))
                }
            }
            "sequence.list" | "sequence.inspect" | "track.list" | "track.inspect" | "clip.list"
            | "clip.inspect" | "asset.list" | "asset.inspect" | "asset.missing"
            | "transition.list" | "transition.inspect" | "effect.list" | "effect.inspect"
            | "keyframe.list" | "marker.list" => {
                self.read_entities(op, a, &pid, revision, p, sequence.as_deref())
            }
            "search" => self.search(a, &pid, revision, p, sequence.as_deref()),
            _ => {
                let edit = self.make_edit(op, a, &pid, revision, p, sequence.as_deref(), probe)?;
                let mut seed = a.object()?.clone();
                seed.remove("preview");
                seed.remove("allow_metadata_risk");
                let seed = format!("{op}:{}", Value::Object(seed).encode());
                let plan = edit::plan(
                    p,
                    revision,
                    edit,
                    &seed,
                    a.flag("allow_metadata_risk", false)?,
                )?;
                let preview = a.flag("preview", false)?;
                let mut value = plan.json(!preview);
                let mut created_refs = vec![];
                let current = if preview {
                    revision.clone()
                } else {
                    let new_revision = plan.resulting_revision.clone();
                    self.projects.insert(
                        pid.clone(),
                        Loaded {
                            project: plan.result.clone(),
                            revision: new_revision.clone(),
                            source: loaded.source.clone(),
                        },
                    );
                    self.refs.invalidate(&pid);
                    for id in &plan.created {
                        let kind = kind_from_id(id)?;
                        created_refs.push(obj([
                            ("id", id.clone().into()),
                            ("kind", kind.into()),
                            (
                                "reference",
                                self.refs.issue(&pid, &new_revision, kind, id)?.into(),
                            ),
                        ]));
                    }
                    new_revision
                };
                if let Value::Object(ref mut m) = value {
                    m.insert(
                        "project".into(),
                        self.refs
                            .issue(&pid, &current, "project", "project")?
                            .into(),
                    );
                    m.insert("created_refs".into(), array(created_refs));
                }
                Ok(value)
            }
        }
    }
    fn effect_info(&self, service: &str) -> Value {
        let (min, max) = if service == "volume" {
            (-60000, 24000)
        } else {
            (0, 2000)
        };
        obj([
            ("service", service.into()),
            ("property", "level".into()),
            ("minimum_milli", (min as i64).into()),
            ("maximum_milli", (max as i64).into()),
            (
                "available",
                self.catalog
                    .as_ref()
                    .is_some_and(|catalog| catalog.has("filters", service))
                    .into(),
            ),
            ("metadata_untrusted", true.into()),
        ])
    }
    fn sequence_dto(&mut self, pid: &str, revision: &str, s: &Sequence) -> Result<Value> {
        Ok(obj([
            (
                "reference",
                self.refs.issue(pid, revision, "sequence", &s.id)?.into(),
            ),
            ("id", display(&s.id).into()),
            ("name", display(&s.name).into()),
            ("duration", s.duration().into()),
            ("track_count", s.tracks.len().into()),
            (
                "nested_sequences",
                array(s.nested.iter().map(|s| display(s).into())),
            ),
            ("opaque", s.opaque.into()),
        ]))
    }
    fn track_dto(&mut self, pid: &str, revision: &str, t: &Track) -> Result<Value> {
        Ok(obj([
            (
                "reference",
                self.refs.issue(pid, revision, "track", &t.id)?.into(),
            ),
            ("id", display(&t.id).into()),
            ("name", display(&t.name).into()),
            ("kind", display(&t.kind).into()),
            ("muted", t.muted.into()),
            ("hidden", t.hidden.into()),
            ("lane_count", t.lanes.len().into()),
            (
                "clip_count",
                t.lanes.iter().map(|l| l.clips.len()).sum::<usize>().into(),
            ),
            ("duration", t.duration().into()),
            ("opaque", t.opaque.into()),
        ]))
    }
    fn clip_dto(&mut self, pid: &str, revision: &str, c: &Clip) -> Result<Value> {
        Ok(obj([
            (
                "reference",
                self.refs.issue(pid, revision, "clip", &c.id)?.into(),
            ),
            ("id", display(&c.id).into()),
            ("name", display(&c.name).into()),
            ("asset", display(&c.asset).into()),
            ("start", c.start.into()),
            ("duration", c.duration().into()),
            ("source_in", c.source.start.0.into()),
            ("source_out", c.source.end.0.into()),
            ("effect_count", c.effects.len().into()),
            ("speed_num", u64::from(c.speed.0).into()),
            ("speed_den", u64::from(c.speed.1).into()),
        ]))
    }
    fn asset_dto(&mut self, pid: &str, revision: &str, a: &MediaAsset) -> Result<Value> {
        Ok(obj([
            (
                "reference",
                self.refs.issue(pid, revision, "asset", &a.id)?.into(),
            ),
            ("id", display(&a.id).into()),
            ("name", display(&a.name).into()),
            ("kind", display(&a.kind).into()),
            ("resource", display(&a.resource.text()).into()),
            ("resource_status", a.resource.status().into()),
            ("frames", a.frames.map_or(Value::Null, Into::into)),
            ("service", display(&a.service).into()),
            (
                "original",
                a.original
                    .as_ref()
                    .map_or(Value::Null, |s| display(s).into()),
            ),
            (
                "proxy",
                a.proxy.as_ref().map_or(Value::Null, |s| display(s).into()),
            ),
            ("opaque", a.opaque.into()),
        ]))
    }
    fn effect_dto(&mut self, pid: &str, revision: &str, e: &Effect) -> Result<Value> {
        Ok(obj([
            (
                "reference",
                self.refs.issue(pid, revision, "effect", &e.id)?.into(),
            ),
            ("id", display(&e.id).into()),
            ("service", display(&e.service).into()),
            ("property", display(&e.property).into()),
            (
                "value_milli",
                if e.opaque.is_some() {
                    Value::Null
                } else {
                    e.value.into()
                },
            ),
            ("enabled", e.enabled.into()),
            ("keyframe_count", e.keyframes.len().into()),
            ("opaque", e.opaque.is_some().into()),
        ]))
    }
    fn transition_dto(&mut self, pid: &str, revision: &str, t: &Transition) -> Result<Value> {
        Ok(obj([
            (
                "reference",
                self.refs.issue(pid, revision, "transition", &t.id)?.into(),
            ),
            ("id", display(&t.id).into()),
            ("kind", display(&t.kind).into()),
            ("a_track", display(&t.a_track).into()),
            ("b_track", display(&t.b_track).into()),
            ("start", t.range.start.0.into()),
            ("end", t.range.end.0.into()),
            ("reverse", t.reverse.into()),
            ("opaque", t.opaque.is_some().into()),
        ]))
    }
    fn marker_dto(&mut self, pid: &str, revision: &str, m: &Marker) -> Result<Value> {
        Ok(obj([
            (
                "reference",
                self.refs.issue(pid, revision, "marker", &m.id)?.into(),
            ),
            ("id", display(&m.id).into()),
            ("frame", m.frame.into()),
            ("label", display(&m.label).into()),
            ("tags", array(m.tags.iter().map(|s| display(s).into()))),
        ]))
    }
    fn read_entities(
        &mut self,
        op: &str,
        a: &Value,
        pid: &str,
        revision: &str,
        p: &Project,
        sequence: Option<&str>,
    ) -> Result<Value> {
        let (offset, limit) = pagination(a, revision)?;
        let mut items = vec![];
        let total;
        match op {
            "sequence.list" | "sequence.inspect" => {
                let list: Vec<_> = p
                    .sequences
                    .iter()
                    .filter(|s| sequence.is_none_or(|id| s.id == id))
                    .collect();
                total = list.len();
                for s in list.into_iter().skip(offset).take(limit) {
                    items.push(self.sequence_dto(pid, revision, s)?);
                }
            }
            "asset.list" | "asset.inspect" | "asset.missing" => {
                let target = a
                    .opt("asset")
                    .map(|_| self.resolve(a, "asset", pid, revision, "asset"))
                    .transpose()?;
                let list: Vec<_> = p
                    .assets
                    .values()
                    .filter(|s| target.as_ref().is_none_or(|id| &s.id == id))
                    .collect();
                total = list.len();
                for asset in list.into_iter().skip(offset).take(limit) {
                    if op == "asset.missing" {
                        let (status, accessed) = match &asset.resource {
                            Resource::Color(_) => ("generator", false),
                            Resource::Opaque(_) | Resource::External(_) => ("unresolved", false),
                            _ => {
                                match jobs::media_location(p, asset).and_then(|(root, path)| {
                                    self.roots
                                        .get(&root)
                                        .ok_or_else(|| {
                                            Error::new("PermissionDenied", "Root absent")
                                        })?
                                        .exists(&path)
                                }) {
                                    Ok(true) => ("available", true),
                                    Ok(false) => ("missing", false),
                                    Err(_) => ("denied", false),
                                }
                            }
                        };
                        items.push(obj([
                            ("asset", display(&asset.id).into()),
                            ("status", status.into()),
                            ("resource_accessed", accessed.into()),
                        ]));
                    } else {
                        items.push(self.asset_dto(pid, revision, asset)?);
                    }
                }
            }
            "track.list" | "track.inspect" => {
                let seq =
                    p.sequence(sequence.ok_or_else(|| Error::invalid("Sequence required"))?)?;
                let target = a
                    .opt("track")
                    .map(|_| self.resolve(a, "track", pid, revision, "track"))
                    .transpose()?;
                let list: Vec<_> = seq
                    .tracks
                    .iter()
                    .filter(|t| target.as_ref().is_none_or(|id| &t.id == id))
                    .collect();
                total = list.len();
                for t in list.into_iter().skip(offset).take(limit) {
                    items.push(self.track_dto(pid, revision, t)?);
                }
            }
            "clip.list" | "clip.inspect" => {
                let seq =
                    p.sequence(sequence.ok_or_else(|| Error::invalid("Sequence required"))?)?;
                let target = a
                    .opt("clip")
                    .map(|_| self.resolve(a, "clip", pid, revision, "clip"))
                    .transpose()?;
                let track = a
                    .opt("track")
                    .map(|_| self.resolve(a, "track", pid, revision, "track"))
                    .transpose()?;
                let list: Vec<_> = seq
                    .tracks
                    .iter()
                    .filter(|t| track.as_ref().is_none_or(|id| &t.id == id))
                    .flat_map(|t| &t.lanes)
                    .flat_map(|l| &l.clips)
                    .filter(|c| target.as_ref().is_none_or(|id| &c.id == id))
                    .collect();
                total = list.len();
                for c in list.into_iter().skip(offset).take(limit) {
                    items.push(self.clip_dto(pid, revision, c)?);
                }
            }
            "transition.list" | "transition.inspect" => {
                let seq =
                    p.sequence(sequence.ok_or_else(|| Error::invalid("Sequence required"))?)?;
                let target = a
                    .opt("transition")
                    .map(|_| self.resolve(a, "transition", pid, revision, "transition"))
                    .transpose()?;
                let list: Vec<_> = seq
                    .transitions
                    .iter()
                    .filter(|t| target.as_ref().is_none_or(|id| &t.id == id))
                    .collect();
                total = list.len();
                for t in list.into_iter().skip(offset).take(limit) {
                    items.push(self.transition_dto(pid, revision, t)?);
                }
            }
            "effect.list" | "effect.inspect" | "keyframe.list" => {
                let seq = sequence.ok_or_else(|| Error::invalid("Sequence required"))?;
                let clip = self.resolve(a, "clip", pid, revision, "clip")?;
                let c = p.clip(seq, &clip)?;
                let target = a
                    .opt("effect")
                    .map(|_| self.resolve(a, "effect", pid, revision, "effect"))
                    .transpose()?;
                if op == "keyframe.list" {
                    let e = c
                        .effects
                        .iter()
                        .find(|e| target.as_ref() == Some(&e.id))
                        .ok_or_else(|| Error::new("NotFound", "Effect missing"))?;
                    if e.opaque.is_some() {
                        return Err(Error::unsupported("Opaque effect animation"));
                    }
                    total = e.keyframes.len();
                    for k in e.keyframes.iter().skip(offset).take(limit) {
                        items.push(obj([
                            ("frame", k.frame.into()),
                            ("value_milli", k.value.into()),
                            ("interpolation", k.interpolation.name().into()),
                        ]));
                    }
                } else {
                    let list: Vec<_> = c
                        .effects
                        .iter()
                        .filter(|e| target.as_ref().is_none_or(|id| &e.id == id))
                        .collect();
                    total = list.len();
                    for e in list.into_iter().skip(offset).take(limit) {
                        items.push(self.effect_dto(pid, revision, e)?);
                    }
                }
            }
            "marker.list" => {
                let seq =
                    p.sequence(sequence.ok_or_else(|| Error::invalid("Sequence required"))?)?;
                total = seq.markers.len();
                for m in seq.markers.iter().skip(offset).take(limit) {
                    items.push(self.marker_dto(pid, revision, m)?);
                }
            }
            _ => return Err(Error::new("NotFound", "Read operation missing")),
        }
        Ok(page(revision, items, total, offset, limit, &p.warnings))
    }
    fn make_edit(
        &self,
        op: &str,
        a: &Value,
        pid: &str,
        revision: &str,
        p: &Project,
        sequence: Option<&str>,
        probe: Option<&crate::runtime::MediaInfo>,
    ) -> Result<Edit> {
        let s = || {
            sequence
                .map(str::to_owned)
                .ok_or_else(|| Error::invalid("Explicit sequence reference required"))
        };
        let r = |key: &str, kind: &str| self.resolve(a, key, pid, revision, kind);
        let source = || -> Result<FrameRange> {
            Ok(FrameRange::new(
                a.uint("source_in")?,
                a.uint("source_out")?,
            )?)
        };
        let range =
            || -> Result<FrameRange> { Ok(FrameRange::new(a.uint("start")?, a.uint("end")?)?) };
        let value = || a.get("value_milli")?.i64();
        Ok(match op {
            "project.profile.set" => Edit::Profile(parse_profile(a.get("profile")?)?),
            "sequence.create" => Edit::SequenceCreate {
                name: a.str("name")?.into(),
            },
            "asset.import" => Edit::AssetImport {
                asset: self.import_asset(p, a, probe)?,
            },
            "asset.relink" => {
                let asset = r("asset", "asset")?;
                let (old_frames, old_kind) = {
                    let old = p
                        .assets
                        .get(&asset)
                        .ok_or_else(|| Error::new("NotFound", "Asset not found"))?;
                    (old.frames, old.kind.clone())
                };
                let info = match probe {
                    Some(info) => info.clone(),
                    None => self.probe_resource(a.str("root")?, a.str("path")?)?,
                };
                let frames = media_frames(&info, p.profile.fps)?;
                if old_frames.is_some_and(|old| frames < old) || old_kind == "image" {
                    return Err(Error::unsupported(
                        "Relink target has insufficient duration or unsupported image semantics",
                    ));
                }
                Edit::AssetRelink {
                    id: asset,
                    expected: a.str("expected_resource")?.into(),
                    resource: Resource::Scoped {
                        root: a.str("root")?.into(),
                        path: a.str("path")?.into(),
                    },
                }
            }
            "track.create" => Edit::TrackCreate {
                sequence: s()?,
                name: a.str("name")?.into(),
                kind: a.str("kind")?.into(),
            },
            "track.remove" => Edit::TrackRemove {
                sequence: s()?,
                track: r("track", "track")?,
            },
            "track.rename" => Edit::TrackRename {
                sequence: s()?,
                track: r("track", "track")?,
                name: a.str("name")?.into(),
            },
            "track.mute" => Edit::TrackMute {
                sequence: s()?,
                track: r("track", "track")?,
                value: a.get("value")?.boolean()?,
            },
            "track.hide" => Edit::TrackHide {
                sequence: s()?,
                track: r("track", "track")?,
                value: a.get("value")?.boolean()?,
            },
            "track.reorder" => Edit::TrackReorder {
                sequence: s()?,
                track: r("track", "track")?,
                index: a.uint("index")? as usize,
            },
            "clip.insert" => Edit::Insert {
                sequence: s()?,
                track: r("track", "track")?,
                asset: r("asset", "asset")?,
                start: a.uint("start")?,
                source: source()?,
                name: a.str("name")?.into(),
                ripple: a.flag("ripple", false)?,
            },
            "clip.move" => Edit::Move {
                sequence: s()?,
                clip: r("clip", "clip")?,
                track: r("track", "track")?,
                start: a.uint("start")?,
            },
            "clip.duplicate" => Edit::Duplicate {
                sequence: s()?,
                clip: r("clip", "clip")?,
                track: r("track", "track")?,
                start: a.uint("start")?,
            },
            "clip.trim" => Edit::Trim {
                sequence: s()?,
                clip: r("clip", "clip")?,
                source: source()?,
            },
            "clip.split" => Edit::Split {
                sequence: s()?,
                clip: r("clip", "clip")?,
                at: a.uint("at")?,
            },
            "clip.remove" => Edit::Remove {
                sequence: s()?,
                clip: r("clip", "clip")?,
                ripple: a.flag("ripple", false)?,
            },
            "transition.add" => Edit::TransitionAdd {
                sequence: s()?,
                kind: a.str("kind")?.into(),
                a_track: r("a_track", "track")?,
                b_track: r("b_track", "track")?,
                range: range()?,
            },
            "transition.patch" => Edit::TransitionPatch {
                sequence: s()?,
                id: r("transition", "transition")?,
                range: range()?,
                reverse: a.get("reverse")?.boolean()?,
            },
            "transition.remove" => Edit::TransitionRemove {
                sequence: s()?,
                id: r("transition", "transition")?,
            },
            "effect.add" => Edit::EffectAdd {
                sequence: s()?,
                clip: r("clip", "clip")?,
                service: a.str("service")?.into(),
                value: value()?,
            },
            "effect.patch" => Edit::EffectPatch {
                sequence: s()?,
                clip: r("clip", "clip")?,
                id: r("effect", "effect")?,
                value: value()?,
            },
            "effect.remove" => Edit::EffectRemove {
                sequence: s()?,
                clip: r("clip", "clip")?,
                id: r("effect", "effect")?,
            },
            "effect.enable" | "effect.disable" => Edit::EffectEnable {
                sequence: s()?,
                clip: r("clip", "clip")?,
                id: r("effect", "effect")?,
                value: op == "effect.enable",
            },
            "keyframe.set" => Edit::KeyframeSet {
                sequence: s()?,
                clip: r("clip", "clip")?,
                effect: r("effect", "effect")?,
                keyframe: Keyframe {
                    frame: a.uint("frame")?,
                    value: value()?,
                    interpolation: if a.str("interpolation")? == "hold" {
                        Interpolation::Hold
                    } else {
                        Interpolation::Linear
                    },
                },
            },
            "keyframe.remove" => Edit::KeyframeRemove {
                sequence: s()?,
                clip: r("clip", "clip")?,
                effect: r("effect", "effect")?,
                frame: a.uint("frame")?,
            },
            "marker.add" => Edit::MarkerAdd {
                sequence: s()?,
                frame: a.uint("frame")?,
                label: a.str("label")?.into(),
            },
            "marker.patch" => Edit::MarkerPatch {
                sequence: s()?,
                id: r("marker", "marker")?,
                frame: a.uint("frame")?,
                label: a.str("label")?.into(),
            },
            "marker.remove" => Edit::MarkerRemove {
                sequence: s()?,
                id: r("marker", "marker")?,
            },
            "audio.volume.set" => Edit::AudioVolume {
                sequence: s()?,
                clip: r("clip", "clip")?,
                value: value()?,
            },
            "audio.fade_in" | "audio.fade_out" => Edit::AudioFade {
                sequence: s()?,
                clip: r("clip", "clip")?,
                frames: a.uint("frames")?,
                fade_in: op == "audio.fade_in",
            },
            _ => return Err(Error::new("NotFound", "Capability implementation missing")),
        })
    }
    fn import_asset(
        &self,
        p: &Project,
        a: &Value,
        probe: Option<&crate::runtime::MediaInfo>,
    ) -> Result<MediaAsset> {
        let name = a.str("name")?.to_owned();
        let (kind, resource, frames, service) = if a.str("kind")? == "color" {
            if a.opt("root").is_some() || a.opt("path").is_some() || a.opt("image_frames").is_some()
            {
                return Err(Error::invalid("Color generators cannot contain file paths"));
            }
            let color = a.str("color")?;
            if !jobs::valid_color(color) {
                return Err(Error::invalid("Unsupported color token"));
            }
            let frames = a.uint("frames")?;
            (
                "color".to_owned(),
                Resource::Color(color.into()),
                frames,
                "color".to_owned(),
            )
        } else {
            if a.opt("color").is_some() || a.opt("frames").is_some() {
                return Err(Error::invalid(
                    "File duration must come from a confined media probe",
                ));
            }
            let root = a.str("root")?;
            let path = a.str("path")?;
            let info = match probe {
                Some(info) => info.clone(),
                None => self.probe_resource(root, path)?,
            };
            let still = info.duration_num == 0
                && info.video
                && info
                    .codecs
                    .iter()
                    .any(|c| matches!(c.as_str(), "png" | "mjpeg"));
            let (frames, kind, service) = if still {
                let f = a.uint("image_frames")?;
                if !self
                    .catalog
                    .as_ref()
                    .is_some_and(|catalog| catalog.has("producers", "pixbuf"))
                {
                    return Err(Error::new("Unavailable", "Image producer is unavailable"));
                }
                (f, "image", "pixbuf")
            } else {
                if a.opt("image_frames").is_some() {
                    return Err(Error::invalid(
                        "image_frames only applies to a probed still image",
                    ));
                }
                (
                    media_frames(&info, p.profile.fps)?,
                    if info.video { "video" } else { "audio" },
                    "avformat",
                )
            };
            (
                kind.into(),
                Resource::Scoped {
                    root: root.into(),
                    path: path.into(),
                },
                frames,
                service.into(),
            )
        };
        if frames == 0 || frames > crate::time::MAX_FRAME {
            return Err(Error::limit("Asset duration must be positive and bounded"));
        }
        Ok(MediaAsset {
            id: String::new(),
            name,
            kind,
            resource,
            frames: Some(frames),
            service,
            original: None,
            proxy: None,
            opaque: false,
        })
    }

    /// Host-mediated, fully read-only observation of the *original* generated
    /// FFV1 and H.264/AAC files. All caller fields are source constraints,
    /// NEVER an executable, output path, filter, public image or permission.
    /// Only static source-free PASS evidence is permitted across the bridge.
    fn av_caption_pixels_verify(&self, a: &Value) -> Result<Value> {
        a.strict(
            &[
                "source_path",
                "source_sha256",
                "source_bytes",
                "master_path",
                "master_sha256",
                "master_bytes",
                "width",
                "height",
                "fps_num",
                "fps_den",
                "frame_count",
                "cues",
            ],
            &[
                "source_path",
                "source_sha256",
                "source_bytes",
                "master_path",
                "master_sha256",
                "master_bytes",
                "width",
                "height",
                "fps_num",
                "fps_den",
                "frame_count",
                "cues",
            ],
        )?;
        let source_path = a.str("source_path")?;
        let master_path = a.str("master_path")?;
        crate::fs::validate_relative(source_path)?;
        crate::fs::validate_relative(master_path)?;
        if !source_path.ends_with(".mkv")
            || !master_path.ends_with(".mp4")
            || source_path == master_path
        {
            return Err(Error::invalid(
                "Caption observer requires distinct original FFV1 and actual MP4 owner artifacts",
            ));
        }
        let source_sha = a.str("source_sha256")?;
        let master_sha = a.str("master_sha256")?;
        if !valid_digest(source_sha) || !valid_digest(master_sha) {
            return Err(Error::invalid(
                "Original caption media SHA-256 is malformed",
            ));
        }
        let source_bytes = a.uint("source_bytes")?;
        let master_bytes = a.uint("master_bytes")?;
        if source_bytes == 0
            || master_bytes == 0
            || source_bytes > crate::caption_pixels::MAX_SOURCE_BYTES
            || master_bytes > crate::caption_pixels::MAX_SOURCE_BYTES
        {
            return Err(Error::limit(
                "Read-only original caption source byte budget",
            ));
        }
        let width =
            u32::try_from(a.uint("width")?).map_err(|_| Error::limit("Caption observer width"))?;
        let height = u32::try_from(a.uint("height")?)
            .map_err(|_| Error::limit("Caption observer height"))?;
        if !(2..=crate::caption_pixels::MAX_WIDTH).contains(&width)
            || !(2..=crate::caption_pixels::MAX_HEIGHT).contains(&height)
            || u64::from(width) * u64::from(height) > 2_073_600
        {
            return Err(Error::limit(
                "Caption observer resolution is not within bounded grammar",
            ));
        }
        let fps_num = u32::try_from(a.uint("fps_num")?)
            .map_err(|_| Error::limit("Caption observer fps numerator"))?;
        let fps_den = u32::try_from(a.uint("fps_den")?)
            .map_err(|_| Error::limit("Caption observer fps denominator"))?;
        let rate = FrameRate::new(fps_num, fps_den)?;
        let frame_count = a.uint("frame_count")?;
        let cues = crate::caption_pixels::admit_cues(a.get("cues")?, frame_count)?;

        // Existing FD-relative owner grant makes symlinks, hardlinks, foreign
        // mount names, traversal and missing input fail BEFORE any ffmpeg.
        let root = self.roots.get("output").ok_or_else(|| {
            Error::new(
                "PermissionDenied",
                "Native caption owner output root is unavailable",
            )
        })?;
        let inputs = PrivateDir::new(&crate::fs::scratch_base())?;
        for (path, expected_hash, expected_bytes, staged_name) in [
            (source_path, source_sha, source_bytes, "original.mkv"),
            (master_path, master_sha, master_bytes, "master.mp4"),
        ] {
            let mut original = root.read_file(path, crate::caption_pixels::MAX_SOURCE_BYTES)?;
            if original.metadata()?.len() != expected_bytes {
                return Err(Error::new(
                    "StaleReference",
                    "Original owner caption video changed its declared byte length",
                ));
            }
            let mut writer = inputs.create(staged_name)?;
            let mut hasher = Sha256::new();
            let mut copied = 0u64;
            let mut chunk = [0u8; 65_536];
            loop {
                let n = original.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                copied = copied
                    .checked_add(n as u64)
                    .filter(|size| *size <= expected_bytes)
                    .ok_or_else(|| {
                        Error::limit("Captioned original media changed during staging")
                    })?;
                hasher.update(&chunk[..n]);
                writer.write_all(&chunk[..n])?;
            }
            writer.sync_all()?;
            drop(writer);
            if copied != expected_bytes || hasher.finish() != expected_hash {
                return Err(Error::new(
                    "StaleReference",
                    "Original caption media SHA-256 changed while staged from owner FD",
                ));
            }
            inputs.seal(staged_name)?;
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            Error::new(
                "Unavailable",
                "Pinned confined native caption decoder is unavailable",
            )
        })?;
        let cancel = AtomicBool::new(false);
        let metadata_work = PrivateDir::new(&crate::fs::scratch_base())?;
        let original =
            runtime.probe(inputs.path(), metadata_work.path(), "original.mkv", &cancel)?;
        let final_media =
            runtime.probe(inputs.path(), metadata_work.path(), "master.mp4", &cancel)?;
        if !original.video
            || original.audio
            || original.width != Some(width)
            || original.height != Some(height)
            || !original.codecs.iter().any(|c| c == "ffv1")
            || original.frames.is_some_and(|frames| frames != frame_count)
            || media_frames(&original, rate)? != frame_count
            || !final_media.video
            || !final_media.audio
            || final_media.width != Some(width)
            || final_media.height != Some(height)
            || !final_media.codecs.iter().any(|c| c == "h264")
            || !final_media.codecs.iter().any(|c| c == "aac")
            || final_media.sample_rate != Some(48_000)
            || final_media.channels != Some(2)
            || final_media
                .frames
                .is_some_and(|frames| frames != frame_count)
            || media_frames(&final_media, rate)? != frame_count
        {
            return Err(Error::new(
                "Conflict",
                "Owner FFV1 or H.264/AAC decoded media does not match the bounded source clock and stream grammar",
            ));
        }

        let mut samples = Vec::new();
        for cue in cues {
            let prior = runtime.decoded_native_rgb_frame(
                inputs.path(),
                "original.mkv",
                cue.start - 1,
                width,
                height,
                &cancel,
            )?;
            let source = runtime.decoded_native_rgb_frame(
                inputs.path(),
                "original.mkv",
                cue.start,
                width,
                height,
                &cancel,
            )?;
            let master = runtime.decoded_native_rgb_frame(
                inputs.path(),
                "master.mp4",
                cue.start,
                width,
                height,
                &cancel,
            )?;
            samples.push(crate::caption_pixels::verify_mask(
                &prior, &source, &master, width, height, cue.start,
            )?);
            if cue.end - cue.start > 1 {
                let final_source = runtime.decoded_native_rgb_frame(
                    inputs.path(),
                    "original.mkv",
                    cue.end - 1,
                    width,
                    height,
                    &cancel,
                )?;
                let final_master = runtime.decoded_native_rgb_frame(
                    inputs.path(),
                    "master.mp4",
                    cue.end - 1,
                    width,
                    height,
                    &cancel,
                )?;
                samples.push(crate::caption_pixels::verify_mask(
                    &prior,
                    &final_source,
                    &final_master,
                    width,
                    height,
                    cue.end - 1,
                )?);
            }
            if cue.end < frame_count {
                let inactive_source = runtime.decoded_native_rgb_frame(
                    inputs.path(),
                    "original.mkv",
                    cue.end,
                    width,
                    height,
                    &cancel,
                )?;
                let inactive_master = runtime.decoded_native_rgb_frame(
                    inputs.path(),
                    "master.mp4",
                    cue.end,
                    width,
                    height,
                    &cancel,
                )?;
                crate::caption_pixels::verify_inactive(
                    &prior,
                    &inactive_source,
                    &inactive_master,
                    width,
                    height,
                )?;
            }
        }
        Ok(crate::caption_pixels::proof(
            source_sha,
            master_sha,
            frame_count,
            &samples,
        ))
    }

    fn audio_derive(&self, a: &Value) -> Result<Value> {
        use crate::runtime::{
            AUDIO_DERIVATIVE_METADATA_LIMIT, AudioDerivativeExecution, AudioDerivativeProfile,
            finish_audio_derivative_original, preflight_audio_derivative_custody,
            retain_audio_derivative_original,
        };
        let profile = AudioDerivativeProfile::parse(a.str("profile")?)?;
        let source = a.get("source")?;
        if source.str("root")? != "media" {
            return Err(Error::new(
                "PermissionDenied",
                "Audio derivative source must use the delegated media Root",
            ));
        }
        let path = source.str("path")?;
        crate::fs::validate_relative(path)?;
        let expected_sha256 = source.str("sha256")?;
        if !valid_digest(expected_sha256) {
            return Err(Error::invalid("Audio source digest is malformed"));
        }
        let expected_bytes = source.uint("size_bytes")?;
        if expected_bytes < 44 || expected_bytes > profile.input_limit() as u64 {
            return Err(Error::limit(
                "Audio source byte expectation exceeds its profile",
            ));
        }
        let frames = source.uint("sample_frames")?;
        profile.output_frames(frames)?;
        let layout = profile.source_layout();
        if source.uint("sample_rate")? != u64::from(layout.0)
            || source.uint("channels")? != u64::from(layout.1)
        {
            return Err(Error::unsupported(
                "Audio source expectation differs from the selected profile",
            ));
        }
        let output_path = a.str("output_path")?;
        let output = self
            .roots
            .get("output")
            .ok_or_else(|| Error::new("PermissionDenied", "Audio output Root is absent"))?;
        preflight_audio_derivative_custody(output, output_path, false)?;
        let media = self
            .roots
            .get("media")
            .ok_or_else(|| Error::new("PermissionDenied", "Audio media Root is absent"))?;
        let bytes = media.read(path, profile.input_limit())?;
        if bytes.len() as u64 != expected_bytes || sha256(&bytes) != expected_sha256 {
            return Err(Error::new(
                "StaleReference",
                "Audio source bytes changed before conversion",
            ));
        }
        let observed_source = profile.inspect_source(&bytes, frames)?;
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            Error::new(
                "Unavailable",
                "Audio derivation requires the existing pinned confined FFmpeg runtime",
            )
        })?;
        let mut phase = "source-validated";
        let mut mutation_started = false;
        let mut source_artifact: Option<crate::fs::Artifact> = None;
        let mut output_original: Option<crate::fs::Artifact> = None;
        let mut published: Option<crate::fs::Artifact> = None;
        let mut output_absence_observed = false;
        let mut output_capture_error = None;
        let original = (|| -> Result<Value> {
            let inputs = PrivateDir::new(&crate::fs::scratch_base())?;
            let work = PrivateDir::new(&crate::fs::scratch_base())?;
            let mut staged = inputs.create("source.wav")?;
            staged.write_all(&bytes)?;
            staged.flush()?;
            staged.sync_all()?;
            drop(staged);
            inputs.seal("source.wav")?;
            let input_root = Root::open(inputs.path(), true, false)?;
            if input_root.read("source.wav", profile.input_limit())? != bytes {
                return Err(Error::new(
                    "StaleReference",
                    "Staged audio source differs from its original",
                ));
            }
            phase = "source-original-publication";
            mutation_started = true;
            source_artifact = Some(output.publish_verified(
                "output",
                &format!("{output_path}.audio-derive.source.original.wav"),
                bytes.as_slice(),
                profile.input_limit() as u64,
                expected_sha256,
                expected_bytes,
            )?);
            let native = runtime.derive_audio(
                AudioDerivativeExecution {
                    inputs: inputs.path(),
                    work: work.path(),
                    output,
                    output_path,
                    source_sha256: expected_sha256,
                    profile,
                },
                &AtomicBool::new(false),
            );
            phase = "output-original-read";
            let candidate = (|| -> Result<Vec<u8>> {
                let root = Root::open(work.path(), true, false)?;
                let candidate = match root.read("derived.wav", profile.output_limit()) {
                    Ok(bytes) => bytes,
                    Err(error) => {
                        output_absence_observed = error.code == "NotFound";
                        return Err(error);
                    }
                };
                output_original = Some(retain_audio_derivative_original(
                    output,
                    &format!("{output_path}.audio-derive.output.original.wav"),
                    &candidate,
                    profile.output_limit(),
                )?);
                Ok(candidate)
            })();
            if let Err(error) = &candidate {
                output_capture_error = Some(serde_json::json!({
                    "code":error.code,"message":error.message,"outcome_known":error.outcome_known
                }));
            }
            // Retain a returned partial/empty candidate even when FFmpeg failed.
            // Failure to capture it must never replace the original native error.
            // The native invocation remains the first causal error even though
            // the separate candidate readback was attempted afterwards.
            if native.is_err() {
                phase = "native-conversion";
            }
            let native = native?;
            let candidate = candidate?;
            phase = "source-revalidation";
            if input_root.read("source.wav", profile.input_limit())? != bytes
                || media.read(path, profile.input_limit())? != bytes
            {
                return Err(Error::new(
                    "StaleReference",
                    "Original or staged audio changed during conversion",
                ));
            }
            let candidate_sha256 = sha256(&candidate);
            phase = "output-byte-validation";
            let observed_target = profile.inspect_target(&candidate, frames)?;
            if u128::from(observed_source.sample_frames) * u128::from(observed_target.sample_rate)
                != u128::from(observed_target.sample_frames)
                    * u128::from(observed_source.sample_rate)
            {
                return Err(Error::new(
                    "Conflict",
                    "Audio derivative does not conserve exact duration",
                ));
            }
            phase = "final-publication";
            published = Some(output.publish_verified(
                "output",
                output_path,
                candidate.as_slice(),
                profile.output_limit() as u64,
                &candidate_sha256,
                candidate.len() as u64,
            )?);
            let artifact = published
                .as_ref()
                .ok_or_else(|| Error::new("Internal", "Audio Artifact absent"))?;
            if output.digest(output_path, profile.output_limit() as u64)? != artifact.sha256 {
                return Err(Error::new(
                    "StaleReference",
                    "Published audio derivative changed before readback",
                ));
            }
            phase = "validated-and-published";
            Ok(obj([
                ("schema", "semwright.mlt-audio-derivative/1".into()),
                ("profile", profile.id().into()),
                ("source_sha256", expected_sha256.into()),
                ("recipe_sha256", native.recipe_sha256.into()),
                ("runtime_sha256", native.runtime_sha256.into()),
                ("source", observed_source.json()),
                ("target", observed_target.json()),
                ("artifact", artifact.json()),
                (
                    "original_source",
                    source_artifact
                        .as_ref()
                        .ok_or_else(|| Error::new("Internal", "Audio original source absent"))?
                        .json(),
                ),
                (
                    "original_output",
                    output_original
                        .as_ref()
                        .ok_or_else(|| Error::new("Internal", "Audio original output absent"))?
                        .json(),
                ),
                (
                    "process_originals",
                    array(native.originals.iter().map(crate::fs::Artifact::json)),
                ),
                ("process_capture_complete", true.into()),
            ]))
        })();
        let original = original.map_err(|mut error| {
            if mutation_started {
                error.outcome_known = false;
            }
            error
        });
        let identity = |artifact: &crate::fs::Artifact| {
            serde_json::json!({
                "root":artifact.root,"path":artifact.path,"sha256":artifact.sha256,"bytes":artifact.bytes
            })
        };
        let terminal = serde_json::json!({
            "schema":"semwright.audio-derivative-operation-original/1",
            "profile":profile.id(),"output_path":output_path,
            "source_sha256":expected_sha256,"source_bytes":expected_bytes,
            "phase":phase,"mutation_started":mutation_started,
            "source_original":source_artifact.as_ref().map(identity),
            "output_original":output_original.as_ref().map(identity),
            "output_absence_observed":output_absence_observed,
            "output_capture_error":output_capture_error,
            "published":published.as_ref().map(identity),
            "operation_succeeded":original.is_ok(),
            "original_error":original.as_ref().err().map(|error| serde_json::json!({
                "code":error.code,"message":error.message,"outcome_known":error.outcome_known
            })),
            "native_execution_retried":false,"physical_acceptance":false
        });
        let retained = serde_json::to_vec(&terminal)
            .map_err(|_| Error::invalid("Audio operation terminal serialization failed"))
            .and_then(|bytes| {
                retain_audio_derivative_original(
                    output,
                    &format!("{output_path}.audio-derive.operation.original.json"),
                    &bytes,
                    AUDIO_DERIVATIVE_METADATA_LIMIT,
                )
            })
            .map(|_| ());
        finish_audio_derivative_original(original, retained)
    }

    /// The driver runs this in a background Host job. Here it finishes before it returns.
    fn av_join(&self, a: &Value) -> Result<Value> {
        let request = crate::join::JoinRequest::parse(a)?;
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            Error::new(
                "Unavailable",
                "Joining parts requires the pinned confined FFmpeg runtime",
            )
        })?;
        let created_at = jobs::now();
        let result = crate::join::join(&self.roots, runtime, &request)?;
        Ok(crate::join::JoinSnapshot {
            job: format!("join:{}", random_id()?),
            output: request.output_path.clone(),
            parts: request.parts(),
            frames: request.frames(),
            state: jobs::State::Succeeded,
            created_at,
            completed_at: Some(jobs::now()),
            result: Some(result),
            error: None,
            cancellation_requested: false,
        }
        .json())
    }

    fn av_mux(&self, a: &Value) -> Result<Value> {
        a.strict(
            &[
                "video_root",
                "video_path",
                "video_sha256",
                "audio_root",
                "audio_path",
                "audio_sha256",
                "width",
                "height",
                "fps_num",
                "fps_den",
                "frame_count",
                "sample_rate",
                "channels",
                "profile",
                "output_path",
                "max_bytes",
            ],
            &[
                "video_root",
                "video_path",
                "video_sha256",
                "audio_root",
                "audio_path",
                "audio_sha256",
                "width",
                "height",
                "fps_num",
                "fps_den",
                "frame_count",
                "sample_rate",
                "channels",
                "profile",
                "output_path",
                "max_bytes",
            ],
        )?;
        let video_root = a.str("video_root")?;
        let video_path = a.str("video_path")?;
        let video_sha256 = a.str("video_sha256")?;
        let audio_root = a.str("audio_root")?;
        let audio_path = a.str("audio_path")?;
        let audio_sha256 = a.str("audio_sha256")?;
        for root in [video_root, audio_root] {
            if !matches!(root, "project" | "media" | "output") {
                return Err(Error::new(
                    "PermissionDenied",
                    "AV media root is not owner-granted",
                ));
            }
        }
        for path in [video_path, audio_path] {
            crate::fs::validate_relative(path)?;
        }
        if !valid_digest(video_sha256) || !valid_digest(audio_sha256) {
            return Err(Error::invalid("AV media SHA-256 is malformed"));
        }
        if video_root == audio_root && video_path == audio_path {
            return Err(Error::invalid(
                "AV video and audio must be distinct verified artifacts",
            ));
        }

        let width = u32::try_from(a.uint("width")?).map_err(|_| Error::limit("AV width"))?;
        let height = u32::try_from(a.uint("height")?).map_err(|_| Error::limit("AV height"))?;
        let fps_num =
            u32::try_from(a.uint("fps_num")?).map_err(|_| Error::limit("AV fps numerator"))?;
        let fps_den =
            u32::try_from(a.uint("fps_den")?).map_err(|_| Error::limit("AV fps denominator"))?;
        let rate = FrameRate::new(fps_num, fps_den)?;
        let frame_count = a.uint("frame_count")?;
        if frame_count == 0 || frame_count > 36_000 {
            return Err(Error::limit("AV frame count"));
        }
        let sample_rate =
            u32::try_from(a.uint("sample_rate")?).map_err(|_| Error::limit("AV sample rate"))?;
        let channels =
            u16::try_from(a.uint("channels")?).map_err(|_| Error::limit("AV channel count"))?;
        if sample_rate != 48_000 || channels != 2 {
            return Err(Error::unsupported(
                "MLT AV mux currently certifies only 48 kHz stereo final masters",
            ));
        }
        if a.str("profile")? != "h264-aac-mp4" {
            return Err(Error::unsupported(
                "MLT AV mux currently certifies only the h264-aac-mp4 delivery profile",
            ));
        }
        let output_path = a.str("output_path")?;
        crate::fs::validate_relative(output_path)?;
        if !output_path.ends_with(".mp4") {
            return Err(Error::invalid("H.264/AAC AV output must use .mp4"));
        }
        let max_bytes = a.uint("max_bytes")?;
        if max_bytes == 0 || max_bytes > jobs::MAX_ARTIFACT_BYTES {
            return Err(Error::limit("AV mux artifact byte budget"));
        }

        let output_root = self
            .roots
            .get("output")
            .ok_or_else(|| Error::new("PermissionDenied", "AV output root absent"))?;
        let auxiliary_scope = format!("{output_path}.av-aux");
        let (mut auxiliary_inputs, mut auxiliary_work) =
            output_root.create_original_workspaces(&auxiliary_scope)?;
        let auxiliary_input_root = auxiliary_inputs.owned_root(true, false)?;
        let auxiliary_work_root = auxiliary_work.owned_root(true, true)?;
        let mut raw_originals = crate::originals::VideoOriginals::new_av_auxiliary(
            output_root,
            &auxiliary_work_root,
            output_path,
            max_bytes,
        )?;
        raw_originals.declare_workspaces(
            &auxiliary_inputs,
            &auxiliary_work,
            &[
                ("video-probe.bin".into(), jobs::MAX_MEDIA_BYTES + 1),
                ("audio-probe.bin".into(), jobs::MAX_MEDIA_BYTES + 1),
                ("master.mp4".into(), max_bytes),
            ],
        )?;
        let mut process_originals_complete = true;
        let mut completed_process_groups = 0usize;
        let mut process_secondary_errors = Vec::new();
        let mut master_sha256 = None;
        // The original two probes, render, audio extraction and publication
        // all finish inside this Result before either persistent owner drops.
        let original = (|| -> Result<Value> {
            let video_info = self.probe_owned_av_resource(
                video_root,
                video_path,
                video_sha256,
                "video-probe.bin",
                0,
                output_root,
                &auxiliary_scope,
                &auxiliary_inputs,
                &auxiliary_work,
                &auxiliary_input_root,
                &auxiliary_work_root,
                &mut process_originals_complete,
                &mut completed_process_groups,
                &mut process_secondary_errors,
            )?;
            let audio_info = self.probe_owned_av_resource(
                audio_root,
                audio_path,
                audio_sha256,
                "audio-probe.bin",
                1,
                output_root,
                &auxiliary_scope,
                &auxiliary_inputs,
                &auxiliary_work,
                &auxiliary_input_root,
                &auxiliary_work_root,
                &mut process_originals_complete,
                &mut completed_process_groups,
                &mut process_secondary_errors,
            )?;
            if !video_info.video
                || video_info.audio
                || video_info.codecs.len() != 1
                || video_info.codecs[0] != "ffv1"
                || video_info.width != Some(width)
                || video_info.height != Some(height)
                || video_info
                    .frames
                    .is_some_and(|frames| frames != frame_count)
                || media_frames(&video_info, rate)? != frame_count
            {
                return Err(Error::new(
                    "Conflict",
                    "Verified Motion mezzanine does not match the AV delivery profile",
                ));
            }
            if !audio_info.audio
                || audio_info.video
                || audio_info.sample_rate != Some(sample_rate)
                || audio_info.channels != Some(channels)
                || media_frames(&audio_info, rate)? != frame_count
            {
                return Err(Error::new(
                    "Conflict",
                    "Verified audio master does not match 48 kHz stereo AV duration",
                ));
            }

            let runtime = self.runtime.as_ref().ok_or_else(|| {
                Error::new(
                    "Unavailable",
                    "AV mux requires the pinned confined MLT/ffprobe/ffmpeg runtime",
                )
            })?;
            let mut project = Project::new(Profile {
                width,
                height,
                fps: rate,
                progressive: true,
                sample_aspect: (1, 1),
                display_aspect: (width, height),
                colorspace: 709,
                audio_channels: u32::from(channels),
            })?;
            let range = FrameRange::new(0, frame_count)?;
            project.assets.insert(
                "av-video".into(),
                MediaAsset {
                    id: "av-video".into(),
                    name: "Verified Motion mezzanine".into(),
                    kind: "video".into(),
                    resource: Resource::Scoped {
                        root: video_root.into(),
                        path: video_path.into(),
                    },
                    frames: Some(frame_count),
                    service: "avformat".into(),
                    original: None,
                    proxy: None,
                    opaque: false,
                },
            );
            project.assets.insert(
                "av-audio".into(),
                MediaAsset {
                    id: "av-audio".into(),
                    name: "Verified final audio master".into(),
                    kind: "audio".into(),
                    resource: Resource::Scoped {
                        root: audio_root.into(),
                        path: audio_path.into(),
                    },
                    frames: Some(frame_count),
                    service: "avformat".into(),
                    original: None,
                    proxy: None,
                    opaque: false,
                },
            );
            project.sequences[0].tracks = vec![
                Track {
                    id: "av-video-track".into(),
                    name: "Video".into(),
                    kind: "video".into(),
                    muted: false,
                    hidden: false,
                    lanes: vec![Timeline {
                        id: "av-video-lane".into(),
                        clips: vec![Clip {
                            id: "av-video-clip".into(),
                            name: "Verified Motion".into(),
                            asset: "av-video".into(),
                            start: 0,
                            source: range,
                            effects: vec![],
                            binding: None,
                            speed: (1, 1),
                        }],
                    }],
                    effects: vec![],
                    opaque: false,
                },
                Track {
                    id: "av-audio-track".into(),
                    name: "Audio".into(),
                    kind: "audio".into(),
                    muted: false,
                    hidden: false,
                    lanes: vec![Timeline {
                        id: "av-audio-lane".into(),
                        clips: vec![Clip {
                            id: "av-audio-clip".into(),
                            name: "Verified final mix".into(),
                            asset: "av-audio".into(),
                            start: 0,
                            source: range,
                            effects: vec![],
                            binding: None,
                            speed: (1, 1),
                        }],
                    }],
                    effects: vec![],
                    opaque: false,
                },
            ];
            project.validate()?;
            let render_profile = RenderProfile {
                id: "av-h264-aac",
                width: Some(width),
                height: Some(height),
                video_codec: Some("libx264"),
                audio_codec: Some("aac"),
                container: "mp4",
                extension: "mp4",
            };
            let pins = BTreeMap::from([
                ("av-video".into(), video_sha256.into()),
                ("av-audio".into(), audio_sha256.into()),
            ]);
            let cancel = AtomicBool::new(false);
            let native = jobs::render_sync_pinned(
                runtime,
                project,
                "sequence0",
                &render_profile,
                output_path,
                self.roots.as_ref(),
                &cancel,
                &pins,
                max_bytes,
            )?;
            let jobs::RenderedOutput {
                artifact,
                media,
                native_input,
                native_input_sources,
                color_observation,
            } = native;
            master_sha256 = Some(artifact.sha256.clone());
            let native_input =
                native_input.ok_or_else(|| Error::invalid("AV native input was not retained"))?;
            let color_observation = color_observation
                .ok_or_else(|| Error::invalid("AV full video observation missing"))?;
            if !media.video
                || !media.audio
                || media.width != Some(width)
                || media.height != Some(height)
                || media.frames.is_some_and(|frames| frames != frame_count)
                || media.sample_rate != Some(sample_rate)
                || media.channels != Some(channels)
                || media.audio_sample_frames.is_none()
                || media_frames(&media, rate)? != frame_count
                || !media.codecs.iter().any(|codec| codec == "h264")
                || !media.codecs.iter().any(|codec| codec == "aac")
            {
                return Err(Error::new(
                    "BackendFailed",
                    "Encoded AV master failed post-mux stream/profile verification",
                ));
            }
            let mut master = output_root.read_file(output_path, max_bytes)?;
            let mut staged = auxiliary_inputs.create("master.mp4")?;
            let mut staged_hash = Sha256::new();
            let mut staged_bytes = 0u64;
            let mut buffer = [0u8; 65_536];
            loop {
                let count = master.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                staged_bytes = staged_bytes
                    .checked_add(count as u64)
                    .filter(|size| *size <= max_bytes)
                    .ok_or_else(|| Error::limit("AV master decode snapshot exceeds byte budget"))?;
                staged_hash.update(&buffer[..count]);
                staged.write_all(&buffer[..count])?;
            }
            staged.flush()?;
            staged.sync_all()?;
            drop(staged);
            if staged_hash.finish() != artifact.sha256 {
                return Err(Error::new(
                    "StaleReference",
                    "Published AV master changed before final-audio decode",
                ));
            }
            auxiliary_inputs.seal("master.mp4")?;
            let custody = crate::runtime::Ffv1ProcessCustody::with_owned_work(
                output_root,
                &auxiliary_scope,
                &artifact.sha256,
                crate::originals::VideoOriginalKind::AvAudioDecode,
                &auxiliary_work_root,
            )?;
            let decoded = runtime.extract_audio_observed(
                auxiliary_inputs.path(),
                auxiliary_work.path(),
                "master.mp4",
                sample_rate,
                channels,
                &cancel,
                max_bytes,
                Some(&custody),
            );
            let decoded = custody.complete(decoded);
            process_originals_complete &= custody.original_capture_complete();
            completed_process_groups += 1;
            if let Some(error) = custody.secondary_report() {
                process_secondary_errors.push(error);
            }
            let decoded_media = decoded?;
            let decoded_path = format!(
                "{}.decoded.wav",
                output_path
                    .strip_suffix(".mp4")
                    .ok_or_else(|| Error::invalid("AV master path lost .mp4 suffix"))?
            );
            let decoded_source = auxiliary_work_root.read_file("decoded-audio.wav", max_bytes)?;
            let decoded_artifact =
                output_root.publish("output", &decoded_path, decoded_source, max_bytes)?;

            Ok(obj([
                ("artifact", artifact.json()),
                ("native_input", native_input.json()),
                (
                    "native_input_sources",
                    array(native_input_sources.iter().map(crate::fs::Artifact::json)),
                ),
                ("color_observation", color_observation.json()),
                ("decoded_audio", decoded_artifact.json()),
                ("decoded_audio_media", decoded_media.json()),
                (
                    "decoded_audio_sample_frames",
                    decoded_media
                        .audio_sample_frames
                        .ok_or_else(|| {
                            Error::new(
                                "BackendFailed",
                                "Decoded final audio WAV sample count missing",
                            )
                        })?
                        .into(),
                ),
                ("profile", "h264-aac-mp4".into()),
                ("frame_count", frame_count.into()),
                ("fps_num", u64::from(rate.num).into()),
                ("fps_den", u64::from(rate.den).into()),
                ("sample_rate", u64::from(sample_rate).into()),
                ("channels", u64::from(channels).into()),
                (
                    "audio_sample_frames",
                    media
                        .audio_sample_frames
                        .ok_or_else(|| {
                            Error::new("BackendFailed", "Final audio sample count missing")
                        })?
                        .into(),
                ),
                ("media", media.json()),
                ("video_sha256", video_sha256.into()),
                ("audio_sha256", audio_sha256.into()),
            ]))
        })();
        raw_originals.finish(
            original,
            master_sha256.as_deref(),
            process_originals_complete && completed_process_groups == 3,
            &process_secondary_errors,
            &mut auxiliary_inputs,
            &mut auxiliary_work,
            &auxiliary_input_root,
            &auxiliary_work_root,
        )
    }

    fn frames_encode(&self, a: &Value) -> Result<Value> {
        a.strict(
            &[
                "root",
                "manifest_path",
                "expected_manifest_sha256",
                "output_path",
                "max_bytes",
            ],
            &[
                "root",
                "manifest_path",
                "expected_manifest_sha256",
                "output_path",
                "max_bytes",
            ],
        )?;
        let root_name = a.str("root")?;
        if !matches!(root_name, "project" | "media" | "output") {
            return Err(Error::new(
                "PermissionDenied",
                "Motion frame manifest root is not granted",
            ));
        }
        let manifest_path = a.str("manifest_path")?;
        crate::fs::validate_relative(manifest_path)?;
        let expected_manifest_sha256 = a.str("expected_manifest_sha256")?;
        if !valid_digest(expected_manifest_sha256) {
            return Err(Error::invalid("Motion frame manifest digest is malformed"));
        }
        let output_path = a.str("output_path")?;
        crate::fs::validate_relative(output_path)?;
        if !output_path.ends_with(".mkv") {
            return Err(Error::invalid("Motion mezzanine output must use .mkv"));
        }
        let max_bytes = a.uint("max_bytes")?;
        if max_bytes == 0 || max_bytes > jobs::MAX_ARTIFACT_BYTES {
            return Err(Error::limit("Motion mezzanine output byte budget"));
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            Error::new(
                "Unavailable",
                "Frame encoding requires the pinned confined ffmpeg runtime",
            )
        })?;
        let mount = self
            .roots
            .get(root_name)
            .ok_or_else(|| Error::new("PermissionDenied", "Motion frame root absent"))?;
        let manifest_bytes = mount.read(manifest_path, 8 * 1024 * 1024)?;
        if sha256(&manifest_bytes) != expected_manifest_sha256 {
            return Err(Error::new(
                "StaleReference",
                "Motion frame manifest digest changed before encoding",
            ));
        }
        let manifest: serde_json::Value = serde_json::from_slice(&manifest_bytes)
            .map_err(|_| Error::invalid("Motion frame manifest is malformed"))?;
        let plan = manifest
            .get("plan")
            .and_then(serde_json::Value::as_object)
            .ok_or_else(|| Error::invalid("Motion frame manifest omitted render plan"))?;
        crate::color::require_srgb_plan(plan)?;
        let required_u64 = |name: &str| -> Result<u64> {
            plan.get(name)
                .and_then(serde_json::Value::as_u64)
                .ok_or_else(|| Error::invalid(format!("Motion render plan omitted {name}")))
        };
        let width = u32::try_from(required_u64("width")?)
            .map_err(|_| Error::limit("Motion render width"))?;
        let height = u32::try_from(required_u64("height")?)
            .map_err(|_| Error::limit("Motion render height"))?;
        let fps_num = u32::try_from(required_u64("fps")?)
            .map_err(|_| Error::limit("Motion render fps numerator"))?;
        let fps_den = u32::try_from(
            plan.get("fps_denominator")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(1),
        )
        .map_err(|_| Error::limit("Motion render fps denominator"))?;
        let first_frame = required_u64("first_frame")?;
        let frame_count = required_u64("frame_count")?;
        if frame_count == 0
            || frame_count > 36_000
            || first_frame
                .checked_add(frame_count)
                .is_none_or(|end| end > 100_000_000)
        {
            return Err(Error::limit("Motion frame manifest count/range"));
        }
        let frames = manifest
            .get("frames")
            .and_then(serde_json::Value::as_array)
            .ok_or_else(|| Error::invalid("Motion frame manifest omitted frames"))?;
        if frames.len() as u64 != frame_count {
            return Err(Error::new(
                "Conflict",
                "Motion frame manifest count does not match its render plan",
            ));
        }
        crate::color::observation_budget(width, height, frame_count)?;
        let output = self
            .roots
            .get("output")
            .ok_or_else(|| Error::new("Unavailable", "Output mount is absent"))?;
        if !output.readable || !output.writable {
            return Err(Error::new(
                "PermissionDenied",
                "Complete readback requires readable/writable output",
            ));
        }
        crate::color::preflight_observation_output(
            output,
            output_path,
            width,
            height,
            frame_count,
            false,
        )?;
        let parent = manifest_path
            .rsplit_once('/')
            .map(|(parent, _)| parent)
            .unwrap_or("");
        let (mut inputs, mut work) = output.create_original_workspaces(output_path)?;
        let staged_root = inputs.owned_root(true, false)?;
        let work_root = work.owned_root(true, true)?;
        let mut raw_originals = crate::originals::VideoOriginals::new(
            output,
            &work_root,
            output_path,
            (width, height),
            frame_count,
            "mezzanine.mkv",
            crate::originals::VideoOriginalKind::MotionFrames,
            0,
        )?;
        let input_members = (0..frame_count)
            .map(|index| {
                first_frame
                    .checked_add(index)
                    .map(|number| (format!("{number:06}.png"), 32 * 1024 * 1024))
                    .ok_or_else(|| Error::limit("Owned Motion input roster overflow"))
            })
            .collect::<Result<Vec<(String, u64)>>>()?;
        raw_originals.declare_workspaces(&inputs, &work, &input_members)?;
        if work_root.available_bytes_for("mezzanine.mkv")? < raw_originals.required_free_bytes {
            return Err(Error::limit(
                "Scratch filesystem lacks complete-readback peak space",
            ));
        }
        let mut total = 0u64;
        for (index, frame) in frames.iter().enumerate() {
            let index_u64 = index as u64;
            let actual_canvas = frame.get("canvas_color").ok_or_else(|| {
                Error::new(
                    "Unsupported",
                    "Original Motion manifest lacks actual canvas color observations",
                )
            })?;
            semwright_driver_motion_canvas::security::validate_canvas_color_evidence(
                actual_canvas,
                width,
                height,
                "srgb",
            )
            .map_err(|_| {
                Error::new(
                    "Unsupported",
                    "Original Motion canvas is not observed sRGB; no color inferred from plan",
                )
            })?;
            if frame.get("index").and_then(serde_json::Value::as_u64) != Some(index_u64) {
                return Err(Error::invalid(
                    "Motion frame manifest index is not contiguous",
                ));
            }
            let number = first_frame
                .checked_add(index_u64)
                .ok_or_else(|| Error::limit("Motion frame number overflow"))?;
            let expected_file = format!("frames/{number:06}.png");
            let file = frame
                .get("file")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| Error::invalid("Motion frame manifest omitted file"))?;
            if file != expected_file {
                return Err(Error::invalid(
                    "Motion frame manifest contains an unexpected basename",
                ));
            }
            let expected_bytes = frame
                .get("bytes")
                .and_then(serde_json::Value::as_u64)
                .filter(|bytes| *bytes > 8 && *bytes <= 32 * 1024 * 1024)
                .ok_or_else(|| Error::limit("Motion PNG byte budget"))?;
            let expected_sha256 = frame
                .get("sha256")
                .and_then(serde_json::Value::as_str)
                .filter(|digest| valid_digest(digest))
                .ok_or_else(|| Error::invalid("Motion PNG digest is malformed"))?;
            let source_path = if parent.is_empty() {
                file.to_owned()
            } else {
                format!("{parent}/{file}")
            };
            crate::fs::validate_relative(&source_path)?;
            let mut source = mount.read_file(&source_path, expected_bytes)?;
            let destination_name = format!("{number:06}.png");
            let mut destination = inputs.create(&destination_name)?;
            let mut hasher = Sha256::new();
            let mut size = 0u64;
            let mut signature = Vec::with_capacity(8);
            let mut buffer = [0u8; 65_536];
            loop {
                let count = source.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                if signature.len() < 8 {
                    let needed = 8 - signature.len();
                    signature.extend_from_slice(&buffer[..count.min(needed)]);
                }
                size = size
                    .checked_add(count as u64)
                    .ok_or_else(|| Error::limit("Motion PNG size overflow"))?;
                total = total
                    .checked_add(count as u64)
                    .ok_or_else(|| Error::limit("Motion frame-set size overflow"))?;
                if size > expected_bytes || total > jobs::MAX_JOB_INPUT_BYTES {
                    return Err(Error::limit("Motion frame-set staging budget"));
                }
                hasher.update(&buffer[..count]);
                destination.write_all(&buffer[..count])?;
            }
            destination.sync_all()?;
            drop(destination);
            if size != expected_bytes
                || hasher.finish() != expected_sha256
                || signature.as_slice() != b"\x89PNG\r\n\x1a\n"
            {
                return Err(Error::new(
                    "StaleReference",
                    "Motion PNG bytes no longer match the verified render manifest",
                ));
            }
            inputs.seal(&destination_name)?;
            let original_png = staged_root.read(&destination_name, crate::color::PNG_LIMIT)?;
            crate::color::inspect_source_png(&original_png, width, height)?;
        }
        let cancel = AtomicBool::new(false);
        // Uses only the already-admitted output Root. Stage originals are
        // published before PrivateDir drops, including the original error path.
        let custody = crate::runtime::Ffv1ProcessCustody::with_owned_work(
            output,
            output_path,
            expected_manifest_sha256,
            crate::originals::VideoOriginalKind::MotionFrames,
            &work_root,
        )?;
        let original = (|| -> Result<Value> {
            let encoded = runtime.encode_frames_observed(
                inputs.path(),
                work.path(),
                first_frame,
                frame_count,
                fps_num,
                fps_den,
                width,
                height,
                &cancel,
                Some(&custody),
            )?;
            let observed = &encoded.observation;
            let source_binding = serde_json::json!({
                "source_kind":"motion_canvas_frame_manifest_bytes","root":root_name,
                "path":manifest_path,"sha256":expected_manifest_sha256,"bytes":manifest_bytes.len(),
                "source_first_frame":first_frame,
            });
            let observation = crate::color::publish_observation(
                observed,
                &work_root,
                output,
                output_path,
                source_binding,
                None,
                (width, height),
                fps_num,
                fps_den,
                &cancel,
            )?;
            let artifact = output.publish_verified(
                "output",
                output_path,
                work_root.read_file("mezzanine.mkv", max_bytes)?,
                max_bytes,
                &observed.video_sha256,
                observed.video_bytes,
            )?;
            crate::color::verify_published_video(output, &artifact)?;
            Ok(obj([
                ("artifact", artifact.json()),
                ("color_observation", observation.json()),
                ("source_manifest_sha256", expected_manifest_sha256.into()),
                ("codec", "ffv1".into()),
                ("container", "matroska".into()),
                (
                    "frame_count",
                    (observed.frame_rgba_sha256.len() as u64).into(),
                ),
                ("width", u64::from(width).into()),
                ("height", u64::from(height).into()),
                ("fps_num", u64::from(fps_num).into()),
                ("fps_den", u64::from(fps_den).into()),
                ("media", encoded.media.json()),
            ]))
        })();
        let original = custody.complete(original);
        let process_secondary_errors = custody.secondary_report().into_iter().collect::<Vec<_>>();
        raw_originals.finish(
            original,
            Some(expected_manifest_sha256),
            custody.original_capture_complete(),
            &process_secondary_errors,
            &mut inputs,
            &mut work,
            &staged_root,
            &work_root,
        )
    }

    fn sync_probe(&self, a: &Value) -> Result<Value> {
        a.strict(
            &[
                "root",
                "path",
                "expected_sha256",
                "window_us",
                "cues",
                "full_scan",
            ],
            &["root", "path", "expected_sha256", "window_us", "cues"],
        )?;
        let root_name = a.str("root")?;
        if !matches!(root_name, "project" | "media" | "output") {
            return Err(Error::new(
                "PermissionDenied",
                "Sync media root not granted",
            ));
        }
        let path = a.str("path")?;
        let expected_sha256 = a.str("expected_sha256")?;
        if !valid_digest(expected_sha256) {
            return Err(Error::invalid("Sync artifact SHA-256 is malformed"));
        }
        let window_us = a.uint("window_us")?;
        let full_scan = a.flag("full_scan", false)?;
        if !(crate::sync::MIN_WINDOW_US..=crate::sync::MAX_WINDOW_US).contains(&window_us) {
            return Err(Error::invalid(
                "Sync cue window is outside supported bounds",
            ));
        }
        let cue_values = a.get("cues")?.as_array()?;
        if cue_values.is_empty() || cue_values.len() > crate::sync::MAX_SYNC_CUES {
            return Err(Error::limit("Sync cue count must be 1..16"));
        }
        let mut seen = std::collections::BTreeSet::new();
        let mut cues = Vec::with_capacity(cue_values.len());
        for cue in cue_values {
            cue.strict(&["id", "expected_us"], &["id", "expected_us"])?;
            let id = cue.str("id")?;
            let expected_us = cue.uint("expected_us")?;
            if !crate::sync::valid_cue_id(id)
                || expected_us > 600_000_000
                || !seen.insert(id.to_owned())
            {
                return Err(Error::invalid("Sync cue ID/time is invalid or duplicated"));
            }
            cues.push(crate::sync::CueWindow {
                id: id.to_owned(),
                expected_us,
            });
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            Error::new(
                "Unavailable",
                "Sync probing requires the pinned confined ffprobe runtime",
            )
        })?;
        let mount = self
            .roots
            .get(root_name)
            .ok_or_else(|| Error::new("PermissionDenied", "Sync media mount absent"))?;
        let mut source = mount.read_file(path, jobs::MAX_MEDIA_BYTES)?;
        let inputs = PrivateDir::new(&crate::fs::scratch_base())?;
        let work = PrivateDir::new(&crate::fs::scratch_base())?;
        let mut destination = inputs.create("sync-media.bin")?;
        let mut hasher = Sha256::new();
        let mut copied = 0u64;
        let mut buffer = [0u8; 65_536];
        loop {
            let count = source.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            copied = copied
                .checked_add(count as u64)
                .ok_or_else(|| Error::limit("Sync media size overflow"))?;
            if copied > jobs::MAX_MEDIA_BYTES {
                return Err(Error::limit("Sync media exceeds staging budget"));
            }
            hasher.update(&buffer[..count]);
            destination.write_all(&buffer[..count])?;
        }
        destination.flush()?;
        destination.sync_all()?;
        drop(destination);
        let actual_sha256 = hasher.finish();
        if actual_sha256 != expected_sha256 {
            return Err(Error::new(
                "StaleReference",
                "Sync media digest changed before decode",
            ));
        }
        inputs.seal("sync-media.bin")?;
        let result = runtime.sync_probe(
            inputs.path(),
            work.path(),
            "sync-media.bin",
            &cues,
            window_us,
            full_scan,
            &AtomicBool::new(false),
        )?;
        let detection = |value: crate::sync::Detection| {
            obj([
                ("cue_id", value.cue_id.into()),
                ("presentation_time_us", value.presentation_time_us.into()),
                ("uncertainty_us", value.uncertainty_us.into()),
                ("confidence", u64::from(value.confidence).into()),
            ])
        };
        Ok(obj([
            ("artifact_sha256", actual_sha256.into()),
            ("decoder", "ffprobe-lavfi-sync-v1".into()),
            ("decoder_sha256", runtime.ffprobe.sha256.clone().into()),
            (
                "coverage",
                if result.exhaustive_video && result.exhaustive_audio {
                    "full_scan"
                } else {
                    "cue_windows"
                }
                .into(),
            ),
            ("exhaustive_video", result.exhaustive_video.into()),
            ("exhaustive_audio", result.exhaustive_audio.into()),
            ("window_us", window_us.into()),
            ("flashes", array(result.flashes.into_iter().map(detection))),
            (
                "impulses",
                array(result.impulses.into_iter().map(detection)),
            ),
            (
                "missing_video",
                array(result.missing_video.into_iter().map(Into::into)),
            ),
            (
                "missing_audio",
                array(result.missing_audio.into_iter().map(Into::into)),
            ),
        ]))
    }

    /// The two AV probes use predeclared output-owned files. The MAX+1 staging
    /// sentinel remains an original even when its growth check rejects it.
    #[allow(clippy::too_many_arguments)]
    fn probe_owned_av_resource(
        &self,
        root: &str,
        path: &str,
        expected_sha256: &str,
        basename: &str,
        slot: usize,
        output: &Root,
        auxiliary_scope: &str,
        inputs: &PrivateDir,
        work: &PrivateDir,
        input_root: &Root,
        work_root: &Root,
        process_originals_complete: &mut bool,
        completed_process_groups: &mut usize,
        process_secondary_errors: &mut Vec<serde_json::Value>,
    ) -> Result<crate::runtime::MediaInfo> {
        if !matches!(
            (slot, basename),
            (0, "video-probe.bin") | (1, "audio-probe.bin")
        ) || !matches!(root, "project" | "media" | "output")
            || !valid_digest(expected_sha256)
        {
            return Err(Error::invalid(
                "Owned AV probe is outside its original closed role",
            ));
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            Error::new(
                "Unavailable",
                "AV probe requires the pinned confined ffprobe runtime",
            )
        })?;
        let mount = self
            .roots
            .get(root)
            .ok_or_else(|| Error::new("PermissionDenied", "AV media mount absent"))?;
        let mut source = mount.read_file(path, jobs::MAX_MEDIA_BYTES)?;
        let mut destination = inputs.create(basename)?;
        let copied = std::io::copy(
            &mut (&mut source).take(jobs::MAX_MEDIA_BYTES + 1),
            &mut destination,
        )?;
        if copied > jobs::MAX_MEDIA_BYTES {
            return Err(Error::limit("Media grew during staging"));
        }
        destination.flush()?;
        destination.sync_all()?;
        drop(destination);
        inputs.seal(basename)?;
        let (staged_sha256, _) = reader_hash(
            input_root.read_file(basename, jobs::MAX_MEDIA_BYTES)?,
            jobs::MAX_MEDIA_BYTES,
        )?;
        if staged_sha256 != expected_sha256 {
            return Err(Error::new(
                "StaleReference",
                "AV probe source differs from its verified input digest",
            ));
        }
        let custody = crate::runtime::Ffv1ProcessCustody::for_input_probe(
            output,
            auxiliary_scope,
            &staged_sha256,
            slot,
            work_root,
        )?;
        let original = runtime.probe_observed(
            inputs.path(),
            work.path(),
            basename,
            &AtomicBool::new(false),
            Some(&custody),
        );
        let original = custody.complete(original);
        *process_originals_complete &= custody.original_capture_complete();
        *completed_process_groups += 1;
        if let Some(error) = custody.secondary_report() {
            process_secondary_errors.push(error);
        }
        original
    }

    fn probe_resource(&self, root: &str, path: &str) -> Result<crate::runtime::MediaInfo> {
        if !matches!(root, "project" | "media" | "output") {
            return Err(Error::new("PermissionDenied", "Media root not granted"));
        }
        let runtime = self.runtime.as_ref().ok_or_else(|| {
            Error::new(
                "Unavailable",
                "File import requires a pinned confined ffprobe/MLT runtime",
            )
        })?;
        let mount = self
            .roots
            .get(root)
            .ok_or_else(|| Error::new("PermissionDenied", "Media mount absent"))?;
        let mut file = mount.read_file(path, jobs::MAX_MEDIA_BYTES)?;
        let inputs = PrivateDir::new(&crate::fs::scratch_base())?;
        let work = PrivateDir::new(&crate::fs::scratch_base())?;
        let mut dest = inputs.create("probe.bin")?;
        let copied = std::io::copy(&mut (&mut file).take(jobs::MAX_MEDIA_BYTES + 1), &mut dest)?;
        if copied > jobs::MAX_MEDIA_BYTES {
            return Err(Error::limit("Media grew during staging"));
        }
        dest.flush()?;
        dest.sync_all()?;
        drop(dest);
        inputs.seal("probe.bin")?;
        runtime.probe(
            inputs.path(),
            work.path(),
            "probe.bin",
            &AtomicBool::new(false),
        )
    }
    fn search(
        &mut self,
        a: &Value,
        pid: &str,
        revision: &str,
        p: &Project,
        sequence: Option<&str>,
    ) -> Result<Value> {
        struct Hit {
            kind: &'static str,
            id: String,
            name: String,
            sequence: Option<String>,
            track: Option<String>,
            start: Option<u64>,
            duration: Option<u64>,
            haystack: String,
        }
        let query = a.str("query")?.to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        let kind = a.opt("kind").map(Value::string).transpose()?;
        let track = a
            .opt("track")
            .map(|_| self.resolve(a, "track", pid, revision, "track"))
            .transpose()?;
        let start = a.opt("start").map(Value::u64).transpose()?;
        let end = a.opt("end").map(Value::u64).transpose()?;
        if start.zip(end).is_some_and(|(s, e)| s >= e) {
            return Err(Error::invalid("Search interval must be ordered"));
        }
        let mut hits = vec![];
        if sequence.is_none() && track.is_none() {
            for asset in p.assets.values() {
                hits.push(Hit {
                    kind: "asset",
                    id: asset.id.clone(),
                    name: asset.name.clone(),
                    sequence: None,
                    track: None,
                    start: None,
                    duration: None,
                    haystack: format!("{} {} {}", asset.name, asset.resource.text(), asset.kind)
                        .to_lowercase(),
                });
            }
        }
        for s in p
            .sequences
            .iter()
            .filter(|s| sequence.is_none_or(|id| s.id == id))
        {
            for t in s
                .tracks
                .iter()
                .filter(|t| track.as_ref().is_none_or(|id| &t.id == id))
            {
                hits.push(Hit {
                    kind: "track",
                    id: t.id.clone(),
                    name: t.name.clone(),
                    sequence: Some(s.id.clone()),
                    track: Some(t.id.clone()),
                    start: Some(0),
                    duration: Some(t.duration()),
                    haystack: format!("{} {}", t.name, t.kind).to_lowercase(),
                });
                for l in &t.lanes {
                    for c in &l.clips {
                        hits.push(Hit {
                            kind: "clip",
                            id: c.id.clone(),
                            name: c.name.clone(),
                            sequence: Some(s.id.clone()),
                            track: Some(t.id.clone()),
                            start: Some(c.start),
                            duration: Some(c.duration()),
                            haystack: c.name.to_lowercase(),
                        });
                        for e in &c.effects {
                            hits.push(Hit {
                                kind: "effect",
                                id: e.id.clone(),
                                name: e.service.clone(),
                                sequence: Some(s.id.clone()),
                                track: Some(t.id.clone()),
                                start: Some(c.start),
                                duration: Some(c.duration()),
                                haystack: e.service.to_lowercase(),
                            });
                        }
                    }
                }
            }
            if track.is_none() {
                for m in &s.markers {
                    hits.push(Hit {
                        kind: "marker",
                        id: m.id.clone(),
                        name: m.label.clone(),
                        sequence: Some(s.id.clone()),
                        track: None,
                        start: Some(m.frame),
                        duration: Some(1),
                        haystack: format!("{} {}", m.label, m.tags.join(" ")).to_lowercase(),
                    });
                }
            }
        }
        hits.retain(|h| {
            kind.is_none_or(|k| h.kind == k)
                && words.iter().all(|w| h.haystack.contains(w))
                && start.is_none_or(|s| {
                    h.start
                        .zip(h.duration)
                        .is_some_and(|(p, d)| p.saturating_add(d) > s)
                })
                && end.is_none_or(|e| h.start.is_some_and(|p| p < e))
        });
        hits.sort_by(|a, b| (a.kind, &a.name, &a.id).cmp(&(b.kind, &b.name, &b.id)));
        let total = hits.len();
        let (offset, limit) = pagination(a, revision)?;
        let mut items = vec![];
        for h in hits.into_iter().skip(offset).take(limit) {
            items.push(obj([
                ("kind", h.kind.into()),
                (
                    "reference",
                    self.refs.issue(pid, revision, h.kind, &h.id)?.into(),
                ),
                ("id", display(&h.id).into()),
                ("name", display(&h.name).into()),
                ("sequence_id", h.sequence.map_or(Value::Null, Into::into)),
                ("track_id", h.track.map_or(Value::Null, Into::into)),
                ("start", h.start.map_or(Value::Null, Into::into)),
                ("duration", h.duration.map_or(Value::Null, Into::into)),
            ]));
        }
        Ok(page(revision, items, total, offset, limit, &p.warnings))
    }
}
fn warnings(w: &[String]) -> Value {
    array(w.iter().take(64).map(|s| display(s).into()))
}
fn pagination(a: &Value, revision: &str) -> Result<(usize, usize)> {
    let limit = a.opt("limit").map(Value::u64).transpose()?.unwrap_or(100) as usize;
    if !(1..=100).contains(&limit) {
        return Err(Error::invalid("Page limit must be 1..100"));
    }
    let offset = if let Some(cursor) = a.opt("cursor") {
        let (hash, n) = cursor.string()?.split_once(':').ok_or_else(Error::stale)?;
        if hash != revision {
            return Err(Error::stale());
        }
        n.parse::<usize>().map_err(|_| Error::stale())?
    } else {
        0
    };
    if offset > 100_000 {
        return Err(Error::limit("Cursor offset exceeds collection budget"));
    }
    Ok((offset, limit))
}
fn page(
    revision: &str,
    items: Vec<Value>,
    total: usize,
    offset: usize,
    limit: usize,
    w: &[String],
) -> Value {
    obj([
        ("revision", revision.into()),
        ("items", array(items)),
        ("total", total.into()),
        (
            "cursor",
            if offset.saturating_add(limit) < total {
                format!("{revision}:{}", offset + limit).into()
            } else {
                Value::Null
            },
        ),
        ("warnings", warnings(w)),
    ])
}
fn kind_from_id(id: &str) -> Result<&'static str> {
    match id.split_once('_').map(|(p, _)| p) {
        Some("s") => Ok("sequence"),
        Some("a") => Ok("asset"),
        Some("t") => Ok("track"),
        Some("c") => Ok("clip"),
        Some("ef") => Ok("effect"),
        Some("tr") => Ok("transition"),
        Some("m") => Ok("marker"),
        _ => Err(Error::new("Internal", "Unknown generated identity prefix")),
    }
}
pub fn parse_profile(v: &Value) -> Result<Profile> {
    let n = |k: &str| {
        v.uint(k)
            .and_then(|n| u32::try_from(n).map_err(|_| Error::invalid("Profile number overflow")))
    };
    let p = Profile {
        width: n("width")?,
        height: n("height")?,
        fps: FrameRate::new(n("fps_num")?, n("fps_den")?)?,
        progressive: v.get("progressive")?.boolean()?,
        sample_aspect: (n("sample_aspect_num")?, n("sample_aspect_den")?),
        display_aspect: (n("display_aspect_num")?, n("display_aspect_den")?),
        colorspace: n("colorspace")?,
        audio_channels: n("audio_channels")?,
    };
    p.validate()?;
    Ok(p)
}
fn media_frames(info: &crate::runtime::MediaInfo, fps: FrameRate) -> Result<u64> {
    if info.duration_den == 0 || info.duration_num == 0 {
        return Err(Error::unsupported(
            "Probe did not provide a usable duration",
        ));
    }
    let n = u128::from(info.duration_num) * u128::from(fps.num);
    let d = u128::from(info.duration_den) * u128::from(fps.den);
    let frames = n.div_ceil(d);
    if frames == 0 || frames > u128::from(crate::time::MAX_FRAME) {
        return Err(Error::limit(
            "Probed frame duration outside supported range",
        ));
    }
    Ok(frames as u64)
}

#[cfg(test)]
mod audio_derivative_contract_tests {
    use super::*;

    const COMMAND: &str = "driver.mlt-video.audio.derive";

    fn internal(value: &serde_json::Value) -> Value {
        crate::json::parse(&serde_json::to_vec(value).unwrap()).unwrap()
    }

    fn source_wav() -> Vec<u8> {
        let samples = 1_200u32;
        let data_bytes = samples * 4;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&192_000u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_bytes.to_le_bytes());
        bytes.resize(44 + data_bytes as usize, 0);
        bytes
    }

    struct Fixture {
        _media: tempfile::TempDir,
        output: tempfile::TempDir,
        app: App,
        args: serde_json::Value,
        original: Vec<u8>,
    }

    impl Fixture {
        fn new() -> Self {
            let media = tempfile::tempdir().unwrap();
            let output = tempfile::tempdir().unwrap();
            let original = source_wav();
            std::fs::write(media.path().join("source.wav"), &original).unwrap();
            let roots = BTreeMap::from([
                (
                    "media".into(),
                    Arc::new(
                        Root::open(&media.path().canonicalize().unwrap(), true, false).unwrap(),
                    ),
                ),
                (
                    "output".into(),
                    Arc::new(
                        Root::open(&output.path().canonicalize().unwrap(), true, true).unwrap(),
                    ),
                ),
            ]);
            let app = App::new(roots, None).unwrap();
            let args = serde_json::json!({
                "profile":"pcm16-stereo48-to-mono16-v1",
                "source":{"root":"media","path":"source.wav","sha256":sha256(&original),
                    "size_bytes":original.len(),"sample_rate":48000,"channels":2,"sample_frames":1200},
                "output_path":"derived.wav"
            });
            Self {
                _media: media,
                output,
                app,
                args,
                original,
            }
        }

        fn call(&mut self, args: &serde_json::Value) -> Result<Value> {
            let digest = self
                .app
                .capabilities
                .iter()
                .find(|cap| cap.name == COMMAND)
                .unwrap()
                .digest
                .clone();
            self.app.execute(COMMAND, &digest, internal(args))
        }

        fn unchanged(&self) {
            assert_eq!(
                self.app.roots["media"].read("source.wav", 2 << 20).unwrap(),
                self.original
            );
            assert_eq!(std::fs::read_dir(self.output.path()).unwrap().count(), 0);
        }
    }

    #[test]
    fn descriptor_is_closed_mutating_and_not_a_read_only_audio_observation() {
        let fixture = Fixture::new();
        let cap = fixture
            .app
            .capabilities
            .iter()
            .find(|cap| cap.name == COMMAND)
            .unwrap();
        assert!(cap.mutates());
        assert_eq!(cap.descriptor.str("idempotency").unwrap(), "non_idempotent");
        assert_eq!(cap.descriptor.uint("timeout_ms").unwrap(), 300_000);
        assert!(cap.input(&internal(&fixture.args)).is_ok());
        for (field, value) in [
            ("filter", serde_json::json!("caller text")),
            ("max_bytes", serde_json::json!(u64::MAX)),
            ("ready", serde_json::json!(true)),
        ] {
            let mut args = fixture.args.clone();
            args[field] = value;
            assert!(cap.input(&internal(&args)).is_err());
        }
        let mut args = fixture.args.clone();
        args["source"]["root"] = serde_json::json!("output");
        assert!(cap.input(&internal(&args)).is_err());
        args = fixture.args.clone();
        args["source"]["trim"] = serde_json::json!(true);
        assert!(cap.input(&internal(&args)).is_err());
    }

    #[test]
    fn input_identity_is_checked_before_runtime_or_any_output_publication() {
        let mut fixture = Fixture::new();
        let mut args = fixture.args.clone();
        args["source"]["sha256"] = serde_json::json!("a".repeat(64));
        assert_eq!(fixture.call(&args).unwrap_err().code, "StaleReference");
        fixture.unchanged();
        args = fixture.args.clone();
        args["source"]["size_bytes"] = serde_json::json!(fixture.original.len() + 1);
        assert_eq!(fixture.call(&args).unwrap_err().code, "StaleReference");
        fixture.unchanged();
    }

    #[test]
    fn byte_layout_and_integral_clock_are_checked_without_a_runtime() {
        let mut fixture = Fixture::new();
        for count in [1_201, 384_003] {
            let mut args = fixture.args.clone();
            args["source"]["sample_frames"] = serde_json::json!(count);
            assert_eq!(fixture.call(&args).unwrap_err().code, "Unsupported");
            fixture.unchanged();
        }
        let mut args = fixture.args.clone();
        args["source"]["sample_frames"] = serde_json::json!(1_203);
        assert_eq!(fixture.call(&args).unwrap_err().code, "Conflict");
        fixture.unchanged();
        let args = fixture.args.clone();
        assert_eq!(fixture.call(&args).unwrap_err().code, "Unavailable");
        fixture.unchanged();
    }

    #[test]
    fn occupied_original_or_target_is_never_replaced_during_preflight() {
        for name in [
            "derived.wav",
            "derived.wav.audio-derive.output.original.wav",
        ] {
            let mut fixture = Fixture::new();
            std::fs::write(fixture.output.path().join(name), b"keep exact original").unwrap();
            let args = fixture.args.clone();
            assert_eq!(fixture.call(&args).unwrap_err().code, "Conflict");
            assert_eq!(
                std::fs::read(fixture.output.path().join(name)).unwrap(),
                b"keep exact original"
            );
            assert_eq!(std::fs::read_dir(fixture.output.path()).unwrap().count(), 1);
        }
    }

    // This is a structural DTO fixture, never a native render/derivation proof.
    fn response_shape() -> serde_json::Value {
        let artifact = |path: &str, bytes: u64, sha: String| {
            serde_json::json!({
                "root":"output","path":path,"sha256":sha,"bytes":bytes
            })
        };
        let profile = crate::runtime::AudioDerivativeProfile::Stereo48ToMono16V1;
        let path = "derived.wav";
        serde_json::json!({
            "schema":"semwright.mlt-audio-derivative/1","profile":profile.id(),
            "source_sha256":"a".repeat(64),"recipe_sha256":profile.recipe_sha256().unwrap(),
            "runtime_sha256":"b".repeat(64),
            "source":{"sample_rate":48000,"channels":2,"channel_mask":null,"container_bits":16,
                "valid_bits":16,"ieee_float":false,"sample_frames":1200},
            "target":{"sample_rate":16000,"channels":1,"channel_mask":null,"container_bits":16,
                "valid_bits":16,"ieee_float":false,"sample_frames":400},
            "artifact":artifact(path,844,"c".repeat(64)),
            "original_source":artifact(&format!("{path}.audio-derive.source.original.wav"),4844,"a".repeat(64)),
            "original_output":artifact(&format!("{path}.audio-derive.output.original.wav"),844,"c".repeat(64)),
            "process_originals":[
                artifact(&format!("{path}.audio-derive.ffmpeg.argv.original.json"),1,"d".repeat(64)),
                artifact(&format!("{path}.audio-derive.ffmpeg.stdout.original.bin"),0,sha256(&[])),
                artifact(&format!("{path}.audio-derive.ffmpeg.stderr.original.bin"),0,sha256(&[])),
                artifact(&format!("{path}.audio-derive.ffmpeg.terminal.original.json"),1,"e".repeat(64))
            ],"process_capture_complete":true
        })
    }

    #[test]
    fn response_binding_rejects_forged_clock_masks_recipe_and_original_sha() {
        let fixture = Fixture::new();
        let valid = response_shape();
        assert!(
            fixture
                .app
                .validate_output(COMMAND, &internal(&valid))
                .is_ok()
        );
        let mut cases = Vec::new();
        let mut bad = valid.clone();
        bad["target"]["sample_frames"] = serde_json::json!(401);
        cases.push(bad);
        let mut bad = valid.clone();
        bad["source"]["channel_mask"] = serde_json::json!(0);
        cases.push(bad);
        let mut bad = valid.clone();
        bad["recipe_sha256"] = serde_json::json!("f".repeat(64));
        cases.push(bad);
        let mut bad = valid.clone();
        bad["runtime_sha256"] = serde_json::json!("short");
        cases.push(bad);
        let mut bad = valid.clone();
        bad["original_source"]["sha256"] = serde_json::json!("f".repeat(64));
        cases.push(bad);
        let mut bad = valid.clone();
        bad["original_output"]["bytes"] = serde_json::json!(845);
        cases.push(bad);
        for bad in cases {
            let error = fixture
                .app
                .validate_output(COMMAND, &internal(&bad))
                .unwrap_err();
            assert!(!error.outcome_known);
        }
    }

    #[test]
    fn empty_streams_require_real_empty_hash_and_complete_closed_roster() {
        let fixture = Fixture::new();
        let valid = response_shape();
        assert!(
            fixture
                .app
                .validate_output(COMMAND, &internal(&valid))
                .is_ok()
        );
        let mut bad = valid.clone();
        bad["process_originals"].as_array_mut().unwrap().pop();
        assert!(
            fixture
                .app
                .validate_output(COMMAND, &internal(&bad))
                .is_err()
        );
        let mut bad = valid.clone();
        bad["process_originals"][1]["sha256"] = serde_json::json!("a".repeat(64));
        assert!(
            fixture
                .app
                .validate_output(COMMAND, &internal(&bad))
                .is_err()
        );
        let mut bad = valid.clone();
        bad["process_originals"][1]["path"] = serde_json::json!("elsewhere.bin");
        assert!(
            fixture
                .app
                .validate_output(COMMAND, &internal(&bad))
                .is_err()
        );
        let mut bad = valid;
        bad["process_capture_complete"] = serde_json::json!(false);
        assert!(
            fixture
                .app
                .validate_output(COMMAND, &internal(&bad))
                .is_err()
        );
    }
}
