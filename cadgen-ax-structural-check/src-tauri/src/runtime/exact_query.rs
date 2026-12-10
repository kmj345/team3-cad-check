use crate::{
    protocol::{
        ExactGeometryCancelInput, ExactGeometryQuery, ExactGeometryQueryError,
        ExactGeometryQueryInput, ExactGeometryQueryResult, ExactGeometryResult,
        ExactGeometrySnapshot,
    },
    storage,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        atomic::{AtomicU8, Ordering},
        Arc, Mutex as StdMutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::{Child, Command},
    sync::{Mutex, Notify},
};
use uuid::Uuid;

const TIMEOUT: Duration = Duration::from_secs(30);
// Bounded batches of 100 full cylinder records exceed the legacy 64 KiB cap.
const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
const MAX_NATIVE_OUTPUT_BYTES: usize = 64 * 1024;
const SOLVER_TOLERANCE_MM: f64 = 1e-7;
const WORKER: &str = include_str!("../../sidecars/cadquery/exact_query.py");
const RUNNING: u8 = 0;
const CANCEL_REQUESTED: u8 = 1;
const COMPLETED: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct JobKey {
    request_id: String,
    /// Snapshot jobs can be cancelled by their snapshot identity; jobs over
    /// other verified inputs have none and run to completion or timeout.
    snapshot: Option<ExactGeometrySnapshot>,
}

impl From<&ExactGeometryQueryInput> for JobKey {
    fn from(input: &ExactGeometryQueryInput) -> Self {
        Self {
            request_id: input.request_id.clone(),
            snapshot: Some(input.snapshot.clone()),
        }
    }
}

impl From<&ExactGeometryCancelInput> for JobKey {
    fn from(input: &ExactGeometryCancelInput) -> Self {
        Self {
            request_id: input.request_id.clone(),
            snapshot: Some(input.snapshot.clone()),
        }
    }
}

struct ActiveJob {
    terminal: AtomicU8,
    cancel_requested: Notify,
    finished: Notify,
    cancel_error: StdMutex<Option<ExactGeometryQueryError>>,
}

impl ActiveJob {
    fn new() -> Self {
        Self {
            terminal: AtomicU8::new(RUNNING),
            cancel_requested: Notify::new(),
            finished: Notify::new(),
            cancel_error: StdMutex::new(None),
        }
    }
}

#[derive(Clone)]
struct RuntimeConfig {
    python: Option<PathBuf>,
    worker: String,
    timeout: Duration,
    #[cfg(test)]
    fail_cleanup: bool,
}

pub(crate) struct ExactQueryRuntime {
    active: Mutex<HashMap<JobKey, Arc<ActiveJob>>>,
    config: RuntimeConfig,
    #[cfg(test)]
    spawn_gate: Option<TestSpawnGate>,
}

impl Default for ExactQueryRuntime {
    fn default() -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            config: RuntimeConfig {
                python: None,
                worker: WORKER.to_string(),
                timeout: TIMEOUT,
                #[cfg(test)]
                fail_cleanup: false,
            },
            #[cfg(test)]
            spawn_gate: None,
        }
    }
}

#[cfg(test)]
#[derive(Clone)]
struct TestSpawnGate {
    registered: Arc<Notify>,
    release: Arc<Notify>,
}

