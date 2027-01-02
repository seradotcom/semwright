//! Windows persistent Blender session inside the Driver Host's AppContainer sandbox.
//!
//! The Host launches this runner as a typed session tool. The runner starts the delegated
//! Blender release from its runtime mount (Blender loads its DLLs from beside `blender.exe`, so
//! the Host-sealed copy itself cannot run), keeps it in a kill-on-close Job Object, and relays
//! Host frames to the fixed bridge over a local named pipe, since Blender's Python on Windows has
//! no AF_UNIX sockets.
use super::second_blender::{self, Tried};
use semwright_driver_blender::BLENDER_STARTUP_LIMIT;
use semwright_types::{NativeFailurePhase, unique_id};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    },
};

const MAX_FRAME: usize = 1_048_576;
const MAX_BLENDER_EXECUTABLE: u64 = 1024 * 1024 * 1024;
const NATIVE_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(300);
const KEEP_TIMEOUT: Duration = Duration::from_secs(60);
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const ERROR_FILE_NOT_FOUND: i32 = 2;
const ERROR_PIPE_BUSY: i32 = 231;

const BRIDGE_PY: &str = include_str!("../../bridge.py");
const AUTHORING_PY: &str = include_str!("../../authoring_native.py");
const EXPORT_SCOPE_PY: &str =
    include_str!("../../../../../adapters/blender/semwright_blender/export_scope.py");
const SEMANTIC_PY: &str = include_str!("../../semantic.py");
const OPERATIONS_PY: &str = include_str!("../../operations.py");
const INSPECTION_PY: &str = include_str!("../../inspection.py");
const JOBS_PY: &str = include_str!("../../jobs.py");
const MODEL_IMPORT_PY: &str = include_str!("../../model_import.py");
const ARRAYS_PY: &str = include_str!("../../arrays.py");
const ANIMATION_PY: &str = include_str!("../../animation.py");
const FILM_PY: &str = include_str!("../../film.py");
const PARTS_PY: &str = include_str!("../../parts.py");
const STILL_OPENS_PY: &str = include_str!("../../still_opens.py");
const COMMANDS_PY: &str =
    include_str!("../../../../../adapters/blender/semwright_blender/commands.py");
const COMMANDS_JSON: &str =
    include_str!("../../../../../adapters/blender/semwright_blender/commands.json");
const VALIDATION_PY: &str =
    include_str!("../../../../../adapters/blender/semwright_blender/validation.py");

struct Args {
    blender: PathBuf,
    workspace: PathBuf,
    runtime: PathBuf,
    scratch: PathBuf,
    fontconfig: PathBuf,
}

fn required(args: &mut impl Iterator<Item = String>, flag: &str) -> io::Result<PathBuf> {
    let seen = args
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("missing {flag}")))?;
    if seen != flag {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("expected {flag}"),
        ));
    }
    let value = args.next().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("missing value for {flag}"),
        )
    })?;
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{flag} must be absolute"),
        ));
    }
    Ok(path)
}

fn parse_args() -> io::Result<Args> {
    let mut args = std::env::args().skip(1);
    let parsed = Args {
        blender: required(&mut args, "--blender")?,
        workspace: required(&mut args, "--workspace")?,
        runtime: required(&mut args, "--runtime")?,
        scratch: required(&mut args, "--scratch")?,
        fontconfig: required(&mut args, "--fontconfig")?,
    };
    if args.next().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unexpected session runner argument",
        ));
    }
    Ok(parsed)
}

/// Inside the LPAC sandbox the mount manager and the grants' ancestors are unreadable, so
/// instead of canonicalizing, each path is opened itself and must not be a reparse point.
fn attributes_no_reparse(path: &Path, directory: bool) -> io::Result<u32> {
    let metadata = OpenOptions::new()
        .read(!directory)
        .access_mode(if directory { 0x80 } else { 0x8000_0000 })
        .custom_flags(
            FILE_FLAG_OPEN_REPARSE_POINT
                | if directory {
                    FILE_FLAG_BACKUP_SEMANTICS
                } else {
                    0
                },
        )
        .open(path)?
        .metadata()?;
    let attributes = metadata.file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Blender runtime entry is a reparse point or has the wrong type",
        ));
    }
    Ok(attributes)
}

