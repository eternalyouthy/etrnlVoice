use std::net::TcpListener;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

use crate::config::RuntimeConfig;
use crate::state::{CleanupCompute, CleanupServerStatus};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_RESTARTS: u32 = 3;

#[derive(Debug, Clone)]
pub struct ServerEndpoint {
    pub base_url: String,
    pub api_key: String,
    pub gpu_layers: u32,
}

struct JobGuard(HANDLE);
unsafe impl Send for JobGuard {}
unsafe impl Sync for JobGuard {}

impl JobGuard {
    fn create() -> Option<Self> {
        unsafe {
            let job = CreateJobObjectW(None, None).ok()?;
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if ok.is_err() {
                let _ = CloseHandle(job);
                return None;
            }
            Some(Self(job))
        }
    }

    fn assign(&self, child: &Child) {
        unsafe {
            let proc_handle = HANDLE(child.as_raw_handle() as *mut std::ffi::c_void);
            let _ = AssignProcessToJobObject(self.0, proc_handle);
        }
    }
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Inner {
    generation: u64,
    child: Option<Child>,
    endpoint: Option<ServerEndpoint>,
    status: CleanupServerStatus,
    desired_enabled: bool,
    desired_compute: CleanupCompute,
    restarts: u32,
}

pub struct LlamaSupervisor {
    inner: Arc<Mutex<Inner>>,
    job: Arc<Option<JobGuard>>,
    bin_path: PathBuf,
    model_path: PathBuf,
    host: String,
    preferred_port: u16,
    ctx_size: u32,
    configured_gpu_layers: u32,
    on_status: Arc<dyn Fn(CleanupServerStatus) + Send + Sync>,
}

fn random_api_key() -> String {
    let mut bytes = [0u8; 24];
    unsafe {
        let _ = BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG);
    }
    let mut hex = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn pick_port(host: &str, preferred: u16) -> Result<u16, String> {
    if preferred != 0 {
        return Ok(preferred);
    }
    let listener = TcpListener::bind((host, 0))
        .map_err(|e| format!("Failed binding local port on {host}: {e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("Failed reading bound port: {e}"))?
        .port();
    Ok(port)
}

impl LlamaSupervisor {
    pub fn new(
        cfg: &RuntimeConfig,
        on_status: impl Fn(CleanupServerStatus) + Send + Sync + 'static,
    ) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                generation: 0,
                child: None,
                endpoint: None,
                status: CleanupServerStatus::Disabled,
                desired_enabled: false,
                desired_compute: cfg.default_settings.cleanup_compute,
                restarts: 0,
            })),
            job: Arc::new(JobGuard::create()),
            bin_path: cfg.llama_bin_path.clone(),
            model_path: cfg.cleanup_model_path.clone(),
            host: cfg.llama_host.clone(),
            preferred_port: cfg.llama_port,
            ctx_size: cfg.llama_ctx,
            configured_gpu_layers: cfg.gpu_layers,
            on_status: Arc::new(on_status),
        }
    }

    pub fn status(&self) -> CleanupServerStatus {
        self.inner
            .lock()
            .map(|g| g.status)
            .unwrap_or(CleanupServerStatus::Unavailable)
    }

    pub fn endpoint(&self) -> Option<ServerEndpoint> {
        self.inner.lock().ok().and_then(|g| {
            if g.status == CleanupServerStatus::Ready {
                g.endpoint.clone()
            } else {
                None
            }
        })
    }

    pub fn apply(&self, enabled: bool, compute: CleanupCompute) {
        let should_spawn = {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };

            if !enabled {
                g.desired_enabled = false;
                g.generation = g.generation.wrapping_add(1);
                g.endpoint = None;
                g.status = CleanupServerStatus::Disabled;
                g.restarts = 0;
                if let Some(mut c) = g.child.take() {
                    let _ = c.kill();
                    let _ = c.wait();
                }
                (self.on_status)(CleanupServerStatus::Disabled);
                return;
            }

            if g.desired_enabled
                && g.desired_compute == compute
                && matches!(
                    g.status,
                    CleanupServerStatus::Starting
                        | CleanupServerStatus::WarmingUp
                        | CleanupServerStatus::Ready
                )
            {
                return;
            }

            g.desired_enabled = true;
            g.desired_compute = compute;
            g.generation = g.generation.wrapping_add(1);
            g.endpoint = None;
            g.restarts = 0;
            if let Some(mut c) = g.child.take() {
                let _ = c.kill();
                let _ = c.wait();
            }

            if !self.bin_path.is_file() || !self.model_path.is_file() {
                g.status = CleanupServerStatus::Unavailable;
                (self.on_status)(CleanupServerStatus::Unavailable);
                return;
            }

            g.status = CleanupServerStatus::Starting;
            (self.on_status)(CleanupServerStatus::Starting);
            g.generation
        };

        self.spawn_instance(should_spawn, compute);
    }

    /// Notify supervisor that a live cleanup request failed; checks if child crashed.
    pub fn check_health_and_maybe_restart(&self) {
        let restart_info = {
            let mut g = match self.inner.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if !g.desired_enabled {
                return;
            }
            let exited = g
                .child
                .as_mut()
                .map(|c| c.try_wait().ok().flatten().is_some())
                .unwrap_or(true);
            if !exited {
                return;
            }
            g.child = None;
            g.endpoint = None;
            if g.restarts >= MAX_RESTARTS {
                g.status = CleanupServerStatus::Unavailable;
                (self.on_status)(CleanupServerStatus::Unavailable);
                return;
            }
            g.restarts += 1;
            g.generation = g.generation.wrapping_add(1);
            g.status = CleanupServerStatus::Starting;
            (self.on_status)(CleanupServerStatus::Starting);
            (g.generation, g.desired_compute)
        };

        self.spawn_instance(restart_info.0, restart_info.1);
    }

    fn spawn_instance(&self, generation: u64, compute: CleanupCompute) {
        let inner = Arc::clone(&self.inner);
        let job = Arc::clone(&self.job);
        let bin_path = self.bin_path.clone();
        let model_path = self.model_path.clone();
        let host = self.host.clone();
        let preferred_port = self.preferred_port;
        let ctx_size = self.ctx_size;
        let gpu_layers = compute.gpu_layers(self.configured_gpu_layers);
        let on_status = Arc::clone(&self.on_status);

        let _ = thread::Builder::new()
            .name("etrnl-llama-sup".into())
            .spawn(move || {
                let port = match pick_port(&host, preferred_port) {
                    Ok(p) => p,
                    Err(_) => {
                        set_status_if_gen(&inner, generation, CleanupServerStatus::Unavailable, &on_status);
                        return;
                    }
                };
                let api_key = random_api_key();
                let base_url = format!("http://{host}:{port}");
                let work_dir = bin_path.parent().map(PathBuf::from);

                let mut cmd = Command::new(&bin_path);
                if let Some(dir) = work_dir {
                    cmd.current_dir(dir);
                }
                cmd.args([
                    "-m",
                    &model_path.to_string_lossy(),
                    "--host",
                    &host,
                    "--port",
                    &port.to_string(),
                    "--api-key",
                    &api_key,
                    "-c",
                    &ctx_size.to_string(),
                    "-np",
                    "1",
                    "-ngl",
                    &gpu_layers.to_string(),
                    "--offline",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);

                let child = match cmd.spawn() {
                    Ok(c) => c,
                    Err(_) => {
                        set_status_if_gen(&inner, generation, CleanupServerStatus::Unavailable, &on_status);
                        return;
                    }
                };

                if let Some(ref j) = *job {
                    j.assign(&child);
                }

                {
                    let mut g = match inner.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    if g.generation != generation {
                        let mut c = child;
                        let _ = c.kill();
                        let _ = c.wait();
                        return;
                    }
                    g.child = Some(child);
                }

                // Wait until GET /health returns 200.
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .timeout_global(Some(Duration::from_secs(2)))
                    .build()
                    .into();
                let deadline = Instant::now() + Duration::from_secs(45);
                let mut healthy = false;

                while Instant::now() < deadline {
                    {
                        let mut g = match inner.lock() {
                            Ok(g) => g,
                            Err(_) => return,
                        };
                        if g.generation != generation {
                            return;
                        }
                        if let Some(ref mut c) = g.child {
                            if c.try_wait().ok().flatten().is_some() {
                                g.child = None;
                                g.status = CleanupServerStatus::Unavailable;
                                on_status(CleanupServerStatus::Unavailable);
                                return;
                            }
                        }
                    }

                    let auth = format!("Bearer {api_key}");
                    if let Ok(resp) = agent
                        .get(&format!("{base_url}/health"))
                        .header("Authorization", &auth)
                        .call()
                    {
                        if resp.status().as_u16() == 200 {
                            healthy = true;
                            break;
                        }
                    }
                    thread::sleep(Duration::from_millis(200));
                }

                if !healthy {
                    let mut g = match inner.lock() {
                        Ok(g) => g,
                        Err(_) => return,
                    };
                    if g.generation == generation {
                        if let Some(mut c) = g.child.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                        g.status = CleanupServerStatus::Unavailable;
                        on_status(CleanupServerStatus::Unavailable);
                    }
                    return;
                }

                // Pre-warm Vulkan shaders with one short and one longer prompt so the user
                // never experiences first-dictation shader compilation spikes.
                if gpu_layers > 0 {
                    set_status_if_gen(&inner, generation, CleanupServerStatus::WarmingUp, &on_status);
                    let warm_agent: ureq::Agent = ureq::Agent::config_builder()
                        .timeout_global(Some(Duration::from_secs(20)))
                        .build()
                        .into();
                    let auth = format!("Bearer {api_key}");
                    for prompt in [
                        "text: Hello, uh, testing.\nout:",
                        "text: This is a short warmup sentence to compile shaders before the first real dictation starts right now.\nout:",
                    ] {
                        if !is_current_gen(&inner, generation) {
                            return;
                        }
                        let body = serde_json::json!({
                            "prompt": prompt,
                            "temperature": 0,
                            "n_predict": 32,
                            "cache_prompt": true
                        });
                        if let Ok(resp) = warm_agent
                            .post(&format!("{base_url}/completion"))
                            .header("Authorization", &auth)
                            .header("Content-Type", "application/json")
                            .send(body.to_string())
                        {
                            let _ = resp.into_body().read_to_string();
                        }
                    }
                }

                let mut g = match inner.lock() {
                    Ok(g) => g,
                    Err(_) => return,
                };
                if g.generation != generation {
                    return;
                }
                g.endpoint = Some(ServerEndpoint {
                    base_url,
                    api_key,
                    gpu_layers,
                });
                g.status = CleanupServerStatus::Ready;
                g.restarts = 0;
                on_status(CleanupServerStatus::Ready);
            });
    }

    pub fn shutdown(&self) {
        self.apply(false, CleanupCompute::Gpu);
    }
}

impl Drop for LlamaSupervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn is_current_gen(inner: &Arc<Mutex<Inner>>, generation: u64) -> bool {
    inner.lock().map(|g| g.generation == generation).unwrap_or(false)
}

fn set_status_if_gen(
    inner: &Arc<Mutex<Inner>>,
    generation: u64,
    status: CleanupServerStatus,
    on_status: &Arc<dyn Fn(CleanupServerStatus) + Send + Sync>,
) {
    if let Ok(mut g) = inner.lock() {
        if g.generation == generation {
            g.status = status;
            on_status(status);
        }
    }
}