#[cfg(test)]
impl TestSpawnGate {
    fn new() -> Self {
        Self {
            registered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }

    async fn wait_until_registered(&self) {
        tokio::time::timeout(Duration::from_secs(2), self.registered.notified())
            .await
            .expect("exact query did not register");
    }

    fn release(&self) {
        self.release.notify_one();
    }
}

impl ExactQueryRuntime {
    #[cfg(test)]
    fn for_test(
        python: PathBuf,
        worker: &str,
        timeout: Duration,
        spawn_gate: Option<TestSpawnGate>,
    ) -> Self {
        Self {
            active: Mutex::new(HashMap::new()),
            config: RuntimeConfig {
                python: Some(python),
                worker: worker.to_string(),
                timeout,
                fail_cleanup: false,
            },
            spawn_gate,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_worker_for_test(python: PathBuf, worker: &str, timeout: Duration) -> Self {
        Self::for_test(python, worker, timeout, None)
    }

    #[cfg(test)]
    fn fail_cleanup_for_test(&mut self) {
        self.config.fail_cleanup = true;
    }

    #[cfg(test)]
    async fn active_job_count(&self) -> usize {
        self.active.lock().await.len()
    }

    pub(crate) async fn execute(
        &self,
        root: &Path,
        input: ExactGeometryQueryInput,
        brep_bytes: &[u8],
    ) -> Result<ExactGeometryQueryResult, ExactGeometryQueryError> {
        let request = serde_json::to_vec(&NativeRequest {
            protocol_version: 1,
            request_id: &input.request_id,
            brep_path: "model.brep",
            exact_sha256: &input.snapshot.exact_sha256,
            query: &input.query,
        })
        .map_err(|_| {
            failure(
                &input,
                "invalid_request",
                "Exact geometry request cannot be encoded.",
            )
        })?;
        let response = self
            .execute_worker(
                root,
                input.clone(),
                brep_bytes,
                WorkerSpec {
                    worker: self.config.worker.clone(),
                    files: vec![],
                    request,
                    response_limit: MAX_RESPONSE_BYTES,
                },
            )
            .await?;
        validate_response(&response.bytes, &input, response.exited_ok)
    }

    pub(crate) async fn execute_worker(
        &self,
        root: &Path,
        input: ExactGeometryQueryInput,
        brep_bytes: &[u8],
        spec: WorkerSpec,
    ) -> Result<WorkerResponse, ExactGeometryQueryError> {
        validate_request_identity(&input, brep_bytes)?;
        self.run_job(
            root,
            JobKey::from(&input),
            &[VerifiedInput {
                name: "model.brep",
                bytes: brep_bytes,
                sha256: &input.snapshot.exact_sha256,
            }],
            &spec,
            self.config.timeout,
        )
        .await
    }

    /// Runs `spec.worker` over hash-verified inputs that are not one exact
    /// geometry snapshot. Each input is verified again once staged, and the
    /// job cannot be addressed by snapshot cancellation.
    pub(crate) async fn execute_verified_worker(
        &self,
        root: &Path,
        request_id: &str,
        inputs: &[VerifiedInput<'_>],
        spec: WorkerSpec,
        timeout: Duration,
    ) -> Result<WorkerResponse, ExactGeometryQueryError> {
        validate_job_request_id(request_id)?;
        for input in inputs {
            if storage::sha256_hex(input.bytes) != input.sha256 {
                return Err(job_failure(
                    request_id,
                    "hash_mismatch",
                    "Stored geometry hash does not match the requested input.",
                ));
            }
        }
        self.run_job(
            root,
            JobKey {
                request_id: request_id.into(),
                snapshot: None,
            },
            inputs,
            &spec,
            timeout,
        )
        .await
    }

    async fn run_job(
        &self,
        root: &Path,
        key: JobKey,
        inputs: &[VerifiedInput<'_>],
        spec: &WorkerSpec,
        timeout: Duration,
    ) -> Result<WorkerResponse, ExactGeometryQueryError> {
        let request_id = key.request_id.as_str();
        let job = Arc::new(ActiveJob::new());
        {
            let mut active = self.active.lock().await;
            if active
                .keys()
                .any(|candidate| candidate.request_id == key.request_id)
            {
                return Err(job_failure(
                    request_id,
                    "duplicate_request",
                    "An exact geometry query with this request ID is already running.",
                ));
            }
            active.insert(key.clone(), Arc::clone(&job));
        }

        #[cfg(test)]
        if let Some(gate) = &self.spawn_gate {
            gate.registered.notify_one();
            tokio::select! {
                _ = gate.release.notified() => {}
                _ = job.cancel_requested.notified() => {}
            }
        }

        let python = match &self.config.python {
            Some(path) => Ok(path.clone()),
            None => python_path(request_id),
        };
        let mut owned_job_path = None;
        let mut cancellation_cleanup_error = None;
        let mut result = match python {
            Ok(python) if job.terminal.load(Ordering::Acquire) == RUNNING => {
                execute_job(
                    root,
                    request_id,
                    inputs,
                    &python,
                    spec,
                    timeout,
                    &job,
                    &mut owned_job_path,
                )
                .await
            }
            Ok(_) => Err(cancelled(request_id)),
            Err(error) => Err(error),
        };

        if job.terminal.load(Ordering::Acquire) == CANCEL_REQUESTED && result.is_ok() {
            result = Err(cancelled(request_id));
        }
        if job.terminal.load(Ordering::Acquire) == RUNNING {
            let _ = job.terminal.compare_exchange(
                RUNNING,
                COMPLETED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }

        if let Some(path) = owned_job_path {
            #[cfg(test)]
            let cleanup_result = if self.config.fail_cleanup {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected cleanup failure",
                ))
            } else {
                fs::remove_dir_all(&path)
            };
            #[cfg(not(test))]
            let cleanup_result = fs::remove_dir_all(&path);
            if let Err(error) = cleanup_result {
                let cleanup = format!(
                    "Exact query cleanup failed ({:?}, OS code {:?}).",
                    error.kind(),
                    error.raw_os_error()
                );
                cancellation_cleanup_error =
                    Some(job_failure(request_id, "worker_io_error", cleanup.clone()));
                result = match result {
                    Ok(_) => Err(job_failure(request_id, "worker_io_error", cleanup)),
                    Err(mut original) => {
                        original.message = format!("{} {cleanup}", original.message);
                        Err(original)
                    }
                };
            }
        }

        {
            let mut active = self.active.lock().await;
            if active
                .get(&key)
                .is_some_and(|candidate| Arc::ptr_eq(candidate, &job))
            {
                active.remove(&key);
            }
        }
        if job.terminal.load(Ordering::Acquire) == CANCEL_REQUESTED {
            if let Some(error) = cancellation_cleanup_error {
                *job.cancel_error.lock().expect("cancel error lock poisoned") = Some(error);
            } else if let Err(error) = &result {
                if error.kind != "query_cancelled" {
                    *job.cancel_error.lock().expect("cancel error lock poisoned") =
                        Some(error.clone());
                }
            }
        }
        job.finished.notify_one();
        result
    }

    pub(crate) async fn cancel(
        &self,
        input: ExactGeometryCancelInput,
    ) -> Result<(), ExactGeometryQueryError> {
        let key = JobKey::from(&input);
        let job = self.active.lock().await.get(&key).cloned().ok_or_else(|| {
            cancel_failure(
                &input,
                "query_not_running",
                "Exact geometry query is no longer running.",
            )
        })?;
        if job
            .terminal
            .compare_exchange(
                RUNNING,
                CANCEL_REQUESTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return Err(cancel_failure(
                &input,
                "query_not_running",
                "Exact geometry query is no longer running.",
            ));
        }
        job.cancel_requested.notify_one();
        job.finished.notified().await;
        let cancellation_result = match job
            .cancel_error
            .lock()
            .expect("cancel error lock poisoned")
            .clone()
        {
            Some(error) => Err(error),
            None => Ok(()),
        };
        cancellation_result
    }
}

#[derive(Serialize)]
struct NativeRequest<'a> {
    protocol_version: u32,
    request_id: &'a str,
    brep_path: &'static str,
    exact_sha256: &'a str,
    query: &'a ExactGeometryQuery,
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
enum NativeResponse {
    Success {
        protocol_version: u32,
        request_id: String,
        exact_sha256: String,
        units: String,
        tolerance_mm: f64,
        result: ExactGeometryResult,
    },
    Error {
        protocol_version: u32,
        request_id: String,
        error: NativeError,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeError {
    kind: String,
    message: String,
}

fn failure(
    input: &ExactGeometryQueryInput,
    kind: &str,
    message: impl Into<String>,
) -> ExactGeometryQueryError {
    job_failure(&input.request_id, kind, message)
}

fn job_failure(
    request_id: &str,
    kind: &str,
    message: impl Into<String>,
) -> ExactGeometryQueryError {
    ExactGeometryQueryError {
        request_id: request_id.into(),
        kind: kind.into(),
        message: message.into(),
    }
}

fn cancel_failure(
    input: &ExactGeometryCancelInput,
    kind: &str,
    message: impl Into<String>,
) -> ExactGeometryQueryError {
    ExactGeometryQueryError {
        request_id: input.request_id.clone(),
        kind: kind.into(),
        message: message.into(),
    }
}

fn cancelled(request_id: &str) -> ExactGeometryQueryError {
    job_failure(
        request_id,
        "query_cancelled",
        "Exact geometry query was cancelled.",
    )
}

fn io_failure(request_id: &str, action: &str, error: std::io::Error) -> ExactGeometryQueryError {
    job_failure(
        request_id,
        "worker_io_error",
        format!(
            "{action} ({:?}, OS code {:?}).",
            error.kind(),
            error.raw_os_error()
        ),
    )
}

fn validate_request_identity(
    input: &ExactGeometryQueryInput,
    brep_bytes: &[u8],
) -> Result<(), ExactGeometryQueryError> {
    validate_job_request_id(&input.request_id)?;
    if storage::sha256_hex(brep_bytes) != input.snapshot.exact_sha256 {
        return Err(failure(
            input,
            "hash_mismatch",
            "Stored exact geometry hash does not match the requested snapshot.",
        ));
    }
    Ok(())
}

/// The request ID names the private job directory, so it must be canonical.
fn validate_job_request_id(request_id: &str) -> Result<(), ExactGeometryQueryError> {
    if Uuid::parse_str(request_id)
        .map(|uuid| uuid.to_string() != request_id)
        .unwrap_or(true)
    {
        return Err(job_failure(
            request_id,
            "invalid_request",
            "Exact geometry request ID must be a canonical UUID.",
        ));
    }
    Ok(())
}

fn python_path(request_id: &str) -> Result<PathBuf, ExactGeometryQueryError> {
    let python = super::distribution::python_executable()
        .map_err(|message| job_failure(request_id, "runtime_unavailable", message))?;
    if !python.is_absolute() || !python.is_file() {
        return Err(job_failure(
            request_id,
            "runtime_unavailable",
            "CadQuery Python runtime is unavailable for exact geometry queries.",
        ));
    }
    Ok(python)
}

#[allow(clippy::too_many_arguments)]
async fn execute_job(
    root: &Path,
    request_id: &str,
    verified: &[VerifiedInput<'_>],
    python: &Path,
    spec: &WorkerSpec,
    timeout: Duration,
    job: &ActiveJob,
    owned_job_path: &mut Option<PathBuf>,
) -> Result<WorkerResponse, ExactGeometryQueryError> {
    fs::create_dir_all(root)
        .map_err(|error| io_failure(request_id, "Cannot create exact query job root", error))?;
    let root_metadata = fs::symlink_metadata(root)
        .map_err(|error| io_failure(request_id, "Cannot inspect exact query job root", error))?;
    if !root_metadata.file_type().is_dir() {
        return Err(job_failure(
            request_id,
            "worker_io_error",
            "Exact query job root is not a private directory.",
        ));
    }
    let root = fs::canonicalize(root)
        .map_err(|error| io_failure(request_id, "Cannot resolve exact query job root", error))?;
    let path = root.join(request_id);
    fs::create_dir(&path)
        .map_err(|error| io_failure(request_id, "Cannot create private exact query job", error))?;
    *owned_job_path = Some(path.clone());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700))
            .map_err(|error| io_failure(request_id, "Cannot protect exact query job", error))?;
    }
    if job.terminal.load(Ordering::Acquire) == CANCEL_REQUESTED {
        return Err(cancelled(request_id));
    }
    let mut staged_files = verified
        .iter()
        .map(|staged| (staged.name, staged.bytes))
        .collect::<Vec<_>>();
    staged_files.extend([
        ("request.json", spec.request.as_slice()),
        ("exact_query.py", spec.worker.as_bytes()),
    ]);
    staged_files.extend(
        spec.files
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.as_slice())),
    );
    let mut names = std::collections::HashSet::new();
    for (name, bytes) in &staged_files {
        if !names.insert(*name)
            || Path::new(name)
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(job_failure(
                request_id,
                "invalid_request",
                "Worker input paths must be unique safe relative paths.",
            ));
        }
        let target = path.join(name);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| {
                io_failure(request_id, "Cannot create worker input directory", error)
            })?;
        }
        fs::write(&target, bytes).map_err(|error| {
            io_failure(request_id, "Cannot stage immutable worker input", error)
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o400))
                .map_err(|error| io_failure(request_id, "Cannot protect worker input", error))?;
        }
    }
    let mut staged_inputs = Vec::with_capacity(verified.len());
    for expected in verified {
        let staged = read_regular(
            &path.join(expected.name),
            crate::runtime::cadquery::MAX_EXACT_BYTES,
            request_id,
            "query_failed",
        )?;
        if storage::sha256_hex(&staged) != expected.sha256 {
            return Err(job_failure(
                request_id,
                "hash_mismatch",
                "Staged exact geometry hash does not match the requested snapshot.",
            ));
        }
        staged_inputs.push((expected.name, staged));
    }
    if job.terminal.load(Ordering::Acquire) == CANCEL_REQUESTED {
        return Err(cancelled(request_id));
    }

    let mut command = Command::new(python);
    crate::process::hide_tokio_window(&mut command);
    command
        .args(["-I", "-B", "-u", "exact_query.py", "request.json"])
        .current_dir(&path)
        .env_clear()
        .env("HOME", &path)
        .env("TMPDIR", &path)
        .env("TMP", &path)
        .env("TEMP", &path)
        .env("LANG", "C.UTF-8")
        .env("OMP_NUM_THREADS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Windows resolves `~` from USERPROFILE; keep it inside the private job.
    #[cfg(windows)]
    command.env("USERPROFILE", &path);
    #[cfg(windows)]
    if let Some(value) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", value);
    }
    let mut child = command
        .spawn()
        .map_err(|error| io_failure(request_id, "Cannot launch exact query worker", error))?;
    let stdout = match child.stdout.take() {
        Some(stdout) => stdout,
        None => {
            kill_and_wait(&mut child, request_id, "exact query worker without stdout").await?;
            return Err(job_failure(
                request_id,
                "worker_io_error",
                "Cannot capture exact query worker output.",
            ));
        }
    };
    let stderr = match child.stderr.take() {
        Some(stderr) => stderr,
        None => {
            kill_and_wait(&mut child, request_id, "exact query worker without stderr").await?;
            return Err(job_failure(
                request_id,
                "worker_io_error",
                "Cannot capture exact query worker diagnostics.",
            ));
        }
    };
    let stdout_task = tokio::spawn(read_bounded(stdout));
    let stderr_task = tokio::spawn(read_bounded(stderr));
    let status = monitor_child(
        &mut child,
        request_id,
        job,
        timeout,
        stdout_task,
        stderr_task,
    )
    .await?;

    for (name, staged) in &staged_inputs {
        let staged_after = read_regular(
            &path.join(name),
            crate::runtime::cadquery::MAX_EXACT_BYTES,
            request_id,
            "query_failed",
        )?;
        if &staged_after != staged {
            return Err(job_failure(
                request_id,
                "input_mutated",
                "Exact query worker modified its immutable BREP input.",
            ));
        }
    }
    for (name, expected) in &staged_files {
        let actual = read_regular(
            &path.join(name),
            expected.len() as u64,
            request_id,
            "input_mutated",
        )?;
        if actual.as_slice() != *expected {
            return Err(job_failure(
                request_id,
                "input_mutated",
                "Worker modified an immutable staged input.",
            ));
        }
    }
    let response = read_regular(
        &path.join("response.json"),
        spec.response_limit,
        request_id,
        "worker_crash",
    )?;
    Ok(WorkerResponse {
        bytes: response,
        exited_ok: status.success(),
    })
}