fn ensure_dir(path: &Path, label: &str) -> io::Result<()> {
    attributes_no_reparse(path, true).map(drop).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{label} must be a real directory"),
        )
    })
}

/// Finds the one `MAJOR.MINOR` resource directory an official Blender archive ships beside
/// its executable. Zero or several mean the runtime mount is not a single Blender release.
fn version_resource_dir(runtime: &Path) -> io::Result<PathBuf> {
    let mut found = None;
    for entry in fs::read_dir(runtime)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some((major, minor)) = name.split_once('.') else {
            continue;
        };
        let numeric = |part: &str| {
            !part.is_empty() && part.len() <= 3 && part.bytes().all(|b| b.is_ascii_digit())
        };
        if !numeric(major) || !numeric(minor) {
            continue;
        }
        if found.replace(entry.path()).is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Blender runtime mount holds more than one version resource directory",
            ));
        }
    }
    found.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Blender runtime mount has no version resource directory",
        )
    })
}

fn sha256_bounded(path: &Path) -> io::Result<(Vec<u8>, u64)> {
    use sha2::{Digest, Sha256};
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total += count as u64;
        if total > MAX_BLENDER_EXECUTABLE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Blender executable exceeds its size bound",
            ));
        }
        hasher.update(&buffer[..count]);
    }
    Ok((hasher.finalize().to_vec(), total))
}

/// The delegated `blender.exe` must be a real file in the runtime root that is byte-identical
/// to the Host-sealed Blender tool.
fn runtime_blender(args: &Args) -> io::Result<PathBuf> {
    ensure_dir(&args.runtime, "Blender runtime mount")?;
    let candidate = args.runtime.join("blender.exe");
    attributes_no_reparse(&candidate, false)?;
    let sealed = sha256_bounded(&args.blender)?;
    let runtime = sha256_bounded(&candidate)?;
    if sealed != runtime {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Blender runtime executable does not match the Host-sealed tool bytes",
        ));
    }
    Ok(candidate)
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    let mut permissions = file.metadata()?.permissions();
    permissions.set_readonly(true);
    fs::set_permissions(path, permissions)
}

struct Staged {
    session: PathBuf,
    bridge: PathBuf,
    pipe: String,
}

/// The folders a Blender writes to on its own.
fn create_homes(folder: &Path) -> io::Result<()> {
    ["user", "home", "temp"]
        .iter()
        .try_for_each(|name| fs::create_dir(folder.join(name)))
}

fn stage_runtime(scratch: &Path) -> io::Result<Staged> {
    ensure_dir(scratch, "scratch root")?;
    let id = unique_id();
    let session = scratch.join(format!("blender-session-{id}"));
    fs::create_dir(&session)?;
    let package = session.join("semwright_blender_runtime");
    fs::create_dir(&package)?;
    write_private(&package.join("__init__.py"), b"")?;
    write_private(&package.join("commands.py"), COMMANDS_PY.as_bytes())?;
    write_private(&package.join("commands.json"), COMMANDS_JSON.as_bytes())?;
    write_private(&package.join("validation.py"), VALIDATION_PY.as_bytes())?;
    write_private(&package.join("semantic.py"), SEMANTIC_PY.as_bytes())?;
    write_private(&package.join("operations.py"), OPERATIONS_PY.as_bytes())?;
    write_private(&package.join("inspection.py"), INSPECTION_PY.as_bytes())?;
    write_private(&package.join("jobs.py"), JOBS_PY.as_bytes())?;
    write_private(&package.join("model_import.py"), MODEL_IMPORT_PY.as_bytes())?;
    write_private(&package.join("arrays.py"), ARRAYS_PY.as_bytes())?;
    write_private(&package.join("animation.py"), ANIMATION_PY.as_bytes())?;
    write_private(&package.join("film.py"), FILM_PY.as_bytes())?;
    write_private(&package.join("parts.py"), PARTS_PY.as_bytes())?;
    write_private(&package.join("still_opens.py"), STILL_OPENS_PY.as_bytes())?;
    write_private(
        &package.join("authoring_native.py"),
        AUTHORING_PY.as_bytes(),
    )?;
    write_private(&package.join("export_scope.py"), EXPORT_SCOPE_PY.as_bytes())?;
    let bridge = session.join("bridge.py");
    write_private(&bridge, BRIDGE_PY.as_bytes())?;
    write_private(
        &session.join(second_blender::SCRIPT_NAME),
        second_blender::SCRIPT.as_bytes(),
    )?;
    create_homes(&session)?;
    Ok(Staged {
        session,
        bridge,
        // AppContainer processes may only create pipes in their own LOCAL namespace.
        pipe: format!(r"\\.\pipe\LOCAL\semwright-blender-{id}"),
    })
}

/// Kill-on-close Job Object that owns Blender and every process it starts.
struct Job(HANDLE);

impl Job {
    fn attach(child: &Child) -> io::Result<Self> {
        // SAFETY: both arguments are optional and null; a fresh Job HANDLE is returned.
        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = Self(handle);
        // SAFETY: zeroed is a valid initial value for this plain C struct.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = 32;
        // SAFETY: the Job is live and limits is a correctly sized input buffer.
        let configured = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if configured == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the Job and the child's process HANDLE are both live here.
        if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle() as _) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    fn terminate(&self) {
        // SAFETY: the Job HANDLE is owned by this runner and still open.
        unsafe { TerminateJobObject(self.0, 137) };
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: closing the only Job HANDLE; KILL_ON_JOB_CLOSE ends any survivor.
        unsafe { CloseHandle(self.0) };
    }
}

struct BlenderChild {
    child: Child,
    job: Option<Job>,
    session_dir: PathBuf,
    native_log: File,
    workspace: PathBuf,
}

impl BlenderChild {
    fn kill_and_wait(&mut self) {
        if let Some(job) = &self.job {
            job.terminate();
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for BlenderChild {
    fn drop(&mut self) {
        self.kill_and_wait();
        self.job.take();
        let _ = fs::remove_dir_all(&self.session_dir);
    }
}

/// Start Blender with one of our scripts. Everything it writes on its own goes to `folder`, which
/// is removed with it.
fn spawn_blender(
    args: &Args,
    blender: &Path,
    folder: &Path,
    script: &Path,
    script_args: &[&OsStr],
) -> io::Result<BlenderChild> {
    ensure_dir(&args.workspace, "workspace mount")?;
    ensure_dir(&args.fontconfig, "font-config mount")?;
    let version_root = version_resource_dir(&args.runtime)?;
    for relative in ["", "scripts", "extensions", "datafiles", "python"] {
        ensure_dir(&version_root.join(relative), "Blender runtime component")?;
    }
    let log_path = folder.join("blender.log");
    let log = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .open(&log_path)?;
    let log_err = log.try_clone()?;
    let native_log = log.try_clone()?;
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let home = folder.join("home");
    let temp = folder.join("temp");
    let mut command = Command::new(blender);
    command
        .args([
            "--background",
            "--factory-startup",
            "--disable-autoexec",
            "--offline-mode",
            "-q",
            "--log-file",
        ])
        .arg(&log_path)
        .args(["--python-exit-code", "1", "--python"])
        .arg(script)
        .arg("--")
        .args(script_args)
        .current_dir(folder)
        .env_clear()
        .env("SystemRoot", &system_root)
        .env(
            "PATH",
            format!(r"{};{system_root}\System32", args.runtime.display()),
        )
        .env("LANG", "C.UTF-8")
        .env("BLENDER_SYSTEM_RESOURCES", &version_root)
        .env("BLENDER_SYSTEM_SCRIPTS", version_root.join("scripts"))
        .env("BLENDER_SYSTEM_EXTENSIONS", version_root.join("extensions"))
        .env("BLENDER_SYSTEM_DATAFILES", version_root.join("datafiles"))
        .env("BLENDER_SYSTEM_PYTHON", version_root.join("python"))
        .env("PYTHONNOUSERSITE", "1")
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("BLENDER_USER_RESOURCES", folder.join("user"))
        .env("USERPROFILE", &home)
        .env("APPDATA", &home)
        .env("LOCALAPPDATA", &home)
        .env("TEMP", &temp)
        .env("TMP", &temp)
        // LPAC cannot open \Device\Null: stdin is an empty pipe closed right after spawn.
        .stdin(Stdio::piped())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(log_err))
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn()?;
    drop(child.stdin.take());
    let job = match Job::attach(&child) {
        Ok(job) => job,
        Err(error) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
    };
    Ok(BlenderChild {
        child,
        job: Some(job),
        session_dir: folder.to_path_buf(),
        native_log,
        workspace: args.workspace.clone(),
    })
}

fn connect_pipe(pipe: &str) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(pipe)
}

fn exchange_pipe_frame(pipe: &str, payload: &[u8]) -> io::Result<Vec<u8>> {
    let mut stream = connect_pipe(pipe)?;
    stream.write_all(&(payload.len() as u32).to_be_bytes())?;
    stream.write_all(payload)?;
    let mut header = [0u8; 4];
    stream.read_exact(&mut header)?;
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Blender response frame is out of bounds",
        ));
    }
    let mut body = vec![0u8; length];
    stream.read_exact(&mut body)?;
    // Dropping the client end tells the bridge the whole response arrived.
    Ok(body)
}