/// A staged worker request_id whose content must match `sha256` before and after
/// the worker runs. `name` is a safe path relative to the private job.
pub(crate) struct VerifiedInput<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
    pub sha256: &'a str,
}

pub(crate) struct WorkerSpec {
    pub worker: String,
    pub files: Vec<(String, Vec<u8>)>,
    pub request: Vec<u8>,
    pub response_limit: u64,
}
#[derive(Debug)]
pub(crate) struct WorkerResponse {
    pub bytes: Vec<u8>,
    pub exited_ok: bool,
}

struct CapturedOutput {
    oversized: bool,
}

async fn read_bounded(reader: impl AsyncRead + Unpin) -> std::io::Result<CapturedOutput> {
    let mut bytes = Vec::new();
    reader
        .take((MAX_NATIVE_OUTPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    Ok(CapturedOutput {
        oversized: bytes.len() > MAX_NATIVE_OUTPUT_BYTES,
    })
}

async fn monitor_child(
    child: &mut Child,
    request_id: &str,
    job: &ActiveJob,
    timeout: Duration,
    mut stdout_task: tokio::task::JoinHandle<std::io::Result<CapturedOutput>>,
    mut stderr_task: tokio::task::JoinHandle<std::io::Result<CapturedOutput>>,
) -> Result<std::process::ExitStatus, ExactGeometryQueryError> {
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut stdout_done = false;
    let mut stderr_done = false;
    loop {
        tokio::select! {
            biased;
            status = child.wait() => {
                let status = match status {
                    Ok(status) => status,
                    Err(error) => {
                        let mut original = io_failure(request_id, "Cannot monitor exact query worker", error);
                        if let Err(cleanup) = force_kill_and_wait(child, request_id).await {
                            original.message = format!("{} {}", original.message, cleanup.message);
                        }
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        return Err(original);
                    }
                };
                if job.terminal.compare_exchange(RUNNING, COMPLETED, Ordering::AcqRel, Ordering::Acquire).is_err() {
                    job.terminal.store(COMPLETED, Ordering::Release);
                    *job.cancel_error.lock().expect("cancel error lock poisoned") = Some(job_failure(
                        request_id, "query_not_running", "Exact geometry query completed before cancellation."
                    ));
                }
                if let Err(error) = check_capture(request_id, &mut stdout_task, &mut stdout_done).await {
                    stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                    return Err(error);
                }
                if let Err(error) = check_capture(request_id, &mut stderr_task, &mut stderr_done).await {
                    stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                    return Err(error);
                }
                return Ok(status);
            }
            _ = job.cancel_requested.notified() => {
                if job.terminal.load(Ordering::Acquire) != CANCEL_REQUESTED {
                    continue;
                }
                let already_exited = match child.try_wait() {
                    Ok(status) => status,
                    Err(error) => {
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        return Err(io_failure(request_id, "Cannot inspect exact query worker", error));
                    }
                };
                if let Some(status) = already_exited {
                    job.terminal.store(COMPLETED, Ordering::Release);
                    *job.cancel_error.lock().expect("cancel error lock poisoned") = Some(job_failure(
                        request_id, "query_not_running", "Exact geometry query completed before cancellation."
                    ));
                    if let Err(error) = check_capture(request_id, &mut stdout_task, &mut stdout_done).await {
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        return Err(error);
                    }
                    if let Err(error) = check_capture(request_id, &mut stderr_task, &mut stderr_done).await {
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        return Err(error);
                    }
                    return Ok(status);
                }
                if let Err(error) = child.kill().await {
                    stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                    return Err(io_failure(request_id, "Cannot stop cancelled exact query worker", error));
                }
                stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                return Err(cancelled(request_id));
            }
            captured = &mut stdout_task, if !stdout_done => {
                stdout_done = true;
                let captured = match captured {
                    Ok(Ok(captured)) => captured,
                    Ok(Err(error)) => {
                        let stopped = kill_and_wait(child, request_id, "failed exact query output reader").await;
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        stopped?;
                        return Err(io_failure(request_id, "Cannot read exact query worker output", error));
                    }
                    Err(_) => {
                        let stopped = kill_and_wait(child, request_id, "failed exact query output reader").await;
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        stopped?;
                        return Err(job_failure(request_id, "worker_io_error", "Exact query output reader failed."));
                    }
                };
                if captured.oversized {
                    let stopped = kill_and_wait(child, request_id, "oversized exact query output").await;
                    stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                    stopped?;
                    return Err(job_failure(request_id, "invalid_output", "Exact query worker output exceeded its size limit."));
                }
            }
            captured = &mut stderr_task, if !stderr_done => {
                stderr_done = true;
                let captured = match captured {
                    Ok(Ok(captured)) => captured,
                    Ok(Err(error)) => {
                        let stopped = kill_and_wait(child, request_id, "failed exact query diagnostics reader").await;
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        stopped?;
                        return Err(io_failure(request_id, "Cannot read exact query worker diagnostics", error));
                    }
                    Err(_) => {
                        let stopped = kill_and_wait(child, request_id, "failed exact query diagnostics reader").await;
                        stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                        stopped?;
                        return Err(job_failure(request_id, "worker_io_error", "Exact query diagnostics reader failed."));
                    }
                };
                if captured.oversized {
                    let stopped = kill_and_wait(child, request_id, "oversized exact query diagnostics").await;
                    stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                    stopped?;
                    return Err(job_failure(request_id, "invalid_output", "Exact query worker output exceeded its size limit."));
                }
            }
            _ = &mut deadline => {
                let stopped = kill_and_wait(child, request_id, "timed-out exact query worker").await;
                stop_readers(&mut stdout_task, stdout_done, &mut stderr_task, stderr_done).await;
                stopped?;
                return Err(job_failure(
                    request_id,
                    "worker_timeout",
                    "Exact geometry query exceeded the execution timeout; retry the measurement.",
                ));
            }
        }
    }
}

async fn stop_readers(
    stdout: &mut tokio::task::JoinHandle<std::io::Result<CapturedOutput>>,
    stdout_done: bool,
    stderr: &mut tokio::task::JoinHandle<std::io::Result<CapturedOutput>>,
    stderr_done: bool,
) {
    if !stdout_done {
        stdout.abort();
        let _ = stdout.await;
    }
    if !stderr_done {
        stderr.abort();
        let _ = stderr.await;
    }
}

async fn check_capture(
    request_id: &str,
    task: &mut tokio::task::JoinHandle<std::io::Result<CapturedOutput>>,
    done: &mut bool,
) -> Result<(), ExactGeometryQueryError> {
    if *done {
        return Ok(());
    }
    *done = true;
    let captured = task
        .await
        .map_err(|_| {
            job_failure(
                request_id,
                "worker_io_error",
                "Exact query output reader failed.",
            )
        })?
        .map_err(|error| io_failure(request_id, "Cannot read exact query worker output", error))?;
    if captured.oversized {
        return Err(job_failure(
            request_id,
            "invalid_output",
            "Exact query worker output exceeded its size limit.",
        ));
    }
    Ok(())
}

async fn kill_and_wait(
    child: &mut Child,
    request_id: &str,
    reason: &str,
) -> Result<(), ExactGeometryQueryError> {
    if child
        .try_wait()
        .map_err(|error| io_failure(request_id, "Cannot inspect exact query worker", error))?
        .is_none()
    {
        child
            .kill()
            .await
            .map_err(|error| io_failure(request_id, &format!("Cannot stop {reason}"), error))?;
    }
    Ok(())
}

async fn force_kill_and_wait(
    child: &mut Child,
    request_id: &str,
) -> Result<(), ExactGeometryQueryError> {
    child.start_kill().map_err(|error| {
        io_failure(
            request_id,
            "Cannot stop unmonitorable exact query worker",
            error,
        )
    })?;
    child.wait().await.map_err(|error| {
        io_failure(
            request_id,
            "Cannot reap unmonitorable exact query worker",
            error,
        )
    })?;
    Ok(())
}

fn read_regular(
    path: &Path,
    limit: u64,
    request_id: &str,
    kind: &str,
) -> Result<Vec<u8>, ExactGeometryQueryError> {
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            job_failure(request_id, kind, "Expected exact query file is missing.")
        } else {
            io_failure(request_id, "Cannot inspect exact query file", error)
        }
    })?;
    if !metadata.file_type().is_file() || metadata.len() == 0 || metadata.len() > limit {
        return Err(job_failure(
            request_id,
            kind,
            "Exact query file must be a nonempty regular file within the size limit.",
        ));
    }
    fs::read(path).map_err(|error| io_failure(request_id, "Cannot read exact query file", error))
}

fn validate_response(
    bytes: &[u8],
    input: &ExactGeometryQueryInput,
    exited_ok: bool,
) -> Result<ExactGeometryQueryResult, ExactGeometryQueryError> {
    let response: NativeResponse = serde_json::from_slice(bytes).map_err(|_| {
        failure(
            input,
            "invalid_output",
            "Exact query worker returned an invalid response contract.",
        )
    })?;
    match response {
        NativeResponse::Success {
            protocol_version,
            request_id,
            exact_sha256,
            units,
            tolerance_mm,
            result,
        } => {
            if !exited_ok
                || protocol_version != 1
                || request_id != input.request_id
                || exact_sha256 != input.snapshot.exact_sha256
                || units != "mm"
                || !tolerance_mm.is_finite()
                || tolerance_mm != SOLVER_TOLERANCE_MM
                || !valid_result(&result, &input.query)
            {
                return Err(failure(
                    input,
                    "invalid_output",
                    "Exact query worker response conflicts with the requested snapshot or operation.",
                ));
            }
            Ok(ExactGeometryQueryResult {
                request_id,
                snapshot: input.snapshot.clone(),
                units,
                tolerance_mm,
                result,
            })
        }
        NativeResponse::Error {
            protocol_version,
            request_id,
            error,
        } => {
            if exited_ok
                || protocol_version != 1
                || request_id != input.request_id
                || !["invalid_request", "hash_mismatch", "query_failed"]
                    .contains(&error.kind.as_str())
                || error.message.is_empty()
                || error.message.len() > 512
            {
                return Err(failure(
                    input,
                    "invalid_output",
                    "Exact query worker returned an inconsistent error response.",
                ));
            }
            let message = match error.kind.as_str() {
                "invalid_request" => "Stored exact geometry query is invalid.",
                "hash_mismatch" => "Stored exact geometry changed or is corrupt.",
                _ => "Stored exact geometry query failed. Verify the saved model and retry.",
            };
            Err(failure(input, &error.kind, message))
        }
    }
}