/// Pipe I/O blocks, so each exchange runs on a worker and the deadline is enforced here. On
/// expiry the caller tears Blender down, which breaks the pipe and releases the worker.
fn send_pipe_frame_until(pipe: &str, payload: &[u8], deadline: Instant) -> io::Result<Vec<u8>> {
    if payload.is_empty() || payload.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "session request frame is out of bounds",
        ));
    }
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::TimedOut,
                "Blender native pipe deadline expired",
            )
        })?;
    let (sender, receiver) = mpsc::channel();
    let pipe = pipe.to_owned();
    let payload = payload.to_vec();
    thread::spawn(move || {
        let _ = sender.send(exchange_pipe_frame(&pipe, &payload));
    });
    match receiver.recv_timeout(remaining) {
        Ok(result) => result,
        Err(_) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Blender native pipe deadline expired",
        )),
    }
}

fn wait_until_ready(child: &mut BlenderChild, pipe: &str) -> io::Result<()> {
    let deadline = Instant::now() + BLENDER_STARTUP_LIMIT;
    let probe = br#"{"command":"driver.blender.introspect.summary","args":{}}"#;
    loop {
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Blender session startup timed out",
            ));
        }
        if let Some(status) = child.child.try_wait()? {
            return Err(io::Error::other(format!(
                "Blender exited during session startup: {status}"
            )));
        }
        match send_pipe_frame_until(pipe, probe, deadline) {
            Ok(_) => return Ok(()),
            // The bridge has not created its pipe yet.
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY)
                ) =>
            {
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error),
        }
    }
}

fn read_host_frame(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let mut header = [0u8; 4];
    let mut read = 0usize;
    while read < header.len() {
        let count = input.read(&mut header[read..])?;
        if count == 0 {
            if read == 0 {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated Host session frame",
            ));
        }
        read += count;
    }
    let length = u32::from_be_bytes(header) as usize;
    if length == 0 || length > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Host session frame is out of bounds",
        ));
    }
    let mut body = vec![0u8; length];
    input.read_exact(&mut body)?;
    Ok(Some(body))
}