fn valid_result(result: &ExactGeometryResult, query: &ExactGeometryQuery) -> bool {
    use crate::protocol::ExactGeometryEntity;
    match (result, query) {
        (
            ExactGeometryResult::SpatialProperties {
                coordinate_system,
                model_to_world,
                method,
                numerical_tolerance_mm,
                elements,
            },
            ExactGeometryQuery::SpatialProperties { targets },
        ) => {
            valid_spatial_metadata(
                coordinate_system,
                model_to_world,
                method,
                *numerical_tolerance_mm,
            ) && !targets.is_empty()
                && targets.len() <= 100
                && elements.len() == targets.len()
                && elements.iter().zip(targets).all(|(element, target)| {
                    &element.target == target && valid_spatial_element(element)
                })
        }
        (
            ExactGeometryResult::SpatialSearch {
                coordinate_system,
                model_to_world,
                method,
                numerical_tolerance_mm,
                candidate_relation,
                total,
                next_offset,
                elements,
            },
            ExactGeometryQuery::SpatialSearch {
                entity_kinds,
                body_id,
                region,
                offset,
                limit,
            },
        ) => {
            let remaining = total.saturating_sub(*offset);
            let expected_len = remaining.min(*limit);
            let expected_next = if remaining > *limit {
                offset.checked_add(*limit)
            } else {
                None
            };
            valid_spatial_metadata(
                coordinate_system,
                model_to_world,
                method,
                *numerical_tolerance_mm,
            ) && *limit > 0
                && *limit <= 100
                && candidate_relation == "aabb-overlap-only"
                && elements.len() == expected_len as usize
                && *next_offset == expected_next
                && elements.iter().all(|element| {
                    let (kind, owner) = match element.target {
                        ExactGeometryEntity::Body { body_id } => ("body", body_id),
                        ExactGeometryEntity::Face { body_id, .. } => ("face", body_id),
                        ExactGeometryEntity::Edge { body_id, .. } => ("edge", body_id),
                    };
                    valid_spatial_element(element)
                        && entity_kinds.iter().any(|value| value == kind)
                        && body_id.is_none_or(|expected| expected == owner)
                        && region.as_ref().is_none_or(|region| {
                            region.is_valid()
                                && (0..3).all(|i| {
                                    element.bounds.max[i] >= region.min[i]
                                        && element.bounds.min[i] <= region.max[i]
                                })
                        })
                })
                && elements
                    .windows(2)
                    .all(|pair| spatial_order(&pair[0].target) < spatial_order(&pair[1].target))
        }
        (
            ExactGeometryResult::FaceInfo {
                target,
                surface_type,
                radius_mm,
            },
            ExactGeometryQuery::FaceInfo { target: expected },
        ) => {
            matches!(target, ExactGeometryEntity::Face { .. })
                && target == expected
                && [
                    "PLANE",
                    "CYLINDER",
                    "CONE",
                    "SPHERE",
                    "TORUS",
                    "BEZIER",
                    "BSPLINE",
                    "REVOLUTION",
                    "EXTRUSION",
                    "OFFSET",
                    "OTHER",
                ]
                .contains(&surface_type.as_str())
                && match (surface_type.as_str(), radius_mm) {
                    ("CYLINDER", Some(radius)) => radius.is_finite() && *radius > 0.0,
                    ("CYLINDER", None) => false,
                    (_, None) => true,
                    (_, Some(_)) => false,
                }
        }
        (
            ExactGeometryResult::EdgeLength { target, length_mm },
            ExactGeometryQuery::EdgeLength { target: expected },
        ) => {
            matches!(target, ExactGeometryEntity::Edge { .. })
                && target == expected
                && length_mm.is_finite()
                && *length_mm >= 0.0
        }
        (
            ExactGeometryResult::MinimumDistance { distance_mm },
            ExactGeometryQuery::MinimumDistance { .. },
        ) => distance_mm.is_finite() && *distance_mm >= 0.0,
        (
            ExactGeometryResult::FacePlanes { planes },
            ExactGeometryQuery::FacePlanes { targets },
        ) => {
            !targets.is_empty()
                && targets.len() <= 100
                && planes.len() == targets.len()
                && planes.iter().zip(targets).all(|(entry, target)| {
                    matches!(target, ExactGeometryEntity::Face { .. })
                        && &entry.target == target
                        && entry.plane.as_ref().is_none_or(|plane| {
                            crate::runtime::measurement::validate_plane(plane).is_ok()
                        })
                })
        }
        _ => false,
    }
}

fn valid_spatial_metadata(
    frame: &str,
    transform: &[f64; 16],
    method: &str,
    tolerance: f64,
) -> bool {
    frame == "model"
        && *transform
            == [
                1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
            ]
        && method == "occt-brep-bndlib-add-optimal"
        && tolerance == SOLVER_TOLERANCE_MM
}
fn spatial_order(target: &crate::protocol::ExactGeometryEntity) -> (u8, u32, u32) {
    use crate::protocol::ExactGeometryEntity::*;
    match *target {
        Body { body_id } => (0, body_id, body_id),
        Face { body_id, face_id } => (1, face_id, body_id),
        Edge { body_id, edge_id } => (2, edge_id, body_id),
    }
}
fn near(first: f64, second: f64) -> bool {
    first.is_finite() && second.is_finite() && (first - second).abs() <= SOLVER_TOLERANCE_MM
}
fn valid_spatial_element(element: &crate::protocol::SpatialElement) -> bool {
    use crate::protocol::ExactGeometryEntity::*;
    let identity_valid = match element.target {
        Body { body_id } => body_id > 0,
        Face { body_id, face_id } => body_id > 0 && face_id > 0,
        Edge { body_id, edge_id } => body_id > 0 && edge_id > 0,
    };
    let b = &element.bounds;
    identity_valid
        && (0..3).all(|i| {
            b.min[i].is_finite()
                && b.max[i].is_finite()
                && b.min[i] <= b.max[i]
                && b.size[i] >= 0.
                && near(b.size[i], b.max[i] - b.min[i])
                && near(b.center[i], b.min[i] / 2. + b.max[i] / 2.)
        })
        && element.cylinder.as_ref().is_none_or(|c| {
            matches!(element.target, Face { .. })
                && c.radius_mm.is_finite()
                && c.radius_mm > 0.
                && c.diameter_mm > 0.
                && near(c.diameter_mm, 2. * c.radius_mm)
                && c.axis.origin.iter().all(|v| v.is_finite())
                && c.axis.direction.iter().all(|v| v.is_finite())
                && near(c.axis.direction.iter().map(|v| v * v).sum::<f64>(), 1.)
                && c.axial_range_mm.iter().all(|v| v.is_finite())
                && c.axial_range_mm[0] <= c.axial_range_mm[1]
                && c.range_definition == "trimmed-face-projection"
        })
}

#[cfg(test)]
mod tests;