fn write_host_frame(output: &mut impl Write, payload: &[u8]) -> io::Result<()> {
    if payload.is_empty() || payload.len() > MAX_FRAME {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Host response frame is out of bounds",
        ));
    }
    output.write_all(&(payload.len() as u32).to_be_bytes())?;
    output.write_all(payload)?;
    output.flush()
}

fn failure_response(
    child: &mut BlenderChild,
    phase: NativeFailurePhase,
    error: &io::Error,
) -> Vec<u8> {
    let status = child.child.try_wait().ok().flatten();
    let diagnostic =
        super::native_failure::capture(&child.native_log, &child.workspace, status, phase, error);
    let value = match diagnostic {
        Ok(diagnostic) => serde_json::json!({"ok":false,"error":{
            "code":"NativeTransportFailed","diagnostic":diagnostic}}),
        Err(_) => serde_json::json!({"ok":false,"error":{"code":"NativeTransportFailed"}}),
    };
    // A fixed small envelope: log text/paths never enter the public channel.
    serde_json::to_vec(&value).expect("native diagnostic serializes")
}

/// Have a second Blender, with the same limits, open and play the file the bridge named.
fn try_file(args: &Args, blender: &Path, session: &Path) -> Tried {
    let folder = session.join(second_blender::FOLDER);
    let request = session.join(second_blender::REQUEST);
    let script = session.join(second_blender::SCRIPT_NAME);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir(&folder)
        .and_then(|()| create_homes(&folder))
        .and_then(|()| {
            let script_args = [request.as_os_str(), folder.as_os_str()];
            spawn_blender(args, blender, &folder, &script, &script_args)
        })
        .map_or(Tried::Unknown, |mut blender| {
            second_blender::watch(&mut blender.child, &folder, BLENDER_STARTUP_LIMIT)
        })
}

pub fn run() -> io::Result<()> {
    let args = parse_args()?;
    let staged = stage_runtime(&args.scratch)?;
    let session = &staged.session;
    let bridge_args = [
        staged.pipe.as_ref(),
        args.workspace.as_os_str(),
        session.as_os_str(),
    ];
    let spawned = runtime_blender(&args).and_then(|executable| {
        let blender = spawn_blender(&args, &executable, session, &staged.bridge, &bridge_args)?;
        Ok((executable, blender))
    });
    let (executable, mut blender) = match spawned {
        Ok(spawned) => spawned,
        Err(error) => {
            let _ = fs::remove_dir_all(&staged.session);
            return Err(error);
        }
    };
    if let Err(error) = wait_until_ready(&mut blender, &staged.pipe) {
        let response = failure_response(&mut blender, NativeFailurePhase::Startup, &error);
        let _ = write_host_frame(&mut io::stdout().lock(), &response);
        return Err(error);
    }

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut input = stdin.lock();
    let mut output = stdout.lock();
    loop {
        let request = match read_host_frame(&mut input) {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(error) => {
                let response = failure_response(&mut blender, NativeFailurePhase::HostRead, &error);
                let _ = write_host_frame(&mut output, &response);
                return Err(error);
            }
        };
        let send = |message: &[u8]| {
            send_pipe_frame_until(
                &staged.pipe,
                message,
                Instant::now() + NATIVE_EXCHANGE_TIMEOUT,
            )
        };
        let answered = send(&request).and_then(|response| {
            second_blender::settle(response, || try_file(&args, &executable, session), send)
        });
        let response = match answered {
            Ok(response) => response,
            Err(error) => {
                let response =
                    failure_response(&mut blender, NativeFailurePhase::NativeExchange, &error);
                let _ = write_host_frame(&mut output, &response);
                return Err(error);
            }
        };
        if let Err(error) = write_host_frame(&mut output, &response) {
            let _ = failure_response(&mut blender, NativeFailurePhase::HostWrite, &error);
            return Err(error);
        }
    }
    // Nobody uses this Blender any more. It keeps a copy of what was not saved.
    send_pipe_frame_until(
        &staged.pipe,
        super::KEEP_UNSAVED,
        Instant::now() + KEEP_TIMEOUT,
    )?;
    Ok(())
}
